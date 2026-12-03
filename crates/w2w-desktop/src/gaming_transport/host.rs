//! Host-side encrypted Gaming Mode UDP channel (`W2U` video/FEC/audio/telemetry TX + `W2I`/NACK/Feedback RX).
//!
//! Architecture (`v1.4.0 M1`):
//! - **Zero-block encode thread**: `send_encoded_frame()` copies bitstream bytes + metadata into a
//!   preallocated 3-slot `PacingTxQueue` and returns in `< 20 µs` (ZERO `HighResPacer::sleep_us`
//!   on the encode thread, ZERO COM objects crossing threads).
//! - **Dedicated `w2w-host-udp-tx` thread** (MMCSS `"Games"`): owns sharding, adaptive FEC
//!   (Cauchy RS-FEC `0x08` when `CAP_FEC_RS` negotiated, else striped XOR `0x02`, 0% loss bypasses
//!   FEC completely), AES-128-GCM in-place sealing, and micro-burst pacing every 4 packets.
//! - **Dedicated `w2w-host-udp-rx` thread** (`THREAD_PRIORITY_HIGHEST` + MMCSS `"Games"`): lock-free
//!   `HostConsentGuard` `W2I` binary input injection, selective NACK retransmission, and 50Hz CC.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_core::{
    compute_group_count, compute_k_group, compute_p_group, handle_probe_ping, CauchyRsEncoder,
    DelayGradientCC, FecStripeBuilder, GamingCipher, GamingUdpSocket, HighResPacer,
    RetransmitFrameMeta, UdpRetransmitRing,
};
use w2w_proto::{
    AudioFrame, FecParityHeader, FeedbackPacket, FrameTelemetryPacket, GamingInputOpcode,
    GamingInputPacket, MediaDataHeader, NackPacket, ProbePacket, UdpPacketType,
    AUDIO_FRAME_HEADER_LEN, UDP_ENVELOPE_HEADER_LEN, UDP_FEC_HEADER_LEN, UDP_FRAME_TELEMETRY_LEN,
    UDP_INPUT_MAGIC, UDP_MAX_DATAGRAM_LEN, UDP_MAX_PLAINTEXT_LEN, UDP_MAX_SHARD_PAYLOAD,
    UDP_MEDIA_DATA_HEADER_LEN, UDP_MEDIA_MAGIC, UDP_PROBE_LEN, UDP_RS_FEC_HEADER_LEN,
};

use super::HostUdpTelemetry;
use crate::logger::log_info;
use crate::platform::{enter_gaming_mmcss, set_gaming_thread_priority, InputInjector};

/// Preallocated slots in the async TX pacing ring (3 × 256 KiB = 768 KiB steady-state).
const TX_RING_SLOTS: usize = 3;
const TX_SLOT_INITIAL_CAP: usize = 256 * 1024;

struct SharedHostCc {
    target_bitrate_kbps: AtomicU32,
    fec_ratio_x1000: AtomicU32,
    pacing_us: AtomicU32,
    loss_permille: AtomicU16,
    rtt_us: AtomicU64,
    use_rs_fec: AtomicBool,
    last_host_queue_us: AtomicU16,
}

struct TxFrameSlot {
    frame_seq: u32,
    codec: u8,
    flags: u8,
    width: u16,
    height: u16,
    timestamp_us: u64,
    enqueued_at: Instant,
    data: Vec<u8>,
}

impl TxFrameSlot {
    fn new() -> Self {
        Self {
            frame_seq: 0,
            codec: 0,
            flags: 0,
            width: 0,
            height: 0,
            timestamp_us: 0,
            enqueued_at: Instant::now(),
            data: Vec::with_capacity(TX_SLOT_INITIAL_CAP),
        }
    }
}

struct PacingTxQueueState {
    slots: [TxFrameSlot; TX_RING_SLOTS],
    free_indices: VecDeque<usize>,
    ready_indices: VecDeque<usize>,
    closed: bool,
}

impl PacingTxQueueState {
    fn new() -> Self {
        let mut free_indices = VecDeque::with_capacity(TX_RING_SLOTS);
        for i in 0..TX_RING_SLOTS {
            free_indices.push_back(i);
        }
        Self {
            slots: [TxFrameSlot::new(), TxFrameSlot::new(), TxFrameSlot::new()],
            free_indices,
            ready_indices: VecDeque::with_capacity(TX_RING_SLOTS),
            closed: false,
        }
    }
}

struct PacingTxQueue {
    state: Mutex<PacingTxQueueState>,
    cv: Condvar,
}

impl PacingTxQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(PacingTxQueueState::new()),
            cv: Condvar::new(),
        }
    }

    /// Copy encoded frame bitstream into a preallocated ring slot and wake `w2w-host-udp-tx`
    /// in `< 20 µs` without ever sleeping on the encode thread.
    #[allow(clippy::too_many_arguments)]
    fn enqueue(
        &self,
        frame_seq: u32,
        codec: u8,
        flags: u8,
        width: u16,
        height: u16,
        timestamp_us: u64,
        data: &[u8],
    ) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if st.closed {
            return;
        }
        // Obtain a free preallocated slot; if all queued slots are busy (burst backlog),
        // recycle the oldest queued slot so the encode thread never blocks.
        let slot_idx = match st.free_indices.pop_front() {
            Some(idx) => idx,
            None => match st.ready_indices.pop_front() {
                Some(idx) => idx,
                None => return,
            },
        };
        let slot = &mut st.slots[slot_idx];
        slot.frame_seq = frame_seq;
        slot.codec = codec;
        slot.flags = flags;
        slot.width = width;
        slot.height = height;
        slot.timestamp_us = timestamp_us;
        slot.enqueued_at = Instant::now();
        slot.data.clear();
        slot.data.extend_from_slice(data);
        st.ready_indices.push_back(slot_idx);
        self.cv.notify_one();
    }

    fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            st.ready_indices.clear();
            self.cv.notify_all();
        }
    }
}

/// Host-side encrypted Gaming Mode UDP channel:
/// - Async TX (`w2w-host-udp-tx`): preallocated 3-slot `PacingTxQueue`, zero-alloc sharding,
///   adaptive Cauchy RS-FEC (`0x08`) or striped XOR FEC (`0x02`) with 0% loss bypass,
///   8-frame `UdpRetransmitRing`, and micro-burst `HighResPacer` pacing.
/// - Direct low-latency `send_audio_frame` (`0x07`) and `send_frame_telemetry` (`0x0C`).
/// - RX thread (`w2w-host-udp-rx`, `THREAD_PRIORITY_HIGHEST`): lock-free `HostConsentGuard` `W2I`
///   binary input injection, selective NACK retransmission, and 50Hz monotonic `DelayGradientCC`.
pub struct HostGamingUdpChannel {
    socket: UdpSocket,
    peer_addr: SocketAddr,
    session_start: Instant,
    tx_cipher: Arc<Mutex<GamingCipher>>,
    tx_queue: Arc<PacingTxQueue>,
    cc: Arc<SharedHostCc>,
    stop: Arc<AtomicBool>,
    tx_thread: Option<JoinHandle<()>>,
    rx_thread: Option<JoinHandle<()>>,
}

impl HostGamingUdpChannel {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        udp_socket: GamingUdpSocket,
        peer_addr: SocketAddr,
        tx_cipher: GamingCipher,
        mut rx_cipher: GamingCipher,
        initial_bitrate_kbps: u32,
        authorized_fast: Arc<AtomicBool>,
        injector: Arc<Mutex<Option<Box<dyn InputInjector>>>>,
        keyframe_requested: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let socket = udp_socket.into_inner();
        let tx_sock = socket
            .try_clone()
            .map_err(|e| format!("Host UDP try_clone (tx) failed: {e}"))?;
        let rx_sock = socket
            .try_clone()
            .map_err(|e| format!("Host UDP try_clone (rx) failed: {e}"))?;
        let _ = rx_sock.set_nonblocking(false);
        let _ = rx_sock.set_read_timeout(Some(Duration::from_millis(50)));

        let session_start = Instant::now();
        let tx_cipher = Arc::new(Mutex::new(tx_cipher));
        let retransmit_ring = Arc::new(Mutex::new(UdpRetransmitRing::new()));
        let tx_queue = Arc::new(PacingTxQueue::new());
        let cc = Arc::new(SharedHostCc {
            target_bitrate_kbps: AtomicU32::new(initial_bitrate_kbps.clamp(4_000, 80_000)),
            fec_ratio_x1000: AtomicU32::new(0),
            pacing_us: AtomicU32::new(150),
            loss_permille: AtomicU16::new(0),
            rtt_us: AtomicU64::new(1_000),
            use_rs_fec: AtomicBool::new(false),
            last_host_queue_us: AtomicU16::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));

        // Dedicated Thread 1: `w2w-host-udp-tx` — async sharding, RS-FEC/XOR-FEC, sealing & pacing!
        let tx_q = Arc::clone(&tx_queue);
        let tx_c = Arc::clone(&tx_cipher);
        let tx_ring = Arc::clone(&retransmit_ring);
        let tx_cc = Arc::clone(&cc);
        let tx_stop = Arc::clone(&stop);
        let tx_thread = thread::Builder::new()
            .name("w2w-host-udp-tx".into())
            .spawn(move || {
                let _mmcss = enter_gaming_mmcss();
                set_gaming_thread_priority(false);
                run_host_udp_tx_worker(tx_sock, peer_addr, tx_q, tx_c, tx_ring, tx_cc, tx_stop);
            })
            .map_err(|e| format!("failed spawning w2w-host-udp-tx: {e}"))?;

        // Dedicated Thread 2: `w2w-host-udp-rx` — 1000Hz W2I input + NACK + 50Hz Feedback CC.
        let t_tx_cipher = Arc::clone(&tx_cipher);
        let t_ring = Arc::clone(&retransmit_ring);
        let t_cc = Arc::clone(&cc);
        let t_stop = Arc::clone(&stop);
        let t_sock = rx_sock;

        let rx_thread = thread::Builder::new()
            .name("w2w-host-udp-rx".into())
            .spawn(move || {
                let _mmcss = enter_gaming_mmcss();
                set_gaming_thread_priority(true);
                let mut delay_cc =
                    DelayGradientCC::new(initial_bitrate_kbps.clamp(4_000, 80_000), 4_000, 80_000);
                let mut rx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
                let mut nack_tx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];

                while !t_stop.load(Ordering::Relaxed) {
                    let (n, from) = match t_sock.recv_from(&mut rx_buf) {
                        Ok(pair) => pair,
                        Err(e)
                            if e.kind() == ErrorKind::WouldBlock
                                || e.kind() == ErrorKind::TimedOut
                                || e.kind() == ErrorKind::Interrupted
                                || e.kind() == ErrorKind::ConnectionReset =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    };

                    let Ok((env, pt_len)) = rx_cipher.open_in_place(&mut rx_buf, n) else {
                        continue;
                    };
                    let pt = &rx_buf[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + pt_len];

                    if env.magic == UDP_INPUT_MAGIC {
                        // Lock-free HostConsentGuard check on 1000Hz hot path!
                        if !authorized_fast.load(Ordering::Acquire) {
                            continue;
                        }
                        if let Ok(opcode) = GamingInputOpcode::try_from(env.packet_type) {
                            if let Ok(pkt) = GamingInputPacket::decode(opcode, pt) {
                                if let Ok(mut guard) = injector.lock() {
                                    if let Some(inj) = guard.as_mut() {
                                        let _ = inj.inject_gaming_input(&pkt);
                                    }
                                }
                            }
                        }
                    } else if env.magic == UDP_MEDIA_MAGIC {
                        let Ok(ptype) = UdpPacketType::try_from(env.packet_type) else {
                            continue;
                        };
                        match ptype {
                            UdpPacketType::Nack => {
                                if let Ok(nack) = NackPacket::decode(pt) {
                                    for &shard_idx in nack.missing_slice() {
                                        let plaintext_len = {
                                            let Ok(ring) = t_ring.lock() else {
                                                break;
                                            };
                                            if let Some((hdr, shard_bytes)) =
                                                ring.get_shard(nack.frame_seq, shard_idx)
                                            {
                                                if hdr
                                                    .encode_into(
                                                        &mut nack_tx_buf[UDP_ENVELOPE_HEADER_LEN..],
                                                    )
                                                    .is_ok()
                                                {
                                                    let off = UDP_ENVELOPE_HEADER_LEN
                                                        + UDP_MEDIA_DATA_HEADER_LEN;
                                                    nack_tx_buf[off..off + shard_bytes.len()]
                                                        .copy_from_slice(shard_bytes);
                                                    Some(
                                                        UDP_MEDIA_DATA_HEADER_LEN
                                                            + shard_bytes.len(),
                                                    )
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        };
                                        let Some(plen) = plaintext_len else {
                                            continue;
                                        };

                                        let wire_len = {
                                            let Ok(mut cipher) = t_tx_cipher.lock() else {
                                                break;
                                            };
                                            cipher
                                                .seal_in_place(
                                                    UDP_MEDIA_MAGIC,
                                                    UdpPacketType::MediaData.as_u8(),
                                                    &mut nack_tx_buf,
                                                    plen,
                                                )
                                                .ok()
                                        };
                                        if let Some(wlen) = wire_len {
                                            let _ = t_sock.send_to(&nack_tx_buf[..wlen], from);
                                        }
                                    }
                                }
                            }
                            UdpPacketType::Feedback => {
                                if let Ok(fb) = FeedbackPacket::decode(pt) {
                                    if fb.requests_idr() {
                                        keyframe_requested.store(true, Ordering::Release);
                                    }
                                    let now_us = session_start.elapsed().as_micros() as u64;
                                    let rtt_us = if fb.echoed_ts_us > 0 && now_us >= fb.echoed_ts_us
                                    {
                                        (now_us - fb.echoed_ts_us).min(500_000)
                                    } else {
                                        delay_cc.rtt_us()
                                    };
                                    let dec = delay_cc.on_feedback(&fb, rtt_us);
                                    t_cc.target_bitrate_kbps
                                        .store(dec.target_bitrate_kbps, Ordering::Relaxed);
                                    t_cc.fec_ratio_x1000.store(
                                        (dec.fec_ratio * 1000.0).round() as u32,
                                        Ordering::Relaxed,
                                    );
                                    t_cc.pacing_us.store(dec.pacing_us, Ordering::Relaxed);
                                    t_cc.loss_permille
                                        .store(fb.loss_permille, Ordering::Relaxed);
                                    t_cc.rtt_us.store(delay_cc.rtt_us(), Ordering::Relaxed);
                                }
                            }
                            UdpPacketType::ProbePing if pt_len >= UDP_PROBE_LEN => {
                                if let Ok(ping) = ProbePacket::decode(pt) {
                                    if let Ok(mut cipher) = t_tx_cipher.lock() {
                                        let _ = handle_probe_ping(&t_sock, from, ping, &mut cipher);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            })
            .map_err(|e| format!("failed spawning w2w-host-udp-rx: {e}"))?;

        log_info(
            "gaming_udp",
            format!(
                "HostGamingUdpChannel active (peer={peer_addr}, init_bitrate={initial_bitrate_kbps} kbps, async_tx=true)"
            ),
        );

        Ok(Self {
            socket,
            peer_addr,
            session_start,
            tx_cipher,
            tx_queue,
            cc,
            stop,
            tx_thread: Some(tx_thread),
            rx_thread: Some(rx_thread),
        })
    }

    /// Enable Cauchy RS-FEC (`W2U 0x08`) ONLY when `(local_caps & peer_caps & CAP_FEC_RS) != 0`.
    pub fn set_use_rs_fec(&self, enabled: bool) {
        self.cc.use_rs_fec.store(enabled, Ordering::Release);
    }

    /// Override FEC ratio in permille (primarily useful for deterministic unit/loopback testing).
    #[cfg(test)]
    pub(crate) fn set_fec_ratio_x1000_for_test(&self, ratio_x1000: u32) {
        self.cc
            .fec_ratio_x1000
            .store(ratio_x1000, Ordering::Release);
    }

    /// Latest measured queue wait time in microseconds between `send_encoded_frame` enqueue and
    /// `w2w-host-udp-tx` dequeue.
    pub fn last_host_queue_us(&self) -> u16 {
        self.cc.last_host_queue_us.load(Ordering::Relaxed)
    }

    pub fn telemetry(&self) -> HostUdpTelemetry {
        HostUdpTelemetry {
            target_bitrate_kbps: self.cc.target_bitrate_kbps.load(Ordering::Relaxed),
            loss_permille: self.cc.loss_permille.load(Ordering::Relaxed),
            rtt_us: self.cc.rtt_us.load(Ordering::Relaxed),
        }
    }

    /// Non-blocking handoff: copies encoded video bitstream + metadata into a preallocated slot
    /// in `PacingTxQueue` and returns in `< 20 µs` so the encode thread NEVER sleeps on network pacing!
    #[allow(clippy::too_many_arguments)]
    pub fn send_encoded_frame(
        &mut self,
        frame_seq: u32,
        codec: u8,
        flags: u8,
        width: u16,
        height: u16,
        _timestamp_us: u64,
        data: &[u8],
    ) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let data_shards = data.len().div_ceil(UDP_MAX_SHARD_PAYLOAD);
        if data_shards > 1024 {
            return Err(format!(
                "encoded frame too large for UDP ({data_shards} shards)"
            ));
        }

        // Stamp monotonic session-local microsecond clock (matched with Feedback echoed_ts_us).
        let timestamp_us = self.session_start.elapsed().as_micros() as u64;
        self.tx_queue
            .enqueue(frame_seq, codec, flags, width, height, timestamp_us, data);
        Ok(())
    }

    /// Pack a 20-byte `AudioFrameHeader` + payload into a single encrypted `W2U AudioData` (`0x07`)
    /// UDP datagram immediately (bypasses video pacing queue for minimum audio latency).
    pub fn send_audio_frame(&mut self, frame: &AudioFrame) -> Result<(), String> {
        let pt_len = AUDIO_FRAME_HEADER_LEN + frame.payload.len();
        if pt_len > UDP_MAX_PLAINTEXT_LEN {
            return Err(format!(
                "audio frame ({pt_len} bytes) exceeds UDP_MAX_PLAINTEXT_LEN ({UDP_MAX_PLAINTEXT_LEN})"
            ));
        }
        let mut tx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
        frame
            .header
            .encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])
            .map_err(|e| e.to_string())?;
        let off = UDP_ENVELOPE_HEADER_LEN + AUDIO_FRAME_HEADER_LEN;
        tx_buf[off..off + frame.payload.len()].copy_from_slice(&frame.payload);

        let wire_len = {
            let mut cipher = self
                .tx_cipher
                .lock()
                .map_err(|_| "tx_cipher lock poisoned".to_string())?;
            cipher
                .seal_in_place(
                    UDP_MEDIA_MAGIC,
                    UdpPacketType::AudioData.as_u8(),
                    &mut tx_buf,
                    pt_len,
                )
                .map_err(|e| e.to_string())?
        };
        self.socket
            .send_to(&tx_buf[..wire_len], self.peer_addr)
            .map_err(|e| format!("send_audio_frame UDP send_to failed: {e}"))?;
        Ok(())
    }

    /// Emit a 14-byte `W2U FrameTelemetry` (`0x0C`) packet (capture/encode/queue timing + bitrate)
    /// when `CAP_STAGE_TELEMETRY` is negotiated.
    pub fn send_frame_telemetry(&self, pkt: FrameTelemetryPacket) -> Result<(), String> {
        let mut tx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
        let pt_len = pkt
            .encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])
            .map_err(|e| e.to_string())?;
        debug_assert_eq!(pt_len, UDP_FRAME_TELEMETRY_LEN);
        let wire_len = {
            let mut cipher = self
                .tx_cipher
                .lock()
                .map_err(|_| "tx_cipher lock poisoned".to_string())?;
            cipher
                .seal_in_place(
                    UDP_MEDIA_MAGIC,
                    UdpPacketType::FrameTelemetry.as_u8(),
                    &mut tx_buf,
                    pt_len,
                )
                .map_err(|e| e.to_string())?
        };
        self.socket
            .send_to(&tx_buf[..wire_len], self.peer_addr)
            .map_err(|e| format!("send_frame_telemetry UDP send_to failed: {e}"))?;
        Ok(())
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.tx_queue.close();
        if let Some(h) = self.tx_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.rx_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for HostGamingUdpChannel {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Dedicated `w2w-host-udp-tx` worker owning sharding, adaptive Cauchy RS-FEC / striped XOR FEC,
/// AES-128-GCM in-place sealing, and micro-burst pacing so the Host encode thread never stalls.
fn run_host_udp_tx_worker(
    socket: UdpSocket,
    peer_addr: SocketAddr,
    tx_queue: Arc<PacingTxQueue>,
    tx_cipher: Arc<Mutex<GamingCipher>>,
    retransmit_ring: Arc<Mutex<UdpRetransmitRing>>,
    cc: Arc<SharedHostCc>,
    stop: Arc<AtomicBool>,
) {
    let pacer = HighResPacer::new();
    let mut rs_encoder = CauchyRsEncoder::new();
    let mut tx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
    let mut parity_buf = [0u8; UDP_MAX_SHARD_PAYLOAD];
    let mut local_data = Vec::with_capacity(TX_SLOT_INITIAL_CAP);

    while !stop.load(Ordering::Relaxed) {
        let popped = {
            let Ok(mut st) = tx_queue.state.lock() else {
                break;
            };
            loop {
                if let Some(idx) = st.ready_indices.pop_front() {
                    let slot = &mut st.slots[idx];
                    let meta = (
                        slot.frame_seq,
                        slot.codec,
                        slot.flags,
                        slot.width,
                        slot.height,
                        slot.timestamp_us,
                        slot.enqueued_at,
                    );
                    // Swap preallocated buffers (O(1) pointer swap, zero heap allocation!).
                    std::mem::swap(&mut local_data, &mut slot.data);
                    st.free_indices.push_back(idx);
                    break Some(meta);
                }
                if st.closed || stop.load(Ordering::Relaxed) {
                    break None;
                }
                let Ok(guard) = tx_queue.cv.wait(st) else {
                    return;
                };
                st = guard;
            }
        };

        let Some((frame_seq, codec, flags, width, height, timestamp_us, enqueued_at)) = popped
        else {
            break;
        };
        if local_data.is_empty() {
            continue;
        }

        let queue_us = enqueued_at.elapsed().as_micros().min(u16::MAX as u128) as u16;
        cc.last_host_queue_us.store(queue_us, Ordering::Relaxed);

        let stride = UDP_MAX_SHARD_PAYLOAD;
        let data_shards = local_data.len().div_ceil(stride);
        if data_shards == 0 || data_shards > 1024 {
            continue;
        }

        let fec_ratio = cc.fec_ratio_x1000.load(Ordering::Relaxed) as f32 / 1000.0;
        let use_rs_fec = cc.use_rs_fec.load(Ordering::Acquire);
        let pacing_us = cc.pacing_us.load(Ordering::Relaxed) as u64;

        // 0% sliding-window loss bypasses FEC completely (0 CPU, 0 bandwidth!).
        let parity_shards: usize = if fec_ratio <= 0.0 {
            0
        } else if use_rs_fec {
            let g = compute_group_count(data_shards);
            let max_k_g = compute_k_group(data_shards, g, 0);
            let p_g = compute_p_group(max_k_g, fec_ratio);
            g.saturating_mul(p_g)
        } else {
            FecStripeBuilder::compute_parity_count(data_shards, fec_ratio)
        };

        // Store frame in O(1) 8-frame retransmit ring for <4ms selective NACK replies.
        if let Ok(mut ring) = retransmit_ring.lock() {
            ring.store_frame(
                RetransmitFrameMeta {
                    frame_seq,
                    codec,
                    flags,
                    width,
                    height,
                    timestamp_us,
                    stride_len: stride as u16,
                    parity_shards: parity_shards.min(u16::MAX as usize) as u16,
                },
                &local_data,
            );
        }

        // Send all data shards with micro-burst pacing (every 4 packets).
        let pace_burst = data_shards > 12;
        for shard_idx in 0..data_shards {
            let start = shard_idx * stride;
            let end = (start + stride).min(local_data.len());
            let chunk = &local_data[start..end];
            let hdr = MediaDataHeader {
                frame_seq,
                shard_idx: shard_idx as u16,
                data_shards: data_shards as u16,
                parity_shards: parity_shards.min(u16::MAX as usize) as u16,
                codec,
                flags,
                width,
                height,
                timestamp_us,
                shard_len: chunk.len() as u16,
            };
            if hdr
                .encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])
                .is_err()
            {
                break;
            }
            let off = UDP_ENVELOPE_HEADER_LEN + UDP_MEDIA_DATA_HEADER_LEN;
            tx_buf[off..off + chunk.len()].copy_from_slice(chunk);
            let pt_len = UDP_MEDIA_DATA_HEADER_LEN + chunk.len();

            let wire_len = {
                let Ok(mut cipher) = tx_cipher.lock() else {
                    return;
                };
                cipher
                    .seal_in_place(
                        UDP_MEDIA_MAGIC,
                        UdpPacketType::MediaData.as_u8(),
                        &mut tx_buf,
                        pt_len,
                    )
                    .ok()
            };
            if let Some(wlen) = wire_len {
                let _ = socket.send_to(&tx_buf[..wlen], peer_addr);
            }

            if pace_burst && (shard_idx & 3) == 3 && pacing_us > 0 {
                pacer.sleep_us((pacing_us * 2).min(400));
            }
        }

        // Send FEC parity shards ONLY when loss > 0% (0% loss completely bypassed above!).
        if parity_shards > 0 {
            if use_rs_fec {
                let _ = rs_encoder.encode_frame_with(
                    frame_seq,
                    &local_data,
                    stride,
                    fec_ratio,
                    |rs_hdr, parity_bytes| {
                        if rs_hdr
                            .encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])
                            .is_err()
                        {
                            return;
                        }
                        let off = UDP_ENVELOPE_HEADER_LEN + UDP_RS_FEC_HEADER_LEN;
                        tx_buf[off..off + parity_bytes.len()].copy_from_slice(parity_bytes);
                        let pt_len = UDP_RS_FEC_HEADER_LEN + parity_bytes.len();
                        let wire_len = tx_cipher.lock().ok().and_then(|mut c| {
                            c.seal_in_place(
                                UDP_MEDIA_MAGIC,
                                UdpPacketType::RsFecParity.as_u8(),
                                &mut tx_buf,
                                pt_len,
                            )
                            .ok()
                        });
                        if let Some(wlen) = wire_len {
                            let _ = socket.send_to(&tx_buf[..wlen], peer_addr);
                        }
                    },
                );
            } else {
                for p_idx in 0..parity_shards {
                    let Ok(fec_hdr): Result<FecParityHeader, _> =
                        FecStripeBuilder::build_parity_into(
                            frame_seq,
                            &local_data,
                            stride,
                            parity_shards,
                            p_idx,
                            &mut parity_buf,
                        )
                    else {
                        break;
                    };
                    if fec_hdr
                        .encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])
                        .is_err()
                    {
                        break;
                    }
                    let p_len = fec_hdr.parity_len as usize;
                    let off = UDP_ENVELOPE_HEADER_LEN + UDP_FEC_HEADER_LEN;
                    tx_buf[off..off + p_len].copy_from_slice(&parity_buf[..p_len]);
                    let pt_len = UDP_FEC_HEADER_LEN + p_len;

                    let wire_len = tx_cipher.lock().ok().and_then(|mut c| {
                        c.seal_in_place(
                            UDP_MEDIA_MAGIC,
                            UdpPacketType::FecParity.as_u8(),
                            &mut tx_buf,
                            pt_len,
                        )
                        .ok()
                    });
                    if let Some(wlen) = wire_len {
                        let _ = socket.send_to(&tx_buf[..wlen], peer_addr);
                    }
                }
            }
        }
    }
}

//! Encrypted Direct UDP Gaming Mode transport channels (`W2U` media + `W2I` binary input)
//! for both Host and Controller, built on `w2w-core::gaming_udp` and `w2w-proto::gaming`.
//!
//! Works identically across Windows, Linux, and macOS with zero heap allocations on the hot path.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use w2w_core::{
    handle_probe_ping, CompletedFrameMeta, DelayGradientCC, FecStripeBuilder, GamingCipher,
    GamingUdpSocket, HighResPacer, ReassemblyAction, RetransmitFrameMeta, UdpMediaReassembler,
    UdpRetransmitRing,
};
use w2w_proto::{
    FecParityHeader, FeedbackPacket, GamingInputOpcode, GamingInputPacket, MediaDataHeader,
    NackPacket, ProbePacket, UdpPacketType, FEEDBACK_FLAG_REQUEST_IDR, UDP_ENVELOPE_HEADER_LEN,
    UDP_FEC_HEADER_LEN, UDP_FEEDBACK_LEN, UDP_GCM_TAG_LEN, UDP_INPUT_MAGIC, UDP_INPUT_PAYLOAD_LEN,
    UDP_MAX_DATAGRAM_LEN, UDP_MAX_SHARD_PAYLOAD, UDP_MEDIA_DATA_HEADER_LEN, UDP_MEDIA_MAGIC,
    UDP_PROBE_LEN,
};

use crate::logger::log_info;
use crate::platform::{set_gaming_thread_priority, InputInjector};

/// Live congestion & link telemetry from the Host Gaming UDP channel.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostUdpTelemetry {
    pub target_bitrate_kbps: u32,
    pub loss_permille: u16,
    pub rtt_us: u64,
}

/// Live link telemetry from the Controller Gaming UDP channel.
#[derive(Debug, Clone, Copy, Default)]
pub struct CtrlUdpTelemetry {
    pub rtt_ms: Option<u32>,
    pub bitrate_kbps: f32,
    pub loss_permille: u16,
}

struct SharedHostCc {
    target_bitrate_kbps: AtomicU32,
    fec_ratio_x1000: AtomicU32,
    pacing_us: AtomicU32,
    loss_permille: AtomicU16,
    rtt_us: AtomicU64,
}

/// Host-side encrypted Gaming Mode UDP channel:
/// - TX: zero-alloc `W2U` media sharding + striped XOR FEC + 8-frame `UdpRetransmitRing` + `HighResPacer`.
/// - RX thread (`THREAD_PRIORITY_HIGHEST`): lock-free `HostConsentGuard` `W2I` binary input injection,
///   O(1) selective NACK retransmission, and 50Hz `DelayGradientCC` bitrate/FEC control.
pub struct HostGamingUdpChannel {
    socket: UdpSocket,
    peer_addr: SocketAddr,
    tx_cipher: Arc<Mutex<GamingCipher>>,
    retransmit_ring: Arc<Mutex<UdpRetransmitRing>>,
    fec_builder: FecStripeBuilder,
    pacer: HighResPacer,
    cc: Arc<SharedHostCc>,
    stop: Arc<AtomicBool>,
    rx_thread: Option<JoinHandle<()>>,
    tx_buf: [u8; UDP_MAX_DATAGRAM_LEN],
    parity_buf: [u8; UDP_MAX_SHARD_PAYLOAD],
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
        let rx_sock = socket
            .try_clone()
            .map_err(|e| format!("Host UDP try_clone failed: {e}"))?;
        let _ = rx_sock.set_nonblocking(false);
        let _ = rx_sock.set_read_timeout(Some(Duration::from_millis(50)));

        let tx_cipher = Arc::new(Mutex::new(tx_cipher));
        let retransmit_ring = Arc::new(Mutex::new(UdpRetransmitRing::new()));
        let cc = Arc::new(SharedHostCc {
            target_bitrate_kbps: AtomicU32::new(initial_bitrate_kbps.clamp(4_000, 80_000)),
            fec_ratio_x1000: AtomicU32::new(0),
            pacing_us: AtomicU32::new(150),
            loss_permille: AtomicU16::new(0),
            rtt_us: AtomicU64::new(1_000),
        });
        let stop = Arc::new(AtomicBool::new(false));

        let t_tx_cipher = Arc::clone(&tx_cipher);
        let t_ring = Arc::clone(&retransmit_ring);
        let t_cc = Arc::clone(&cc);
        let t_stop = Arc::clone(&stop);
        let t_sock = rx_sock;

        let rx_thread = thread::Builder::new()
            .name("w2w-host-udp-rx".into())
            .spawn(move || {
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
                                    if let (Ok(ring), Ok(mut cipher)) =
                                        (t_ring.lock(), t_tx_cipher.lock())
                                    {
                                        for &shard_idx in nack.missing_slice() {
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
                                                    let plen = UDP_MEDIA_DATA_HEADER_LEN
                                                        + shard_bytes.len();
                                                    if let Ok(wlen) = cipher.seal_in_place(
                                                        UDP_MEDIA_MAGIC,
                                                        UdpPacketType::MediaData.as_u8(),
                                                        &mut nack_tx_buf,
                                                        plen,
                                                    ) {
                                                        let _ =
                                                            t_sock.send_to(&nack_tx_buf[..wlen], from);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            UdpPacketType::Feedback => {
                                if let Ok(fb) = FeedbackPacket::decode(pt) {
                                    if fb.requests_idr() {
                                        keyframe_requested.store(true, Ordering::Release);
                                    }
                                    let now_us = now_unix_us();
                                    let rtt_us = if fb.echoed_ts_us > 0 && now_us >= fb.echoed_ts_us {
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
                            UdpPacketType::ProbePing => {
                                if pt_len >= UDP_PROBE_LEN {
                                    if let Ok(ping) = ProbePacket::decode(pt) {
                                        if let Ok(mut cipher) = t_tx_cipher.lock() {
                                            let _ = handle_probe_ping(
                                                &t_sock,
                                                from,
                                                ping,
                                                &mut cipher,
                                            );
                                        }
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
                "HostGamingUdpChannel active (peer={peer_addr}, init_bitrate={} kbps)",
                initial_bitrate_kbps
            ),
        );

        Ok(Self {
            socket,
            peer_addr,
            tx_cipher,
            retransmit_ring,
            fec_builder: FecStripeBuilder::new(),
            pacer: HighResPacer::new(),
            cc,
            stop,
            rx_thread: Some(rx_thread),
            tx_buf: [0u8; UDP_MAX_DATAGRAM_LEN],
            parity_buf: [0u8; UDP_MAX_SHARD_PAYLOAD],
        })
    }

    pub fn telemetry(&self) -> HostUdpTelemetry {
        HostUdpTelemetry {
            target_bitrate_kbps: self.cc.target_bitrate_kbps.load(Ordering::Relaxed),
            loss_permille: self.cc.loss_permille.load(Ordering::Relaxed),
            rtt_us: self.cc.rtt_us.load(Ordering::Relaxed),
        }
    }

    /// Shard, optionally FEC-protect, AES-128-GCM encrypt in place, and transmit one encoded video
    /// frame over `W2U` UDP with zero heap allocations.
    #[allow(clippy::too_many_arguments)]
    pub fn send_encoded_frame(
        &mut self,
        frame_seq: u32,
        codec: u8,
        flags: u8,
        width: u16,
        height: u16,
        timestamp_us: u64,
        data: &[u8],
    ) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let stride = UDP_MAX_SHARD_PAYLOAD;
        let data_shards = data.len().div_ceil(stride);
        if data_shards > 1024 {
            return Err(format!("encoded frame too large for UDP ({data_shards} shards)"));
        }

        let fec_ratio = self.cc.fec_ratio_x1000.load(Ordering::Relaxed) as f32 / 1000.0;
        let parity_shards = FecStripeBuilder::compute_parity_count(data_shards, fec_ratio);
        let pacing_us = self.cc.pacing_us.load(Ordering::Relaxed) as u64;

        // Store frame in O(1) 8-frame retransmit ring for <4ms selective NACK replies.
        if let Ok(mut ring) = self.retransmit_ring.lock() {
            ring.store_frame(
                RetransmitFrameMeta {
                    frame_seq,
                    codec,
                    flags,
                    width,
                    height,
                    timestamp_us,
                    stride_len: stride as u16,
                    parity_shards: parity_shards as u16,
                },
                data,
            );
        }

        // Send all data shards.
        let pace_burst = data_shards > 12;
        for shard_idx in 0..data_shards {
            let start = shard_idx * stride;
            let end = (start + stride).min(data.len());
            let chunk = &data[start..end];
            let hdr = MediaDataHeader {
                frame_seq,
                shard_idx: shard_idx as u16,
                data_shards: data_shards as u16,
                parity_shards: parity_shards as u16,
                codec,
                flags,
                width,
                height,
                timestamp_us,
                shard_len: chunk.len() as u16,
            };
            hdr.encode_into(&mut self.tx_buf[UDP_ENVELOPE_HEADER_LEN..])
                .map_err(|e| e.to_string())?;
            let off = UDP_ENVELOPE_HEADER_LEN + UDP_MEDIA_DATA_HEADER_LEN;
            self.tx_buf[off..off + chunk.len()].copy_from_slice(chunk);
            let pt_len = UDP_MEDIA_DATA_HEADER_LEN + chunk.len();

            let wire_len = {
                let mut cipher = self
                    .tx_cipher
                    .lock()
                    .map_err(|_| "tx_cipher lock poisoned".to_string())?;
                cipher
                    .seal_in_place(
                        UDP_MEDIA_MAGIC,
                        UdpPacketType::MediaData.as_u8(),
                        &mut self.tx_buf,
                        pt_len,
                    )
                    .map_err(|e| e.to_string())?
            };
            let _ = self.socket.send_to(&self.tx_buf[..wire_len], self.peer_addr);

            // Micro-pace large IDR bursts so home Wi-Fi/router queues never overflow.
            if pace_burst && (shard_idx & 3) == 3 && pacing_us > 0 {
                self.pacer.sleep_us((pacing_us * 2).min(400));
            }
        }

        // Send striped XOR FEC parity shards (0 on clean LAN; 15-25% under packet loss).
        for p_idx in 0..parity_shards {
            let fec_hdr: FecParityHeader = FecStripeBuilder::build_parity_into(
                frame_seq,
                data,
                stride,
                parity_shards,
                p_idx,
                &mut self.parity_buf,
            )
            .map_err(|e| e.to_string())?;
            fec_hdr
                .encode_into(&mut self.tx_buf[UDP_ENVELOPE_HEADER_LEN..])
                .map_err(|e| e.to_string())?;
            let p_len = fec_hdr.parity_len as usize;
            let off = UDP_ENVELOPE_HEADER_LEN + UDP_FEC_HEADER_LEN;
            self.tx_buf[off..off + p_len].copy_from_slice(&self.parity_buf[..p_len]);
            let pt_len = UDP_FEC_HEADER_LEN + p_len;

            let wire_len = {
                let mut cipher = self
                    .tx_cipher
                    .lock()
                    .map_err(|_| "tx_cipher lock poisoned".to_string())?;
                cipher
                    .seal_in_place(
                        UDP_MEDIA_MAGIC,
                        UdpPacketType::FecParity.as_u8(),
                        &mut self.tx_buf,
                        pt_len,
                    )
                    .map_err(|e| e.to_string())?
            };
            let _ = self.socket.send_to(&self.tx_buf[..wire_len], self.peer_addr);
        }

        let _ = &self.fec_builder;
        Ok(())
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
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

/// Thread-safe handle to transmit 24-byte encrypted `W2I` Gaming Input packets from Controller -> Host.
#[derive(Clone)]
pub struct CtrlGamingInputTx {
    inner: Arc<Mutex<CtrlUdpTxInner>>,
}

struct CtrlUdpTxInner {
    socket: UdpSocket,
    peer_addr: SocketAddr,
    tx_cipher: GamingCipher,
    buf: [u8; UDP_ENVELOPE_HEADER_LEN + UDP_INPUT_PAYLOAD_LEN + UDP_GCM_TAG_LEN],
}

impl CtrlGamingInputTx {
    /// Zero-allocation encrypted `W2I` UDP transmit (52 bytes on wire).
    pub fn send_input(&self, pkt: &GamingInputPacket) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "CtrlGamingInputTx lock poisoned".to_string())?;
        let CtrlUdpTxInner {
            socket,
            peer_addr,
            tx_cipher,
            buf,
        } = &mut *inner;
        pkt.encode_into(&mut buf[UDP_ENVELOPE_HEADER_LEN..])
            .map_err(|e| e.to_string())?;
        let wlen = tx_cipher
            .seal_in_place(
                UDP_INPUT_MAGIC,
                pkt.opcode().as_u8(),
                buf,
                UDP_INPUT_PAYLOAD_LEN,
            )
            .map_err(|e| e.to_string())?;
        socket
            .send_to(&buf[..wlen], *peer_addr)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn send_w2u(&self, ptype: UdpPacketType, payload: &[u8]) {
        if let Ok(mut inner) = self.inner.lock() {
            let mut pkt_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
            if payload.len() <= UDP_MAX_DATAGRAM_LEN - UDP_ENVELOPE_HEADER_LEN - UDP_GCM_TAG_LEN {
                pkt_buf[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + payload.len()]
                    .copy_from_slice(payload);
                if let Ok(wlen) = inner.tx_cipher.seal_in_place(
                    UDP_MEDIA_MAGIC,
                    ptype.as_u8(),
                    &mut pkt_buf,
                    payload.len(),
                ) {
                    let _ = inner.socket.send_to(&pkt_buf[..wlen], inner.peer_addr);
                }
            }
        }
    }
}

struct SharedCtrlTelemetry {
    rtt_us: AtomicU64,
    bitrate_kbps_x10: AtomicU32,
    loss_permille: AtomicU16,
}

/// Controller-side encrypted Gaming Mode UDP channel:
/// - RX thread: receives `W2U` media/FEC shards into 4-slot `UdpMediaReassembler`, emits <4ms NACKs
///   or >=4ms IDR requests + 50Hz `FeedbackPacket`, and delivers completed frames directly to callback.
/// - TX handle (`input_tx()`): sends 24-byte encrypted `W2I` binary input packets immediately.
pub struct CtrlGamingUdpChannel {
    input_tx: CtrlGamingInputTx,
    telemetry: Arc<SharedCtrlTelemetry>,
    stop: Arc<AtomicBool>,
    rx_thread: Option<JoinHandle<()>>,
}

impl CtrlGamingUdpChannel {
    pub fn start<F>(
        udp_socket: GamingUdpSocket,
        peer_addr: SocketAddr,
        tx_cipher: GamingCipher,
        mut rx_cipher: GamingCipher,
        initial_rtt_us: u64,
        mut on_frame: F,
    ) -> Result<Self, String>
    where
        F: FnMut(CompletedFrameMeta, &[u8]) + Send + 'static,
    {
        let socket = udp_socket.into_inner();
        let rx_sock = socket
            .try_clone()
            .map_err(|e| format!("Ctrl UDP try_clone failed: {e}"))?;
        let _ = rx_sock.set_nonblocking(false);
        let _ = rx_sock.set_read_timeout(Some(Duration::from_millis(20)));

        let input_tx = CtrlGamingInputTx {
            inner: Arc::new(Mutex::new(CtrlUdpTxInner {
                socket,
                peer_addr,
                tx_cipher,
                buf: [0u8; UDP_ENVELOPE_HEADER_LEN + UDP_INPUT_PAYLOAD_LEN + UDP_GCM_TAG_LEN],
            })),
        };
        let telemetry = Arc::new(SharedCtrlTelemetry {
            rtt_us: AtomicU64::new(initial_rtt_us),
            bitrate_kbps_x10: AtomicU32::new(0),
            loss_permille: AtomicU16::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));

        let t_tx = input_tx.clone();
        let t_tel = Arc::clone(&telemetry);
        let t_stop = Arc::clone(&stop);

        let rx_thread = thread::Builder::new()
            .name("w2w-ctrl-udp-rx".into())
            .spawn(move || {
                set_gaming_thread_priority(false);
                let mut reasm = UdpMediaReassembler::new();
                reasm.set_rtt_us(initial_rtt_us);
                let mut rx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
                let mut fb_buf = [0u8; UDP_FEEDBACK_LEN];
                let mut nack_buf = [0u8; 6 + 64];

                let mut last_fb = Instant::now();
                let mut last_frame_seq: u32 = 0;
                let mut last_echoed_ts_us: u64 = 0;
                let mut prev_send_ts: Option<u64> = None;
                let mut prev_recv_us: Option<u64> = None;
                let mut last_recv_delta_us: i32 = 0;
                let mut win_start = Instant::now();
                let mut win_bytes: usize = 0;
                let mut win_rx_pkts: u32 = 0;
                let mut win_lost_pkts: u32 = 0;
                let mut highest_pkt_seq: Option<u64> = None;
                let mut pending_idr = false;

                while !t_stop.load(Ordering::Relaxed) {
                    let recv_res = rx_sock.recv_from(&mut rx_buf);
                    if let Ok((n, from)) = recv_res {
                        if let Ok((env, pt_len)) = rx_cipher.open_in_place(&mut rx_buf, n) {
                            win_bytes += n;
                            win_rx_pkts += 1;
                            if let Some(high) = highest_pkt_seq {
                                if env.packet_seq > high + 1 {
                                    win_lost_pkts = win_lost_pkts
                                        .saturating_add((env.packet_seq - high - 1).min(64) as u32);
                                }
                                if env.packet_seq > high {
                                    highest_pkt_seq = Some(env.packet_seq);
                                }
                            } else {
                                highest_pkt_seq = Some(env.packet_seq);
                            }

                            if env.magic == UDP_MEDIA_MAGIC {
                                let pt = &rx_buf
                                    [UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + pt_len];
                                if let Ok(ptype) = UdpPacketType::try_from(env.packet_type) {
                                    match ptype {
                                        UdpPacketType::MediaData => {
                                            if let Ok(hdr) = MediaDataHeader::decode(pt) {
                                                let now_us = now_unix_us();
                                                if let (Some(ps), Some(pr)) =
                                                    (prev_send_ts, prev_recv_us)
                                                {
                                                    if hdr.timestamp_us > ps {
                                                        let d_send =
                                                            (hdr.timestamp_us - ps) as i64;
                                                        let d_recv =
                                                            now_us.saturating_sub(pr) as i64;
                                                        last_recv_delta_us = (d_recv - d_send)
                                                            .clamp(i32::MIN as i64, i32::MAX as i64)
                                                            as i32;
                                                    }
                                                }
                                                prev_send_ts = Some(hdr.timestamp_us);
                                                prev_recv_us = Some(now_us);
                                                last_echoed_ts_us = hdr.timestamp_us;

                                                let shard = &pt[UDP_MEDIA_DATA_HEADER_LEN..];
                                                let action = reasm.push_data_shard(&hdr, shard);
                                                handle_reasm_action(
                                                    action,
                                                    &mut reasm,
                                                    &mut last_frame_seq,
                                                    &mut pending_idr,
                                                    &t_tx,
                                                    &mut nack_buf,
                                                    &mut on_frame,
                                                );
                                            }
                                        }
                                        UdpPacketType::FecParity => {
                                            if let Ok(hdr) = FecParityHeader::decode(pt) {
                                                let parity = &pt[UDP_FEC_HEADER_LEN..];
                                                let action = reasm.push_fec_parity(&hdr, parity);
                                                handle_reasm_action(
                                                    action,
                                                    &mut reasm,
                                                    &mut last_frame_seq,
                                                    &mut pending_idr,
                                                    &t_tx,
                                                    &mut nack_buf,
                                                    &mut on_frame,
                                                );
                                            }
                                        }
                                        UdpPacketType::ProbePing => {
                                            if pt_len >= UDP_PROBE_LEN {
                                                if let Ok(ping) = ProbePacket::decode(pt) {
                                                    if let Ok(mut inner) = t_tx.inner.lock() {
                                                        let _ = handle_probe_ping(
                                                            &rx_sock,
                                                            from,
                                                            ping,
                                                            &mut inner.tx_cipher,
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }

                    // 50Hz (20ms) receiver feedback & telemetry update.
                    if pending_idr || last_fb.elapsed() >= Duration::from_millis(20) {
                        last_fb = Instant::now();
                        let elapsed_s = win_start.elapsed().as_secs_f32().max(0.02);
                        let kbps = (win_bytes as f32 * 8.0 / 1000.0) / elapsed_s;
                        let total_expected = win_rx_pkts.saturating_add(win_lost_pkts);
                        let loss_pm = if total_expected > 0 {
                            ((win_lost_pkts as u64 * 1000) / total_expected as u64).min(1000) as u16
                        } else {
                            0
                        };
                        if win_start.elapsed() >= Duration::from_millis(250) {
                            t_tel
                                .bitrate_kbps_x10
                                .store((kbps * 10.0).round() as u32, Ordering::Relaxed);
                            t_tel.loss_permille.store(loss_pm, Ordering::Relaxed);
                            win_start = Instant::now();
                            win_bytes = 0;
                            win_rx_pkts = 0;
                            win_lost_pkts = 0;
                        }
                        let fb = FeedbackPacket {
                            last_frame_seq,
                            echoed_ts_us: last_echoed_ts_us,
                            recv_delta_us: last_recv_delta_us,
                            loss_permille: loss_pm,
                            recv_bitrate_kbps: kbps.round() as u32,
                            flags: if pending_idr {
                                FEEDBACK_FLAG_REQUEST_IDR
                            } else {
                                0
                            },
                        };
                        pending_idr = false;
                        if fb.encode_into(&mut fb_buf).is_ok() {
                            t_tx.send_w2u(UdpPacketType::Feedback, &fb_buf);
                        }
                        reasm.set_rtt_us(t_tel.rtt_us.load(Ordering::Relaxed));
                    }
                }
            })
            .map_err(|e| format!("failed spawning w2w-ctrl-udp-rx: {e}"))?;

        log_info(
            "gaming_udp",
            format!(
                "CtrlGamingUdpChannel active (peer={peer_addr}, init_rtt={}us)",
                initial_rtt_us
            ),
        );

        Ok(Self {
            input_tx,
            telemetry,
            stop,
            rx_thread: Some(rx_thread),
        })
    }

    pub fn input_tx(&self) -> CtrlGamingInputTx {
        self.input_tx.clone()
    }

    pub fn update_rtt_us(&self, rtt_us: u64) {
        self.telemetry.rtt_us.store(rtt_us, Ordering::Relaxed);
    }

    pub fn telemetry(&self) -> CtrlUdpTelemetry {
        let rtt_us = self.telemetry.rtt_us.load(Ordering::Relaxed);
        CtrlUdpTelemetry {
            rtt_ms: if rtt_us > 0 {
                Some(((rtt_us + 500) / 1000) as u32)
            } else {
                None
            },
            bitrate_kbps: self.telemetry.bitrate_kbps_x10.load(Ordering::Relaxed) as f32 / 10.0,
            loss_permille: self.telemetry.loss_permille.load(Ordering::Relaxed),
        }
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.rx_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for CtrlGamingUdpChannel {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn handle_reasm_action<F>(
    action: ReassemblyAction,
    reasm: &mut UdpMediaReassembler,
    last_frame_seq: &mut u32,
    pending_idr: &mut bool,
    tx: &CtrlGamingInputTx,
    nack_buf: &mut [u8],
    on_frame: &mut F,
) where
    F: FnMut(CompletedFrameMeta, &[u8]),
{
    match action {
        ReassemblyAction::Completed(slot) => {
            if let (Some(meta), Some(bytes)) = (reasm.frame_meta(slot), reasm.frame_bytes(slot)) {
                *last_frame_seq = meta.frame_seq;
                on_frame(meta, bytes);
            }
            reasm.release_slot(slot);
        }
        ReassemblyAction::SendNack(nack) => {
            if let Ok(len) = nack.encode_into(nack_buf) {
                tx.send_w2u(UdpPacketType::Nack, &nack_buf[..len]);
            }
        }
        ReassemblyAction::RequestIdr => {
            *pending_idr = true;
        }
        ReassemblyAction::Pending => {}
    }
}

pub fn now_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use w2w_core::{derive_gaming_keys, probe_udp_peer, GamingKeypair, HostConsentGuard};
    use w2w_proto::{
        AndroidNavButton, Platform, PointerAction, VideoCodec, FRAME_FLAG_GAMING_MODE,
        FRAME_FLAG_KEYFRAME,
    };

    struct RecordingInjector {
        received: Arc<Mutex<Vec<GamingInputPacket>>>,
    }

    impl InputInjector for RecordingInjector {
        fn inject_pointer(
            &mut self,
            _: PointerAction,
            _: f32,
            _: f32,
            _: u8,
            _: f32,
        ) -> Result<(), crate::platform::PlatformError> {
            Ok(())
        }
        fn inject_key(
            &mut self,
            _: u32,
            _: bool,
            _: u8,
        ) -> Result<(), crate::platform::PlatformError> {
            Ok(())
        }
        fn inject_android_nav(
            &mut self,
            _: AndroidNavButton,
        ) -> Result<(), crate::platform::PlatformError> {
            Ok(())
        }
        fn inject_gaming_input(
            &mut self,
            pkt: &GamingInputPacket,
        ) -> Result<(), crate::platform::PlatformError> {
            self.received.lock().unwrap().push(*pkt);
            Ok(())
        }
        fn backend_name(&self) -> &'static str {
            "recording-test"
        }
    }

    #[test]
    fn gaming_udp_channels_full_loopback_media_and_consent_guarded_input() {
        let host_kp = GamingKeypair::generate();
        let ctrl_kp = GamingKeypair::generate();
        let shared = host_kp.diffie_hellman(&ctrl_kp.public_key_sec1()).unwrap();
        let keys = derive_gaming_keys(
            &shared,
            "4829",
            &host_kp.public_key_sec1(),
            &ctrl_kp.public_key_sec1(),
        );
        let (mut host_tx, mut host_rx) = keys.host_ciphers();
        let (mut ctrl_tx, mut ctrl_rx) = keys.controller_ciphers();

        let host_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let ctrl_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let host_addr = host_sock.local_addr().unwrap();
        let ctrl_addr = ctrl_sock.local_addr().unwrap();

        let host_probe_sock = host_sock.inner().try_clone().unwrap();
        let h_probe = thread::spawn(move || {
            probe_udp_peer(&host_probe_sock, ctrl_addr, &mut host_tx, &mut host_rx, 250)
                .map(|rtt| (rtt, host_tx, host_rx))
        });
        let ctrl_rtt =
            probe_udp_peer(ctrl_sock.inner(), host_addr, &mut ctrl_tx, &mut ctrl_rx, 250).unwrap();
        let (_host_rtt, host_tx, host_rx) = h_probe.join().unwrap().unwrap();

        let mut guard = HostConsentGuard::new();
        guard.arm_listening().unwrap();
        let auth_flag = guard.authorized_flag();
        let received_inputs = Arc::new(Mutex::new(Vec::new()));
        let inj: Arc<Mutex<Option<Box<dyn InputInjector>>>> = Arc::new(Mutex::new(Some(Box::new(
            RecordingInjector {
                received: Arc::clone(&received_inputs),
            },
        ))));
        let kf_req = Arc::new(AtomicBool::new(false));

        let mut host_chan = HostGamingUdpChannel::start(
            host_sock,
            ctrl_addr,
            host_tx,
            host_rx,
            25_000,
            Arc::clone(&auth_flag),
            inj,
            Arc::clone(&kf_req),
        )
        .unwrap();

        let (frame_tx, frame_rx) = mpsc::channel::<(CompletedFrameMeta, Vec<u8>)>();
        let mut ctrl_chan = CtrlGamingUdpChannel::start(
            ctrl_sock,
            host_addr,
            ctrl_tx,
            ctrl_rx,
            ctrl_rtt,
            move |meta, bytes| {
                let _ = frame_tx.send((meta, bytes.to_vec()));
            },
        )
        .unwrap();

        // 1. Before local user approval: W2I input MUST be blocked by lock-free HostConsentGuard!
        let input_tx = ctrl_chan.input_tx();
        let rel_pkt = GamingInputPacket::MouseRel {
            input_seq: 1,
            ts_us_low: 100,
            dx: 42,
            dy: -17,
            buttons_mask: 1,
            changed_mask: 1,
            wheel_v: 0,
            wheel_h: 0,
        };
        input_tx.send_input(&rel_pkt).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(
            received_inputs.lock().unwrap().is_empty(),
            "unauthorized W2I gaming input must be dropped"
        );

        // 2. Approve session via HostConsentGuard -> W2I input immediately delivered!
        guard
            .submit_remote_request("sess-1", "Ctrl", Platform::Windows, "4829")
            .unwrap();
        guard.confirm_by_local_user("sess-1", "4829").unwrap();
        assert!(guard.is_authorized_fast());

        let rel_pkt2 = GamingInputPacket::MouseRel {
            input_seq: 2,
            ts_us_low: 200,
            dx: 12,
            dy: 34,
            buttons_mask: 0,
            changed_mask: 1,
            wheel_v: 120,
            wheel_h: 0,
        };
        input_tx.send_input(&rel_pkt2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while received_inputs.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(received_inputs.lock().unwrap().as_slice(), &[rel_pkt2]);

        // 3. Multi-shard W2U encrypted video frame transfer & reassembly!
        let payload: Vec<u8> = (0..12_345).map(|i| (i % 251) as u8).collect();
        host_chan
            .send_encoded_frame(
                1,
                VideoCodec::H264.as_u8(),
                FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
                1920,
                1080,
                now_unix_us(),
                &payload,
            )
            .unwrap();

        let (meta, got_bytes) = frame_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected reassembled W2U frame");
        assert_eq!(meta.frame_seq, 1);
        assert_eq!(meta.width, 1920);
        assert_eq!(meta.height, 1080);
        assert_eq!(got_bytes, payload);

        ctrl_chan.shutdown();
        host_chan.shutdown();
    }
}

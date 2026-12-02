//! Host-side encrypted Gaming Mode UDP channel (`W2U` video/FEC/audio TX + `W2I`/NACK/Feedback RX).

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_core::{
    handle_probe_ping, DelayGradientCC, FecStripeBuilder, GamingCipher, GamingUdpSocket,
    HighResPacer, RetransmitFrameMeta, UdpRetransmitRing,
};
use w2w_proto::{
    AudioFrame, FecParityHeader, FeedbackPacket, GamingInputOpcode, GamingInputPacket,
    MediaDataHeader, NackPacket, ProbePacket, UdpPacketType, AUDIO_FRAME_HEADER_LEN,
    UDP_ENVELOPE_HEADER_LEN, UDP_FEC_HEADER_LEN, UDP_INPUT_MAGIC, UDP_MAX_DATAGRAM_LEN,
    UDP_MAX_PLAINTEXT_LEN, UDP_MAX_SHARD_PAYLOAD, UDP_MEDIA_DATA_HEADER_LEN, UDP_MEDIA_MAGIC,
    UDP_PROBE_LEN,
};

use super::HostUdpTelemetry;
use crate::logger::log_info;
use crate::platform::{set_gaming_thread_priority, InputInjector};

struct SharedHostCc {
    target_bitrate_kbps: AtomicU32,
    fec_ratio_x1000: AtomicU32,
    pacing_us: AtomicU32,
    loss_permille: AtomicU16,
    rtt_us: AtomicU64,
}

/// Host-side encrypted Gaming Mode UDP channel:
/// - TX: zero-alloc `W2U` video sharding + striped XOR FEC + 8-frame `UdpRetransmitRing` + `HighResPacer`
///   plus single-datagram encrypted `W2U AudioData` frames.
/// - RX thread (`THREAD_PRIORITY_HIGHEST`): lock-free `HostConsentGuard` `W2I` binary input injection,
///   lock-scoped selective NACK retransmission, and 50Hz monotonic `DelayGradientCC` control.
pub struct HostGamingUdpChannel {
    socket: UdpSocket,
    peer_addr: SocketAddr,
    session_start: Instant,
    tx_cipher: Arc<Mutex<GamingCipher>>,
    retransmit_ring: Arc<Mutex<UdpRetransmitRing>>,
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

        let session_start = Instant::now();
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
                                    for &shard_idx in nack.missing_slice() {
                                        // 1. Copy shard out of retransmit ring, then DROP ring lock immediately.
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

                                        // 2. Seal datagram, then DROP tx_cipher lock BEFORE socket send_to!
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
                                    // Monotonic session-local microsecond clock (immune to NTP wall-clock jumps).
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
                "HostGamingUdpChannel active (peer={peer_addr}, init_bitrate={initial_bitrate_kbps} kbps)"
            ),
        );

        Ok(Self {
            socket,
            peer_addr,
            session_start,
            tx_cipher,
            retransmit_ring,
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
        _timestamp_us: u64,
        data: &[u8],
    ) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        let stride = UDP_MAX_SHARD_PAYLOAD;
        let data_shards = data.len().div_ceil(stride);
        if data_shards > 1024 {
            return Err(format!(
                "encoded frame too large for UDP ({data_shards} shards)"
            ));
        }

        // Stamp monotonic session-local microsecond clock (matched with Feedback echoed_ts_us).
        let timestamp_us = self.session_start.elapsed().as_micros() as u64;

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
            let _ = self
                .socket
                .send_to(&self.tx_buf[..wire_len], self.peer_addr);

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
            let _ = self
                .socket
                .send_to(&self.tx_buf[..wire_len], self.peer_addr);
        }

        Ok(())
    }

    /// Pack a 20-byte `AudioFrameHeader` + payload into a single encrypted `W2U AudioData` (`0x07`)
    /// UDP datagram with zero heap allocations.
    pub fn send_audio_frame(&mut self, frame: &AudioFrame) -> Result<(), String> {
        let pt_len = AUDIO_FRAME_HEADER_LEN + frame.payload.len();
        if pt_len > UDP_MAX_PLAINTEXT_LEN {
            return Err(format!(
                "audio frame ({pt_len} bytes) exceeds UDP_MAX_PLAINTEXT_LEN ({UDP_MAX_PLAINTEXT_LEN})"
            ));
        }
        frame
            .header
            .encode_into(&mut self.tx_buf[UDP_ENVELOPE_HEADER_LEN..])
            .map_err(|e| e.to_string())?;
        let off = UDP_ENVELOPE_HEADER_LEN + AUDIO_FRAME_HEADER_LEN;
        self.tx_buf[off..off + frame.payload.len()].copy_from_slice(&frame.payload);

        let wire_len = {
            let mut cipher = self
                .tx_cipher
                .lock()
                .map_err(|_| "tx_cipher lock poisoned".to_string())?;
            cipher
                .seal_in_place(
                    UDP_MEDIA_MAGIC,
                    UdpPacketType::AudioData.as_u8(),
                    &mut self.tx_buf,
                    pt_len,
                )
                .map_err(|e| e.to_string())?
        };
        self.socket
            .send_to(&self.tx_buf[..wire_len], self.peer_addr)
            .map_err(|e| format!("send_audio_frame UDP send_to failed: {e}"))?;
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

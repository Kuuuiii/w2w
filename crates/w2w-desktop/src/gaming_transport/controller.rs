//! Controller-side encrypted Gaming Mode UDP channel (`W2U` video/FEC/audio RX + `W2I` input TX).

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_core::{
    handle_probe_ping, CompletedFrameMeta, GamingCipher, GamingUdpSocket, ReassemblyAction,
    UdpMediaReassembler,
};
use w2w_proto::{
    AudioFrame, FecParityHeader, FeedbackPacket, FrameTelemetryPacket, GamingInputPacket,
    MediaDataHeader, ProbePacket, RsFecParityHeader, UdpPacketType, FEEDBACK_FLAG_REQUEST_IDR,
    UDP_ENVELOPE_HEADER_LEN, UDP_FEC_HEADER_LEN, UDP_FEEDBACK_LEN, UDP_GCM_TAG_LEN,
    UDP_INPUT_MAGIC, UDP_INPUT_PAYLOAD_LEN, UDP_MAX_DATAGRAM_LEN, UDP_MEDIA_DATA_HEADER_LEN,
    UDP_MEDIA_MAGIC, UDP_PROBE_LEN, UDP_RS_FEC_HEADER_LEN,
};

use super::CtrlUdpTelemetry;
use crate::logger::{log_info, log_warn};
use crate::platform::{enter_gaming_mmcss, set_gaming_thread_priority};

/// EWMA smoothing factor for receiver-side inter-frame delay delta (`0.85 * prev + 0.15 * sample`).
const RECV_DELTA_EWMA_OLD: f64 = 0.85;
const RECV_DELTA_EWMA_NEW: f64 = 0.15;

/// Send a lightweight `ProbePing` every 25 feedback ticks (25 × 20 ms = 500 ms) to keep RTT fresh.
const RTT_PROBE_INTERVAL_TICKS: u32 = 25;

/// Update the receiver delay-delta EWMA (`0.85 / 0.15`) so single OS scheduling jitter spikes
/// do not falsely trigger aggressive Host bitrate backoff.
#[inline]
fn update_recv_delta_ewma(prev_ewma: f64, raw_delta_us: i64) -> (f64, i32) {
    let clamped_sample = raw_delta_us.clamp(i32::MIN as i64, i32::MAX as i64) as f64;
    let next = prev_ewma * RECV_DELTA_EWMA_OLD + clamped_sample * RECV_DELTA_EWMA_NEW;
    let rounded = next.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    (next, rounded)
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
    host_capture_us: AtomicU16,
    host_encode_us: AtomicU16,
    host_queue_us: AtomicU16,
    host_enc_bitrate_kbps: AtomicU32,
}

/// Controller-side encrypted Gaming Mode UDP channel:
/// - RX thread: receives `W2U` media/FEC shards into 4-slot `UdpMediaReassembler`, emits <4ms NACKs
///   or >=4ms IDR requests + 50Hz monotonic `FeedbackPacket`, delivers completed video frames to
///   `on_frame` and `W2U AudioData` packets to `on_audio_frame`.
/// - TX handle (`input_tx()`): sends 24-byte encrypted `W2I` binary input packets immediately.
pub struct CtrlGamingUdpChannel {
    input_tx: CtrlGamingInputTx,
    telemetry: Arc<SharedCtrlTelemetry>,
    stop: Arc<AtomicBool>,
    rx_thread: Option<JoinHandle<()>>,
}

impl CtrlGamingUdpChannel {
    pub fn start<F, A>(
        udp_socket: GamingUdpSocket,
        peer_addr: SocketAddr,
        tx_cipher: GamingCipher,
        mut rx_cipher: GamingCipher,
        initial_rtt_us: u64,
        mut on_frame: F,
        mut on_audio_frame: A,
    ) -> Result<Self, String>
    where
        F: FnMut(CompletedFrameMeta, &[u8]) + Send + 'static,
        A: FnMut(AudioFrame) + Send + 'static,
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
            host_capture_us: AtomicU16::new(0),
            host_encode_us: AtomicU16::new(0),
            host_queue_us: AtomicU16::new(0),
            host_enc_bitrate_kbps: AtomicU32::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));

        let t_tx = input_tx.clone();
        let t_tel = Arc::clone(&telemetry);
        let t_stop = Arc::clone(&stop);

        let rx_thread = thread::Builder::new()
            .name("w2w-ctrl-udp-rx".into())
            .spawn(move || {
                let _mmcss = enter_gaming_mmcss();
                set_gaming_thread_priority(false);
                let session_start = Instant::now();
                let mut reasm = UdpMediaReassembler::new();
                reasm.set_rtt_us(initial_rtt_us);
                let mut rx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
                let mut fb_buf = [0u8; UDP_FEEDBACK_LEN];
                let mut nack_buf = [0u8; 6 + 64];
                let mut probe_buf = [0u8; UDP_PROBE_LEN];
                let mut last_unknown_warn: Option<Instant> = None;

                let mut last_fb = Instant::now();
                let mut fb_tick_count: u32 = 0;
                let mut probe_nonce_seq: u64 = 1;
                let mut pending_probe_nonce: Option<u64> = None;
                let mut last_frame_seq: u32 = 0;
                let mut last_echoed_ts_us: u64 = 0;
                let mut prev_send_ts: Option<u64> = None;
                let mut prev_recv_us: Option<u64> = None;
                let mut ewma_recv_delta_us: f64 = 0.0;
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
                                                // Monotonic session-local receive clock.
                                                let now_us =
                                                    session_start.elapsed().as_micros() as u64;
                                                if let (Some(ps), Some(pr)) =
                                                    (prev_send_ts, prev_recv_us)
                                                {
                                                    if hdr.timestamp_us > ps {
                                                        let d_send = (hdr.timestamp_us - ps) as i64;
                                                        let d_recv =
                                                            now_us.saturating_sub(pr) as i64;
                                                        let (next_ewma, rounded) =
                                                            update_recv_delta_ewma(
                                                                ewma_recv_delta_us,
                                                                d_recv - d_send,
                                                            );
                                                        ewma_recv_delta_us = next_ewma;
                                                        last_recv_delta_us = rounded;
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
                                        UdpPacketType::RsFecParity => {
                                            if let Ok(hdr) = RsFecParityHeader::decode(pt) {
                                                let parity = &pt[UDP_RS_FEC_HEADER_LEN..];
                                                let action = reasm.push_rs_fec_parity(&hdr, parity);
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
                                        UdpPacketType::FrameTelemetry => {
                                            if let Ok(ft) = FrameTelemetryPacket::decode(pt) {
                                                t_tel
                                                    .host_capture_us
                                                    .store(ft.capture_us, Ordering::Relaxed);
                                                t_tel
                                                    .host_encode_us
                                                    .store(ft.encode_us, Ordering::Relaxed);
                                                t_tel
                                                    .host_queue_us
                                                    .store(ft.host_queue_us, Ordering::Relaxed);
                                                t_tel
                                                    .host_enc_bitrate_kbps
                                                    .store(ft.enc_bitrate_kbps, Ordering::Relaxed);
                                            }
                                        }
                                        UdpPacketType::AudioData => {
                                            if let Ok(audio_frame) = AudioFrame::decode(pt) {
                                                on_audio_frame(audio_frame);
                                            }
                                        }
                                        UdpPacketType::ProbePing if pt_len >= UDP_PROBE_LEN => {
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
                                        UdpPacketType::ProbePong if pt_len >= UDP_PROBE_LEN => {
                                            if let Ok(pong) = ProbePacket::decode(pt) {
                                                if pending_probe_nonce == Some(pong.nonce) {
                                                    let now_us =
                                                        session_start.elapsed().as_micros() as u64;
                                                    let sample_rtt_us = now_us
                                                        .saturating_sub(pong.sent_us)
                                                        .min(5_000_000);
                                                    let prev_rtt =
                                                        t_tel.rtt_us.load(Ordering::Relaxed);
                                                    let smoothed_rtt = if prev_rtt == 0 {
                                                        sample_rtt_us
                                                    } else {
                                                        (prev_rtt * 3 + sample_rtt_us) / 4
                                                    };
                                                    t_tel
                                                        .rtt_us
                                                        .store(smoothed_rtt, Ordering::Relaxed);
                                                    reasm.set_rtt_us(smoothed_rtt);
                                                    pending_probe_nonce = None;
                                                }
                                            }
                                        }
                                        other => {
                                            // Silently drop unnegotiated W2U packet types (rate-limited log; NEVER disconnect).
                                            let allow_log = last_unknown_warn.is_none_or(|t| {
                                                t.elapsed() >= Duration::from_secs(5)
                                            });
                                            if allow_log {
                                                last_unknown_warn = Some(Instant::now());
                                                log_warn(
                                                    "gaming_udp",
                                                    format!(
                                                        "Dropping unhandled W2U packet type {other:?} (0x{:02X})",
                                                        env.packet_type
                                                    ),
                                                );
                                            }
                                        }
                                    }
                                } else {
                                    // Silently drop unknown future W2U packet types (rate-limited log; NEVER disconnect).
                                    let allow_log = last_unknown_warn
                                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
                                    if allow_log {
                                        last_unknown_warn = Some(Instant::now());
                                        log_warn(
                                            "gaming_udp",
                                            format!(
                                                "Dropping unknown W2U packet type 0x{:02X}",
                                                env.packet_type
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }

                    // 50Hz (20ms) receiver feedback, telemetry update, and 500ms periodic RTT probe.
                    let periodic_tick = last_fb.elapsed() >= Duration::from_millis(20);
                    if pending_idr || periodic_tick {
                        if periodic_tick {
                            last_fb = Instant::now();
                            fb_tick_count = fb_tick_count.wrapping_add(1);
                            if fb_tick_count >= RTT_PROBE_INTERVAL_TICKS {
                                fb_tick_count = 0;
                                let nonce = probe_nonce_seq;
                                probe_nonce_seq = probe_nonce_seq.wrapping_add(1).max(1);
                                let ping = ProbePacket {
                                    nonce,
                                    sent_us: session_start.elapsed().as_micros() as u64,
                                };
                                if ping.encode_into(&mut probe_buf).is_ok() {
                                    pending_probe_nonce = Some(nonce);
                                    t_tx.send_w2u(UdpPacketType::ProbePing, &probe_buf);
                                }
                            }
                        }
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
            format!("CtrlGamingUdpChannel active (peer={peer_addr}, init_rtt={initial_rtt_us}us)"),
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
            host_capture_us: self.telemetry.host_capture_us.load(Ordering::Relaxed),
            host_encode_us: self.telemetry.host_encode_us.load(Ordering::Relaxed),
            host_queue_us: self.telemetry.host_queue_us.load(Ordering::Relaxed),
            host_enc_bitrate_kbps: self.telemetry.host_enc_bitrate_kbps.load(Ordering::Relaxed),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recv_delta_ewma_dampens_single_jitter_spike_and_tracks_sustained_queue() {
        // Single 6000 us OS scheduling spike should NOT breach the 2000 us congestion threshold!
        let (ewma1, out1) = update_recv_delta_ewma(0.0, 6_000);
        assert_eq!(out1, 900);
        assert!(out1 < w2w_core::DelayGradientCC::DELAY_GRADIENT_THRESHOLD_US);

        // Following normal 0 us frame decays back down cleanly.
        let (ewma2, out2) = update_recv_delta_ewma(ewma1, 0);
        assert_eq!(out2, 765);
        assert!(ewma2 < ewma1);

        // Sustained 5000 us queueing ramps smoothly above 2000 us within a few frames.
        let mut cur = 0.0;
        let mut last = 0;
        for _ in 0..5 {
            let (next, rounded) = update_recv_delta_ewma(cur, 5_000);
            cur = next;
            last = rounded;
        }
        assert!(
            last > w2w_core::DelayGradientCC::DELAY_GRADIENT_THRESHOLD_US,
            "expected sustained queue to exceed 2000us, got {last}us"
        );
    }
}

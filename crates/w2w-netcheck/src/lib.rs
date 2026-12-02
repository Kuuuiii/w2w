//! Core probe and sustained UDP steady-state benchmark engine for `w2w-netcheck`.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use w2w_core::{
    diagnose_single_endpoint, AddressKind, LocalInterfaceInfo, OverlayScanner, StunClient,
    StunProbeReport,
};
use w2w_proto::{DiagnosticTriplet, NetworkProfile, Platform};

const PACKET_MAGIC: [u8; 4] = *b"W2NC";
const KIND_PUNCH: u8 = 1;
const KIND_PUNCH_ACK: u8 = 2;
const KIND_DATA: u8 = 3;
const KIND_DATA_ACK: u8 = 4;
const KIND_FIN: u8 = 5;
const KIND_FIN_ACK: u8 = 6;

const HEADER_LEN: usize = 21; // 4 magic + 1 kind + 4 seq + 4 frame_id + 8 sent_us
const MAX_UDP_PAYLOAD: usize = 1200;

/// Structured output of `w2w-netcheck probe`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeReport {
    pub platform: Platform,
    pub interfaces: Vec<LocalInterfaceInfo>,
    pub lan_ipv4: Vec<String>,
    pub global_ipv6: Vec<String>,
    pub overlay_ips: Vec<String>,
    pub stun: StunProbeReport,
    pub profile: NetworkProfile,
    pub diagnostic: DiagnosticTriplet,
}

/// Configuration for `w2w-netcheck host`.
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub bind_addr: SocketAddr,
    pub peer_hint: Option<SocketAddr>,
    pub max_duration: Duration,
}

/// Summary produced when `w2w-netcheck host` exits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostSummary {
    pub bind_addr: SocketAddr,
    pub peer_seen: Option<SocketAddr>,
    pub punches_received: u64,
    pub data_packets_received: u64,
    pub acks_sent: u64,
    pub elapsed_ms: u64,
}

/// Configuration for `w2w-netcheck join`.
#[derive(Debug, Clone)]
pub struct JoinConfig {
    pub bind_addr: SocketAddr,
    pub peer_addr: SocketAddr,
    pub duration_secs: u64,
    pub bitrate_kbps: u64,
    pub fps: u32,
    pub silence_count: u32,
    pub silence_secs: u64,
    pub punch_timeout: Duration,
}

/// Final benchmark report produced by `w2w-netcheck join`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetcheckReport {
    pub peer: String,
    pub duration_secs: u64,
    pub target_bitrate_kbps: u64,
    pub achieved_bitrate_kbps: f64,
    pub fps: u32,
    pub silence_count: u32,
    pub effective_silence_secs: u64,
    pub silence_intervals_survived: u32,
    pub punch_succeeded: bool,
    pub packets_sent: u64,
    pub packets_acked: u64,
    pub loss_rate_pct: f64,
    pub rtt_p50_ms: f64,
    pub rtt_p90_ms: f64,
    pub rtt_max_ms: f64,
    pub max_blackout_ms: u64,
    pub verdict: String,
    pub pass_criteria: String,
}

/// Run local interface, Overlay, IPv6, and dual-STUN probe.
pub fn run_probe(stun_a: &str, stun_b: &str, timeout: Duration) -> ProbeReport {
    let interfaces = OverlayScanner::scan();
    let lan_ipv4: Vec<String> = interfaces
        .iter()
        .filter(|i| i.kind == AddressKind::LanPrivate && i.ip.is_ipv4())
        .map(|i| i.ip.to_string())
        .collect();
    let global_ipv6: Vec<String> = interfaces
        .iter()
        .filter(|i| i.kind == AddressKind::GlobalIpv6)
        .map(|i| i.ip.to_string())
        .collect();
    let overlay_ips: Vec<String> = OverlayScanner::scan_overlay_ips()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();

    let stun = StunClient::probe_dual_stack(stun_a, stun_b, timeout);
    let mut public_endpoints = Vec::new();
    if let Some(a) = stun.mapped_a {
        public_endpoints.push(a.to_string());
    }
    if let Some(b) = stun.mapped_b {
        let s = b.to_string();
        if !public_endpoints.contains(&s) {
            public_endpoints.push(s);
        }
    }
    if let Some(v6) = stun.mapped_v6 {
        public_endpoints.push(v6.to_string());
    }

    let profile = NetworkProfile {
        platform: Platform::current(),
        has_lan_ipv4: !lan_ipv4.is_empty(),
        has_global_ipv6: !global_ipv6.is_empty() || stun.mapped_v6.is_some(),
        overlay_ips: overlay_ips.clone(),
        nat_type: stun.nat_type,
        is_cellular: false,
        public_endpoints,
    };
    let diagnostic = diagnose_single_endpoint(&profile);

    ProbeReport {
        platform: profile.platform,
        interfaces,
        lan_ipv4,
        global_ipv6,
        overlay_ips,
        stun,
        profile,
        diagnostic,
    }
}

/// Bind a host socket (can inspect `local_addr()` before running [`run_host_on_socket`]).
pub fn bind_host_socket(bind_addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind(bind_addr)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

/// Run the UDP responder/reflector loop on an already bound socket.
pub fn run_host_on_socket(socket: UdpSocket, config: HostConfig) -> std::io::Result<HostSummary> {
    let actual_bind = socket.local_addr()?;
    let start = Instant::now();
    let mut last_punch_send = Instant::now() - Duration::from_secs(1);
    let mut peer_seen: Option<SocketAddr> = None;
    let mut punches_received: u64 = 0;
    let mut data_packets_received: u64 = 0;
    let mut acks_sent: u64 = 0;
    let mut buf = [0u8; 2048];
    let mut saw_fin_at: Option<Instant> = None;

    loop {
        let now = Instant::now();
        if !config.max_duration.is_zero() && now.duration_since(start) >= config.max_duration {
            break;
        }
        if let Some(fin_at) = saw_fin_at {
            if now.duration_since(fin_at) >= Duration::from_millis(250) {
                break;
            }
        }

        // Simultaneous UDP hole-punching when caller supplies --peer
        if peer_seen.is_none() {
            if let Some(peer) = config.peer_hint {
                if now.duration_since(last_punch_send) >= Duration::from_millis(150) {
                    let pkt = encode_packet(KIND_PUNCH, 0, 0, 0, 0);
                    let _ = socket.send_to(&pkt, peer);
                    last_punch_send = now;
                }
            }
        }

        let mut progressed = false;
        loop {
            match socket.recv_from(&mut buf) {
                Ok((n, src)) => {
                    progressed = true;
                    if let Some((kind, seq, frame_id, sent_us)) = decode_header(&buf[..n]) {
                        peer_seen = Some(src);
                        match kind {
                            KIND_PUNCH => {
                                punches_received += 1;
                                let ack = encode_packet(KIND_PUNCH_ACK, seq, frame_id, sent_us, 0);
                                if socket.send_to(&ack, src).is_ok() {
                                    acks_sent += 1;
                                }
                            }
                            KIND_DATA => {
                                data_packets_received += 1;
                                let ack = encode_packet(KIND_DATA_ACK, seq, frame_id, sent_us, 0);
                                if socket.send_to(&ack, src).is_ok() {
                                    acks_sent += 1;
                                }
                            }
                            KIND_FIN => {
                                let ack = encode_packet(KIND_FIN_ACK, seq, frame_id, sent_us, 0);
                                let _ = socket.send_to(&ack, src);
                                acks_sent += 1;
                                if saw_fin_at.is_none() {
                                    saw_fin_at = Some(Instant::now());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(e),
            }
        }

        if !progressed {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    Ok(HostSummary {
        bind_addr: actual_bind,
        peer_seen,
        punches_received,
        data_packets_received,
        acks_sent,
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}

/// Run simultaneous UDP hole-punch + sustained 30fps CBR UDP stream + silence aging intervals.
pub fn run_join(config: JoinConfig) -> std::io::Result<NetcheckReport> {
    let socket = UdpSocket::bind(config.bind_addr)?;
    socket.set_nonblocking(true)?;

    let fps = config.fps.max(1);
    let duration_secs = config.duration_secs.max(1);

    // Compute effective silence duration cleanly so short smoke runs (e.g. --duration 5)
    // still exercise active -> silence -> active -> silence -> active windows!
    let effective_silence_secs = if config.silence_count == 0 {
        0
    } else {
        let max_total_silence = duration_secs / 2;
        let per_slot_cap = max_total_silence / (config.silence_count as u64).max(1);
        config.silence_secs.min(per_slot_cap)
    };

    // 1. Controlled UDP hole-punching handshake
    let punch_start = Instant::now();
    let mut punch_succeeded = false;
    let mut punch_seq = 0u32;
    let mut buf = [0u8; 2048];
    let mut last_punch = Instant::now() - Duration::from_secs(1);

    while punch_start.elapsed() < config.punch_timeout {
        if last_punch.elapsed() >= Duration::from_millis(80) {
            punch_seq = punch_seq.wrapping_add(1);
            let pkt = encode_packet(KIND_PUNCH, punch_seq, 0, 0, 0);
            let _ = socket.send_to(&pkt, config.peer_addr);
            last_punch = Instant::now();
        }
        loop {
            match socket.recv_from(&mut buf) {
                Ok((n, _src)) => {
                    if let Some((kind, _, _, _)) = decode_header(&buf[..n]) {
                        if kind == KIND_PUNCH_ACK || kind == KIND_PUNCH {
                            punch_succeeded = true;
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(e),
            }
        }
        if punch_succeeded {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    // Build schedule of silence windows evenly distributed across the run duration
    let silence_windows = build_silence_windows(
        duration_secs,
        config.silence_count,
        effective_silence_secs,
    );

    // Calculate per-frame byte budget for target bitrate at `fps` frames per second
    let bytes_per_sec = (config.bitrate_kbps * 1000) / 8;
    let bytes_per_frame = (bytes_per_sec / fps as u64).max(HEADER_LEN as u64) as usize;
    let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);

    let stream_start = Instant::now();
    let stream_end = stream_start + Duration::from_secs(duration_secs);
    let mut next_frame_at = stream_start;
    let mut frame_id: u32 = 0;
    let mut seq: u32 = 0;
    let mut packets_sent: u64 = 0;
    let mut bytes_sent: u64 = 0;
    let mut acked_seqs: HashSet<u32> = HashSet::new();
    let mut rtts_ms: Vec<f64> = Vec::new();

    // Blackout and post-silence recovery tracking
    let mut was_silent = false;
    let mut active_window_start = stream_start;
    let mut last_ack_in_active: Option<Instant> = None;
    let mut max_blackout_ms: u64 = 0;
    let mut active_acks_since_silence: u64 = 0;
    let mut completed_silences_seen: u32 = 0;
    let mut silence_intervals_survived: u32 = 0;
    let mut pending_silence_recovery = false;

    if punch_succeeded {
        while Instant::now() < stream_end {
            let now = Instant::now();
            let elapsed = now.duration_since(stream_start);
            let in_silence = is_in_silence(elapsed, &silence_windows);

            if in_silence && !was_silent {
                // Entering planned silence window
                if let Some(last_ack) = last_ack_in_active {
                    let tail_gap = now.duration_since(last_ack).as_millis() as u64;
                    max_blackout_ms = max_blackout_ms.max(tail_gap);
                }
                was_silent = true;
            } else if !in_silence && was_silent {
                // Exiting planned silence window -> verify NAT conntrack recovery!
                was_silent = false;
                active_window_start = now;
                last_ack_in_active = Some(now);
                active_acks_since_silence = 0;
                completed_silences_seen += 1;
                pending_silence_recovery = true;
                next_frame_at = now;
            }

            // Send simulated 30fps CBR video frame when not in planned silence
            if !in_silence && now >= next_frame_at {
                frame_id = frame_id.wrapping_add(1);
                let mut remaining = bytes_per_frame;
                while remaining > 0 {
                    let pkt_len = remaining.min(MAX_UDP_PAYLOAD).max(HEADER_LEN);
                    let payload_len = pkt_len - HEADER_LEN;
                    seq = seq.wrapping_add(1);
                    let sent_us = now.duration_since(stream_start).as_micros() as u64;
                    let pkt = encode_packet(KIND_DATA, seq, frame_id, sent_us, payload_len);
                    if socket.send_to(&pkt, config.peer_addr).is_ok() {
                        packets_sent += 1;
                        bytes_sent += pkt.len() as u64;
                    }
                    remaining = remaining.saturating_sub(pkt_len);
                }
                next_frame_at += frame_interval;
                if next_frame_at + frame_interval < now {
                    next_frame_at = now + frame_interval;
                }
            }

            // Drain incoming ACKs
            loop {
                match socket.recv_from(&mut buf) {
                    Ok((n, _src)) => {
                        let recv_now = Instant::now();
                        if let Some((KIND_DATA_ACK, ack_seq, _fid, sent_us)) =
                            decode_header(&buf[..n])
                        {
                            if acked_seqs.insert(ack_seq) {
                                let now_us =
                                    recv_now.duration_since(stream_start).as_micros() as u64;
                                if now_us >= sent_us {
                                    rtts_ms.push((now_us - sent_us) as f64 / 1000.0);
                                }
                                if !in_silence {
                                    let prev = last_ack_in_active.unwrap_or(active_window_start);
                                    let gap_ms =
                                        recv_now.saturating_duration_since(prev).as_millis() as u64;
                                    max_blackout_ms = max_blackout_ms.max(gap_ms);
                                    last_ack_in_active = Some(recv_now);
                                    active_acks_since_silence += 1;
                                    if pending_silence_recovery && active_acks_since_silence >= 1 {
                                        silence_intervals_survived += 1;
                                        pending_silence_recovery = false;
                                    }
                                }
                            }
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                    Err(e) => return Err(e),
                }
            }

            std::thread::sleep(Duration::from_millis(2));
        }

        // Brief grace period (150ms) to collect trailing ACKs in flight
        let drain_until = Instant::now() + Duration::from_millis(150);
        while Instant::now() < drain_until {
            match socket.recv_from(&mut buf) {
                Ok((n, _src)) => {
                    let recv_now = Instant::now();
                    if let Some((KIND_DATA_ACK, ack_seq, _fid, sent_us)) = decode_header(&buf[..n])
                    {
                        if acked_seqs.insert(ack_seq) {
                            let now_us = recv_now.duration_since(stream_start).as_micros() as u64;
                            if now_us >= sent_us {
                                rtts_ms.push((now_us - sent_us) as f64 / 1000.0);
                            }
                            if pending_silence_recovery {
                                silence_intervals_survived += 1;
                                pending_silence_recovery = false;
                            }
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }

        // Notify host that test finished
        for _ in 0..3 {
            let fin = encode_packet(KIND_FIN, seq, frame_id, 0, 0);
            let _ = socket.send_to(&fin, config.peer_addr);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let packets_acked = acked_seqs.len() as u64;
    let loss_rate_pct = if packets_sent == 0 {
        100.0
    } else {
        let lost = packets_sent.saturating_sub(packets_acked);
        (lost as f64 / packets_sent as f64) * 100.0
    };

    let active_secs = (duration_secs as f64)
        - (silence_windows.len() as f64 * effective_silence_secs as f64);
    let achieved_bitrate_kbps = if active_secs > 0.0 {
        (bytes_sent as f64 * 8.0) / 1000.0 / active_secs
    } else {
        0.0
    };

    rtts_ms.sort_by(|a, b| a.total_cmp(b));
    let rtt_p50_ms = percentile(&rtts_ms, 0.50);
    let rtt_p90_ms = percentile(&rtts_ms, 0.90);
    let rtt_max_ms = rtts_ms.last().copied().unwrap_or(0.0);

    let expected_silences = completed_silences_seen;
    let all_silences_recovered = silence_intervals_survived >= expected_silences;
    let passed = punch_succeeded
        && packets_acked > 0
        && loss_rate_pct < 5.0
        && max_blackout_ms < 3000
        && all_silences_recovered;

    let verdict = if passed {
        "TRUE PASS".to_string()
    } else {
        "FAIL".to_string()
    };

    Ok(NetcheckReport {
        peer: config.peer_addr.to_string(),
        duration_secs,
        target_bitrate_kbps: config.bitrate_kbps,
        achieved_bitrate_kbps: round2(achieved_bitrate_kbps),
        fps,
        silence_count: silence_windows.len() as u32,
        effective_silence_secs,
        silence_intervals_survived,
        punch_succeeded,
        packets_sent,
        packets_acked,
        loss_rate_pct: round2(loss_rate_pct),
        rtt_p50_ms: round2(rtt_p50_ms),
        rtt_p90_ms: round2(rtt_p90_ms),
        rtt_max_ms: round2(rtt_max_ms),
        max_blackout_ms,
        verdict,
        pass_criteria: "loss < 5.0%, max_blackout < 3000ms, all silence intervals recovered"
            .to_string(),
    })
}

fn build_silence_windows(
    duration_secs: u64,
    silence_count: u32,
    silence_secs: u64,
) -> Vec<(Duration, Duration)> {
    if silence_count == 0 || silence_secs == 0 {
        return Vec::new();
    }
    let total_silence = silence_secs * silence_count as u64;
    if total_silence >= duration_secs {
        return Vec::new();
    }
    let active_total = duration_secs - total_silence;
    let active_segments = silence_count as u64 + 1;
    let seg_len = active_total as f64 / active_segments as f64;

    let mut windows = Vec::with_capacity(silence_count as usize);
    let mut cursor = 0.0f64;
    for _ in 0..silence_count {
        cursor += seg_len;
        let start = Duration::from_secs_f64(cursor);
        let end = Duration::from_secs_f64(cursor + silence_secs as f64);
        windows.push((start, end));
        cursor += silence_secs as f64;
    }
    windows
}

fn is_in_silence(elapsed: Duration, windows: &[(Duration, Duration)]) -> bool {
    windows
        .iter()
        .any(|(start, end)| elapsed >= *start && elapsed < *end)
}

fn encode_packet(
    kind: u8,
    seq: u32,
    frame_id: u32,
    sent_us: u64,
    payload_len: usize,
) -> Vec<u8> {
    let mut buf = vec![0u8; HEADER_LEN + payload_len];
    buf[0..4].copy_from_slice(&PACKET_MAGIC);
    buf[4] = kind;
    buf[5..9].copy_from_slice(&seq.to_be_bytes());
    buf[9..13].copy_from_slice(&frame_id.to_be_bytes());
    buf[13..21].copy_from_slice(&sent_us.to_be_bytes());
    // Fill payload with deterministic lightweight pattern
    for (i, b) in buf[HEADER_LEN..].iter_mut().enumerate() {
        *b = ((seq as usize + i) & 0xff) as u8;
    }
    buf
}

fn decode_header(bytes: &[u8]) -> Option<(u8, u32, u32, u64)> {
    if bytes.len() < HEADER_LEN || bytes[0..4] != PACKET_MAGIC {
        return None;
    }
    let kind = bytes[4];
    let seq = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    let frame_id = u32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]);
    let sent_us = u64::from_be_bytes([
        bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19], bytes[20],
    ]);
    Some((kind, seq, frame_id, sent_us))
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

/// Format an optional IP list cleanly for human-readable output.
pub fn format_ips(ips: &[String]) -> String {
    if ips.is_empty() {
        "(none)".to_string()
    } else {
        ips.join(", ")
    }
}

/// Parse an IP + port into a [`SocketAddr`].
pub fn parse_bind_addr(ip: &str, port: u16) -> Result<SocketAddr, std::net::AddrParseError> {
    let parsed: IpAddr = ip.parse()?;
    Ok(SocketAddr::new(parsed, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn loopback_steady_stream_with_silence_intervals_achieves_true_pass() {
        let host_sock = bind_host_socket("127.0.0.1:0".parse().unwrap()).unwrap();
        let host_addr = host_sock.local_addr().unwrap();

        let host_handle = thread::spawn(move || {
            run_host_on_socket(
                host_sock,
                HostConfig {
                    bind_addr: host_addr,
                    peer_hint: None,
                    max_duration: Duration::from_secs(15),
                },
            )
            .unwrap()
        });

        let report = run_join(JoinConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            peer_addr: host_addr,
            duration_secs: 4,
            bitrate_kbps: 2000,
            fps: 30,
            silence_count: 2,
            silence_secs: 1,
            punch_timeout: Duration::from_secs(3),
        })
        .unwrap();

        let host_summary = host_handle.join().unwrap();

        assert!(report.punch_succeeded);
        assert!(report.packets_sent > 50);
        assert!(report.packets_acked > 50);
        assert_eq!(report.silence_count, 2);
        assert_eq!(report.silence_intervals_survived, 2);
        assert!(report.loss_rate_pct < 5.0, "loss was {}", report.loss_rate_pct);
        assert_eq!(report.verdict, "TRUE PASS");
        assert!(host_summary.data_packets_received > 50);
    }
}

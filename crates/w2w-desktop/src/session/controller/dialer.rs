//! Controller connection dialers: TUN-proof DirectStream liveness prober, Auto WebRTC/Direct
//! candidate dialing, and serverless offline `w2w1:` Offer/Answer worker.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use w2w_core::{diagnose_connection, DirectSignalClient, OfflineSignalExchange, W2wRtcSession};
use w2w_proto::{
    compute_sas_code, ControlMessage, DiagnosticSeverity, DiagnosticTriplet, NatType,
    NetworkProfile, Platform,
};

use super::{drive_controller_direct_session, drive_controller_webrtc_session, ControllerCommand};
use crate::direct_stream::{
    connect_direct_stream_with_options, DirectPacket, DirectStreamReader, DirectStreamWriter,
    StreamError,
};
use crate::logger::{log_error, log_info, log_warn};
use crate::session::local_capabilities;
use crate::session::network::{random_hex, should_fallback_to_direct_stream};
use crate::session::state::{ControllerPhase, SessionStore, TransportMode};

/// DirectStream TCP connect timeout per candidate.
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// DirectStream liveness probe window waiting for the first `"WK"` / `"W2"` packet.
const DIRECT_LIVENESS_PROBE_TIMEOUT: Duration = Duration::from_millis(2800);

/// Established DirectStream connection after passing the 2.8s TUN-proof liveness probe.
pub(crate) struct ProbedDirectConnection {
    pub writer: DirectStreamWriter,
    pub reader: DirectStreamReader,
    pub first_packet: DirectPacket,
    pub sas_code: String,
    pub target: SocketAddr,
    pub is_encrypted: bool,
}

/// Failure detail when probing one or more DirectStream candidates.
#[derive(Debug)]
pub(crate) struct DirectProbeFailure {
    pub last_error: String,
    pub saw_post_connect_eof: bool,
}

enum EstablishedController {
    WebRtc {
        session: Box<W2wRtcSession>,
        sas_code: String,
        remote_addr: String,
        transport_label: String,
        resolved_platform: Option<Platform>,
    },
    Direct {
        probed: Box<ProbedDirectConnection>,
        transport_label: String,
        resolved_platform: Option<Platform>,
    },
}

/// Dial a single DirectStream candidate (performing `"WE"` 1-RTT AEAD handshake by default, or
/// explicit legacy plaintext fallback when `allow_legacy_plaintext == true`), send
/// `AuthRequest { caps: local_capabilities() }`, and wait up to `probe_timeout` (2.8s) for the
/// first valid `"WK"` / `"W2"` packet before switching to pure blocking `read_timeout = None`.
pub(crate) fn probe_single_direct_candidate(
    target: SocketAddr,
    local_name: &str,
    local_platform: Platform,
    allow_legacy_plaintext: bool,
    connect_timeout: Duration,
    probe_timeout: Duration,
) -> Result<ProbedDirectConnection, (String, bool)> {
    let local_caps = local_capabilities();
    let conn = connect_direct_stream_with_options(
        target,
        local_caps,
        allow_legacy_plaintext,
        connect_timeout,
        Some(probe_timeout),
    )
    .map_err(|e| (format!("{target}: {e}"), false))?;

    let is_encrypted = conn.is_encrypted;
    let sas = conn
        .we_sas_code
        .unwrap_or_else(|| compute_sas_code(local_name, &random_hex(6)));
    let writer = conn.writer;
    let mut reader = conn.reader;

    let auth_req = ControlMessage::AuthRequest {
        controller_name: local_name.to_string(),
        controller_platform: local_platform,
        sas_code: sas.clone(),
        caps: local_caps,
    };
    if let Err(e) = writer.send_control(&auth_req) {
        writer.close();
        return Err((format!("{target}: failed sending AuthRequest: {e}"), true));
    }

    let deadline = Instant::now() + probe_timeout;
    loop {
        match reader.read_packet() {
            Ok(Some(first_packet)) => {
                if let Err(e) = reader.set_read_timeout(None) {
                    log_warn(
                        "connect",
                        format!("Failed clearing read timeout on {target}: {e}"),
                    );
                }
                log_info(
                    "connect",
                    format!(
                        "DirectStream candidate {target} passed liveness probe (encrypted={is_encrypted}, sas={sas})"
                    ),
                );
                return Ok(ProbedDirectConnection {
                    writer,
                    reader,
                    first_packet,
                    sas_code: sas,
                    target,
                    is_encrypted,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    writer.close();
                    return Err((
                        format!(
                            "{target}: timed out waiting for first WK/W2 packet ({}ms)",
                            probe_timeout.as_millis()
                        ),
                        true,
                    ));
                }
            }
            Err(StreamError::Io(io_err)) => {
                let post_eof = matches!(
                    io_err.kind(),
                    ErrorKind::UnexpectedEof
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::BrokenPipe
                        | ErrorKind::TimedOut
                );
                writer.close();
                return Err((format!("{target}: {io_err}"), post_eof));
            }
            Err(other) => {
                writer.close();
                return Err((format!("{target}: {other}"), true));
            }
        }
    }
}

/// Probe a prioritized list of DirectStream candidates sequentially, skipping any candidate that
/// suffers a TUN blackhole EOF or 2.8s liveness timeout and continuing to the next healthy peer.
pub(crate) fn probe_direct_candidates(
    targets: &[SocketAddr],
    local_name: &str,
    local_platform: Platform,
    allow_legacy_plaintext: bool,
    connect_timeout: Duration,
    probe_timeout: Duration,
) -> Result<ProbedDirectConnection, DirectProbeFailure> {
    let mut last_error = String::from("no candidate target addresses");
    let mut saw_post_connect_eof = false;

    for &target in targets {
        match probe_single_direct_candidate(
            target,
            local_name,
            local_platform,
            allow_legacy_plaintext,
            connect_timeout,
            probe_timeout,
        ) {
            Ok(probed) => return Ok(probed),
            Err((err, post_eof)) => {
                saw_post_connect_eof |= post_eof;
                last_error = err;
                log_warn(
                    "connect",
                    format!(
                        "DirectStream liveness probe skipped candidate {target} (post_connect_eof={post_eof}): {last_error}"
                    ),
                );
            }
        }
    }

    Err(DirectProbeFailure {
        last_error,
        saw_post_connect_eof,
    })
}

pub(crate) fn run_controller_direct_worker(
    shared: Arc<SessionStore>,
    rx: Receiver<ControllerCommand>,
    targets: Vec<SocketAddr>,
    remote_name: String,
    remote_platform: Option<Platform>,
    mode: TransportMode,
) {
    let (local_name, local_platform, local_profile, local_lan_v4s) = {
        let net = shared.network.lock().unwrap();
        let lan_v4s: Vec<std::net::Ipv4Addr> = net
            .interfaces
            .iter()
            .filter_map(|i| match (i.kind, i.ip) {
                (w2w_core::AddressKind::LanPrivate, std::net::IpAddr::V4(v4)) => Some(v4),
                _ => None,
            })
            .collect();
        (
            net.device_name.clone(),
            net.platform,
            net.profile.clone(),
            lan_v4s,
        )
    };

    {
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::Connecting;
        c.remote_name = remote_name.clone();
        c.remote_platform = remote_platform;
        c.status_text = format!("Connecting to {remote_name}…");
        c.last_diagnostic = None;
    }
    shared.request_ui_repaint();

    let mut last_err = String::from("no candidate target addresses");
    let mut saw_post_connect_eof = false;
    let mut established: Option<EstablishedController> = None;

    let allow_legacy_plaintext = shared.allow_legacy_plaintext.load(Ordering::Acquire);
    let try_direct_only = mode == TransportMode::DirectStream
        || (mode == TransportMode::Auto
            && matches!(remote_platform, Some(Platform::Android | Platform::Ios)));

    if try_direct_only {
        match probe_direct_candidates(
            &targets,
            &local_name,
            local_platform,
            allow_legacy_plaintext,
            DIRECT_CONNECT_TIMEOUT,
            DIRECT_LIVENESS_PROBE_TIMEOUT,
        ) {
            Ok(probed) => {
                let label = match (probed.target.is_ipv6(), probed.is_encrypted) {
                    (true, true) => "IPv6 Direct Stream (WE AEAD)",
                    (false, true) => "LAN/Overlay Direct Stream (WE AEAD)",
                    (true, false) => "IPv6 Direct Stream (Unencrypted Legacy)",
                    (false, false) => "LAN/Overlay Direct Stream (Unencrypted Legacy)",
                };
                established = Some(EstablishedController::Direct {
                    probed: Box::new(probed),
                    transport_label: label.into(),
                    resolved_platform: remote_platform,
                });
            }
            Err(fail) => {
                last_err = fail.last_error;
                saw_post_connect_eof = fail.saw_post_connect_eof;
            }
        }
    } else {
        for target in &targets {
            if shared.shutdown_flag.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(ControllerCommand::Disconnect { .. }) = rx.try_recv() {
                return;
            }

            let session_id = format!("w2w-{}", random_hex(6));
            let ctrl_nonce = random_hex(8);
            let rtc_bind: SocketAddr = if target.is_ipv6() {
                "[::]:0".parse().unwrap()
            } else {
                "0.0.0.0:0".parse().unwrap()
            };
            log_info(
                "connect",
                format!("Attempting WebRTC direct signaling to {target} (udp_bind={rtc_bind})"),
            );

            let allow_direct_fallback = match W2wRtcSession::new_offerer(rtc_bind, Vec::new()) {
                Ok((mut rtc, offer_sdp)) => {
                    let offer_sig = rtc.build_compact_signal(
                        &session_id,
                        &local_name,
                        local_platform,
                        &ctrl_nonce,
                        offer_sdp,
                    );
                    match DirectSignalClient::exchange(*target, &offer_sig, Duration::from_secs(4))
                    {
                        Ok(answer_sig) => {
                            if let Err(e) = rtc.accept_answer(&answer_sig.sdp_or_offer) {
                                last_err = format!("SDP answer error: {e}");
                                log_warn("connect", &last_err);
                                continue;
                            }
                            let sas = compute_sas_code(&ctrl_nonce, &answer_sig.sas_nonce);
                            let label = if target.is_ipv6() {
                                "WebRTC IPv6 (DTLS-SRTP)"
                            } else {
                                "WebRTC (DTLS-SRTP)"
                            };
                            log_info(
                                "connect",
                                format!(
                                    "WebRTC signaling succeeded with '{}' ({}) at {} — SAS {}",
                                    answer_sig.device_name, answer_sig.platform, target, sas
                                ),
                            );
                            established = Some(EstablishedController::WebRtc {
                                session: Box::new(rtc),
                                sas_code: sas,
                                remote_addr: target.to_string(),
                                transport_label: label.into(),
                                resolved_platform: Some(answer_sig.platform),
                            });
                            break;
                        }
                        Err(e) => {
                            last_err = format!("{target}: {e}");
                            log_warn("connect", format!("WebRTC signaling failed: {last_err}"));
                            mode == TransportMode::Auto && should_fallback_to_direct_stream(&e)
                        }
                    }
                }
                Err(e) => {
                    last_err = format!("WebRTC init failed: {e}");
                    log_warn("connect", &last_err);
                    mode == TransportMode::Auto
                }
            };

            if allow_direct_fallback {
                log_info(
                    "connect",
                    format!("Auto mode falling back to DirectStream liveness probe for {target}"),
                );
                match probe_single_direct_candidate(
                    *target,
                    &local_name,
                    local_platform,
                    allow_legacy_plaintext,
                    DIRECT_CONNECT_TIMEOUT,
                    DIRECT_LIVENESS_PROBE_TIMEOUT,
                ) {
                    Ok(probed) => {
                        let label = match (target.is_ipv6(), probed.is_encrypted) {
                            (true, true) => "IPv6 Direct Stream (WE AEAD)",
                            (false, true) => "LAN/Overlay Direct Stream (WE AEAD)",
                            (true, false) => "IPv6 Direct Stream (Unencrypted Legacy)",
                            (false, false) => "LAN/Overlay Direct Stream (Unencrypted Legacy)",
                        };
                        established = Some(EstablishedController::Direct {
                            probed: Box::new(probed),
                            transport_label: label.into(),
                            resolved_platform: remote_platform,
                        });
                        break;
                    }
                    Err((err, post_eof)) => {
                        saw_post_connect_eof |= post_eof;
                        last_err = err;
                        log_warn(
                            "connect",
                            format!("DirectStream fallback failed for {target}: {last_err}"),
                        );
                    }
                }
            }
        }
    }

    let Some(conn) = established else {
        log_error(
            "connect",
            format!("All connection candidates to '{remote_name}' failed: {last_err}"),
        );
        let subnet_mismatch = detect_lan_subnet_mismatch(&local_lan_v4s, &targets);
        let diag = if saw_post_connect_eof {
            DiagnosticTriplet {
                local_net: local_profile.summary(),
                remote_net: targets
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                failure_reason: format!(
                    "TCP connected but peer closed/timed out without w2w handshake ({last_err})"
                ),
                suggested_action: "Check VPN/TUN proxy LAN bypass (e.g. Clash or v2rayN TUN mode intercepting private/LAN IPs), verify both devices are on the same Wi-Fi without AP isolation, and confirm the remote Host is actively listening."
                    .into(),
                severity: DiagnosticSeverity::Error,
            }
        } else if let Some((local_v4, remote_v4)) = subnet_mismatch {
            DiagnosticTriplet {
                local_net: local_profile.summary(),
                remote_net: targets
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                failure_reason: format!(
                    "Different LAN subnets detected ({local_v4} vs {remote_v4}) — secondary router NAT or VPN TUN blocked inbound connection ({last_err})"
                ),
                suggested_action: "Connect both devices to the SAME router/Wi-Fi subnet (or switch the secondary router to AP/Bridge mode), disable VPN TUN interception on LAN, or connect both devices via Tailscale / EasyTier / ZeroTier."
                    .into(),
                severity: DiagnosticSeverity::Error,
            }
        } else {
            let has_ipv6_target = targets.iter().any(|t| t.is_ipv6());
            let has_ipv4_target = targets.iter().any(|t| t.is_ipv4());
            let remote_prof = NetworkProfile {
                platform: remote_platform.unwrap_or(Platform::Linux),
                has_lan_ipv4: has_ipv4_target,
                has_global_ipv6: has_ipv6_target,
                overlay_ips: Vec::new(),
                nat_type: NatType::Unknown,
                is_cellular: false,
                public_endpoints: targets.iter().map(|t| t.to_string()).collect(),
            };
            diagnose_connection(&local_profile, &remote_prof, Some(&last_err))
        };

        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::Disconnected;
        c.status_text = format!("Connection failed: {last_err}");
        c.last_diagnostic = Some(diag);
        drop(c);
        shared.request_ui_repaint();
        return;
    };

    match conn {
        EstablishedController::Direct {
            probed,
            transport_label,
            resolved_platform,
        } => {
            drive_controller_direct_session(
                shared,
                rx,
                *probed,
                remote_name,
                resolved_platform,
                transport_label,
            );
        }
        EstablishedController::WebRtc {
            session,
            sas_code,
            remote_addr,
            transport_label,
            resolved_platform,
        } => {
            drive_controller_webrtc_session(
                shared,
                rx,
                session,
                local_name,
                local_platform,
                remote_name,
                resolved_platform,
                remote_addr,
                transport_label,
                sas_code,
            );
        }
    }
}

pub(crate) fn run_controller_offline_worker(
    shared: Arc<SessionStore>,
    rx: Receiver<ControllerCommand>,
) {
    let (local_name, local_platform, local_profile) = {
        let net = shared.network.lock().unwrap();
        (net.device_name.clone(), net.platform, net.profile.clone())
    };

    let session_id = format!("w2w-{}", random_hex(6));
    let ctrl_nonce = random_hex(8);

    let (mut rtc, offer_sdp) =
        match W2wRtcSession::new_offerer("0.0.0.0:0".parse().unwrap(), Vec::new()) {
            Ok(pair) => pair,
            Err(e) => {
                let mut c = shared.controller.lock().unwrap();
                c.phase = ControllerPhase::Disconnected;
                c.status_text = format!("Failed to create WebRTC offer: {e}");
                return;
            }
        };

    let offer_code = match OfflineSignalExchange::encode_offer(
        &session_id,
        &local_name,
        local_platform,
        &ctrl_nonce,
        &offer_sdp,
    ) {
        Ok(code) => code,
        Err(e) => {
            let mut c = shared.controller.lock().unwrap();
            c.phase = ControllerPhase::Disconnected;
            c.status_text = format!("Failed to encode offline Offer: {e}");
            return;
        }
    };

    {
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::WaitingOfflineAnswer;
        c.offline_offer_code = offer_code;
        c.status_text = "Offer generated — send to Host and paste the returned Answer code".into();
        c.last_diagnostic = None;
    }
    shared.request_ui_repaint();

    let answer_sig = loop {
        if shared.shutdown_flag.load(Ordering::Relaxed) {
            return;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ControllerCommand::ApplyOfflineAnswer { code }) => {
                match OfflineSignalExchange::decode_answer(&code) {
                    Ok(sig) => break sig,
                    Err(e) => {
                        shared.controller.lock().unwrap().status_text =
                            format!("Invalid Answer code: {e}");
                    }
                }
            }
            Ok(ControllerCommand::Disconnect { .. }) => {
                rtc.disconnect();
                return;
            }
            Ok(ControllerCommand::SendControl(_))
            | Ok(ControllerCommand::SetGamingMode(_))
            | Ok(ControllerCommand::SetAudioEnabled(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = rtc.poll();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    };

    if let Err(e) = rtc.accept_answer(&answer_sig.sdp_or_offer) {
        let remote_prof = NetworkProfile {
            platform: answer_sig.platform,
            has_lan_ipv4: false,
            has_global_ipv6: false,
            overlay_ips: Vec::new(),
            nat_type: NatType::Unknown,
            is_cellular: false,
            public_endpoints: Vec::new(),
        };
        let diag = diagnose_connection(&local_profile, &remote_prof, Some(&e.to_string()));
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::Disconnected;
        c.status_text = format!("Failed to apply Answer SDP: {e}");
        c.last_diagnostic = Some(diag);
        drop(c);
        shared.request_ui_repaint();
        return;
    }

    let sas = compute_sas_code(&ctrl_nonce, &answer_sig.sas_nonce);
    drive_controller_webrtc_session(
        shared,
        rx,
        Box::new(rtc),
        local_name,
        local_platform,
        answer_sig.device_name,
        Some(answer_sig.platform),
        "Offline WebRTC P2P".into(),
        "WebRTC (Offline DTLS-SRTP)".into(),
        sas,
    );
}

fn detect_lan_subnet_mismatch(
    local_lan_v4s: &[std::net::Ipv4Addr],
    targets: &[SocketAddr],
) -> Option<(std::net::Ipv4Addr, std::net::Ipv4Addr)> {
    if local_lan_v4s.is_empty() {
        return None;
    }
    let remote_lan_v4s: Vec<std::net::Ipv4Addr> = targets
        .iter()
        .filter_map(|t| match t.ip() {
            std::net::IpAddr::V4(v4) if v4.is_private() => Some(v4),
            _ => None,
        })
        .collect();
    if remote_lan_v4s.is_empty() {
        return None;
    }
    // If any local & remote private IPv4 share the same /24 subnet, it is not a subnet mismatch.
    for &lv in local_lan_v4s {
        let lo = lv.octets();
        for &rv in &remote_lan_v4s {
            let ro = rv.octets();
            if lo[0] == ro[0] && lo[1] == ro[1] && lo[2] == ro[2] {
                return None;
            }
        }
    }
    Some((local_lan_v4s[0], remote_lan_v4s[0]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use crate::direct_stream::{AcceptedHostPeer, DualProtocolHostListener};

    #[test]
    fn direct_stream_liveness_probe_skips_eof_blackhole_and_connects_to_next_healthy_peer() {
        // Candidate 1: accepts TCP and immediately closes (mimics Clash/v2rayN TUN blackhole EOF).
        let blackhole = TcpListener::bind("127.0.0.1:0").unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();
        let h_blackhole = thread::spawn(move || {
            let (sock, _) = blackhole.accept().unwrap();
            drop(sock);
        });

        // Candidate 2: healthy v1.4.0 WE AEAD host sending Ping(seq=0) and AuthDecision.
        let listener = DualProtocolHostListener::bind(0).unwrap();
        let healthy_addr: SocketAddr = format!("127.0.0.1:{}", listener.local_addr().port())
            .parse()
            .unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let h_healthy = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            let (writer, reader, we_sas) = loop {
                assert!(Instant::now() < deadline, "timed out waiting for WE peer");
                if let Some(AcceptedHostPeer::DirectStream {
                    writer,
                    reader,
                    is_encrypted,
                    we_sas_code,
                    ..
                }) = listener
                    .try_accept(|_| Err(std::io::Error::other("unexpected webrtc").into()))
                    .unwrap()
                {
                    assert!(is_encrypted);
                    break (writer, reader, we_sas_code.expect("WE SAS expected"));
                }
                thread::sleep(Duration::from_millis(5));
            };
            let _ = reader.set_read_timeout(Some(Duration::from_secs(2)));
            writer
                .send_control(&ControlMessage::Ping {
                    seq: 0,
                    sent_ms: 999,
                })
                .unwrap();
            writer
                .send_control(&ControlMessage::AuthDecision {
                    accepted: true,
                    reason: None,
                    caps: local_capabilities(),
                })
                .unwrap();
            let _ = done_rx.recv_timeout(Duration::from_secs(2));
            we_sas
        });

        let mut probed = probe_direct_candidates(
            &[blackhole_addr, healthy_addr],
            "DesktopCtrl",
            Platform::Windows,
            false,
            Duration::from_secs(2),
            Duration::from_millis(1200),
        )
        .expect("probe should skip blackhole and succeed on healthy WE candidate");

        assert_eq!(probed.target, healthy_addr);
        assert!(probed.is_encrypted);
        assert!(matches!(
            probed.first_packet,
            DirectPacket::Control(ControlMessage::Ping {
                seq: 0,
                sent_ms: 999
            })
        ));
        let next = probed
            .reader
            .read_packet()
            .unwrap()
            .expect("AuthDecision expected");
        assert!(matches!(
            next,
            DirectPacket::Control(ControlMessage::AuthDecision {
                accepted: true,
                caps,
                ..
            }) if caps == local_capabilities()
        ));

        let _ = done_tx.send(());
        probed.writer.close();
        h_blackhole.join().unwrap();
        let host_sas = h_healthy.join().unwrap();
        assert_eq!(probed.sas_code, host_sas);
    }

    #[test]
    fn direct_stream_liveness_probe_legacy_opt_in_reconnects_to_v13_host() {
        // Simulates a legacy v1.3.2 Host that rejects unknown "WE" magic by closing socket #1,
        // then accepts clean plaintext "WK" on socket #2.
        let legacy = TcpListener::bind("127.0.0.1:0").unwrap();
        let legacy_addr = legacy.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let h_legacy = thread::spawn(move || {
            for _ in 0..2 {
                let (mut sock, _) = legacy.accept().unwrap();
                let _ = sock.set_nodelay(true);
                let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                let mut magic = [0u8; 2];
                if sock.read_exact(&mut magic).is_ok() && &magic == b"WE" {
                    // Legacy v1.3.2 server doesn't recognize "WE", closes connection.
                    continue;
                }
                let ping_json = ControlMessage::Ping {
                    seq: 0,
                    sent_ms: 777,
                }
                .to_json_bytes()
                .unwrap();
                sock.write_all(b"WK").unwrap();
                sock.write_all(&(ping_json.len() as u32).to_be_bytes())
                    .unwrap();
                sock.write_all(&ping_json).unwrap();
                sock.flush().unwrap();
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
                break;
            }
        });

        let probed = probe_direct_candidates(
            &[legacy_addr],
            "DesktopCtrl",
            Platform::Windows,
            true,
            Duration::from_secs(2),
            Duration::from_millis(1200),
        )
        .expect("legacy opt-in should reconnect cleanly to v1.3.2 host");

        assert_eq!(probed.target, legacy_addr);
        assert!(!probed.is_encrypted);
        assert!(matches!(
            probed.first_packet,
            DirectPacket::Control(ControlMessage::Ping {
                seq: 0,
                sent_ms: 777
            })
        ));

        let _ = done_tx.send(());
        probed.writer.close();
        h_legacy.join().unwrap();
    }
}

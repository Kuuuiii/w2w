//! Active Controller session loops for DirectStream (`"W2"`/`"WA"`/`"WK"`) and `str0m` WebRTC,
//! delegating shared control-plane state transitions to [`protocol::ControllerSessionCore`] and
//! real-time audio playback to [`protocol::ControllerAudioSink`].

pub(crate) mod dialer;
pub(crate) mod protocol;

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use w2w_core::{HighResPacer, RtcSessionEvent, W2wRtcSession};
use w2w_proto::{ControlMessage, Platform};

use self::dialer::ProbedDirectConnection;
use self::protocol::{
    build_audio_config_msg, local_preferred_gaming_codec, set_controller_failure, ControlOutcome,
    ControllerAudioSink, ControllerControlSink, ControllerSessionCore, FrameDeliverer,
    KeyframeRequestFn,
};
use crate::direct_stream::{DirectPacket, DirectStreamWriter};
use crate::gaming_transport::CtrlGamingUdpChannel;
use crate::logger::{log_info, log_warn};
use crate::platform::detect_local_display_capabilities;
use crate::session::local_capabilities;
use crate::session::network::now_unix_ms;
use crate::session::state::{ControllerPhase, SessionStore};

/// Heartbeat ping interval once a session is approved.
const CONTROLLER_PING_INTERVAL: Duration = Duration::from_secs(2);

/// Dead-peer watchdog timeout on the controller side.
const CONTROLLER_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(15);

/// Commands sent from `DesktopEngine` to the active Controller worker thread.
pub(crate) enum ControllerCommand {
    ApplyOfflineAnswer { code: String },
    SendControl(ControlMessage),
    SetGamingMode(bool),
    SetAudioEnabled(bool),
    Disconnect { reason: String },
}

struct DirectControlSink<'a>(&'a DirectStreamWriter);

impl ControllerControlSink for DirectControlSink<'_> {
    fn send_control(&mut self, msg: &ControlMessage) -> Result<(), String> {
        self.0.send_control(msg).map_err(|e| e.to_string())
    }
}

struct WebRtcControlSink<'a>(&'a mut W2wRtcSession);

impl ControllerControlSink for WebRtcControlSink<'_> {
    fn send_control(&mut self, msg: &ControlMessage) -> Result<(), String> {
        self.0.send_control(msg).map_err(|e| e.to_string())
    }
}

/// Active DirectStream Controller: 2-thread architecture with pure blocking reader (`read_timeout=None`),
/// instant UI repaint on decoded frame, real-time `"WA"` + `W2U 0x07` audio playback, immediate <1-2ms
/// control dispatch, and 15s dead-peer watchdog.
pub(crate) fn drive_controller_direct_session(
    shared: Arc<SessionStore>,
    rx: Receiver<ControllerCommand>,
    probed: ProbedDirectConnection,
    remote_name: String,
    remote_platform: Option<Platform>,
    transport_label: String,
) {
    let peer_ip = probed.target.ip();
    let remote_addr = probed.target.to_string();
    let sas_code = probed.sas_code;
    let is_encrypted = probed.is_encrypted;
    let writer = probed.writer;
    let mut reader = probed.reader;
    let first_packet = probed.first_packet;

    {
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::AwaitingHostApproval;
        c.remote_name = remote_name.clone();
        c.remote_platform = remote_platform;
        c.remote_addr = remote_addr.clone();
        c.transport_label = transport_label.clone();
        c.sas_code = sas_code.clone();
        c.remote_display_info = None;
        c.gaming_mode = shared.gaming.enabled.load(Ordering::Relaxed);
        c.audio_enabled = shared.audio_enabled.load(Ordering::Acquire);
        c.is_encrypted = is_encrypted;
        c.udp_active = false;
        c.bitrate_kbps = 0.0;
        c.loss_permille = 0;
        c.status_text = format!(
            "Connected to {remote_name} — verify SAS {sas_code} on host and wait for Accept"
        );
    }
    shared.request_ui_repaint();

    let (mut audio_sink, audio_tx) = ControllerAudioSink::start(Arc::clone(&shared));
    let approved = Arc::new(AtomicBool::new(false));
    let session_closed = Arc::new(AtomicBool::new(false));
    let last_rx_ms = Arc::new(AtomicU64::new(now_unix_ms()));
    let udp_channel_holder: Arc<Mutex<Option<CtrlGamingUdpChannel>>> = Arc::new(Mutex::new(None));

    // Thread 1: dedicated blocking `w2w-ctrl-reader` (read_timeout = None, zero polling sleep!)
    let reader_shared = Arc::clone(&shared);
    let reader_writer = writer.clone();
    let kf_writer = writer.clone();
    let on_request_keyframe: KeyframeRequestFn = Arc::new(move || {
        let _ = kf_writer.send_control(&ControlMessage::RequestKeyframe);
    });
    let reader_approved = Arc::clone(&approved);
    let reader_closed = Arc::clone(&session_closed);
    let reader_last_rx = Arc::clone(&last_rx_ms);
    let reader_udp_holder = Arc::clone(&udp_channel_holder);
    let reader_audio_tx = audio_tx;
    let mut core = ControllerSessionCore {
        remote_name: remote_name.clone(),
        remote_platform,
        remote_addr,
        transport_label,
        sas_code,
        peer_ip: Some(peer_ip),
        pending_offer: None,
        udp_channel_holder: Arc::clone(&reader_udp_holder),
        session_closed: Arc::clone(&reader_closed),
        on_request_keyframe: Some(Arc::clone(&on_request_keyframe)),
    };

    let reader_handle = thread::Builder::new()
        .name("w2w-ctrl-reader".into())
        .spawn(move || {
            let _ = reader.set_read_timeout(None);
            let mut deliverer = FrameDeliverer::new(
                Arc::clone(&reader_shared),
                Some(Arc::clone(&on_request_keyframe)),
            );
            let mut pending_first = Some(first_packet);

            loop {
                let pkt = if let Some(first) = pending_first.take() {
                    first
                } else {
                    match reader.read_packet() {
                        Ok(Some(p)) => p,
                        Ok(None) => continue,
                        Err(e) => {
                            if !reader_closed.load(Ordering::Acquire) {
                                let reason = format!("Connection closed: {e}");
                                log_info(
                                    "connect",
                                    format!(
                                        "Controller session ended ({}): {reason}",
                                        core.remote_name
                                    ),
                                );
                                let mut c = reader_shared.controller.lock().unwrap();
                                c.phase = ControllerPhase::Disconnected;
                                c.status_text = reason;
                                drop(c);
                                reader_shared.request_ui_repaint();
                            }
                            reader_closed.store(true, Ordering::Release);
                            break;
                        }
                    }
                };

                reader_last_rx.store(now_unix_ms(), Ordering::Relaxed);

                match pkt {
                    DirectPacket::Control(msg) => {
                        let mut sink = DirectControlSink(&reader_writer);
                        match core.handle_control(
                            &reader_shared,
                            &mut sink,
                            Some(Arc::clone(&reader_last_rx)),
                            &reader_audio_tx,
                            msg,
                        ) {
                            ControlOutcome::Continue => {}
                            ControlOutcome::Approved => {
                                reader_approved.store(true, Ordering::Release);
                            }
                            ControlOutcome::Disconnected(text) => {
                                log_info(
                                    "connect",
                                    format!(
                                        "Controller session ended ({}): {text}",
                                        core.remote_name
                                    ),
                                );
                                let mut c = reader_shared.controller.lock().unwrap();
                                c.phase = ControllerPhase::Disconnected;
                                c.status_text = text;
                                drop(c);
                                reader_shared.request_ui_repaint();
                                reader_closed.store(true, Ordering::Release);
                                reader_writer.close();
                                break;
                            }
                            ControlOutcome::Rejected => {
                                reader_closed.store(true, Ordering::Release);
                                reader_writer.close();
                                break;
                            }
                        }
                    }
                    DirectPacket::Media(media) => {
                        deliverer.deliver(
                            &reader_shared,
                            media.header.codec,
                            media.header.is_keyframe(),
                            media.header.rotation_deg(),
                            media.header.width,
                            media.header.height,
                            &media.payload,
                        );
                    }
                    DirectPacket::Audio(audio_frame) => {
                        reader_audio_tx.push(audio_frame);
                    }
                }
            }
        })
        .ok();

    // Thread 2 (this thread): immediate <1-2ms control writer + 2s Ping + 15s watchdog.
    let mut ping_seq: u64 = 1;
    let mut last_ping = Instant::now();

    while !shared.shutdown_flag.load(Ordering::Relaxed) && !session_closed.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(ControllerCommand::Disconnect { reason }) => {
                session_closed.store(true, Ordering::Release);
                let _ = writer.send_control(&ControlMessage::Disconnect { reason });
                break;
            }
            Ok(ControllerCommand::SendControl(msg)) => {
                if approved.load(Ordering::Acquire) {
                    if let Err(e) = writer.send_control(&msg) {
                        log_warn("connect", format!("Control write failed: {e}"));
                        break;
                    }
                }
            }
            Ok(ControllerCommand::SetGamingMode(enabled)) => {
                if approved.load(Ordering::Acquire) {
                    let (_w, _h, local_hz) = detect_local_display_capabilities();
                    let _ = writer.send_control(&ControlMessage::GamingModeConfig {
                        enabled,
                        target_fps: local_hz.clamp(60, 360),
                        target_bitrate_kbps: if enabled { 30_000 } else { 4_500 },
                        preferred_codec: local_preferred_gaming_codec(),
                    });
                }
            }
            Ok(ControllerCommand::SetAudioEnabled(enabled)) => {
                if approved.load(Ordering::Acquire) {
                    let _ = writer.send_control(&build_audio_config_msg(enabled));
                }
            }
            Ok(ControllerCommand::ApplyOfflineAnswer { .. }) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if approved.load(Ordering::Acquire) {
            if let Ok(guard_udp) = udp_channel_holder.lock() {
                if let Some(ch) = guard_udp.as_ref() {
                    let tel = ch.telemetry();
                    let rtt_ms = {
                        let mut c = shared.controller.lock().unwrap();
                        c.loss_permille = tel.loss_permille;
                        if tel.bitrate_kbps > 0.0 {
                            c.bitrate_kbps = tel.bitrate_kbps;
                        }
                        if let Some(ms) = tel.rtt_ms {
                            c.rtt_ms = Some(ms);
                        }
                        c.rtt_ms.unwrap_or(0)
                    };
                    #[cfg(target_os = "windows")]
                    if shared.gaming.d3d11_viewer_active.load(Ordering::Acquire) {
                        if let Ok(vguard) = shared.gaming.d3d11_viewer.read() {
                            if let Some(viewer) = vguard.as_ref() {
                                let kbps = if tel.bitrate_kbps > 0.0 {
                                    tel.bitrate_kbps as u32
                                } else {
                                    tel.host_enc_bitrate_kbps
                                };
                                viewer.update_link_telemetry(
                                    tel.host_capture_us,
                                    tel.host_encode_us,
                                    tel.host_queue_us,
                                    rtt_ms,
                                    kbps,
                                    tel.loss_permille,
                                );
                            }
                        }
                    }
                    #[cfg(not(target_os = "windows"))]
                    let _ = rtt_ms;
                }
            }
            if last_ping.elapsed() >= CONTROLLER_PING_INTERVAL {
                last_ping = Instant::now();
                let seq = ping_seq;
                ping_seq += 1;
                if let Err(e) = writer.send_control(&ControlMessage::Ping {
                    seq,
                    sent_ms: now_unix_ms(),
                }) {
                    log_warn("connect", format!("Heartbeat ping failed: {e}"));
                    break;
                }
            }

            let silent_ms = now_unix_ms().saturating_sub(last_rx_ms.load(Ordering::Relaxed));
            if silent_ms >= CONTROLLER_WATCHDOG_TIMEOUT.as_millis() as u64 {
                log_warn(
                    "connect",
                    format!(
                        "Remote host '{remote_name}' silent for {silent_ms}ms — watchdog disconnect"
                    ),
                );
                let mut c = shared.controller.lock().unwrap();
                c.phase = ControllerPhase::Disconnected;
                c.status_text = "Connection lost (remote host timed out)".into();
                drop(c);
                shared.request_ui_repaint();
                break;
            }
        }
    }

    session_closed.store(true, Ordering::Release);
    shared.gaming.set_ctrl_udp_input_tx(None);
    let old_udp = udp_channel_holder.lock().ok().and_then(|mut g| g.take());
    if let Some(mut ch) = old_udp {
        ch.shutdown();
    }
    writer.close();
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    audio_sink.shutdown();
    shared.update_lan_discovery_pause();
}

/// Active WebRTC Controller session loop (`str0m` DTLS-SRTP + optional `W2U`/`W2I` Gaming UDP).
#[allow(clippy::too_many_arguments)]
pub(crate) fn drive_controller_webrtc_session(
    shared: Arc<SessionStore>,
    rx: Receiver<ControllerCommand>,
    mut rtc: Box<W2wRtcSession>,
    local_name: String,
    local_platform: Platform,
    remote_name: String,
    remote_platform: Option<Platform>,
    remote_addr: String,
    transport_label: String,
    sas_code: String,
) {
    {
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::AwaitingHostApproval;
        c.remote_name = remote_name.clone();
        c.remote_platform = remote_platform;
        c.remote_addr = remote_addr.clone();
        c.transport_label = transport_label.clone();
        c.sas_code = sas_code.clone();
        c.remote_display_info = None;
        c.audio_enabled = shared.audio_enabled.load(Ordering::Acquire);
        c.is_encrypted = true;
        c.status_text = format!(
            "Connected to {remote_name} — verify SAS {sas_code} on host and wait for Accept"
        );
    }
    shared.request_ui_repaint();

    let (mut audio_sink, audio_tx) = ControllerAudioSink::start(Arc::clone(&shared));
    let peer_ip_opt: Option<IpAddr> = remote_addr.parse::<SocketAddr>().ok().map(|a| a.ip());
    let session_closed = Arc::new(AtomicBool::new(false));
    let udp_channel_holder: Arc<Mutex<Option<CtrlGamingUdpChannel>>> = Arc::new(Mutex::new(None));
    let kf_req_flag = Arc::new(AtomicBool::new(false));
    let kf_req_cb_flag = Arc::clone(&kf_req_flag);
    let on_request_keyframe: KeyframeRequestFn = Arc::new(move || {
        kf_req_cb_flag.store(true, Ordering::Release);
    });
    let mut core = ControllerSessionCore {
        remote_name: remote_name.clone(),
        remote_platform,
        remote_addr: remote_addr.clone(),
        transport_label,
        sas_code: sas_code.clone(),
        peer_ip: peer_ip_opt,
        pending_offer: None,
        udp_channel_holder: Arc::clone(&udp_channel_holder),
        session_closed: Arc::clone(&session_closed),
        on_request_keyframe: Some(Arc::clone(&on_request_keyframe)),
    };

    let mut auth_sent = false;
    let mut approved = false;
    let mut deliverer = FrameDeliverer::new(Arc::clone(&shared), Some(on_request_keyframe));
    let pacer = HighResPacer::new();
    let mut ping_seq: u64 = 1;
    let mut last_ping = Instant::now();
    let mut last_rx = Instant::now();
    let handshake_deadline = Instant::now() + Duration::from_secs(15);

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        if !auth_sent {
            if rtc.channels_ready() {
                let req = ControlMessage::AuthRequest {
                    controller_name: local_name.clone(),
                    controller_platform: local_platform,
                    sas_code: sas_code.clone(),
                    caps: local_capabilities(),
                };
                if let Err(e) = rtc.send_control(&req) {
                    set_controller_failure(&shared, remote_platform, &remote_addr, &e.to_string());
                    break;
                }
                auth_sent = true;
            } else if Instant::now() > handshake_deadline {
                set_controller_failure(
                    &shared,
                    remote_platform,
                    &remote_addr,
                    "Timed out establishing ICE/DTLS-SRTP DataChannels",
                );
                break;
            }
        }

        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                ControllerCommand::Disconnect { reason } => {
                    session_closed.store(true, Ordering::Release);
                    shared.gaming.set_ctrl_udp_input_tx(None);
                    let old_udp = udp_channel_holder.lock().ok().and_then(|mut g| g.take());
                    if let Some(mut ch) = old_udp {
                        ch.shutdown();
                    }
                    let _ = rtc.send_control(&ControlMessage::Disconnect { reason });
                    rtc.disconnect();
                    drop(audio_tx);
                    audio_sink.shutdown();
                    shared.update_lan_discovery_pause();
                    return;
                }
                ControllerCommand::SendControl(msg) => {
                    if approved {
                        let _ = rtc.send_control(&msg);
                    }
                }
                ControllerCommand::SetGamingMode(enabled) => {
                    if approved {
                        let (_w, _h, local_hz) = detect_local_display_capabilities();
                        let _ = rtc.send_control(&ControlMessage::GamingModeConfig {
                            enabled,
                            target_fps: local_hz.clamp(60, 360),
                            target_bitrate_kbps: if enabled { 30_000 } else { 4_500 },
                            preferred_codec: local_preferred_gaming_codec(),
                        });
                    }
                }
                ControllerCommand::SetAudioEnabled(enabled) => {
                    if approved {
                        let _ = rtc.send_control(&build_audio_config_msg(enabled));
                    }
                }
                ControllerCommand::ApplyOfflineAnswer { .. } => {}
            }
        }

        if approved && kf_req_flag.swap(false, Ordering::AcqRel) {
            let _ = rtc.send_control(&ControlMessage::RequestKeyframe);
        }

        if let Ok(guard_udp) = udp_channel_holder.lock() {
            if let Some(ch) = guard_udp.as_ref() {
                let tel = ch.telemetry();
                let rtt_ms = if let Ok(mut c) = shared.controller.lock() {
                    c.loss_permille = tel.loss_permille;
                    if tel.bitrate_kbps > 0.0 {
                        c.bitrate_kbps = tel.bitrate_kbps;
                    }
                    if let Some(ms) = tel.rtt_ms {
                        c.rtt_ms = Some(ms);
                    }
                    c.rtt_ms.unwrap_or(0)
                } else {
                    0
                };
                #[cfg(target_os = "windows")]
                if shared.gaming.d3d11_viewer_active.load(Ordering::Acquire) {
                    if let Ok(vguard) = shared.gaming.d3d11_viewer.read() {
                        if let Some(viewer) = vguard.as_ref() {
                            let kbps = if tel.bitrate_kbps > 0.0 {
                                tel.bitrate_kbps as u32
                            } else {
                                tel.host_enc_bitrate_kbps
                            };
                            viewer.update_link_telemetry(
                                tel.host_capture_us,
                                tel.host_encode_us,
                                tel.host_queue_us,
                                rtt_ms,
                                kbps,
                                tel.loss_permille,
                            );
                        }
                    }
                }
                #[cfg(not(target_os = "windows"))]
                let _ = rtt_ms;
            }
        }

        if approved && last_ping.elapsed() >= CONTROLLER_PING_INTERVAL {
            last_ping = Instant::now();
            let seq = ping_seq;
            ping_seq += 1;
            let _ = rtc.send_control(&ControlMessage::Ping {
                seq,
                sent_ms: now_unix_ms(),
            });
        }

        if approved && last_rx.elapsed() >= CONTROLLER_WATCHDOG_TIMEOUT {
            let mut c = shared.controller.lock().unwrap();
            c.phase = ControllerPhase::Disconnected;
            c.status_text = "WebRTC peer timed out".into();
            drop(c);
            shared.request_ui_repaint();
            break;
        }

        let mut disconnect_reason: Option<String> = None;
        let mut rejected = false;
        match rtc.poll() {
            Ok(events) => {
                for ev in events {
                    last_rx = Instant::now();
                    match ev {
                        RtcSessionEvent::ControlMessage(msg) => {
                            let mut sink = WebRtcControlSink(&mut rtc);
                            match core.handle_control(&shared, &mut sink, None, &audio_tx, msg) {
                                ControlOutcome::Continue => {}
                                ControlOutcome::Approved => {
                                    approved = true;
                                }
                                ControlOutcome::Disconnected(reason) => {
                                    disconnect_reason = Some(reason);
                                }
                                ControlOutcome::Rejected => {
                                    rejected = true;
                                    break;
                                }
                            }
                        }
                        RtcSessionEvent::MediaFrame(media) => {
                            deliverer.deliver(
                                &shared,
                                media.header.codec,
                                media.header.is_keyframe(),
                                media.header.rotation_deg(),
                                media.header.width,
                                media.header.height,
                                &media.payload,
                            );
                        }
                        RtcSessionEvent::Disconnected => {
                            disconnect_reason = Some("WebRTC session disconnected".into());
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => disconnect_reason = Some(format!("WebRTC error: {e}")),
        }

        if rejected {
            break;
        }

        if let Some(reason) = disconnect_reason {
            log_info(
                "connect",
                format!("Controller session ended ({remote_name}): {reason}"),
            );
            let mut c = shared.controller.lock().unwrap();
            c.phase = ControllerPhase::Disconnected;
            c.status_text = reason;
            drop(c);
            shared.request_ui_repaint();
            break;
        }

        // High-resolution 1ms poll pacing (avoids Windows 15.625ms default timer ceiling).
        pacer.sleep_us(1_000);
    }

    session_closed.store(true, Ordering::Release);
    shared.gaming.set_ctrl_udp_input_tx(None);
    let old_udp = udp_channel_holder.lock().ok().and_then(|mut g| g.take());
    if let Some(mut ch) = old_udp {
        ch.shutdown();
    }
    rtc.disconnect();
    drop(audio_tx);
    audio_sink.shutdown();
    shared.update_lan_discovery_pause();
}

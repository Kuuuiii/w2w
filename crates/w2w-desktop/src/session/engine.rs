//! `DesktopEngine`: top-level coordinator managing LAN discovery, on-demand Host worker,
//! outbound Controller sessions, Gaming Mode + Windows D3D11 240Hz viewer, and Real-Time Audio.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use eframe::egui;
use w2w_core::{
    diagnose_single_endpoint, DiscoveredPeer, StunClient, DEFAULT_STUN_SERVER_A,
    DEFAULT_STUN_SERVER_B,
};
use w2w_proto::{
    decode_signal, ControlMessage, DiagnosticSeverity, DiagnosticTriplet, GamingInputPacket,
    NatType, Platform, SignalRole,
};

use super::controller::dialer::{run_controller_direct_worker, run_controller_offline_worker};
use super::controller::ControllerCommand;
use super::host::gaming::gaming_input_to_fallback_control;
use super::host::{run_host_worker, HostCommand};
use super::network::{
    detect_device_name, extract_direct_candidates, random_hex, run_discovery_loop,
    scan_local_network,
};
use super::state::{
    ControllerPhase, ControllerSnapshot, DecodedRemoteFrame, HostSnapshot, NetworkSnapshot,
    RepaintNotifier, SessionStore, TransportMode,
};
use crate::codec::is_h264_compiled;
use crate::direct_stream::DEFAULT_HOST_PORT;
use crate::logger::{log_error, log_info, log_warn};
use crate::qr::{parse_direct_target, ParsedTarget};

/// Main desktop P2P coordinator owned by the UI (or headless runner).
pub struct DesktopEngine {
    shared: Arc<SessionStore>,
    host_tx: Mutex<Option<Sender<HostCommand>>>,
    host_thread: Mutex<Option<JoinHandle<()>>>,
    ctrl_tx: Mutex<Option<Sender<ControllerCommand>>>,
    ctrl_thread: Mutex<Option<JoinHandle<()>>>,
    discovery_thread: Option<JoinHandle<()>>,
    preferred_host_port: u16,
    prefer_h264: AtomicBool,
}

impl DesktopEngine {
    /// Construct the desktop engine and start passive UDP 47820 LAN discovery.
    /// Does NOT open any Host TCP listening port until `start_hosting()` is explicitly called.
    pub fn new(device_name: Option<String>, preferred_host_port: u16) -> Self {
        let device_id = format!("w2w-{}", random_hex(6));
        let device_name = device_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(detect_device_name);
        let platform = Platform::current();
        let (interfaces, profile) = scan_local_network(platform, NatType::Unknown, Vec::new());
        let preflight = diagnose_single_endpoint(&profile);

        log_info(
            "engine",
            format!(
                "DesktopEngine initialized: name='{}', platform={}, lan_ipv4={}, global_ipv6={}, overlay_count={}",
                device_name,
                platform.as_str(),
                profile.has_lan_ipv4,
                profile.has_global_ipv6,
                profile.overlay_ips.len()
            ),
        );

        let shared = Arc::new(SessionStore::new(NetworkSnapshot {
            device_id,
            device_name,
            platform,
            interfaces,
            profile,
            preflight_diagnostic: preflight,
            peers: Vec::new(),
            stun_probing: false,
        }));

        let disc_shared = Arc::clone(&shared);
        let discovery_thread = thread::Builder::new()
            .name("w2w-lan-discovery".into())
            .spawn(move || run_discovery_loop(disc_shared))
            .ok();

        Self {
            shared,
            host_tx: Mutex::new(None),
            host_thread: Mutex::new(None),
            ctrl_tx: Mutex::new(None),
            ctrl_thread: Mutex::new(None),
            discovery_thread,
            preferred_host_port: if preferred_host_port == 0 {
                DEFAULT_HOST_PORT
            } else {
                preferred_host_port
            },
            prefer_h264: AtomicBool::new(is_h264_compiled()),
        }
    }

    /// Register a UI-agnostic callback woken immediately on new frames or session transitions.
    pub fn set_repaint_notifier(&self, notifier: RepaintNotifier) {
        if let Ok(mut guard) = self.shared.repaint_notifier.write() {
            *guard = Some(notifier);
        }
    }

    /// Thin `egui::Context` convenience adapter wrapping [`Self::set_repaint_notifier`].
    pub fn set_egui_context(&self, ctx: egui::Context) {
        self.set_repaint_notifier(Arc::new(move || ctx.request_repaint()));
    }

    pub fn prefer_h264(&self) -> bool {
        self.prefer_h264.load(Ordering::Relaxed)
    }

    pub fn set_prefer_h264(&self, enabled: bool) {
        self.prefer_h264
            .store(enabled && is_h264_compiled(), Ordering::Relaxed);
    }

    /// Returns `true` when the user has explicitly opted into legacy v1.3.2 plaintext TCP interop.
    /// Defaults to `false` (Fail-Closed `"WE"` AES-128-GCM).
    pub fn allow_legacy_plaintext(&self) -> bool {
        self.shared.allow_legacy_plaintext.load(Ordering::Acquire)
    }

    /// Explicitly toggle legacy v1.3.2 unencrypted DirectStream TCP fallback (trusted LAN/Overlay only).
    pub fn set_allow_legacy_plaintext(&self, allow: bool) {
        self.shared
            .allow_legacy_plaintext
            .store(allow, Ordering::Release);
        log_info(
            "security",
            format!("Legacy plaintext DirectStream TCP opt-in changed: allow={allow}"),
        );
        self.shared.request_ui_repaint();
    }

    /// Returns `true` if real-time audio sharing / playback is enabled (unmuted).
    pub fn audio_enabled(&self) -> bool {
        self.shared.audio_enabled.load(Ordering::Acquire)
    }

    /// Enable or mute real-time system audio (can be toggled before or during an active session).
    pub fn set_audio_enabled(&self, enabled: bool) {
        self.shared.audio_enabled.store(enabled, Ordering::Release);
        if let Ok(mut h) = self.shared.host.lock() {
            h.audio_enabled = enabled;
        }
        if let Ok(mut c) = self.shared.controller.lock() {
            c.audio_enabled = enabled;
            if !enabled {
                c.audio_active = false;
            }
        }
        if let Some(tx) = self.host_tx.lock().unwrap().as_ref() {
            let _ = tx.send(HostCommand::SetAudioEnabled(enabled));
        }
        if let Some(tx) = self.ctrl_tx.lock().unwrap().as_ref() {
            let _ = tx.send(ControllerCommand::SetAudioEnabled(enabled));
        }
        log_info(
            "audio",
            format!("Real-time audio toggled: enabled={enabled}"),
        );
        self.shared.request_ui_repaint();
    }

    /// Returns `true` if Gaming Mode (1080p up to 240Hz zero-copy GPU + encrypted UDP) is enabled.
    pub fn gaming_mode(&self) -> bool {
        self.shared.gaming.enabled.load(Ordering::Relaxed)
    }

    /// Enable or disable Gaming Mode (can be toggled before or during an active session).
    pub fn set_gaming_mode(&self, enabled: bool) {
        self.shared.gaming.enabled.store(enabled, Ordering::Relaxed);
        if let Ok(mut h) = self.shared.host.lock() {
            h.gaming_mode = enabled;
        }
        if let Ok(mut c) = self.shared.controller.lock() {
            c.gaming_mode = enabled;
        }
        if let Some(tx) = self.host_tx.lock().unwrap().as_ref() {
            let _ = tx.send(HostCommand::SetGamingMode(enabled));
        }
        if let Some(tx) = self.ctrl_tx.lock().unwrap().as_ref() {
            let _ = tx.send(ControllerCommand::SetGamingMode(enabled));
        }
        self.shared.update_lan_discovery_pause();
        log_info("gaming", format!("Gaming Mode toggled: enabled={enabled}"));
        self.shared.request_ui_repaint();
    }

    /// Returns `true` while the dedicated Windows D3D11 Flip-Model 240Hz viewer window is open.
    pub fn is_d3d11_viewer_active(&self) -> bool {
        self.shared
            .gaming
            .d3d11_viewer_active
            .load(Ordering::Acquire)
    }

    /// Launch the dedicated Windows D3D11 Flip-Model 240Hz fullscreen gaming window (`egui` suspended to 0 Hz).
    pub fn open_d3d11_gaming_viewer(&self) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            if self.is_d3d11_viewer_active() {
                return Ok(());
            }
            // Join and drop any previously exited D3D11 viewer handle before spawning a new one.
            self.shared.gaming.close_d3d11_viewer();
            let remote_name = self.shared.controller.lock().unwrap().remote_name.clone();
            let title = format!("w2w Gaming 240Hz — {remote_name}");
            let shared_for_input = Arc::clone(&self.shared);
            let ctrl_tx_fallback = self.ctrl_tx.lock().unwrap().clone();
            let ctrl_tx_for_kf = ctrl_tx_fallback.clone();

            let viewer = crate::gpu_win::D3d11GamingViewer::spawn(
                title,
                Arc::clone(&self.shared.gaming.d3d11_viewer_active),
                move |pkt| {
                    // Hot path: zero-alloc encrypted W2I UDP binary input!
                    if !shared_for_input.gaming.try_send_udp_input(&pkt) {
                        if let Some(tx) = ctrl_tx_fallback.as_ref() {
                            if let Some(msg) = gaming_input_to_fallback_control(&pkt) {
                                let _ = tx.send(ControllerCommand::SendControl(msg));
                            }
                        }
                    }
                },
            )?;
            if let Some(tx_kf) = ctrl_tx_for_kf {
                viewer.set_on_request_keyframe(Arc::new(move || {
                    let _ = tx_kf.send(ControllerCommand::SendControl(
                        ControlMessage::RequestKeyframe,
                    ));
                }));
            }
            self.shared.gaming.set_d3d11_viewer(viewer);
            if let Ok(mut c) = self.shared.controller.lock() {
                c.d3d11_viewer_active = true;
            }
            self.send_control(ControlMessage::RequestKeyframe);
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            Err("Fullscreen D3D11 240Hz Gaming Viewer is only available on Windows".into())
        }
    }

    /// Close the dedicated Windows D3D11 Flip-Model 240Hz viewer window if open.
    pub fn close_d3d11_gaming_viewer(&self) {
        #[cfg(target_os = "windows")]
        self.shared.gaming.close_d3d11_viewer();
        self.shared
            .gaming
            .d3d11_viewer_active
            .store(false, Ordering::Release);
        if let Ok(mut c) = self.shared.controller.lock() {
            c.d3d11_viewer_active = false;
        }
        self.shared.request_ui_repaint();
    }

    /// Send a binary `GamingInputPacket` over encrypted `W2I` UDP when active (else fallback).
    pub fn send_gaming_input(&self, pkt: GamingInputPacket) {
        if !self.shared.gaming.try_send_udp_input(&pkt) {
            if let Some(msg) = gaming_input_to_fallback_control(&pkt) {
                self.send_control(msg);
            }
        }
    }

    pub fn network_snapshot(&self) -> NetworkSnapshot {
        self.shared.network.lock().unwrap().clone()
    }

    pub fn host_snapshot(&self) -> HostSnapshot {
        self.shared.host.lock().unwrap().clone()
    }

    pub fn controller_snapshot(&self) -> ControllerSnapshot {
        let mut snap = self.shared.controller.lock().unwrap().clone();
        snap.d3d11_viewer_active = self
            .shared
            .gaming
            .d3d11_viewer_active
            .load(Ordering::Acquire);
        snap
    }

    pub fn latest_remote_frame(&self) -> Option<Arc<DecodedRemoteFrame>> {
        self.shared.latest_frame.lock().unwrap().clone()
    }

    /// Rescan local network interfaces (Overlay / LAN / IPv6) immediately.
    pub fn refresh_network_interfaces(&self) {
        let mut net = self.shared.network.lock().unwrap();
        let nat = net.profile.nat_type;
        let pub_ep = net.profile.public_endpoints.clone();
        let (ifaces, profile) = scan_local_network(net.platform, nat, pub_ep);
        net.interfaces = ifaces;
        net.preflight_diagnostic = diagnose_single_endpoint(&profile);
        net.profile = profile;
    }

    /// Run an asynchronous dual-STUN probe to classify NAT behavior and populate public endpoints.
    pub fn trigger_stun_probe(&self) {
        {
            let mut net = self.shared.network.lock().unwrap();
            if net.stun_probing {
                return;
            }
            net.stun_probing = true;
        }
        let shared = Arc::clone(&self.shared);
        let _ = thread::Builder::new()
            .name("w2w-stun-probe".into())
            .spawn(move || {
                let report = StunClient::probe_dual_stack(
                    DEFAULT_STUN_SERVER_A,
                    DEFAULT_STUN_SERVER_B,
                    Duration::from_secs(2),
                );
                let mut endpoints = Vec::new();
                if let Some(a) = report.mapped_a {
                    endpoints.push(a.to_string());
                }
                if let Some(v6) = report.mapped_v6 {
                    endpoints.push(v6.to_string());
                }
                let mut net = shared.network.lock().unwrap();
                let (ifaces, profile) =
                    scan_local_network(net.platform, report.nat_type, endpoints);
                net.interfaces = ifaces;
                net.preflight_diagnostic = diagnose_single_endpoint(&profile);
                net.profile = profile;
                net.stun_probing = false;
                drop(net);
                shared.request_ui_repaint();
            });
    }

    // -------------------------------------------------------------------------
    // Host (Controlled) lifecycle — On-demand only!
    // -------------------------------------------------------------------------

    /// Start on-demand Host listening. Safe to call only when user explicitly enables hosting.
    pub fn start_hosting(&self) {
        if self.host_tx.lock().unwrap().is_some() {
            return;
        }
        self.refresh_network_interfaces();
        log_info(
            "host",
            format!(
                "Starting on-demand host listener (preferred_port={}, prefer_h264={})",
                self.preferred_host_port,
                self.prefer_h264()
            ),
        );
        let (tx, rx) = mpsc::channel();
        *self.host_tx.lock().unwrap() = Some(tx);

        let shared = Arc::clone(&self.shared);
        let preferred_port = self.preferred_host_port;
        let prefer_h264 = self.prefer_h264();

        let handle = thread::Builder::new()
            .name("w2w-host-worker".into())
            .spawn(move || run_host_worker(shared, rx, preferred_port, prefer_h264))
            .ok();
        *self.host_thread.lock().unwrap() = handle;
    }

    /// Stop hosting immediately, closing all listening sockets and active sessions.
    pub fn stop_hosting(&self) {
        let had_host = self.host_tx.lock().unwrap().is_some();
        if let Some(tx) = self.host_tx.lock().unwrap().take() {
            let _ = tx.send(HostCommand::Stop);
        }
        if let Some(handle) = self.host_thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        *self.shared.host_beacon_port.lock().unwrap() = None;
        let prev_gaming = self.shared.gaming.enabled.load(Ordering::Relaxed);
        let prev_audio = self.shared.audio_enabled.load(Ordering::Acquire);
        let reset_snap = HostSnapshot {
            gaming_mode: prev_gaming,
            audio_enabled: prev_audio,
            ..Default::default()
        };
        *self.shared.host.lock().unwrap() = reset_snap;
        self.shared.update_lan_discovery_pause();
        self.shared.request_ui_repaint();
        if had_host {
            log_info("host", "Host listener stopped and all sockets closed");
        }
    }

    /// Confirm the pending remote assistance request after the local user checks the 4-digit SAS.
    pub fn host_accept_pending(&self) {
        let pending = self.shared.host.lock().unwrap().pending_approval.clone();
        if let Some(req) = pending {
            log_info(
                "host",
                format!(
                    "Local user ACCEPTED request from '{}' ({}) with SAS {}",
                    req.controller_name, req.remote_addr, req.sas_code
                ),
            );
            if let Some(tx) = self.host_tx.lock().unwrap().as_ref() {
                let _ = tx.send(HostCommand::Accept {
                    session_id: req.session_id,
                    sas_code: req.sas_code,
                });
            }
        }
    }

    /// Reject the pending remote assistance request.
    pub fn host_reject_pending(&self, reason: &str) {
        log_warn("host", format!("Local user REJECTED request: {reason}"));
        if let Some(tx) = self.host_tx.lock().unwrap().as_ref() {
            let _ = tx.send(HostCommand::Reject {
                reason: reason.to_string(),
            });
        }
    }

    /// Import a controller's offline `w2w1:...` Offer code while hosting, generating an Answer code.
    pub fn host_import_offline_offer(&self, offer_code: String) {
        if self.host_tx.lock().unwrap().is_none() {
            self.start_hosting();
            thread::sleep(Duration::from_millis(20));
        }
        if let Some(tx) = self.host_tx.lock().unwrap().as_ref() {
            let _ = tx.send(HostCommand::ImportOfflineOffer { code: offer_code });
        }
    }

    // -------------------------------------------------------------------------
    // Controller (Viewer) lifecycle
    // -------------------------------------------------------------------------

    fn infer_peer_platform(&self, targets: &[SocketAddr]) -> Option<Platform> {
        let net = self.shared.network.lock().unwrap();
        for target in targets {
            let ip = target.ip();
            let ip_str = ip.to_string();
            for peer in &net.peers {
                if peer.source_addr.ip() == ip
                    || peer.beacon.overlay_ips.iter().any(|o| o == &ip_str)
                {
                    return Some(peer.beacon.platform);
                }
            }
        }
        None
    }

    /// Connect to a LAN/Overlay discovered peer with automatic Overlay-first candidate ordering.
    pub fn connect_to_peer(&self, peer: &DiscoveredPeer, mode: TransportMode) {
        let mut addrs = Vec::new();
        for ip_str in &peer.beacon.overlay_ips {
            if let Ok(ip) = ip_str.parse::<IpAddr>() {
                addrs.push(SocketAddr::new(ip, peer.beacon.signal_port));
            }
        }
        let lan_addr = SocketAddr::new(peer.source_addr.ip(), peer.beacon.signal_port);
        if !addrs.contains(&lan_addr) {
            addrs.push(lan_addr);
        }

        let effective_mode = match mode {
            TransportMode::Auto => {
                if matches!(peer.beacon.platform, Platform::Android | Platform::Ios) {
                    TransportMode::DirectStream
                } else {
                    TransportMode::Auto
                }
            }
            other => other,
        };

        log_info(
            "connect",
            format!(
                "Connecting to discovered peer '{}' ({}) via {:?} candidates={:?}",
                peer.beacon.device_name, peer.beacon.platform, effective_mode, addrs
            ),
        );

        self.connect_direct_targets(
            addrs,
            peer.beacon.device_name.clone(),
            Some(peer.beacon.platform),
            effective_mode,
        );
    }

    /// Connect directly to a LAN / Overlay IPv4 address (with optional `:port`, defaulting to 47821).
    pub fn connect_lan_ip(&self, raw: &str, mode: TransportMode) {
        let trimmed = raw.trim();
        log_info(
            "connect",
            format!("LAN IPv4 direct connect requested: '{trimmed}' (mode={mode:?})"),
        );

        match parse_direct_target(trimmed, DEFAULT_HOST_PORT) {
            Ok(ParsedTarget::DirectIpv4(addr)) => {
                let inferred = self.infer_peer_platform(&[addr]);
                self.connect_direct_targets(vec![addr], addr.to_string(), inferred, mode);
            }
            Ok(ParsedTarget::DirectIpv6(addr)) => {
                log_warn(
                    "connect",
                    format!(
                        "IPv6 address '{addr}' entered in LAN IPv4 field; connecting over IPv6"
                    ),
                );
                let inferred = self.infer_peer_platform(&[addr]);
                self.connect_direct_targets(vec![addr], addr.to_string(), inferred, mode);
            }
            Ok(ParsedTarget::DirectHost(host_port)) => {
                let _ = self.connect_resolved_hostname(&host_port, mode);
            }
            Ok(ParsedTarget::OfflineCode(_)) => {
                let _ = self.connect_qr_payload(trimmed, mode);
            }
            Err(err) => {
                log_error(
                    "connect",
                    format!("Invalid LAN IP target '{trimmed}': {err}"),
                );
                self.set_invalid_target_diagnostic(
                    trimmed,
                    &err,
                    "Enter a valid LAN/Overlay IPv4 address, e.g. 192.168.1.25:47821 or 192.168.1.25.",
                );
            }
        }
    }

    /// Connect directly to an IPv6 address (with or without brackets/port, defaulting to 47821).
    pub fn connect_ipv6(&self, raw: &str, mode: TransportMode) {
        let trimmed = raw.trim();
        log_info(
            "connect",
            format!("IPv6 direct connect requested: '{trimmed}' (mode={mode:?})"),
        );

        match parse_direct_target(trimmed, DEFAULT_HOST_PORT) {
            Ok(ParsedTarget::DirectIpv6(addr)) => {
                log_info("connect", format!("Resolved IPv6 target: {addr}"));
                let inferred = self.infer_peer_platform(&[addr]);
                self.connect_direct_targets(vec![addr], addr.to_string(), inferred, mode);
            }
            Ok(other) => {
                let err = format!("Expected an IPv6 address, got '{trimmed}' ({other:?})");
                log_warn("connect", &err);
                self.set_invalid_target_diagnostic(
                    trimmed,
                    "Target is not a valid IPv6 address.",
                    "Enter an IPv6 address such as [240e:390::1]:47821 or 240e:390::1.",
                );
            }
            Err(err) => {
                log_error("connect", format!("Invalid IPv6 target '{trimmed}': {err}"));
                self.set_invalid_target_diagnostic(
                    trimmed,
                    &err,
                    "Enter a valid IPv6 address with or without brackets/port, e.g. [240e:390::1]:47821 or 240e:390::1.",
                );
            }
        }
    }

    /// Parse and connect to a QR payload (`w2w1:...`, `w2w://...`, IPv4, IPv6, or `hostname:port`).
    pub fn connect_qr_payload(&self, payload: &str, mode: TransportMode) -> Result<String, String> {
        let trimmed = payload.trim();
        log_info(
            "qr",
            format!(
                "Processing QR connect payload ({} chars, mode={mode:?})",
                trimmed.len()
            ),
        );

        let parsed = match parse_direct_target(trimmed, DEFAULT_HOST_PORT) {
            Ok(p) => p,
            Err(err) => {
                log_error("qr", format!("QR payload parse failed: {err}"));
                self.set_invalid_target_diagnostic(
                    trimmed,
                    &err,
                    "Scan a w2w Host QR code (w2w1:...), w2w:// URI, or IPv4/IPv6 address.",
                );
                return Err(err);
            }
        };

        match parsed {
            ParsedTarget::OfflineCode(code) => {
                let sig = match decode_signal(&code) {
                    Ok(s) => s,
                    Err(e) => {
                        let msg = format!("Invalid w2w1: signal code: {e}");
                        log_error("qr", &msg);
                        self.set_invalid_target_diagnostic(
                            "w2w1:...",
                            &msg,
                            "Ensure the QR code is a valid w2w Host or Offline code.",
                        );
                        return Err(msg);
                    }
                };

                let candidates = extract_direct_candidates(&sig.sdp_or_offer);
                if !candidates.is_empty() {
                    let effective_mode = match mode {
                        TransportMode::Auto => {
                            if matches!(sig.platform, Platform::Android | Platform::Ios) {
                                TransportMode::DirectStream
                            } else {
                                TransportMode::Auto
                            }
                        }
                        other => other,
                    };
                    let count = candidates.len();
                    log_info(
                        "qr",
                        format!(
                            "Decoded host QR for '{}' ({}) with {} direct candidate(s): {:?}",
                            sig.device_name, sig.platform, count, candidates
                        ),
                    );
                    self.connect_direct_targets(
                        candidates,
                        sig.device_name.clone(),
                        Some(sig.platform),
                        effective_mode,
                    );
                    return Ok(format!(
                        "Connecting to {} ({}, {} candidate(s))",
                        sig.device_name, sig.platform, count
                    ));
                }

                if sig.role == SignalRole::Answer
                    && self.controller_snapshot().phase == ControllerPhase::WaitingOfflineAnswer
                {
                    log_info(
                        "qr",
                        "Decoded offline WebRTC Answer QR; applying to waiting offer",
                    );
                    self.controller_apply_offline_answer(code);
                    return Ok(format!("Applied offline Answer from {}", sig.device_name));
                }

                let msg = if sig.role == SignalRole::Offer {
                    "QR contains a serverless WebRTC Offer (no direct IP candidates). Paste it on the Host tab to generate an Answer."
                        .to_string()
                } else {
                    "QR contains an offline Answer code, but no pending Offer is waiting."
                        .to_string()
                };
                log_warn("qr", &msg);
                Err(msg)
            }
            ParsedTarget::DirectIpv4(addr) => {
                log_info("qr", format!("QR resolved to IPv4 direct target {addr}"));
                let inferred = self.infer_peer_platform(&[addr]);
                self.connect_direct_targets(vec![addr], addr.to_string(), inferred, mode);
                Ok(format!("Connecting to {addr}"))
            }
            ParsedTarget::DirectIpv6(addr) => {
                log_info("qr", format!("QR resolved to IPv6 direct target {addr}"));
                let inferred = self.infer_peer_platform(&[addr]);
                self.connect_direct_targets(vec![addr], addr.to_string(), inferred, mode);
                Ok(format!("Connecting to {addr}"))
            }
            ParsedTarget::DirectHost(host_port) => {
                log_info("qr", format!("QR resolved to hostname target {host_port}"));
                self.connect_resolved_hostname(&host_port, mode)
            }
        }
    }

    /// Connect to any manually entered target (IPv4, IPv6, `w2w://`, `w2w1:`, or `hostname:port`).
    pub fn connect_manual(&self, target_str: &str, mode: TransportMode) {
        let trimmed = target_str.trim();
        log_info(
            "connect",
            format!("Manual direct connect requested: '{trimmed}' (mode={mode:?})"),
        );
        let _ = self.connect_qr_payload(trimmed, mode);
    }

    fn connect_resolved_hostname(
        &self,
        host_port: &str,
        mode: TransportMode,
    ) -> Result<String, String> {
        match host_port.to_socket_addrs() {
            Ok(iter) => {
                let addrs: Vec<SocketAddr> = iter.collect();
                if addrs.is_empty() {
                    let msg = format!("DNS lookup for '{host_port}' returned no addresses");
                    log_error("connect", &msg);
                    self.set_invalid_target_diagnostic(
                        host_port,
                        &msg,
                        "Verify the hostname or enter the host's IPv4/IPv6 address directly.",
                    );
                    return Err(msg);
                }
                log_info(
                    "connect",
                    format!("Resolved hostname '{host_port}' to {addrs:?}"),
                );
                let inferred = self.infer_peer_platform(&addrs);
                self.connect_direct_targets(addrs, host_port.to_string(), inferred, mode);
                Ok(format!("Connecting to {host_port}"))
            }
            Err(e) => {
                let msg = format!("Failed to resolve hostname '{host_port}': {e}");
                log_error("connect", &msg);
                self.set_invalid_target_diagnostic(
                    host_port,
                    &msg,
                    "Verify the hostname or enter the host's IPv4/IPv6 address directly.",
                );
                Err(msg)
            }
        }
    }

    fn set_invalid_target_diagnostic(&self, target: &str, reason: &str, suggestion: &str) {
        let net = self.network_snapshot();
        let mut ctrl = self.shared.controller.lock().unwrap();
        ctrl.phase = ControllerPhase::Disconnected;
        ctrl.status_text = reason.to_string();
        ctrl.last_diagnostic = Some(DiagnosticTriplet {
            local_net: net.profile.summary(),
            remote_net: target.to_string(),
            failure_reason: reason.to_string(),
            suggested_action: suggestion.to_string(),
            severity: DiagnosticSeverity::Error,
        });
        drop(ctrl);
        self.shared.request_ui_repaint();
    }

    fn connect_direct_targets(
        &self,
        targets: Vec<SocketAddr>,
        remote_name: String,
        remote_platform: Option<Platform>,
        mode: TransportMode,
    ) {
        self.disconnect_controller("reconnecting");

        let (tx, rx) = mpsc::channel();
        *self.ctrl_tx.lock().unwrap() = Some(tx);

        let shared = Arc::clone(&self.shared);
        let handle = thread::Builder::new()
            .name("w2w-ctrl-worker".into())
            .spawn(move || {
                run_controller_direct_worker(
                    shared,
                    rx,
                    targets,
                    remote_name,
                    remote_platform,
                    mode,
                )
            })
            .ok();
        *self.ctrl_thread.lock().unwrap() = handle;
    }

    /// Start a serverless WAN/LAN connection by generating a compact `w2w1:...` Offer code.
    pub fn controller_generate_offline_offer(&self) {
        log_info("offline", "Generating serverless offline WebRTC Offer code");
        self.disconnect_controller("new_offline_offer");

        let (tx, rx) = mpsc::channel();
        *self.ctrl_tx.lock().unwrap() = Some(tx);

        let shared = Arc::clone(&self.shared);
        let handle = thread::Builder::new()
            .name("w2w-ctrl-offline".into())
            .spawn(move || run_controller_offline_worker(shared, rx))
            .ok();
        *self.ctrl_thread.lock().unwrap() = handle;
    }

    /// Paste the host's `w2w1:...` Answer code to complete an offline WebRTC handshake.
    pub fn controller_apply_offline_answer(&self, answer_code: String) {
        log_info("offline", "Applying remote Host offline Answer code");
        if let Some(tx) = self.ctrl_tx.lock().unwrap().as_ref() {
            let _ = tx.send(ControllerCommand::ApplyOfflineAnswer { code: answer_code });
        }
    }

    /// Forward a mouse, keyboard, or Android navigation event to the active remote host.
    pub fn send_control(&self, msg: ControlMessage) {
        if let Some(tx) = self.ctrl_tx.lock().unwrap().as_ref() {
            let _ = tx.send(ControllerCommand::SendControl(msg));
        }
    }

    /// Disconnect the active controller session cleanly.
    pub fn disconnect_controller(&self, reason: &str) {
        self.close_d3d11_gaming_viewer();
        self.shared.gaming.set_ctrl_udp_input_tx(None);
        let had_ctrl = self.ctrl_tx.lock().unwrap().is_some();
        if let Some(tx) = self.ctrl_tx.lock().unwrap().take() {
            let _ = tx.send(ControllerCommand::Disconnect {
                reason: reason.to_string(),
            });
        }
        if let Some(handle) = self.ctrl_thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        *self.shared.latest_frame.lock().unwrap() = None;
        let mut ctrl = self.shared.controller.lock().unwrap();
        let prev_diag = ctrl.last_diagnostic.clone();
        let prev_gaming = self.shared.gaming.enabled.load(Ordering::Relaxed);
        let prev_audio = self.shared.audio_enabled.load(Ordering::Acquire);
        *ctrl = ControllerSnapshot::default();
        ctrl.last_diagnostic = prev_diag;
        ctrl.gaming_mode = prev_gaming;
        ctrl.audio_enabled = prev_audio;
        drop(ctrl);
        self.shared.update_lan_discovery_pause();
        self.shared.request_ui_repaint();
        if had_ctrl {
            log_info(
                "connect",
                format!("Controller disconnected (reason={reason})"),
            );
        }
    }
}

impl Drop for DesktopEngine {
    fn drop(&mut self) {
        self.shared.shutdown_flag.store(true, Ordering::Relaxed);
        self.stop_hosting();
        self.disconnect_controller("app_exit");
        if let Some(h) = self.discovery_thread.take() {
            let _ = h.join();
        }
    }
}

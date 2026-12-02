//! Desktop session engine integrating `w2w-core` (`str0m` WebRTC, LAN discovery, Overlay
//! scanner, STUN, HostConsentGuard, Diagnostics) and Android-compatible direct TCP streams.

use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use w2w_core::{
    diagnose_connection, diagnose_single_endpoint, AddressKind, CoreError, DirectSignalClient,
    DiscoveredPeer, HostConsentGuard, LanDiscoverer, LocalInterfaceInfo, OfflineSignalExchange,
    OverlayScanner, RtcSessionEvent, StunClient, W2wRtcSession, DEFAULT_PEER_TTL,
    DEFAULT_STUN_SERVER_A, DEFAULT_STUN_SERVER_B,
};
use w2w_proto::{
    compute_sas_code, decode_signal, encode_signal, CompactSignal, ControlMessage,
    DiagnosticSeverity, DiagnosticTriplet, LanBeacon, MediaFrame, NatType, NetworkProfile,
    Platform, SignalRole, VideoCodec, PROTOCOL_VERSION,
};

use crate::codec::{create_preferred_encoder, is_h264_compiled, AutoVideoDecoder, VideoDecoder};
use crate::direct_stream::{
    connect_direct_stream, AcceptedHostPeer, DirectPacket, DirectStreamReader, DirectStreamWriter,
    DualProtocolHostListener, DEFAULT_HOST_PORT,
};
use crate::logger::{log_error, log_info, log_warn};
use crate::platform::{
    create_native_capturer, create_native_injector, InputInjector, NoopInputInjector,
    ScreenCapturer, ScreenFrame, SyntheticCapturer,
};
use crate::qr::{parse_direct_target, ParsedTarget};

/// Connection transport preference for outbound controller sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    /// Use encrypted `str0m` WebRTC for Desktop peers and Android-compatible direct stream for Android peers.
    Auto,
    /// Force encrypted `str0m` WebRTC via direct LAN/Overlay SDP signaling.
    WebRtc,
    /// Force Android-compatible `"W2"` / `"WK"` framed TCP stream.
    DirectStream,
}

/// Pending local confirmation request displayed in the Host modal dialog.
#[derive(Debug, Clone)]
pub struct PendingHostApproval {
    pub session_id: String,
    pub controller_name: String,
    pub controller_platform: Platform,
    pub sas_code: String,
    pub remote_addr: String,
    pub transport_label: String,
}

/// Current lifecycle phase of the desktop Host (controlled) side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPhase {
    /// Default state: no listening socket bound.
    Idle,
    /// On-demand listener active, awaiting a remote request or offline Offer.
    Listening { port: u16 },
    /// Remote peer requested access; local user must verify the 4-digit SAS code and click Accept/Reject.
    AwaitingConfirm,
    /// Local user accepted; actively capturing and streaming screen frames.
    Sharing,
}

/// Read-only snapshot of Host state rendered by the UI.
#[derive(Debug, Clone)]
pub struct HostSnapshot {
    pub phase: HostPhase,
    pub listen_port: u16,
    pub pending_approval: Option<PendingHostApproval>,
    pub active_peer_name: Option<String>,
    pub active_peer_platform: Option<Platform>,
    pub active_sas_code: Option<String>,
    pub transport_label: String,
    pub capture_backend: String,
    pub codec_label: String,
    pub resolution: (u32, u32),
    pub fps: f32,
    pub bitrate_kbps: f32,
    pub status_text: String,
    pub offline_answer_code: String,
    /// Android-compatible `w2w1:...` direct-connect QR payload encoding all local Overlay / LAN / IPv6 candidates.
    pub host_direct_qr_code: String,
    /// Whether the active host TCP listener is accepting IPv6 connections.
    pub ipv6_listening: bool,
}

impl Default for HostSnapshot {
    fn default() -> Self {
        Self {
            phase: HostPhase::Idle,
            listen_port: 0,
            pending_approval: None,
            active_peer_name: None,
            active_peer_platform: None,
            active_sas_code: None,
            transport_label: String::new(),
            capture_backend: String::new(),
            codec_label: if is_h264_compiled() {
                "H.264".into()
            } else {
                "JPEG".into()
            },
            resolution: (0, 0),
            fps: 0.0,
            bitrate_kbps: 0.0,
            status_text: "Not hosting (listener closed by default)".into(),
            offline_answer_code: String::new(),
            host_direct_qr_code: String::new(),
            ipv6_listening: false,
        }
    }
}

/// Current lifecycle phase of the desktop Controller (viewer) side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControllerPhase {
    Disconnected,
    WaitingOfflineAnswer,
    Connecting,
    AwaitingHostApproval,
    Connected,
}

/// Latest decoded remote screen frame shared with the UI renderer.
#[derive(Debug, Clone)]
pub struct DecodedRemoteFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub codec: VideoCodec,
    pub rgba: Vec<u8>,
}

/// Read-only snapshot of Controller state rendered by the UI.
#[derive(Debug, Clone)]
pub struct ControllerSnapshot {
    pub phase: ControllerPhase,
    pub remote_name: String,
    pub remote_platform: Option<Platform>,
    pub remote_addr: String,
    pub transport_label: String,
    pub sas_code: String,
    pub rtt_ms: Option<u64>,
    pub fps: f32,
    pub codec_label: String,
    pub resolution: (u32, u32),
    pub status_text: String,
    pub offline_offer_code: String,
    pub last_diagnostic: Option<DiagnosticTriplet>,
}

impl Default for ControllerSnapshot {
    fn default() -> Self {
        Self {
            phase: ControllerPhase::Disconnected,
            remote_name: String::new(),
            remote_platform: None,
            remote_addr: String::new(),
            transport_label: String::new(),
            sas_code: String::new(),
            rtt_ms: None,
            fps: 0.0,
            codec_label: String::new(),
            resolution: (0, 0),
            status_text: "Disconnected".into(),
            offline_offer_code: String::new(),
            last_diagnostic: None,
        }
    }
}

/// Snapshot of local network interfaces, discovered LAN peers, and pre-flight diagnostics.
#[derive(Debug, Clone)]
pub struct NetworkSnapshot {
    pub device_id: String,
    pub device_name: String,
    pub platform: Platform,
    pub interfaces: Vec<LocalInterfaceInfo>,
    pub profile: NetworkProfile,
    pub preflight_diagnostic: DiagnosticTriplet,
    pub peers: Vec<DiscoveredPeer>,
    pub stun_probing: bool,
}

enum HostCommand {
    Accept { session_id: String, sas_code: String },
    Reject { reason: String },
    ImportOfflineOffer { code: String },
    Stop,
}

enum ControllerCommand {
    ApplyOfflineAnswer { code: String },
    SendControl(ControlMessage),
    Disconnect { reason: String },
}

enum HostTransport {
    WebRtc(Box<W2wRtcSession>),
    Direct {
        writer: DirectStreamWriter,
        reader: DirectStreamReader,
    },
}

enum ControllerTransport {
    WebRtc(Box<W2wRtcSession>),
    Direct {
        writer: DirectStreamWriter,
        reader: DirectStreamReader,
    },
}

/// Shared state synchronized between background worker threads and the `egui` UI thread.
struct SharedState {
    network: Mutex<NetworkSnapshot>,
    host: Mutex<HostSnapshot>,
    controller: Mutex<ControllerSnapshot>,
    latest_frame: Mutex<Option<Arc<DecodedRemoteFrame>>>,
    host_beacon_port: Mutex<Option<u16>>,
    shutdown_flag: AtomicBool,
}

/// Main desktop P2P coordinator owned by the UI (or headless runner).
pub struct DesktopEngine {
    shared: Arc<SharedState>,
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

        let shared = Arc::new(SharedState {
            network: Mutex::new(NetworkSnapshot {
                device_id: device_id.clone(),
                device_name: device_name.clone(),
                platform,
                interfaces,
                profile,
                preflight_diagnostic: preflight,
                peers: Vec::new(),
                stun_probing: false,
            }),
            host: Mutex::new(HostSnapshot::default()),
            controller: Mutex::new(ControllerSnapshot::default()),
            latest_frame: Mutex::new(None),
            host_beacon_port: Mutex::new(None),
            shutdown_flag: AtomicBool::new(false),
        });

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

    pub fn prefer_h264(&self) -> bool {
        self.prefer_h264.load(Ordering::Relaxed)
    }

    pub fn set_prefer_h264(&self, enabled: bool) {
        self.prefer_h264
            .store(enabled && is_h264_compiled(), Ordering::Relaxed);
    }

    pub fn network_snapshot(&self) -> NetworkSnapshot {
        self.shared.network.lock().unwrap().clone()
    }

    pub fn host_snapshot(&self) -> HostSnapshot {
        self.shared.host.lock().unwrap().clone()
    }

    pub fn controller_snapshot(&self) -> ControllerSnapshot {
        self.shared.controller.lock().unwrap().clone()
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
                let (ifaces, profile) = scan_local_network(net.platform, report.nat_type, endpoints);
                net.interfaces = ifaces;
                net.preflight_diagnostic = diagnose_single_endpoint(&profile);
                net.profile = profile;
                net.stun_probing = false;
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
        *self.shared.host.lock().unwrap() = HostSnapshot::default();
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
            // Brief yield so host listener initializes before receiving the command.
            thread::sleep(Duration::from_millis(20));
        }
        if let Some(tx) = self.host_tx.lock().unwrap().as_ref() {
            let _ = tx.send(HostCommand::ImportOfflineOffer { code: offer_code });
        }
    }

    // -------------------------------------------------------------------------
    // Controller (Viewer) lifecycle
    // -------------------------------------------------------------------------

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
                if peer.beacon.platform == Platform::Android {
                    TransportMode::DirectStream
                } else {
                    TransportMode::WebRtc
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
        log_info("connect", format!("LAN IPv4 direct connect requested: '{trimmed}' (mode={mode:?})"));

        match parse_direct_target(trimmed, DEFAULT_HOST_PORT) {
            Ok(ParsedTarget::DirectIpv4(addr)) => {
                self.connect_direct_targets(vec![addr], addr.to_string(), None, mode);
            }
            Ok(ParsedTarget::DirectIpv6(addr)) => {
                log_warn(
                    "connect",
                    format!("IPv6 address '{addr}' entered in LAN IPv4 field; connecting over IPv6"),
                );
                self.connect_direct_targets(vec![addr], addr.to_string(), None, mode);
            }
            Ok(ParsedTarget::DirectHost(host_port)) => {
                let _ = self.connect_resolved_hostname(&host_port, mode);
            }
            Ok(ParsedTarget::OfflineCode(_)) => {
                let _ = self.connect_qr_payload(trimmed, mode);
            }
            Err(err) => {
                log_error("connect", format!("Invalid LAN IP target '{trimmed}': {err}"));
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
        log_info("connect", format!("IPv6 direct connect requested: '{trimmed}' (mode={mode:?})"));

        match parse_direct_target(trimmed, DEFAULT_HOST_PORT) {
            Ok(ParsedTarget::DirectIpv6(addr)) => {
                log_info("connect", format!("Resolved IPv6 target: {addr}"));
                self.connect_direct_targets(vec![addr], addr.to_string(), None, mode);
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
    ///
    /// If the payload is a `w2w1:...` host direct-connect code containing Overlay / LAN / IPv6
    /// candidates (generated by Android or Desktop Host), candidates are sorted `Overlay > LAN > IPv6`
    /// and dialed automatically.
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
                            if sig.platform == Platform::Android {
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

                // If this is a serverless WebRTC SDP Answer and we are waiting for one, apply it directly!
                if sig.role == SignalRole::Answer
                    && self.controller_snapshot().phase == ControllerPhase::WaitingOfflineAnswer
                {
                    log_info("qr", "Decoded offline WebRTC Answer QR; applying to waiting offer");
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
                self.connect_direct_targets(vec![addr], addr.to_string(), None, mode);
                Ok(format!("Connecting to {addr}"))
            }
            ParsedTarget::DirectIpv6(addr) => {
                log_info("qr", format!("QR resolved to IPv6 direct target {addr}"));
                self.connect_direct_targets(vec![addr], addr.to_string(), None, mode);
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
        log_info("connect", format!("Manual direct connect requested: '{trimmed}' (mode={mode:?})"));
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
                self.connect_direct_targets(addrs, host_port.to_string(), None, mode);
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
                run_controller_direct_worker(shared, rx, targets, remote_name, remote_platform, mode)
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
        *ctrl = ControllerSnapshot::default();
        ctrl.last_diagnostic = prev_diag;
        if had_ctrl {
            log_info("connect", format!("Controller disconnected (reason={reason})"));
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

// =============================================================================
// Background Workers
// =============================================================================

fn run_discovery_loop(shared: Arc<SharedState>) {
    let device_id = shared.network.lock().unwrap().device_id.clone();
    let mut discoverer = LanDiscoverer::bind_default(&device_id)
        .or_else(|_| LanDiscoverer::bind_port(0, &device_id))
        .ok();

    let mut last_broadcast = Instant::now() - Duration::from_secs(10);
    let mut last_iface_scan = Instant::now();

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        if last_iface_scan.elapsed() >= Duration::from_secs(8) {
            last_iface_scan = Instant::now();
            let mut net = shared.network.lock().unwrap();
            let nat = net.profile.nat_type;
            let pub_ep = net.profile.public_endpoints.clone();
            let (ifaces, profile) = scan_local_network(net.platform, nat, pub_ep);
            net.interfaces = ifaces;
            net.preflight_diagnostic = diagnose_single_endpoint(&profile);
            net.profile = profile;
        }

        if let Some(disc) = discoverer.as_mut() {
            let _ = disc.poll_incoming();
            disc.prune_expired(DEFAULT_PEER_TTL);

            if last_broadcast.elapsed() >= Duration::from_secs(2) {
                last_broadcast = Instant::now();
                let host_port = *shared.host_beacon_port.lock().unwrap();
                let (dev_id, dev_name, platform, overlay_ips) = {
                    let net = shared.network.lock().unwrap();
                    (
                        net.device_id.clone(),
                        net.device_name.clone(),
                        net.platform,
                        net.profile.overlay_ips.clone(),
                    )
                };
                let beacon = LanBeacon::new(
                    dev_id,
                    dev_name,
                    platform,
                    host_port.unwrap_or(0),
                    host_port.is_some(),
                    overlay_ips,
                );
                let _ = disc.broadcast_beacon(&beacon);
            }

            let peers = disc.peers();
            shared.network.lock().unwrap().peers = peers;
        }

        thread::sleep(Duration::from_millis(120));
    }
}

fn run_host_worker(
    shared: Arc<SharedState>,
    rx: Receiver<HostCommand>,
    preferred_port: u16,
    prefer_h264: bool,
) {
    let listener = match DualProtocolHostListener::bind(preferred_port) {
        Ok(l) => l,
        Err(e) => {
            log_error("host", format!("Failed to bind host listener: {e}"));
            let mut h = shared.host.lock().unwrap();
            h.phase = HostPhase::Idle;
            h.status_text = format!("Failed to bind host listener: {e}");
            return;
        }
    };

    let listen_port = listener.local_addr().port();
    let ipv6_listening = listener.is_ipv6_enabled();
    *shared.host_beacon_port.lock().unwrap() = Some(listen_port);

    let host_direct_qr_code = {
        let net = shared.network.lock().unwrap();
        build_host_direct_qr_code(&net, listen_port).unwrap_or_default()
    };
    log_info(
        "host",
        format!(
            "Host ready on port {listen_port} (ipv6={ipv6_listening}, qr_len={})",
            host_direct_qr_code.len()
        ),
    );

    let mut guard = HostConsentGuard::new();
    let _ = guard.arm_listening();

    {
        let mut h = shared.host.lock().unwrap();
        h.phase = HostPhase::Listening { port: listen_port };
        h.listen_port = listen_port;
        h.ipv6_listening = ipv6_listening;
        h.host_direct_qr_code = host_direct_qr_code;
        h.pending_approval = None;
        h.offline_answer_code.clear();
        h.status_text = format!("Hosting active on port {listen_port} — waiting for connection");
    }

    let mut active_transport: Option<HostTransport> = None;
    let mut active_session_id = String::new();
    let mut active_sas_expected: Option<String> = None;
    let mut active_transport_label = String::new();
    let mut active_remote_addr = String::new();

    let mut capturer: Option<Box<dyn ScreenCapturer>> = None;
    let mut injector: Option<Box<dyn InputInjector>> = None;
    let mut encoder = None;
    let mut frame_seq: u32 = 1;
    let mut last_capture = Instant::now();
    let mut stat_window_start = Instant::now();
    let mut stat_frames: u32 = 0;
    let mut stat_bytes: usize = 0;
    let frame_interval = Duration::from_millis(45); // ~22 FPS smooth desktop cadence

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        // 1. Handle UI commands
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                HostCommand::Stop => {
                    send_host_disconnect(&mut active_transport, "host_stopped");
                    guard.disconnect("host_stopped");
                    *shared.host_beacon_port.lock().unwrap() = None;
                    return;
                }
                HostCommand::ImportOfflineOffer { code } => {
                    match OfflineSignalExchange::decode_offer(&code) {
                        Ok(offer) => {
                            let (dev_name, platform) = {
                                let net = shared.network.lock().unwrap();
                                (net.device_name.clone(), net.platform)
                            };
                            let host_nonce = random_hex(8);
                            match W2wRtcSession::new_answerer(
                                "0.0.0.0:0".parse().unwrap(),
                                Vec::new(),
                                &offer.sdp_or_offer,
                            ) {
                                Ok((rtc, answer_sdp)) => {
                                    match OfflineSignalExchange::encode_answer(
                                        &offer.session_id,
                                        &dev_name,
                                        platform,
                                        &host_nonce,
                                        &answer_sdp,
                                    ) {
                                        Ok(answer_code) => {
                                            let sas = compute_sas_code(&offer.sas_nonce, &host_nonce);
                                            active_session_id = offer.session_id.clone();
                                            active_sas_expected = Some(sas);
                                            active_transport_label = "WebRTC (Offline)".into();
                                            active_remote_addr = offer.device_name.clone();
                                            active_transport = Some(HostTransport::WebRtc(Box::new(rtc)));

                                            let mut h = shared.host.lock().unwrap();
                                            h.offline_answer_code = answer_code;
                                            h.status_text = format!(
                                                "Answer generated for {} — send Answer back and wait for peer",
                                                offer.device_name
                                            );
                                        }
                                        Err(e) => {
                                            shared.host.lock().unwrap().status_text =
                                                format!("Failed to encode Answer: {e}");
                                        }
                                    }
                                }
                                Err(e) => {
                                    shared.host.lock().unwrap().status_text =
                                        format!("Failed to accept Offer SDP: {e}");
                                }
                            }
                        }
                        Err(e) => {
                            shared.host.lock().unwrap().status_text =
                                format!("Invalid Offer code: {e}");
                        }
                    }
                }
                HostCommand::Accept {
                    session_id,
                    sas_code,
                } => match guard.confirm_by_local_user(&session_id, &sas_code) {
                    Ok(decision) => {
                        let _ = send_host_control(&mut active_transport, &decision);
                        let cap: Box<dyn ScreenCapturer> = match create_native_capturer() {
                            Ok(c) => c,
                            Err(err) => {
                                log_warn(
                                    "codec",
                                    format!("Native capturer unavailable ({err}), using synthetic fallback"),
                                );
                                Box::new(SyntheticCapturer::new(1280, 720))
                            }
                        };
                        let inj: Box<dyn InputInjector> = match create_native_injector() {
                            Ok(i) => i,
                            Err(err) => {
                                log_warn(
                                    "host",
                                    format!("Native input injector unavailable ({err}), using noop injector"),
                                );
                                Box::new(NoopInputInjector)
                            }
                        };
                        let enc = match create_preferred_encoder(prefer_h264, 1600, 75) {
                            Ok(e) => Some(e),
                            Err(err) => {
                                log_error("codec", format!("Video encoder init failed: {err}"));
                                None
                            }
                        };
                        let cap_name = cap.backend_name().to_string();
                        let codec_name = enc
                            .as_ref()
                            .map(|e| codec_display_name(e.codec()))
                            .unwrap_or("None")
                            .to_string();
                        log_info(
                            "codec",
                            format!(
                                "Host pipeline initialized: capture='{}', codec='{}', transport='{}'",
                                cap_name, codec_name, active_transport_label
                            ),
                        );
                        capturer = Some(cap);
                        injector = Some(inj);
                        encoder = enc;
                        frame_seq = 1;
                        stat_window_start = Instant::now();
                        stat_frames = 0;
                        stat_bytes = 0;

                        let mut h = shared.host.lock().unwrap();
                        if let Some(req) = h.pending_approval.take() {
                            h.active_peer_name = Some(req.controller_name.clone());
                            h.active_peer_platform = Some(req.controller_platform);
                            h.active_sas_code = Some(req.sas_code.clone());
                            h.status_text =
                                format!("Sharing screen with {} (SAS {})", req.controller_name, req.sas_code);
                        }
                        h.phase = HostPhase::Sharing;
                        h.transport_label = active_transport_label.clone();
                        h.capture_backend = cap_name;
                        h.codec_label = codec_name;
                    }
                    Err(e) => {
                        log_error("host", format!("Host confirmation failed: {e}"));
                        shared.host.lock().unwrap().status_text =
                            format!("Confirmation error: {e}");
                    }
                },
                HostCommand::Reject { reason } => {
                    let decision = guard.reject_by_local_user(&reason);
                    let _ = send_host_control(&mut active_transport, &decision);
                    send_host_disconnect(&mut active_transport, &reason);
                    reset_host_to_listening(
                        &shared,
                        &mut guard,
                        &mut active_transport,
                        &mut capturer,
                        &mut injector,
                        &mut encoder,
                        listen_port,
                        "Request rejected — waiting for new connection",
                    );
                }
            }
        }

        // 2. Accept incoming LAN/Overlay/IPv6 peers when idle in listening state
        if active_transport.is_none() {
            let (dev_name, platform) = {
                let net = shared.network.lock().unwrap();
                (net.device_name.clone(), net.platform)
            };
            match listener.try_accept_with_peer(|offer, peer_addr| {
                let host_nonce = random_hex(8);
                let rtc_bind: SocketAddr = if peer_addr.is_ipv6() {
                    "[::]:0".parse().unwrap()
                } else {
                    "0.0.0.0:0".parse().unwrap()
                };
                let (rtc, answer_sdp) = W2wRtcSession::new_answerer(
                    rtc_bind,
                    Vec::new(),
                    &offer.sdp_or_offer,
                )?;
                let answer_sig = rtc.build_compact_signal(
                    &offer.session_id,
                    dev_name.clone(),
                    platform,
                    host_nonce.clone(),
                    answer_sdp,
                );
                Ok((rtc, answer_sig, host_nonce))
            }) {
                Ok(Some(accepted)) => match accepted {
                    AcceptedHostPeer::WebRtc {
                        offer,
                        session,
                        host_nonce,
                        peer_addr,
                    } => {
                        active_session_id = offer.session_id.clone();
                        active_sas_expected = Some(compute_sas_code(&offer.sas_nonce, &host_nonce));
                        active_transport_label = if peer_addr.is_ipv6() {
                            "WebRTC IPv6 (DTLS-SRTP)".into()
                        } else {
                            "WebRTC (DTLS-SRTP)".into()
                        };
                        active_remote_addr = peer_addr.to_string();
                        active_transport = Some(HostTransport::WebRtc(Box::new(session)));
                        shared.host.lock().unwrap().status_text = format!(
                            "Establishing encrypted WebRTC channel with {}…",
                            offer.device_name
                        );
                    }
                    AcceptedHostPeer::DirectStream {
                        writer,
                        reader,
                        peer_addr,
                    } => {
                        active_session_id = format!("direct-{}", random_hex(4));
                        active_sas_expected = None;
                        active_transport_label = if peer_addr.is_ipv6() {
                            "IPv6 Direct Stream".into()
                        } else {
                            "LAN/Overlay Direct Stream".into()
                        };
                        active_remote_addr = peer_addr.to_string();
                        active_transport = Some(HostTransport::Direct { writer, reader });
                        shared.host.lock().unwrap().status_text =
                            format!("Incoming direct stream from {peer_addr}…");
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    log_warn("host", format!("Incoming host connection rejected/failed: {e}"));
                }
            }
        }

        // 3. Poll active transport for incoming control messages
        let mut incoming_controls: Vec<ControlMessage> = Vec::new();
        let mut peer_disconnected: Option<String> = None;

        if let Some(transport) = active_transport.as_mut() {
            match transport {
                HostTransport::WebRtc(rtc) => match rtc.poll() {
                    Ok(events) => {
                        for ev in events {
                            match ev {
                                RtcSessionEvent::ControlMessage(msg) => {
                                    incoming_controls.push(msg);
                                }
                                RtcSessionEvent::Disconnected => {
                                    peer_disconnected = Some("WebRTC peer disconnected".into());
                                }
                                _ => {}
                            }
                        }
                    }
                    Err(e) => {
                        peer_disconnected = Some(format!("WebRTC error: {e}"));
                    }
                },
                HostTransport::Direct { reader, .. } => match reader.read_packet() {
                    Ok(Some(DirectPacket::Control(msg))) => incoming_controls.push(msg),
                    Ok(Some(DirectPacket::Media(_))) => {}
                    Ok(None) => {}
                    Err(e) => {
                        peer_disconnected = Some(format!("Direct stream closed: {e}"));
                    }
                },
            }
        }

        for msg in incoming_controls {
            match msg {
                ControlMessage::AuthRequest {
                    controller_name,
                    controller_platform,
                    sas_code,
                } => {
                    let effective_sas = active_sas_expected.clone().unwrap_or(sas_code);
                    if active_session_id.is_empty() {
                        active_session_id = format!("sess-{}", random_hex(4));
                    }
                    match guard.submit_remote_request(
                        &active_session_id,
                        &controller_name,
                        controller_platform,
                        &effective_sas,
                    ) {
                        Ok(req) => {
                            log_info(
                                "host",
                                format!(
                                    "Incoming AuthRequest from '{}' ({}) via {} [{}] — SAS {}",
                                    req.controller_name,
                                    req.controller_platform,
                                    active_transport_label,
                                    active_remote_addr,
                                    req.sas_code
                                ),
                            );
                            let mut h = shared.host.lock().unwrap();
                            h.phase = HostPhase::AwaitingConfirm;
                            h.pending_approval = Some(PendingHostApproval {
                                session_id: req.session_id,
                                controller_name: req.controller_name.clone(),
                                controller_platform: req.controller_platform,
                                sas_code: req.sas_code.clone(),
                                remote_addr: active_remote_addr.clone(),
                                transport_label: active_transport_label.clone(),
                            });
                            h.status_text = format!(
                                "Confirm request from {} (SAS {})",
                                req.controller_name, req.sas_code
                            );
                        }
                        Err(e) => {
                            log_warn("host", format!("Rejected AuthRequest by consent guard: {e}"));
                            let _ = send_host_control(
                                &mut active_transport,
                                &ControlMessage::AuthDecision {
                                    accepted: false,
                                    reason: Some(e.to_string()),
                                },
                            );
                        }
                    }
                }
                ControlMessage::Ping { seq, sent_ms } => {
                    let _ = send_host_control(
                        &mut active_transport,
                        &ControlMessage::Pong {
                            seq,
                            echoed_ms: sent_ms,
                        },
                    );
                }
                ControlMessage::Disconnect { reason } => {
                    peer_disconnected = Some(format!("Peer disconnected: {reason}"));
                }
                ControlMessage::PointerEvent {
                    action,
                    x_norm,
                    y_norm,
                    button,
                    delta_y,
                } => {
                    let check_msg = ControlMessage::PointerEvent {
                        action,
                        x_norm,
                        y_norm,
                        button,
                        delta_y,
                    };
                    if guard.authorize_input_event(&check_msg).is_ok() {
                        if let Some(inj) = injector.as_mut() {
                            let _ = inj.inject_pointer(action, x_norm, y_norm, button, delta_y);
                        }
                    }
                }
                ControlMessage::KeyEvent {
                    key_code,
                    pressed,
                    modifiers,
                } => {
                    let check_msg = ControlMessage::KeyEvent {
                        key_code,
                        pressed,
                        modifiers,
                    };
                    if guard.authorize_input_event(&check_msg).is_ok() {
                        if let Some(inj) = injector.as_mut() {
                            let _ = inj.inject_key(key_code, pressed, modifiers);
                        }
                    }
                }
                ControlMessage::AndroidNavAction { action } => {
                    let check_msg = ControlMessage::AndroidNavAction { action };
                    if guard.authorize_input_event(&check_msg).is_ok() {
                        if let Some(inj) = injector.as_mut() {
                            let _ = inj.inject_android_nav(action);
                        }
                    }
                }
                _ => {}
            }
        }

        if let Some(reason) = peer_disconnected {
            log_info("host", format!("Peer disconnected; returning to listening: {reason}"));
            reset_host_to_listening(
                &shared,
                &mut guard,
                &mut active_transport,
                &mut capturer,
                &mut injector,
                &mut encoder,
                listen_port,
                &reason,
            );
            continue;
        }

        // 4. Capture, encode, and stream ONLY when HostConsentGuard explicitly permits it!
        if guard.can_send_media() && last_capture.elapsed() >= frame_interval {
            last_capture = Instant::now();
            if let (Some(cap), Some(enc), Some(transport)) =
                (capturer.as_mut(), encoder.as_mut(), active_transport.as_mut())
            {
                if let Ok(screen) = cap.capture_frame() {
                    let force_kf = frame_seq == 1;
                    if let Ok(pkt) = enc.encode(&screen, force_kf) {
                        if let Ok(media_frame) = MediaFrame::new(
                            pkt.codec,
                            pkt.keyframe,
                            pkt.width,
                            pkt.height,
                            frame_seq,
                            now_unix_ms(),
                            pkt.data,
                        ) {
                            let frame_bytes = media_frame.payload.len();
                            let send_res = match transport {
                                HostTransport::WebRtc(rtc) => rtc
                                    .send_media_frame_guarded(&media_frame, &guard)
                                    .map_err(|e| e.to_string()),
                                HostTransport::Direct { writer, .. } => guard
                                    .authorize_media_send()
                                    .map_err(|e| e.to_string())
                                    .and_then(|_| {
                                        writer
                                            .send_media_frame(&media_frame)
                                            .map_err(|e| e.to_string())
                                    }),
                            };

                            if send_res.is_ok() {
                                frame_seq = frame_seq.wrapping_add(1);
                                stat_frames += 1;
                                stat_bytes += frame_bytes;
                                let elapsed = stat_window_start.elapsed().as_secs_f32();
                                if elapsed >= 1.0 {
                                    let fps = stat_frames as f32 / elapsed;
                                    let kbps = (stat_bytes as f32 * 8.0 / 1000.0) / elapsed;
                                    let mut h = shared.host.lock().unwrap();
                                    h.fps = fps;
                                    h.bitrate_kbps = kbps;
                                    h.resolution = (pkt.width as u32, pkt.height as u32);
                                    stat_frames = 0;
                                    stat_bytes = 0;
                                    stat_window_start = Instant::now();
                                }
                            } else if let Err(err) = send_res {
                                reset_host_to_listening(
                                    &shared,
                                    &mut guard,
                                    &mut active_transport,
                                    &mut capturer,
                                    &mut injector,
                                    &mut encoder,
                                    listen_port,
                                    &format!("Stream stopped: {err}"),
                                );
                            }
                        }
                    }
                }
            }
        }

        thread::sleep(Duration::from_millis(4));
    }

    send_host_disconnect(&mut active_transport, "shutdown");
    *shared.host_beacon_port.lock().unwrap() = None;
}

#[allow(clippy::too_many_arguments)]
fn reset_host_to_listening(
    shared: &Arc<SharedState>,
    guard: &mut HostConsentGuard,
    active_transport: &mut Option<HostTransport>,
    capturer: &mut Option<Box<dyn ScreenCapturer>>,
    injector: &mut Option<Box<dyn InputInjector>>,
    encoder: &mut Option<Box<dyn crate::codec::VideoEncoder>>,
    listen_port: u16,
    status: &str,
) {
    if let Some(t) = active_transport.take() {
        match t {
            HostTransport::WebRtc(mut rtc) => rtc.disconnect(),
            HostTransport::Direct { writer, .. } => writer.close(),
        }
    }
    *capturer = None;
    *injector = None;
    *encoder = None;
    guard.disconnect(status);
    let _ = guard.arm_listening();

    let mut h = shared.host.lock().unwrap();
    h.phase = HostPhase::Listening { port: listen_port };
    h.pending_approval = None;
    h.active_peer_name = None;
    h.active_peer_platform = None;
    h.active_sas_code = None;
    h.fps = 0.0;
    h.bitrate_kbps = 0.0;
    h.resolution = (0, 0);
    h.status_text = status.to_string();
}

fn send_host_control(transport: &mut Option<HostTransport>, msg: &ControlMessage) -> Result<(), String> {
    match transport {
        Some(HostTransport::WebRtc(rtc)) => rtc.send_control(msg).map_err(|e| e.to_string()),
        Some(HostTransport::Direct { writer, .. }) => {
            writer.send_control(msg).map_err(|e| e.to_string())
        }
        None => Err("no active host transport".into()),
    }
}

fn send_host_disconnect(transport: &mut Option<HostTransport>, reason: &str) {
    let _ = send_host_control(
        transport,
        &ControlMessage::Disconnect {
            reason: reason.to_string(),
        },
    );
    if let Some(t) = transport.take() {
        match t {
            HostTransport::WebRtc(mut rtc) => rtc.disconnect(),
            HostTransport::Direct { writer, .. } => writer.close(),
        }
    }
}

fn run_controller_direct_worker(
    shared: Arc<SharedState>,
    rx: Receiver<ControllerCommand>,
    targets: Vec<SocketAddr>,
    remote_name: String,
    remote_platform: Option<Platform>,
    mode: TransportMode,
) {
    let (local_name, local_platform, local_profile) = {
        let net = shared.network.lock().unwrap();
        (net.device_name.clone(), net.platform, net.profile.clone())
    };

    {
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::Connecting;
        c.remote_name = remote_name.clone();
        c.remote_platform = remote_platform;
        c.status_text = format!("Connecting to {remote_name}…");
        c.last_diagnostic = None;
    }

    let mut last_err = String::from("no candidate target addresses");
    let mut established: Option<(ControllerTransport, String, String, String, Option<Platform>)> =
        None;

    for target in &targets {
        let try_direct_only = mode == TransportMode::DirectStream
            || (mode == TransportMode::Auto && remote_platform == Some(Platform::Android));

        if try_direct_only {
            match connect_direct_stream(
                *target,
                Duration::from_secs(4),
                Some(Duration::from_millis(80)),
            ) {
                Ok((writer, reader)) => {
                    let sas = compute_sas_code(&local_name, &random_hex(6));
                    let label = if target.is_ipv6() {
                        "IPv6 Direct Stream"
                    } else {
                        "LAN/Overlay Direct Stream"
                    };
                    established = Some((
                        ControllerTransport::Direct { writer, reader },
                        sas,
                        target.to_string(),
                        label.into(),
                        remote_platform,
                    ));
                    break;
                }
                Err(e) => {
                    last_err = format!("{target}: {e}");
                    log_warn("connect", format!("DirectStream attempt failed: {last_err}"));
                }
            }
            continue;
        }

        // WebRTC (or Auto with automatic DirectStream fallback if remote speaks Android DirectStream)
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
                match DirectSignalClient::exchange(*target, &offer_sig, Duration::from_secs(4)) {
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
                        established = Some((
                            ControllerTransport::WebRtc(Box::new(rtc)),
                            sas,
                            target.to_string(),
                            label.into(),
                            Some(answer_sig.platform),
                        ));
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
                format!("Auto mode falling back to DirectStream for {target}"),
            );
            match connect_direct_stream(
                *target,
                Duration::from_secs(4),
                Some(Duration::from_millis(80)),
            ) {
                Ok((writer, reader)) => {
                    let sas = compute_sas_code(&local_name, &random_hex(6));
                    let label = if target.is_ipv6() {
                        "IPv6 Direct Stream"
                    } else {
                        "LAN/Overlay Direct Stream"
                    };
                    established = Some((
                        ControllerTransport::Direct { writer, reader },
                        sas,
                        target.to_string(),
                        label.into(),
                        remote_platform,
                    ));
                    break;
                }
                Err(e) => {
                    last_err = format!("{target}: {e}");
                    log_warn("connect", format!("DirectStream fallback failed: {last_err}"));
                }
            }
        }
    }

    let Some((transport, sas_code, remote_addr, transport_label, resolved_platform)) = established
    else {
        log_error(
            "connect",
            format!("All connection candidates to '{remote_name}' failed: {last_err}"),
        );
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
        let diag = diagnose_connection(&local_profile, &remote_prof, Some(&last_err));
        let mut c = shared.controller.lock().unwrap();
        c.phase = ControllerPhase::Disconnected;
        c.status_text = format!("Connection failed: {last_err}");
        c.last_diagnostic = Some(diag);
        return;
    };

    drive_controller_session(
        shared,
        rx,
        transport,
        local_name,
        local_platform,
        remote_name,
        resolved_platform,
        remote_addr,
        transport_label,
        sas_code,
    );
}

fn run_controller_offline_worker(shared: Arc<SharedState>, rx: Receiver<ControllerCommand>) {
    let (local_name, local_platform, local_profile) = {
        let net = shared.network.lock().unwrap();
        (net.device_name.clone(), net.platform, net.profile.clone())
    };

    let session_id = format!("w2w-{}", random_hex(6));
    let ctrl_nonce = random_hex(8);

    let (mut rtc, offer_sdp) = match W2wRtcSession::new_offerer("0.0.0.0:0".parse().unwrap(), Vec::new()) {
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

    // Wait for ApplyOfflineAnswer or Disconnect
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
            Ok(ControllerCommand::SendControl(_)) => {}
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
        return;
    }

    let sas = compute_sas_code(&ctrl_nonce, &answer_sig.sas_nonce);
    drive_controller_session(
        shared,
        rx,
        ControllerTransport::WebRtc(Box::new(rtc)),
        local_name,
        local_platform,
        answer_sig.device_name,
        Some(answer_sig.platform),
        "Offline WebRTC P2P".into(),
        "WebRTC (Offline DTLS-SRTP)".into(),
        sas,
    );
}

#[allow(clippy::too_many_arguments)]
fn drive_controller_session(
    shared: Arc<SharedState>,
    rx: Receiver<ControllerCommand>,
    mut transport: ControllerTransport,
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
        c.status_text = format!(
            "Connected to {remote_name} — verify SAS {sas_code} on host and wait for Accept"
        );
    }

    let mut auth_sent = false;
    let mut approved = false;
    let mut decoder = AutoVideoDecoder::new();
    let mut frame_seq: u64 = 0;
    let mut ping_seq: u64 = 1;
    let mut last_ping = Instant::now();
    let mut fps_window_start = Instant::now();
    let mut fps_frames: u32 = 0;
    let handshake_deadline = Instant::now() + Duration::from_secs(15);

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        // Send AuthRequest as soon as channel is ready
        if !auth_sent {
            let ready = match &transport {
                ControllerTransport::WebRtc(rtc) => rtc.channels_ready(),
                ControllerTransport::Direct { .. } => true,
            };
            if ready {
                let req = ControlMessage::AuthRequest {
                    controller_name: local_name.clone(),
                    controller_platform: local_platform,
                    sas_code: sas_code.clone(),
                };
                if let Err(e) = send_ctrl_msg(&mut transport, &req) {
                    set_controller_failure(&shared, remote_platform, &remote_addr, &e);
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

        // Handle UI outbound commands
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                ControllerCommand::Disconnect { reason } => {
                    let _ = send_ctrl_msg(&mut transport, &ControlMessage::Disconnect { reason });
                    close_ctrl_transport(transport);
                    return;
                }
                ControllerCommand::SendControl(msg) => {
                    if approved {
                        let _ = send_ctrl_msg(&mut transport, &msg);
                    }
                }
                ControllerCommand::ApplyOfflineAnswer { .. } => {}
            }
        }

        // Periodic heartbeat ping once approved
        if approved && last_ping.elapsed() >= Duration::from_secs(2) {
            last_ping = Instant::now();
            let seq = ping_seq;
            ping_seq += 1;
            let _ = send_ctrl_msg(
                &mut transport,
                &ControlMessage::Ping {
                    seq,
                    sent_ms: now_unix_ms(),
                },
            );
        }

        // Poll transport
        let mut controls = Vec::new();
        let mut frames = Vec::new();
        let mut disconnect_reason: Option<String> = None;

        match &mut transport {
            ControllerTransport::WebRtc(rtc) => match rtc.poll() {
                Ok(events) => {
                    for ev in events {
                        match ev {
                            RtcSessionEvent::ControlMessage(m) => controls.push(m),
                            RtcSessionEvent::MediaFrame(f) => frames.push(f),
                            RtcSessionEvent::Disconnected => {
                                disconnect_reason = Some("WebRTC session disconnected".into());
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) => disconnect_reason = Some(format!("WebRTC error: {e}")),
            },
            ControllerTransport::Direct { reader, .. } => match reader.read_packet() {
                Ok(Some(DirectPacket::Control(m))) => controls.push(m),
                Ok(Some(DirectPacket::Media(f))) => frames.push(f),
                Ok(None) => {}
                Err(e) => disconnect_reason = Some(format!("Connection closed: {e}")),
            },
        }

        for msg in controls {
            match msg {
                ControlMessage::AuthDecision { accepted, reason } => {
                    if accepted {
                        approved = true;
                        log_info(
                            "connect",
                            format!(
                                "Host approved session with '{}' via {} (SAS {})",
                                remote_name, transport_label, sas_code
                            ),
                        );
                        let mut c = shared.controller.lock().unwrap();
                        c.phase = ControllerPhase::Connected;
                        c.status_text = format!("Connected to {remote_name} (SAS {sas_code})");
                    } else {
                        let msg_text = reason.unwrap_or_else(|| "Host declined the request".into());
                        log_warn(
                            "connect",
                            format!("Host rejected session with '{remote_name}': {msg_text}"),
                        );
                        set_controller_failure(&shared, remote_platform, &remote_addr, &msg_text);
                        close_ctrl_transport(transport);
                        return;
                    }
                }
                ControlMessage::Ping { seq, sent_ms } => {
                    let _ = send_ctrl_msg(
                        &mut transport,
                        &ControlMessage::Pong {
                            seq,
                            echoed_ms: sent_ms,
                        },
                    );
                }
                ControlMessage::Pong { echoed_ms, .. } => {
                    let rtt = now_unix_ms().saturating_sub(echoed_ms);
                    shared.controller.lock().unwrap().rtt_ms = Some(rtt);
                }
                ControlMessage::Disconnect { reason } => {
                    disconnect_reason = Some(format!("Host ended session: {reason}"));
                }
                _ => {}
            }
        }

        for media in frames {
            let codec = media.header.codec;
            if let Ok(Some(decoded)) = decoder.decode(&media) {
                frame_seq += 1;
                fps_frames += 1;
                let w = decoded.width;
                let h = decoded.height;
                *shared.latest_frame.lock().unwrap() = Some(Arc::new(DecodedRemoteFrame {
                    seq: frame_seq,
                    width: w,
                    height: h,
                    codec,
                    rgba: decoded.rgba,
                }));

                let elapsed = fps_window_start.elapsed().as_secs_f32();
                if elapsed >= 0.8 {
                    let fps = fps_frames as f32 / elapsed;
                    let mut c = shared.controller.lock().unwrap();
                    c.fps = fps;
                    c.resolution = (w, h);
                    c.codec_label = codec_display_name(codec).into();
                    fps_frames = 0;
                    fps_window_start = Instant::now();
                } else {
                    let mut c = shared.controller.lock().unwrap();
                    if c.resolution != (w, h) {
                        c.resolution = (w, h);
                    }
                    if c.codec_label.is_empty() {
                        c.codec_label = codec_display_name(codec).into();
                    }
                }
            }
        }

        if let Some(reason) = disconnect_reason {
            log_info(
                "connect",
                format!("Controller session ended ({remote_name}): {reason}"),
            );
            let mut c = shared.controller.lock().unwrap();
            c.phase = ControllerPhase::Disconnected;
            c.status_text = reason;
            break;
        }

        thread::sleep(Duration::from_millis(3));
    }

    close_ctrl_transport(transport);
}

fn send_ctrl_msg(transport: &mut ControllerTransport, msg: &ControlMessage) -> Result<(), String> {
    match transport {
        ControllerTransport::WebRtc(rtc) => rtc.send_control(msg).map_err(|e| e.to_string()),
        ControllerTransport::Direct { writer, .. } => {
            writer.send_control(msg).map_err(|e| e.to_string())
        }
    }
}

fn close_ctrl_transport(transport: ControllerTransport) {
    match transport {
        ControllerTransport::WebRtc(mut rtc) => rtc.disconnect(),
        ControllerTransport::Direct { writer, .. } => writer.close(),
    }
}

fn set_controller_failure(
    shared: &Arc<SharedState>,
    remote_platform: Option<Platform>,
    remote_addr: &str,
    err_msg: &str,
) {
    log_error(
        "connect",
        format!("Controller failure ({remote_addr}): {err_msg}"),
    );
    let local_profile = shared.network.lock().unwrap().profile.clone();
    let remote_profile = NetworkProfile {
        platform: remote_platform.unwrap_or(Platform::Linux),
        has_lan_ipv4: !remote_addr.contains('['),
        has_global_ipv6: remote_addr.contains('['),
        overlay_ips: Vec::new(),
        nat_type: NatType::Unknown,
        is_cellular: false,
        public_endpoints: vec![remote_addr.to_string()],
    };
    let diag = diagnose_connection(&local_profile, &remote_profile, Some(err_msg));
    let mut c = shared.controller.lock().unwrap();
    c.phase = ControllerPhase::Disconnected;
    c.status_text = format!("Failed: {err_msg}");
    c.last_diagnostic = Some(diag);
}

fn should_fallback_to_direct_stream(err: &CoreError) -> bool {
    match err {
        CoreError::Io(io_err) => !matches!(
            io_err.kind(),
            ErrorKind::ConnectionRefused
                | ErrorKind::TimedOut
                | ErrorKind::AddrNotAvailable
                | ErrorKind::PermissionDenied
        ),
        _ => true,
    }
}

/// Build an Android-compatible `w2w1:...` direct-connect QR signal containing all local
/// Overlay, LAN IPv4, and Global IPv6 candidates for the currently bound host port.
pub fn build_host_direct_qr_code(net: &NetworkSnapshot, listen_port: u16) -> Result<String, String> {
    if listen_port == 0 {
        return Err("Host listen port must be non-zero".into());
    }

    let mut candidates = Vec::new();
    for iface in &net.interfaces {
        let kind = match iface.kind {
            AddressKind::Overlay => "overlay",
            AddressKind::LanPrivate => "lan",
            AddressKind::GlobalIpv6 => "ipv6",
            _ => continue,
        };
        candidates.push(serde_json::json!({
            "ip": iface.ip.to_string(),
            "port": listen_port,
            "kind": kind,
            "transport": "tcp",
        }));
    }

    let sdp_min = serde_json::json!({
        "ice_ufrag": random_hex(4),
        "ice_pwd": random_hex(12),
        "dtls_fingerprint": net.device_id,
        "candidates": candidates,
    });

    let signal = CompactSignal {
        v: PROTOCOL_VERSION,
        role: SignalRole::Offer,
        session_id: format!("host-{}", random_hex(6)),
        device_name: net.device_name.clone(),
        platform: net.platform,
        sas_nonce: random_hex(8),
        sdp_or_offer: sdp_min.to_string(),
    };

    encode_signal(&signal).map_err(|e| e.to_string())
}

/// Extract direct TCP candidate addresses from an Android/Desktop host QR `sdp_or_offer` JSON,
/// ordered by priority: `Overlay` > `LAN IPv4` > `Global IPv6` > other.
pub fn extract_direct_candidates(sdp_or_offer: &str) -> Vec<SocketAddr> {
    let trimmed = sdp_or_offer.trim();
    if !trimmed.starts_with('{') {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    let Some(arr) = val.get("candidates").and_then(|c| c.as_array()) else {
        return Vec::new();
    };

    let mut scored: Vec<(u8, SocketAddr)> = Vec::new();
    for item in arr {
        let Some(ip_str) = item.get("ip").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(port_u64) = item.get("port").and_then(|v| v.as_u64()) else {
            continue;
        };
        if port_u64 == 0 || port_u64 > u16::MAX as u64 {
            continue;
        }
        let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
            continue;
        };
        let kind = item
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let prio = match kind.as_str() {
            "overlay" => 0,
            "lan" => 1,
            "ipv6" => 2,
            _ => {
                if ip.is_ipv6() {
                    2
                } else {
                    1
                }
            }
        };
        let addr = SocketAddr::new(ip, port_u64 as u16);
        if !scored.iter().any(|(_, existing)| *existing == addr) {
            scored.push((prio, addr));
        }
    }

    scored.sort_by_key(|(prio, _)| *prio);
    scored.into_iter().map(|(_, addr)| addr).collect()
}

// =============================================================================
// Headless End-to-End Self-Test (--headless-self-test)
// =============================================================================

/// Result summary from [`run_headless_self_test`].
#[derive(Debug, Clone)]
pub struct SelfTestReport {
    pub capture_backend: String,
    pub codec: VideoCodec,
    pub encoded_bytes: usize,
    pub original_resolution: (u32, u32),
    pub decoded_resolution: (u32, u32),
    pub sas_code: String,
    pub non_zero_pixels: usize,
}

/// Run a full end-to-end desktop self-test without opening a GUI window:
/// Capture 1 frame -> Encode -> `str0m` DTLS-SRTP WebRTC loopback + `HostConsentGuard` -> Decode -> Verify pixels.
pub fn run_headless_self_test() -> Result<SelfTestReport, String> {
    // 1. Capture 1 frame (real native capturer first, fallback to synthetic only if display unavailable)
    let mut capturer: Box<dyn ScreenCapturer> = match create_native_capturer() {
        Ok(c) => c,
        Err(_) => Box::new(SyntheticCapturer::new(640, 360)),
    };
    let mut capture_backend = capturer.backend_name().to_string();
    let captured: ScreenFrame = match capturer.capture_frame() {
        Ok(f) => f,
        Err(err) => {
            capture_backend = format!("{capture_backend} -> synthetic-rgba ({err})");
            let mut synth = SyntheticCapturer::new(640, 360);
            synth.capture_frame().map_err(|e| e.to_string())?
        }
    };
    let orig_res = (captured.width, captured.height);

    // 2. Encode frame using default preferred codec (H.264 if compiled with `h264`, else JPEG)
    let mut encoder = create_preferred_encoder(is_h264_compiled(), 1280, 80)
        .map_err(|e| format!("encoder init failed: {e}"))?;
    let packet = encoder
        .encode(&captured, true)
        .map_err(|e| format!("encode failed: {e}"))?;
    let encoded_bytes = packet.data.len();
    let expected_w = packet.width as u32;
    let expected_h = packet.height as u32;
    let codec = packet.codec;

    let outbound_frame = MediaFrame::new(
        packet.codec,
        packet.keyframe,
        packet.width,
        packet.height,
        1,
        now_unix_ms(),
        packet.data,
    )
    .map_err(|e| format!("MediaFrame::new failed: {e}"))?;

    // 3. Establish real encrypted `str0m` WebRTC loopback via DualProtocolHostListener + DirectSignalClient
    let host_listener = DualProtocolHostListener::bind(0)
        .map_err(|e| format!("bind host listener failed: {e}"))?;
    let host_signal_addr =
        SocketAddr::new("127.0.0.1".parse().unwrap(), host_listener.local_addr().port());

    let (mut ctrl_rtc, offer_sdp) =
        W2wRtcSession::new_offerer("127.0.0.1:0".parse().unwrap(), Vec::new())
            .map_err(|e| format!("offerer init failed: {e}"))?;
    let ctrl_nonce = random_hex(8);
    let offer_sig = ctrl_rtc.build_compact_signal(
        "sess-self-test",
        "SelfTest-Controller",
        Platform::current(),
        &ctrl_nonce,
        offer_sdp,
    );

    let host_accept_handle = thread::spawn(move || -> Result<(W2wRtcSession, String), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if Instant::now() > deadline {
                return Err("timed out waiting for direct signal offer".into());
            }
            if let Some(peer) = host_listener
                .try_accept(|offer| {
                    let host_nonce = random_hex(8);
                    let (host_rtc, answer_sdp) = W2wRtcSession::new_answerer(
                        "127.0.0.1:0".parse().unwrap(),
                        Vec::new(),
                        &offer.sdp_or_offer,
                    )?;
                    let answer_sig = host_rtc.build_compact_signal(
                        &offer.session_id,
                        "SelfTest-Host",
                        Platform::current(),
                        host_nonce.clone(),
                        answer_sdp,
                    );
                    Ok((host_rtc, answer_sig, host_nonce))
                })
                .map_err(|e| format!("host try_accept failed: {e}"))?
            {
                match peer {
                    AcceptedHostPeer::WebRtc {
                        session,
                        host_nonce,
                        ..
                    } => return Ok((session, host_nonce)),
                    AcceptedHostPeer::DirectStream { .. } => {
                        return Err("unexpected direct stream in WebRTC self-test".into());
                    }
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    });

    let answer_sig =
        DirectSignalClient::exchange(host_signal_addr, &offer_sig, Duration::from_secs(5))
            .map_err(|e| format!("DirectSignalClient::exchange failed: {e}"))?;
    ctrl_rtc
        .accept_answer(&answer_sig.sdp_or_offer)
        .map_err(|e| format!("accept_answer failed: {e}"))?;
    let (mut host_rtc, host_nonce) = host_accept_handle
        .join()
        .map_err(|_| "host accept thread panicked".to_string())??;

    let sas_code = compute_sas_code(&ctrl_nonce, &host_nonce);
    let sas_check = compute_sas_code(&answer_sig.sas_nonce, &ctrl_nonce);
    if sas_code != sas_check || sas_code.len() != 4 {
        return Err("4-digit SAS verification mismatch".into());
    }

    // 4. Drive ICE + DTLS-SRTP + DataChannels open
    let rtc_deadline = Instant::now() + Duration::from_secs(10);
    while !(ctrl_rtc.channels_ready() && host_rtc.channels_ready()) {
        if Instant::now() > rtc_deadline {
            return Err("timed out establishing str0m WebRTC DTLS-SRTP channels".into());
        }
        let _ = ctrl_rtc.poll().map_err(|e| e.to_string())?;
        let _ = host_rtc.poll().map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(5));
    }

    // 5. Enforce HostConsentGuard approval before media transmission
    let mut guard = HostConsentGuard::new();
    guard.arm_listening().map_err(|e| e.to_string())?;
    if host_rtc
        .send_media_frame_guarded(&outbound_frame, &guard)
        .is_ok()
    {
        return Err("HostConsentGuard failed to block unapproved media transmission".into());
    }

    ctrl_rtc
        .send_control(&ControlMessage::AuthRequest {
            controller_name: "SelfTest-Controller".into(),
            controller_platform: Platform::current(),
            sas_code: sas_code.clone(),
        })
        .map_err(|e| e.to_string())?;

    let mut received_media: Option<MediaFrame> = None;
    let mut ctrl_approved = false;
    let transfer_deadline = Instant::now() + Duration::from_secs(10);

    while received_media.is_none() || !ctrl_approved {
        if Instant::now() > transfer_deadline {
            return Err("timed out transferring encrypted media frame over str0m".into());
        }

        for ev in host_rtc.poll().map_err(|e| e.to_string())? {
            if let RtcSessionEvent::ControlMessage(ControlMessage::AuthRequest {
                controller_name,
                controller_platform,
                sas_code: req_sas,
            }) = ev
            {
                guard
                    .submit_remote_request(
                        "sess-self-test",
                        controller_name,
                        controller_platform,
                        &req_sas,
                    )
                    .map_err(|e| e.to_string())?;
                let decision = guard
                    .confirm_by_local_user("sess-self-test", &req_sas)
                    .map_err(|e| e.to_string())?;
                host_rtc.send_control(&decision).map_err(|e| e.to_string())?;
                host_rtc
                    .send_media_frame_guarded(&outbound_frame, &guard)
                    .map_err(|e| e.to_string())?;
            }
        }

        for ev in ctrl_rtc.poll().map_err(|e| e.to_string())? {
            match ev {
                RtcSessionEvent::ControlMessage(ControlMessage::AuthDecision {
                    accepted, ..
                }) => {
                    if !accepted {
                        return Err("host rejected self-test auth".into());
                    }
                    ctrl_approved = true;
                }
                RtcSessionEvent::MediaFrame(f) => {
                    received_media = Some(f);
                }
                _ => {}
            }
        }

        thread::sleep(Duration::from_millis(5));
    }

    ctrl_rtc.disconnect();
    host_rtc.disconnect();

    // 6. Decode received frame and verify dimensions + pixels
    let media = received_media.expect("media frame received");
    let mut decoder = AutoVideoDecoder::new();
    let decoded = decoder
        .decode(&media)
        .map_err(|e| format!("decode failed: {e}"))?
        .ok_or_else(|| "decoder produced no output frame".to_string())?;

    if decoded.width != expected_w || decoded.height != expected_h {
        return Err(format!(
            "decoded resolution mismatch: got {}x{}, expected {}x{}",
            decoded.width, decoded.height, expected_w, expected_h
        ));
    }

    let non_zero_pixels = decoded
        .rgba
        .chunks_exact(4)
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count();

    Ok(SelfTestReport {
        capture_backend,
        codec,
        encoded_bytes,
        original_resolution: orig_res,
        decoded_resolution: (decoded.width, decoded.height),
        sas_code,
        non_zero_pixels,
    })
}

// =============================================================================
// Helpers
// =============================================================================

fn scan_local_network(
    platform: Platform,
    nat_type: NatType,
    public_endpoints: Vec<String>,
) -> (Vec<LocalInterfaceInfo>, NetworkProfile) {
    let interfaces = OverlayScanner::scan();
    let overlay_ips: Vec<String> = interfaces
        .iter()
        .filter(|i| i.kind == AddressKind::Overlay)
        .map(|i| i.ip.to_string())
        .collect();
    let has_lan_ipv4 = interfaces
        .iter()
        .any(|i| i.kind == AddressKind::LanPrivate && i.ip.is_ipv4());
    let has_global_ipv6 = interfaces
        .iter()
        .any(|i| i.kind == AddressKind::GlobalIpv6);

    let profile = NetworkProfile {
        platform,
        has_lan_ipv4,
        has_global_ipv6,
        overlay_ips,
        nat_type,
        is_cellular: false,
        public_endpoints,
    };
    (interfaces, profile)
}

fn detect_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("w2w-{}", Platform::current().as_str()))
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn codec_display_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::Jpeg => "JPEG",
        VideoCodec::Rgba => "RGBA",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_self_test_end_to_end_passes() {
        let report = run_headless_self_test().expect("headless self-test must pass");
        assert!(report.encoded_bytes > 0);
        assert!(report.decoded_resolution.0 >= 16);
        assert!(report.decoded_resolution.1 >= 16);
        assert_eq!(report.sas_code.len(), 4);
    }

    #[test]
    fn desktop_engine_defaults_to_idle_with_no_listening_port() {
        let engine = DesktopEngine::new(Some("TestHost".into()), 0);
        let host = engine.host_snapshot();
        assert_eq!(host.phase, HostPhase::Idle);
        assert_eq!(host.listen_port, 0);
        assert!(host.pending_approval.is_none());
        assert!(host.host_direct_qr_code.is_empty());
    }

    #[test]
    fn host_direct_qr_code_roundtrip_and_candidate_priority_sorting() {
        let net = NetworkSnapshot {
            device_id: "w2w-test-01".into(),
            device_name: "DeskHost".into(),
            platform: Platform::Windows,
            interfaces: vec![
                LocalInterfaceInfo {
                    name: "eth0".into(),
                    ip: "240e:390::10".parse().unwrap(),
                    kind: AddressKind::GlobalIpv6,
                },
                LocalInterfaceInfo {
                    name: "wlan0".into(),
                    ip: "192.168.1.42".parse().unwrap(),
                    kind: AddressKind::LanPrivate,
                },
                LocalInterfaceInfo {
                    name: "tailscale0".into(),
                    ip: "100.64.0.9".parse().unwrap(),
                    kind: AddressKind::Overlay,
                },
            ],
            profile: NetworkProfile {
                platform: Platform::Windows,
                has_lan_ipv4: true,
                has_global_ipv6: true,
                overlay_ips: vec!["100.64.0.9".into()],
                nat_type: NatType::Unknown,
                is_cellular: false,
                public_endpoints: Vec::new(),
            },
            preflight_diagnostic: DiagnosticTriplet {
                local_net: String::new(),
                remote_net: String::new(),
                failure_reason: String::new(),
                suggested_action: String::new(),
                severity: DiagnosticSeverity::Info,
            },
            peers: Vec::new(),
            stun_probing: false,
        };

        let code = build_host_direct_qr_code(&net, 47821).expect("build QR code");
        assert!(code.starts_with("w2w1:"));

        let decoded = decode_signal(&code).expect("decode w2w1 host code");
        assert_eq!(decoded.device_name, "DeskHost");
        assert_eq!(decoded.platform, Platform::Windows);

        let candidates = extract_direct_candidates(&decoded.sdp_or_offer);
        assert_eq!(
            candidates,
            vec![
                "100.64.0.9:47821".parse::<SocketAddr>().unwrap(),
                "192.168.1.42:47821".parse::<SocketAddr>().unwrap(),
                "[240e:390::10]:47821".parse::<SocketAddr>().unwrap(),
            ]
        );
    }
}

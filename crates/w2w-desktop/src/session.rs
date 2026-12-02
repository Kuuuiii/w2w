//! Desktop session engine integrating `w2w-core` (`str0m` WebRTC, LAN discovery, Overlay
//! scanner, STUN, HostConsentGuard, Diagnostics) and full-duplex 120 FPS Android-compatible
//! direct TCP streams.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui;
use rand::RngCore;
use w2w_core::{
    derive_gaming_keys, diagnose_connection, diagnose_single_endpoint, probe_udp_peer, AddressKind,
    CoreError, DirectSignalClient, DiscoveredPeer, GamingKeypair, GamingUdpSocket, HighResPacer,
    HostConsentGuard, LanDiscoverer, LocalInterfaceInfo, OfflineSignalExchange, OverlayScanner,
    RtcSessionEvent, StunClient, W2wRtcSession, DEFAULT_PEER_TTL, DEFAULT_STUN_SERVER_A,
    DEFAULT_STUN_SERVER_B,
};
use w2w_proto::{
    compute_sas_code, decode_signal, encode_signal, hid_usage_to_win_vk, CompactSignal,
    ControlMessage, DiagnosticSeverity, DiagnosticTriplet, GamingInputPacket, LanBeacon,
    MediaFrame, MediaFrameHeader, NatType, NetworkProfile, Platform, PointerAction, SignalRole,
    VideoCodec, CAP_DISPLAY_INFO, CAP_KEYFRAME_REQUEST, CAP_UDP_MEDIA, FRAME_FLAG_GAMING_MODE,
    LOCAL_CAPABILITIES, PROTOCOL_VERSION,
};
#[cfg(target_os = "windows")]
use w2w_proto::{CAP_CODEC_HEVC, FRAME_FLAG_KEYFRAME};

use crate::codec::{
    create_preferred_encoder, is_h264_compiled, AutoVideoDecoder, VideoDecoder, VideoEncoder,
    MIN_H264_BITRATE_BPS,
};
use crate::direct_stream::{
    connect_direct_stream, AcceptedHostPeer, DirectPacket, DirectStreamReader, DirectStreamWriter,
    DualProtocolHostListener, StreamError, DEFAULT_HOST_PORT,
};
use crate::gaming_transport::{
    now_unix_us, CtrlGamingInputTx, CtrlGamingUdpChannel, HostGamingUdpChannel,
};
use crate::logger::{log_error, log_info, log_warn};
use crate::platform::{
    create_native_capturer, create_native_injector, detect_local_display_capabilities,
    fast_frame_hash, set_gaming_thread_priority, CaptureOutcome, InputInjector, NoopInputInjector,
    ScreenCapturer, ScreenFrame, SyntheticCapturer,
};
use crate::qr::{parse_direct_target, ParsedTarget};

/// Target host capture interval: 8 ms (~120 FPS ceiling).
const HOST_CAPTURE_INTERVAL: Duration = Duration::from_millis(8);

/// Periodic keepalive frame interval when screen is completely static.
const HOST_STATIC_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Maximum buffered media frames in the host outbound writer queue (drops stale non-IDR frames).
const HOST_MEDIA_QUEUE_CAPACITY: usize = 2;

/// DirectStream TCP connect timeout per candidate.
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// DirectStream liveness probe window waiting for the first `"WK"` / `"W2"` packet.
const DIRECT_LIVENESS_PROBE_TIMEOUT: Duration = Duration::from_millis(2800);

/// Heartbeat ping interval once a session is approved.
const CONTROLLER_PING_INTERVAL: Duration = Duration::from_secs(2);

/// Dead-peer watchdog timeout on the controller side.
const CONTROLLER_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(15);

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
    /// True when Gaming Mode (1080p up to 240Hz zero-copy GPU + UDP) is enabled.
    pub gaming_mode: bool,
    /// True when direct encrypted `W2U`/`W2I` UDP channel is active.
    pub udp_active: bool,
    /// Latest receiver-reported packet loss in permille (`0..=1000`).
    pub loss_permille: u16,
    /// Active hardware acceleration pipeline label (e.g. `"DXGI+NVENC"` / `"Software"`).
    pub hw_pipeline_label: String,
    /// Negotiated Gaming Mode target FPS ceiling (e.g. `144` or `240`).
    pub target_fps: u16,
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
            gaming_mode: false,
            udp_active: false,
            loss_permille: 0,
            hw_pipeline_label: String::new(),
            target_fps: 120,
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

/// Display geometry & rotation advertised by the remote Host via `ControlMessage::DisplayInfo`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RemoteDisplayInfo {
    pub width: u16,
    pub height: u16,
    pub rotation_deg: u16,
    pub content_left: f32,
    pub content_top: f32,
    pub content_right: f32,
    pub content_bottom: f32,
}

/// Latest decoded remote screen frame shared with the UI renderer.
#[derive(Debug, Clone)]
pub struct DecodedRemoteFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub rotation_deg: u16,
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
    pub rtt_ms: Option<u32>,
    pub fps: f32,
    pub codec_label: String,
    pub resolution: (u32, u32),
    pub remote_display_info: Option<RemoteDisplayInfo>,
    pub status_text: String,
    pub offline_offer_code: String,
    pub last_diagnostic: Option<DiagnosticTriplet>,
    /// True when Gaming Mode (1080p up to 240Hz) is enabled.
    pub gaming_mode: bool,
    /// True when direct encrypted `W2U`/`W2I` UDP channel is active.
    pub udp_active: bool,
    /// Live received media bitrate in kbps.
    pub bitrate_kbps: f32,
    /// Latest measured UDP loss in permille (`0..=1000`).
    pub loss_permille: u16,
    /// Active hardware decoder/viewer pipeline label.
    pub hw_pipeline_label: String,
    /// Negotiated target FPS ceiling.
    pub target_fps: u16,
    /// True while the dedicated Windows D3D11 Flip-Model fullscreen viewer window is open (`egui` at 0Hz).
    pub d3d11_viewer_active: bool,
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
            remote_display_info: None,
            status_text: "Disconnected".into(),
            offline_offer_code: String::new(),
            last_diagnostic: None,
            gaming_mode: false,
            udp_active: false,
            bitrate_kbps: 0.0,
            loss_permille: 0,
            hw_pipeline_label: String::new(),
            target_fps: 120,
            d3d11_viewer_active: false,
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
    SetGamingMode(bool),
    Stop,
}

enum ControllerCommand {
    ApplyOfflineAnswer { code: String },
    SendControl(ControlMessage),
    SetGamingMode(bool),
    Disconnect { reason: String },
}

enum HostReaderEvent {
    AuthRequest {
        controller_name: String,
        controller_platform: Platform,
        sas_code: String,
        caps: u32,
    },
    DisplayCapabilities {
        max_width: u16,
        max_height: u16,
        max_refresh_hz: u16,
        supports_hevc: bool,
        supports_hdr10: bool,
    },
    GamingChannelOffer {
        udp_port: u16,
        pubkey_sec1_b64: String,
        preferred_codec: VideoCodec,
        target_fps: u16,
        target_bitrate_kbps: u32,
        gaming_mode: bool,
    },
    GamingModeConfig {
        enabled: bool,
        target_fps: u16,
        target_bitrate_kbps: u32,
        preferred_codec: VideoCodec,
    },
    Disconnected(String),
}

/// Priority outbound queue for the Host DirectStream writer thread:
/// - Control messages (`Pong`, `AuthDecision`, `DisplayInfo`, `Disconnect`) are ALWAYS drained
///   strictly before any media frame.
/// - Media queue is bounded to capacity 2; stale non-IDR frames are dropped on backpressure and
///   trigger an immediate IDR request.
struct HostOutboundState {
    controls: VecDeque<ControlMessage>,
    media: VecDeque<MediaFrame>,
    closed: bool,
}

struct HostOutboundQueue {
    state: Mutex<HostOutboundState>,
    cv: Condvar,
    dropped_frames: AtomicU32,
}

impl HostOutboundQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(HostOutboundState {
                controls: VecDeque::new(),
                media: VecDeque::with_capacity(HOST_MEDIA_QUEUE_CAPACITY),
                closed: false,
            }),
            cv: Condvar::new(),
            dropped_frames: AtomicU32::new(0),
        }
    }

    fn push_control(&self, msg: ControlMessage) {
        if let Ok(mut st) = self.state.lock() {
            if !st.closed {
                st.controls.push_back(msg);
                self.cv.notify_one();
            }
        }
    }

    fn push_media(&self, frame: MediaFrame, keyframe_requested: &AtomicBool) {
        if let Ok(mut st) = self.state.lock() {
            if st.closed {
                return;
            }
            while st.media.len() >= HOST_MEDIA_QUEUE_CAPACITY {
                // Prefer dropping an older non-IDR delta frame over a keyframe.
                if let Some(pos) = st.media.iter().position(|f| !f.header.is_keyframe()) {
                    st.media.remove(pos);
                    keyframe_requested.store(true, Ordering::Release);
                    self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                } else {
                    st.media.pop_front();
                    self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            st.media.push_back(frame);
            self.cv.notify_one();
        }
    }

    fn take_dropped_count(&self) -> u32 {
        self.dropped_frames.swap(0, Ordering::Relaxed)
    }

    fn pop_next(&self) -> Option<HostOutboundItem> {
        let mut st = self.state.lock().ok()?;
        loop {
            if let Some(ctrl) = st.controls.pop_front() {
                return Some(HostOutboundItem::Control(ctrl));
            }
            if st.closed {
                return None;
            }
            if let Some(media) = st.media.pop_front() {
                return Some(HostOutboundItem::Media(media));
            }
            st = self.cv.wait(st).ok()?;
        }
    }

    fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            st.media.clear();
            self.cv.notify_all();
        }
    }
}

enum HostOutboundItem {
    Control(ControlMessage),
    Media(MediaFrame),
}

struct HostDirectHandle {
    writer: DirectStreamWriter,
    outbound: Arc<HostOutboundQueue>,
    reader_rx: Receiver<HostReaderEvent>,
    reader_handle: Option<JoinHandle<()>>,
    writer_handle: Option<JoinHandle<()>>,
}

impl HostDirectHandle {
    fn shutdown(mut self, disconnect_reason: Option<&str>) {
        if let Some(reason) = disconnect_reason {
            let _ = self.writer.send_control(&ControlMessage::Disconnect {
                reason: reason.to_string(),
            });
        }
        self.outbound.close();
        self.writer.close();
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.writer_handle.take() {
            let _ = h.join();
        }
    }
}

enum HostTransport {
    WebRtc(Box<W2wRtcSession>),
    Direct(HostDirectHandle),
}

/// Established DirectStream connection after passing the 2.8s TUN-proof liveness probe.
pub(crate) struct ProbedDirectConnection {
    pub writer: DirectStreamWriter,
    pub reader: DirectStreamReader,
    pub first_packet: DirectPacket,
    pub sas_code: String,
    pub target: SocketAddr,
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
        probed: ProbedDirectConnection,
        transport_label: String,
        resolved_platform: Option<Platform>,
    },
}

/// Shared state synchronized between background worker threads and the `egui` UI thread.
struct SharedState {
    network: Mutex<NetworkSnapshot>,
    host: Mutex<HostSnapshot>,
    controller: Mutex<ControllerSnapshot>,
    latest_frame: Mutex<Option<Arc<DecodedRemoteFrame>>>,
    host_beacon_port: Mutex<Option<u16>>,
    egui_ctx: Mutex<Option<egui::Context>>,
    lan_discovery_paused: Arc<AtomicBool>,
    gaming_mode: AtomicBool,
    d3d11_viewer_active: Arc<AtomicBool>,
    ctrl_udp_input_tx: Mutex<Option<CtrlGamingInputTx>>,
    #[cfg(target_os = "windows")]
    d3d11_viewer: Mutex<Option<crate::gpu_win::D3d11GamingViewer>>,
    shutdown_flag: AtomicBool,
}

fn request_ui_repaint(shared: &SharedState) {
    // Suspend egui repainting to 0 Hz while the dedicated D3D11 Flip-Model 240Hz viewer is active!
    if shared.d3d11_viewer_active.load(Ordering::Acquire) {
        return;
    }
    if let Ok(guard) = shared.egui_ctx.lock() {
        if let Some(ctx) = guard.as_ref() {
            ctx.request_repaint();
        }
    }
}

fn update_lan_discovery_pause(shared: &SharedState) {
    let gaming = shared.gaming_mode.load(Ordering::Relaxed);
    let host_sharing = shared
        .host
        .lock()
        .map(|h| h.phase == HostPhase::Sharing)
        .unwrap_or(false);
    let ctrl_connected = shared
        .controller
        .lock()
        .map(|c| c.phase == ControllerPhase::Connected)
        .unwrap_or(false);
    shared
        .lan_discovery_paused
        .store(gaming && (host_sharing || ctrl_connected), Ordering::Relaxed);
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
            egui_ctx: Mutex::new(None),
            lan_discovery_paused: Arc::new(AtomicBool::new(false)),
            gaming_mode: AtomicBool::new(false),
            d3d11_viewer_active: Arc::new(AtomicBool::new(false)),
            ctrl_udp_input_tx: Mutex::new(None),
            #[cfg(target_os = "windows")]
            d3d11_viewer: Mutex::new(None),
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

    /// Store the `egui::Context` so decoded video frames and session events immediately wake UI repaints.
    pub fn set_egui_context(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.shared.egui_ctx.lock() {
            *guard = Some(ctx);
        }
    }

    pub fn prefer_h264(&self) -> bool {
        self.prefer_h264.load(Ordering::Relaxed)
    }

    pub fn set_prefer_h264(&self, enabled: bool) {
        self.prefer_h264
            .store(enabled && is_h264_compiled(), Ordering::Relaxed);
    }

    /// Returns `true` if Gaming Mode (1080p up to 240Hz zero-copy GPU + encrypted UDP) is enabled.
    pub fn gaming_mode(&self) -> bool {
        self.shared.gaming_mode.load(Ordering::Relaxed)
    }

    /// Enable or disable Gaming Mode (can be toggled before or during an active session).
    pub fn set_gaming_mode(&self, enabled: bool) {
        self.shared.gaming_mode.store(enabled, Ordering::Relaxed);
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
        update_lan_discovery_pause(&self.shared);
        log_info("gaming", format!("Gaming Mode toggled: enabled={enabled}"));
        request_ui_repaint(&self.shared);
    }

    /// Returns `true` while the dedicated Windows D3D11 Flip-Model 240Hz viewer window is open.
    pub fn is_d3d11_viewer_active(&self) -> bool {
        self.shared.d3d11_viewer_active.load(Ordering::Acquire)
    }

    /// Launch the dedicated Windows D3D11 Flip-Model 240Hz fullscreen gaming window (`egui` suspended to 0 Hz).
    pub fn open_d3d11_gaming_viewer(&self) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            if self.is_d3d11_viewer_active() {
                return Ok(());
            }
            let remote_name = self.shared.controller.lock().unwrap().remote_name.clone();
            let title = format!("w2w Gaming 240Hz — {remote_name}");
            let shared_for_input = Arc::clone(&self.shared);
            let ctrl_tx_fallback = self.ctrl_tx.lock().unwrap().clone();

            let viewer = crate::gpu_win::D3d11GamingViewer::spawn(
                title,
                Arc::clone(&self.shared.d3d11_viewer_active),
                move |pkt| {
                    // Hot path: zero-alloc encrypted W2I UDP binary input!
                    let sent_udp = shared_for_input
                        .ctrl_udp_input_tx
                        .lock()
                        .ok()
                        .and_then(|g| g.as_ref().map(|tx| tx.send_input(&pkt).is_ok()))
                        .unwrap_or(false);
                    if !sent_udp {
                        // Graceful fallback over reliable TCP/WebRTC control channel.
                        if let Some(tx) = ctrl_tx_fallback.as_ref() {
                            if let Some(msg) = gaming_input_to_fallback_control(&pkt) {
                                let _ = tx.send(ControllerCommand::SendControl(msg));
                            }
                        }
                    }
                },
            )?;
            *self.shared.d3d11_viewer.lock().unwrap() = Some(viewer);
            if let Ok(mut c) = self.shared.controller.lock() {
                c.d3d11_viewer_active = true;
            }
            // Request an immediate IDR keyframe so the D3D11 HW decoder displays instantly.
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
        {
            if let Some(mut viewer) = self.shared.d3d11_viewer.lock().unwrap().take() {
                viewer.close();
            }
        }
        self.shared
            .d3d11_viewer_active
            .store(false, Ordering::Release);
        if let Ok(mut c) = self.shared.controller.lock() {
            c.d3d11_viewer_active = false;
        }
        request_ui_repaint(&self.shared);
    }

    /// Send a binary `GamingInputPacket` over encrypted `W2I` UDP when active (else fallback).
    pub fn send_gaming_input(&self, pkt: GamingInputPacket) {
        let sent_udp = self
            .shared
            .ctrl_udp_input_tx
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|tx| tx.send_input(&pkt).is_ok()))
            .unwrap_or(false);
        if !sent_udp {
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
        snap.d3d11_viewer_active = self.shared.d3d11_viewer_active.load(Ordering::Acquire);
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
                let (ifaces, profile) = scan_local_network(net.platform, report.nat_type, endpoints);
                net.interfaces = ifaces;
                net.preflight_diagnostic = diagnose_single_endpoint(&profile);
                net.profile = profile;
                net.stun_probing = false;
                drop(net);
                request_ui_repaint(&shared);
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
        let prev_gaming = self.shared.gaming_mode.load(Ordering::Relaxed);
        let mut reset_snap = HostSnapshot::default();
        reset_snap.gaming_mode = prev_gaming;
        *self.shared.host.lock().unwrap() = reset_snap;
        update_lan_discovery_pause(&self.shared);
        request_ui_repaint(&self.shared);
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

    /// Infer platform (especially `Platform::Android`) from recently discovered LAN/Overlay peers
    /// matching any candidate IP so Android targets skip the WebRTC probe automatically.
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
                if peer.beacon.platform == Platform::Android {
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
                    format!("IPv6 address '{addr}' entered in LAN IPv4 field; connecting over IPv6"),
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
        request_ui_repaint(&self.shared);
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
        self.close_d3d11_gaming_viewer();
        *self.shared.ctrl_udp_input_tx.lock().unwrap() = None;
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
        let prev_gaming = self.shared.gaming_mode.load(Ordering::Relaxed);
        *ctrl = ControllerSnapshot::default();
        ctrl.last_diagnostic = prev_diag;
        ctrl.gaming_mode = prev_gaming;
        drop(ctrl);
        update_lan_discovery_pause(&self.shared);
        request_ui_repaint(&self.shared);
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
// Background Workers: LAN Discovery
// =============================================================================

fn run_discovery_loop(shared: Arc<SharedState>) {
    let device_id = shared.network.lock().unwrap().device_id.clone();
    let mut discoverer = LanDiscoverer::bind_default(&device_id)
        .or_else(|_| LanDiscoverer::bind_port(0, &device_id))
        .ok()
        .map(|d| d.with_pause_flag(Arc::clone(&shared.lan_discovery_paused)));

    let mut last_broadcast = Instant::now() - Duration::from_secs(10);
    let mut last_iface_scan = Instant::now();

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        // Completely suspend LAN UDP discovery & interface scans during active Gaming Mode!
        if shared.lan_discovery_paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(250));
            continue;
        }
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

// =============================================================================
// Background Workers: Desktop Host (3-Thread Full-Duplex 120 FPS Architecture)
// =============================================================================

fn spawn_host_direct_threads(
    writer: DirectStreamWriter,
    mut reader: DirectStreamReader,
    guard: Arc<Mutex<HostConsentGuard>>,
    injector: Arc<Mutex<Option<Box<dyn InputInjector>>>>,
    keyframe_requested: Arc<AtomicBool>,
) -> HostDirectHandle {
    let outbound = Arc::new(HostOutboundQueue::new());
    let (reader_tx, reader_rx) = mpsc::channel();

    // Immediately send Ping(seq=0) so connecting v1.0.4 controllers complete their liveness probe in <2ms!
    outbound.push_control(ControlMessage::Ping {
        seq: 0,
        sent_ms: now_unix_ms(),
    });

    // Dedicated Thread 1: blocking reader dispatching inputs & Pong in <1-2ms.
    let reader_outbound = Arc::clone(&outbound);
    let reader_tx_clone = reader_tx.clone();
    let reader_handle = thread::Builder::new()
        .name("w2w-host-reader".into())
        .spawn(move || {
            let _ = reader.set_read_timeout(None);
            loop {
                match reader.read_packet() {
                    Ok(Some(DirectPacket::Control(msg))) => match msg {
                        ControlMessage::AuthRequest {
                            controller_name,
                            controller_platform,
                            sas_code,
                            caps,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::AuthRequest {
                                controller_name,
                                controller_platform,
                                sas_code,
                                caps,
                            });
                        }
                        ControlMessage::Ping { seq, sent_ms } => {
                            reader_outbound.push_control(ControlMessage::Pong {
                                seq,
                                echoed_ms: sent_ms,
                            });
                        }
                        ControlMessage::RequestKeyframe => {
                            keyframe_requested.store(true, Ordering::Release);
                        }
                        ControlMessage::DisplayCapabilities {
                            max_width,
                            max_height,
                            max_refresh_hz,
                            supports_hevc,
                            supports_hdr10,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::DisplayCapabilities {
                                max_width,
                                max_height,
                                max_refresh_hz,
                                supports_hevc,
                                supports_hdr10,
                            });
                        }
                        ControlMessage::GamingChannelOffer {
                            udp_port,
                            pubkey_sec1_b64,
                            preferred_codec,
                            target_fps,
                            target_bitrate_kbps,
                            gaming_mode,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::GamingChannelOffer {
                                udp_port,
                                pubkey_sec1_b64,
                                preferred_codec,
                                target_fps,
                                target_bitrate_kbps,
                                gaming_mode,
                            });
                        }
                        ControlMessage::GamingModeConfig {
                            enabled,
                            target_fps,
                            target_bitrate_kbps,
                            preferred_codec,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::GamingModeConfig {
                                enabled,
                                target_fps,
                                target_bitrate_kbps,
                                preferred_codec,
                            });
                        }
                        ControlMessage::Disconnect { reason } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::Disconnected(format!(
                                "Peer disconnected: {reason}"
                            )));
                            break;
                        }
                        ControlMessage::PointerEvent {
                            action,
                            x_norm,
                            y_norm,
                            button,
                            delta_y,
                        } => {
                            let authorized = guard
                                .lock()
                                .map(|g| {
                                    g.authorize_input_event(&ControlMessage::PointerEvent {
                                        action,
                                        x_norm,
                                        y_norm,
                                        button,
                                        delta_y,
                                    })
                                    .is_ok()
                                })
                                .unwrap_or(false);
                            if authorized {
                                if let Ok(mut inj_guard) = injector.lock() {
                                    if let Some(inj) = inj_guard.as_mut() {
                                        let _ = inj.inject_pointer(
                                            action, x_norm, y_norm, button, delta_y,
                                        );
                                    }
                                }
                            }
                        }
                        ControlMessage::KeyEvent {
                            key_code,
                            pressed,
                            modifiers,
                        } => {
                            let authorized = guard
                                .lock()
                                .map(|g| {
                                    g.authorize_input_event(&ControlMessage::KeyEvent {
                                        key_code,
                                        pressed,
                                        modifiers,
                                    })
                                    .is_ok()
                                })
                                .unwrap_or(false);
                            if authorized {
                                if let Ok(mut inj_guard) = injector.lock() {
                                    if let Some(inj) = inj_guard.as_mut() {
                                        let _ = inj.inject_key(key_code, pressed, modifiers);
                                    }
                                }
                            }
                        }
                        ControlMessage::AndroidNavAction { action } => {
                            let authorized = guard
                                .lock()
                                .map(|g| {
                                    g.authorize_input_event(&ControlMessage::AndroidNavAction {
                                        action,
                                    })
                                    .is_ok()
                                })
                                .unwrap_or(false);
                            if authorized {
                                if let Ok(mut inj_guard) = injector.lock() {
                                    if let Some(inj) = inj_guard.as_mut() {
                                        let _ = inj.inject_android_nav(action);
                                    }
                                }
                            }
                        }
                        _ => {}
                    },
                    Ok(Some(DirectPacket::Media(_))) | Ok(None) => {}
                    Err(e) => {
                        let _ = reader_tx_clone.send(HostReaderEvent::Disconnected(format!(
                            "Direct stream closed: {e}"
                        )));
                        break;
                    }
                }
            }
        })
        .ok();

    // Dedicated Thread 2: strict control-before-media writer thread.
    let writer_clone = writer.clone();
    let writer_outbound = Arc::clone(&outbound);
    let writer_handle = thread::Builder::new()
        .name("w2w-host-writer".into())
        .spawn(move || {
            while let Some(item) = writer_outbound.pop_next() {
                let res = match item {
                    HostOutboundItem::Control(msg) => writer_clone.send_control(&msg),
                    HostOutboundItem::Media(frame) => writer_clone.send_media_frame(&frame),
                };
                if let Err(err) = res {
                    let _ = reader_tx.send(HostReaderEvent::Disconnected(format!(
                        "Stream write closed: {err}"
                    )));
                    writer_outbound.close();
                    writer_clone.close();
                    break;
                }
            }
        })
        .ok();

    HostDirectHandle {
        writer,
        outbound,
        reader_rx,
        reader_handle,
        writer_handle,
    }
}

struct HostGamingState {
    enabled: bool,
    target_fps: u16,
    peer_max_refresh_hz: u16,
    peer_supports_hevc: bool,
    selected_codec: VideoCodec,
    peer_ip: Option<IpAddr>,
    udp_channel: Option<HostGamingUdpChannel>,
    pacer: HighResPacer,
    #[cfg(target_os = "windows")]
    gpu_capturer: Option<crate::gpu_win::ZeroCopyDxgiCapturer>,
    #[cfg(target_os = "windows")]
    gpu_encoder: Option<crate::gpu_win::MfHwEncoder>,
    #[cfg(target_os = "windows")]
    gpu_bitstream: Vec<u8>,
    #[cfg(target_os = "windows")]
    gpu_failed_notice: Option<String>,
}

impl HostGamingState {
    fn new(enabled: bool) -> Self {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        Self {
            enabled,
            target_fps: local_hz.clamp(60, 240),
            peer_max_refresh_hz: 240,
            peer_supports_hevc: false,
            selected_codec: VideoCodec::H264,
            peer_ip: None,
            udp_channel: None,
            pacer: HighResPacer::new(),
            #[cfg(target_os = "windows")]
            gpu_capturer: None,
            #[cfg(target_os = "windows")]
            gpu_encoder: None,
            #[cfg(target_os = "windows")]
            gpu_bitstream: Vec::with_capacity(512 * 1024),
            #[cfg(target_os = "windows")]
            gpu_failed_notice: None,
        }
    }

    fn effective_target_fps(&self) -> u16 {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        local_hz.min(self.peer_max_refresh_hz).clamp(60, 240)
    }

    fn preferred_hw_codec(&self, effective_caps: u32) -> VideoCodec {
        #[cfg(target_os = "windows")]
        {
            let hw = crate::gpu_win::probe_hw_video_capabilities();
            if self.peer_supports_hevc
                && (effective_caps & CAP_CODEC_HEVC) != 0
                && hw.hevc_hw_enc
            {
                return VideoCodec::Hevc;
            }
            VideoCodec::H264
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = effective_caps;
            VideoCodec::H264
        }
    }

    #[cfg(target_os = "windows")]
    fn drop_gpu_pipeline(&mut self) {
        self.gpu_encoder = None;
        self.gpu_capturer = None;
        self.gpu_failed_notice = None;
    }

    fn reset(&mut self) {
        if let Some(mut ch) = self.udp_channel.take() {
            ch.shutdown();
        }
        self.peer_ip = None;
        self.peer_max_refresh_hz = 240;
        self.peer_supports_hevc = false;
        self.selected_codec = VideoCodec::H264;
        #[cfg(target_os = "windows")]
        self.drop_gpu_pipeline();
    }
}

fn local_display_capabilities_msg() -> ControlMessage {
    let (w, h, hz) = detect_local_display_capabilities();
    #[cfg(target_os = "windows")]
    let (supports_hevc, supports_hdr10) = {
        let caps = crate::gpu_win::probe_hw_video_capabilities();
        (caps.hevc_hw_dec, true)
    };
    #[cfg(not(target_os = "windows"))]
    let (supports_hevc, supports_hdr10) = (false, false);

    ControlMessage::DisplayCapabilities {
        max_width: w,
        max_height: h,
        max_refresh_hz: hz.clamp(30, 360),
        supports_hevc,
        supports_hdr10,
    }
}

fn gaming_input_to_fallback_control(pkt: &GamingInputPacket) -> Option<ControlMessage> {
    match *pkt {
        GamingInputPacket::MouseAbs {
            x_u16,
            y_u16,
            action,
            button,
            wheel_v,
            ..
        } => {
            let act = match action {
                1 => PointerAction::Down,
                2 => PointerAction::Up,
                3 => PointerAction::Scroll,
                _ => PointerAction::Move,
            };
            Some(ControlMessage::PointerEvent {
                action: act,
                x_norm: (x_u16 as f32 / 65535.0).clamp(0.0, 1.0),
                y_norm: (y_u16 as f32 / 65535.0).clamp(0.0, 1.0),
                button,
                delta_y: wheel_v as f32 / 120.0,
            })
        }
        GamingInputPacket::KeyScan {
            hid_usage,
            pressed,
            modifiers,
            ..
        } => {
            let vk = hid_usage_to_win_vk(hid_usage) as u32;
            (vk != 0).then_some(ControlMessage::KeyEvent {
                key_code: vk,
                pressed,
                modifiers,
            })
        }
        _ => None,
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
            drop(h);
            request_ui_repaint(&shared);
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

    let guard = Arc::new(Mutex::new(HostConsentGuard::new()));
    let _ = guard.lock().unwrap().arm_listening();
    let injector: Arc<Mutex<Option<Box<dyn InputInjector>>>> = Arc::new(Mutex::new(None));
    let keyframe_requested = Arc::new(AtomicBool::new(false));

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
    request_ui_repaint(&shared);

    let mut active_transport: Option<HostTransport> = None;
    let mut active_session_id = String::new();
    let mut active_sas_expected: Option<String> = None;
    let mut active_confirmed_sas = String::new();
    let mut active_transport_label = String::new();
    let mut active_remote_addr = String::new();
    let mut active_peer_platform: Option<Platform> = None;
    let mut effective_caps: u32 = 0;
    let mut gaming = HostGamingState::new(shared.gaming_mode.load(Ordering::Relaxed));

    let mut capturer: Option<Box<dyn ScreenCapturer>> = None;
    let mut encoder: Option<Box<dyn VideoEncoder>> = None;
    let mut frame_seq: u32 = 1;
    let mut last_sent_dims: Option<(u16, u16)> = None;
    let mut last_frame_hash: Option<u64> = None;
    let mut last_frame_sent = Instant::now() - HOST_STATIC_REFRESH_INTERVAL;
    let mut next_capture_at = Instant::now();
    let mut stat_window_start = Instant::now();
    let mut stat_frames: u32 = 0;
    let mut stat_bytes: usize = 0;
    let mut drop_window_start = Instant::now();
    let mut drop_window_count: u32 = 0;

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        // 1. Handle UI commands
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                HostCommand::Stop => {
                    gaming.reset();
                    send_host_disconnect(&mut active_transport, "host_stopped");
                    *injector.lock().unwrap() = None;
                    guard.lock().unwrap().disconnect("host_stopped");
                    *shared.host_beacon_port.lock().unwrap() = None;
                    update_lan_discovery_pause(&shared);
                    return;
                }
                HostCommand::SetGamingMode(enabled) => {
                    gaming.enabled = enabled;
                    gaming.target_fps = gaming.effective_target_fps();
                    if enabled {
                        set_gaming_thread_priority(false);
                    } else {
                        #[cfg(target_os = "windows")]
                        gaming.drop_gpu_pipeline();
                    }
                    if let Ok(mut h) = shared.host.lock() {
                        h.gaming_mode = enabled;
                        h.target_fps = if enabled { gaming.target_fps } else { 120 };
                        if !enabled {
                            h.hw_pipeline_label.clear();
                        }
                    }
                    keyframe_requested.store(true, Ordering::Release);
                    update_lan_discovery_pause(&shared);
                    request_ui_repaint(&shared);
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
                                            active_transport =
                                                Some(HostTransport::WebRtc(Box::new(rtc)));

                                            let mut h = shared.host.lock().unwrap();
                                            h.offline_answer_code = answer_code;
                                            h.status_text = format!(
                                                "Answer generated for {} — send Answer back and wait for peer",
                                                offer.device_name
                                            );
                                            drop(h);
                                            request_ui_repaint(&shared);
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
                } => {
                    let confirm_res = guard
                        .lock()
                        .unwrap()
                        .confirm_by_local_user(&session_id, &sas_code);
                    match confirm_res {
                        Ok(decision) => {
                            active_confirmed_sas = sas_code.clone();
                            let _ = send_host_control(&mut active_transport, &decision);
                            let _ = send_host_control(
                                &mut active_transport,
                                &local_display_capabilities_msg(),
                            );
                            gaming.enabled = shared.gaming_mode.load(Ordering::Relaxed);
                            gaming.target_fps = gaming.effective_target_fps();
                            if gaming.enabled {
                                set_gaming_thread_priority(false);
                            }
                            let cap: Box<dyn ScreenCapturer> = match create_native_capturer() {
                                Ok(c) => c,
                                Err(err) => {
                                    log_warn(
                                        "codec",
                                        format!(
                                            "Native capturer unavailable ({err}), using synthetic fallback"
                                        ),
                                    );
                                    Box::new(SyntheticCapturer::new(1280, 720))
                                }
                            };
                            let inj: Box<dyn InputInjector> = match create_native_injector() {
                                Ok(i) => i,
                                Err(err) => {
                                    log_warn(
                                        "host",
                                        format!(
                                            "Native input injector unavailable ({err}), using noop injector"
                                        ),
                                    );
                                    Box::new(NoopInputInjector)
                                }
                            };
                            // 1280px long-edge for Android peers (mobile decode efficiency), 1600px for Desktop-to-Desktop.
                            let max_long_edge = if active_peer_platform == Some(Platform::Android) {
                                1280
                            } else {
                                1600
                            };
                            let enc = match create_preferred_encoder(prefer_h264, max_long_edge, 75)
                            {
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
                                    "Host pipeline initialized: capture='{}', codec='{}', max_long_edge={}, caps=0x{:X}, transport='{}'",
                                    cap_name, codec_name, max_long_edge, effective_caps, active_transport_label
                                ),
                            );
                            capturer = Some(cap);
                            *injector.lock().unwrap() = Some(inj);
                            encoder = enc;
                            frame_seq = 1;
                            last_sent_dims = None;
                            last_frame_hash = None;
                            keyframe_requested.store(true, Ordering::Release);
                            next_capture_at = Instant::now();
                            stat_window_start = Instant::now();
                            stat_frames = 0;
                            stat_bytes = 0;
                            drop_window_start = Instant::now();
                            drop_window_count = 0;

                            let mut h = shared.host.lock().unwrap();
                            if let Some(req) = h.pending_approval.take() {
                                h.active_peer_name = Some(req.controller_name.clone());
                                h.active_peer_platform = Some(req.controller_platform);
                                h.active_sas_code = Some(req.sas_code.clone());
                                h.status_text = format!(
                                    "Sharing screen with {} (SAS {})",
                                    req.controller_name, req.sas_code
                                );
                            }
                            h.phase = HostPhase::Sharing;
                            h.transport_label = active_transport_label.clone();
                            h.capture_backend = cap_name;
                            h.codec_label = codec_name;
                            h.gaming_mode = gaming.enabled;
                            h.target_fps = if gaming.enabled { gaming.target_fps } else { 120 };
                            drop(h);
                            update_lan_discovery_pause(&shared);
                            request_ui_repaint(&shared);
                        }
                        Err(e) => {
                            log_error("host", format!("Host confirmation failed: {e}"));
                            shared.host.lock().unwrap().status_text =
                                format!("Confirmation error: {e}");
                        }
                    }
                }
                HostCommand::Reject { reason } => {
                    let decision = guard.lock().unwrap().reject_by_local_user(&reason);
                    let _ = send_host_control(&mut active_transport, &decision);
                    send_host_disconnect(&mut active_transport, &reason);
                    reset_host_to_listening(
                        &shared,
                        &guard,
                        &injector,
                        &mut active_transport,
                        &mut gaming,
                        &mut capturer,
                        &mut encoder,
                        &mut active_peer_platform,
                        &mut effective_caps,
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
                let (rtc, answer_sdp) =
                    W2wRtcSession::new_answerer(rtc_bind, Vec::new(), &offer.sdp_or_offer)?;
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
                        active_sas_expected =
                            Some(compute_sas_code(&offer.sas_nonce, &host_nonce));
                        active_transport_label = if peer_addr.is_ipv6() {
                            "WebRTC IPv6 (DTLS-SRTP)".into()
                        } else {
                            "WebRTC (DTLS-SRTP)".into()
                        };
                        active_remote_addr = peer_addr.to_string();
                        gaming.peer_ip = Some(peer_addr.ip());
                        active_transport = Some(HostTransport::WebRtc(Box::new(session)));
                        shared.host.lock().unwrap().status_text = format!(
                            "Establishing encrypted WebRTC channel with {}…",
                            offer.device_name
                        );
                        request_ui_repaint(&shared);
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
                        gaming.peer_ip = Some(peer_addr.ip());
                        let direct_handle = spawn_host_direct_threads(
                            writer,
                            reader,
                            Arc::clone(&guard),
                            Arc::clone(&injector),
                            Arc::clone(&keyframe_requested),
                        );
                        active_transport = Some(HostTransport::Direct(direct_handle));
                        shared.host.lock().unwrap().status_text =
                            format!("Incoming direct stream from {peer_addr}…");
                        request_ui_repaint(&shared);
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    log_warn(
                        "host",
                        format!("Incoming host connection rejected/failed: {e}"),
                    );
                }
            }
        }

        // 3. Poll transport events (DirectStream reader events OR WebRTC poll)
        let mut peer_disconnected: Option<String> = None;
        let mut pending_auth_requests: Vec<(String, Platform, String, u32)> = Vec::new();
        let mut pending_gaming_offers: Vec<(u16, String, VideoCodec, u16, u32, bool)> = Vec::new();
        let mut webrtc_controls: Vec<ControlMessage> = Vec::new();

        if let Some(transport) = active_transport.as_mut() {
            match transport {
                HostTransport::Direct(direct) => {
                    while let Ok(ev) = direct.reader_rx.try_recv() {
                        match ev {
                            HostReaderEvent::AuthRequest {
                                controller_name,
                                controller_platform,
                                sas_code,
                                caps,
                            } => {
                                pending_auth_requests.push((
                                    controller_name,
                                    controller_platform,
                                    sas_code,
                                    caps,
                                ));
                            }
                            HostReaderEvent::DisplayCapabilities {
                                max_width,
                                max_height,
                                max_refresh_hz,
                                supports_hevc,
                                supports_hdr10,
                            } => {
                                gaming.peer_max_refresh_hz = max_refresh_hz.clamp(30, 360);
                                gaming.peer_supports_hevc = supports_hevc;
                                gaming.target_fps = gaming.effective_target_fps();
                                gaming.selected_codec = gaming.preferred_hw_codec(effective_caps);
                                log_info(
                                    "gaming",
                                    format!(
                                        "Received peer DisplayCapabilities ({max_width}x{max_height}@{max_refresh_hz}Hz, hevc={supports_hevc}, hdr10={supports_hdr10}) -> target_fps={}, codec={:?}",
                                        gaming.target_fps, gaming.selected_codec
                                    ),
                                );
                            }
                            HostReaderEvent::GamingChannelOffer {
                                udp_port,
                                pubkey_sec1_b64,
                                preferred_codec,
                                target_fps,
                                target_bitrate_kbps,
                                gaming_mode,
                            } => {
                                pending_gaming_offers.push((
                                    udp_port,
                                    pubkey_sec1_b64,
                                    preferred_codec,
                                    target_fps,
                                    target_bitrate_kbps,
                                    gaming_mode,
                                ));
                            }
                            HostReaderEvent::GamingModeConfig {
                                enabled,
                                target_fps,
                                target_bitrate_kbps,
                                preferred_codec,
                            } => {
                                gaming.enabled = enabled;
                                shared.gaming_mode.store(enabled, Ordering::Relaxed);
                                gaming.peer_max_refresh_hz = target_fps.clamp(30, 240);
                                gaming.target_fps = gaming.effective_target_fps();
                                if preferred_codec == VideoCodec::Hevc {
                                    gaming.peer_supports_hevc = true;
                                }
                                gaming.selected_codec = gaming.preferred_hw_codec(effective_caps);
                                if enabled {
                                    set_gaming_thread_priority(false);
                                    #[cfg(target_os = "windows")]
                                    if let Some(mf_enc) = gaming.gpu_encoder.as_mut() {
                                        mf_enc.set_bitrate_live(
                                            target_bitrate_kbps.clamp(4_000, 80_000) * 1000,
                                        );
                                    }
                                } else {
                                    #[cfg(target_os = "windows")]
                                    gaming.drop_gpu_pipeline();
                                }
                                log_info(
                                    "gaming",
                                    format!(
                                        "Peer updated GamingModeConfig (enabled={enabled}, fps={}, target={}kbps, codec={:?})",
                                        gaming.target_fps, target_bitrate_kbps, gaming.selected_codec
                                    ),
                                );
                                if let Ok(mut h) = shared.host.lock() {
                                    h.gaming_mode = enabled;
                                    h.target_fps = if enabled { gaming.target_fps } else { 120 };
                                }
                                keyframe_requested.store(true, Ordering::Release);
                                update_lan_discovery_pause(&shared);
                                request_ui_repaint(&shared);
                            }
                            HostReaderEvent::Disconnected(reason) => {
                                peer_disconnected = Some(reason);
                            }
                        }
                    }
                }
                HostTransport::WebRtc(rtc) => match rtc.poll() {
                    Ok(events) => {
                        for ev in events {
                            match ev {
                                RtcSessionEvent::ControlMessage(msg) => {
                                    webrtc_controls.push(msg);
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
            }
        }

        // Handle WebRTC control messages immediately
        for msg in webrtc_controls {
            match msg {
                ControlMessage::AuthRequest {
                    controller_name,
                    controller_platform,
                    sas_code,
                    caps,
                } => {
                    pending_auth_requests.push((
                        controller_name,
                        controller_platform,
                        sas_code,
                        caps,
                    ));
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
                ControlMessage::RequestKeyframe => {
                    keyframe_requested.store(true, Ordering::Release);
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
                    let ok = guard
                        .lock()
                        .unwrap()
                        .authorize_input_event(&ControlMessage::PointerEvent {
                            action,
                            x_norm,
                            y_norm,
                            button,
                            delta_y,
                        })
                        .is_ok();
                    if ok {
                        if let Some(inj) = injector.lock().unwrap().as_mut() {
                            let _ = inj.inject_pointer(action, x_norm, y_norm, button, delta_y);
                        }
                    }
                }
                ControlMessage::KeyEvent {
                    key_code,
                    pressed,
                    modifiers,
                } => {
                    let ok = guard
                        .lock()
                        .unwrap()
                        .authorize_input_event(&ControlMessage::KeyEvent {
                            key_code,
                            pressed,
                            modifiers,
                        })
                        .is_ok();
                    if ok {
                        if let Some(inj) = injector.lock().unwrap().as_mut() {
                            let _ = inj.inject_key(key_code, pressed, modifiers);
                        }
                    }
                }
                ControlMessage::AndroidNavAction { action } => {
                    let ok = guard
                        .lock()
                        .unwrap()
                        .authorize_input_event(&ControlMessage::AndroidNavAction { action })
                        .is_ok();
                    if ok {
                        if let Some(inj) = injector.lock().unwrap().as_mut() {
                            let _ = inj.inject_android_nav(action);
                        }
                    }
                }
                ControlMessage::DisplayCapabilities {
                    max_refresh_hz,
                    supports_hevc,
                    ..
                } => {
                    gaming.peer_max_refresh_hz = max_refresh_hz.clamp(30, 360);
                    gaming.peer_supports_hevc = supports_hevc;
                    gaming.target_fps = gaming.effective_target_fps();
                    gaming.selected_codec = gaming.preferred_hw_codec(effective_caps);
                }
                ControlMessage::GamingChannelOffer {
                    udp_port,
                    pubkey_sec1_b64,
                    preferred_codec,
                    target_fps,
                    target_bitrate_kbps,
                    gaming_mode,
                } => {
                    pending_gaming_offers.push((
                        udp_port,
                        pubkey_sec1_b64,
                        preferred_codec,
                        target_fps,
                        target_bitrate_kbps,
                        gaming_mode,
                    ));
                }
                ControlMessage::GamingModeConfig {
                    enabled,
                    target_fps,
                    preferred_codec,
                    ..
                } => {
                    gaming.enabled = enabled;
                    shared.gaming_mode.store(enabled, Ordering::Relaxed);
                    gaming.peer_max_refresh_hz = target_fps.clamp(30, 240);
                    gaming.target_fps = gaming.effective_target_fps();
                    if preferred_codec == VideoCodec::Hevc {
                        gaming.peer_supports_hevc = true;
                    }
                    gaming.selected_codec = gaming.preferred_hw_codec(effective_caps);
                    if !enabled {
                        #[cfg(target_os = "windows")]
                        gaming.drop_gpu_pipeline();
                    }
                    if let Ok(mut h) = shared.host.lock() {
                        h.gaming_mode = enabled;
                        h.target_fps = if enabled { gaming.target_fps } else { 120 };
                    }
                    keyframe_requested.store(true, Ordering::Release);
                    update_lan_discovery_pause(&shared);
                    request_ui_repaint(&shared);
                }
                _ => {}
            }
        }

        // Process any incoming AuthRequest through HostConsentGuard (mandatory physical confirmation!)
        for (controller_name, controller_platform, sas_code, peer_caps) in pending_auth_requests {
            let effective_sas = active_sas_expected.clone().unwrap_or(sas_code);
            if active_session_id.is_empty() {
                active_session_id = format!("sess-{}", random_hex(4));
            }
            active_peer_platform = Some(controller_platform);
            effective_caps = LOCAL_CAPABILITIES & peer_caps;

            let req_res = guard.lock().unwrap().submit_remote_request(
                &active_session_id,
                &controller_name,
                controller_platform,
                &effective_sas,
            );
            match req_res {
                Ok(req) => {
                    log_info(
                        "host",
                        format!(
                            "Incoming AuthRequest from '{}' ({}) via {} [{}] — SAS {} (peer_caps=0x{:X}, eff=0x{:X})",
                            req.controller_name,
                            req.controller_platform,
                            active_transport_label,
                            active_remote_addr,
                            req.sas_code,
                            peer_caps,
                            effective_caps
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
                    drop(h);
                    request_ui_repaint(&shared);
                }
                Err(e) => {
                    log_warn("host", format!("Rejected AuthRequest by consent guard: {e}"));
                    let _ = send_host_control(
                        &mut active_transport,
                        &ControlMessage::AuthDecision {
                            accepted: false,
                            reason: Some(e.to_string()),
                            caps: LOCAL_CAPABILITIES,
                        },
                    );
                }
            }
        }

        // Negotiate GamingChannelOffer ONLY after local HostConsentGuard approval!
        for (
            peer_udp_port,
            peer_pub_b64,
            preferred_codec,
            req_fps,
            req_bitrate_kbps,
            offer_gaming_mode,
        ) in pending_gaming_offers
        {
            if !guard.lock().unwrap().can_send_media() || (effective_caps & CAP_UDP_MEDIA) == 0 {
                continue;
            }
            let Some(peer_ip) = gaming.peer_ip else {
                let _ = send_host_control(
                    &mut active_transport,
                    &ControlMessage::GamingChannelAccept {
                        udp_port: 0,
                        pubkey_sec1_b64: String::new(),
                        selected_codec: VideoCodec::H264,
                        accepted_fps: 60,
                        accepted: false,
                    },
                );
                continue;
            };
            if offer_gaming_mode {
                gaming.enabled = true;
                shared.gaming_mode.store(true, Ordering::Relaxed);
                update_lan_discovery_pause(&shared);
            }
            gaming.peer_max_refresh_hz = req_fps.clamp(30, 240);
            if preferred_codec == VideoCodec::Hevc {
                gaming.peer_supports_hevc = true;
            }
            let selected_codec = gaming.preferred_hw_codec(effective_caps);
            let accepted_fps = gaming.effective_target_fps();
            gaming.selected_codec = selected_codec;
            gaming.target_fps = accepted_fps;

            let bind_addr: SocketAddr = if peer_ip.is_ipv6() {
                "[::]:0".parse().unwrap()
            } else {
                "0.0.0.0:0".parse().unwrap()
            };
            let host_kp = GamingKeypair::generate();
            match (
                GamingUdpSocket::bind(bind_addr),
                host_kp.diffie_hellman_b64(&peer_pub_b64),
            ) {
                (Ok(udp_sock), Ok((shared_secret, peer_pub_sec1))) => {
                    let local_udp_port = udp_sock.local_addr().map(|a| a.port()).unwrap_or(0);
                    let keys = derive_gaming_keys(
                        &shared_secret,
                        &active_confirmed_sas,
                        &host_kp.public_key_sec1(),
                        &peer_pub_sec1,
                    );
                    let (mut host_tx, mut host_rx) = keys.host_ciphers();
                    let _ = send_host_control(
                        &mut active_transport,
                        &ControlMessage::GamingChannelAccept {
                            udp_port: local_udp_port,
                            pubkey_sec1_b64: host_kp.public_key_sec1_b64(),
                            selected_codec,
                            accepted_fps,
                            accepted: true,
                        },
                    );
                    let peer_udp_addr = SocketAddr::new(peer_ip, peer_udp_port);
                    match probe_udp_peer(
                        udp_sock.inner(),
                        peer_udp_addr,
                        &mut host_tx,
                        &mut host_rx,
                        250,
                    ) {
                        Ok(rtt_us) => {
                            let auth_flag = guard.lock().unwrap().authorized_flag();
                            match HostGamingUdpChannel::start(
                                udp_sock,
                                peer_udp_addr,
                                host_tx,
                                host_rx,
                                req_bitrate_kbps.clamp(4_000, 80_000),
                                auth_flag,
                                Arc::clone(&injector),
                                Arc::clone(&keyframe_requested),
                            ) {
                                Ok(chan) => {
                                    gaming.udp_channel = Some(chan);
                                    keyframe_requested.store(true, Ordering::Release);
                                    let mut h = shared.host.lock().unwrap();
                                    h.udp_active = true;
                                    h.gaming_mode = gaming.enabled;
                                    h.target_fps = accepted_fps;
                                    h.transport_label = format!(
                                        "{} + W2U UDP ({:.1}ms)",
                                        active_transport_label,
                                        rtt_us as f32 / 1000.0
                                    );
                                    drop(h);
                                    request_ui_repaint(&shared);
                                    log_info(
                                        "gaming_udp",
                                        format!(
                                            "Host Gaming UDP channel established with {peer_udp_addr} (rtt={rtt_us}us, codec={selected_codec:?}, fps={accepted_fps})"
                                        ),
                                    );
                                }
                                Err(e) => {
                                    log_warn("gaming_udp", format!("Host UDP channel start failed: {e}"));
                                }
                            }
                        }
                        Err(e) => {
                            log_warn(
                                "gaming_udp",
                                format!("Host UDP probe to {peer_udp_addr} failed ({e}); keeping TCP DirectStream"),
                            );
                        }
                    }
                }
                (Err(e), _) | (_, Err(e)) => {
                    log_warn("gaming_udp", format!("Host Gaming UDP setup failed: {e}"));
                    let _ = send_host_control(
                        &mut active_transport,
                        &ControlMessage::GamingChannelAccept {
                            udp_port: 0,
                            pubkey_sec1_b64: String::new(),
                            selected_codec: VideoCodec::H264,
                            accepted_fps: 60,
                            accepted: false,
                        },
                    );
                }
            }
        }

        if let Some(reason) = peer_disconnected {
            log_info(
                "host",
                format!("Peer disconnected; returning to listening: {reason}"),
            );
            reset_host_to_listening(
                &shared,
                &guard,
                &injector,
                &mut active_transport,
                &mut gaming,
                &mut capturer,
                &mut encoder,
                &mut active_peer_platform,
                &mut effective_caps,
                listen_port,
                &reason,
            );
            continue;
        }

        // 4. Capture, encode, and stream ONLY when HostConsentGuard permits!
        let can_send_media = guard.lock().unwrap().can_send_media();
        let target_interval = if gaming.enabled {
            Duration::from_micros((1_000_000u64 / (gaming.target_fps.clamp(60, 240) as u64)).max(4_000))
        } else {
            HOST_CAPTURE_INTERVAL
        };

        if can_send_media && Instant::now() >= next_capture_at {
            next_capture_at = Instant::now() + target_interval;

            #[allow(unused_mut)]
            let mut handled_win_gpu_gaming = false;

            #[cfg(target_os = "windows")]
            if gaming.enabled {
                handled_win_gpu_gaming = true;
                // Windows Zero-Copy Gaming Mode: DXGI DuplicateOutput1 -> VideoProcessorBlt NV12 -> HW MF Async MFT.
                // NEVER silently fall back to GDI in Gaming Mode!
                if gaming.gpu_capturer.is_none() && gaming.gpu_failed_notice.is_none() {
                    match crate::gpu_win::ZeroCopyDxgiCapturer::new(1920, 1080) {
                        Ok(zc) => {
                            gaming.gpu_capturer = Some(zc);
                            let mut h = shared.host.lock().unwrap();
                            h.capture_backend = "win32-dxgi-nv12-0copy".into();
                            h.hw_pipeline_label = "DXGI+MF HW".into();
                        }
                        Err(err) => {
                            let msg = format!(
                                "Gaming Mode requires DXGI Zero-Copy GPU capture (GDI fallback disabled): {err}"
                            );
                            log_error("gpu_win", &msg);
                            gaming.gpu_failed_notice = Some(msg.clone());
                            shared.host.lock().unwrap().status_text = msg;
                            request_ui_repaint(&shared);
                        }
                    }
                }

                let desired_codec = gaming.preferred_hw_codec(effective_caps);
                let acquired = if let Some(zc) = gaming.gpu_capturer.as_mut() {
                    let force_kf =
                        frame_seq == 1 || keyframe_requested.swap(false, Ordering::AcqRel);
                    let periodic_refresh =
                        last_frame_sent.elapsed() >= HOST_STATIC_REFRESH_INTERVAL;
                    let timeout_ms = (target_interval.as_millis() as u32).clamp(1, 4);

                    let maybe_nv12 = match zc.acquire_nv12_frame(timeout_ms) {
                        Ok(Some(f)) => Some(f),
                        Ok(None) => {
                            if force_kf || periodic_refresh {
                                zc.last_nv12_frame()
                            } else {
                                None
                            }
                        }
                        Err(err) => {
                            log_warn("gpu_win", format!("Zero-copy DXGI acquire error: {err}"));
                            None
                        }
                    };
                    maybe_nv12.map(|nv12| (nv12, force_kf, zc.device().clone()))
                } else {
                    None
                };

                if let Some((nv12, force_kf, d3d_device)) = acquired {
                    let need_new_enc = match gaming.gpu_encoder.as_ref() {
                        None => true,
                        Some(e) => {
                            e.dimensions() != (nv12.width, nv12.height)
                                || e.codec() != desired_codec
                        }
                    };
                    if need_new_enc {
                        let init_bps = gaming
                            .udp_channel
                            .as_ref()
                            .map(|ch| ch.telemetry().target_bitrate_kbps * 1000)
                            .unwrap_or(25_000_000);
                        match crate::gpu_win::MfHwEncoder::new(
                            &d3d_device,
                            crate::gpu_win::MfEncoderConfig {
                                codec: desired_codec,
                                width: nv12.width,
                                height: nv12.height,
                                fps: gaming.target_fps as u32,
                                bitrate_bps: init_bps,
                            },
                        ) {
                            Ok(enc_hw) => {
                                let pipe = format!("DXGI+{}", enc_hw.mft_name());
                                let clabel = codec_display_name(enc_hw.codec()).to_string();
                                gaming.gpu_encoder = Some(enc_hw);
                                let mut h = shared.host.lock().unwrap();
                                h.codec_label = clabel;
                                h.hw_pipeline_label = pipe;
                            }
                            Err(err) => {
                                log_error(
                                    "gpu_win",
                                    format!("MfHwEncoder init failed ({desired_codec:?}): {err}"),
                                );
                                gaming.gpu_failed_notice = Some(err);
                            }
                        }
                    }

                    if let Some(mf_enc) = gaming.gpu_encoder.as_mut() {
                        if let Some(ch) = gaming.udp_channel.as_ref() {
                            let tel = ch.telemetry();
                            mf_enc.set_bitrate_live(tel.target_bitrate_kbps * 1000);
                        }

                        if let Ok(is_kf) = mf_enc.encode_vram_nv12(
                            &nv12.texture,
                            force_kf,
                            &mut gaming.gpu_bitstream,
                            ) {
                                if !gaming.gpu_bitstream.is_empty() {
                                    let dims = (nv12.width as u16, nv12.height as u16);
                                    if last_sent_dims != Some(dims) {
                                        last_sent_dims = Some(dims);
                                        if (effective_caps & CAP_DISPLAY_INFO) != 0 {
                                            if let Some(transport) = active_transport.as_mut() {
                                                let info = ControlMessage::DisplayInfo {
                                                    width: dims.0,
                                                    height: dims.1,
                                                    rotation_deg: 0,
                                                    content_left: 0.0,
                                                    content_top: 0.0,
                                                    content_right: 1.0,
                                                    content_bottom: 1.0,
                                                };
                                                let _ = send_host_control_ref(transport, &info);
                                            }
                                        }
                                    }

                                    let enc_codec = mf_enc.codec();
                                    let frame_bytes = gaming.gpu_bitstream.len();
                                    let flags = FRAME_FLAG_GAMING_MODE
                                        | if is_kf { FRAME_FLAG_KEYFRAME } else { 0 };
                                    let send_res: Result<(), String> =
                                        if let Some(udp_ch) = gaming.udp_channel.as_mut() {
                                            if guard.lock().unwrap().authorize_media_send().is_ok()
                                            {
                                                udp_ch.send_encoded_frame(
                                                    frame_seq,
                                                    enc_codec.as_u8(),
                                                    flags,
                                                    dims.0,
                                                    dims.1,
                                                    now_unix_us(),
                                                    &gaming.gpu_bitstream,
                                                )
                                            } else {
                                                Err("consent revoked".into())
                                            }
                                        } else if let Some(transport) = active_transport.as_mut() {
                                            let header = MediaFrameHeader {
                                                codec: enc_codec,
                                                flags,
                                                width: dims.0,
                                                height: dims.1,
                                                seq: frame_seq,
                                                timestamp_ms: now_unix_ms(),
                                                payload_len: frame_bytes as u32,
                                            };
                                            let mf = MediaFrame {
                                                header,
                                                payload: gaming.gpu_bitstream.clone(),
                                            };
                                            match transport {
                                                HostTransport::WebRtc(rtc) => {
                                                    let g = guard.lock().unwrap();
                                                    rtc.send_media_frame_guarded(&mf, &g)
                                                        .map_err(|e| e.to_string())
                                                }
                                                HostTransport::Direct(direct) => {
                                                    match guard.lock().unwrap().authorize_media_send()
                                                    {
                                                        Ok(()) => {
                                                            direct
                                                                .outbound
                                                                .push_media(mf, &keyframe_requested);
                                                            Ok(())
                                                        }
                                                        Err(e) => Err(e.to_string()),
                                                    }
                                                }
                                            }
                                        } else {
                                            Err("no active transport".into())
                                        };

                                    if send_res.is_ok() {
                                        last_frame_sent = Instant::now();
                                        frame_seq = frame_seq.wrapping_add(1);
                                        stat_frames += 1;
                                        stat_bytes += frame_bytes;
                                        let elapsed = stat_window_start.elapsed().as_secs_f32();
                                        if elapsed >= 0.8 {
                                            let fps = stat_frames as f32 / elapsed;
                                            let kbps =
                                                (stat_bytes as f32 * 8.0 / 1000.0) / elapsed;
                                            let loss_pm = gaming
                                                .udp_channel
                                                .as_ref()
                                                .map(|c| c.telemetry().loss_permille)
                                                .unwrap_or(0);
                                            let mut h = shared.host.lock().unwrap();
                                            h.fps = fps;
                                            h.bitrate_kbps = kbps;
                                            h.loss_permille = loss_pm;
                                            h.resolution = (dims.0 as u32, dims.1 as u32);
                                            stat_frames = 0;
                                            stat_bytes = 0;
                                            stat_window_start = Instant::now();
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

            if !handled_win_gpu_gaming {
            // Check sustained media queue drops for graceful bitrate step-down.
            if let Some(HostTransport::Direct(direct)) = active_transport.as_ref() {
                drop_window_count = drop_window_count.saturating_add(direct.outbound.take_dropped_count());
                if drop_window_start.elapsed() >= Duration::from_secs(2) {
                    if drop_window_count >= 8 {
                        if let Some(enc) = encoder.as_mut() {
                            let cur = enc.current_bitrate_bps();
                            if cur > MIN_H264_BITRATE_BPS {
                                let next_bps = ((cur as u64 * 3) / 4).max(MIN_H264_BITRATE_BPS as u64) as u32;
                                log_warn(
                                    "codec",
                                    format!(
                                        "Sustained media backpressure ({drop_window_count} drops/2s); stepping bitrate {cur} -> {next_bps} bps"
                                    ),
                                );
                                enc.set_bitrate(next_bps);
                                keyframe_requested.store(true, Ordering::Release);
                            }
                        }
                    }
                    drop_window_count = 0;
                    drop_window_start = Instant::now();
                }
            }

            if let (Some(cap), Some(enc), Some(transport)) =
                (capturer.as_mut(), encoder.as_mut(), active_transport.as_mut())
            {
                let force_kf = frame_seq == 1 || keyframe_requested.swap(false, Ordering::AcqRel);
                let periodic_refresh = last_frame_sent.elapsed() >= HOST_STATIC_REFRESH_INTERVAL;

                let maybe_screen = match cap.capture_frame_if_changed() {
                    Ok(CaptureOutcome::Frame(f)) => Some(f),
                    Ok(CaptureOutcome::Unchanged) => {
                        if force_kf || periodic_refresh {
                            cap.capture_frame().ok()
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                };

                if let Some(screen) = maybe_screen {
                    // Refresh capture backend label if DXGI fell back to FastGDI dynamically.
                    let cur_backend = cap.backend_name();
                    {
                        let mut h = shared.host.lock().unwrap();
                        if h.capture_backend != cur_backend {
                            h.capture_backend = cur_backend.to_string();
                        }
                    }

                    let hash = fast_frame_hash(screen.width, screen.height, &screen.rgba);
                    let changed = last_frame_hash != Some(hash);

                    if changed || force_kf || periodic_refresh {
                        if let Ok(pkt) = enc.encode(&screen, force_kf) {
                            // Notify peer of resolution changes when CAP_DISPLAY_INFO is negotiated.
                            let dims = (pkt.width, pkt.height);
                            if last_sent_dims != Some(dims) {
                                last_sent_dims = Some(dims);
                                if (effective_caps & CAP_DISPLAY_INFO) != 0 {
                                    let info = ControlMessage::DisplayInfo {
                                        width: pkt.width,
                                        height: pkt.height,
                                        rotation_deg: 0,
                                        content_left: 0.0,
                                        content_top: 0.0,
                                        content_right: 1.0,
                                        content_bottom: 1.0,
                                    };
                                    let _ = send_host_control_ref(transport, &info);
                                }
                            }

                            if let Ok(mut media_frame) = MediaFrame::new(
                                pkt.codec,
                                pkt.keyframe,
                                pkt.width,
                                pkt.height,
                                frame_seq,
                                now_unix_ms(),
                                pkt.data,
                            ) {
                                if gaming.enabled {
                                    media_frame.header.flags |= FRAME_FLAG_GAMING_MODE;
                                }
                                let frame_bytes = media_frame.payload.len();
                                let send_res = if let Some(udp_ch) = gaming.udp_channel.as_mut() {
                                    match guard.lock().unwrap().authorize_media_send() {
                                        Ok(()) => udp_ch.send_encoded_frame(
                                            frame_seq,
                                            media_frame.header.codec.as_u8(),
                                            media_frame.header.flags,
                                            media_frame.header.width,
                                            media_frame.header.height,
                                            now_unix_us(),
                                            &media_frame.payload,
                                        ),
                                        Err(e) => Err(e.to_string()),
                                    }
                                } else {
                                    match transport {
                                        HostTransport::WebRtc(rtc) => {
                                            let g = guard.lock().unwrap();
                                            rtc.send_media_frame_guarded(&media_frame, &g)
                                                .map_err(|e| e.to_string())
                                        }
                                        HostTransport::Direct(direct) => {
                                            let auth = guard.lock().unwrap().authorize_media_send();
                                            match auth {
                                                Ok(()) => {
                                                    direct.outbound.push_media(
                                                        media_frame,
                                                        &keyframe_requested,
                                                    );
                                                    Ok(())
                                                }
                                                Err(e) => Err(e.to_string()),
                                            }
                                        }
                                    }
                                };

                                if send_res.is_ok() {
                                    last_frame_hash = Some(hash);
                                    last_frame_sent = Instant::now();
                                    frame_seq = frame_seq.wrapping_add(1);
                                    stat_frames += 1;
                                    stat_bytes += frame_bytes;
                                    let elapsed = stat_window_start.elapsed().as_secs_f32();
                                    if elapsed >= 1.0 {
                                        let fps = stat_frames as f32 / elapsed;
                                        let kbps = (stat_bytes as f32 * 8.0 / 1000.0) / elapsed;
                                        let loss_pm = gaming
                                            .udp_channel
                                            .as_ref()
                                            .map(|c| c.telemetry().loss_permille)
                                            .unwrap_or(0);
                                        let mut h = shared.host.lock().unwrap();
                                        h.fps = fps;
                                        h.bitrate_kbps = kbps;
                                        h.loss_permille = loss_pm;
                                        h.resolution = (pkt.width as u32, pkt.height as u32);
                                        stat_frames = 0;
                                        stat_bytes = 0;
                                        stat_window_start = Instant::now();
                                    }
                                } else if let Err(err) = send_res {
                                    reset_host_to_listening(
                                        &shared,
                                        &guard,
                                        &injector,
                                        &mut active_transport,
                                        &mut gaming,
                                        &mut capturer,
                                        &mut encoder,
                                        &mut active_peer_platform,
                                        &mut effective_caps,
                                        listen_port,
                                        &format!("Stream stopped: {err}"),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            }
        }

        // High-resolution pacing in Gaming Mode (no timeBeginPeriod!), tight sleep in Standard Mode.
        if can_send_media {
            let now = Instant::now();
            if next_capture_at > now {
                if gaming.enabled {
                    let wait_us = (next_capture_at - now).as_micros().min(2_000) as u64;
                    gaming.pacer.sleep_us(wait_us);
                } else {
                    let wait = (next_capture_at - now).min(Duration::from_millis(2));
                    thread::sleep(wait);
                }
            }
        } else if active_transport.is_some() {
            thread::sleep(Duration::from_millis(4));
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }

    gaming.reset();
    send_host_disconnect(&mut active_transport, "shutdown");
    *injector.lock().unwrap() = None;
    *shared.host_beacon_port.lock().unwrap() = None;
    update_lan_discovery_pause(&shared);
}

#[allow(clippy::too_many_arguments)]
fn reset_host_to_listening(
    shared: &Arc<SharedState>,
    guard: &Arc<Mutex<HostConsentGuard>>,
    injector: &Arc<Mutex<Option<Box<dyn InputInjector>>>>,
    active_transport: &mut Option<HostTransport>,
    gaming: &mut HostGamingState,
    capturer: &mut Option<Box<dyn ScreenCapturer>>,
    encoder: &mut Option<Box<dyn VideoEncoder>>,
    active_peer_platform: &mut Option<Platform>,
    effective_caps: &mut u32,
    listen_port: u16,
    status: &str,
) {
    gaming.reset();
    *injector.lock().unwrap() = None;
    if let Some(t) = active_transport.take() {
        match t {
            HostTransport::WebRtc(mut rtc) => rtc.disconnect(),
            HostTransport::Direct(direct) => direct.shutdown(None),
        }
    }
    *capturer = None;
    *encoder = None;
    *active_peer_platform = None;
    *effective_caps = 0;

    {
        let mut g = guard.lock().unwrap();
        g.disconnect(status);
        let _ = g.arm_listening();
    }

    let mut h = shared.host.lock().unwrap();
    h.phase = HostPhase::Listening { port: listen_port };
    h.pending_approval = None;
    h.active_peer_name = None;
    h.active_peer_platform = None;
    h.active_sas_code = None;
    h.fps = 0.0;
    h.bitrate_kbps = 0.0;
    h.loss_permille = 0;
    h.udp_active = false;
    h.hw_pipeline_label.clear();
    h.resolution = (0, 0);
    h.status_text = status.to_string();
    drop(h);
    update_lan_discovery_pause(shared);
    request_ui_repaint(shared);
}

fn send_host_control_ref(transport: &mut HostTransport, msg: &ControlMessage) -> Result<(), String> {
    match transport {
        HostTransport::WebRtc(rtc) => rtc.send_control(msg).map_err(|e| e.to_string()),
        HostTransport::Direct(direct) => {
            direct.outbound.push_control(msg.clone());
            Ok(())
        }
    }
}

fn send_host_control(
    transport: &mut Option<HostTransport>,
    msg: &ControlMessage,
) -> Result<(), String> {
    match transport {
        Some(t) => send_host_control_ref(t, msg),
        None => Err("no active host transport".into()),
    }
}

fn send_host_disconnect(transport: &mut Option<HostTransport>, reason: &str) {
    if let Some(t) = transport.take() {
        match t {
            HostTransport::WebRtc(mut rtc) => {
                let _ = rtc.send_control(&ControlMessage::Disconnect {
                    reason: reason.to_string(),
                });
                rtc.disconnect();
            }
            HostTransport::Direct(direct) => direct.shutdown(Some(reason)),
        }
    }
}

// =============================================================================
// Background Workers: Desktop Controller (2-Thread + TUN-Proof Liveness Probe)
// =============================================================================

/// Dial a single DirectStream candidate, send `AuthRequest { caps: LOCAL_CAPABILITIES }`, and wait
/// up to `probe_timeout` (2.8s) for the first valid `"WK"` / `"W2"` packet before switching to
/// pure blocking `read_timeout = None`.
pub(crate) fn probe_single_direct_candidate(
    target: SocketAddr,
    local_name: &str,
    local_platform: Platform,
    connect_timeout: Duration,
    probe_timeout: Duration,
) -> Result<ProbedDirectConnection, (String, bool)> {
    let (writer, mut reader) =
        connect_direct_stream(target, connect_timeout, Some(probe_timeout)).map_err(|e| {
            (format!("{target}: {e}"), false)
        })?;

    let sas = compute_sas_code(local_name, &random_hex(6));
    let auth_req = ControlMessage::AuthRequest {
        controller_name: local_name.to_string(),
        controller_platform: local_platform,
        sas_code: sas.clone(),
        caps: LOCAL_CAPABILITIES,
    };
    if let Err(e) = writer.send_control(&auth_req) {
        writer.close();
        return Err((format!("{target}: failed sending AuthRequest: {e}"), true));
    }

    let deadline = Instant::now() + probe_timeout;
    loop {
        match reader.read_packet() {
            Ok(Some(first_packet)) => {
                // Switch to pure blocking mode for the active session reader thread.
                if let Err(e) = reader.set_read_timeout(None) {
                    log_warn(
                        "connect",
                        format!("Failed clearing read timeout on {target}: {e}"),
                    );
                }
                log_info(
                    "connect",
                    format!("DirectStream candidate {target} passed liveness probe"),
                );
                return Ok(ProbedDirectConnection {
                    writer,
                    reader,
                    first_packet,
                    sas_code: sas,
                    target,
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
    request_ui_repaint(&shared);

    let mut last_err = String::from("no candidate target addresses");
    let mut saw_post_connect_eof = false;
    let mut established: Option<EstablishedController> = None;

    let try_direct_only = mode == TransportMode::DirectStream
        || (mode == TransportMode::Auto && remote_platform == Some(Platform::Android));

    if try_direct_only {
        match probe_direct_candidates(
            &targets,
            &local_name,
            local_platform,
            DIRECT_CONNECT_TIMEOUT,
            DIRECT_LIVENESS_PROBE_TIMEOUT,
        ) {
            Ok(probed) => {
                let label = if probed.target.is_ipv6() {
                    "IPv6 Direct Stream"
                } else {
                    "LAN/Overlay Direct Stream"
                };
                established = Some(EstablishedController::Direct {
                    probed,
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
        // Check if user cancelled while dialing.
        if let Ok(ControllerCommand::Disconnect { .. }) = rx.try_recv() {
            return;
        }

        // WebRTC (or Auto with automatic DirectStream fallback if remote speaks DirectStream)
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
                DIRECT_CONNECT_TIMEOUT,
                DIRECT_LIVENESS_PROBE_TIMEOUT,
            ) {
                Ok(probed) => {
                    let label = if target.is_ipv6() {
                        "IPv6 Direct Stream"
                    } else {
                        "LAN/Overlay Direct Stream"
                    };
                    established = Some(EstablishedController::Direct {
                        probed,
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
        request_ui_repaint(&shared);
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
                probed,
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

fn run_controller_offline_worker(shared: Arc<SharedState>, rx: Receiver<ControllerCommand>) {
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
    request_ui_repaint(&shared);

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
            | Ok(ControllerCommand::SetGamingMode(_)) => {}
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
        request_ui_repaint(&shared);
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

struct PendingCtrlGamingOffer {
    keypair: GamingKeypair,
    socket: GamingUdpSocket,
    peer_ip: IpAddr,
}

fn local_preferred_gaming_codec() -> VideoCodec {
    #[cfg(target_os = "windows")]
    {
        if crate::gpu_win::probe_hw_video_capabilities().hevc_hw_dec {
            return VideoCodec::Hevc;
        }
    }
    VideoCodec::H264
}

fn prepare_ctrl_gaming_offer(
    shared: &SharedState,
    peer_ip: IpAddr,
) -> Option<(PendingCtrlGamingOffer, ControlMessage)> {
    let bind_addr: SocketAddr = if peer_ip.is_ipv6() {
        "[::]:0".parse().unwrap()
    } else {
        "0.0.0.0:0".parse().unwrap()
    };
    let socket = GamingUdpSocket::bind(bind_addr).ok()?;
    let udp_port = socket.local_addr().ok()?.port();
    let keypair = GamingKeypair::generate();
    let (_w, _h, local_hz) = detect_local_display_capabilities();
    let offer_msg = ControlMessage::GamingChannelOffer {
        udp_port,
        pubkey_sec1_b64: keypair.public_key_sec1_b64(),
        preferred_codec: local_preferred_gaming_codec(),
        target_fps: local_hz.clamp(60, 240),
        target_bitrate_kbps: 30_000,
        gaming_mode: shared.gaming_mode.load(Ordering::Relaxed),
    };
    Some((
        PendingCtrlGamingOffer {
            keypair,
            socket,
            peer_ip,
        },
        offer_msg,
    ))
}

#[allow(clippy::too_many_arguments)]
fn complete_ctrl_gaming_accept(
    shared: &Arc<SharedState>,
    pending: PendingCtrlGamingOffer,
    sas_code: &str,
    host_udp_port: u16,
    host_pub_b64: &str,
    selected_codec: VideoCodec,
    accepted_fps: u16,
    last_rx_ms: Option<Arc<AtomicU64>>,
) -> Option<CtrlGamingUdpChannel> {
    let (shared_secret, host_pub_sec1) = pending.keypair.diffie_hellman_b64(host_pub_b64).ok()?;
    let keys = derive_gaming_keys(
        &shared_secret,
        sas_code,
        &host_pub_sec1,
        &pending.keypair.public_key_sec1(),
    );
    let (mut ctrl_tx, mut ctrl_rx) = keys.controller_ciphers();
    let host_udp_addr = SocketAddr::new(pending.peer_ip, host_udp_port);

    let rtt_us = match probe_udp_peer(
        pending.socket.inner(),
        host_udp_addr,
        &mut ctrl_tx,
        &mut ctrl_rx,
        250,
    ) {
        Ok(r) => r,
        Err(e) => {
            log_warn(
                "gaming_udp",
                format!(
                    "Controller UDP probe to {host_udp_addr} failed ({e}); keeping reliable TCP/WebRTC stream"
                ),
            );
            return None;
        }
    };

    let cb_shared = Arc::clone(shared);
    let mut decoder = AutoVideoDecoder::new();
    let mut frame_seq: u64 = 0;
    let mut fps_window_start = Instant::now();
    let mut fps_frames: u32 = 0;
    let mut byte_accum: usize = 0;

    let chan = CtrlGamingUdpChannel::start(
        pending.socket,
        host_udp_addr,
        ctrl_tx,
        ctrl_rx,
        rtt_us,
        move |meta, bytes| {
            if let Some(rx_ts) = last_rx_ms.as_ref() {
                rx_ts.store(now_unix_ms(), Ordering::Relaxed);
            }
            let Ok(codec) = VideoCodec::try_from(meta.codec) else {
                return;
            };
            let rot_deg = match (meta.flags & w2w_proto::FRAME_FLAG_ROTATION_MASK) >> 1 {
                1 => 90,
                2 => 180,
                3 => 270,
                _ => 0,
            };
            byte_accum += bytes.len();
            deliver_controller_encoded_frame(
                &cb_shared,
                &mut decoder,
                &mut frame_seq,
                &mut fps_frames,
                &mut fps_window_start,
                &mut byte_accum,
                codec,
                rot_deg,
                meta.width,
                meta.height,
                bytes,
            );
        },
    )
    .ok()?;

    *shared.ctrl_udp_input_tx.lock().unwrap() = Some(chan.input_tx());
    {
        let mut c = shared.controller.lock().unwrap();
        c.udp_active = true;
        c.rtt_ms = Some(((rtt_us + 500) / 1000) as u32);
        c.target_fps = accepted_fps;
        c.codec_label = codec_display_name(selected_codec).into();
        c.hw_pipeline_label = if cfg!(target_os = "windows") {
            "MF HW / D3D11".into()
        } else {
            "W2U UDP".into()
        };
    }
    update_lan_discovery_pause(shared);
    request_ui_repaint(shared);
    log_info(
        "gaming_udp",
        format!(
            "Controller Gaming UDP channel active with {host_udp_addr} (rtt={rtt_us}us, codec={selected_codec:?}, fps={accepted_fps})"
        ),
    );
    Some(chan)
}

#[allow(clippy::too_many_arguments)]
fn deliver_controller_encoded_frame(
    shared: &Arc<SharedState>,
    decoder: &mut AutoVideoDecoder,
    frame_seq: &mut u64,
    fps_frames: &mut u32,
    fps_window_start: &mut Instant,
    byte_accum: &mut usize,
    codec: VideoCodec,
    rot_deg: u16,
    width: u16,
    height: u16,
    payload: &[u8],
) {
    // Zero-copy fast path: when Windows D3D11 Flip-Model 240Hz viewer is active, feed Annex-B directly!
    #[cfg(target_os = "windows")]
    if shared.d3d11_viewer_active.load(Ordering::Acquire)
        && matches!(codec, VideoCodec::H264 | VideoCodec::Hevc)
    {
        if let Ok(guard) = shared.d3d11_viewer.lock() {
            if let Some(viewer) = guard.as_ref() {
                viewer.push_encoded_frame(crate::gpu_win::ViewerEncodedFrame {
                    codec,
                    width,
                    height,
                    payload: payload.to_vec(),
                });
                *fps_frames += 1;
                let elapsed = fps_window_start.elapsed().as_secs_f32();
                if elapsed >= 0.8 {
                    let fps = viewer.presented_fps().max(*fps_frames as f32 / elapsed);
                    let kbps = (*byte_accum as f32 * 8.0 / 1000.0) / elapsed;
                    let mut c = shared.controller.lock().unwrap();
                    c.fps = fps;
                    c.bitrate_kbps = kbps;
                    c.resolution = (width as u32, height as u32);
                    c.codec_label = codec_display_name(codec).into();
                    *fps_frames = 0;
                    *byte_accum = 0;
                    *fps_window_start = Instant::now();
                }
                return;
            }
        }
    }

    let media = MediaFrame {
        header: MediaFrameHeader {
            codec,
            flags: 0,
            width,
            height,
            seq: (*frame_seq as u32).wrapping_add(1),
            timestamp_ms: now_unix_ms(),
            payload_len: payload.len() as u32,
        },
        payload: payload.to_vec(),
    };
    if let Ok(Some(decoded)) = decoder.decode(&media) {
        *frame_seq += 1;
        *fps_frames += 1;
        let w = decoded.width;
        let h = decoded.height;
        *shared.latest_frame.lock().unwrap() = Some(Arc::new(DecodedRemoteFrame {
            seq: *frame_seq,
            width: w,
            height: h,
            rotation_deg: rot_deg,
            codec,
            rgba: decoded.rgba,
        }));

        let elapsed = fps_window_start.elapsed().as_secs_f32();
        if elapsed >= 0.8 {
            let fps = *fps_frames as f32 / elapsed;
            let kbps = (*byte_accum as f32 * 8.0 / 1000.0) / elapsed;
            let mut c = shared.controller.lock().unwrap();
            c.fps = fps;
            if kbps > 0.0 {
                c.bitrate_kbps = kbps;
            }
            c.resolution = (w, h);
            c.codec_label = codec_display_name(codec).into();
            *fps_frames = 0;
            *byte_accum = 0;
            *fps_window_start = Instant::now();
        } else {
            let mut c = shared.controller.lock().unwrap();
            if c.resolution != (w, h) {
                c.resolution = (w, h);
            }
            if c.codec_label.is_empty() {
                c.codec_label = codec_display_name(codec).into();
            }
        }
        request_ui_repaint(shared);
    }
}

/// Active DirectStream Controller: 2-thread architecture with pure blocking reader (`read_timeout=None`),
/// instant UI repaint on decoded frame, immediate <1-2ms control dispatch, and 15s dead-peer watchdog.
fn drive_controller_direct_session(
    shared: Arc<SharedState>,
    rx: Receiver<ControllerCommand>,
    probed: ProbedDirectConnection,
    remote_name: String,
    remote_platform: Option<Platform>,
    transport_label: String,
) {
    let peer_ip = probed.target.ip();
    let remote_addr = probed.target.to_string();
    let sas_code = probed.sas_code;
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
        c.gaming_mode = shared.gaming_mode.load(Ordering::Relaxed);
        c.udp_active = false;
        c.bitrate_kbps = 0.0;
        c.loss_permille = 0;
        c.status_text = format!(
            "Connected to {remote_name} — verify SAS {sas_code} on host and wait for Accept"
        );
    }
    request_ui_repaint(&shared);

    let approved = Arc::new(AtomicBool::new(false));
    let session_closed = Arc::new(AtomicBool::new(false));
    let last_rx_ms = Arc::new(AtomicU64::new(now_unix_ms()));
    let udp_channel_holder: Arc<Mutex<Option<CtrlGamingUdpChannel>>> = Arc::new(Mutex::new(None));

    // Thread 1: dedicated blocking `w2w-ctrl-reader` (read_timeout = None, zero polling sleep!)
    let reader_shared = Arc::clone(&shared);
    let reader_writer = writer.clone();
    let reader_approved = Arc::clone(&approved);
    let reader_closed = Arc::clone(&session_closed);
    let reader_last_rx = Arc::clone(&last_rx_ms);
    let reader_udp_holder = Arc::clone(&udp_channel_holder);
    let reader_remote_name = remote_name.clone();
    let reader_remote_addr = remote_addr.clone();
    let reader_transport_label = transport_label.clone();
    let reader_sas = sas_code.clone();

    let reader_handle = thread::Builder::new()
        .name("w2w-ctrl-reader".into())
        .spawn(move || {
            let _ = reader.set_read_timeout(None);
            let mut decoder = AutoVideoDecoder::new();
            let mut frame_seq: u64 = 0;
            let mut fps_window_start = Instant::now();
            let mut fps_frames: u32 = 0;
            let mut byte_accum: usize = 0;
            let mut pending_first = Some(first_packet);
            let mut pending_offer: Option<PendingCtrlGamingOffer> = None;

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
                                        "Controller session ended ({reader_remote_name}): {reason}"
                                    ),
                                );
                                let mut c = reader_shared.controller.lock().unwrap();
                                c.phase = ControllerPhase::Disconnected;
                                c.status_text = reason;
                                drop(c);
                                request_ui_repaint(&reader_shared);
                            }
                            reader_closed.store(true, Ordering::Release);
                            break;
                        }
                    }
                };

                reader_last_rx.store(now_unix_ms(), Ordering::Relaxed);

                match pkt {
                    DirectPacket::Control(msg) => match msg {
                        ControlMessage::AuthDecision {
                            accepted,
                            reason,
                            caps,
                        } => {
                            if accepted {
                                let effective_caps = LOCAL_CAPABILITIES & caps;
                                reader_approved.store(true, Ordering::Release);
                                log_info(
                                    "connect",
                                    format!(
                                        "Host approved session with '{}' via {} (SAS {}, peer_caps=0x{:X}, eff=0x{:X})",
                                        reader_remote_name,
                                        reader_transport_label,
                                        reader_sas,
                                        caps,
                                        effective_caps
                                    ),
                                );
                                {
                                    let mut c = reader_shared.controller.lock().unwrap();
                                    c.phase = ControllerPhase::Connected;
                                    c.status_text = format!(
                                        "Connected to {reader_remote_name} (SAS {reader_sas})"
                                    );
                                }
                                update_lan_discovery_pause(&reader_shared);
                                request_ui_repaint(&reader_shared);

                                // Exchange DisplayCapabilities & offer encrypted W2U/W2I UDP channel when peer supports CAP_UDP_MEDIA!
                                let _ = reader_writer.send_control(&local_display_capabilities_msg());
                                if (effective_caps & CAP_UDP_MEDIA) != 0 {
                                    if let Some((offer_state, offer_msg)) =
                                        prepare_ctrl_gaming_offer(&reader_shared, peer_ip)
                                    {
                                        pending_offer = Some(offer_state);
                                        let _ = reader_writer.send_control(&offer_msg);
                                    }
                                }

                                // Request immediate IDR keyframe if supported by peer.
                                if (effective_caps & CAP_KEYFRAME_REQUEST) != 0 {
                                    let _ = reader_writer
                                        .send_control(&ControlMessage::RequestKeyframe);
                                }
                            } else {
                                let msg_text = reason
                                    .unwrap_or_else(|| "Host declined the request".into());
                                log_warn(
                                    "connect",
                                    format!(
                                        "Host rejected session with '{reader_remote_name}': {msg_text}"
                                    ),
                                );
                                set_controller_failure(
                                    &reader_shared,
                                    remote_platform,
                                    &reader_remote_addr,
                                    &msg_text,
                                );
                                reader_closed.store(true, Ordering::Release);
                                reader_writer.close();
                                break;
                            }
                        }
                        ControlMessage::Ping { seq, sent_ms } => {
                            let _ = reader_writer.send_control(&ControlMessage::Pong {
                                seq,
                                echoed_ms: sent_ms,
                            });
                        }
                        ControlMessage::Pong { echoed_ms, .. } => {
                            let rtt = now_unix_ms().saturating_sub(echoed_ms).min(u32::MAX as u64)
                                as u32;
                            reader_shared.controller.lock().unwrap().rtt_ms = Some(rtt);
                            request_ui_repaint(&reader_shared);
                        }
                        ControlMessage::DisplayInfo {
                            width,
                            height,
                            rotation_deg,
                            content_left,
                            content_top,
                            content_right,
                            content_bottom,
                        } => {
                            reader_shared.controller.lock().unwrap().remote_display_info =
                                Some(RemoteDisplayInfo {
                                    width,
                                    height,
                                    rotation_deg,
                                    content_left,
                                    content_top,
                                    content_right,
                                    content_bottom,
                                });
                            request_ui_repaint(&reader_shared);
                        }
                        ControlMessage::GamingChannelAccept {
                            udp_port,
                            pubkey_sec1_b64,
                            selected_codec,
                            accepted_fps,
                            accepted,
                        } => {
                            if accepted {
                                if let Some(offer_state) = pending_offer.take() {
                                    if let Some(chan) = complete_ctrl_gaming_accept(
                                        &reader_shared,
                                        offer_state,
                                        &reader_sas,
                                        udp_port,
                                        &pubkey_sec1_b64,
                                        selected_codec,
                                        accepted_fps,
                                        Some(Arc::clone(&reader_last_rx)),
                                    ) {
                                        *reader_udp_holder.lock().unwrap() = Some(chan);
                                    }
                                }
                            } else {
                                pending_offer = None;
                            }
                        }
                        ControlMessage::Disconnect { reason } => {
                            let text = format!("Host ended session: {reason}");
                            log_info(
                                "connect",
                                format!("Controller session ended ({reader_remote_name}): {text}"),
                            );
                            let mut c = reader_shared.controller.lock().unwrap();
                            c.phase = ControllerPhase::Disconnected;
                            c.status_text = text;
                            drop(c);
                            request_ui_repaint(&reader_shared);
                            reader_closed.store(true, Ordering::Release);
                            reader_writer.close();
                            break;
                        }
                        _ => {}
                    },
                    DirectPacket::Media(media) => {
                        byte_accum += media.payload.len();
                        deliver_controller_encoded_frame(
                            &reader_shared,
                            &mut decoder,
                            &mut frame_seq,
                            &mut fps_frames,
                            &mut fps_window_start,
                            &mut byte_accum,
                            media.header.codec,
                            media.header.rotation_deg(),
                            media.header.width,
                            media.header.height,
                            &media.payload,
                        );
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
                        target_fps: local_hz.clamp(60, 240),
                        target_bitrate_kbps: if enabled { 30_000 } else { 4_500 },
                        preferred_codec: local_preferred_gaming_codec(),
                    });
                }
            }
            Ok(ControllerCommand::ApplyOfflineAnswer { .. }) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if approved.load(Ordering::Acquire) {
            // Sync live UDP telemetry (loss_permille, bitrate) into ControllerSnapshot.
            if let Ok(guard_udp) = udp_channel_holder.lock() {
                if let Some(ch) = guard_udp.as_ref() {
                    let tel = ch.telemetry();
                    let mut c = shared.controller.lock().unwrap();
                    c.loss_permille = tel.loss_permille;
                    if tel.bitrate_kbps > 0.0 {
                        c.bitrate_kbps = tel.bitrate_kbps;
                    }
                    if let Some(ms) = tel.rtt_ms {
                        c.rtt_ms = Some(ms);
                    }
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
                    format!("Remote host '{remote_name}' silent for {silent_ms}ms — watchdog disconnect"),
                );
                let mut c = shared.controller.lock().unwrap();
                c.phase = ControllerPhase::Disconnected;
                c.status_text = "Connection lost (remote host timed out)".into();
                drop(c);
                request_ui_repaint(&shared);
                break;
            }
        }
    }

    session_closed.store(true, Ordering::Release);
    *shared.ctrl_udp_input_tx.lock().unwrap() = None;
    if let Some(mut ch) = udp_channel_holder.lock().unwrap().take() {
        ch.shutdown();
    }
    writer.close();
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    update_lan_discovery_pause(&shared);
}

/// Active WebRTC Controller session loop (str0m DTLS-SRTP).
#[allow(clippy::too_many_arguments)]
fn drive_controller_webrtc_session(
    shared: Arc<SharedState>,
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
        c.status_text = format!(
            "Connected to {remote_name} — verify SAS {sas_code} on host and wait for Accept"
        );
    }
    request_ui_repaint(&shared);

    let mut auth_sent = false;
    let mut approved = false;
    let mut decoder = AutoVideoDecoder::new();
    let mut frame_seq: u64 = 0;
    let mut byte_accum: usize = 0;
    let mut ping_seq: u64 = 1;
    let mut last_ping = Instant::now();
    let mut last_rx = Instant::now();
    let mut fps_window_start = Instant::now();
    let mut fps_frames: u32 = 0;
    let handshake_deadline = Instant::now() + Duration::from_secs(15);
    let peer_ip_opt: Option<IpAddr> = remote_addr.parse::<SocketAddr>().ok().map(|a| a.ip());
    let mut pending_offer: Option<PendingCtrlGamingOffer> = None;
    let mut udp_channel: Option<CtrlGamingUdpChannel> = None;

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        if !auth_sent {
            if rtc.channels_ready() {
                let req = ControlMessage::AuthRequest {
                    controller_name: local_name.clone(),
                    controller_platform: local_platform,
                    sas_code: sas_code.clone(),
                    caps: LOCAL_CAPABILITIES,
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
                    *shared.ctrl_udp_input_tx.lock().unwrap() = None;
                    if let Some(mut ch) = udp_channel.take() {
                        ch.shutdown();
                    }
                    let _ = rtc.send_control(&ControlMessage::Disconnect { reason });
                    rtc.disconnect();
                    update_lan_discovery_pause(&shared);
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
                            target_fps: local_hz.clamp(60, 240),
                            target_bitrate_kbps: if enabled { 30_000 } else { 4_500 },
                            preferred_codec: local_preferred_gaming_codec(),
                        });
                    }
                }
                ControllerCommand::ApplyOfflineAnswer { .. } => {}
            }
        }

        if let Some(ch) = udp_channel.as_ref() {
            let tel = ch.telemetry();
            if let Ok(mut c) = shared.controller.lock() {
                c.loss_permille = tel.loss_permille;
                if tel.bitrate_kbps > 0.0 {
                    c.bitrate_kbps = tel.bitrate_kbps;
                }
                if let Some(ms) = tel.rtt_ms {
                    c.rtt_ms = Some(ms);
                }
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
            request_ui_repaint(&shared);
            break;
        }

        let mut disconnect_reason: Option<String> = None;
        match rtc.poll() {
            Ok(events) => {
                for ev in events {
                    last_rx = Instant::now();
                    match ev {
                        RtcSessionEvent::ControlMessage(msg) => match msg {
                            ControlMessage::AuthDecision {
                                accepted,
                                reason,
                                caps,
                            } => {
                                if accepted {
                                    approved = true;
                                    let effective_caps = LOCAL_CAPABILITIES & caps;
                                    log_info(
                                        "connect",
                                        format!(
                                            "Host approved WebRTC session with '{}' via {} (SAS {}, eff_caps=0x{:X})",
                                            remote_name, transport_label, sas_code, effective_caps
                                        ),
                                    );
                                    {
                                        let mut c = shared.controller.lock().unwrap();
                                        c.phase = ControllerPhase::Connected;
                                        c.gaming_mode = shared.gaming_mode.load(Ordering::Relaxed);
                                        c.status_text = format!(
                                            "Connected to {remote_name} (SAS {sas_code})"
                                        );
                                    }
                                    update_lan_discovery_pause(&shared);
                                    request_ui_repaint(&shared);
                                    let _ = rtc.send_control(&local_display_capabilities_msg());
                                    if (effective_caps & CAP_UDP_MEDIA) != 0 {
                                        if let Some(pip) = peer_ip_opt {
                                            if let Some((offer_state, offer_msg)) =
                                                prepare_ctrl_gaming_offer(&shared, pip)
                                            {
                                                pending_offer = Some(offer_state);
                                                let _ = rtc.send_control(&offer_msg);
                                            }
                                        }
                                    }
                                    if (effective_caps & CAP_KEYFRAME_REQUEST) != 0 {
                                        let _ = rtc.send_control(&ControlMessage::RequestKeyframe);
                                    }
                                } else {
                                    let msg_text = reason
                                        .unwrap_or_else(|| "Host declined the request".into());
                                    set_controller_failure(
                                        &shared,
                                        remote_platform,
                                        &remote_addr,
                                        &msg_text,
                                    );
                                    rtc.disconnect();
                                    return;
                                }
                            }
                            ControlMessage::Ping { seq, sent_ms } => {
                                let _ = rtc.send_control(&ControlMessage::Pong {
                                    seq,
                                    echoed_ms: sent_ms,
                                });
                            }
                            ControlMessage::Pong { echoed_ms, .. } => {
                                let rtt = now_unix_ms()
                                    .saturating_sub(echoed_ms)
                                    .min(u32::MAX as u64)
                                    as u32;
                                shared.controller.lock().unwrap().rtt_ms = Some(rtt);
                                request_ui_repaint(&shared);
                            }
                            ControlMessage::DisplayInfo {
                                width,
                                height,
                                rotation_deg,
                                content_left,
                                content_top,
                                content_right,
                                content_bottom,
                            } => {
                                shared.controller.lock().unwrap().remote_display_info =
                                    Some(RemoteDisplayInfo {
                                        width,
                                        height,
                                        rotation_deg,
                                        content_left,
                                        content_top,
                                        content_right,
                                        content_bottom,
                                    });
                                request_ui_repaint(&shared);
                            }
                            ControlMessage::GamingChannelAccept {
                                udp_port,
                                pubkey_sec1_b64,
                                selected_codec,
                                accepted_fps,
                                accepted,
                            } => {
                                if accepted {
                                    if let Some(offer_state) = pending_offer.take() {
                                        if let Some(chan) = complete_ctrl_gaming_accept(
                                            &shared,
                                            offer_state,
                                            &sas_code,
                                            udp_port,
                                            &pubkey_sec1_b64,
                                            selected_codec,
                                            accepted_fps,
                                            None,
                                        ) {
                                            udp_channel = Some(chan);
                                        }
                                    }
                                } else {
                                    pending_offer = None;
                                }
                            }
                            ControlMessage::Disconnect { reason } => {
                                disconnect_reason = Some(format!("Host ended session: {reason}"));
                            }
                            _ => {}
                        },
                        RtcSessionEvent::MediaFrame(media) => {
                            byte_accum += media.payload.len();
                            deliver_controller_encoded_frame(
                                &shared,
                                &mut decoder,
                                &mut frame_seq,
                                &mut fps_frames,
                                &mut fps_window_start,
                                &mut byte_accum,
                                media.header.codec,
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

        if let Some(reason) = disconnect_reason {
            log_info(
                "connect",
                format!("Controller session ended ({remote_name}): {reason}"),
            );
            let mut c = shared.controller.lock().unwrap();
            c.phase = ControllerPhase::Disconnected;
            c.status_text = reason;
            drop(c);
            request_ui_repaint(&shared);
            break;
        }

        thread::sleep(Duration::from_millis(1));
    }

    *shared.ctrl_udp_input_tx.lock().unwrap() = None;
    if let Some(mut ch) = udp_channel.take() {
        ch.shutdown();
    }
    rtc.disconnect();
    update_lan_discovery_pause(&shared);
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
    drop(c);
    request_ui_repaint(shared);
}

/// Decide whether Auto mode should fall back from WebRTC signaling to DirectStream.
/// Falls back on post-connect signaling errors (e.g. Android DirectStream host accepting TCP
/// without speaking SDP) AND on `CoreError::Io(TimedOut)`.
fn should_fallback_to_direct_stream(err: &CoreError) -> bool {
    if err.is_post_connect_signal_error() {
        return true;
    }
    match err {
        CoreError::Io(io_err) => matches!(
            io_err.kind(),
            ErrorKind::TimedOut
                | ErrorKind::UnexpectedEof
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::InvalidData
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

    let rtc_deadline = Instant::now() + Duration::from_secs(10);
    while !(ctrl_rtc.channels_ready() && host_rtc.channels_ready()) {
        if Instant::now() > rtc_deadline {
            return Err("timed out establishing str0m WebRTC DTLS-SRTP channels".into());
        }
        let _ = ctrl_rtc.poll().map_err(|e| e.to_string())?;
        let _ = host_rtc.poll().map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(5));
    }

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
            caps: LOCAL_CAPABILITIES,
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
                ..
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
        VideoCodec::Hevc => "HEVC",
        VideoCodec::Av1 => "AV1",
        VideoCodec::Jpeg => "JPEG",
        VideoCodec::Rgba => "RGBA",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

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

    #[test]
    fn direct_stream_liveness_probe_skips_eof_blackhole_and_connects_to_next_healthy_peer() {
        // Candidate 1: accepts TCP and immediately closes (mimics Clash/v2rayN TUN blackhole EOF).
        let blackhole = TcpListener::bind("127.0.0.1:0").unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();
        let h_blackhole = thread::spawn(move || {
            let (sock, _) = blackhole.accept().unwrap();
            drop(sock);
        });

        // Candidate 2: healthy w2w host immediately sending Ping(seq=0) and then AuthDecision.
        let healthy = TcpListener::bind("127.0.0.1:0").unwrap();
        let healthy_addr = healthy.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let h_healthy = thread::spawn(move || {
            let (mut sock, _) = healthy.accept().unwrap();
            let _ = sock.set_nodelay(true);
            let ping_json = ControlMessage::Ping {
                seq: 0,
                sent_ms: 999,
            }
            .to_json_bytes()
            .unwrap();
            sock.write_all(b"WK").unwrap();
            sock.write_all(&(ping_json.len() as u32).to_be_bytes())
                .unwrap();
            sock.write_all(&ping_json).unwrap();

            let dec_json = ControlMessage::AuthDecision {
                accepted: true,
                reason: None,
                caps: LOCAL_CAPABILITIES,
            }
            .to_json_bytes()
            .unwrap();
            sock.write_all(b"WK").unwrap();
            sock.write_all(&(dec_json.len() as u32).to_be_bytes())
                .unwrap();
            sock.write_all(&dec_json).unwrap();
            sock.flush().unwrap();
            // Keep socket open until the client finishes reading both packets (avoids Windows RST).
            let _ = done_rx.recv_timeout(Duration::from_secs(2));
        });

        let mut probed = probe_direct_candidates(
            &[blackhole_addr, healthy_addr],
            "DesktopCtrl",
            Platform::Windows,
            Duration::from_secs(2),
            Duration::from_millis(1200),
        )
        .expect("probe should skip blackhole and succeed on healthy candidate");

        assert_eq!(probed.target, healthy_addr);
        // First packet from liveness probe must be preserved!
        assert!(matches!(
            probed.first_packet,
            DirectPacket::Control(ControlMessage::Ping {
                seq: 0,
                sent_ms: 999
            })
        ));
        // Reader is now in blocking mode and delivers the subsequent AuthDecision!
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
            }) if caps == LOCAL_CAPABILITIES
        ));

        let _ = done_tx.send(());
        probed.writer.close();
        h_blackhole.join().unwrap();
        h_healthy.join().unwrap();
    }

    #[test]
    fn should_fallback_to_direct_stream_handles_post_connect_errors_and_timeouts() {
        let post_err = CoreError::SignalRead(std::io::Error::new(
            ErrorKind::TimedOut,
            "timed out reading signal",
        ));
        assert!(should_fallback_to_direct_stream(&post_err));

        let io_timeout = CoreError::Io(std::io::Error::new(ErrorKind::TimedOut, "timeout"));
        assert!(should_fallback_to_direct_stream(&io_timeout));

        let refused = CoreError::Io(std::io::Error::new(
            ErrorKind::ConnectionRefused,
            "refused",
        ));
        assert!(!should_fallback_to_direct_stream(&refused));
    }
}

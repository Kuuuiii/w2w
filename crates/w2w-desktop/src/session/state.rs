//! Cold UI snapshots (`SessionStore`) and hot lock-minimal Gaming Mode state (`GamingFastPath`).
//!
//! Intentionally has ZERO `eframe::egui` imports and ZERO direct `crate::win_com` imports.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use w2w_core::{DiscoveredPeer, LocalInterfaceInfo};
use w2w_proto::{DiagnosticTriplet, GamingInputPacket, NetworkProfile, Platform, VideoCodec};

use crate::codec::is_h264_compiled;
use crate::gaming_transport::CtrlGamingInputTx;

/// UI-agnostic callback invoked by background worker threads when UI state or a decoded frame changes.
pub type RepaintNotifier = Arc<dyn Fn() + Send + Sync>;

/// Connection transport preference for outbound controller sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    /// Use encrypted `str0m` WebRTC for Desktop peers and Android-compatible direct stream for Android peers.
    Auto,
    /// Force encrypted `str0m` WebRTC via direct LAN/Overlay SDP signaling.
    WebRtc,
    /// Force Android-compatible `"W2"` / `"WA"` / `"WK"` framed TCP stream.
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
    /// User preference: whether system audio capture/sharing is enabled on this Host.
    pub audio_enabled: bool,
    /// True while real-time Host audio capture is actively streaming to the peer.
    pub audio_active: bool,
    /// Active audio capture backend label (e.g. `"wasapi-loopback"` / `"pulseaudio-parec"`).
    pub audio_backend: String,
    /// True when the active session transport is end-to-end encrypted (`"WE"` AEAD or DTLS-SRTP).
    /// False ONLY when an explicit user opt-in legacy plaintext TCP connection is active.
    pub is_encrypted: bool,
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
            audio_enabled: true,
            audio_active: false,
            audio_backend: String::new(),
            is_encrypted: true,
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
    /// User preference: whether remote audio playback is unmuted on this Controller.
    pub audio_enabled: bool,
    /// True while remote audio packets are being decoded and played.
    pub audio_active: bool,
    /// Active audio playback backend label (e.g. `"wasapi-render"` / `"pulseaudio-pacat"`).
    pub audio_backend: String,
    /// `true` when the active control/media transport is E2E encrypted (`"WE"` AEAD or WebRTC DTLS).
    /// `false` ONLY when explicit legacy v1.3.2 plaintext TCP opt-in is active (amber UI warning).
    pub is_encrypted: bool,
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
            audio_enabled: true,
            audio_active: false,
            audio_backend: String::new(),
            is_encrypted: true,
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

/// Hot-path Gaming Mode state separated from cold UI snapshots to minimize lock contention on
/// 240Hz video delivery and 1000Hz `W2I` binary input forwarding.
pub(crate) struct GamingFastPath {
    pub enabled: AtomicBool,
    pub d3d11_viewer_active: Arc<AtomicBool>,
    pub ctrl_udp_input_tx: RwLock<Option<CtrlGamingInputTx>>,
    #[cfg(target_os = "windows")]
    pub d3d11_viewer: RwLock<Option<crate::gpu_win::D3d11GamingViewer>>,
}

impl GamingFastPath {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            d3d11_viewer_active: Arc::new(AtomicBool::new(false)),
            ctrl_udp_input_tx: RwLock::new(None),
            #[cfg(target_os = "windows")]
            d3d11_viewer: RwLock::new(None),
        }
    }

    pub fn set_ctrl_udp_input_tx(&self, tx: Option<CtrlGamingInputTx>) {
        if let Ok(mut guard) = self.ctrl_udp_input_tx.write() {
            *guard = tx;
        }
    }

    pub fn try_send_udp_input(&self, pkt: &GamingInputPacket) -> bool {
        self.ctrl_udp_input_tx
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|tx| tx.send_input(pkt).is_ok()))
            .unwrap_or(false)
    }

    /// Install a new Windows D3D11 Gaming Viewer, dropping any previous viewer OUTSIDE the write lock
    /// so `JoinHandle::join()` can never deadlock with callbacks reading `d3d11_viewer`.
    #[cfg(target_os = "windows")]
    pub fn set_d3d11_viewer(&self, viewer: crate::gpu_win::D3d11GamingViewer) {
        let old = self
            .d3d11_viewer
            .write()
            .ok()
            .and_then(|mut g| g.replace(viewer));
        drop(old);
    }

    /// Take and close the Windows D3D11 Gaming Viewer strictly OUTSIDE the `d3d11_viewer` write lock!
    #[cfg(target_os = "windows")]
    pub fn close_d3d11_viewer(&self) {
        let old = self.d3d11_viewer.write().ok().and_then(|mut g| g.take());
        if let Some(mut viewer) = old {
            viewer.close();
        }
    }
}

/// Cold UI snapshots + lifecycle flags shared between background worker threads and the UI thread.
pub(crate) struct SessionStore {
    pub network: Mutex<NetworkSnapshot>,
    pub host: Mutex<HostSnapshot>,
    pub controller: Mutex<ControllerSnapshot>,
    pub latest_frame: Mutex<Option<Arc<DecodedRemoteFrame>>>,
    pub host_beacon_port: Mutex<Option<u16>>,
    pub repaint_notifier: RwLock<Option<RepaintNotifier>>,
    pub lan_discovery_paused: Arc<AtomicBool>,
    pub audio_enabled: Arc<AtomicBool>,
    /// Explicit opt-in for legacy v1.3.2 unencrypted DirectStream TCP (`false` = Fail-Closed default).
    pub allow_legacy_plaintext: Arc<AtomicBool>,
    pub gaming: GamingFastPath,
    pub shutdown_flag: AtomicBool,
}

impl SessionStore {
    pub fn new(network: NetworkSnapshot) -> Self {
        Self {
            network: Mutex::new(network),
            host: Mutex::new(HostSnapshot::default()),
            controller: Mutex::new(ControllerSnapshot::default()),
            latest_frame: Mutex::new(None),
            host_beacon_port: Mutex::new(None),
            repaint_notifier: RwLock::new(None),
            lan_discovery_paused: Arc::new(AtomicBool::new(false)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            allow_legacy_plaintext: Arc::new(AtomicBool::new(false)),
            gaming: GamingFastPath::new(),
            shutdown_flag: AtomicBool::new(false),
        }
    }

    /// Wake the UI renderer immediately unless the dedicated Windows D3D11 240Hz viewer is active.
    pub fn request_ui_repaint(&self) {
        if self.gaming.d3d11_viewer_active.load(Ordering::Acquire) {
            return;
        }
        if let Ok(guard) = self.repaint_notifier.read() {
            if let Some(notify) = guard.as_ref() {
                notify();
            }
        }
    }

    /// Pause UDP 47820 LAN discovery & interface rescans during active Gaming Mode sessions.
    pub fn update_lan_discovery_pause(&self) {
        let gaming = self.gaming.enabled.load(Ordering::Relaxed);
        let host_sharing = self
            .host
            .lock()
            .map(|h| h.phase == HostPhase::Sharing)
            .unwrap_or(false);
        let ctrl_connected = self
            .controller
            .lock()
            .map(|c| c.phase == ControllerPhase::Connected)
            .unwrap_or(false);
        self.lan_discovery_paused.store(
            gaming && (host_sharing || ctrl_connected),
            Ordering::Relaxed,
        );
    }
}

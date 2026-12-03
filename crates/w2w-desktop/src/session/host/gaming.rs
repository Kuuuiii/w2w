//! Host-side Gaming Mode state, encrypted `W2U`/`W2I` UDP channel negotiation,
//! and Windows Zero-Copy DXGI + Media Foundation HW encode frame tick.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use w2w_core::{
    derive_gaming_keys, probe_udp_peer, GamingKeypair, GamingUdpSocket, HighResPacer,
    HostConsentGuard,
};
#[cfg(not(target_os = "windows"))]
use w2w_proto::CODEC_BIT_H264_8_420;
use w2w_proto::{
    hid_usage_to_win_vk, ControlMessage, GamingInputPacket, PointerAction, VideoCodec, CAP_FEC_RS,
    CAP_UDP_MEDIA,
};
#[cfg(target_os = "windows")]
use w2w_proto::{
    FrameTelemetryPacket, MediaFrame, MediaFrameHeader, CAP_CODEC_HEVC, CAP_DISPLAY_INFO,
    CAP_INTRA_REFRESH, CAP_STAGE_TELEMETRY, FRAME_FLAG_GAMING_MODE, FRAME_FLAG_KEYFRAME,
};

#[cfg(target_os = "windows")]
use super::transport::send_host_control_ref;
use super::transport::{send_host_control, HostTransport};
use crate::gaming_transport::HostGamingUdpChannel;
use crate::logger::{log_info, log_warn};
use crate::platform::{
    detect_local_display_capabilities, set_gaming_thread_priority, InputInjector,
};
use crate::session::state::SessionStore;

#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use crate::gaming_transport::now_unix_us;
#[cfg(target_os = "windows")]
use crate::logger::log_error;
#[cfg(target_os = "windows")]
use crate::session::codec_display_name;
#[cfg(target_os = "windows")]
use crate::session::network::now_unix_ms;

/// Bidirectional UDP reachability probe timeout (aligned with Android 1000ms for Wi-Fi resilience).
const HOST_UDP_PROBE_TIMEOUT_MS: u64 = 1_000;

/// Default Standard Mode Windows hardware encoder bitrate (14 Mbps, tuned for crisp 60–120 FPS).
#[cfg(target_os = "windows")]
pub(crate) const STANDARD_HW_BITRATE_BPS: u32 = 14_000_000;

/// Upper bound for Standard Mode Windows hardware encoder bitrate under UDP congestion control.
#[cfg(target_os = "windows")]
pub(crate) const STANDARD_HW_MAX_BITRATE_BPS: u32 = 16_000_000;

/// Default Gaming Mode Windows hardware encoder bitrate (30 Mbps, scales 4–80 Mbps via UDP CC).
#[cfg(target_os = "windows")]
pub(crate) const GAMING_HW_BITRATE_BPS: u32 = 30_000_000;

/// Incoming `GamingChannelOffer` parameters queued for Host negotiation.
pub(crate) struct PendingGamingOffer {
    pub peer_udp_port: u16,
    pub peer_pub_b64: String,
    pub preferred_codec: VideoCodec,
    pub req_fps: u16,
    pub req_bitrate_kbps: u32,
    pub offer_gaming_mode: bool,
}

/// Host Gaming Mode & Zero-Copy GPU pipeline state.
pub(crate) struct HostGamingState {
    pub enabled: bool,
    pub target_fps: u16,
    pub peer_max_width: u16,
    pub peer_max_height: u16,
    pub peer_max_refresh_hz: u16,
    pub peer_supports_hevc: bool,
    pub selected_codec: VideoCodec,
    pub peer_ip: Option<IpAddr>,
    /// Monotonic generation bumped on every `reset()` so background UDP probe threads never
    /// install a stale `HostGamingUdpChannel` after a session disconnects.
    pub session_gen: Arc<AtomicU64>,
    /// Shared with the dedicated `w2w-host-audio-tx` thread so audio frames can also travel over
    /// encrypted `W2U AudioData (0x07)` UDP whenever Gaming UDP is active.
    pub udp_channel: Arc<Mutex<Option<HostGamingUdpChannel>>>,
    pub pacer: HighResPacer,
    #[cfg(target_os = "windows")]
    pub hw_enc_supported: bool,
    #[cfg(target_os = "windows")]
    pub standard_gpu_failed: bool,
    #[cfg(target_os = "windows")]
    pub gpu_capturer: Option<crate::gpu_win::ZeroCopyDxgiCapturer>,
    #[cfg(target_os = "windows")]
    pub gpu_encoder: Option<crate::gpu_win::MfHwEncoder>,
    #[cfg(target_os = "windows")]
    pub gpu_bitstream: Vec<u8>,
    #[cfg(target_os = "windows")]
    pub gpu_failed_notice: Option<String>,
    #[cfg(target_os = "windows")]
    pub last_telemetry_sent: Instant,
}

impl HostGamingState {
    pub fn new(enabled: bool) -> Self {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        #[cfg(target_os = "windows")]
        let hw_enc_supported = {
            let hw = crate::gpu_win::probe_hw_video_capabilities();
            hw.h264_hw_enc || hw.hevc_hw_enc
        };
        Self {
            enabled,
            target_fps: local_hz.clamp(60, 360),
            peer_max_width: 0,
            peer_max_height: 0,
            peer_max_refresh_hz: 360,
            peer_supports_hevc: false,
            selected_codec: VideoCodec::H264,
            peer_ip: None,
            session_gen: Arc::new(AtomicU64::new(1)),
            udp_channel: Arc::new(Mutex::new(None)),
            pacer: HighResPacer::new(),
            #[cfg(target_os = "windows")]
            hw_enc_supported,
            #[cfg(target_os = "windows")]
            standard_gpu_failed: false,
            #[cfg(target_os = "windows")]
            gpu_capturer: None,
            #[cfg(target_os = "windows")]
            gpu_encoder: None,
            #[cfg(target_os = "windows")]
            gpu_bitstream: Vec::with_capacity(512 * 1024),
            #[cfg(target_os = "windows")]
            gpu_failed_notice: None,
            #[cfg(target_os = "windows")]
            last_telemetry_sent: Instant::now() - Duration::from_secs(1),
        }
    }

    pub fn effective_target_fps(&self) -> u16 {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        local_hz.min(self.peer_max_refresh_hz).clamp(60, 360)
    }

    /// Standard Mode target FPS constrained by both local display and peer `DisplayCapabilities`.
    pub fn standard_target_fps(&self) -> u16 {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        local_hz.min(self.peer_max_refresh_hz).clamp(30, 120)
    }

    /// Active target FPS ceiling for the current mode (Gaming: up to 240 FPS; Standard: up to 120 FPS).
    pub fn active_target_fps(&self) -> u16 {
        if self.enabled {
            self.effective_target_fps()
        } else {
            self.standard_target_fps()
        }
    }

    /// Whether Windows should use the zero-copy `ZeroCopyDxgiCapturer + MfHwEncoder` pipeline.
    #[cfg(target_os = "windows")]
    pub fn should_use_windows_gpu_pipeline(&self, prefer_h264: bool) -> bool {
        if self.enabled {
            true
        } else {
            prefer_h264 && self.hw_enc_supported && !self.standard_gpu_failed
        }
    }

    pub fn preferred_hw_codec(&self, effective_caps: u32) -> VideoCodec {
        #[cfg(target_os = "windows")]
        {
            let hw = crate::gpu_win::probe_hw_video_capabilities();
            if self.peer_supports_hevc && (effective_caps & CAP_CODEC_HEVC) != 0 && hw.hevc_hw_enc {
                return VideoCodec::Hevc;
            }
            if hw.h264_hw_enc {
                return VideoCodec::H264;
            }
            if hw.hevc_hw_enc && (effective_caps & CAP_CODEC_HEVC) != 0 {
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

    pub fn udp_loss_permille(&self) -> u16 {
        self.udp_channel
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|c| c.telemetry().loss_permille))
            .unwrap_or(0)
    }

    #[cfg(target_os = "windows")]
    pub fn drop_gpu_pipeline(&mut self) {
        self.gpu_encoder = None;
        self.gpu_capturer = None;
        self.gpu_failed_notice = None;
        self.standard_gpu_failed = false;
    }

    pub fn reset(&mut self) {
        self.session_gen.fetch_add(1, Ordering::AcqRel);
        // Take channel out of mutex BEFORE calling shutdown()/join() to guarantee zero deadlock!
        let old = self.udp_channel.lock().ok().and_then(|mut g| g.take());
        if let Some(mut ch) = old {
            ch.shutdown();
        }
        self.peer_ip = None;
        self.peer_max_width = 0;
        self.peer_max_height = 0;
        self.peer_max_refresh_hz = 360;
        self.peer_supports_hevc = false;
        self.selected_codec = VideoCodec::H264;
        #[cfg(target_os = "windows")]
        self.drop_gpu_pipeline();
    }
}

/// Build the local `ControlMessage::DisplayCapabilities` advertisement with dynamically probed
/// asymmetric encoder/decoder capabilities (zero static lying about HEVC/HDR10/GDR).
pub(crate) fn local_display_capabilities_msg() -> ControlMessage {
    let (w, h, hz) = detect_local_display_capabilities();
    #[cfg(target_os = "windows")]
    let (
        supports_hevc,
        supports_hdr10,
        enc_codecs,
        dec_codecs,
        hdr10_display,
        supports_gdr_enc,
        supports_gdr_dec,
    ) = {
        let caps = crate::gpu_win::probe_hw_video_capabilities();
        (
            caps.hevc_hw_dec,
            caps.hdr10_display,
            caps.enc_codecs,
            caps.dec_codecs,
            caps.hdr10_display,
            caps.supports_gdr_enc,
            caps.supports_gdr_dec,
        )
    };
    #[cfg(not(target_os = "windows"))]
    let (
        supports_hevc,
        supports_hdr10,
        enc_codecs,
        dec_codecs,
        hdr10_display,
        supports_gdr_enc,
        supports_gdr_dec,
    ) = {
        let h264_bit = if crate::codec::is_h264_compiled() {
            CODEC_BIT_H264_8_420
        } else {
            0
        };
        (false, false, h264_bit, h264_bit, false, false, false)
    };

    ControlMessage::DisplayCapabilities {
        max_width: w,
        max_height: h,
        max_refresh_hz: hz.clamp(30, 360),
        supports_hevc,
        supports_hdr10,
        enc_codecs,
        dec_codecs,
        hdr10_display,
        supports_gdr_enc,
        supports_gdr_dec,
        gamepad_backend: String::new(),
    }
}

/// Map a binary `GamingInputPacket` to a fallback JSON `ControlMessage` when UDP `W2I` is unavailable.
pub(crate) fn gaming_input_to_fallback_control(pkt: &GamingInputPacket) -> Option<ControlMessage> {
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

/// Apply a runtime `ControlMessage::GamingModeConfig` update from the Controller.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_gaming_mode_config(
    shared: &SessionStore,
    gaming: &mut HostGamingState,
    keyframe_requested: &AtomicBool,
    effective_caps: u32,
    enabled: bool,
    target_fps: u16,
    target_bitrate_kbps: u32,
    preferred_codec: VideoCodec,
) {
    gaming.enabled = enabled;
    shared.gaming.enabled.store(enabled, Ordering::Relaxed);
    gaming.peer_max_refresh_hz = target_fps.clamp(30, 360);
    gaming.target_fps = gaming.effective_target_fps();
    if preferred_codec == VideoCodec::Hevc {
        gaming.peer_supports_hevc = true;
    }
    gaming.selected_codec = gaming.preferred_hw_codec(effective_caps);
    if enabled {
        set_gaming_thread_priority(false);
        #[cfg(target_os = "windows")]
        if let Some(mf_enc) = gaming.gpu_encoder.as_mut() {
            mf_enc.set_bitrate_live(target_bitrate_kbps.clamp(4_000, 80_000) * 1000);
        }
    } else {
        #[cfg(target_os = "windows")]
        if gaming.hw_enc_supported && !gaming.standard_gpu_failed {
            // Keep zero-copy DXGI + MF HW pipeline active in Standard Mode; scale bitrate smoothly.
            if let Some(mf_enc) = gaming.gpu_encoder.as_mut() {
                mf_enc.set_bitrate_live(STANDARD_HW_BITRATE_BPS);
            }
        } else {
            gaming.drop_gpu_pipeline();
        }
    }
    log_info(
        "gaming",
        format!(
            "Peer updated GamingModeConfig (enabled={enabled}, fps={}, target={}kbps, codec={:?})",
            gaming.active_target_fps(),
            target_bitrate_kbps,
            gaming.selected_codec
        ),
    );
    if let Ok(mut h) = shared.host.lock() {
        h.gaming_mode = enabled;
        h.target_fps = gaming.active_target_fps();
        #[cfg(target_os = "windows")]
        if !enabled && gaming.gpu_encoder.is_none() {
            h.hw_pipeline_label.clear();
        }
        #[cfg(not(target_os = "windows"))]
        if !enabled {
            h.hw_pipeline_label.clear();
        }
    }
    keyframe_requested.store(true, Ordering::Release);
    shared.update_lan_discovery_pause();
    shared.request_ui_repaint();
}

/// Negotiate an incoming `GamingChannelOffer` strictly AFTER local `HostConsentGuard` approval.
///
/// Sends `GamingChannelAccept` immediately on the control channel, then runs the 1000 ms
/// bidirectional UDP reachability probe on a one-shot background thread (`w2w-host-udp-probe`)
/// so the Host capture/control loop is never blocked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_gaming_channel_offer(
    shared: &Arc<SessionStore>,
    guard: &Arc<Mutex<HostConsentGuard>>,
    authorized_fast: &Arc<AtomicBool>,
    injector: &Arc<Mutex<Option<Box<dyn InputInjector>>>>,
    keyframe_requested: &Arc<AtomicBool>,
    active_transport: &mut Option<HostTransport>,
    active_transport_label: &str,
    active_confirmed_sas: &str,
    effective_caps: u32,
    gaming: &mut HostGamingState,
    offer: PendingGamingOffer,
) {
    if !authorized_fast.load(Ordering::Acquire) || (effective_caps & CAP_UDP_MEDIA) == 0 {
        return;
    }
    let Some(peer_ip) = gaming.peer_ip else {
        let _ = send_host_control(
            active_transport,
            &ControlMessage::GamingChannelAccept {
                udp_port: 0,
                pubkey_sec1_b64: String::new(),
                selected_codec: VideoCodec::H264,
                accepted_fps: 60,
                accepted: false,
            },
        );
        return;
    };
    if offer.offer_gaming_mode {
        gaming.enabled = true;
        shared.gaming.enabled.store(true, Ordering::Relaxed);
        shared.update_lan_discovery_pause();
    }
    gaming.peer_max_refresh_hz = offer.req_fps.clamp(30, 360);
    if offer.preferred_codec == VideoCodec::Hevc {
        gaming.peer_supports_hevc = true;
    }
    let selected_codec = gaming.preferred_hw_codec(effective_caps);
    let accepted_fps = gaming.active_target_fps();
    gaming.selected_codec = selected_codec;
    gaming.target_fps = gaming.effective_target_fps();

    let bind_addr: SocketAddr = if peer_ip.is_ipv6() {
        "[::]:0".parse().unwrap()
    } else {
        "0.0.0.0:0".parse().unwrap()
    };
    let host_kp = GamingKeypair::generate();
    match (
        GamingUdpSocket::bind(bind_addr),
        host_kp.diffie_hellman_b64(&offer.peer_pub_b64),
    ) {
        (Ok(udp_sock), Ok((shared_secret, peer_pub_sec1))) => {
            let local_udp_port = udp_sock.local_addr().map(|a| a.port()).unwrap_or(0);
            let keys = derive_gaming_keys(
                &shared_secret,
                active_confirmed_sas,
                &host_kp.public_key_sec1(),
                &peer_pub_sec1,
            );
            let (mut host_tx, mut host_rx) = keys.host_ciphers();
            let _ = send_host_control(
                active_transport,
                &ControlMessage::GamingChannelAccept {
                    udp_port: local_udp_port,
                    pubkey_sec1_b64: host_kp.public_key_sec1_b64(),
                    selected_codec,
                    accepted_fps,
                    accepted: true,
                },
            );
            let peer_udp_addr = SocketAddr::new(peer_ip, offer.peer_udp_port);
            let expected_gen = gaming.session_gen.load(Ordering::Acquire);
            let t_gen = Arc::clone(&gaming.session_gen);
            let t_udp_slot = Arc::clone(&gaming.udp_channel);
            let t_shared = Arc::clone(shared);
            let t_auth = guard.lock().unwrap().authorized_flag();
            let t_inj = Arc::clone(injector);
            let t_kf = Arc::clone(keyframe_requested);
            let t_label = active_transport_label.to_string();
            let gaming_enabled = gaming.enabled;
            let use_rs_fec = (effective_caps & CAP_FEC_RS) != 0;
            let init_bitrate_kbps = if gaming_enabled {
                offer.req_bitrate_kbps.clamp(4_000, 80_000)
            } else {
                offer.req_bitrate_kbps.clamp(4_000, 16_000)
            };

            let _ = thread::Builder::new()
                .name("w2w-host-udp-probe".into())
                .spawn(move || {
                    match probe_udp_peer(
                        udp_sock.inner(),
                        peer_udp_addr,
                        &mut host_tx,
                        &mut host_rx,
                        HOST_UDP_PROBE_TIMEOUT_MS,
                    ) {
                        Ok(rtt_us) => {
                            if !t_auth.load(Ordering::Acquire)
                                || t_gen.load(Ordering::Acquire) != expected_gen
                                || t_shared.shutdown_flag.load(Ordering::Relaxed)
                            {
                                return;
                            }
                            match HostGamingUdpChannel::start(
                                udp_sock,
                                peer_udp_addr,
                                host_tx,
                                host_rx,
                                init_bitrate_kbps,
                                Arc::clone(&t_auth),
                                t_inj,
                                Arc::clone(&t_kf),
                            ) {
                                Ok(mut chan) => {
                                    chan.set_use_rs_fec(use_rs_fec);
                                    let prev = {
                                        let Ok(mut g) = t_udp_slot.lock() else {
                                            chan.shutdown();
                                            return;
                                        };
                                        if !t_auth.load(Ordering::Acquire)
                                            || t_gen.load(Ordering::Acquire) != expected_gen
                                            || t_shared.shutdown_flag.load(Ordering::Relaxed)
                                        {
                                            drop(g);
                                            chan.shutdown();
                                            return;
                                        }
                                        g.replace(chan)
                                    };
                                    if let Some(mut old) = prev {
                                        old.shutdown();
                                    }
                                    t_kf.store(true, Ordering::Release);
                                    if let Ok(mut h) = t_shared.host.lock() {
                                        h.udp_active = true;
                                        h.gaming_mode = gaming_enabled;
                                        h.target_fps = accepted_fps;
                                        h.transport_label = format!(
                                            "{t_label} + W2U UDP ({:.1}ms)",
                                            rtt_us as f32 / 1000.0
                                        );
                                    }
                                    t_shared.request_ui_repaint();
                                    log_info(
                                        "gaming_udp",
                                        format!(
                                            "Host Gaming UDP channel established with {peer_udp_addr} (rtt={rtt_us}us, codec={selected_codec:?}, fps={accepted_fps})"
                                        ),
                                    );
                                }
                                Err(e) => {
                                    log_warn(
                                        "gaming_udp",
                                        format!("Host UDP channel start failed: {e}"),
                                    );
                                }
                            }
                        }
                        Err(e) => {
                            log_warn(
                                "gaming_udp",
                                format!(
                                    "Host UDP probe to {peer_udp_addr} failed ({e}); keeping TCP DirectStream"
                                ),
                            );
                        }
                    }
                });
        }
        (Err(e), _) | (_, Err(e)) => {
            log_warn("gaming_udp", format!("Host Gaming UDP setup failed: {e}"));
            let _ = send_host_control(
                active_transport,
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

/// Windows Zero-Copy GPU frame tick (used by both Gaming Mode and Standard Mode when hardware
/// H.264/HEVC encoding is available): DXGI `DuplicateOutput1` -> `VideoProcessorBlt` NV12 ->
/// Media Foundation HW Async MFT -> encrypted `W2U` UDP (or TCP/WebRTC fallback).
///
/// Returns `true` when handled by the GPU pipeline, or `false` in Standard Mode when GPU init
/// fails so the caller can fall back cleanly to GDI + OpenH264.
///
/// Uses lock-free `authorized_fast.load(Ordering::Acquire)` on the 240Hz hot path!
#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn tick_windows_gpu_gaming_frame(
    shared: &SessionStore,
    guard: &Arc<Mutex<HostConsentGuard>>,
    authorized_fast: &AtomicBool,
    keyframe_requested: &AtomicBool,
    active_transport: &mut Option<HostTransport>,
    gaming: &mut HostGamingState,
    effective_caps: u32,
    target_interval: Duration,
    static_refresh_interval: Duration,
    frame_seq: &mut u32,
    last_sent_dims: &mut Option<(u16, u16)>,
    last_frame_sent: &mut Instant,
    stat_window_start: &mut Instant,
    stat_frames: &mut u32,
    stat_bytes: &mut usize,
) -> bool {
    if gaming.gpu_capturer.is_none() && gaming.gpu_failed_notice.is_none() {
        let (local_w, local_h, _local_hz) = detect_local_display_capabilities();
        let mut cap_w = (local_w as u32).max(640);
        let mut cap_h = (local_h as u32).max(360);
        if gaming.peer_max_width >= 640 && gaming.peer_max_height >= 360 {
            cap_w = cap_w.min(gaming.peer_max_width as u32);
            cap_h = cap_h.min(gaming.peer_max_height as u32);
        }
        // Keep NV12 dimensions even-aligned and safely within H.264/HEVC HW MFT bounds (up to 4K).
        cap_w = (cap_w.clamp(640, 3840)) & !1;
        cap_h = (cap_h.clamp(360, 2160)) & !1;

        match crate::gpu_win::ZeroCopyDxgiCapturer::new(cap_w, cap_h) {
            Ok(zc) => {
                gaming.gpu_capturer = Some(zc);
                let mut h = shared.host.lock().unwrap();
                h.capture_backend = "win32-dxgi-nv12-0copy".into();
                h.hw_pipeline_label = "DXGI+MF HW".into();
            }
            Err(err) => {
                if !gaming.enabled {
                    log_warn(
                        "gpu_win",
                        format!(
                            "Standard Mode DXGI Zero-Copy init failed ({err}); falling back to CPU capture + OpenH264"
                        ),
                    );
                    gaming.standard_gpu_failed = true;
                    return false;
                }
                // NEVER silently fall back to GDI in Gaming Mode!
                let msg = format!(
                    "Gaming Mode requires DXGI Zero-Copy GPU capture (GDI fallback disabled): {err}"
                );
                log_error("gpu_win", &msg);
                gaming.gpu_failed_notice = Some(msg.clone());
                shared.host.lock().unwrap().status_text = msg;
                shared.request_ui_repaint();
            }
        }
    }

    let desired_codec = gaming.preferred_hw_codec(effective_caps);
    let cap_t0 = Instant::now();
    let acquired = if let Some(zc) = gaming.gpu_capturer.as_mut() {
        let external_kf = keyframe_requested.swap(false, Ordering::AcqRel);
        if external_kf {
            // Re-emit latest DisplayInfo synchronously alongside the forced IDR keyframe!
            *last_sent_dims = None;
        }
        let force_kf = *frame_seq == 1 || external_kf;
        let periodic_refresh = last_frame_sent.elapsed() >= static_refresh_interval;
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
    let capture_us = cap_t0.elapsed().as_micros().min(u16::MAX as u128) as u16;

    let Some((nv12, force_kf, d3d_device)) = acquired else {
        return true;
    };

    let need_new_enc = match gaming.gpu_encoder.as_ref() {
        None => true,
        Some(e) => e.dimensions() != (nv12.width, nv12.height) || e.codec() != desired_codec,
    };
    if need_new_enc {
        let udp_bps = gaming.udp_channel.lock().ok().and_then(|g| {
            g.as_ref()
                .map(|ch| ch.telemetry().target_bitrate_kbps.saturating_mul(1000))
        });
        let init_bps = if gaming.enabled {
            udp_bps.unwrap_or(GAMING_HW_BITRATE_BPS)
        } else {
            udp_bps
                .map(|b| b.clamp(4_000_000, STANDARD_HW_MAX_BITRATE_BPS))
                .unwrap_or(STANDARD_HW_BITRATE_BPS)
        };
        match crate::gpu_win::MfHwEncoder::new(
            &d3d_device,
            crate::gpu_win::MfEncoderConfig {
                codec: desired_codec,
                width: nv12.width,
                height: nv12.height,
                fps: gaming.active_target_fps() as u32,
                bitrate_bps: init_bps,
            },
        ) {
            Ok(mut enc_hw) => {
                let hw = crate::gpu_win::probe_hw_video_capabilities();
                if hw.supports_gdr_enc && (effective_caps & CAP_INTRA_REFRESH) != 0 {
                    let _ = enc_hw.configure_gdr(10);
                }
                let pipe = format!("DXGI+{}", enc_hw.mft_name());
                let clabel = codec_display_name(enc_hw.codec()).to_string();
                gaming.gpu_encoder = Some(enc_hw);
                let mut h = shared.host.lock().unwrap();
                h.codec_label = clabel;
                h.hw_pipeline_label = pipe;
            }
            Err(err) => {
                if !gaming.enabled {
                    log_warn(
                        "gpu_win",
                        format!(
                            "Standard Mode MfHwEncoder ({desired_codec:?}) init failed ({err}); falling back to CPU encoder"
                        ),
                    );
                    gaming.gpu_capturer = None;
                    gaming.standard_gpu_failed = true;
                    return false;
                }
                log_error(
                    "gpu_win",
                    format!("MfHwEncoder init failed ({desired_codec:?}): {err}"),
                );
                gaming.gpu_failed_notice = Some(err);
            }
        }
    }

    let Some(mf_enc) = gaming.gpu_encoder.as_mut() else {
        return true;
    };
    let live_target_bps = gaming
        .udp_channel
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref()
                .map(|ch| ch.telemetry().target_bitrate_kbps.saturating_mul(1000))
        })
        .map(|b| {
            if gaming.enabled {
                b
            } else {
                b.clamp(4_000_000, STANDARD_HW_MAX_BITRATE_BPS)
            }
        })
        .unwrap_or(if gaming.enabled {
            GAMING_HW_BITRATE_BPS
        } else {
            STANDARD_HW_BITRATE_BPS
        });
    mf_enc.set_bitrate_live(live_target_bps);

    let enc_t0 = Instant::now();
    let Ok(is_kf) = mf_enc.encode_vram_nv12(&nv12.texture, force_kf, &mut gaming.gpu_bitstream)
    else {
        return true;
    };
    let encode_us = enc_t0.elapsed().as_micros().min(u16::MAX as u128) as u16;
    if gaming.gpu_bitstream.is_empty() {
        return true;
    }

    let dims = (nv12.width as u16, nv12.height as u16);
    if *last_sent_dims != Some(dims) {
        *last_sent_dims = Some(dims);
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

    // Lock-free HostConsentGuard check on 240Hz hot path!
    if !authorized_fast.load(Ordering::Acquire) {
        return true;
    }

    let enc_codec = mf_enc.codec();
    let frame_bytes = gaming.gpu_bitstream.len();
    let flags = (if gaming.enabled {
        FRAME_FLAG_GAMING_MODE
    } else {
        0
    }) | if is_kf { FRAME_FLAG_KEYFRAME } else { 0 };

    let send_res: Result<(), String> = {
        let mut udp_guard = gaming.udp_channel.lock().unwrap();
        if let Some(udp_ch) = udp_guard.as_mut() {
            let res = udp_ch.send_encoded_frame(
                *frame_seq,
                enc_codec.as_u8(),
                flags,
                dims.0,
                dims.1,
                now_unix_us(),
                &gaming.gpu_bitstream,
            );
            if res.is_ok()
                && (effective_caps & CAP_STAGE_TELEMETRY) != 0
                && gaming.last_telemetry_sent.elapsed() >= Duration::from_millis(66)
            {
                gaming.last_telemetry_sent = Instant::now();
                let _ = udp_ch.send_frame_telemetry(FrameTelemetryPacket {
                    frame_seq: *frame_seq,
                    capture_us,
                    encode_us,
                    host_queue_us: udp_ch.last_host_queue_us(),
                    enc_bitrate_kbps: live_target_bps / 1000,
                });
            }
            res
        } else {
            drop(udp_guard);
            if let Some(transport) = active_transport.as_mut() {
                let header = MediaFrameHeader {
                    codec: enc_codec,
                    flags,
                    width: dims.0,
                    height: dims.1,
                    seq: *frame_seq,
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
                        direct.outbound.push_media(mf, keyframe_requested);
                        Ok(())
                    }
                }
            } else {
                Err("no active transport".into())
            }
        }
    };

    if send_res.is_ok() {
        *last_frame_sent = Instant::now();
        *frame_seq = frame_seq.wrapping_add(1);
        *stat_frames += 1;
        *stat_bytes += frame_bytes;
        let elapsed = stat_window_start.elapsed().as_secs_f32();
        if elapsed >= 0.8 {
            let fps = *stat_frames as f32 / elapsed;
            let kbps = (*stat_bytes as f32 * 8.0 / 1000.0) / elapsed;
            let loss_pm = gaming.udp_loss_permille();
            let mut h = shared.host.lock().unwrap();
            h.fps = fps;
            h.bitrate_kbps = kbps;
            h.loss_permille = loss_pm;
            h.resolution = (dims.0 as u32, dims.1 as u32);
            *stat_frames = 0;
            *stat_bytes = 0;
            *stat_window_start = Instant::now();
        }
    }
    true
}

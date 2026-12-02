//! Host-side Gaming Mode state, encrypted `W2U`/`W2I` UDP channel negotiation,
//! and Windows Zero-Copy DXGI + Media Foundation HW encode frame tick.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use w2w_core::{
    derive_gaming_keys, probe_udp_peer, GamingKeypair, GamingUdpSocket, HighResPacer,
    HostConsentGuard,
};
use w2w_proto::{
    hid_usage_to_win_vk, ControlMessage, GamingInputPacket, PointerAction, VideoCodec,
    CAP_UDP_MEDIA,
};
#[cfg(target_os = "windows")]
use w2w_proto::{
    MediaFrame, MediaFrameHeader, CAP_CODEC_HEVC, CAP_DISPLAY_INFO, FRAME_FLAG_GAMING_MODE,
    FRAME_FLAG_KEYFRAME,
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
    pub peer_max_refresh_hz: u16,
    pub peer_supports_hevc: bool,
    pub selected_codec: VideoCodec,
    pub peer_ip: Option<IpAddr>,
    /// Shared with the dedicated `w2w-host-audio-tx` thread so audio frames can also travel over
    /// encrypted `W2U AudioData (0x07)` UDP whenever Gaming UDP is active.
    pub udp_channel: Arc<Mutex<Option<HostGamingUdpChannel>>>,
    pub pacer: HighResPacer,
    #[cfg(target_os = "windows")]
    pub gpu_capturer: Option<crate::gpu_win::ZeroCopyDxgiCapturer>,
    #[cfg(target_os = "windows")]
    pub gpu_encoder: Option<crate::gpu_win::MfHwEncoder>,
    #[cfg(target_os = "windows")]
    pub gpu_bitstream: Vec<u8>,
    #[cfg(target_os = "windows")]
    pub gpu_failed_notice: Option<String>,
}

impl HostGamingState {
    pub fn new(enabled: bool) -> Self {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        Self {
            enabled,
            target_fps: local_hz.clamp(60, 240),
            peer_max_refresh_hz: 240,
            peer_supports_hevc: false,
            selected_codec: VideoCodec::H264,
            peer_ip: None,
            udp_channel: Arc::new(Mutex::new(None)),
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

    pub fn effective_target_fps(&self) -> u16 {
        let (_w, _h, local_hz) = detect_local_display_capabilities();
        local_hz.min(self.peer_max_refresh_hz).clamp(60, 240)
    }

    pub fn preferred_hw_codec(&self, effective_caps: u32) -> VideoCodec {
        #[cfg(target_os = "windows")]
        {
            let hw = crate::gpu_win::probe_hw_video_capabilities();
            if self.peer_supports_hevc && (effective_caps & CAP_CODEC_HEVC) != 0 && hw.hevc_hw_enc {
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
    }

    pub fn reset(&mut self) {
        // Take channel out of mutex BEFORE calling shutdown()/join() to guarantee zero deadlock!
        let old = self.udp_channel.lock().ok().and_then(|mut g| g.take());
        if let Some(mut ch) = old {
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

/// Build the local `ControlMessage::DisplayCapabilities` advertisement.
pub(crate) fn local_display_capabilities_msg() -> ControlMessage {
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
            mf_enc.set_bitrate_live(target_bitrate_kbps.clamp(4_000, 80_000) * 1000);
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
        if !enabled {
            h.hw_pipeline_label.clear();
        }
    }
    keyframe_requested.store(true, Ordering::Release);
    shared.update_lan_discovery_pause();
    shared.request_ui_repaint();
}

/// Negotiate an incoming `GamingChannelOffer` strictly AFTER local `HostConsentGuard` approval.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_gaming_channel_offer(
    shared: &SessionStore,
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
    gaming.peer_max_refresh_hz = offer.req_fps.clamp(30, 240);
    if offer.preferred_codec == VideoCodec::Hevc {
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
                        offer.req_bitrate_kbps.clamp(4_000, 80_000),
                        auth_flag,
                        Arc::clone(injector),
                        Arc::clone(keyframe_requested),
                    ) {
                        Ok(chan) => {
                            let old = gaming
                                .udp_channel
                                .lock()
                                .ok()
                                .and_then(|mut g| g.replace(chan));
                            if let Some(mut prev) = old {
                                prev.shutdown();
                            }
                            keyframe_requested.store(true, Ordering::Release);
                            let mut h = shared.host.lock().unwrap();
                            h.udp_active = true;
                            h.gaming_mode = gaming.enabled;
                            h.target_fps = accepted_fps;
                            h.transport_label = format!(
                                "{active_transport_label} + W2U UDP ({:.1}ms)",
                                rtt_us as f32 / 1000.0
                            );
                            drop(h);
                            shared.request_ui_repaint();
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
                        format!(
                            "Host UDP probe to {peer_udp_addr} failed ({e}); keeping TCP DirectStream"
                        ),
                    );
                }
            }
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

/// Windows Zero-Copy Gaming Mode tick: DXGI `DuplicateOutput1` -> `VideoProcessorBlt` NV12 ->
/// Media Foundation HW Async MFT -> encrypted `W2U` UDP (or TCP/WebRTC fallback).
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
) {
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
                shared.request_ui_repaint();
            }
        }
    }

    let desired_codec = gaming.preferred_hw_codec(effective_caps);
    let acquired = if let Some(zc) = gaming.gpu_capturer.as_mut() {
        let force_kf = *frame_seq == 1 || keyframe_requested.swap(false, Ordering::AcqRel);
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

    let Some((nv12, force_kf, d3d_device)) = acquired else {
        return;
    };

    let need_new_enc = match gaming.gpu_encoder.as_ref() {
        None => true,
        Some(e) => e.dimensions() != (nv12.width, nv12.height) || e.codec() != desired_codec,
    };
    if need_new_enc {
        let init_bps = gaming
            .udp_channel
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .map(|ch| ch.telemetry().target_bitrate_kbps * 1000)
            })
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

    let Some(mf_enc) = gaming.gpu_encoder.as_mut() else {
        return;
    };
    if let Ok(g) = gaming.udp_channel.lock() {
        if let Some(ch) = g.as_ref() {
            mf_enc.set_bitrate_live(ch.telemetry().target_bitrate_kbps * 1000);
        }
    }

    let Ok(is_kf) = mf_enc.encode_vram_nv12(&nv12.texture, force_kf, &mut gaming.gpu_bitstream)
    else {
        return;
    };
    if gaming.gpu_bitstream.is_empty() {
        return;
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
        return;
    }

    let enc_codec = mf_enc.codec();
    let frame_bytes = gaming.gpu_bitstream.len();
    let flags = FRAME_FLAG_GAMING_MODE | if is_kf { FRAME_FLAG_KEYFRAME } else { 0 };

    let send_res: Result<(), String> = {
        let mut udp_guard = gaming.udp_channel.lock().unwrap();
        if let Some(udp_ch) = udp_guard.as_mut() {
            udp_ch.send_encoded_frame(
                *frame_seq,
                enc_codec.as_u8(),
                flags,
                dims.0,
                dims.1,
                now_unix_us(),
                &gaming.gpu_bitstream,
            )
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
}

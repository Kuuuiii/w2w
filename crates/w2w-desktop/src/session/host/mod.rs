//! Desktop Host (controlled) worker: on-demand dual-protocol listener, mandatory 4-digit SAS
//! `HostConsentGuard`, 120Hz CPU / 240Hz Zero-Copy GPU video capture, and dedicated real-time
//! system audio loopback streaming (`w2w-host-audio-tx`).

pub(crate) mod gaming;
pub(crate) mod transport;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_core::{
    HighResPacer, HostConsentGuard, OfflineSignalExchange, RtcSessionEvent, W2wRtcSession,
};
use w2w_proto::{
    compute_sas_code, AudioCodec, AudioFrame, ControlMessage, ImaAdpcmEncoder, MediaFrame,
    Platform, CAP_DISPLAY_INFO, CAP_TCP_AEAD, FRAME_FLAG_GAMING_MODE,
};

use self::gaming::{
    handle_gaming_channel_offer, handle_gaming_mode_config, local_display_capabilities_msg,
    HostGamingState, PendingGamingOffer,
};
use self::transport::{
    authorize_and_inject_input, send_host_control, send_host_control_ref, send_host_disconnect,
    spawn_host_direct_threads, HostOutboundQueue, HostReaderEvent, HostTransport,
};
use crate::audio::{
    create_native_audio_capturer, AUDIO_10MS_STEREO_SAMPLES, AUDIO_5MS_STEREO_SAMPLES,
};
use crate::codec::{create_preferred_encoder, VideoEncoder, MIN_H264_BITRATE_BPS};
use crate::direct_stream::{AcceptedHostPeer, DualProtocolHostListener};
use crate::gaming_transport::{now_unix_us, HostGamingUdpChannel};
use crate::logger::{log_error, log_info, log_warn};
use crate::platform::{
    create_native_capturer, create_native_injector, enter_gaming_mmcss, fast_frame_hash,
    set_gaming_thread_priority, CaptureOutcome, InputInjector, NoopInputInjector, ScreenCapturer,
    SyntheticCapturer,
};
use crate::session::network::{build_host_direct_qr_code, now_unix_ms, random_hex};
use crate::session::state::{HostPhase, PendingHostApproval, SessionStore};
use crate::session::{codec_display_name, local_capabilities};

/// Periodic keepalive frame interval when screen is completely static.
const HOST_STATIC_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// Commands sent from `DesktopEngine` to the Host background worker thread.
pub(crate) enum HostCommand {
    Accept {
        session_id: String,
        sas_code: String,
    },
    Reject {
        reason: String,
    },
    ImportOfflineOffer {
        code: String,
    },
    SetGamingMode(bool),
    SetAudioEnabled(bool),
    Stop,
}

/// Dedicated Host real-time system audio loopback capture + IMA-ADPCM transmit thread.
struct HostAudioHandle {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    use_5ms: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HostAudioHandle {
    fn start(
        shared: Arc<SessionStore>,
        authorized_fast: Arc<AtomicBool>,
        udp_channel: Arc<Mutex<Option<HostGamingUdpChannel>>>,
        direct_outbound: Arc<Mutex<Option<Arc<HostOutboundQueue>>>>,
        initially_enabled: bool,
        initial_use_5ms: bool,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(!initially_enabled));
        let use_5ms = Arc::new(AtomicBool::new(initial_use_5ms));

        let t_stop = Arc::clone(&stop);
        let t_paused = Arc::clone(&paused);
        let t_use_5ms = Arc::clone(&use_5ms);
        let t_shared = Arc::clone(&shared);

        let thread = thread::Builder::new()
            .name("w2w-host-audio-tx".into())
            .spawn(move || {
                let mut capturer = match create_native_audio_capturer() {
                    Ok(c) => c,
                    Err(err) => {
                        log_warn("audio", format!("Host audio capture unavailable: {err}"));
                        if let Ok(mut h) = t_shared.host.lock() {
                            h.audio_active = false;
                            h.audio_backend = "unavailable".into();
                        }
                        t_shared.request_ui_repaint();
                        return;
                    }
                };

                let sample_rate = capturer.sample_rate();
                let channels = capturer.channels().clamp(1, 2);
                let backend_name = capturer.backend_name().to_string();
                let cap_supports_5ms = capturer.supports_5ms();
                let mut encoder = match ImaAdpcmEncoder::new(channels) {
                    Ok(e) => e,
                    Err(err) => {
                        log_error("audio", format!("IMA-ADPCM encoder init failed: {err}"));
                        return;
                    }
                };

                {
                    let mut h = t_shared.host.lock().unwrap();
                    h.audio_backend = backend_name.clone();
                    h.audio_active = !t_paused.load(Ordering::Acquire);
                }
                t_shared.request_ui_repaint();
                let mode_ms = if t_use_5ms.load(Ordering::Acquire) && cap_supports_5ms {
                    5
                } else {
                    10
                };
                log_info(
                    "audio",
                    format!(
                        "Host audio capture started (backend='{backend_name}', {sample_rate}Hz, {channels}ch, IMA-ADPCM {mode_ms}ms, supports_5ms={cap_supports_5ms})"
                    ),
                );

                let frame_samples_5ms = AUDIO_5MS_STEREO_SAMPLES / 2 * (channels as usize);
                let frame_samples_10ms = AUDIO_10MS_STEREO_SAMPLES / 2 * (channels as usize);
                let mut pcm_5ms = vec![0i16; frame_samples_5ms];
                let mut pcm_10ms = vec![0i16; frame_samples_10ms];
                let audio_pacer = HighResPacer::new();
                let mut seq: u32 = 1;

                while !t_stop.load(Ordering::Acquire)
                    && !t_shared.shutdown_flag.load(Ordering::Relaxed)
                {
                    if t_paused.load(Ordering::Acquire) || !authorized_fast.load(Ordering::Acquire)
                    {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }

                    let want_5ms = cap_supports_5ms && t_use_5ms.load(Ordering::Acquire);
                    let cap_res = if want_5ms {
                        capturer.capture_5ms_pcm(&mut pcm_5ms)
                    } else {
                        capturer.capture_10ms_pcm(&mut pcm_10ms)
                    };

                    match cap_res {
                        Ok(true) => {
                            let pcm_slice: &[i16] = if want_5ms { &pcm_5ms } else { &pcm_10ms };
                            let samples_per_ch = (pcm_slice.len() / (channels as usize)) as u16;
                            let Ok(payload) = encoder.encode_block(pcm_slice) else {
                                continue;
                            };
                            let Ok(frame) = AudioFrame::new(
                                AudioCodec::Adpcm,
                                channels,
                                sample_rate,
                                samples_per_ch,
                                seq,
                                now_unix_ms() as u32,
                                payload,
                            ) else {
                                continue;
                            };
                            seq = seq.wrapping_add(1);

                            // Prefer encrypted W2U AudioData UDP when active, else DirectStream TCP "WA".
                            let mut sent_udp = false;
                            if let Ok(mut udp_g) = udp_channel.lock() {
                                if let Some(ch) = udp_g.as_mut() {
                                    let _ = ch.send_audio_frame(&frame);
                                    sent_udp = true;
                                }
                            }
                            if !sent_udp {
                                if let Ok(dir_g) = direct_outbound.lock() {
                                    if let Some(q) = dir_g.as_ref() {
                                        q.push_audio(frame);
                                    }
                                }
                            }
                        }
                        Ok(false) => {
                            audio_pacer.sleep_us(if want_5ms { 1_000 } else { 2_000 });
                        }
                        Err(err) => {
                            log_warn("audio", format!("Host audio capture error: {err}"));
                            thread::sleep(Duration::from_millis(25));
                        }
                    }
                }

                if let Ok(mut h) = t_shared.host.lock() {
                    h.audio_active = false;
                }
                log_info("audio", "Host audio capture thread stopped");
            })
            .ok();

        Self {
            stop,
            paused,
            use_5ms,
            thread,
        }
    }

    fn set_paused(&self, is_paused: bool, shared: &SessionStore) {
        self.paused.store(is_paused, Ordering::Release);
        if let Ok(mut h) = shared.host.lock() {
            h.audio_active = !is_paused && h.phase == HostPhase::Sharing;
        }
        shared.request_ui_repaint();
    }

    fn set_use_5ms(&self, enabled_5ms: bool) {
        self.use_5ms.store(enabled_5ms, Ordering::Release);
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for HostAudioHandle {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// Consolidated per-session state for `run_host_worker` (replaces loose locals & 11-arg reset).
struct HostSessionCtx {
    shared: Arc<SessionStore>,
    listen_port: u16,
    prefer_h264: bool,
    guard: Arc<Mutex<HostConsentGuard>>,
    authorized_fast: Arc<AtomicBool>,
    injector: Arc<Mutex<Option<Box<dyn InputInjector>>>>,
    keyframe_requested: Arc<AtomicBool>,
    direct_outbound_slot: Arc<Mutex<Option<Arc<HostOutboundQueue>>>>,
    active_transport: Option<HostTransport>,
    active_session_id: String,
    active_sas_expected: Option<String>,
    active_confirmed_sas: String,
    active_transport_label: String,
    active_remote_addr: String,
    active_peer_platform: Option<Platform>,
    active_is_encrypted: bool,
    we_peer_caps: Option<u32>,
    effective_caps: u32,
    gaming: HostGamingState,
    audio_handle: Option<HostAudioHandle>,
    host_audio_enabled: bool,
    peer_audio_enabled: bool,
    peer_audio_5ms: bool,
    capturer: Option<Box<dyn ScreenCapturer>>,
    encoder: Option<Box<dyn VideoEncoder>>,
    last_capture_backend: String,
    frame_seq: u32,
    last_sent_dims: Option<(u16, u16)>,
    last_frame_hash: Option<u64>,
    last_frame_sent: Instant,
    next_capture_at: Instant,
    stat_window_start: Instant,
    stat_frames: u32,
    stat_bytes: usize,
    drop_window_start: Instant,
    drop_window_count: u32,
}

impl HostSessionCtx {
    fn new(shared: Arc<SessionStore>, listen_port: u16, prefer_h264: bool) -> Self {
        let mut consent = HostConsentGuard::new();
        let _ = consent.arm_listening();
        let authorized_fast = consent.authorized_flag();
        let guard = Arc::new(Mutex::new(consent));
        let gaming_enabled = shared.gaming.enabled.load(Ordering::Relaxed);
        let audio_enabled = shared.audio_enabled.load(Ordering::Acquire);

        Self {
            shared,
            listen_port,
            prefer_h264,
            guard,
            authorized_fast,
            injector: Arc::new(Mutex::new(None)),
            keyframe_requested: Arc::new(AtomicBool::new(false)),
            direct_outbound_slot: Arc::new(Mutex::new(None)),
            active_transport: None,
            active_session_id: String::new(),
            active_sas_expected: None,
            active_confirmed_sas: String::new(),
            active_transport_label: String::new(),
            active_remote_addr: String::new(),
            active_peer_platform: None,
            active_is_encrypted: true,
            we_peer_caps: None,
            effective_caps: 0,
            gaming: HostGamingState::new(gaming_enabled),
            audio_handle: None,
            host_audio_enabled: audio_enabled,
            peer_audio_enabled: true,
            peer_audio_5ms: false,
            capturer: None,
            encoder: None,
            last_capture_backend: String::new(),
            frame_seq: 1,
            last_sent_dims: None,
            last_frame_hash: None,
            last_frame_sent: Instant::now() - HOST_STATIC_REFRESH_INTERVAL,
            next_capture_at: Instant::now(),
            stat_window_start: Instant::now(),
            stat_frames: 0,
            stat_bytes: 0,
            drop_window_start: Instant::now(),
            drop_window_count: 0,
        }
    }

    fn update_audio_streaming_state(&mut self) {
        let should_stream = self.host_audio_enabled && self.peer_audio_enabled;
        if let Some(handle) = self.audio_handle.as_ref() {
            handle.set_paused(!should_stream, &self.shared);
        }
    }

    fn reset_to_listening(&mut self, status: &str) {
        if let Some(mut audio) = self.audio_handle.take() {
            audio.stop_and_join();
        }
        *self.direct_outbound_slot.lock().unwrap() = None;
        self.gaming.reset();
        *self.injector.lock().unwrap() = None;
        if let Some(t) = self.active_transport.take() {
            match t {
                HostTransport::WebRtc(mut rtc) => rtc.disconnect(),
                HostTransport::Direct(direct) => direct.shutdown(None),
            }
        }
        self.capturer = None;
        self.encoder = None;
        self.last_capture_backend.clear();
        self.active_peer_platform = None;
        self.active_is_encrypted = true;
        self.we_peer_caps = None;
        self.effective_caps = 0;
        self.peer_audio_enabled = true;
        self.peer_audio_5ms = false;

        {
            let mut g = self.guard.lock().unwrap();
            g.disconnect(status);
            let _ = g.arm_listening();
        }

        let mut h = self.shared.host.lock().unwrap();
        h.phase = HostPhase::Listening {
            port: self.listen_port,
        };
        h.pending_approval = None;
        h.active_peer_name = None;
        h.active_peer_platform = None;
        h.active_sas_code = None;
        h.fps = 0.0;
        h.bitrate_kbps = 0.0;
        h.loss_permille = 0;
        h.udp_active = false;
        h.audio_active = false;
        h.is_encrypted = true;
        h.hw_pipeline_label.clear();
        h.resolution = (0, 0);
        h.status_text = status.to_string();
        drop(h);
        self.shared.update_lan_discovery_pause();
        self.shared.request_ui_repaint();
    }

    fn shutdown(&mut self, reason: &str) {
        if let Some(mut audio) = self.audio_handle.take() {
            audio.stop_and_join();
        }
        *self.direct_outbound_slot.lock().unwrap() = None;
        self.gaming.reset();
        send_host_disconnect(&mut self.active_transport, reason);
        *self.injector.lock().unwrap() = None;
        self.guard.lock().unwrap().disconnect(reason);
        *self.shared.host_beacon_port.lock().unwrap() = None;
        self.shared.update_lan_discovery_pause();
    }

    fn handle_accept(&mut self, session_id: String, sas_code: String) {
        let confirm_res = self
            .guard
            .lock()
            .unwrap()
            .confirm_by_local_user(&session_id, &sas_code);
        let decision = match confirm_res {
            Ok(d) => d,
            Err(e) => {
                log_error("host", format!("Host confirmation failed: {e}"));
                self.shared.host.lock().unwrap().status_text = format!("Confirmation error: {e}");
                return;
            }
        };

        self.active_confirmed_sas = sas_code;
        let _ = send_host_control(&mut self.active_transport, &decision);
        let _ = send_host_control(
            &mut self.active_transport,
            &local_display_capabilities_msg(),
        );
        self.gaming.enabled = self.shared.gaming.enabled.load(Ordering::Relaxed);
        self.gaming.target_fps = self.gaming.effective_target_fps();
        if self.gaming.enabled {
            set_gaming_thread_priority(false);
        }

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
        *self.injector.lock().unwrap() = Some(inj);

        // 1280px long-edge for mobile (Android/iOS) CPU fallback, 1600px for Desktop-to-Desktop CPU fallback.
        let max_long_edge = if matches!(
            self.active_peer_platform,
            Some(Platform::Android | Platform::Ios)
        ) {
            1280
        } else {
            1600
        };

        #[cfg(target_os = "windows")]
        let use_win_gpu_pipeline = {
            let hw = crate::gpu_win::probe_hw_video_capabilities();
            self.gaming.hw_enc_supported = hw.h264_hw_enc || hw.hevc_hw_enc;
            self.gaming.standard_gpu_failed = false;
            self.gaming
                .should_use_windows_gpu_pipeline(self.prefer_h264)
        };
        #[cfg(not(target_os = "windows"))]
        let use_win_gpu_pipeline = false;

        let (cap_name, codec_name) = if use_win_gpu_pipeline {
            // Defer CPU capturer/encoder creation when Windows Zero-Copy DXGI + MF HW pipeline is active
            // so we never open a conflicting second IDXGIOutputDuplication on the same output.
            self.capturer = None;
            self.encoder = None;
            let codec = self.gaming.preferred_hw_codec(self.effective_caps);
            (
                "win32-dxgi-nv12-0copy".to_string(),
                codec_display_name(codec).to_string(),
            )
        } else {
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
            let enc = match create_preferred_encoder(self.prefer_h264, max_long_edge, 75) {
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
            self.capturer = Some(cap);
            self.encoder = enc;
            (cap_name, codec_name)
        };
        log_info(
            "codec",
            format!(
                "Host pipeline initialized: capture='{cap_name}', codec='{codec_name}', win_gpu_hw={use_win_gpu_pipeline}, max_long_edge={max_long_edge}, caps=0x{:X}, transport='{}'",
                self.effective_caps, self.active_transport_label
            ),
        );

        self.last_capture_backend = cap_name.clone();
        self.frame_seq = 1;
        self.last_sent_dims = None;
        self.last_frame_hash = None;
        self.keyframe_requested.store(true, Ordering::Release);
        self.next_capture_at = Instant::now();
        self.stat_window_start = Instant::now();
        self.stat_frames = 0;
        self.stat_bytes = 0;
        self.drop_window_start = Instant::now();
        self.drop_window_count = 0;

        {
            let mut h = self.shared.host.lock().unwrap();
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
            h.transport_label = self.active_transport_label.clone();
            h.capture_backend = cap_name;
            h.codec_label = codec_name;
            h.gaming_mode = self.gaming.enabled;
            h.target_fps = self.gaming.active_target_fps();
            if use_win_gpu_pipeline {
                h.hw_pipeline_label = "DXGI+MF HW".into();
            }
            h.audio_enabled = self.host_audio_enabled;
            h.is_encrypted = self.active_is_encrypted;
        }

        // Start dedicated Host system audio loopback TX thread!
        if let Some(mut prev) = self.audio_handle.take() {
            prev.stop_and_join();
        }
        let initially_active = self.host_audio_enabled && self.peer_audio_enabled;
        let initial_use_5ms = self.peer_audio_5ms || (self.effective_caps & CAP_TCP_AEAD) != 0;
        self.audio_handle = Some(HostAudioHandle::start(
            Arc::clone(&self.shared),
            Arc::clone(&self.authorized_fast),
            Arc::clone(&self.gaming.udp_channel),
            Arc::clone(&self.direct_outbound_slot),
            initially_active,
            initial_use_5ms,
        ));

        self.shared.update_lan_discovery_pause();
        self.shared.request_ui_repaint();
    }

    fn handle_import_offline_offer(&mut self, code: String) {
        let offer = match OfflineSignalExchange::decode_offer(&code) {
            Ok(o) => o,
            Err(e) => {
                self.shared.host.lock().unwrap().status_text = format!("Invalid Offer code: {e}");
                return;
            }
        };
        let (dev_name, platform) = {
            let net = self.shared.network.lock().unwrap();
            (net.device_name.clone(), net.platform)
        };
        let host_nonce = random_hex(8);
        let (rtc, answer_sdp) = match W2wRtcSession::new_answerer(
            "0.0.0.0:0".parse().unwrap(),
            Vec::new(),
            &offer.sdp_or_offer,
        ) {
            Ok(pair) => pair,
            Err(e) => {
                self.shared.host.lock().unwrap().status_text =
                    format!("Failed to accept Offer SDP: {e}");
                return;
            }
        };
        match OfflineSignalExchange::encode_answer(
            &offer.session_id,
            &dev_name,
            platform,
            &host_nonce,
            &answer_sdp,
        ) {
            Ok(answer_code) => {
                let sas = compute_sas_code(&offer.sas_nonce, &host_nonce);
                self.active_session_id = offer.session_id.clone();
                self.active_sas_expected = Some(sas);
                self.active_transport_label = "WebRTC (Offline)".into();
                self.active_remote_addr = offer.device_name.clone();
                *self.direct_outbound_slot.lock().unwrap() = None;
                self.active_transport = Some(HostTransport::WebRtc(Box::new(rtc)));

                let mut h = self.shared.host.lock().unwrap();
                h.offline_answer_code = answer_code;
                h.status_text = format!(
                    "Answer generated for {} — send Answer back and wait for peer",
                    offer.device_name
                );
                drop(h);
                self.shared.request_ui_repaint();
            }
            Err(e) => {
                self.shared.host.lock().unwrap().status_text =
                    format!("Failed to encode Answer: {e}");
            }
        }
    }

    fn tick_standard_cpu_capture(&mut self) -> Option<String> {
        // Check sustained media queue drops for graceful bitrate step-down.
        if let Some(HostTransport::Direct(direct)) = self.active_transport.as_ref() {
            self.drop_window_count = self
                .drop_window_count
                .saturating_add(direct.outbound.take_dropped_count());
            if self.drop_window_start.elapsed() >= Duration::from_secs(2) {
                if self.drop_window_count >= 8 {
                    if let Some(enc) = self.encoder.as_mut() {
                        let cur = enc.current_bitrate_bps();
                        if cur > MIN_H264_BITRATE_BPS {
                            let next_bps =
                                ((cur as u64 * 3) / 4).max(MIN_H264_BITRATE_BPS as u64) as u32;
                            log_warn(
                                "codec",
                                format!(
                                    "Sustained media backpressure ({} drops/2s); stepping bitrate {cur} -> {next_bps} bps",
                                    self.drop_window_count
                                ),
                            );
                            enc.set_bitrate(next_bps);
                            self.keyframe_requested.store(true, Ordering::Release);
                        }
                    }
                }
                self.drop_window_count = 0;
                self.drop_window_start = Instant::now();
            }
        }

        let (Some(cap), Some(enc), Some(transport)) = (
            self.capturer.as_mut(),
            self.encoder.as_mut(),
            self.active_transport.as_mut(),
        ) else {
            return None;
        };

        let external_kf = self.keyframe_requested.swap(false, Ordering::AcqRel);
        if external_kf {
            // Ensure Host re-emits latest DisplayInfo synchronously alongside the IDR keyframe!
            self.last_sent_dims = None;
        }
        let force_kf = self.frame_seq == 1 || external_kf;
        let periodic_refresh = self.last_frame_sent.elapsed() >= HOST_STATIC_REFRESH_INTERVAL;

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

        let screen = maybe_screen?;

        // Cache capture backend locally to avoid locking `shared.host` on every single frame!
        let cur_backend = cap.backend_name();
        if self.last_capture_backend != cur_backend {
            self.last_capture_backend = cur_backend.to_string();
            if let Ok(mut h) = self.shared.host.lock() {
                h.capture_backend = self.last_capture_backend.clone();
            }
        }

        let hash = fast_frame_hash(screen.width, screen.height, &screen.rgba);
        let changed = self.last_frame_hash != Some(hash);
        if !(changed || force_kf || periodic_refresh) {
            return None;
        }

        let pkt = enc.encode(&screen, force_kf).ok()?;
        let dims = (pkt.width, pkt.height);
        if self.last_sent_dims != Some(dims) {
            self.last_sent_dims = Some(dims);
            if (self.effective_caps & CAP_DISPLAY_INFO) != 0 {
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

        let mut media_frame = MediaFrame::new(
            pkt.codec,
            pkt.keyframe,
            pkt.width,
            pkt.height,
            self.frame_seq,
            now_unix_ms(),
            pkt.data,
        )
        .ok()?;
        if self.gaming.enabled {
            media_frame.header.flags |= FRAME_FLAG_GAMING_MODE;
        }
        let frame_bytes = media_frame.payload.len();

        let send_res = if !self.authorized_fast.load(Ordering::Acquire) {
            Err("consent revoked".to_string())
        } else {
            let mut udp_guard = self.gaming.udp_channel.lock().unwrap();
            if let Some(udp_ch) = udp_guard.as_mut() {
                udp_ch.send_encoded_frame(
                    self.frame_seq,
                    media_frame.header.codec.as_u8(),
                    media_frame.header.flags,
                    media_frame.header.width,
                    media_frame.header.height,
                    now_unix_us(),
                    &media_frame.payload,
                )
            } else {
                drop(udp_guard);
                match transport {
                    HostTransport::WebRtc(rtc) => {
                        let g = self.guard.lock().unwrap();
                        rtc.send_media_frame_guarded(&media_frame, &g)
                            .map_err(|e| e.to_string())
                    }
                    HostTransport::Direct(direct) => {
                        direct
                            .outbound
                            .push_media(media_frame, &self.keyframe_requested);
                        Ok(())
                    }
                }
            }
        };

        match send_res {
            Ok(()) => {
                self.last_frame_hash = Some(hash);
                self.last_frame_sent = Instant::now();
                self.frame_seq = self.frame_seq.wrapping_add(1);
                self.stat_frames += 1;
                self.stat_bytes += frame_bytes;
                let elapsed = self.stat_window_start.elapsed().as_secs_f32();
                if elapsed >= 1.0 {
                    let fps = self.stat_frames as f32 / elapsed;
                    let kbps = (self.stat_bytes as f32 * 8.0 / 1000.0) / elapsed;
                    let loss_pm = self.gaming.udp_loss_permille();
                    let mut h = self.shared.host.lock().unwrap();
                    h.fps = fps;
                    h.bitrate_kbps = kbps;
                    h.loss_permille = loss_pm;
                    h.resolution = (pkt.width as u32, pkt.height as u32);
                    self.stat_frames = 0;
                    self.stat_bytes = 0;
                    self.stat_window_start = Instant::now();
                }
                None
            }
            Err(err) => Some(format!("Stream stopped: {err}")),
        }
    }
}

/// Main background Host worker thread spawned on demand when the user clicks "Start Hosting".
pub(crate) fn run_host_worker(
    shared: Arc<SessionStore>,
    rx: Receiver<HostCommand>,
    preferred_port: u16,
    prefer_h264: bool,
) {
    let _mmcss = enter_gaming_mmcss();
    let local_caps = local_capabilities();
    let listener = match DualProtocolHostListener::bind_with_options(
        preferred_port,
        local_caps,
        Arc::clone(&shared.allow_legacy_plaintext),
    ) {
        Ok(l) => l,
        Err(e) => {
            log_error("host", format!("Failed to bind host listener: {e}"));
            let mut h = shared.host.lock().unwrap();
            h.phase = HostPhase::Idle;
            h.status_text = format!("Failed to bind host listener: {e}");
            drop(h);
            shared.request_ui_repaint();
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

    {
        let mut h = shared.host.lock().unwrap();
        h.phase = HostPhase::Listening { port: listen_port };
        h.listen_port = listen_port;
        h.ipv6_listening = ipv6_listening;
        h.host_direct_qr_code = host_direct_qr_code;
        h.pending_approval = None;
        h.offline_answer_code.clear();
        h.audio_enabled = shared.audio_enabled.load(Ordering::Acquire);
        h.status_text = format!("Hosting active on port {listen_port} — waiting for connection");
    }
    shared.request_ui_repaint();

    let mut ctx = HostSessionCtx::new(shared, listen_port, prefer_h264);

    while !ctx.shared.shutdown_flag.load(Ordering::Relaxed) {
        // 1. Handle UI commands
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                HostCommand::Stop => {
                    ctx.shutdown("host_stopped");
                    return;
                }
                HostCommand::SetGamingMode(enabled) => {
                    ctx.gaming.enabled = enabled;
                    ctx.gaming.target_fps = ctx.gaming.effective_target_fps();
                    if enabled {
                        set_gaming_thread_priority(false);
                        #[cfg(target_os = "windows")]
                        if let Some(mf_enc) = ctx.gaming.gpu_encoder.as_mut() {
                            mf_enc.set_bitrate_live(gaming::GAMING_HW_BITRATE_BPS);
                        }
                    } else {
                        #[cfg(target_os = "windows")]
                        if ctx.gaming.should_use_windows_gpu_pipeline(ctx.prefer_h264) {
                            if let Some(mf_enc) = ctx.gaming.gpu_encoder.as_mut() {
                                mf_enc.set_bitrate_live(gaming::STANDARD_HW_BITRATE_BPS);
                            }
                        } else {
                            ctx.gaming.drop_gpu_pipeline();
                        }
                    }
                    if let Ok(mut h) = ctx.shared.host.lock() {
                        h.gaming_mode = enabled;
                        h.target_fps = ctx.gaming.active_target_fps();
                        #[cfg(target_os = "windows")]
                        if !enabled && ctx.gaming.gpu_encoder.is_none() {
                            h.hw_pipeline_label.clear();
                        }
                        #[cfg(not(target_os = "windows"))]
                        if !enabled {
                            h.hw_pipeline_label.clear();
                        }
                    }
                    ctx.keyframe_requested.store(true, Ordering::Release);
                    ctx.shared.update_lan_discovery_pause();
                    ctx.shared.request_ui_repaint();
                }
                HostCommand::SetAudioEnabled(enabled) => {
                    ctx.host_audio_enabled = enabled;
                    ctx.update_audio_streaming_state();
                }
                HostCommand::ImportOfflineOffer { code } => {
                    ctx.handle_import_offline_offer(code);
                }
                HostCommand::Accept {
                    session_id,
                    sas_code,
                } => {
                    ctx.handle_accept(session_id, sas_code);
                }
                HostCommand::Reject { reason } => {
                    let decision = ctx.guard.lock().unwrap().reject_by_local_user(&reason);
                    let _ = send_host_control(&mut ctx.active_transport, &decision);
                    send_host_disconnect(&mut ctx.active_transport, &reason);
                    ctx.reset_to_listening("Request rejected — waiting for new connection");
                }
            }
        }

        // 2. Accept incoming LAN/Overlay/IPv6 peers when idle in listening state
        if ctx.active_transport.is_none() {
            let (dev_name, platform) = {
                let net = ctx.shared.network.lock().unwrap();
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
                Ok(Some(AcceptedHostPeer::WebRtc {
                    offer,
                    session,
                    host_nonce,
                    peer_addr,
                })) => {
                    ctx.active_session_id = offer.session_id.clone();
                    ctx.active_sas_expected = Some(compute_sas_code(&offer.sas_nonce, &host_nonce));
                    ctx.active_is_encrypted = true;
                    ctx.we_peer_caps = None;
                    ctx.active_transport_label = if peer_addr.is_ipv6() {
                        "WebRTC IPv6 (DTLS-SRTP)".into()
                    } else {
                        "WebRTC (DTLS-SRTP)".into()
                    };
                    ctx.active_remote_addr = peer_addr.to_string();
                    ctx.gaming.peer_ip = Some(peer_addr.ip());
                    *ctx.direct_outbound_slot.lock().unwrap() = None;
                    ctx.active_transport = Some(HostTransport::WebRtc(Box::new(session)));
                    {
                        let mut h = ctx.shared.host.lock().unwrap();
                        h.is_encrypted = true;
                        h.status_text = format!(
                            "Establishing encrypted WebRTC channel with {}…",
                            offer.device_name
                        );
                    }
                    ctx.shared.request_ui_repaint();
                }
                Ok(Some(AcceptedHostPeer::DirectStream {
                    writer,
                    reader,
                    peer_addr,
                    is_encrypted,
                    we_sas_code,
                    we_peer_caps,
                })) => {
                    ctx.active_session_id = format!("direct-{}", random_hex(4));
                    ctx.active_sas_expected = we_sas_code;
                    ctx.active_is_encrypted = is_encrypted;
                    ctx.we_peer_caps = we_peer_caps;
                    ctx.active_transport_label = match (peer_addr.is_ipv6(), is_encrypted) {
                        (true, true) => "IPv6 Direct Stream (WE AEAD)".into(),
                        (false, true) => "LAN/Overlay Direct Stream (WE AEAD)".into(),
                        (true, false) => "IPv6 Direct Stream (Unencrypted Legacy)".into(),
                        (false, false) => "LAN/Overlay Direct Stream (Unencrypted Legacy)".into(),
                    };
                    ctx.active_remote_addr = peer_addr.to_string();
                    ctx.gaming.peer_ip = Some(peer_addr.ip());
                    let direct_handle = spawn_host_direct_threads(
                        writer,
                        reader,
                        Arc::clone(&ctx.guard),
                        Arc::clone(&ctx.injector),
                        Arc::clone(&ctx.keyframe_requested),
                    );
                    *ctx.direct_outbound_slot.lock().unwrap() =
                        Some(Arc::clone(&direct_handle.outbound));
                    ctx.active_transport = Some(HostTransport::Direct(direct_handle));
                    {
                        let mut h = ctx.shared.host.lock().unwrap();
                        h.is_encrypted = is_encrypted;
                        h.status_text = if is_encrypted {
                            format!("Incoming encrypted WE stream from {peer_addr}…")
                        } else {
                            format!("Incoming UNENCRYPTED legacy stream from {peer_addr}…")
                        };
                    }
                    ctx.shared.request_ui_repaint();
                }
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
        let mut pending_gaming_offers: Vec<PendingGamingOffer> = Vec::new();
        let mut pending_audio_config: Option<(bool, bool)> = None;
        let mut webrtc_controls: Vec<ControlMessage> = Vec::new();

        if let Some(transport) = ctx.active_transport.as_mut() {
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
                                ctx.gaming.peer_max_width = max_width;
                                ctx.gaming.peer_max_height = max_height;
                                ctx.gaming.peer_max_refresh_hz = max_refresh_hz.clamp(30, 360);
                                ctx.gaming.peer_supports_hevc = supports_hevc;
                                ctx.gaming.target_fps = ctx.gaming.effective_target_fps();
                                ctx.gaming.selected_codec =
                                    ctx.gaming.preferred_hw_codec(ctx.effective_caps);
                                log_info(
                                    "gaming",
                                    format!(
                                        "Received peer DisplayCapabilities ({max_width}x{max_height}@{max_refresh_hz}Hz, hevc={supports_hevc}, hdr10={supports_hdr10}) -> target_fps={}, codec={:?}",
                                        ctx.gaming.target_fps, ctx.gaming.selected_codec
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
                                pending_gaming_offers.push(PendingGamingOffer {
                                    peer_udp_port: udp_port,
                                    peer_pub_b64: pubkey_sec1_b64,
                                    preferred_codec,
                                    req_fps: target_fps,
                                    req_bitrate_kbps: target_bitrate_kbps,
                                    offer_gaming_mode: gaming_mode,
                                });
                            }
                            HostReaderEvent::GamingModeConfig {
                                enabled,
                                target_fps,
                                target_bitrate_kbps,
                                preferred_codec,
                            } => {
                                handle_gaming_mode_config(
                                    &ctx.shared,
                                    &mut ctx.gaming,
                                    &ctx.keyframe_requested,
                                    ctx.effective_caps,
                                    enabled,
                                    target_fps,
                                    target_bitrate_kbps,
                                    preferred_codec,
                                );
                            }
                            HostReaderEvent::AudioConfig {
                                enabled,
                                sample_rate_hz,
                                channels,
                                codec,
                                frame_duration_ms,
                                frame_duration_us,
                            } => {
                                let wants_5ms =
                                    frame_duration_us == Some(5_000) || frame_duration_ms == 5;
                                log_info(
                                    "audio",
                                    format!(
                                        "Peer AudioConfig: enabled={enabled} ({sample_rate_hz}Hz, {channels}ch, {codec:?}, {frame_duration_ms}ms, us={frame_duration_us:?} -> use_5ms={wants_5ms})"
                                    ),
                                );
                                pending_audio_config = Some((enabled, wants_5ms));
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

        // Handle WebRTC control messages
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
                        &mut ctx.active_transport,
                        &ControlMessage::Pong {
                            seq,
                            echoed_ms: sent_ms,
                        },
                    );
                }
                ControlMessage::RequestKeyframe => {
                    ctx.last_sent_dims = None;
                    ctx.keyframe_requested.store(true, Ordering::Release);
                }
                ControlMessage::Disconnect { reason } => {
                    peer_disconnected = Some(format!("Peer disconnected: {reason}"));
                }
                ref input_msg if input_msg.is_input_injection() => {
                    authorize_and_inject_input(&ctx.guard, &ctx.injector, input_msg);
                }
                ControlMessage::DisplayCapabilities {
                    max_width,
                    max_height,
                    max_refresh_hz,
                    supports_hevc,
                    ..
                } => {
                    ctx.gaming.peer_max_width = max_width;
                    ctx.gaming.peer_max_height = max_height;
                    ctx.gaming.peer_max_refresh_hz = max_refresh_hz.clamp(30, 360);
                    ctx.gaming.peer_supports_hevc = supports_hevc;
                    ctx.gaming.target_fps = ctx.gaming.effective_target_fps();
                    ctx.gaming.selected_codec = ctx.gaming.preferred_hw_codec(ctx.effective_caps);
                }
                ControlMessage::GamingChannelOffer {
                    udp_port,
                    pubkey_sec1_b64,
                    preferred_codec,
                    target_fps,
                    target_bitrate_kbps,
                    gaming_mode,
                } => {
                    pending_gaming_offers.push(PendingGamingOffer {
                        peer_udp_port: udp_port,
                        peer_pub_b64: pubkey_sec1_b64,
                        preferred_codec,
                        req_fps: target_fps,
                        req_bitrate_kbps: target_bitrate_kbps,
                        offer_gaming_mode: gaming_mode,
                    });
                }
                ControlMessage::GamingModeConfig {
                    enabled,
                    target_fps,
                    target_bitrate_kbps,
                    preferred_codec,
                } => {
                    handle_gaming_mode_config(
                        &ctx.shared,
                        &mut ctx.gaming,
                        &ctx.keyframe_requested,
                        ctx.effective_caps,
                        enabled,
                        target_fps,
                        target_bitrate_kbps,
                        preferred_codec,
                    );
                }
                ControlMessage::AudioConfig {
                    enabled,
                    frame_duration_ms,
                    frame_duration_us,
                    ..
                } => {
                    let wants_5ms = frame_duration_us == Some(5_000) || frame_duration_ms == 5;
                    pending_audio_config = Some((enabled, wants_5ms));
                }
                _ => {}
            }
        }

        if let Some((enabled, wants_5ms)) = pending_audio_config {
            ctx.peer_audio_enabled = enabled;
            ctx.peer_audio_5ms = wants_5ms;
            if let Some(handle) = ctx.audio_handle.as_ref() {
                handle.set_use_5ms(wants_5ms);
            }
            ctx.update_audio_streaming_state();
        }

        // Process incoming AuthRequest through mandatory HostConsentGuard!
        for (controller_name, controller_platform, sas_code, peer_caps) in pending_auth_requests {
            let effective_sas = ctx.active_sas_expected.clone().unwrap_or(sas_code);
            if ctx.active_session_id.is_empty() {
                ctx.active_session_id = format!("sess-{}", random_hex(4));
            }
            ctx.active_peer_platform = Some(controller_platform);
            let combined_peer_caps = match ctx.we_peer_caps {
                Some(we_caps) => we_caps & peer_caps,
                None => peer_caps,
            };
            ctx.effective_caps = local_caps & combined_peer_caps;

            let req_res = ctx.guard.lock().unwrap().submit_remote_request(
                &ctx.active_session_id,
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
                            ctx.active_transport_label,
                            ctx.active_remote_addr,
                            req.sas_code,
                            peer_caps,
                            ctx.effective_caps
                        ),
                    );
                    let mut h = ctx.shared.host.lock().unwrap();
                    h.phase = HostPhase::AwaitingConfirm;
                    h.pending_approval = Some(PendingHostApproval {
                        session_id: req.session_id,
                        controller_name: req.controller_name.clone(),
                        controller_platform: req.controller_platform,
                        sas_code: req.sas_code.clone(),
                        remote_addr: ctx.active_remote_addr.clone(),
                        transport_label: ctx.active_transport_label.clone(),
                    });
                    h.status_text = format!(
                        "Confirm request from {} (SAS {})",
                        req.controller_name, req.sas_code
                    );
                    drop(h);
                    ctx.shared.request_ui_repaint();
                }
                Err(e) => {
                    log_warn(
                        "host",
                        format!("Rejected AuthRequest by consent guard: {e}"),
                    );
                    let _ = send_host_control(
                        &mut ctx.active_transport,
                        &ControlMessage::AuthDecision {
                            accepted: false,
                            reason: Some(e.to_string()),
                            caps: local_caps,
                        },
                    );
                }
            }
        }

        // Negotiate GamingChannelOffer ONLY after local HostConsentGuard approval!
        for offer in pending_gaming_offers {
            handle_gaming_channel_offer(
                &ctx.shared,
                &ctx.guard,
                &ctx.authorized_fast,
                &ctx.injector,
                &ctx.keyframe_requested,
                &mut ctx.active_transport,
                &ctx.active_transport_label,
                &ctx.active_confirmed_sas,
                ctx.effective_caps,
                &mut ctx.gaming,
                offer,
            );
        }

        if let Some(reason) = peer_disconnected {
            log_info(
                "host",
                format!("Peer disconnected; returning to listening: {reason}"),
            );
            ctx.reset_to_listening(&reason);
            continue;
        }

        // 4. Capture, encode, and stream ONLY when lock-free HostConsentGuard permits!
        let can_send_media = ctx.authorized_fast.load(Ordering::Acquire);
        let active_target_fps = ctx.gaming.active_target_fps().max(30);
        let target_interval =
            Duration::from_micros((1_000_000u64 / (active_target_fps as u64)).max(2_700));

        if can_send_media && Instant::now() >= ctx.next_capture_at {
            ctx.next_capture_at = Instant::now() + target_interval;

            #[allow(unused_mut)]
            let mut handled_win_gpu_pipeline = false;

            #[cfg(target_os = "windows")]
            if ctx.gaming.should_use_windows_gpu_pipeline(ctx.prefer_h264) {
                // Release any standard-mode DXGI Desktop Duplication handle first; Windows allows
                // only one IDXGIOutputDuplication per output per process (otherwise E_INVALIDARG 0x80070057).
                if ctx.capturer.is_some() {
                    ctx.capturer = None;
                }
                handled_win_gpu_pipeline = gaming::tick_windows_gpu_gaming_frame(
                    &ctx.shared,
                    &ctx.guard,
                    &ctx.authorized_fast,
                    &ctx.keyframe_requested,
                    &mut ctx.active_transport,
                    &mut ctx.gaming,
                    ctx.effective_caps,
                    target_interval,
                    HOST_STATIC_REFRESH_INTERVAL,
                    &mut ctx.frame_seq,
                    &mut ctx.last_sent_dims,
                    &mut ctx.last_frame_sent,
                    &mut ctx.stat_window_start,
                    &mut ctx.stat_frames,
                    &mut ctx.stat_bytes,
                );
            }

            if !handled_win_gpu_pipeline {
                if ctx.capturer.is_none() {
                    let cap: Box<dyn ScreenCapturer> = match create_native_capturer() {
                        Ok(c) => c,
                        Err(err) => {
                            log_warn(
                                "codec",
                                format!("Native capturer re-init failed ({err}), using synthetic fallback"),
                            );
                            Box::new(SyntheticCapturer::new(1280, 720))
                        }
                    };
                    ctx.last_capture_backend = cap.backend_name().to_string();
                    ctx.capturer = Some(cap);
                }
                if ctx.encoder.is_none() {
                    let max_long_edge = if matches!(
                        ctx.active_peer_platform,
                        Some(Platform::Android | Platform::Ios)
                    ) {
                        1280
                    } else {
                        1600
                    };
                    match create_preferred_encoder(ctx.prefer_h264, max_long_edge, 75) {
                        Ok(e) => {
                            let clabel = codec_display_name(e.codec()).to_string();
                            ctx.encoder = Some(e);
                            if let Ok(mut h) = ctx.shared.host.lock() {
                                h.codec_label = clabel;
                                h.hw_pipeline_label.clear();
                            }
                        }
                        Err(err) => {
                            log_error("codec", format!("CPU fallback encoder init failed: {err}"));
                        }
                    }
                }
                if let Some(err_reason) = ctx.tick_standard_cpu_capture() {
                    ctx.reset_to_listening(&err_reason);
                }
            }
        }

        // High-resolution pacing in BOTH Gaming Mode and Standard Mode (no timeBeginPeriod!,
        // breaks the Windows 15.625ms / 64 FPS thread::sleep ceiling).
        if can_send_media {
            let now = Instant::now();
            if ctx.next_capture_at > now {
                let wait_us = (ctx.next_capture_at - now).as_micros().min(2_000) as u64;
                ctx.gaming.pacer.sleep_us(wait_us);
            }
        } else if ctx.active_transport.is_some() {
            thread::sleep(Duration::from_millis(4));
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }

    ctx.shutdown("shutdown");
}

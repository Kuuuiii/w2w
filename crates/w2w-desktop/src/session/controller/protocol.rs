//! Shared Controller control-plane state machine (`ControllerSessionCore`),
//! lock-minimal video `FrameDeliverer`, encrypted Gaming UDP negotiation, and
//! real-time audio playback sink (`ControllerAudioSink`, `w2w-ctrl-audio-rx`).

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_core::{
    derive_gaming_keys, diagnose_connection, probe_udp_peer, GamingKeypair, GamingUdpSocket,
};
use w2w_proto::{
    AudioCodec, AudioFrame, AudioPlc, ControlMessage, ImaAdpcmDecoder, MediaFrame,
    MediaFrameHeader, NatType, NetworkProfile, Platform, VideoCodec, CAP_AUDIO,
    CAP_KEYFRAME_REQUEST, CAP_UDP_MEDIA, DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE,
    FRAME_FLAG_KEYFRAME,
};

use crate::audio::{create_native_audio_player, AudioPlaybackBackend, NullAudioPlayer};
use crate::codec::{is_encoded_keyframe, AutoVideoDecoder, VideoDecoder};
use crate::gaming_transport::CtrlGamingUdpChannel;
use crate::logger::{log_error, log_info, log_warn};
use crate::platform::detect_local_display_capabilities;
use crate::session::host::gaming::local_display_capabilities_msg;
use crate::session::network::now_unix_ms;
use crate::session::state::{ControllerPhase, DecodedRemoteFrame, RemoteDisplayInfo, SessionStore};
use crate::session::{codec_display_name, local_capabilities};

/// Maximum buffered incoming audio frames before dropping stale audio (8 * 5ms = 40ms / 8 * 10ms = 80ms).
const CTRL_AUDIO_QUEUE_CAPACITY: usize = 8;

/// Rate limit for decode/playback error logs in `w2w-ctrl-audio-rx`.
const AUDIO_ERR_LOG_INTERVAL: Duration = Duration::from_secs(2);

/// Periodic telemetry interval for Controller audio peak amplitude & non-zero frame visibility.
const AUDIO_TELEMETRY_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// Bounded FIFO video decode queue capacity decoupling RX threads from CPU/MF decoding.
const CTRL_VIDEO_DECODE_QUEUE_CAPACITY: usize = 6;

/// Minimum cooldown between DPB-safe `RequestKeyframe` emissions when the decode queue overflows.
const CTRL_KEYFRAME_REQUEST_COOLDOWN: Duration = Duration::from_millis(300);

/// Bidirectional UDP reachability probe timeout (aligned with Android 1000ms for Wi-Fi resilience).
const CTRL_UDP_PROBE_TIMEOUT_MS: u64 = 1_000;

/// Callback invoked by video decode queues (CPU or D3D11) to request a fresh IDR keyframe.
pub(crate) type KeyframeRequestFn = Arc<dyn Fn() + Send + Sync>;

/// Transport-agnostic control sink implemented by DirectStream and WebRTC controller loops.
pub(crate) trait ControllerControlSink {
    fn send_control(&mut self, msg: &ControlMessage) -> Result<(), String>;
}

/// Compute peak absolute amplitude (`0..=32768`) across decoded `i16` PCM samples without
/// overflowing `i16::MIN`.
#[inline]
pub(crate) fn pcm_peak_abs(pcm: &[i16]) -> u16 {
    pcm.iter().fold(0u16, |acc, &s| acc.max(s.unsigned_abs()))
}

/// Upmix mono PCM (`[s0, s1, ...]`) to interleaved stereo (`[s0, s0, s1, s1, ...]`) so
/// 48 kHz stereo output backends (e.g. WASAPI) never play mono streams at 2x speed.
pub(crate) fn upmix_mono_to_stereo(mono: &[i16], stereo_out: &mut Vec<i16>) {
    stereo_out.clear();
    stereo_out.reserve(mono.len().saturating_mul(2));
    for &sample in mono {
        stereo_out.push(sample);
        stereo_out.push(sample);
    }
}

/// Cloneable, non-blocking handle for feeding decoded/received [`AudioFrame`]s (from either
/// `"WA"` DirectStream TCP or `W2U 0x07` Gaming UDP) into the single `w2w-ctrl-audio-rx` thread.
#[derive(Clone)]
pub(crate) struct ControllerAudioTx {
    tx: SyncSender<AudioFrame>,
    audio_enabled: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
}

impl ControllerAudioTx {
    pub fn push(&self, frame: AudioFrame) {
        if self.stop_flag.load(Ordering::Acquire) || !self.audio_enabled.load(Ordering::Acquire) {
            return;
        }
        match self.tx.try_send(frame) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// Dedicated Controller real-time audio decode + playback thread (`w2w-ctrl-audio-rx`).
pub(crate) struct ControllerAudioSink {
    tx: Option<SyncSender<AudioFrame>>,
    /// Session-private shutdown flag. NEVER mutate `shared.audio_enabled` on disconnect!
    stop_flag: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ControllerAudioSink {
    pub fn start(shared: Arc<SessionStore>) -> (Self, ControllerAudioTx) {
        let (tx, rx) = mpsc::sync_channel::<AudioFrame>(CTRL_AUDIO_QUEUE_CAPACITY);
        let audio_enabled = Arc::clone(&shared.audio_enabled);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let tx_handle = ControllerAudioTx {
            tx: tx.clone(),
            audio_enabled: Arc::clone(&audio_enabled),
            stop_flag: Arc::clone(&stop_flag),
        };

        let t_shared = Arc::clone(&shared);
        let t_enabled = Arc::clone(&audio_enabled);
        let t_stop = Arc::clone(&stop_flag);

        let thread = thread::Builder::new()
            .name("w2w-ctrl-audio-rx".into())
            .spawn(move || {
                let mut player: Box<dyn AudioPlaybackBackend> = match create_native_audio_player() {
                    Ok(p) => p,
                    Err(err) => {
                        log_warn(
                            "audio",
                            format!("Native audio playback unavailable ({err}), using null-audio"),
                        );
                        Box::new(NullAudioPlayer::new())
                    }
                };
                let backend_name = player.backend_name().to_string();
                let mut last_muted = !t_enabled.load(Ordering::Acquire);
                player.set_muted(last_muted);

                if let Ok(mut c) = t_shared.controller.lock() {
                    c.audio_backend = backend_name.clone();
                    c.audio_enabled = !last_muted;
                }
                log_info(
                    "audio",
                    format!("Controller audio sink ready (backend='{backend_name}')"),
                );

                let adpcm_dec = ImaAdpcmDecoder::new();
                let mut plc = AudioPlc::new();
                let mut last_audio_seq: Option<u32> = None;
                let mut pcm_buf: Vec<i16> = Vec::with_capacity(2048);
                let mut stereo_buf: Vec<i16> = Vec::with_capacity(2048);
                let mut plc_buf: Vec<i16> = Vec::with_capacity(960);
                let mut marked_active = false;
                let mut logged_first_frame = false;
                let mut total_frames: u64 = 0;
                let mut nonzero_frames: u64 = 0;
                let mut window_peak_abs: u16 = 0;
                let mut last_telemetry_log = Instant::now();
                let mut last_decode_err_log: Option<Instant> = None;
                let mut last_play_err_log: Option<Instant> = None;

                while let Ok(frame) = rx.recv() {
                    if t_stop.load(Ordering::Acquire)
                        || t_shared.shutdown_flag.load(Ordering::Relaxed)
                    {
                        break;
                    }
                    let muted = !t_enabled.load(Ordering::Acquire);
                    if muted != last_muted {
                        player.set_muted(muted);
                        last_muted = muted;
                        if muted {
                            plc.reset();
                            last_audio_seq = None;
                        }
                        if let Ok(mut c) = t_shared.controller.lock() {
                            c.audio_active = !muted && marked_active;
                        }
                    }
                    if muted {
                        continue;
                    }

                    let channels = frame.header.channels;
                    let samples_per_ch = frame.header.samples_per_channel as usize;
                    let total_samples = samples_per_ch.saturating_mul(channels as usize);
                    if total_samples == 0 || total_samples > 32_768 {
                        continue;
                    }

                    let decode_res: Result<(), String> = match frame.header.codec {
                        AudioCodec::Adpcm => {
                            if pcm_buf.len() < total_samples {
                                pcm_buf.resize(total_samples, 0);
                            }
                            adpcm_dec
                                .decode_block_into(
                                    channels,
                                    samples_per_ch,
                                    &frame.payload,
                                    &mut pcm_buf[..total_samples],
                                )
                                .map(|_| ())
                                .map_err(|e| e.to_string())
                        }
                        AudioCodec::Pcm16 => {
                            let needed_bytes = total_samples * 2;
                            if frame.payload.len() >= needed_bytes {
                                pcm_buf.clear();
                                for chunk in frame.payload[..needed_bytes].as_chunks::<2>().0 {
                                    pcm_buf.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                                }
                                Ok(())
                            } else {
                                Err(format!(
                                    "PCM16 payload truncated: need {needed_bytes}B, got {}B",
                                    frame.payload.len()
                                ))
                            }
                        }
                        AudioCodec::Opus => Err("Opus codec is unsupported in v1.4".into()),
                    };

                    match decode_res {
                        Ok(()) => {
                            let peak_abs = pcm_peak_abs(&pcm_buf[..total_samples]);
                            total_frames += 1;
                            if peak_abs > 0 {
                                nonzero_frames += 1;
                            }
                            window_peak_abs = window_peak_abs.max(peak_abs);

                            if !logged_first_frame {
                                logged_first_frame = true;
                                last_telemetry_log = Instant::now();
                                log_info(
                                    "audio",
                                    format!(
                                        "First decoded audio frame: seq={} codec={:?} rate={}Hz ch={} samples_per_ch={} payload_len={} peak_abs={} backend='{}'",
                                        frame.header.seq,
                                        frame.header.codec,
                                        frame.header.sample_rate_hz,
                                        channels,
                                        samples_per_ch,
                                        frame.payload.len(),
                                        peak_abs,
                                        backend_name
                                    ),
                                );
                            } else if last_telemetry_log.elapsed() >= AUDIO_TELEMETRY_LOG_INTERVAL {
                                last_telemetry_log = Instant::now();
                                log_info(
                                    "audio",
                                    format!(
                                        "Controller audio telemetry: frames={} nonzero_frames={} window_peak_abs={} frame_samples_per_ch={} payload_len={} backend='{}'",
                                        total_frames,
                                        nonzero_frames,
                                        window_peak_abs,
                                        samples_per_ch,
                                        frame.payload.len(),
                                        backend_name
                                    ),
                                );
                                window_peak_abs = 0;
                            }
                            if !marked_active {
                                marked_active = true;
                                if let Ok(mut c) = t_shared.controller.lock() {
                                    c.audio_active = true;
                                }
                                t_shared.request_ui_repaint();
                            }

                            // Upmix mono -> stereo so 48 kHz stereo playback backends (e.g. WASAPI)
                            // never render mono at 2x speed.
                            let play_slice: &[i16] = if channels == 1 {
                                upmix_mono_to_stereo(&pcm_buf[..total_samples], &mut stereo_buf);
                                &stereo_buf
                            } else {
                                &pcm_buf[..total_samples]
                            };

                            // Seamless Packet Loss Concealment (PLC) for 1..=3 missing packets.
                            if let Some(prev_seq) = last_audio_seq {
                                let seq_delta = frame.header.seq.wrapping_sub(prev_seq);
                                if (2..=4).contains(&seq_delta) {
                                    let missing = (seq_delta - 1) as usize;
                                    let plc_len = play_slice.len().min(w2w_proto::AUDIO_PLC_MAX_SAMPLES);
                                    if plc_len > 0 {
                                        if plc_buf.len() != plc_len {
                                            plc_buf.resize(plc_len, 0);
                                        }
                                        for _ in 0..missing {
                                            plc.conceal_into(&mut plc_buf[..plc_len]);
                                            let _ = player.play_pcm(&plc_buf[..plc_len]);
                                        }
                                    }
                                } else if seq_delta > 4 {
                                    plc.reset();
                                }
                            }
                            last_audio_seq = Some(frame.header.seq);
                            plc.record_good_frame(play_slice);

                            if let Err(err) = player.play_pcm(play_slice) {
                                let should_log = last_play_err_log
                                    .is_none_or(|t| t.elapsed() >= AUDIO_ERR_LOG_INTERVAL);
                                if should_log {
                                    last_play_err_log = Some(Instant::now());
                                    log_warn(
                                        "audio",
                                        format!(
                                            "Controller audio playback error (backend='{backend_name}'): {err}"
                                        ),
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            let should_log = last_decode_err_log
                                .is_none_or(|t| t.elapsed() >= AUDIO_ERR_LOG_INTERVAL);
                            if should_log {
                                last_decode_err_log = Some(Instant::now());
                                log_warn(
                                    "audio",
                                    format!(
                                        "Controller audio decode error (seq={}, codec={:?}, ch={}, samples={}): {err}",
                                        frame.header.seq,
                                        frame.header.codec,
                                        channels,
                                        samples_per_ch
                                    ),
                                );
                            }
                        }
                    }
                }

                if let Ok(mut c) = t_shared.controller.lock() {
                    c.audio_active = false;
                }
                log_info("audio", "Controller audio playback thread stopped");
            })
            .ok();

        (
            Self {
                tx: Some(tx),
                stop_flag,
                thread,
            },
            tx_handle,
        )
    }

    pub fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        // Drop our held sender clone; once all ControllerAudioTx clones drop, recv() returns Err.
        let _ = self.tx.take();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ControllerAudioSink {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.tx.take();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// Build an `AudioConfig` control message reflecting the Controller's current audio preference.
///
/// Sets `frame_duration_ms: 10` (for full v1.3.2 Android compatibility) AND
/// `frame_duration_us: Some(5_000)` when enabled so v1.4.0 Hosts switch to ultra-low-latency 5 ms
/// (`240 samples/ch = 247 B` ADPCM) packets.
pub(crate) fn build_audio_config_msg(enabled: bool) -> ControlMessage {
    ControlMessage::AudioConfig {
        enabled,
        sample_rate_hz: DEFAULT_AUDIO_SAMPLE_RATE,
        channels: DEFAULT_AUDIO_CHANNELS,
        codec: AudioCodec::Adpcm,
        frame_duration_ms: 10,
        frame_duration_us: if enabled { Some(5_000) } else { None },
    }
}

struct QueuedVideoFrame {
    codec: VideoCodec,
    is_keyframe: bool,
    rot_deg: u16,
    width: u16,
    height: u16,
    payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoQueuePush {
    Enqueued,
    Dropped,
    DroppedRequestKeyframe,
}

struct VideoDecodeQueueState {
    queue: VecDeque<QueuedVideoFrame>,
    awaiting_idr: bool,
    last_idr_request: Option<Instant>,
    closed: bool,
}

impl VideoDecodeQueueState {
    fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(CTRL_VIDEO_DECODE_QUEUE_CAPACITY),
            awaiting_idr: false,
            last_idr_request: None,
            closed: false,
        }
    }

    fn push(&mut self, frame: QueuedVideoFrame, now: Instant) -> VideoQueuePush {
        if self.closed {
            return VideoQueuePush::Dropped;
        }
        if frame.is_keyframe {
            if self.awaiting_idr || self.queue.len() >= CTRL_VIDEO_DECODE_QUEUE_CAPACITY {
                self.queue.clear();
                self.awaiting_idr = false;
            }
            self.queue.push_back(frame);
            return VideoQueuePush::Enqueued;
        }

        if self.awaiting_idr {
            return self.maybe_request_idr(now);
        }

        if self.queue.len() >= CTRL_VIDEO_DECODE_QUEUE_CAPACITY {
            // DPB-safe overflow recovery: purge stale non-keyframes, enter `awaiting_idr`,
            // discard incoming P-frames, and emit a rate-limited RequestKeyframe (>= 300ms).
            self.queue.retain(|f| f.is_keyframe);
            self.awaiting_idr = true;
            return self.maybe_request_idr(now);
        }

        self.queue.push_back(frame);
        VideoQueuePush::Enqueued
    }

    fn maybe_request_idr(&mut self, now: Instant) -> VideoQueuePush {
        let allow = self.last_idr_request.is_none_or(|last| {
            now.saturating_duration_since(last) >= CTRL_KEYFRAME_REQUEST_COOLDOWN
        });
        if allow {
            self.last_idr_request = Some(now);
            VideoQueuePush::DroppedRequestKeyframe
        } else {
            VideoQueuePush::Dropped
        }
    }
}

/// Lock-minimal encoded video frame deliverer decoupling RX threads (`w2w-ctrl-udp-rx` /
/// `w2w-ctrl-reader`) from decoding via a dedicated `w2w-ctrl-video-dec` worker thread with a
/// bounded DPB-safe FIFO queue (cap 6), while preserving the Windows D3D11 zero-copy fast path.
pub(crate) struct FrameDeliverer {
    decode_queue: Arc<(Mutex<VideoDecodeQueueState>, Condvar)>,
    rx_bytes_accum: Arc<AtomicUsize>,
    on_request_keyframe: Option<KeyframeRequestFn>,
    decode_thread: Option<JoinHandle<()>>,
    #[cfg(target_os = "windows")]
    d3d11_fps_frames: u32,
    #[cfg(target_os = "windows")]
    d3d11_fps_window_start: Instant,
    #[cfg(target_os = "windows")]
    d3d11_byte_accum: usize,
    #[cfg(target_os = "windows")]
    d3d11_kf_cb_injected: bool,
}

impl FrameDeliverer {
    pub fn new(shared: Arc<SessionStore>, on_request_keyframe: Option<KeyframeRequestFn>) -> Self {
        let decode_queue = Arc::new((Mutex::new(VideoDecodeQueueState::new()), Condvar::new()));
        let rx_bytes_accum = Arc::new(AtomicUsize::new(0));

        let t_queue = Arc::clone(&decode_queue);
        let t_bytes = Arc::clone(&rx_bytes_accum);
        let t_shared = shared;

        let decode_thread = thread::Builder::new()
            .name("w2w-ctrl-video-dec".into())
            .spawn(move || {
                run_ctrl_video_decode_worker(t_shared, t_queue, t_bytes);
            })
            .ok();

        Self {
            decode_queue,
            rx_bytes_accum,
            on_request_keyframe,
            decode_thread,
            #[cfg(target_os = "windows")]
            d3d11_fps_frames: 0,
            #[cfg(target_os = "windows")]
            d3d11_fps_window_start: Instant::now(),
            #[cfg(target_os = "windows")]
            d3d11_byte_accum: 0,
            #[cfg(target_os = "windows")]
            d3d11_kf_cb_injected: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn deliver(
        &mut self,
        shared: &Arc<SessionStore>,
        codec: VideoCodec,
        is_keyframe_flag: bool,
        rot_deg: u16,
        width: u16,
        height: u16,
        payload: &[u8],
    ) {
        let is_kf = is_encoded_keyframe(codec, is_keyframe_flag, payload);

        // Zero-copy fast path: when Windows D3D11 Flip-Model 240Hz viewer is active, feed Annex-B
        // directly to `D3d11GamingViewer` without traversing `w2w-ctrl-video-dec`!
        #[cfg(target_os = "windows")]
        if shared.gaming.d3d11_viewer_active.load(Ordering::Acquire)
            && matches!(codec, VideoCodec::H264 | VideoCodec::Hevc)
        {
            if let Ok(guard) = shared.gaming.d3d11_viewer.read() {
                if let Some(viewer) = guard.as_ref() {
                    if !self.d3d11_kf_cb_injected {
                        if let Some(cb) = self.on_request_keyframe.as_ref() {
                            viewer.set_on_request_keyframe(Arc::clone(cb));
                            self.d3d11_kf_cb_injected = true;
                        }
                    }
                    self.d3d11_byte_accum += payload.len();
                    let (eff_rot, content_rect) = shared
                        .controller
                        .lock()
                        .ok()
                        .and_then(|c| c.remote_display_info)
                        .map(|d| {
                            (
                                d.rotation_deg,
                                [
                                    d.content_left,
                                    d.content_top,
                                    d.content_right,
                                    d.content_bottom,
                                ],
                            )
                        })
                        .unwrap_or((rot_deg, [0.0, 0.0, 1.0, 1.0]));
                    viewer.push_encoded_frame(crate::gpu_win::ViewerEncodedFrame {
                        codec,
                        is_keyframe: is_kf,
                        width,
                        height,
                        rotation_deg: eff_rot,
                        content_rect,
                        payload: payload.to_vec(),
                    });
                    self.d3d11_fps_frames += 1;
                    let elapsed = self.d3d11_fps_window_start.elapsed().as_secs_f32();
                    if elapsed >= 0.8 {
                        let fps = viewer
                            .presented_fps()
                            .max(self.d3d11_fps_frames as f32 / elapsed);
                        let kbps = (self.d3d11_byte_accum as f32 * 8.0 / 1000.0) / elapsed;
                        let clabel = codec_display_name(codec);
                        let res = (width as u32, height as u32);
                        let mut c = shared.controller.lock().unwrap();
                        c.fps = fps;
                        c.bitrate_kbps = kbps;
                        c.resolution = res;
                        c.codec_label = clabel.into();
                        self.d3d11_fps_frames = 0;
                        self.d3d11_byte_accum = 0;
                        self.d3d11_fps_window_start = Instant::now();
                    }
                    return;
                }
            }
        }
        #[cfg(target_os = "windows")]
        {
            self.d3d11_kf_cb_injected = false;
        }
        #[cfg(not(target_os = "windows"))]
        let _ = shared;

        self.rx_bytes_accum
            .fetch_add(payload.len(), Ordering::Relaxed);

        let frame = QueuedVideoFrame {
            codec,
            is_keyframe: is_kf,
            rot_deg,
            width,
            height,
            payload: payload.to_vec(),
        };

        let outcome = {
            let (lock, cv) = &*self.decode_queue;
            if let Ok(mut st) = lock.lock() {
                let res = st.push(frame, Instant::now());
                if res == VideoQueuePush::Enqueued {
                    cv.notify_one();
                }
                res
            } else {
                VideoQueuePush::Dropped
            }
        };

        if outcome == VideoQueuePush::DroppedRequestKeyframe {
            if let Some(cb) = self.on_request_keyframe.as_ref() {
                cb();
            }
        }
    }
}

impl Drop for FrameDeliverer {
    fn drop(&mut self) {
        let (lock, cv) = &*self.decode_queue;
        if let Ok(mut st) = lock.lock() {
            st.closed = true;
            st.queue.clear();
            cv.notify_all();
        }
        if let Some(h) = self.decode_thread.take() {
            let _ = h.join();
        }
    }
}

fn run_ctrl_video_decode_worker(
    shared: Arc<SessionStore>,
    decode_queue: Arc<(Mutex<VideoDecodeQueueState>, Condvar)>,
    rx_bytes_accum: Arc<AtomicUsize>,
) {
    let mut decoder = AutoVideoDecoder::new();
    let mut frame_seq: u64 = 0;
    let mut fps_frames: u32 = 0;
    let mut fps_window_start = Instant::now();
    let mut last_resolution: (u32, u32) = (0, 0);
    let mut last_codec_label: &'static str = "";

    loop {
        let next_frame = {
            let (lock, cv) = &*decode_queue;
            let Ok(mut st) = lock.lock() else {
                break;
            };
            loop {
                if let Some(f) = st.queue.pop_front() {
                    break Some(f);
                }
                if st.closed || shared.shutdown_flag.load(Ordering::Relaxed) {
                    break None;
                }
                let Ok(guard) = cv.wait(st) else {
                    return;
                };
                st = guard;
            }
        };

        let Some(frame) = next_frame else {
            break;
        };
        if shared.shutdown_flag.load(Ordering::Relaxed) {
            break;
        }

        let media = MediaFrame {
            header: MediaFrameHeader {
                codec: frame.codec,
                flags: if frame.is_keyframe {
                    FRAME_FLAG_KEYFRAME
                } else {
                    0
                },
                width: frame.width,
                height: frame.height,
                seq: (frame_seq as u32).wrapping_add(1),
                timestamp_ms: now_unix_ms(),
                payload_len: frame.payload.len() as u32,
            },
            payload: frame.payload,
        };

        if let Ok(Some(decoded)) = decoder.decode(&media) {
            frame_seq += 1;
            fps_frames += 1;
            let w = decoded.width;
            let h = decoded.height;
            *shared.latest_frame.lock().unwrap() = Some(Arc::new(DecodedRemoteFrame {
                seq: frame_seq,
                width: w,
                height: h,
                rotation_deg: frame.rot_deg,
                codec: frame.codec,
                rgba: decoded.rgba,
            }));

            let clabel = codec_display_name(frame.codec);
            let elapsed = fps_window_start.elapsed().as_secs_f32();
            if elapsed >= 0.8 {
                let fps = fps_frames as f32 / elapsed;
                let bytes = rx_bytes_accum.swap(0, Ordering::Relaxed);
                let kbps = (bytes as f32 * 8.0 / 1000.0) / elapsed;
                let mut c = shared.controller.lock().unwrap();
                c.fps = fps;
                if kbps > 0.0 {
                    c.bitrate_kbps = kbps;
                }
                c.resolution = (w, h);
                c.codec_label = clabel.into();
                last_resolution = (w, h);
                last_codec_label = clabel;
                fps_frames = 0;
                fps_window_start = Instant::now();
            } else if last_resolution != (w, h) || last_codec_label != clabel {
                let mut c = shared.controller.lock().unwrap();
                c.resolution = (w, h);
                c.codec_label = clabel.into();
                last_resolution = (w, h);
                last_codec_label = clabel;
            }
            shared.request_ui_repaint();
        }
    }
}

pub(crate) struct PendingCtrlGamingOffer {
    pub keypair: GamingKeypair,
    pub socket: GamingUdpSocket,
    pub peer_ip: IpAddr,
}

pub(crate) fn local_preferred_gaming_codec() -> VideoCodec {
    #[cfg(target_os = "windows")]
    {
        if crate::gpu_win::probe_hw_video_capabilities().hevc_hw_dec {
            return VideoCodec::Hevc;
        }
    }
    VideoCodec::H264
}

pub(crate) fn prepare_ctrl_gaming_offer(
    shared: &SessionStore,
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
        target_fps: local_hz.clamp(60, 360),
        target_bitrate_kbps: 30_000,
        gaming_mode: shared.gaming.enabled.load(Ordering::Relaxed),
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

/// Spawn a one-shot background thread (`w2w-ctrl-udp-probe`) to complete the 1000 ms UDP
/// reachability probe and install [`CtrlGamingUdpChannel`] without ever blocking the control plane.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_ctrl_gaming_accept(
    shared: Arc<SessionStore>,
    pending: PendingCtrlGamingOffer,
    sas_code: String,
    host_udp_port: u16,
    host_pub_b64: String,
    selected_codec: VideoCodec,
    accepted_fps: u16,
    last_rx_ms: Option<Arc<AtomicU64>>,
    audio_tx: ControllerAudioTx,
    udp_channel_holder: Arc<Mutex<Option<CtrlGamingUdpChannel>>>,
    session_closed: Arc<AtomicBool>,
    on_request_keyframe: Option<KeyframeRequestFn>,
) {
    let _ = thread::Builder::new()
        .name("w2w-ctrl-udp-probe".into())
        .spawn(move || {
            let Ok((shared_secret, host_pub_sec1)) =
                pending.keypair.diffie_hellman_b64(&host_pub_b64)
            else {
                log_warn("gaming_udp", "Controller DH key exchange failed for GamingChannelAccept");
                return;
            };
            let keys = derive_gaming_keys(
                &shared_secret,
                &sas_code,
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
                CTRL_UDP_PROBE_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    log_warn(
                        "gaming_udp",
                        format!(
                            "Controller UDP probe to {host_udp_addr} failed ({e}); keeping reliable TCP/WebRTC stream"
                        ),
                    );
                    return;
                }
            };

            if session_closed.load(Ordering::Acquire) || shared.shutdown_flag.load(Ordering::Relaxed)
            {
                return;
            }

            let cb_shared = Arc::clone(&shared);
            let mut deliverer = FrameDeliverer::new(Arc::clone(&shared), on_request_keyframe);

            let Ok(mut chan) = CtrlGamingUdpChannel::start(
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
                    let is_kf = (meta.flags & FRAME_FLAG_KEYFRAME) != 0;
                    deliverer.deliver(
                        &cb_shared,
                        codec,
                        is_kf,
                        rot_deg,
                        meta.width,
                        meta.height,
                        bytes,
                    );
                },
                move |audio_frame| {
                    audio_tx.push(audio_frame);
                },
            ) else {
                return;
            };

            let input_tx = chan.input_tx();
            let prev_or_aborted = {
                let Ok(mut guard) = udp_channel_holder.lock() else {
                    chan.shutdown();
                    return;
                };
                if session_closed.load(Ordering::Acquire)
                    || shared.shutdown_flag.load(Ordering::Relaxed)
                {
                    drop(guard);
                    chan.shutdown();
                    return;
                }
                guard.replace(chan)
            };
            if let Some(mut old) = prev_or_aborted {
                old.shutdown();
            }

            shared.gaming.set_ctrl_udp_input_tx(Some(input_tx));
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
            shared.update_lan_discovery_pause();
            shared.request_ui_repaint();
            log_info(
                "gaming_udp",
                format!(
                    "Controller Gaming UDP channel active with {host_udp_addr} (rtt={rtt_us}us, codec={selected_codec:?}, fps={accepted_fps})"
                ),
            );
        });
}

/// Outcome of processing one inbound [`ControlMessage`] inside [`ControllerSessionCore`].
pub(crate) enum ControlOutcome {
    Continue,
    Approved,
    Disconnected(String),
    Rejected,
}

/// Shared control-plane state machine eliminating duplication between DirectStream and WebRTC.
pub(crate) struct ControllerSessionCore {
    pub remote_name: String,
    pub remote_platform: Option<Platform>,
    pub remote_addr: String,
    pub transport_label: String,
    pub sas_code: String,
    pub peer_ip: Option<IpAddr>,
    pub pending_offer: Option<PendingCtrlGamingOffer>,
    pub udp_channel_holder: Arc<Mutex<Option<CtrlGamingUdpChannel>>>,
    pub session_closed: Arc<AtomicBool>,
    pub on_request_keyframe: Option<KeyframeRequestFn>,
}

impl ControllerSessionCore {
    pub fn handle_control(
        &mut self,
        shared: &Arc<SessionStore>,
        sink: &mut dyn ControllerControlSink,
        last_rx_ms: Option<Arc<AtomicU64>>,
        audio_tx: &ControllerAudioTx,
        msg: ControlMessage,
    ) -> ControlOutcome {
        match msg {
            ControlMessage::AuthDecision {
                accepted,
                reason,
                caps,
            } => {
                if accepted {
                    let effective_caps = local_capabilities() & caps;
                    log_info(
                        "connect",
                        format!(
                            "Host approved session with '{}' via {} (SAS {}, peer_caps=0x{:X}, eff=0x{:X})",
                            self.remote_name,
                            self.transport_label,
                            self.sas_code,
                            caps,
                            effective_caps
                        ),
                    );
                    {
                        let mut c = shared.controller.lock().unwrap();
                        c.phase = ControllerPhase::Connected;
                        c.gaming_mode = shared.gaming.enabled.load(Ordering::Relaxed);
                        c.audio_enabled = shared.audio_enabled.load(Ordering::Acquire);
                        c.status_text =
                            format!("Connected to {} (SAS {})", self.remote_name, self.sas_code);
                    }
                    shared.update_lan_discovery_pause();
                    shared.request_ui_repaint();

                    let _ = sink.send_control(&local_display_capabilities_msg());
                    if (effective_caps & CAP_UDP_MEDIA) != 0 {
                        if let Some(pip) = self.peer_ip {
                            if let Some((offer_state, offer_msg)) =
                                prepare_ctrl_gaming_offer(shared, pip)
                            {
                                self.pending_offer = Some(offer_state);
                                let _ = sink.send_control(&offer_msg);
                            }
                        }
                    }
                    if (effective_caps & CAP_AUDIO) != 0 {
                        let audio_on = shared.audio_enabled.load(Ordering::Acquire);
                        let _ = sink.send_control(&build_audio_config_msg(audio_on));
                    }
                    if (effective_caps & CAP_KEYFRAME_REQUEST) != 0 {
                        let _ = sink.send_control(&ControlMessage::RequestKeyframe);
                    }
                    ControlOutcome::Approved
                } else {
                    let msg_text = reason.unwrap_or_else(|| "Host declined the request".into());
                    log_warn(
                        "connect",
                        format!(
                            "Host rejected session with '{}': {msg_text}",
                            self.remote_name
                        ),
                    );
                    set_controller_failure(
                        shared,
                        self.remote_platform,
                        &self.remote_addr,
                        &msg_text,
                    );
                    ControlOutcome::Rejected
                }
            }
            ControlMessage::Ping { seq, sent_ms } => {
                let _ = sink.send_control(&ControlMessage::Pong {
                    seq,
                    echoed_ms: sent_ms,
                });
                ControlOutcome::Continue
            }
            ControlMessage::Pong { echoed_ms, .. } => {
                let rtt = now_unix_ms().saturating_sub(echoed_ms).min(u32::MAX as u64) as u32;
                shared.controller.lock().unwrap().rtt_ms = Some(rtt);
                shared.request_ui_repaint();
                ControlOutcome::Continue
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
                shared.controller.lock().unwrap().remote_display_info = Some(RemoteDisplayInfo {
                    width,
                    height,
                    rotation_deg,
                    content_left,
                    content_top,
                    content_right,
                    content_bottom,
                });
                shared.request_ui_repaint();
                ControlOutcome::Continue
            }
            ControlMessage::GamingChannelAccept {
                udp_port,
                pubkey_sec1_b64,
                selected_codec,
                accepted_fps,
                accepted,
            } => {
                if accepted {
                    if let Some(offer_state) = self.pending_offer.take() {
                        spawn_ctrl_gaming_accept(
                            Arc::clone(shared),
                            offer_state,
                            self.sas_code.clone(),
                            udp_port,
                            pubkey_sec1_b64,
                            selected_codec,
                            accepted_fps,
                            last_rx_ms,
                            audio_tx.clone(),
                            Arc::clone(&self.udp_channel_holder),
                            Arc::clone(&self.session_closed),
                            self.on_request_keyframe.clone(),
                        );
                    }
                } else {
                    self.pending_offer = None;
                }
                ControlOutcome::Continue
            }
            ControlMessage::Disconnect { reason } => {
                ControlOutcome::Disconnected(format!("Host ended session: {reason}"))
            }
            _ => ControlOutcome::Continue,
        }
    }
}

pub(crate) fn set_controller_failure(
    shared: &Arc<SessionStore>,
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
    shared.request_ui_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_queued(is_keyframe: bool, tag: u8) -> QueuedVideoFrame {
        QueuedVideoFrame {
            codec: VideoCodec::H264,
            is_keyframe,
            rot_deg: 0,
            width: 1920,
            height: 1080,
            payload: vec![tag],
        }
    }

    #[test]
    fn video_decode_queue_dpb_safe_overflow_drops_p_frames_and_recovers_on_idr() {
        let mut q = VideoDecodeQueueState::new();
        let t0 = Instant::now();

        assert_eq!(q.push(mk_queued(true, 1), t0), VideoQueuePush::Enqueued);
        for i in 2..=6u8 {
            assert_eq!(q.push(mk_queued(false, i), t0), VideoQueuePush::Enqueued);
        }
        assert_eq!(q.queue.len(), CTRL_VIDEO_DECODE_QUEUE_CAPACITY);

        // Overflow on P-frame must purge stale non-keyframes, enter awaiting_idr, and request IDR.
        assert_eq!(
            q.push(mk_queued(false, 7), t0),
            VideoQueuePush::DroppedRequestKeyframe
        );
        assert!(q.awaiting_idr);
        assert!(q.queue.iter().all(|f| f.is_keyframe));

        // Subsequent P-frame within 300ms cooldown is silently dropped.
        assert_eq!(
            q.push(mk_queued(false, 8), t0 + Duration::from_millis(120)),
            VideoQueuePush::Dropped
        );
        // After >= 300ms, another P-frame triggers a rate-limited keyframe request.
        assert_eq!(
            q.push(mk_queued(false, 9), t0 + Duration::from_millis(320)),
            VideoQueuePush::DroppedRequestKeyframe
        );

        // Fresh IDR resets awaiting_idr and replaces stale buffered frames.
        assert_eq!(
            q.push(mk_queued(true, 10), t0 + Duration::from_millis(330)),
            VideoQueuePush::Enqueued
        );
        assert!(!q.awaiting_idr);
        assert_eq!(q.queue.len(), 1);
        assert_eq!(q.queue.pop_front().unwrap().payload, vec![10]);

        // P-frame after IDR flows normally.
        assert_eq!(
            q.push(mk_queued(false, 11), t0 + Duration::from_millis(335)),
            VideoQueuePush::Enqueued
        );
        assert_eq!(q.queue.pop_front().unwrap().payload, vec![11]);
    }

    #[test]
    fn controller_audio_sink_shutdown_preserves_shared_audio_enabled() {
        use crate::session::state::NetworkSnapshot;
        let profile = NetworkProfile {
            platform: Platform::current(),
            has_lan_ipv4: true,
            has_global_ipv6: false,
            overlay_ips: Vec::new(),
            nat_type: NatType::Unknown,
            is_cellular: false,
            public_endpoints: Vec::new(),
        };
        let preflight = w2w_core::diagnose_single_endpoint(&profile);
        let shared = Arc::new(SessionStore::new(NetworkSnapshot {
            device_id: "test-dev".into(),
            device_name: "test".into(),
            platform: Platform::current(),
            interfaces: Vec::new(),
            profile,
            preflight_diagnostic: preflight,
            peers: Vec::new(),
            stun_probing: false,
        }));
        assert!(shared.audio_enabled.load(Ordering::Acquire));

        let (mut sink, tx) = ControllerAudioSink::start(Arc::clone(&shared));
        drop(tx);
        sink.shutdown();

        // Regression test for Bug A: disconnecting a Controller session MUST NOT
        // permanently mute future sessions!
        assert!(
            shared.audio_enabled.load(Ordering::Acquire),
            "ControllerAudioSink::shutdown must NOT clear shared.audio_enabled"
        );
    }

    #[test]
    fn pcm_peak_abs_handles_silence_signal_and_i16_min() {
        assert_eq!(pcm_peak_abs(&[]), 0);
        assert_eq!(pcm_peak_abs(&[0, 0, 0, 0]), 0);
        assert_eq!(pcm_peak_abs(&[-120, 45, 310, -299]), 310);
        assert_eq!(pcm_peak_abs(&[i16::MAX, -100]), 32_767);
        assert_eq!(pcm_peak_abs(&[0, i16::MIN, i16::MAX]), 32_768);
    }

    #[test]
    fn mono_to_stereo_upmix_duplicates_each_sample() {
        let mono = [100i16, -200, 32767, -32768];
        let mut stereo = Vec::new();
        upmix_mono_to_stereo(&mono, &mut stereo);
        assert_eq!(
            stereo,
            vec![100, 100, -200, -200, 32767, 32767, -32768, -32768]
        );
    }

    #[test]
    fn build_audio_config_advertises_5ms_and_keeps_v13_compat() {
        let on = build_audio_config_msg(true);
        assert!(on.validate().is_ok());
        match on {
            ControlMessage::AudioConfig {
                enabled,
                frame_duration_ms,
                frame_duration_us,
                ..
            } => {
                assert!(enabled);
                assert_eq!(frame_duration_ms, 10);
                assert_eq!(frame_duration_us, Some(5_000));
            }
            other => panic!("expected AudioConfig, got {other:?}"),
        }

        let off = build_audio_config_msg(false);
        assert!(off.validate().is_ok());
        match off {
            ControlMessage::AudioConfig {
                enabled,
                frame_duration_us,
                ..
            } => {
                assert!(!enabled);
                assert_eq!(frame_duration_us, None);
            }
            other => panic!("expected AudioConfig, got {other:?}"),
        }
    }
}

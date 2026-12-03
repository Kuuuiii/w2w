//! Dedicated Pure-D3D11 Flip-Model 360Hz Fullscreen Gaming Window + Win32 Raw Input + Pointer Lock
//! + Zero-DWM Embedded Telemetry HUD (`Ctrl+Alt+Shift+O`).
//!
//! Runs on its own dedicated native Win32 thread (registered with Windows MMCSS `"Games"`) while
//! `egui` repainting is suspended to 0 Hz.

mod hud;
mod presenter;
mod window;

use std::cell::Cell;
use std::collections::VecDeque;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_proto::{GamingInputPacket, VideoCodec};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MsgWaitForMultipleObjects, PostMessageW, QS_ALLINPUT,
};

pub use self::hud::{HudTelemetrySnapshot, HUD_VRAM_BYTES};
use self::presenter::{D3d11Presenter, PresentedViewport};
use self::window::{
    attach_state_and_register_raw_input, create_borderless_window, create_shortcut_osd_window,
    destroy_osd_window, detach_and_destroy_window, pump_messages, ViewerWindowState,
    SHORTCUT_OSD_TEXT, WM_APP_CLOSE_VIEWER, WM_APP_NEW_FRAME,
};
use crate::codec::is_encoded_keyframe;
use crate::gpu_win::mf_decoder::{DecodedVramFrame, MfHwDecoder};
use crate::logger::{log_error, log_info, log_warn};
use crate::platform::enter_gaming_mmcss;
use crate::win_com::d3d11::create_d3d11_video_device;

/// Bounded FIFO capacity for encoded frames queued into the D3D11 Flip-Model viewer thread.
const D3D11_VIEWER_QUEUE_CAPACITY: usize = 6;

/// Minimum interval between `RequestKeyframe` callbacks emitted on DPB-safe queue overflow.
const D3D11_KEYFRAME_REQUEST_COOLDOWN: Duration = Duration::from_millis(300);

/// Callback invoked when the D3D11 viewer drops non-keyframes due to queue overflow and needs an IDR.
pub type KeyframeRequestCallback = Arc<dyn Fn() + Send + Sync>;

/// Lock-free shared telemetry atomics feeding the Zero-DWM Embedded D3D11 HUD.
#[derive(Default)]
struct SharedViewerTelemetry {
    host_cap_us: AtomicU16,
    host_enc_us: AtomicU16,
    host_queue_us: AtomicU16,
    net_rtt_ms: AtomicU32,
    bitrate_kbps: AtomicU32,
    loss_permille: AtomicU16,
}

impl SharedViewerTelemetry {
    fn snapshot(&self, dec_us: u16, pres_us: u16, fps_x10: u32) -> HudTelemetrySnapshot {
        HudTelemetrySnapshot {
            cap_us: self.host_cap_us.load(Ordering::Relaxed),
            enc_us: self.host_enc_us.load(Ordering::Relaxed),
            host_queue_us: self.host_queue_us.load(Ordering::Relaxed),
            net_rtt_ms: self.net_rtt_ms.load(Ordering::Relaxed),
            dec_us,
            pres_us,
            fps_x10,
            bitrate_kbps: self.bitrate_kbps.load(Ordering::Relaxed),
            loss_permille: self.loss_permille.load(Ordering::Relaxed),
        }
    }
}

/// RAII Win32 auto-reset Event handle for sub-millisecond wakeup of `MsgWaitForMultipleObjects`.
struct WinEventHandle {
    raw: HANDLE,
}

// SAFETY: Win32 kernel Event `HANDLE`s are thread-safe to signal via `SetEvent` from any thread
// and are closed exactly once in `Drop` after all `Arc<WinEventHandle>` clones are released.
unsafe impl Send for WinEventHandle {}
// SAFETY: `SetEvent` on a live kernel Event `HANDLE` is documented thread-safe for concurrent callers.
unsafe impl Sync for WinEventHandle {}

impl WinEventHandle {
    fn new_auto_reset() -> Option<Self> {
        // SAFETY: Passing null security attributes, manual-reset = FALSE (auto-reset),
        // initial state = FALSE, and null name creates a private kernel Event object.
        let raw = unsafe { CreateEventW(null(), 0, 0, null()) };
        if raw.is_null() {
            None
        } else {
            Some(Self { raw })
        }
    }

    fn signal(&self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` is a live Event `HANDLE` owned by this `WinEventHandle`.
            unsafe {
                let _ = SetEvent(self.raw);
            }
        }
    }

    fn raw(&self) -> HANDLE {
        self.raw
    }
}

impl Drop for WinEventHandle {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` is closed once on final `Arc` drop and immediately nulled.
            unsafe {
                let _ = CloseHandle(self.raw);
            }
            self.raw = null_mut();
        }
    }
}

/// Encoded video access unit queued into the dedicated D3D11 Flip-Model viewer thread.
pub struct ViewerEncodedFrame {
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub width: u16,
    pub height: u16,
    pub rotation_deg: u16,
    pub content_rect: [f32; 4],
    pub payload: Vec<u8>,
}

/// Bounded DPB-safe FIFO queue preventing single-slot overwrites from corrupting inter-frame
/// H.264/HEVC references.
struct ViewerFrameQueue {
    frames: VecDeque<ViewerEncodedFrame>,
    awaiting_idr: bool,
    last_idr_request: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerQueuePush {
    Enqueued,
    Dropped,
    DroppedRequestKeyframe,
}

impl ViewerFrameQueue {
    fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(D3D11_VIEWER_QUEUE_CAPACITY),
            awaiting_idr: false,
            last_idr_request: None,
        }
    }

    fn push(&mut self, mut frame: ViewerEncodedFrame, now: Instant) -> ViewerQueuePush {
        let is_kf = is_encoded_keyframe(frame.codec, frame.is_keyframe, &frame.payload);
        frame.is_keyframe = is_kf;

        if is_kf {
            if self.awaiting_idr || self.frames.len() >= D3D11_VIEWER_QUEUE_CAPACITY {
                self.frames.clear();
                self.awaiting_idr = false;
            }
            self.frames.push_back(frame);
            return ViewerQueuePush::Enqueued;
        }

        if self.awaiting_idr {
            return self.maybe_rate_limited_kf_request(now);
        }

        if self.frames.len() >= D3D11_VIEWER_QUEUE_CAPACITY {
            // DPB-safe overflow handling: purge stale non-keyframes and enter `awaiting_idr`
            // so the HW decoder NEVER consumes a P-frame with missing reference pictures.
            self.frames.retain(|f| f.is_keyframe);
            self.awaiting_idr = true;
            return self.maybe_rate_limited_kf_request(now);
        }

        self.frames.push_back(frame);
        ViewerQueuePush::Enqueued
    }

    fn maybe_rate_limited_kf_request(&mut self, now: Instant) -> ViewerQueuePush {
        let allow = self.last_idr_request.is_none_or(|last| {
            now.saturating_duration_since(last) >= D3D11_KEYFRAME_REQUEST_COOLDOWN
        });
        if allow {
            self.last_idr_request = Some(now);
            ViewerQueuePush::DroppedRequestKeyframe
        } else {
            ViewerQueuePush::Dropped
        }
    }

    /// Drain all currently queued frames in FIFO order for Decode-All / Present-Latest.
    fn drain_batch(&mut self, dst: &mut Vec<ViewerEncodedFrame>) {
        dst.clear();
        while let Some(f) = self.frames.pop_front() {
            dst.push(f);
        }
    }
}

/// Thread-safe (`Send + Sync`) handle to a running Pure-D3D11 360Hz Fullscreen Gaming Viewer.
/// Holds zero COM pointers; communicates with the dedicated Win32 thread via lock-free atomics
/// and a DPB-safe bounded FIFO queue + Win32 auto-reset Event.
pub struct D3d11GamingViewer {
    frame_queue: Arc<Mutex<ViewerFrameQueue>>,
    on_request_keyframe: Arc<RwLock<Option<KeyframeRequestCallback>>>,
    new_frame_event: Option<Arc<WinEventHandle>>,
    hwnd_raw: Arc<AtomicUsize>,
    /// Per-instance lifecycle flag so dropping an already-closed viewer can never clobber a
    /// newly spawned replacement viewer sharing `shared_active`.
    instance_active: Arc<AtomicBool>,
    shared_active: Arc<AtomicBool>,
    pointer_locked: Arc<AtomicBool>,
    presented_fps_x10: Arc<AtomicU32>,
    telemetry: Arc<SharedViewerTelemetry>,
    thread: Option<JoinHandle<()>>,
}

impl D3d11GamingViewer {
    /// Launch a dedicated borderless fullscreen D3D11 Flip-Model 360Hz viewer window on its own thread.
    ///
    /// - Sets `active_flag` to `true` while open (`egui` suspends repainting to 0 Hz).
    /// - Dispatches 1000Hz+ coalesced Win32 Raw Input directly through `on_input`.
    pub fn spawn<F>(
        title: String,
        active_flag: Arc<AtomicBool>,
        on_input: F,
    ) -> Result<Self, String>
    where
        F: Fn(GamingInputPacket) + Send + Sync + 'static,
    {
        let frame_queue = Arc::new(Mutex::new(ViewerFrameQueue::new()));
        let on_request_keyframe: Arc<RwLock<Option<KeyframeRequestCallback>>> =
            Arc::new(RwLock::new(None));
        let new_frame_event = WinEventHandle::new_auto_reset().map(Arc::new);
        let hwnd_raw = Arc::new(AtomicUsize::new(0));
        let instance_active = Arc::new(AtomicBool::new(true));
        let pointer_locked = Arc::new(AtomicBool::new(false));
        let presented_fps_x10 = Arc::new(AtomicU32::new(0));
        let telemetry = Arc::new(SharedViewerTelemetry::default());

        active_flag.store(true, Ordering::Release);

        let t_queue = Arc::clone(&frame_queue);
        let t_event = new_frame_event.clone();
        let t_hwnd = Arc::clone(&hwnd_raw);
        let t_instance_active = Arc::clone(&instance_active);
        let t_shared_active = Arc::clone(&active_flag);
        let t_locked = Arc::clone(&pointer_locked);
        let t_fps = Arc::clone(&presented_fps_x10);
        let t_tel = Arc::clone(&telemetry);
        let input_cb: Arc<dyn Fn(GamingInputPacket) + Send + Sync> = Arc::new(on_input);

        let handle = thread::Builder::new()
            .name("w2w-d3d11-viewer".into())
            .spawn(move || {
                let _mmcss = enter_gaming_mmcss();
                crate::platform::set_gaming_thread_priority(false);
                if let Err(err) = run_d3d11_viewer_thread(
                    &title,
                    t_queue,
                    t_event,
                    t_hwnd,
                    Arc::clone(&t_instance_active),
                    t_locked,
                    t_fps,
                    t_tel,
                    input_cb,
                ) {
                    log_error(
                        "gpu_win",
                        format!("D3D11 Gaming Viewer exited with error: {err}"),
                    );
                }
                if t_instance_active.swap(false, Ordering::AcqRel) {
                    t_shared_active.store(false, Ordering::Release);
                }
            })
            .map_err(|e| format!("failed to spawn D3D11 viewer thread: {e}"))?;

        Ok(Self {
            frame_queue,
            on_request_keyframe,
            new_frame_event,
            hwnd_raw,
            instance_active,
            shared_active: active_flag,
            pointer_locked,
            presented_fps_x10,
            telemetry,
            thread: Some(handle),
        })
    }

    /// Register or replace the callback used to request an IDR keyframe after a DPB-safe overflow drop.
    pub fn set_on_request_keyframe(&self, cb: KeyframeRequestCallback) {
        if let Ok(mut guard) = self.on_request_keyframe.write() {
            *guard = Some(cb);
        }
    }

    /// Update live Host & link telemetry displayed by the Zero-DWM Embedded HUD (`Ctrl+Alt+Shift+O`).
    pub fn update_link_telemetry(
        &self,
        host_cap_us: u16,
        host_enc_us: u16,
        host_queue_us: u16,
        net_rtt_ms: u32,
        bitrate_kbps: u32,
        loss_permille: u16,
    ) {
        self.telemetry
            .host_cap_us
            .store(host_cap_us, Ordering::Relaxed);
        self.telemetry
            .host_enc_us
            .store(host_enc_us, Ordering::Relaxed);
        self.telemetry
            .host_queue_us
            .store(host_queue_us, Ordering::Relaxed);
        self.telemetry
            .net_rtt_ms
            .store(net_rtt_ms, Ordering::Relaxed);
        self.telemetry
            .bitrate_kbps
            .store(bitrate_kbps, Ordering::Relaxed);
        self.telemetry
            .loss_permille
            .store(loss_permille, Ordering::Relaxed);
    }

    pub fn is_active(&self) -> bool {
        self.instance_active.load(Ordering::Acquire)
    }

    pub fn is_pointer_locked(&self) -> bool {
        self.pointer_locked.load(Ordering::Acquire)
    }

    pub fn presented_fps(&self) -> f32 {
        self.presented_fps_x10.load(Ordering::Relaxed) as f32 / 10.0
    }

    /// Push a freshly received compressed Annex-B frame (H.264 / HEVC) into the viewer's bounded
    /// DPB-safe FIFO queue and immediately wake `MsgWaitForMultipleObjects` with sub-millisecond lag.
    pub fn push_encoded_frame(&self, frame: ViewerEncodedFrame) {
        if !self.is_active() {
            return;
        }
        let outcome = match self.frame_queue.lock() {
            Ok(mut guard) => guard.push(frame, Instant::now()),
            Err(_) => return,
        };
        match outcome {
            ViewerQueuePush::Enqueued => {
                if let Some(ev) = self.new_frame_event.as_ref() {
                    ev.signal();
                }
                let raw = self.hwnd_raw.load(Ordering::Acquire);
                if raw != 0 {
                    // SAFETY: `PostMessageW` is thread-safe and ignores stale HWNDs gracefully.
                    unsafe {
                        let _ = PostMessageW(raw as HWND, WM_APP_NEW_FRAME, 0, 0);
                    }
                }
            }
            ViewerQueuePush::DroppedRequestKeyframe => {
                if let Ok(guard) = self.on_request_keyframe.read() {
                    if let Some(cb) = guard.as_ref() {
                        cb();
                    }
                }
            }
            ViewerQueuePush::Dropped => {}
        }
    }

    /// Close the D3D11 gaming window cleanly and restore cursor state.
    pub fn close(&mut self) {
        let was_active = self.instance_active.swap(false, Ordering::AcqRel);
        if was_active {
            if let Some(ev) = self.new_frame_event.as_ref() {
                ev.signal();
            }
            let raw = self.hwnd_raw.load(Ordering::Acquire);
            if raw != 0 {
                // SAFETY: `PostMessageW` is thread-safe and requests graceful close on viewer thread.
                unsafe {
                    let _ = PostMessageW(raw as HWND, WM_APP_CLOSE_VIEWER, 0, 0);
                }
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if was_active {
            self.shared_active.store(false, Ordering::Release);
        }
    }
}

impl Drop for D3d11GamingViewer {
    fn drop(&mut self) {
        self.close();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_d3d11_viewer_thread(
    title: &str,
    frame_queue: Arc<Mutex<ViewerFrameQueue>>,
    new_frame_event: Option<Arc<WinEventHandle>>,
    hwnd_out: Arc<AtomicUsize>,
    active: Arc<AtomicBool>,
    pointer_locked_atomic: Arc<AtomicBool>,
    presented_fps_x10: Arc<AtomicU32>,
    telemetry: Arc<SharedViewerTelemetry>,
    on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
) -> Result<(), String> {
    let (hwnd, screen_w, screen_h, mon_rc) = create_borderless_window(title)?;
    let shared_viewport = Rc::new(Cell::new(PresentedViewport::full_window(
        screen_w, screen_h,
    )));

    let mut wnd_state = Box::new(ViewerWindowState::new(
        hwnd,
        title.to_string(),
        pointer_locked_atomic,
        Rc::clone(&shared_viewport),
        on_input,
    ));
    attach_state_and_register_raw_input(hwnd, &mut wnd_state);
    hwnd_out.store(hwnd as usize, Ordering::Release);

    let mut osd_hwnd = create_shortcut_osd_window(mon_rc, SHORTCUT_OSD_TEXT);
    let osd_deadline = Instant::now() + Duration::from_secs(3);

    let (device, context) = create_d3d11_video_device()?;
    let mut presenter = D3d11Presenter::new(
        device.clone(),
        context.clone(),
        hwnd,
        screen_w,
        screen_h,
        shared_viewport,
    )?;
    let mut decoder: Option<MfHwDecoder> = None;
    let mut decoder_codec: Option<VideoCodec> = None;

    log_info(
        "gpu_win",
        format!(
            "D3D11 3-Buffer Flip-Model Gaming Viewer active ({screen_w}x{screen_h} @ ({},{}), tearing={}, Ctrl+Alt+Shift+G Pointer Lock, Ctrl+Alt+Shift+O HUD, Ctrl+Alt+Shift+Q Exit)",
            mon_rc.left,
            mon_rc.top,
            presenter.allow_tearing()
        ),
    );

    let mut fps_window = Instant::now();
    let mut fps_count: u32 = 0;
    let mut last_pres_us: u16 = 0;
    let mut batch: Vec<ViewerEncodedFrame> = Vec::with_capacity(D3D11_VIEWER_QUEUE_CAPACITY);

    while active.load(Ordering::Acquire) && !wnd_state.should_close {
        if !osd_hwnd.is_null() && Instant::now() >= osd_deadline {
            destroy_osd_window(&mut osd_hwnd);
        }

        if pump_messages() || wnd_state.should_close {
            break;
        }
        wnd_state.poll_mouse_coalescer();

        if let Some((rw, rh)) = wnd_state.resized.take() {
            let _ = presenter.resize(rw, rh);
        }

        // Drain ALL queued frames for Decode-All / Present-Latest:
        // When queue backlog >= 2 frames, decode every frame in order to preserve H.264/HEVC DPB
        // reference integrity, and present ONLY the latest decoded VRAM NV12 surface!
        if let Ok(mut g) = frame_queue.lock() {
            g.drain_batch(&mut batch);
        } else {
            batch.clear();
        }

        if !batch.is_empty() {
            let mut latest_decoded: Option<(DecodedVramFrame, u16, [f32; 4])> = None;
            let dec_start = Instant::now();

            for frame in batch.drain(..) {
                if decoder.is_none() || decoder_codec != Some(frame.codec) {
                    match MfHwDecoder::with_device(
                        device.clone(),
                        context.clone(),
                        frame.codec,
                        frame.width as u32,
                        frame.height as u32,
                    ) {
                        Ok(dec) => {
                            decoder = Some(dec);
                            decoder_codec = Some(frame.codec);
                        }
                        Err(e) => {
                            log_warn(
                                "gpu_win",
                                format!("D3D11 viewer HW decoder init failed: {e}"),
                            );
                        }
                    }
                }
                if let Some(dec) = decoder.as_mut() {
                    if let Ok(Some(vram_frame)) = dec.decode_to_vram_nv12(&frame.payload) {
                        latest_decoded = Some((vram_frame, frame.rotation_deg, frame.content_rect));
                    }
                }
            }

            if let Some((vram_frame, rot_deg, content_rect)) = latest_decoded {
                let last_dec_us = dec_start.elapsed().as_micros().min(u16::MAX as u128) as u16;
                let hud_lines = if wnd_state.hud_visible {
                    let fps_x10 = presented_fps_x10.load(Ordering::Relaxed);
                    let snap = telemetry.snapshot(last_dec_us, last_pres_us, fps_x10);
                    Some(snap.format_lines())
                } else {
                    None
                };

                let pres_start = Instant::now();
                if presenter
                    .present_nv12(
                        &vram_frame.texture,
                        vram_frame.width,
                        vram_frame.height,
                        rot_deg,
                        content_rect,
                        hud_lines.as_ref(),
                    )
                    .is_ok()
                {
                    last_pres_us = pres_start.elapsed().as_micros().min(u16::MAX as u128) as u16;
                    fps_count += 1;
                    let elapsed = fps_window.elapsed().as_secs_f32();
                    if elapsed >= 0.5 {
                        let fps_x10 = ((fps_count as f32 / elapsed) * 10.0).round() as u32;
                        presented_fps_x10.store(fps_x10, Ordering::Relaxed);
                        fps_count = 0;
                        fps_window = Instant::now();
                    }
                }
            }
        } else {
            // Unified event-driven wait: simultaneously monitors `new_frame_event`,
            // DXGI `latency_waitable`, and all Win32 input/window messages (`QS_ALLINPUT`).
            let mut handles: [HANDLE; 2] = [null_mut(), null_mut()];
            let mut count: u32 = 0;
            if let Some(ev) = new_frame_event.as_ref() {
                handles[count as usize] = ev.raw();
                count += 1;
            }
            if let Some(lat) = presenter.latency_waitable_raw() {
                handles[count as usize] = lat;
                count += 1;
            }
            let wait_ms = if wnd_state.has_pending_mouse_delta() {
                1
            } else {
                2
            };
            // SAFETY: `handles[..count]` holds valid live Win32 waitable handles owned by `ev`
            // and `presenter` for the duration of this call on the window thread.
            unsafe {
                let ptr = if count > 0 { handles.as_ptr() } else { null() };
                let _ = MsgWaitForMultipleObjects(count, ptr, 0, wait_ms, QS_ALLINPUT);
            }
        }
    }

    destroy_osd_window(&mut osd_hwnd);
    wnd_state.release_pointer_lock();
    hwnd_out.store(0, Ordering::Release);
    detach_and_destroy_window(hwnd);
    log_info("gpu_win", "D3D11 Flip-Model Gaming Viewer closed cleanly");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_frame(is_keyframe: bool, tag: u8) -> ViewerEncodedFrame {
        ViewerEncodedFrame {
            codec: VideoCodec::H264,
            is_keyframe,
            width: 1920,
            height: 1080,
            rotation_deg: 0,
            content_rect: [0.0, 0.0, 1.0, 1.0],
            payload: vec![tag],
        }
    }

    #[test]
    fn viewer_frame_queue_preserves_dpb_on_overflow_and_drains_fifo_batch_for_present_latest() {
        let mut q = ViewerFrameQueue::new();
        let t0 = Instant::now();

        // Fill queue with 1 IDR + 5 P-frames (capacity = 6).
        assert_eq!(q.push(make_frame(true, 1), t0), ViewerQueuePush::Enqueued);
        for i in 2..=6u8 {
            assert_eq!(q.push(make_frame(false, i), t0), ViewerQueuePush::Enqueued);
        }
        assert_eq!(q.frames.len(), D3D11_VIEWER_QUEUE_CAPACITY);

        // 7th frame is a P-frame -> overflow purges non-keyframes, sets awaiting_idr, requests IDR!
        assert_eq!(
            q.push(make_frame(false, 7), t0),
            ViewerQueuePush::DroppedRequestKeyframe
        );
        assert!(q.awaiting_idr);
        assert!(q.frames.iter().all(|f| f.is_keyframe));

        // Subsequent P-frame within 300ms cooldown is dropped without spamming RequestKeyframe.
        assert_eq!(
            q.push(make_frame(false, 8), t0 + Duration::from_millis(100)),
            ViewerQueuePush::Dropped
        );
        // After >= 300ms cooldown, another P-frame triggers a rate-limited RequestKeyframe.
        assert_eq!(
            q.push(make_frame(false, 9), t0 + Duration::from_millis(350)),
            ViewerQueuePush::DroppedRequestKeyframe
        );

        // Fresh IDR + 2 P-frames drain together in FIFO order so decoder preserves DPB and presents latest!
        assert_eq!(
            q.push(make_frame(true, 10), t0 + Duration::from_millis(360)),
            ViewerQueuePush::Enqueued
        );
        assert_eq!(
            q.push(make_frame(false, 11), t0 + Duration::from_millis(365)),
            ViewerQueuePush::Enqueued
        );
        assert_eq!(
            q.push(make_frame(false, 12), t0 + Duration::from_millis(370)),
            ViewerQueuePush::Enqueued
        );
        assert!(!q.awaiting_idr);

        let mut batch = Vec::new();
        q.drain_batch(&mut batch);
        let tags: Vec<u8> = batch.iter().map(|f| f.payload[0]).collect();
        assert_eq!(tags, vec![10, 11, 12]);
        assert!(q.frames.is_empty());
    }

    #[test]
    fn dropping_already_exited_viewer_does_not_clobber_shared_active_flag() {
        let shared_active = Arc::new(AtomicBool::new(true));
        let mut stale_viewer = D3d11GamingViewer {
            frame_queue: Arc::new(Mutex::new(ViewerFrameQueue::new())),
            on_request_keyframe: Arc::new(RwLock::new(None)),
            new_frame_event: None,
            hwnd_raw: Arc::new(AtomicUsize::new(0)),
            // Simulate a previous viewer instance that already exited via Ctrl+Alt+Shift+Q.
            instance_active: Arc::new(AtomicBool::new(false)),
            shared_active: Arc::clone(&shared_active),
            pointer_locked: Arc::new(AtomicBool::new(false)),
            presented_fps_x10: Arc::new(AtomicU32::new(0)),
            telemetry: Arc::new(SharedViewerTelemetry::default()),
            thread: None,
        };
        stale_viewer.close();
        assert!(
            shared_active.load(Ordering::Acquire),
            "closing/dropping a stale already-exited viewer must never clear a replacement viewer's shared_active flag"
        );
    }
}

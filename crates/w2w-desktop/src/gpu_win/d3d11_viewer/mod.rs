//! Dedicated Pure-D3D11 Flip-Model 240Hz Fullscreen Gaming Window + Win32 Raw Input + Pointer Lock.
//!
//! Runs on its own dedicated native Win32 thread while `egui` repainting is suspended to 0 Hz.

mod presenter;
mod window;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use w2w_proto::{GamingInputPacket, VideoCodec};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use self::presenter::D3d11Presenter;
use self::window::{
    attach_state_and_register_raw_input, create_borderless_window, detach_and_destroy_window,
    pump_messages, ViewerWindowState, WM_APP_CLOSE_VIEWER, WM_APP_NEW_FRAME,
};
use crate::gpu_win::mf_decoder::MfHwDecoder;
use crate::logger::{log_error, log_info, log_warn};
use crate::win_com::d3d11::create_d3d11_video_device;

/// Encoded video access unit queued into the dedicated D3D11 Flip-Model viewer thread.
pub struct ViewerEncodedFrame {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub payload: Vec<u8>,
}

/// Thread-safe (`Send + Sync`) handle to a running Pure-D3D11 240Hz Fullscreen Gaming Viewer.
/// Holds zero COM pointers; communicates with the dedicated Win32 thread via lock-free atomics.
pub struct D3d11GamingViewer {
    latest_frame: Arc<Mutex<Option<ViewerEncodedFrame>>>,
    hwnd_raw: Arc<AtomicUsize>,
    active: Arc<AtomicBool>,
    pointer_locked: Arc<AtomicBool>,
    presented_fps_x10: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl D3d11GamingViewer {
    /// Launch a dedicated borderless fullscreen D3D11 Flip-Model 240Hz viewer window on its own thread.
    ///
    /// - Sets `active_flag` to `true` while open (`egui` suspends repainting to 0 Hz).
    /// - Dispatches 500-1000Hz Win32 Raw Input directly through `on_input`.
    pub fn spawn<F>(
        title: String,
        active_flag: Arc<AtomicBool>,
        on_input: F,
    ) -> Result<Self, String>
    where
        F: Fn(GamingInputPacket) + Send + Sync + 'static,
    {
        let latest_frame: Arc<Mutex<Option<ViewerEncodedFrame>>> = Arc::new(Mutex::new(None));
        let hwnd_raw = Arc::new(AtomicUsize::new(0));
        let pointer_locked = Arc::new(AtomicBool::new(false));
        let presented_fps_x10 = Arc::new(AtomicU32::new(0));

        active_flag.store(true, Ordering::Release);

        let t_latest = Arc::clone(&latest_frame);
        let t_hwnd = Arc::clone(&hwnd_raw);
        let t_active = Arc::clone(&active_flag);
        let t_locked = Arc::clone(&pointer_locked);
        let t_fps = Arc::clone(&presented_fps_x10);
        let input_cb: Arc<dyn Fn(GamingInputPacket) + Send + Sync> = Arc::new(on_input);

        let handle = thread::Builder::new()
            .name("w2w-d3d11-viewer".into())
            .spawn(move || {
                crate::platform::set_gaming_thread_priority(false);
                if let Err(err) = run_d3d11_viewer_thread(
                    &title,
                    t_latest,
                    t_hwnd,
                    Arc::clone(&t_active),
                    t_locked,
                    t_fps,
                    input_cb,
                ) {
                    log_error(
                        "gpu_win",
                        format!("D3D11 Gaming Viewer exited with error: {err}"),
                    );
                }
                t_active.store(false, Ordering::Release);
            })
            .map_err(|e| format!("failed to spawn D3D11 viewer thread: {e}"))?;

        Ok(Self {
            latest_frame,
            hwnd_raw,
            active: active_flag,
            pointer_locked,
            presented_fps_x10,
            thread: Some(handle),
        })
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn is_pointer_locked(&self) -> bool {
        self.pointer_locked.load(Ordering::Acquire)
    }

    pub fn presented_fps(&self) -> f32 {
        self.presented_fps_x10.load(Ordering::Relaxed) as f32 / 10.0
    }

    /// Push a freshly received compressed Annex-B frame (H.264 / HEVC) into the viewer's latest-frame
    /// slot and immediately wake the D3D11 viewer thread with zero polling lag.
    pub fn push_encoded_frame(&self, frame: ViewerEncodedFrame) {
        if !self.is_active() {
            return;
        }
        if let Ok(mut guard) = self.latest_frame.lock() {
            *guard = Some(frame);
        }
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: `PostMessageW` is thread-safe and ignores stale HWNDs gracefully.
            unsafe {
                let _ = PostMessageW(raw as HWND, WM_APP_NEW_FRAME, 0, 0);
            }
        }
    }

    /// Close the D3D11 gaming window cleanly and restore cursor state.
    pub fn close(&mut self) {
        self.active.store(false, Ordering::Release);
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            // SAFETY: `PostMessageW` is thread-safe and requests graceful close on viewer thread.
            unsafe {
                let _ = PostMessageW(raw as HWND, WM_APP_CLOSE_VIEWER, 0, 0);
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for D3d11GamingViewer {
    fn drop(&mut self) {
        self.close();
    }
}

fn run_d3d11_viewer_thread(
    title: &str,
    latest_frame: Arc<Mutex<Option<ViewerEncodedFrame>>>,
    hwnd_out: Arc<AtomicUsize>,
    active: Arc<AtomicBool>,
    pointer_locked_atomic: Arc<AtomicBool>,
    presented_fps_x10: Arc<AtomicU32>,
    on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
) -> Result<(), String> {
    let (hwnd, screen_w, screen_h) = create_borderless_window(title)?;

    let mut wnd_state = Box::new(ViewerWindowState::new(
        hwnd,
        pointer_locked_atomic,
        on_input,
    ));
    attach_state_and_register_raw_input(hwnd, &mut wnd_state);
    hwnd_out.store(hwnd as usize, Ordering::Release);

    let (device, context) = create_d3d11_video_device()?;
    let mut presenter =
        D3d11Presenter::new(device.clone(), context.clone(), hwnd, screen_w, screen_h)?;
    let mut decoder: Option<MfHwDecoder> = None;
    let mut decoder_codec: Option<VideoCodec> = None;

    log_info(
        "gpu_win",
        format!(
            "D3D11 Flip-Model Gaming Viewer active ({screen_w}x{screen_h}, tearing={}, Ctrl+Alt+Shift+G Pointer Lock, Ctrl+Alt+Shift+Q Exit)",
            presenter.allow_tearing()
        ),
    );

    let mut fps_window = Instant::now();
    let mut fps_count: u32 = 0;

    while active.load(Ordering::Acquire) && !wnd_state.should_close {
        if pump_messages() || wnd_state.should_close {
            break;
        }

        if let Some((rw, rh)) = wnd_state.resized.take() {
            let _ = presenter.resize(rw, rh);
        }

        let next_frame = latest_frame.lock().ok().and_then(|mut g| g.take());
        if let Some(frame) = next_frame {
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
                    if presenter
                        .present_nv12(&vram_frame.texture, vram_frame.width, vram_frame.height)
                        .is_ok()
                    {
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
            }
        } else {
            thread::sleep(Duration::from_micros(300));
        }
    }

    wnd_state.release_pointer_lock();
    hwnd_out.store(0, Ordering::Release);
    detach_and_destroy_window(hwnd);
    log_info("gpu_win", "D3D11 Flip-Model Gaming Viewer closed cleanly");
    Ok(())
}

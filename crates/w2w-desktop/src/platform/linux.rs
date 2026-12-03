//! Linux pure-Rust X11 (`x11rb` MIT-SHM + XDamage + XRandR + XTest) & Wayland Portal/PipeWire
//! screen capture and input injection.
//!
//! Zero build-time C library linkage: X11 uses pure-Rust `x11rb` wire protocol + standard libc
//! SysV SHM, while Wayland ScreenCast Portal + PipeWire `MemFd` use runtime `dlopen` (excluded on
//! `musl` static builds).

use std::env;
use std::ffi::{c_int, c_void};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use w2w_proto::{hid_usage_to_win_vk, AndroidNavButton, GamingInputPacket, PointerAction};
use x11rb::connection::Connection;
use x11rb::protocol::damage::{self, ConnectionExt as DamageExt, ReportLevel};
use x11rb::protocol::randr::{ConnectionExt as RandrExt, ModeFlag, ModeInfo};
use x11rb::protocol::shm::{self, ConnectionExt as ShmExt};
use x11rb::protocol::xproto::{
    ConnectionExt as XprotoExt, ImageFormat, Window, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as XtestExt;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use super::{
    CaptureOutcome, InputInjector, PixelFormat, PlatformError, PlatformHostNotice, ScreenCapturer,
    ScreenFrame, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT,
};

const IPC_PRIVATE: c_int = 0;
const IPC_CREAT: c_int = 0o1000;
const IPC_RMID: c_int = 0;

extern "C" {
    fn shmget(key: c_int, size: usize, shmflg: c_int) -> c_int;
    fn shmat(shmid: c_int, shmaddr: *const c_void, shmflg: c_int) -> *mut c_void;
    fn shmdt(shmaddr: *const c_void) -> c_int;
    fn shmctl(shmid: c_int, cmd: c_int, buf: *mut c_void) -> c_int;
}

/// Detect whether the current Linux desktop session is Wayland.
pub fn is_wayland_session() -> bool {
    env::var("WAYLAND_DISPLAY").is_ok_and(|v| !v.is_empty())
        || env::var("XDG_SESSION_TYPE")
            .map(|v| v.eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
}

/// Platform environment notice for Linux Wayland sessions regarding Portal / XWayland.
pub fn platform_host_notice() -> Option<PlatformHostNotice> {
    if is_wayland_session() {
        Some(PlatformHostNotice::WaylandPortal)
    } else {
        None
    }
}

/// Detect Linux user locale from standard POSIX locale environment variables.
pub fn detect_os_locale() -> Option<String> {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Return `$XDG_CONFIG_HOME/w2w` or `~/.config/w2w`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("w2w"));
        }
    }
    env::var_os("HOME").map(|p| PathBuf::from(p).join(".config").join("w2w"))
}

/// Physical monitor rectangle inside the X11 root window coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X11MonitorRect {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
}

/// Enumerated XRandR monitor descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X11MonitorInfo {
    pub name: String,
    pub rect: X11MonitorRect,
    pub is_primary: bool,
}

/// Process-wide shared primary monitor rectangle kept in sync between capture & input injection.
fn shared_monitor_rect() -> Arc<RwLock<X11MonitorRect>> {
    static SHARED: OnceLock<Arc<RwLock<X11MonitorRect>>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| {
        Arc::new(RwLock::new(X11MonitorRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_hz: 60,
        }))
    }))
}

/// Compute real XRandR refresh rate in Hz from `dot_clock / (htotal * vtotal)`.
pub fn compute_mode_refresh_hz(
    dot_clock: u32,
    htotal: u16,
    vtotal: u16,
    interlace: bool,
    double_scan: bool,
) -> u16 {
    if dot_clock == 0 || htotal == 0 || vtotal == 0 {
        return 60;
    }
    let mut denom = (htotal as f64) * (vtotal as f64);
    if double_scan {
        denom *= 2.0;
    }
    let mut hz = (dot_clock as f64) / denom;
    if interlace {
        hz *= 2.0;
    }
    let rounded = hz.round();
    if !rounded.is_finite() || rounded < 24.0 {
        60
    } else {
        (rounded as u32).clamp(24, 500) as u16
    }
}

fn find_mode_refresh_hz(modes: &[ModeInfo], mode_id: u32) -> u16 {
    if let Some(m) = modes.iter().find(|m| m.id == mode_id) {
        let flags = u32::from(m.mode_flags);
        let interlace = (flags & u32::from(ModeFlag::INTERLACE)) != 0;
        let double_scan = (flags & u32::from(ModeFlag::DOUBLE_SCAN)) != 0;
        return compute_mode_refresh_hz(m.dot_clock, m.htotal, m.vtotal, interlace, double_scan);
    }
    60
}

/// Enumerate all active XRandR monitors with real refresh rates.
pub fn enumerate_x11_monitors(conn: &RustConnection, root: Window) -> Vec<X11MonitorInfo> {
    let Ok(cookie) = conn.randr_get_screen_resources_current(root) else {
        return Vec::new();
    };
    let Ok(res) = cookie.reply() else {
        return Vec::new();
    };
    let ts = res.config_timestamp;
    let primary_output = conn
        .randr_get_output_primary(root)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| r.output)
        .unwrap_or(0);

    let mut monitors = Vec::new();
    for &output in &res.outputs {
        let Ok(info_cookie) = conn.randr_get_output_info(output, ts) else {
            continue;
        };
        let Ok(info) = info_cookie.reply() else {
            continue;
        };
        if info.crtc == 0 {
            continue;
        }
        let Ok(crtc_cookie) = conn.randr_get_crtc_info(info.crtc, ts) else {
            continue;
        };
        let Ok(crtc) = crtc_cookie.reply() else {
            continue;
        };
        if crtc.width == 0 || crtc.height == 0 {
            continue;
        }
        let refresh_hz = find_mode_refresh_hz(&res.modes, crtc.mode);
        let name = String::from_utf8_lossy(&info.name).into_owned();
        monitors.push(X11MonitorInfo {
            name,
            rect: X11MonitorRect {
                x: crtc.x,
                y: crtc.y,
                width: crtc.width,
                height: crtc.height,
                refresh_hz,
            },
            is_primary: primary_output != 0 && output == primary_output,
        });
    }
    monitors
}

/// Query the XRandR primary output CRTC rectangle `(x, y, w, h, refresh_hz)` on `root`.
fn query_primary_monitor_rect(conn: &RustConnection, root: Window) -> Option<X11MonitorRect> {
    let monitors = enumerate_x11_monitors(conn, root);
    if let Some(primary) = monitors.iter().find(|m| m.is_primary) {
        return Some(primary.rect);
    }
    if let Some(origin) = monitors.iter().find(|m| m.rect.x == 0 && m.rect.y == 0) {
        return Some(origin.rect);
    }
    monitors.first().map(|m| m.rect)
}

/// Clamp an optional XRandR monitor rect into the root window bounds `(0, 0, root_w, root_h)` so
/// `get_image` / `shm_get_image` never raises `BadMatch` during hotplug/display reconfiguration.
fn clamp_monitor_rect_to_root(
    candidate: Option<X11MonitorRect>,
    root_w: u16,
    root_h: u16,
) -> X11MonitorRect {
    let fallback = X11MonitorRect {
        x: 0,
        y: 0,
        width: root_w,
        height: root_h,
        refresh_hz: 60,
    };
    let Some(rect) = candidate else {
        return fallback;
    };
    if rect.width == 0 || rect.height == 0 {
        return fallback;
    }
    let x = rect.x.max(0);
    let y = rect.y.max(0);
    let xu = x as u16;
    let yu = y as u16;
    if xu >= root_w || yu >= root_h {
        return fallback;
    }
    let width = rect.width.min(root_w.saturating_sub(xu));
    let height = rect.height.min(root_h.saturating_sub(yu));
    if width == 0 || height == 0 {
        return fallback;
    }
    X11MonitorRect {
        x,
        y,
        width,
        height,
        refresh_hz: rect.refresh_hz.clamp(24, 500),
    }
}

/// Map normalized `[0.0, 1.0]` pointer coordinates into X11 root coordinates on `rect`.
fn map_norm_to_x11_coord(x_norm: f32, y_norm: f32, rect: X11MonitorRect) -> (i16, i16) {
    let dx = (x_norm.clamp(0.0, 1.0) * rect.width.saturating_sub(1) as f32).round() as i32;
    let dy = (y_norm.clamp(0.0, 1.0) * rect.height.saturating_sub(1) as f32).round() as i32;
    let x = (rect.x as i32 + dx).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let y = (rect.y as i32 + dy).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    (x, y)
}

/// RAII SysV MIT-SHM shared-memory segment attached to the X11 server.
struct X11ShmBuffer {
    seg: shm::Seg,
    ptr: *mut u8,
    capacity: usize,
}

// SAFETY: `X11ShmBuffer` owns an exclusive SysV shared-memory mapping read only by the owning
// `X11CaptureState` thread after `shm_get_image` reply completes.
unsafe impl Send for X11ShmBuffer {}

impl X11ShmBuffer {
    fn create(conn: &RustConnection, byte_len: usize) -> Option<Self> {
        let size = byte_len.max(4096);
        let seg = conn.generate_id().ok()?;
        // SAFETY: Standard POSIX SysV shared memory allocation; immediately marked `IPC_RMID`
        // after `shm_attach` so kernel cleans up even on crash.
        unsafe {
            let shmid = shmget(IPC_PRIVATE, size, IPC_CREAT | 0o600);
            if shmid < 0 {
                return None;
            }
            let addr = shmat(shmid, null(), 0);
            if addr == (-1isize) as *mut c_void || addr.is_null() {
                let _ = shmctl(shmid, IPC_RMID, null_mut());
                return None;
            }
            let attach_ok = conn
                .shm_attach(seg, shmid as u32, false)
                .and_then(|c| {
                    c.check()
                        .map_err(|_| x11rb::errors::ConnectionError::UnknownError)
                })
                .is_ok();
            let _ = shmctl(shmid, IPC_RMID, null_mut());
            if !attach_ok {
                let _ = shmdt(addr);
                return None;
            }
            Some(Self {
                seg,
                ptr: addr.cast::<u8>(),
                capacity: size,
            })
        }
    }

    fn detach(self, conn: &RustConnection) {
        let _ = conn.shm_detach(self.seg);
        let _ = conn.flush();
        // `Drop` performs `shmdt`.
    }

    fn as_slice(&self, len: usize) -> &[u8] {
        let clamped = len.min(self.capacity);
        // SAFETY: `self.ptr` points to a valid attached SHM mapping of `self.capacity` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, clamped) }
    }
}

impl Drop for X11ShmBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `shmat` and is detached once.
            unsafe {
                let _ = shmdt(self.ptr.cast());
            }
            self.ptr = null_mut();
        }
    }
}

struct X11CaptureState {
    conn: RustConnection,
    root: Window,
    shared_rect: Arc<RwLock<X11MonitorRect>>,
    last_rect_refresh: Instant,
    shm_supported: bool,
    shm_buf: Option<X11ShmBuffer>,
    damage_id: Option<damage::Damage>,
    damage_dirty: bool,
    captured_first: bool,
    last_capture: Instant,
}

impl X11CaptureState {
    fn connect() -> Result<Self, x11rb::errors::ConnectError> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let root_w = screen.width_in_pixels.max(1);
        let root_h = screen.height_in_pixels.max(1);
        let rect =
            clamp_monitor_rect_to_root(query_primary_monitor_rect(&conn, root), root_w, root_h);

        let shared_rect = shared_monitor_rect();
        if let Ok(mut w) = shared_rect.write() {
            *w = rect;
        }

        let shm_supported = conn
            .shm_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some();

        let byte_len = (rect.width as usize) * (rect.height as usize) * 4;
        let shm_buf = if shm_supported {
            X11ShmBuffer::create(&conn, byte_len)
        } else {
            None
        };

        let damage_id = conn
            .damage_query_version(1, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|_| {
                let dmg = conn.generate_id().ok()?;
                conn.damage_create(dmg, root, ReportLevel::NON_EMPTY).ok()?;
                let _ = conn.flush();
                Some(dmg)
            });

        Ok(Self {
            conn,
            root,
            shared_rect,
            last_rect_refresh: Instant::now(),
            shm_supported,
            shm_buf,
            damage_id,
            damage_dirty: true,
            captured_first: false,
            last_capture: Instant::now(),
        })
    }

    fn current_rect(&self) -> X11MonitorRect {
        self.shared_rect
            .read()
            .map(|r| *r)
            .unwrap_or(X11MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
            })
    }

    fn poll_damage_events(&mut self) {
        if self.damage_id.is_none() {
            self.damage_dirty = true;
            return;
        }
        while let Ok(Some(ev)) = self.conn.poll_for_event() {
            if matches!(ev, Event::DamageNotify(_)) {
                self.damage_dirty = true;
            }
        }
    }

    fn capture_inner(&mut self) -> Result<ScreenFrame, PlatformError> {
        let geom = self
            .conn
            .get_geometry(self.root)
            .map_err(|e| PlatformError::CaptureFailed(format!("X11 get_geometry send: {e}")))?
            .reply()
            .map_err(|e| PlatformError::CaptureFailed(format!("X11 get_geometry reply: {e}")))?;

        if geom.width == 0 || geom.height == 0 {
            return Err(PlatformError::DisplayUnavailable(
                "X11 root window has zero dimensions".into(),
            ));
        }

        if self.last_rect_refresh.elapsed() >= Duration::from_secs(2) {
            self.last_rect_refresh = Instant::now();
            let updated = clamp_monitor_rect_to_root(
                query_primary_monitor_rect(&self.conn, self.root),
                geom.width,
                geom.height,
            );
            if let Ok(mut w) = self.shared_rect.write() {
                *w = updated;
            }
        }

        let rect = clamp_monitor_rect_to_root(Some(self.current_rect()), geom.width, geom.height);
        let expected = (rect.width as usize) * (rect.height as usize) * 4;

        // Reallocate MIT-SHM buffer cleanly if display resolution grew.
        if self.shm_supported {
            let needs_realloc = self
                .shm_buf
                .as_ref()
                .map(|b| b.capacity < expected)
                .unwrap_or(true);
            if needs_realloc {
                if let Some(old) = self.shm_buf.take() {
                    old.detach(&self.conn);
                }
                self.shm_buf = X11ShmBuffer::create(&self.conn, expected);
                if self.shm_buf.is_none() {
                    self.shm_supported = false;
                }
            }
        }

        let bgra = if let Some(ref shm) = self.shm_buf {
            let reply = self
                .conn
                .shm_get_image(
                    self.root,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    !0u32,
                    u8::from(ImageFormat::Z_PIXMAP),
                    shm.seg,
                    0,
                )
                .and_then(|c| {
                    c.reply()
                        .map_err(|_| x11rb::errors::ConnectionError::UnknownError)
                });

            match reply {
                Ok(_) => shm.as_slice(expected).to_vec(),
                Err(_) => {
                    // Graceful fallback to standard `xproto::get_image` if SHM fails mid-stream.
                    self.shm_supported = false;
                    if let Some(old) = self.shm_buf.take() {
                        old.detach(&self.conn);
                    }
                    self.capture_via_get_image(rect, expected)?
                }
            }
        } else {
            self.capture_via_get_image(rect, expected)?
        };

        if let Some(dmg) = self.damage_id {
            let _ = self.conn.damage_subtract(dmg, 0u32, 0u32);
            let _ = self.conn.flush();
        }
        self.damage_dirty = false;
        self.captured_first = true;
        self.last_capture = Instant::now();

        ScreenFrame::new_with_format(
            rect.width as u32,
            rect.height as u32,
            PixelFormat::Bgra,
            bgra,
        )
    }

    fn capture_via_get_image(
        &self,
        rect: X11MonitorRect,
        expected: usize,
    ) -> Result<Vec<u8>, PlatformError> {
        let img = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                !0u32,
            )
            .map_err(|e| PlatformError::CaptureFailed(format!("X11 get_image send: {e}")))?
            .reply()
            .map_err(|e| PlatformError::CaptureFailed(format!("X11 get_image reply: {e}")))?;

        if img.data.len() < expected {
            return Err(PlatformError::CaptureFailed(format!(
                "unexpected X11 ZPixmap byte count: {} < {}",
                img.data.len(),
                expected
            )));
        }
        Ok(img.data[..expected].to_vec())
    }
}

impl Drop for X11CaptureState {
    fn drop(&mut self) {
        if let Some(dmg) = self.damage_id.take() {
            let _ = self.conn.damage_destroy(dmg);
        }
        if let Some(shm) = self.shm_buf.take() {
            shm.detach(&self.conn);
        }
        let _ = self.conn.flush();
    }
}

enum LinuxCaptureBackend {
    X11(X11CaptureState),
    #[cfg(not(target_env = "musl"))]
    WaylandPipeWire {
        receiver: crate::gpu_linux::pipewire::PipeWireVideoReceiver,
        last_frame: Option<ScreenFrame>,
    },
}

/// Linux screen capturer supporting X11 MIT-SHM + XDamage (with `get_image` fallback) and
/// Wayland XDG ScreenCast Portal + PipeWire `MemFd` (on glibc builds).
pub struct LinuxScreenCapturer {
    backend: LinuxCaptureBackend,
}

impl LinuxScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        match X11CaptureState::connect() {
            Ok(x11) => Ok(Self {
                backend: LinuxCaptureBackend::X11(x11),
            }),
            Err(err) => {
                if is_wayland_session() {
                    #[cfg(not(target_env = "musl"))]
                    {
                        match crate::gpu_linux::wayland_portal::WaylandScreenCastSession::open_default()
                        {
                            Ok(handle) => {
                                match crate::gpu_linux::pipewire::PipeWireVideoReceiver::connect(
                                    handle, 1920, 1080,
                                ) {
                                    Ok(receiver) => {
                                        return Ok(Self {
                                            backend: LinuxCaptureBackend::WaylandPipeWire {
                                                receiver,
                                                last_frame: None,
                                            },
                                        });
                                    }
                                    Err(pw_err) => {
                                        return Err(PlatformError::WaylandPortalRequired(format!(
                                            "X11 unavailable ({err}) and PipeWire video connect failed ({pw_err}). Ensure PipeWire and xdg-desktop-portal are running."
                                        )));
                                    }
                                }
                            }
                            Err(portal_err) => {
                                return Err(PlatformError::WaylandPortalRequired(format!(
                                    "X11 unavailable under Wayland ({err}); xdg-desktop-portal ScreenCast failed ({portal_err})."
                                )));
                            }
                        }
                    }
                    #[cfg(target_env = "musl")]
                    {
                        Err(PlatformError::WaylandPortalRequired(format!(
                            "X11 display unavailable under Wayland ({err}). Use an X11/XWayland session or glibc build with xdg-desktop-portal."
                        )))
                    }
                } else {
                    Err(PlatformError::DisplayUnavailable(format!(
                        "failed to connect to X11 display: {err}"
                    )))
                }
            }
        }
    }
}

impl ScreenCapturer for LinuxScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        match &mut self.backend {
            LinuxCaptureBackend::X11(x11) => x11.capture_inner(),
            #[cfg(not(target_env = "musl"))]
            LinuxCaptureBackend::WaylandPipeWire {
                receiver,
                last_frame,
            } => {
                if let Some(pw) = receiver.take_latest_frame() {
                    let frame = ScreenFrame::new_with_format(
                        pw.width,
                        pw.height,
                        PixelFormat::Bgra,
                        pw.bgra,
                    )?;
                    *last_frame = Some(frame.clone());
                    return Ok(frame);
                }
                if let Some(prev) = last_frame.clone() {
                    return Ok(prev);
                }
                Err(PlatformError::CaptureFailed(
                    "waiting for first PipeWire Wayland ScreenCast frame".into(),
                ))
            }
        }
    }

    fn capture_frame_if_changed(&mut self) -> Result<CaptureOutcome, PlatformError> {
        match &mut self.backend {
            LinuxCaptureBackend::X11(x11) => {
                x11.poll_damage_events();
                if x11.captured_first
                    && x11.damage_id.is_some()
                    && !x11.damage_dirty
                    && x11.last_capture.elapsed() < Duration::from_millis(500)
                {
                    return Ok(CaptureOutcome::Unchanged);
                }
                x11.capture_inner().map(CaptureOutcome::Frame)
            }
            #[cfg(not(target_env = "musl"))]
            LinuxCaptureBackend::WaylandPipeWire {
                receiver,
                last_frame,
            } => {
                if let Some(pw) = receiver.take_latest_frame() {
                    let frame = ScreenFrame::new_with_format(
                        pw.width,
                        pw.height,
                        PixelFormat::Bgra,
                        pw.bgra,
                    )?;
                    *last_frame = Some(frame.clone());
                    Ok(CaptureOutcome::Frame(frame))
                } else {
                    Ok(CaptureOutcome::Unchanged)
                }
            }
        }
    }

    fn backend_name(&self) -> &'static str {
        match &self.backend {
            LinuxCaptureBackend::X11(x11) => {
                if x11.shm_buf.is_some() && x11.damage_id.is_some() {
                    if is_wayland_session() {
                        "x11rb-shm-damage-xwayland"
                    } else {
                        "x11rb-shm-damage"
                    }
                } else if x11.shm_buf.is_some() {
                    "x11rb-shm"
                } else if is_wayland_session() {
                    "x11rb-xwayland"
                } else {
                    "x11rb-x11"
                }
            }
            #[cfg(not(target_env = "musl"))]
            LinuxCaptureBackend::WaylandPipeWire { .. } => "wayland-portal-pipewire",
        }
    }
}

/// Pure-Rust X11 XTest input injector aligned to the shared XRandR primary monitor rectangle.
pub struct LinuxInputInjector {
    conn: RustConnection,
    root: Window,
    shared_rect: Arc<RwLock<X11MonitorRect>>,
    last_dim_refresh: Instant,
    min_keycode: u8,
    keysyms_per_keycode: usize,
    keysyms: Vec<u32>,
}

impl LinuxInputInjector {
    pub fn new() -> Result<Self, PlatformError> {
        let (conn, screen_num) = x11rb::connect(None).map_err(|err| {
            if is_wayland_session() {
                PlatformError::WaylandPortalRequired(format!(
                    "XTest unavailable under pure Wayland ({err}); use xdg-desktop-portal RemoteDesktop or X11/XWayland."
                ))
            } else {
                PlatformError::DisplayUnavailable(format!(
                    "failed to connect to X11 display for input injection: {err}"
                ))
            }
        })?;

        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let root_w = screen.width_in_pixels.max(1);
        let root_h = screen.height_in_pixels.max(1);
        let monitor_rect =
            clamp_monitor_rect_to_root(query_primary_monitor_rect(&conn, root), root_w, root_h);

        let shared_rect = shared_monitor_rect();
        if let Ok(mut w) = shared_rect.write() {
            *w = monitor_rect;
        }

        let min_keycode = conn.setup().min_keycode;
        let max_keycode = conn.setup().max_keycode;
        let count = max_keycode.saturating_sub(min_keycode).saturating_add(1);

        let (keysyms_per_keycode, keysyms) = conn
            .get_keyboard_mapping(min_keycode, count)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|r| (r.keysyms_per_keycode as usize, r.keysyms))
            .unwrap_or((0, Vec::new()));

        Ok(Self {
            conn,
            root,
            shared_rect,
            last_dim_refresh: Instant::now(),
            min_keycode,
            keysyms_per_keycode,
            keysyms,
        })
    }

    fn current_rect(&self) -> X11MonitorRect {
        self.shared_rect
            .read()
            .map(|r| *r)
            .unwrap_or(X11MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                refresh_hz: 60,
            })
    }

    fn refresh_dimensions_if_stale(&mut self) {
        if self.last_dim_refresh.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_dim_refresh = Instant::now();
        if let Ok(cookie) = self.conn.get_geometry(self.root) {
            if let Ok(geom) = cookie.reply() {
                if geom.width > 0 && geom.height > 0 {
                    let updated = clamp_monitor_rect_to_root(
                        query_primary_monitor_rect(&self.conn, self.root),
                        geom.width,
                        geom.height,
                    );
                    if let Ok(mut w) = self.shared_rect.write() {
                        *w = updated;
                    }
                }
            }
        }
    }

    fn lookup_keycode(&self, keysym: u32) -> Option<u8> {
        if self.keysyms_per_keycode == 0 {
            return None;
        }
        for (idx, chunk) in self.keysyms.chunks(self.keysyms_per_keycode).enumerate() {
            if chunk.contains(&keysym) {
                return self.min_keycode.checked_add(idx as u8);
            }
        }
        None
    }

    fn send_fake_key(&self, keysym: u32, pressed: bool) -> Result<(), PlatformError> {
        let Some(keycode) = self.lookup_keycode(keysym) else {
            return Ok(());
        };
        let ev_type = if pressed {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(ev_type, keycode, 0, self.root, 0, 0, 0)
            .map_err(|e| PlatformError::InputFailed(format!("xtest key event failed: {e}")))?;
        Ok(())
    }

    fn x11_button(button: u8) -> u8 {
        match button {
            1 => 3, // right
            2 => 2, // middle
            _ => 1, // left
        }
    }
}

impl InputInjector for LinuxInputInjector {
    fn inject_pointer(
        &mut self,
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        button: u8,
        delta_y: f32,
    ) -> Result<(), PlatformError> {
        self.refresh_dimensions_if_stale();
        let (x, y) = map_norm_to_x11_coord(x_norm, y_norm, self.current_rect());

        self.conn
            .xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, self.root, x, y, 0)
            .map_err(|e| PlatformError::InputFailed(format!("xtest motion failed: {e}")))?;

        match action {
            PointerAction::Move => {}
            PointerAction::Down => {
                let x_btn = Self::x11_button(button);
                self.conn
                    .xtest_fake_input(BUTTON_PRESS_EVENT, x_btn, 0, self.root, 0, 0, 0)
                    .map_err(|e| PlatformError::InputFailed(format!("xtest button down: {e}")))?;
            }
            PointerAction::Up => {
                let x_btn = Self::x11_button(button);
                self.conn
                    .xtest_fake_input(BUTTON_RELEASE_EVENT, x_btn, 0, self.root, 0, 0, 0)
                    .map_err(|e| PlatformError::InputFailed(format!("xtest button up: {e}")))?;
            }
            PointerAction::Scroll => {
                let scroll_btn = if delta_y >= 0.0 { 4u8 } else { 5u8 };
                self.conn
                    .xtest_fake_input(BUTTON_PRESS_EVENT, scroll_btn, 0, self.root, 0, 0, 0)
                    .map_err(|e| PlatformError::InputFailed(format!("xtest scroll down: {e}")))?;
                self.conn
                    .xtest_fake_input(BUTTON_RELEASE_EVENT, scroll_btn, 0, self.root, 0, 0, 0)
                    .map_err(|e| PlatformError::InputFailed(format!("xtest scroll up: {e}")))?;
            }
        }

        self.conn
            .flush()
            .map_err(|e| PlatformError::InputFailed(format!("X11 flush failed: {e}")))?;
        Ok(())
    }

    fn inject_gaming_input(&mut self, pkt: &GamingInputPacket) -> Result<(), PlatformError> {
        match *pkt {
            GamingInputPacket::MouseRel {
                dx,
                dy,
                buttons_mask,
                changed_mask,
                wheel_v,
                ..
            } => {
                if dx != 0 || dy != 0 {
                    // XTest `detail = 1` selects relative pointer motion (`dx`, `dy`).
                    self.conn
                        .xtest_fake_input(MOTION_NOTIFY_EVENT, 1, 0, self.root, dx, dy, 0)
                        .map_err(|e| {
                            PlatformError::InputFailed(format!("xtest relative motion failed: {e}"))
                        })?;
                }
                for bit in 0..3u8 {
                    let mask = 1u8 << bit;
                    if (changed_mask & mask) != 0 {
                        let ev_type = if (buttons_mask & mask) != 0 {
                            BUTTON_PRESS_EVENT
                        } else {
                            BUTTON_RELEASE_EVENT
                        };
                        let x_btn = Self::x11_button(bit);
                        self.conn
                            .xtest_fake_input(ev_type, x_btn, 0, self.root, 0, 0, 0)
                            .map_err(|e| {
                                PlatformError::InputFailed(format!(
                                    "xtest relative button failed: {e}"
                                ))
                            })?;
                    }
                }
                if wheel_v != 0 {
                    let scroll_btn = if wheel_v > 0 { 4u8 } else { 5u8 };
                    let steps = (wheel_v.unsigned_abs() / 120).clamp(1, 8);
                    for _ in 0..steps {
                        self.conn
                            .xtest_fake_input(BUTTON_PRESS_EVENT, scroll_btn, 0, self.root, 0, 0, 0)
                            .map_err(|e| {
                                PlatformError::InputFailed(format!("xtest scroll down: {e}"))
                            })?;
                        self.conn
                            .xtest_fake_input(
                                BUTTON_RELEASE_EVENT,
                                scroll_btn,
                                0,
                                self.root,
                                0,
                                0,
                                0,
                            )
                            .map_err(|e| {
                                PlatformError::InputFailed(format!("xtest scroll up: {e}"))
                            })?;
                    }
                }
                self.conn
                    .flush()
                    .map_err(|e| PlatformError::InputFailed(format!("X11 flush failed: {e}")))?;
                Ok(())
            }
            GamingInputPacket::MouseAbs {
                x_u16,
                y_u16,
                action,
                button,
                wheel_v,
                ..
            } => {
                let x = (x_u16 as f32) / 65535.0;
                let y = (y_u16 as f32) / 65535.0;
                let act = match action {
                    1 => PointerAction::Down,
                    2 => PointerAction::Up,
                    3 => PointerAction::Scroll,
                    _ => PointerAction::Move,
                };
                self.inject_pointer(act, x, y, button, wheel_v as f32 / 120.0)
            }
            GamingInputPacket::KeyScan {
                hid_usage,
                pressed,
                modifiers,
                ..
            } => {
                let vk = hid_usage_to_win_vk(hid_usage) as u32;
                if vk != 0 {
                    self.inject_key(vk, pressed, modifiers)?;
                }
                Ok(())
            }
            GamingInputPacket::GamepadState { .. } => Ok(()),
        }
    }

    fn inject_key(
        &mut self,
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    ) -> Result<(), PlatformError> {
        let Some(keysym) = vk_to_x11_keysym(key_code) else {
            return Ok(());
        };
        const XK_SHIFT_L: u32 = 0xFFE1;
        const XK_CONTROL_L: u32 = 0xFFE3;
        const XK_ALT_L: u32 = 0xFFE9;
        const XK_SUPER_L: u32 = 0xFFEB;

        if pressed {
            if (modifiers & MOD_CTRL) != 0 {
                self.send_fake_key(XK_CONTROL_L, true)?;
            }
            if (modifiers & MOD_ALT) != 0 {
                self.send_fake_key(XK_ALT_L, true)?;
            }
            if (modifiers & MOD_SHIFT) != 0 {
                self.send_fake_key(XK_SHIFT_L, true)?;
            }
            if (modifiers & MOD_META) != 0 {
                self.send_fake_key(XK_SUPER_L, true)?;
            }
            self.send_fake_key(keysym, true)?;
        } else {
            self.send_fake_key(keysym, false)?;
            if (modifiers & MOD_META) != 0 {
                self.send_fake_key(XK_SUPER_L, false)?;
            }
            if (modifiers & MOD_SHIFT) != 0 {
                self.send_fake_key(XK_SHIFT_L, false)?;
            }
            if (modifiers & MOD_ALT) != 0 {
                self.send_fake_key(XK_ALT_L, false)?;
            }
            if (modifiers & MOD_CTRL) != 0 {
                self.send_fake_key(XK_CONTROL_L, false)?;
            }
        }
        self.conn
            .flush()
            .map_err(|e| PlatformError::InputFailed(format!("X11 flush failed: {e}")))?;
        Ok(())
    }

    fn inject_android_nav(&mut self, action: AndroidNavButton) -> Result<(), PlatformError> {
        const XK_ALT_L: u32 = 0xFFE9;
        const XK_LEFT: u32 = 0xFF51;
        const XK_SUPER_L: u32 = 0xFFEB;
        const XK_TAB: u32 = 0xFF09;
        const XK_ESCAPE: u32 = 0xFF1B;

        match action {
            AndroidNavButton::Back => {
                self.send_fake_key(XK_ALT_L, true)?;
                self.send_fake_key(XK_LEFT, true)?;
                self.send_fake_key(XK_LEFT, false)?;
                self.send_fake_key(XK_ALT_L, false)?;
            }
            AndroidNavButton::Home => {
                self.send_fake_key(XK_SUPER_L, true)?;
                self.send_fake_key(XK_SUPER_L, false)?;
            }
            AndroidNavButton::Recents => {
                self.send_fake_key(XK_ALT_L, true)?;
                self.send_fake_key(XK_TAB, true)?;
                self.send_fake_key(XK_TAB, false)?;
                self.send_fake_key(XK_ALT_L, false)?;
            }
            AndroidNavButton::Notifications | AndroidNavButton::PowerDialog => {
                self.send_fake_key(XK_ESCAPE, true)?;
                self.send_fake_key(XK_ESCAPE, false)?;
            }
        }
        self.conn
            .flush()
            .map_err(|e| PlatformError::InputFailed(format!("X11 flush failed: {e}")))?;
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "x11rb-xtest"
    }
}

/// Detect primary X11 screen `(width, height, refresh_hz)` via XRandR (safe default 1920x1080@60 if headless).
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let screen = &conn.setup().roots[screen_num];
        let rect = clamp_monitor_rect_to_root(
            query_primary_monitor_rect(&conn, screen.root),
            screen.width_in_pixels.max(320),
            screen.height_in_pixels.max(240),
        );
        return (
            rect.width.max(320),
            rect.height.max(240),
            rect.refresh_hz.clamp(24, 500),
        );
    }
    (1920, 1080, 60)
}

fn vk_to_x11_keysym(vk: u32) -> Option<u32> {
    match vk {
        0x08 => Some(0xFF08), // BackSpace
        0x09 => Some(0xFF09), // Tab
        0x0D => Some(0xFF0D), // Return
        0x1B => Some(0xFF1B), // Escape
        0x20 => Some(0x0020), // space
        0x21 => Some(0xFF55), // Page_Up
        0x22 => Some(0xFF56), // Page_Down
        0x23 => Some(0xFF57), // End
        0x24 => Some(0xFF50), // Home
        0x25 => Some(0xFF51), // Left
        0x26 => Some(0xFF52), // Up
        0x27 => Some(0xFF53), // Right
        0x28 => Some(0xFF54), // Down
        0x2D => Some(0xFF63), // Insert
        0x2E => Some(0xFFFF), // Delete
        0x30..=0x39 => Some(vk),
        0x41..=0x5A => Some(vk + 32), // lowercase ASCII keysym
        0x70..=0x7B => Some(0xFFBE + (vk - 0x70)), // F1..F12
        0xBA => Some(b';' as u32),
        0xBB => Some(b'=' as u32),
        0xBC => Some(b',' as u32),
        0xBD => Some(b'-' as u32),
        0xBE => Some(b'.' as u32),
        0xBF => Some(b'/' as u32),
        0xC0 => Some(b'`' as u32),
        0xDB => Some(b'[' as u32),
        0xDC => Some(b'\\' as u32),
        0xDD => Some(b']' as u32),
        0xDE => Some(b'\'' as u32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_primary_monitor_clamp_and_pointer_mapping() {
        let primary = X11MonitorRect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_hz: 144,
        };
        let clamped = clamp_monitor_rect_to_root(Some(primary), 3840, 1080);
        assert_eq!(clamped, primary);

        assert_eq!(map_norm_to_x11_coord(0.0, 0.0, clamped), (1920, 0));
        assert_eq!(map_norm_to_x11_coord(1.0, 1.0, clamped), (3839, 1079));

        let fb = clamp_monitor_rect_to_root(None, 2560, 1440);
        assert_eq!(
            fb,
            X11MonitorRect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                refresh_hz: 60,
            }
        );
    }

    #[test]
    fn xrandr_mode_refresh_rate_calculation() {
        // 1920x1080 @ 60Hz CVT: dot_clock=148_500_000, htotal=2200, vtotal=1125
        assert_eq!(
            compute_mode_refresh_hz(148_500_000, 2200, 1125, false, false),
            60
        );
        // 1920x1080 @ 144Hz: dot_clock=356_400_000, htotal=2200, vtotal=1125
        assert_eq!(
            compute_mode_refresh_hz(356_400_000, 2200, 1125, false, false),
            144
        );
        // 2560x1440 @ 240Hz: dot_clock=996_500_000, htotal=2720, vtotal=1526
        assert_eq!(
            compute_mode_refresh_hz(996_500_000, 2720, 1526, false, false),
            240
        );
        // Degenerate zero timings safely fall back to 60Hz
        assert_eq!(compute_mode_refresh_hz(0, 0, 0, false, false), 60);
    }
}

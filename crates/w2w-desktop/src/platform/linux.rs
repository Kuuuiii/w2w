//! Linux pure-Rust X11 (`x11rb`) screen capture & XTest input injection with Wayland detection.
//!
//! Uses pure-Rust `x11rb` wire protocol with zero C library linkage, ensuring clean static builds
//! on `x86_64-unknown-linux-musl`.

use std::env;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use w2w_proto::{AndroidNavButton, PointerAction};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as RandrExt;
use x11rb::protocol::xproto::{
    ConnectionExt as XprotoExt, ImageFormat, Window, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as XtestExt;
use x11rb::rust_connection::RustConnection;

use super::{
    InputInjector, PixelFormat, PlatformError, PlatformHostNotice, ScreenCapturer, ScreenFrame,
    MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT,
};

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
struct X11MonitorRect {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

/// Query the XRandR primary output CRTC rectangle `(x, y, w, h)` on `root`.
/// Falls back to the first active CRTC anchored at `(0, 0)` (or any active CRTC) if no explicit
/// primary output is configured, and returns `None` when XRandR is unavailable so callers can
/// smoothly fall back to the full `root` window.
fn query_primary_monitor_rect(conn: &RustConnection, root: Window) -> Option<X11MonitorRect> {
    let res = conn
        .randr_get_screen_resources_current(root)
        .ok()?
        .reply()
        .ok()?;
    let ts = res.config_timestamp;

    if let Ok(cookie) = conn.randr_get_output_primary(root) {
        if let Ok(primary) = cookie.reply() {
            if primary.output != 0 {
                if let Some(rect) = query_output_crtc_rect(conn, primary.output, ts) {
                    return Some(rect);
                }
            }
        }
    }

    let mut fallback: Option<X11MonitorRect> = None;
    for &output in &res.outputs {
        if let Some(rect) = query_output_crtc_rect(conn, output, ts) {
            if rect.x == 0 && rect.y == 0 {
                return Some(rect);
            }
            if fallback.is_none() {
                fallback = Some(rect);
            }
        }
    }
    fallback
}

fn query_output_crtc_rect(
    conn: &RustConnection,
    output: u32,
    config_timestamp: u32,
) -> Option<X11MonitorRect> {
    let info = conn
        .randr_get_output_info(output, config_timestamp)
        .ok()?
        .reply()
        .ok()?;
    if info.crtc == 0 {
        return None;
    }
    let crtc = conn
        .randr_get_crtc_info(info.crtc, config_timestamp)
        .ok()?
        .reply()
        .ok()?;
    if crtc.width == 0 || crtc.height == 0 {
        return None;
    }
    Some(X11MonitorRect {
        x: crtc.x,
        y: crtc.y,
        width: crtc.width,
        height: crtc.height,
    })
}

/// Clamp an optional XRandR monitor rect into the root window bounds `(0, 0, root_w, root_h)` so
/// `get_image` never raises `BadMatch` during hotplug/display reconfiguration.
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

/// Pure-Rust X11 screen capturer using XRandR primary monitor alignment + `xproto::get_image`.
pub struct LinuxScreenCapturer {
    conn: RustConnection,
    root: Window,
    monitor_rect: X11MonitorRect,
    last_rect_refresh: Instant,
}

impl LinuxScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        match x11rb::connect(None) {
            Ok((conn, screen_num)) => {
                let screen = &conn.setup().roots[screen_num];
                let root = screen.root;
                let root_w = screen.width_in_pixels.max(1);
                let root_h = screen.height_in_pixels.max(1);
                let monitor_rect = clamp_monitor_rect_to_root(
                    query_primary_monitor_rect(&conn, root),
                    root_w,
                    root_h,
                );
                Ok(Self {
                    conn,
                    root,
                    monitor_rect,
                    last_rect_refresh: Instant::now(),
                })
            }
            Err(err) => {
                if is_wayland_session() {
                    Err(PlatformError::WaylandPortalRequired(format!(
                        "X11 display unavailable under Wayland ({err}). Enable xdg-desktop-portal PipeWire ScreenCast or run an X11/XWayland session."
                    )))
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
            self.monitor_rect = clamp_monitor_rect_to_root(
                query_primary_monitor_rect(&self.conn, self.root),
                geom.width,
                geom.height,
            );
        }
        let rect = clamp_monitor_rect_to_root(Some(self.monitor_rect), geom.width, geom.height);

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

        let expected = (rect.width as usize) * (rect.height as usize) * 4;
        if img.data.len() < expected {
            return Err(PlatformError::CaptureFailed(format!(
                "unexpected X11 ZPixmap byte count: {} < {}",
                img.data.len(),
                expected
            )));
        }

        // Typical 24/32-bit little-endian X11 ZPixmap layout is BGRX -> pass directly as BGRA.
        let bgra = img.data[..expected].to_vec();
        ScreenFrame::new_with_format(
            rect.width as u32,
            rect.height as u32,
            PixelFormat::Bgra,
            bgra,
        )
    }

    fn backend_name(&self) -> &'static str {
        if is_wayland_session() {
            "x11rb-xwayland"
        } else {
            "x11rb-x11"
        }
    }
}

/// Pure-Rust X11 XTest input injector aligned to the XRandR primary monitor rectangle.
pub struct LinuxInputInjector {
    conn: RustConnection,
    root: Window,
    monitor_rect: X11MonitorRect,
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
            monitor_rect,
            last_dim_refresh: Instant::now(),
            min_keycode,
            keysyms_per_keycode,
            keysyms,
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
                    self.monitor_rect = clamp_monitor_rect_to_root(
                        query_primary_monitor_rect(&self.conn, self.root),
                        geom.width,
                        geom.height,
                    );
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
        let (x, y) = map_norm_to_x11_coord(x_norm, y_norm, self.monitor_rect);

        self.conn
            .xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, self.root, x, y, 0)
            .map_err(|e| PlatformError::InputFailed(format!("xtest motion failed: {e}")))?;

        match action {
            PointerAction::Move => {}
            PointerAction::Down => {
                let x_btn = match button {
                    1 => 3, // right
                    2 => 2, // middle
                    _ => 1, // left
                };
                self.conn
                    .xtest_fake_input(BUTTON_PRESS_EVENT, x_btn, 0, self.root, 0, 0, 0)
                    .map_err(|e| PlatformError::InputFailed(format!("xtest button down: {e}")))?;
            }
            PointerAction::Up => {
                let x_btn = match button {
                    1 => 3,
                    2 => 2,
                    _ => 1,
                };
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

/// Detect primary X11 screen `(width, height, refresh_hz)` (safe default 1920x1080@60 if headless).
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    if let Ok((conn, screen_num)) = x11rb::connect(None) {
        let screen = &conn.setup().roots[screen_num];
        let rect = clamp_monitor_rect_to_root(
            query_primary_monitor_rect(&conn, screen.root),
            screen.width_in_pixels.max(320),
            screen.height_in_pixels.max(240),
        );
        return (rect.width.max(320), rect.height.max(240), 60);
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
        // Dual monitor root 3840x1080, primary monitor on the right at (1920, 0, 1920, 1080)
        let primary = X11MonitorRect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let clamped = clamp_monitor_rect_to_root(Some(primary), 3840, 1080);
        assert_eq!(clamped, primary);

        assert_eq!(map_norm_to_x11_coord(0.0, 0.0, clamped), (1920, 0));
        assert_eq!(map_norm_to_x11_coord(1.0, 1.0, clamped), (3839, 1079));

        // Fallback to full root when RandR unavailable
        let fb = clamp_monitor_rect_to_root(None, 2560, 1440);
        assert_eq!(
            fb,
            X11MonitorRect {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440
            }
        );
    }
}

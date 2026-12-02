//! macOS screen capture and input injection via standard CoreGraphics / CoreFoundation FFI,
//! with RAII guards (`CgImage`, `CfData`, `CgEvent`) and locale/config helpers.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null;

use w2w_proto::{AndroidNavButton, PointerAction};

use super::{
    InputInjector, PixelFormat, PlatformError, ScreenCapturer, ScreenFrame, MOD_ALT, MOD_CTRL,
    MOD_META, MOD_SHIFT,
};

type CGDirectDisplayID = u32;
type CGImageRef = *const c_void;
type CGDataProviderRef = *const c_void;
type CFDataRef = *const c_void;
type CFTypeRef = *const c_void;
type CGEventRef = *mut c_void;
type CGEventSourceRef = *const c_void;
type CGEventType = u32;
type CGMouseButton = u32;
type CGEventTapLocation = u32;
type CGScrollEventUnit = u32;
type CGKeyCode = u16;
type CGEventFlags = u64;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

const K_CG_HID_EVENT_TAP: CGEventTapLocation = 0;
const K_CG_SCROLL_EVENT_UNIT_LINE: CGScrollEventUnit = 1;

const K_CG_EVENT_LEFT_MOUSE_DOWN: CGEventType = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: CGEventType = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: CGEventType = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: CGEventType = 4;
const K_CG_EVENT_MOUSE_MOVED: CGEventType = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: CGEventType = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: CGEventType = 7;
const K_CG_EVENT_OTHER_MOUSE_DOWN: CGEventType = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: CGEventType = 26;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: CGEventType = 27;

const K_CG_MOUSE_BUTTON_LEFT: CGMouseButton = 0;
const K_CG_MOUSE_BUTTON_RIGHT: CGMouseButton = 1;
const K_CG_MOUSE_BUTTON_CENTER: CGMouseButton = 2;

const K_CG_EVENT_FLAG_MASK_SHIFT: CGEventFlags = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: CGEventFlags = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: CGEventFlags = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: CGEventFlags = 0x0010_0000;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
    fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;
    fn CGDisplayCreateImage(display: CGDirectDisplayID) -> CGImageRef;
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageGetBytesPerRow(image: CGImageRef) -> usize;
    fn CGImageGetDataProvider(image: CGImageRef) -> CGDataProviderRef;
    fn CGDataProviderCopyData(provider: CGDataProviderRef) -> CFDataRef;
    fn CGImageRelease(image: CGImageRef);

    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: CGEventType,
        mouse_cursor_position: CGPoint,
        mouse_button: CGMouseButton,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(
        source: CGEventSourceRef,
        units: CGScrollEventUnit,
        wheel_count: u32,
        wheel1: i32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: CGKeyCode,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventSetFlags(event: CGEventRef, flags: CGEventFlags);
    fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
    fn CFDataGetLength(the_data: CFDataRef) -> isize;
    fn CFRelease(cf: CFTypeRef);
}

/// RAII guard for an owned `CGImageRef`; calls `CGImageRelease` on drop.
struct CgImage(CGImageRef);

impl CgImage {
    fn capture_display(display_id: CGDirectDisplayID) -> Option<Self> {
        // SAFETY: `CGDisplayCreateImage` returns an owned `CGImageRef` or null.
        let raw = unsafe { CGDisplayCreateImage(display_id) };
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn width(&self) -> usize {
        // SAFETY: `self.0` is a valid non-null `CGImageRef`.
        unsafe { CGImageGetWidth(self.0) }
    }

    fn height(&self) -> usize {
        // SAFETY: `self.0` is a valid non-null `CGImageRef`.
        unsafe { CGImageGetHeight(self.0) }
    }

    fn bytes_per_row(&self) -> usize {
        // SAFETY: `self.0` is a valid non-null `CGImageRef`.
        unsafe { CGImageGetBytesPerRow(self.0) }
    }

    fn copy_data(&self) -> Option<CfData> {
        // SAFETY: `self.0` is a valid non-null `CGImageRef`; provider is borrowed from `self.0`.
        let provider = unsafe { CGImageGetDataProvider(self.0) };
        if provider.is_null() {
            return None;
        }
        // SAFETY: `CGDataProviderCopyData` returns an owned `CFDataRef` or null.
        let cf_data = unsafe { CGDataProviderCopyData(provider) };
        if cf_data.is_null() {
            None
        } else {
            Some(CfData(cf_data))
        }
    }
}

impl Drop for CgImage {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null `CGImageRef`.
        unsafe {
            CGImageRelease(self.0);
        }
    }
}

/// RAII guard for an owned `CFDataRef`; calls `CFRelease` on drop.
struct CfData(CFDataRef);

impl CfData {
    fn as_slice(&self) -> Option<&[u8]> {
        // SAFETY: `self.0` is a valid non-null `CFDataRef` whose bytes remain immutable until drop.
        unsafe {
            let ptr = CFDataGetBytePtr(self.0);
            let len = CFDataGetLength(self.0);
            if ptr.is_null() || len < 0 {
                None
            } else {
                Some(std::slice::from_raw_parts(ptr, len as usize))
            }
        }
    }
}

impl Drop for CfData {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null `CFDataRef`.
        unsafe {
            CFRelease(self.0);
        }
    }
}

/// RAII guard for an owned `CGEventRef`; calls `CFRelease` on drop.
struct CgEvent(CGEventRef);

impl CgEvent {
    fn from_raw(raw: CGEventRef) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn set_flags(&self, flags: CGEventFlags) {
        // SAFETY: `self.0` is a valid non-null `CGEventRef`.
        unsafe {
            CGEventSetFlags(self.0, flags);
        }
    }

    fn post(&self) {
        // SAFETY: `self.0` is a valid non-null `CGEventRef`.
        unsafe {
            CGEventPost(K_CG_HID_EVENT_TAP, self.0);
        }
    }
}

impl Drop for CgEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null `CGEventRef` (CoreFoundation bridged type).
        unsafe {
            CFRelease(self.0.cast());
        }
    }
}

/// macOS CoreGraphics primary display capturer.
pub struct MacScreenCapturer {
    display_id: CGDirectDisplayID,
}

impl MacScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        // SAFETY: `CGMainDisplayID` is a stateless CoreGraphics query.
        let display_id = unsafe { CGMainDisplayID() };
        if display_id == 0 {
            return Err(PlatformError::DisplayUnavailable(
                "CGMainDisplayID returned 0".into(),
            ));
        }
        Ok(Self { display_id })
    }
}

impl ScreenCapturer for MacScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        let image = CgImage::capture_display(self.display_id).ok_or_else(|| {
            PlatformError::CaptureFailed(
                "CGDisplayCreateImage returned null (check Screen Recording permission)".into(),
            )
        })?;
        let width = image.width();
        let height = image.height();
        let bytes_per_row = image.bytes_per_row();
        if width == 0 || height == 0 {
            return Err(PlatformError::CaptureFailed(
                "CGImage dimensions are zero".into(),
            ));
        }

        let cf_data = image.copy_data().ok_or_else(|| {
            PlatformError::CaptureFailed("CGDataProviderCopyData returned null".into())
        })?;
        let raw = cf_data
            .as_slice()
            .ok_or_else(|| PlatformError::CaptureFailed("CFDataGetBytePtr returned null".into()))?;
        let required = height.saturating_sub(1) * bytes_per_row + width * 4;
        if raw.len() < required {
            return Err(PlatformError::CaptureFailed(
                "CFData buffer shorter than expected display image".into(),
            ));
        }

        let row_bytes = width * 4;
        let mut bgra = Vec::with_capacity(row_bytes * height);
        for y in 0..height {
            let row_start = y * bytes_per_row;
            bgra.extend_from_slice(&raw[row_start..row_start + row_bytes]);
        }
        ScreenFrame::new_with_format(width as u32, height as u32, PixelFormat::Bgra, bgra)
    }

    fn backend_name(&self) -> &'static str {
        "macos-coregraphics"
    }
}

/// macOS CoreGraphics `CGEventPost` input injector with held mouse button drag tracking.
pub struct MacInputInjector {
    /// Bitmask of currently pressed mouse buttons: bit 0 = left, bit 1 = right, bit 2 = middle/other.
    held_buttons: u8,
}

impl MacInputInjector {
    pub fn new() -> Self {
        Self { held_buttons: 0 }
    }

    fn button_bit(button: u8) -> u8 {
        match button {
            1 => 1 << 1,
            2 => 1 << 2,
            _ => 1 << 0,
        }
    }

    fn move_event_for_held(&self) -> (CGEventType, CGMouseButton) {
        if (self.held_buttons & (1 << 0)) != 0 {
            (K_CG_EVENT_LEFT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_LEFT)
        } else if (self.held_buttons & (1 << 1)) != 0 {
            (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_RIGHT)
        } else if (self.held_buttons & (1 << 2)) != 0 {
            (K_CG_EVENT_OTHER_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_CENTER)
        } else {
            (K_CG_EVENT_MOUSE_MOVED, K_CG_MOUSE_BUTTON_LEFT)
        }
    }

    fn post_mouse(ev_type: CGEventType, point: CGPoint, cg_btn: CGMouseButton) {
        // SAFETY: `CGEventCreateMouseEvent` returns an owned `CGEventRef` wrapped in RAII `CgEvent`.
        let ev =
            unsafe { CgEvent::from_raw(CGEventCreateMouseEvent(null(), ev_type, point, cg_btn)) };
        if let Some(ev) = ev {
            ev.post();
        }
    }

    fn post_key(vk: CGKeyCode, pressed: bool, flags: CGEventFlags) -> Result<(), PlatformError> {
        // SAFETY: `CGEventCreateKeyboardEvent` returns an owned `CGEventRef` wrapped in RAII `CgEvent`.
        let ev = unsafe { CgEvent::from_raw(CGEventCreateKeyboardEvent(null(), vk, pressed)) }
            .ok_or_else(|| {
                PlatformError::InputFailed("CGEventCreateKeyboardEvent returned null".into())
            })?;
        if flags != 0 {
            ev.set_flags(flags);
        }
        ev.post();
        Ok(())
    }
}

impl Default for MacInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl InputInjector for MacInputInjector {
    fn inject_pointer(
        &mut self,
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        button: u8,
        delta_y: f32,
    ) -> Result<(), PlatformError> {
        // SAFETY: Stateless CoreGraphics main display size queries.
        let (width, height) = unsafe {
            let display = CGMainDisplayID();
            (
                CGDisplayPixelsWide(display).max(1) as f64,
                CGDisplayPixelsHigh(display).max(1) as f64,
            )
        };
        let point = CGPoint {
            x: (x_norm.clamp(0.0, 1.0) as f64) * (width - 1.0),
            y: (y_norm.clamp(0.0, 1.0) as f64) * (height - 1.0),
        };

        match action {
            PointerAction::Move => {
                let (ev_type, cg_btn) = self.move_event_for_held();
                Self::post_mouse(ev_type, point, cg_btn);
            }
            PointerAction::Down => {
                self.held_buttons |= Self::button_bit(button);
                let (ev_type, cg_btn) = match button {
                    1 => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_RIGHT),
                    2 => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_MOUSE_BUTTON_CENTER),
                    _ => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_LEFT),
                };
                Self::post_mouse(ev_type, point, cg_btn);
            }
            PointerAction::Up => {
                self.held_buttons &= !Self::button_bit(button);
                let (ev_type, cg_btn) = match button {
                    1 => (K_CG_EVENT_RIGHT_MOUSE_UP, K_CG_MOUSE_BUTTON_RIGHT),
                    2 => (K_CG_EVENT_OTHER_MOUSE_UP, K_CG_MOUSE_BUTTON_CENTER),
                    _ => (K_CG_EVENT_LEFT_MOUSE_UP, K_CG_MOUSE_BUTTON_LEFT),
                };
                Self::post_mouse(ev_type, point, cg_btn);
            }
            PointerAction::Scroll => {
                Self::post_mouse(K_CG_EVENT_MOUSE_MOVED, point, K_CG_MOUSE_BUTTON_LEFT);
                let lines = (delta_y * 3.0).round() as i32;
                // SAFETY: `CGEventCreateScrollWheelEvent` returns an owned `CGEventRef` wrapped in RAII `CgEvent`.
                let scroll_ev = unsafe {
                    CgEvent::from_raw(CGEventCreateScrollWheelEvent(
                        null(),
                        K_CG_SCROLL_EVENT_UNIT_LINE,
                        1,
                        lines,
                    ))
                };
                if let Some(ev) = scroll_ev {
                    ev.post();
                }
            }
        }
        Ok(())
    }

    fn inject_key(
        &mut self,
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    ) -> Result<(), PlatformError> {
        let Some(cg_key) = vk_to_macos_keycode(key_code) else {
            return Ok(());
        };
        let mut flags: CGEventFlags = 0;
        if (modifiers & MOD_SHIFT) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_SHIFT;
        }
        if (modifiers & MOD_CTRL) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_CONTROL;
        }
        if (modifiers & MOD_ALT) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_ALTERNATE;
        }
        if (modifiers & MOD_META) != 0 {
            flags |= K_CG_EVENT_FLAG_MASK_COMMAND;
        }
        Self::post_key(cg_key, pressed, flags)
    }

    fn inject_android_nav(&mut self, action: AndroidNavButton) -> Result<(), PlatformError> {
        match action {
            AndroidNavButton::Back => {
                Self::post_key(33, true, K_CG_EVENT_FLAG_MASK_COMMAND)?;
                Self::post_key(33, false, K_CG_EVENT_FLAG_MASK_COMMAND)?;
            }
            AndroidNavButton::Home => {
                Self::post_key(4, true, K_CG_EVENT_FLAG_MASK_COMMAND)?;
                Self::post_key(4, false, K_CG_EVENT_FLAG_MASK_COMMAND)?;
            }
            AndroidNavButton::Recents => {
                Self::post_key(48, true, K_CG_EVENT_FLAG_MASK_COMMAND)?;
                Self::post_key(48, false, K_CG_EVENT_FLAG_MASK_COMMAND)?;
            }
            AndroidNavButton::Notifications | AndroidNavButton::PowerDialog => {
                Self::post_key(53, true, 0)?;
                Self::post_key(53, false, 0)?;
            }
        }
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "macos-cgevent"
    }
}

/// Detect primary macOS display `(width, height, refresh_hz)`.
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    // SAFETY: Stateless CoreGraphics main display dimension queries.
    unsafe {
        let display = CGMainDisplayID();
        if display != 0 {
            let w = CGDisplayPixelsWide(display).clamp(320, u16::MAX as usize) as u16;
            let h = CGDisplayPixelsHigh(display).clamp(240, u16::MAX as usize) as u16;
            return (w, h, 60);
        }
    }
    (1920, 1080, 60)
}

/// Detect the macOS preferred user language via `defaults read -g AppleLanguages`.
pub fn detect_os_locale() -> Option<String> {
    let out = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLanguages"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line
            .trim()
            .trim_matches(|c| c == '"' || c == ',' || c == '(' || c == ')');
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Return `~/Library/Application Support/w2w` configuration directory.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|p| {
        PathBuf::from(p)
            .join("Library")
            .join("Application Support")
            .join("w2w")
    })
}

fn vk_to_macos_keycode(vk: u32) -> Option<CGKeyCode> {
    match vk {
        0x08 => Some(51),  // Delete/Backspace
        0x09 => Some(48),  // Tab
        0x0D => Some(36),  // Return
        0x1B => Some(53),  // Escape
        0x20 => Some(49),  // Space
        0x25 => Some(123), // Left
        0x26 => Some(126), // Up
        0x27 => Some(124), // Right
        0x28 => Some(125), // Down
        0x2E => Some(117), // Forward Delete
        0x30 => Some(29),  // 0
        0x31 => Some(18),  // 1
        0x32 => Some(19),  // 2
        0x33 => Some(20),  // 3
        0x34 => Some(21),  // 4
        0x35 => Some(23),  // 5
        0x36 => Some(22),  // 6
        0x37 => Some(26),  // 7
        0x38 => Some(28),  // 8
        0x39 => Some(25),  // 9
        0x41 => Some(0),   // A
        0x42 => Some(11),  // B
        0x43 => Some(8),   // C
        0x44 => Some(2),   // D
        0x45 => Some(14),  // E
        0x46 => Some(3),   // F
        0x47 => Some(5),   // G
        0x48 => Some(4),   // H
        0x49 => Some(34),  // I
        0x4A => Some(38),  // J
        0x4B => Some(40),  // K
        0x4C => Some(37),  // L
        0x4D => Some(46),  // M
        0x4E => Some(45),  // N
        0x4F => Some(31),  // O
        0x50 => Some(35),  // P
        0x51 => Some(12),  // Q
        0x52 => Some(15),  // R
        0x53 => Some(1),   // S
        0x54 => Some(17),  // T
        0x55 => Some(32),  // U
        0x56 => Some(9),   // V
        0x57 => Some(13),  // W
        0x58 => Some(7),   // X
        0x59 => Some(16),  // Y
        0x5A => Some(6),   // Z
        0x70 => Some(122), // F1
        0x71 => Some(120), // F2
        0x72 => Some(99),  // F3
        0x73 => Some(118), // F4
        0x74 => Some(96),  // F5
        0x75 => Some(97),  // F6
        0x76 => Some(98),  // F7
        0x77 => Some(100), // F8
        0x78 => Some(101), // F9
        0x79 => Some(109), // F10
        0x7A => Some(103), // F11
        0x7B => Some(111), // F12
        _ => None,
    }
}

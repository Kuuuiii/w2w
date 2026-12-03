//! macOS screen capture (ScreenCaptureKit via `crate::gpu_macos::MacSckCapturer`) and
//! CoreGraphics `CGEventPost` input injection (including Gaming Mode relative mouse deltas),
//! plus ProMotion display metrics and locale/config helpers.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null;

use w2w_proto::{hid_usage_to_win_vk, AndroidNavButton, GamingInputPacket, PointerAction};

use super::{
    CaptureOutcome, InputInjector, PixelFormat, PlatformError, ScreenCapturer, ScreenFrame,
    MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT,
};

type CGDirectDisplayID = u32;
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

const K_CG_MOUSE_EVENT_DELTA_X: u32 = 4;
const K_CG_MOUSE_EVENT_DELTA_Y: u32 = 5;

const K_CG_EVENT_FLAG_MASK_SHIFT: CGEventFlags = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: CGEventFlags = 0x0004_0000;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: CGEventFlags = 0x0008_0000;
const K_CG_EVENT_FLAG_MASK_COMMAND: CGEventFlags = 0x0010_0000;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
    fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;

    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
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
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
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

    fn location(&self) -> CGPoint {
        // SAFETY: `self.0` is a valid non-null `CGEventRef`.
        unsafe { CGEventGetLocation(self.0) }
    }

    fn set_flags(&self, flags: CGEventFlags) {
        // SAFETY: `self.0` is a valid non-null `CGEventRef`.
        unsafe {
            CGEventSetFlags(self.0, flags);
        }
    }

    fn set_integer_field(&self, field: u32, value: i64) {
        // SAFETY: `self.0` is a valid non-null `CGEventRef`.
        unsafe {
            CGEventSetIntegerValueField(self.0, field, value);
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

/// macOS ScreenCaptureKit primary display capturer (macOS 12.3+, replaces removed `CGDisplayCreateImage`).
pub struct MacScreenCapturer {
    inner: crate::gpu_macos::MacSckCapturer,
    first_frame_seen: bool,
}

impl MacScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        let (_, _, hz) = crate::gpu_macos::display_metrics();
        let inner = crate::gpu_macos::MacSckCapturer::new(hz as u32, false)
            .map_err(PlatformError::CaptureFailed)?;
        Ok(Self {
            inner,
            first_frame_seen: false,
        })
    }
}

impl ScreenCapturer for MacScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        let wait_ms = if self.first_frame_seen { 50 } else { 500 };
        match self
            .inner
            .copy_latest_rgba(wait_ms)
            .map_err(PlatformError::CaptureFailed)?
        {
            Some((width, height, rgba)) => {
                self.first_frame_seen = true;
                ScreenFrame::new_with_format(width, height, PixelFormat::Rgba, rgba)
            }
            None => Err(PlatformError::CaptureFailed(
                "ScreenCaptureKit produced no frame within timeout (check Screen Recording permission)"
                    .into(),
            )),
        }
    }

    fn capture_frame_if_changed(&mut self) -> Result<CaptureOutcome, PlatformError> {
        let wait_ms = if self.first_frame_seen { 0 } else { 250 };
        match self
            .inner
            .copy_latest_rgba(wait_ms)
            .map_err(PlatformError::CaptureFailed)?
        {
            Some((width, height, rgba)) => {
                self.first_frame_seen = true;
                Ok(CaptureOutcome::Frame(ScreenFrame::new_with_format(
                    width,
                    height,
                    PixelFormat::Rgba,
                    rgba,
                )?))
            }
            None => Ok(CaptureOutcome::Unchanged),
        }
    }

    fn backend_name(&self) -> &'static str {
        "macos-screencapturekit"
    }
}

/// macOS CoreGraphics `CGEventPost` input injector with held mouse button drag tracking
/// and Gaming Mode relative mouse delta (`kCGMouseEventDeltaX` / `kCGMouseEventDeltaY`) support.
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

    fn logical_display_size() -> (f64, f64) {
        // SAFETY: Stateless CoreGraphics main display point-dimension queries.
        unsafe {
            let display = CGMainDisplayID();
            (
                CGDisplayPixelsWide(display).max(1) as f64,
                CGDisplayPixelsHigh(display).max(1) as f64,
            )
        }
    }

    fn current_cursor_location() -> CGPoint {
        // SAFETY: `CGEventCreate(NULL)` returns an owned dummy `CGEventRef` holding current cursor location.
        if let Some(ev) = unsafe { CgEvent::from_raw(CGEventCreate(null())) } {
            return ev.location();
        }
        let (w, h) = Self::logical_display_size();
        CGPoint {
            x: w * 0.5,
            y: h * 0.5,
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

    fn post_mouse_rel(
        ev_type: CGEventType,
        point: CGPoint,
        cg_btn: CGMouseButton,
        dx: i32,
        dy: i32,
    ) {
        // SAFETY: `CGEventCreateMouseEvent` returns an owned `CGEventRef` wrapped in RAII `CgEvent`.
        let ev =
            unsafe { CgEvent::from_raw(CGEventCreateMouseEvent(null(), ev_type, point, cg_btn)) };
        if let Some(ev) = ev {
            ev.set_integer_field(K_CG_MOUSE_EVENT_DELTA_X, dx as i64);
            ev.set_integer_field(K_CG_MOUSE_EVENT_DELTA_Y, dy as i64);
            ev.post();
        }
    }

    fn post_scroll(lines: i32) {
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
        let (width, height) = Self::logical_display_size();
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
                Self::post_scroll(lines);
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
                let (width, height) = Self::logical_display_size();
                let cur = Self::current_cursor_location();
                let target = CGPoint {
                    x: (cur.x + dx as f64).clamp(0.0, (width - 1.0).max(0.0)),
                    y: (cur.y + dy as f64).clamp(0.0, (height - 1.0).max(0.0)),
                };

                if dx != 0 || dy != 0 {
                    let (ev_type, cg_btn) = self.move_event_for_held();
                    Self::post_mouse_rel(ev_type, target, cg_btn, dx, dy);
                }

                for bit in 0..3u8 {
                    let mask = 1u8 << bit;
                    if (changed_mask & mask) != 0 {
                        let down = (buttons_mask & mask) != 0;
                        if down {
                            self.held_buttons |= Self::button_bit(bit);
                        } else {
                            self.held_buttons &= !Self::button_bit(bit);
                        }
                        let (ev_type, cg_btn) = match (bit, down) {
                            (1, true) => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_RIGHT),
                            (1, false) => (K_CG_EVENT_RIGHT_MOUSE_UP, K_CG_MOUSE_BUTTON_RIGHT),
                            (2, true) => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_MOUSE_BUTTON_CENTER),
                            (2, false) => (K_CG_EVENT_OTHER_MOUSE_UP, K_CG_MOUSE_BUTTON_CENTER),
                            (_, true) => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_LEFT),
                            (_, false) => (K_CG_EVENT_LEFT_MOUSE_UP, K_CG_MOUSE_BUTTON_LEFT),
                        };
                        Self::post_mouse(ev_type, target, cg_btn);
                    }
                }

                if wheel_v != 0 {
                    let mut lines = ((wheel_v as f32 / 120.0) * 3.0).round() as i32;
                    if lines == 0 {
                        lines = wheel_v.signum() as i32;
                    }
                    Self::post_scroll(lines);
                }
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

    fn backend_name(&self) -> &'static str {
        "macos-cgevent"
    }
}

/// Detect primary macOS display physical `(width, height, refresh_hz)` (supports 120Hz ProMotion).
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    crate::gpu_macos::display_metrics()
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

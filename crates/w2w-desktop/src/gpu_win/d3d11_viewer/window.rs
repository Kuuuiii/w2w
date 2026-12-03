//! Win32 borderless fullscreen window (multi-monitor & DPI-aware), Raw Input (`WM_INPUT` at
//! 500-1000Hz for Pointer Lock), unlocked absolute mouse mapping (`MouseAbs`), RAII
//! `PointerLockGuard`, 6-KRO keyboard tracking, local hotkeys, 3-second shortcut OSD banner,
//! and re-entrancy-safe `WndProc`.

use std::cell::Cell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use w2w_proto::{win_vk_to_hid_usage, GamingInputPacket};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    FrameRect, GetMonitorInfoW, GetStockObject, MonitorFromPoint, MonitorFromWindow,
    ScreenToClient, SelectObject, SetBkMode, SetTextColor, DEFAULT_GUI_FONT, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RAWKEYBOARD, RAWMOUSE, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, LoadCursorW, PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowCursor, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, MSG, PM_REMOVE,
    RI_KEY_BREAK, RI_KEY_E0, RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, RI_MOUSE_BUTTON_5_DOWN,
    RI_MOUSE_BUTTON_5_UP, RI_MOUSE_HWHEEL, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP,
    RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_MIDDLE_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_DOWN,
    RI_MOUSE_RIGHT_BUTTON_UP, RI_MOUSE_WHEEL, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOW, SW_SHOWNOACTIVATE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_INPUT, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SIZE, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use super::presenter::PresentedViewport;
use crate::logger::{log_info, log_warn};
use crate::platform::windows::MouseRelCoalescer;

pub(super) const WM_APP_NEW_FRAME: u32 = WM_APP + 1;
pub(super) const WM_APP_CLOSE_VIEWER: u32 = WM_APP + 2;

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;

pub(super) fn format_viewer_window_title(base_title: &str, locked: bool) -> String {
    if locked {
        format!("{base_title} [POINTER LOCKED · Ctrl+Alt+Shift+G: Unlock · Ctrl+Alt+Shift+Q: Exit]")
    } else {
        format!("{base_title} [Ctrl+Alt+Shift+G: Pointer Lock · Ctrl+Alt+Shift+Q: Exit]")
    }
}

pub(super) const SHORTCUT_OSD_TEXT: &str =
    "Ctrl+Alt+Shift+G: Pointer Lock · Ctrl+Alt+Shift+O: HUD · Ctrl+Alt+Shift+Q: Exit";

/// RAII pointer-lock guard guaranteeing `ClipCursor(NULL)` + `ShowCursor(TRUE)` on drop.
struct PointerLockGuard {
    locked: bool,
    atomic: Arc<AtomicBool>,
}

impl PointerLockGuard {
    fn new(atomic: Arc<AtomicBool>) -> Self {
        Self {
            locked: false,
            atomic,
        }
    }

    fn is_locked(&self) -> bool {
        self.locked
    }

    fn set(&mut self, hwnd: HWND, lock: bool) {
        if self.locked == lock {
            return;
        }
        self.locked = lock;
        self.atomic.store(lock, Ordering::Release);
        // SAFETY: `ClipCursor` / `ShowCursor` / `GetClientRect` / `ClientToScreen` are called on
        // the window-owning UI thread with a valid `hwnd`.
        unsafe {
            if lock {
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if GetClientRect(hwnd, &mut rc) != 0 {
                    let mut tl = POINT {
                        x: rc.left,
                        y: rc.top,
                    };
                    let mut br = POINT {
                        x: rc.right,
                        y: rc.bottom,
                    };
                    ClientToScreen(hwnd, &mut tl);
                    ClientToScreen(hwnd, &mut br);
                    let clip = RECT {
                        left: tl.x,
                        top: tl.y,
                        right: br.x,
                        bottom: br.y,
                    };
                    let _ = ClipCursor(&clip);
                }
                while ShowCursor(0) >= 0 {}
                log_info(
                    "gpu_win",
                    "D3D11 Gaming Viewer Pointer Lock ENABLED (Ctrl+Alt+Shift+G to toggle)",
                );
            } else {
                let _ = ClipCursor(null());
                while ShowCursor(1) < 0 {}
                log_info("gpu_win", "D3D11 Gaming Viewer Pointer Lock RELEASED");
            }
        }
    }
}

impl Drop for PointerLockGuard {
    fn drop(&mut self) {
        if self.locked {
            self.locked = false;
            self.atomic.store(false, Ordering::Release);
            // SAFETY: Restores desktop cursor clip and visibility on exit/panic.
            unsafe {
                let _ = ClipCursor(null());
                while ShowCursor(1) < 0 {}
            }
        }
    }
}

/// Mutable state owned exclusively by the D3D11 viewer window thread (referenced via `GWLP_USERDATA`).
pub(super) struct ViewerWindowState {
    hwnd: HWND,
    base_title: String,
    pointer_lock: PointerLockGuard,
    shared_viewport: Rc<Cell<PresentedViewport>>,
    pub(super) should_close: bool,
    pub(super) resized: Option<(u32, u32)>,
    pub(super) hud_visible: bool,
    on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
    mouse_coalescer: MouseRelCoalescer,
    start_instant: Instant,
    input_seq: u32,
    buttons_mask: u8,
    abs_drag_buttons: u8,
    last_abs_u16: Option<(u16, u16)>,
    modifiers_mask: u8,
    active_keys: [u8; 6],
    active_count: u8,
}

impl ViewerWindowState {
    pub(super) fn new(
        hwnd: HWND,
        base_title: String,
        pointer_locked_atomic: Arc<AtomicBool>,
        shared_viewport: Rc<Cell<PresentedViewport>>,
        on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
    ) -> Self {
        Self {
            hwnd,
            base_title,
            pointer_lock: PointerLockGuard::new(pointer_locked_atomic),
            shared_viewport,
            should_close: false,
            resized: None,
            hud_visible: false,
            on_input,
            mouse_coalescer: MouseRelCoalescer::new(),
            start_instant: Instant::now(),
            input_seq: 0,
            buttons_mask: 0,
            abs_drag_buttons: 0,
            last_abs_u16: None,
            modifiers_mask: 0,
            active_keys: [0u8; 6],
            active_count: 0,
        }
    }

    fn update_window_title(&self) {
        let title_wide = to_wide_null(&format_viewer_window_title(
            &self.base_title,
            self.pointer_lock.is_locked(),
        ));
        // SAFETY: `self.hwnd` is a valid live window on this UI thread and `title_wide` is NUL-terminated.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, title_wide.as_ptr());
        }
    }

    pub(super) fn release_pointer_lock(&mut self) {
        if let Some(flushed) = self.mouse_coalescer.flush_now() {
            (self.on_input)(flushed);
        }
        let was_locked = self.pointer_lock.is_locked();
        self.abs_drag_buttons = 0;
        self.pointer_lock.set(self.hwnd, false);
        if was_locked {
            self.update_window_title();
        }
    }

    pub(super) fn has_pending_mouse_delta(&self) -> bool {
        self.mouse_coalescer.has_pending()
    }

    pub(super) fn poll_mouse_coalescer(&mut self) {
        if let Some(flushed) = self.mouse_coalescer.poll_flush(Instant::now()) {
            (self.on_input)(flushed);
        }
    }

    fn set_pointer_lock(&mut self, lock: bool) {
        self.abs_drag_buttons = 0;
        self.pointer_lock.set(self.hwnd, lock);
        self.update_window_title();
    }

    fn next_seq(&mut self) -> u32 {
        self.input_seq = self.input_seq.wrapping_add(1);
        self.input_seq
    }

    fn ts_us_low(&self) -> u32 {
        (self.start_instant.elapsed().as_micros() & 0xFFFF_FFFF) as u32
    }

    fn update_6kro(&mut self, hid: u8, pressed: bool) {
        if hid == 0 || (0xE0..=0xE7).contains(&hid) {
            return;
        }
        let count = (self.active_count as usize).min(6);
        if pressed {
            if !self.active_keys[..count].contains(&hid) && count < 6 {
                self.active_keys[count] = hid;
                self.active_count = (count + 1) as u8;
            }
        } else if let Some(pos) = self.active_keys[..count].iter().position(|&k| k == hid) {
            for i in pos..(count - 1) {
                self.active_keys[i] = self.active_keys[i + 1];
            }
            self.active_keys[count - 1] = 0;
            self.active_count = (count - 1) as u8;
        }
    }

    fn handle_raw_mouse(&mut self, rm: &RAWMOUSE) {
        // Only emit relative Raw Input mouse packets while Pointer Lock is active;
        // unlocked mode uses client-coordinate `MouseAbs` via standard Win32 mouse messages.
        if !self.pointer_lock.is_locked() {
            return;
        }
        // SAFETY: `RAWMOUSE::Anonymous.Anonymous` holds `usButtonFlags` & `usButtonData` per Win32 ABI.
        let (bf, button_data) = unsafe {
            (
                rm.Anonymous.Anonymous.usButtonFlags,
                rm.Anonymous.Anonymous.usButtonData,
            )
        };
        let mut changed: u8 = 0;
        let mut apply = |down_flag: u32, up_flag: u32, bit: u8| {
            if (u32::from(bf) & down_flag) != 0 {
                self.buttons_mask |= bit;
                changed |= bit;
            }
            if (u32::from(bf) & up_flag) != 0 {
                self.buttons_mask &= !bit;
                changed |= bit;
            }
        };
        apply(RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP, 1 << 0);
        apply(RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP, 1 << 1);
        apply(
            RI_MOUSE_MIDDLE_BUTTON_DOWN,
            RI_MOUSE_MIDDLE_BUTTON_UP,
            1 << 2,
        );
        apply(RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, 1 << 3);
        apply(RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP, 1 << 4);

        let wheel_v = if (u32::from(bf) & RI_MOUSE_WHEEL) != 0 {
            button_data as i16
        } else {
            0
        };
        let wheel_h = if (u32::from(bf) & RI_MOUSE_HWHEEL) != 0 {
            button_data as i16
        } else {
            0
        };

        if rm.lLastX == 0 && rm.lLastY == 0 && changed == 0 && wheel_v == 0 && wheel_h == 0 {
            return;
        }

        let seq = self.next_seq();
        let pkt = GamingInputPacket::MouseRel {
            input_seq: seq,
            ts_us_low: self.ts_us_low(),
            dx: rm.lLastX,
            dy: rm.lLastY,
            buttons_mask: self.buttons_mask,
            changed_mask: changed,
            wheel_v,
            wheel_h,
        };
        let emitted = self.mouse_coalescer.push(pkt, Instant::now());
        for p in emitted.into_iter().flatten() {
            (self.on_input)(p);
        }
    }

    fn handle_abs_mouse_move(&mut self, cx: f32, cy: f32) {
        if self.pointer_lock.is_locked() {
            return;
        }
        let is_dragging = self.abs_drag_buttons != 0;
        let vp = self.shared_viewport.get();
        let Some((x_u16, y_u16)) = vp.map_client_to_u16(cx, cy, is_dragging) else {
            return;
        };
        if self.last_abs_u16 == Some((x_u16, y_u16)) {
            return;
        }
        self.last_abs_u16 = Some((x_u16, y_u16));
        let seq = self.next_seq();
        (self.on_input)(GamingInputPacket::MouseAbs {
            input_seq: seq,
            ts_us_low: self.ts_us_low(),
            x_u16,
            y_u16,
            action: 0,
            button: 0,
            wheel_v: 0,
        });
    }

    fn handle_abs_mouse_button(&mut self, cx: f32, cy: f32, button: u8, pressed: bool) {
        if self.pointer_lock.is_locked() {
            return;
        }
        let mask = 1u8 << button.min(2);
        let vp = self.shared_viewport.get();
        if pressed {
            let Some((x_u16, y_u16)) = vp.map_client_to_u16(cx, cy, false) else {
                return;
            };
            self.abs_drag_buttons |= mask;
            self.last_abs_u16 = Some((x_u16, y_u16));
            let seq = self.next_seq();
            (self.on_input)(GamingInputPacket::MouseAbs {
                input_seq: seq,
                ts_us_low: self.ts_us_low(),
                x_u16,
                y_u16,
                action: 1,
                button,
                wheel_v: 0,
            });
        } else if (self.abs_drag_buttons & mask) != 0 {
            self.abs_drag_buttons &= !mask;
            let Some((x_u16, y_u16)) = vp.map_client_to_u16(cx, cy, true) else {
                return;
            };
            self.last_abs_u16 = Some((x_u16, y_u16));
            let seq = self.next_seq();
            (self.on_input)(GamingInputPacket::MouseAbs {
                input_seq: seq,
                ts_us_low: self.ts_us_low(),
                x_u16,
                y_u16,
                action: 2,
                button,
                wheel_v: 0,
            });
        }
    }

    fn handle_abs_mouse_wheel(&mut self, screen_x: i32, screen_y: i32, wheel_v: i16) {
        if self.pointer_lock.is_locked() || wheel_v == 0 {
            return;
        }
        let mut pt = POINT {
            x: screen_x,
            y: screen_y,
        };
        // SAFETY: `self.hwnd` is a valid live window on this UI thread.
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let vp = self.shared_viewport.get();
        let Some((x_u16, y_u16)) = vp
            .map_client_to_u16(pt.x as f32, pt.y as f32, false)
            .or(self.last_abs_u16)
        else {
            return;
        };
        self.last_abs_u16 = Some((x_u16, y_u16));
        let seq = self.next_seq();
        (self.on_input)(GamingInputPacket::MouseAbs {
            input_seq: seq,
            ts_us_low: self.ts_us_low(),
            x_u16,
            y_u16,
            action: 3,
            button: 0,
            wheel_v,
        });
    }

    fn handle_raw_keyboard(&mut self, rk: &RAWKEYBOARD) {
        let pressed = (u32::from(rk.Flags) & RI_KEY_BREAK) == 0;
        let is_e0 = (u32::from(rk.Flags) & RI_KEY_E0) != 0;
        let vkey = match (rk.VKey, rk.MakeCode, is_e0) {
            (0x10, 0x36, _) => 0xA1,  // Right Shift
            (0x10, _, _) => 0xA0,     // Left Shift
            (0x11, _, true) => 0xA3,  // Right Ctrl
            (0x11, _, false) => 0xA2, // Left Ctrl
            (0x12, _, true) => 0xA5,  // Right Alt
            (0x12, _, false) => 0xA4, // Left Alt
            (vk, _, _) => vk,
        };

        let mod_bit = match vkey {
            0x10 | 0xA0 | 0xA1 => 0x01,
            0x11 | 0xA2 | 0xA3 => 0x02,
            0x12 | 0xA4 | 0xA5 => 0x04,
            0x5B | 0x5C => 0x08,
            _ => 0,
        };
        if mod_bit != 0 {
            if pressed {
                self.modifiers_mask |= mod_bit;
            } else {
                self.modifiers_mask &= !mod_bit;
            }
        }

        // Local hotkeys (never forwarded to remote host):
        // - Ctrl+Alt+Shift+G: toggle Pointer Lock
        // - Ctrl+Alt+Shift+O: toggle Zero-DWM Embedded Telemetry HUD
        // - Ctrl+Alt+Shift+Q or Alt+F4: close fullscreen D3D11 gaming viewer
        let ctrl_alt_shift = (self.modifiers_mask & 0x07) == 0x07;
        if pressed && ctrl_alt_shift && vkey == b'G' as u16 {
            let next = !self.pointer_lock.is_locked();
            self.set_pointer_lock(next);
            return;
        }
        if pressed && ctrl_alt_shift && vkey == b'O' as u16 {
            self.hud_visible = !self.hud_visible;
            log_info(
                "gpu_win",
                format!(
                    "D3D11 Zero-DWM Telemetry HUD {} (Ctrl+Alt+Shift+O)",
                    if self.hud_visible {
                        "ENABLED"
                    } else {
                        "HIDDEN"
                    }
                ),
            );
            return;
        }
        if pressed
            && ((ctrl_alt_shift && vkey == b'Q' as u16)
                || ((self.modifiers_mask & 0x04) != 0 && vkey == 0x73))
        {
            self.release_pointer_lock();
            self.should_close = true;
            // SAFETY: Asynchronous `PostMessageW(WM_CLOSE)` does not re-enter `WndProc`.
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            }
            return;
        }

        let hid = win_vk_to_hid_usage(vkey);
        if hid == 0 {
            return;
        }
        self.update_6kro(hid, pressed);
        let seq = self.next_seq();
        let pkt = GamingInputPacket::KeyScan {
            input_seq: seq,
            ts_us_low: self.ts_us_low(),
            hid_usage: hid,
            pressed,
            modifiers: self.modifiers_mask,
            active_count: self.active_count,
            active_keys: self.active_keys,
        };
        // KeyScan acts as an immediate zero-latency flush barrier for any buffered relative mouse delta!
        let emitted = self.mouse_coalescer.push(pkt, Instant::now());
        for p in emitted.into_iter().flatten() {
            (self.on_input)(p);
        }
    }
}

/// Re-entrancy-safe Win32 window procedure:
/// NEVER holds `&mut ViewerWindowState` across `DestroyWindow` or `DefWindowProcW`!
unsafe extern "system" fn viewer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` points to `Box<ViewerWindowState>` owned by `run_d3d11_viewer_thread`
    // and is cleared to 0 before `DestroyWindow` / drop.
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerWindowState;
    if !ptr.is_null() {
        match msg {
            WM_INPUT => {
                let mut size: u32 = 0;
                let hdr_sz = size_of::<RAWINPUTHEADER>() as u32;
                let h_raw = lparam as HRAWINPUT;
                GetRawInputData(h_raw, RID_INPUT, null_mut(), &mut size, hdr_sz);
                if size >= hdr_sz && size <= 128 {
                    let mut buf = [0u8; 128];
                    let got = GetRawInputData(
                        h_raw,
                        RID_INPUT,
                        buf.as_mut_ptr().cast(),
                        &mut size,
                        hdr_sz,
                    );
                    if got != u32::MAX && got >= hdr_sz {
                        // SAFETY: `GetRawInputData` wrote `got` bytes starting with `RAWINPUTHEADER`.
                        let hdr = std::ptr::read_unaligned(buf.as_ptr().cast::<RAWINPUTHEADER>());
                        let state = &mut *ptr;
                        if hdr.dwType == RIM_TYPEMOUSE
                            && (got as usize) >= size_of::<RAWINPUTHEADER>() + size_of::<RAWMOUSE>()
                        {
                            let rm = std::ptr::read_unaligned(
                                buf.as_ptr()
                                    .add(size_of::<RAWINPUTHEADER>())
                                    .cast::<RAWMOUSE>(),
                            );
                            state.handle_raw_mouse(&rm);
                        } else if hdr.dwType == RIM_TYPEKEYBOARD
                            && (got as usize)
                                >= size_of::<RAWINPUTHEADER>() + size_of::<RAWKEYBOARD>()
                        {
                            let rk = std::ptr::read_unaligned(
                                buf.as_ptr()
                                    .add(size_of::<RAWINPUTHEADER>())
                                    .cast::<RAWKEYBOARD>(),
                            );
                            state.handle_raw_keyboard(&rk);
                        }
                    }
                }
                return 0;
            }
            WM_MOUSEMOVE => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_move(cx, cy);
                return 0;
            }
            WM_LBUTTONDOWN => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_button(cx, cy, 0, true);
                return 0;
            }
            WM_LBUTTONUP => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_button(cx, cy, 0, false);
                return 0;
            }
            WM_RBUTTONDOWN => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_button(cx, cy, 1, true);
                return 0;
            }
            WM_RBUTTONUP => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_button(cx, cy, 1, false);
                return 0;
            }
            WM_MBUTTONDOWN => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_button(cx, cy, 2, true);
                return 0;
            }
            WM_MBUTTONUP => {
                let cx = (lparam & 0xFFFF) as i16 as f32;
                let cy = ((lparam >> 16) & 0xFFFF) as i16 as f32;
                (*ptr).handle_abs_mouse_button(cx, cy, 2, false);
                return 0;
            }
            WM_MOUSEWHEEL => {
                let sx = (lparam & 0xFFFF) as i16 as i32;
                let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let wheel_v = ((wparam >> 16) & 0xFFFF) as i16;
                (*ptr).handle_abs_mouse_wheel(sx, sy, wheel_v);
                return 0;
            }
            WM_KILLFOCUS => {
                // SAFETY: Short-lived exclusive borrow; no re-entrant Win32 calls inside `release_pointer_lock`.
                (*ptr).release_pointer_lock();
                return 0;
            }
            WM_ACTIVATE => {
                if (wparam & 0xFFFF) == 0 {
                    // SAFETY: Short-lived exclusive borrow on deactivation.
                    (*ptr).release_pointer_lock();
                }
                return 0;
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                // Re-query the physical monitor bounds and sync window + SwapChain without holding
                // `&mut ViewerWindowState` across `SetWindowPos` (which synchronously sends `WM_SIZE`).
                if let Some(rc) = query_monitor_rect_for_hwnd(hwnd) {
                    let mw = (rc.right - rc.left).max(320);
                    let mh = (rc.bottom - rc.top).max(240);
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        rc.left,
                        rc.top,
                        mw,
                        mh,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                if let Some((cw, ch)) = query_client_size(hwnd) {
                    (*ptr).resized = Some((cw, ch));
                }
                return 0;
            }
            WM_SIZE => {
                let (w, h) = query_client_size(hwnd)
                    .unwrap_or(((lparam & 0xFFFF) as u32, ((lparam >> 16) & 0xFFFF) as u32));
                if w > 0 && h > 0 {
                    // SAFETY: Short-lived exclusive borrow recording resize dimensions.
                    (*ptr).resized = Some((w, h));
                }
                return 0;
            }
            WM_CLOSE | WM_APP_CLOSE_VIEWER => {
                // CRITICAL: Drop `&mut ViewerWindowState` BEFORE `DestroyWindow` synchronously
                // re-enters `viewer_wnd_proc` with `WM_DESTROY`!
                {
                    let state = &mut *ptr;
                    state.release_pointer_lock();
                    state.should_close = true;
                }
                DestroyWindow(hwnd);
                return 0;
            }
            WM_DESTROY => {
                {
                    let state = &mut *ptr;
                    state.release_pointer_lock();
                    state.should_close = true;
                }
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Query physical `rcMonitor` of the monitor containing `hwnd`.
unsafe fn query_monitor_rect_for_hwnd(hwnd: HWND) -> Option<RECT> {
    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if hmon.is_null() {
        return None;
    }
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0
        && mi.rcMonitor.right > mi.rcMonitor.left
        && mi.rcMonitor.bottom > mi.rcMonitor.top
    {
        Some(mi.rcMonitor)
    } else {
        None
    }
}

/// Query the physical `rcMonitor` of the monitor currently under the cursor or active foreground
/// window, falling back to primary screen metrics if unavailable.
unsafe fn query_target_monitor_rect() -> RECT {
    let mut pt = POINT { x: 0, y: 0 };
    let hmon = if GetCursorPos(&mut pt) != 0 {
        MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
    } else {
        null_mut()
    };
    let hmon = if !hmon.is_null() {
        hmon
    } else {
        let fg = GetForegroundWindow();
        if !fg.is_null() {
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        } else {
            null_mut()
        }
    };
    if !hmon.is_null() {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) != 0
            && mi.rcMonitor.right > mi.rcMonitor.left
            && mi.rcMonitor.bottom > mi.rcMonitor.top
        {
            return mi.rcMonitor;
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: GetSystemMetrics(SM_CXSCREEN).max(640),
        bottom: GetSystemMetrics(SM_CYSCREEN).max(360),
    }
}

/// Query current Win32 client area dimensions `(width, height)`.
unsafe fn query_client_size(hwnd: HWND) -> Option<(u32, u32)> {
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if GetClientRect(hwnd, &mut rc) != 0 {
        let w = (rc.right - rc.left).max(0) as u32;
        let h = (rc.bottom - rc.top).max(0) as u32;
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    None
}

/// Create the borderless fullscreen Win32 window positioned on the active monitor's physical
/// `rcMonitor` and return `(hwnd, client_w, client_h, monitor_rect)`.
pub(super) fn create_borderless_window(title: &str) -> Result<(HWND, u32, u32, RECT), String> {
    let class_name = to_wide_null("W2wD3d11GamingViewerClass");
    let win_title = to_wide_null(&format_viewer_window_title(title, false));

    // SAFETY: Standard Win32 window class registration & borderless popup creation on UI thread.
    let (hwnd, client_w, client_h, mon_rc) = unsafe {
        let hinstance = GetModuleHandleW(null());
        let wnd_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(viewer_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };
        let _ = RegisterClassExW(&wnd_class);

        let mon_rc = query_target_monitor_rect();
        let win_w = (mon_rc.right - mon_rc.left).max(640);
        let win_h = (mon_rc.bottom - mon_rc.top).max(360);

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name.as_ptr(),
            win_title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            mon_rc.left,
            mon_rc.top,
            win_w,
            win_h,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        let (cw, ch) = if hwnd.is_null() {
            (win_w as u32, win_h as u32)
        } else {
            query_client_size(hwnd).unwrap_or((win_w as u32, win_h as u32))
        };
        (hwnd, cw, ch, mon_rc)
    };

    if hwnd.is_null() {
        return Err("CreateWindowExW failed for D3D11 Gaming Viewer".into());
    }
    Ok((hwnd, client_w, client_h, mon_rc))
}

unsafe extern "system" fn osd_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if !hdc.is_null() {
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let _ = GetClientRect(hwnd, &mut rc);
            // Dark slate pill background (RGB(18, 24, 38) -> BGR 0x00261812)
            let bg_brush = CreateSolidBrush(0x0026_1812);
            let border_brush = CreateSolidBrush(0x006A_4E38);
            if !bg_brush.is_null() {
                FillRect(hdc, &rc, bg_brush);
                let _ = DeleteObject(bg_brush as _);
            }
            if !border_brush.is_null() {
                FrameRect(hdc, &rc, border_brush);
                let _ = DeleteObject(border_brush as _);
            }
            let font = GetStockObject(DEFAULT_GUI_FONT);
            let old_font = if !font.is_null() {
                SelectObject(hdc, font)
            } else {
                null_mut()
            };
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, 0x00F8_FAFC);
            let len = GetWindowTextLengthW(hwnd);
            if len > 0 && len < 256 {
                let mut buf = vec![0u16; (len as usize) + 1];
                let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
                if got > 0 {
                    DrawTextW(
                        hdc,
                        buf.as_ptr(),
                        got,
                        &mut rc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
            if !old_font.is_null() {
                SelectObject(hdc, old_font);
            }
        }
        EndPaint(hwnd, &ps);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Create a transient, click-through, non-activating 3-second shortcut OSD banner at the top of
/// `mon_rc`. Destroyed automatically after 3 seconds so Flip-Model Independent Flip runs unimpeded.
pub(super) fn create_shortcut_osd_window(mon_rc: RECT, text: &str) -> HWND {
    let class_name = to_wide_null("W2wD3d11ShortcutOsdClass");
    let text_wide = to_wide_null(text);
    // SAFETY: Standard Win32 non-activating tool window created on the viewer UI thread.
    unsafe {
        let hinstance = GetModuleHandleW(null());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(osd_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };
        let _ = RegisterClassExW(&wc);

        let mon_w = (mon_rc.right - mon_rc.left).max(320);
        let osd_w = 540.min(mon_w - 32).max(240);
        let osd_h = 34;
        let osd_x = mon_rc.left + (mon_w - osd_w) / 2;
        let osd_y = mon_rc.top + 18;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            class_name.as_ptr(),
            text_wide.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            osd_x,
            osd_y,
            osd_w,
            osd_h,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if !hwnd.is_null() {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        hwnd
    }
}

/// Destroy the transient shortcut OSD window if still open.
pub(super) fn destroy_osd_window(osd_hwnd: &mut HWND) {
    if !osd_hwnd.is_null() {
        // SAFETY: `osd_hwnd` was created on this UI thread and is cleared immediately after destroy.
        unsafe {
            let _ = DestroyWindow(*osd_hwnd);
        }
        *osd_hwnd = null_mut();
    }
}

pub(super) fn attach_state_and_register_raw_input(hwnd: HWND, state: &mut ViewerWindowState) {
    // SAFETY: `state` is heap-pinned inside `Box<ViewerWindowState>` for the window's lifetime.
    unsafe {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (state as *mut ViewerWindowState) as isize,
        );
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }

    let raw_devices = [
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_MOUSE,
            dwFlags: 0,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_KEYBOARD,
            dwFlags: 0,
            hwndTarget: hwnd,
        },
    ];
    // SAFETY: `raw_devices` is a valid 2-element array of `RAWINPUTDEVICE`.
    let rid_ok = unsafe {
        RegisterRawInputDevices(
            raw_devices.as_ptr(),
            raw_devices.len() as u32,
            size_of::<RAWINPUTDEVICE>() as u32,
        )
    };
    if rid_ok == 0 {
        log_warn("gpu_win", "RegisterRawInputDevices failed for D3D11 viewer");
    }
}

/// Drain all pending Win32 messages non-blockingly; returns `true` if `WM_QUIT` was observed.
pub(super) fn pump_messages() -> bool {
    // SAFETY: `MSG` is a plain Win32 C struct valid when zeroed.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: Standard Win32 message loop on the window-owning thread.
    unsafe {
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            if msg.message == WM_QUIT {
                return true;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    false
}

/// Detach `GWLP_USERDATA` and destroy the Win32 window cleanly.
pub(super) fn detach_and_destroy_window(hwnd: HWND) {
    // SAFETY: Clears user data pointer BEFORE destroying the window so WndProc never dereferences freed state.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
}

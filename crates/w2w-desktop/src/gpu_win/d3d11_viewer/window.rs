//! Win32 borderless fullscreen window, Raw Input (`WM_INPUT` at 500-1000Hz), RAII `PointerLockGuard`,
//! 6-KRO keyboard tracking, local hotkeys, and re-entrancy-safe `WndProc`.

use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use w2w_proto::{win_vk_to_hid_usage, GamingInputPacket};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RAWKEYBOARD, RAWMOUSE, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetSystemMetrics, GetWindowLongPtrW, LoadCursorW, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetWindowLongPtrW, ShowCursor, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, MSG, PM_REMOVE,
    RI_KEY_BREAK, RI_KEY_E0, RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, RI_MOUSE_BUTTON_5_DOWN,
    RI_MOUSE_BUTTON_5_UP, RI_MOUSE_HWHEEL, RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP,
    RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_MIDDLE_BUTTON_UP, RI_MOUSE_RIGHT_BUTTON_DOWN,
    RI_MOUSE_RIGHT_BUTTON_UP, RI_MOUSE_WHEEL, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_ACTIVATE,
    WM_APP, WM_CLOSE, WM_DESTROY, WM_INPUT, WM_KILLFOCUS, WM_QUIT, WM_SIZE, WNDCLASSEXW,
    WS_EX_APPWINDOW, WS_POPUP, WS_VISIBLE,
};

use crate::logger::{log_info, log_warn};

pub(super) const WM_APP_NEW_FRAME: u32 = WM_APP + 1;
pub(super) const WM_APP_CLOSE_VIEWER: u32 = WM_APP + 2;

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;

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
    pointer_lock: PointerLockGuard,
    pub(super) should_close: bool,
    pub(super) resized: Option<(u32, u32)>,
    on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
    start_instant: Instant,
    input_seq: u32,
    buttons_mask: u8,
    modifiers_mask: u8,
    active_keys: [u8; 6],
    active_count: u8,
}

impl ViewerWindowState {
    pub(super) fn new(
        hwnd: HWND,
        pointer_locked_atomic: Arc<AtomicBool>,
        on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
    ) -> Self {
        Self {
            hwnd,
            pointer_lock: PointerLockGuard::new(pointer_locked_atomic),
            should_close: false,
            resized: None,
            on_input,
            start_instant: Instant::now(),
            input_seq: 0,
            buttons_mask: 0,
            modifiers_mask: 0,
            active_keys: [0u8; 6],
            active_count: 0,
        }
    }

    pub(super) fn release_pointer_lock(&mut self) {
        self.pointer_lock.set(self.hwnd, false);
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
        (self.on_input)(pkt);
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
        // - Ctrl+Alt+Shift+Q or Alt+F4: close fullscreen D3D11 gaming viewer
        let ctrl_alt_shift = (self.modifiers_mask & 0x07) == 0x07;
        if pressed && ctrl_alt_shift && vkey == b'G' as u16 {
            let next = !self.pointer_lock.is_locked();
            self.pointer_lock.set(self.hwnd, next);
            return;
        }
        if pressed
            && ((ctrl_alt_shift && vkey == b'Q' as u16)
                || ((self.modifiers_mask & 0x04) != 0 && vkey == 0x73))
        {
            self.pointer_lock.set(self.hwnd, false);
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
        (self.on_input)(pkt);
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
            WM_SIZE => {
                let w = (lparam & 0xFFFF) as u32;
                let h = ((lparam >> 16) & 0xFFFF) as u32;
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

/// Create the borderless fullscreen Win32 window and register Raw Input for mouse + keyboard.
pub(super) fn create_borderless_window(title: &str) -> Result<(HWND, u32, u32), String> {
    let class_name = to_wide_null("W2wD3d11GamingViewerClass");
    let win_title = to_wide_null(title);

    // SAFETY: Standard Win32 window class registration & borderless popup creation on UI thread.
    let (hwnd, screen_w, screen_h) = unsafe {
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

        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(640);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(360);

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name.as_ptr(),
            win_title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            screen_w,
            screen_h,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        (hwnd, screen_w as u32, screen_h as u32)
    };

    if hwnd.is_null() {
        return Err("CreateWindowExW failed for D3D11 Gaming Viewer".into());
    }
    Ok((hwnd, screen_w, screen_h))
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

//! Windows screen capture (Win32 GDI BitBlt/GetDIBits) and input injection (SendInput).

use std::mem::size_of;
use std::ptr::null_mut;

use w2w_proto::{AndroidNavButton, PointerAction};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    HBITMAP, HDC, SRCCOPY,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VK_CONTROL, VK_ESCAPE, VK_LEFT,
    VK_LWIN, VK_MENU, VK_SHIFT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::{InputInjector, PlatformError, ScreenCapturer, ScreenFrame, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};

/// Win32 GDI screen capturer supporting dynamic resolution changes.
pub struct WinScreenCapturer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    width: i32,
    height: i32,
    bgra_buf: Vec<u8>,
}

// Win32 GDI handles owned exclusively by a single capturer thread.
unsafe impl Send for WinScreenCapturer {}

impl WinScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        let mut cap = Self {
            mem_dc: null_mut(),
            bitmap: null_mut(),
            width: 0,
            height: 0,
            bgra_buf: Vec::new(),
        };
        let (w, h) = primary_screen_size();
        if w <= 0 || h <= 0 {
            return Err(PlatformError::DisplayUnavailable(
                "Win32 GetSystemMetrics reported empty display".into(),
            ));
        }
        cap.ensure_surface(w, h)?;
        Ok(cap)
    }

    fn ensure_surface(&mut self, width: i32, height: i32) -> Result<(), PlatformError> {
        if self.width == width && self.height == height && !self.mem_dc.is_null() && !self.bitmap.is_null() {
            return Ok(());
        }
        self.release_gdi();

        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(PlatformError::CaptureFailed("GetDC(NULL) returned null".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Err(PlatformError::CaptureFailed(
                    "CreateCompatibleDC returned null".into(),
                ));
            }
            let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
            ReleaseDC(null_mut(), screen_dc);
            if bitmap.is_null() {
                DeleteDC(mem_dc);
                return Err(PlatformError::CaptureFailed(
                    "CreateCompatibleBitmap returned null".into(),
                ));
            }

            self.mem_dc = mem_dc;
            self.bitmap = bitmap;
            self.width = width;
            self.height = height;
            self.bgra_buf.resize((width as usize) * (height as usize) * 4, 0);
        }
        Ok(())
    }

    fn release_gdi(&mut self) {
        unsafe {
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
                self.bitmap = null_mut();
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
                self.mem_dc = null_mut();
            }
        }
    }
}

impl Drop for WinScreenCapturer {
    fn drop(&mut self) {
        self.release_gdi();
    }
}

impl ScreenCapturer for WinScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        let (w, h) = primary_screen_size();
        if w <= 0 || h <= 0 {
            return Err(PlatformError::DisplayUnavailable(
                "primary screen dimensions are zero".into(),
            ));
        }
        self.ensure_surface(w, h)?;

        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(PlatformError::CaptureFailed("GetDC(NULL) failed".into()));
            }
            let old_obj = SelectObject(self.mem_dc, self.bitmap);
            let mut blt_ok = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width,
                self.height,
                screen_dc,
                0,
                0,
                SRCCOPY | CAPTUREBLT,
            );
            if blt_ok == 0 {
                blt_ok = BitBlt(
                    self.mem_dc,
                    0,
                    0,
                    self.width,
                    self.height,
                    screen_dc,
                    0,
                    0,
                    SRCCOPY,
                );
            }
            ReleaseDC(null_mut(), screen_dc);

            if blt_ok == 0 {
                SelectObject(self.mem_dc, old_obj);
                return Err(PlatformError::CaptureFailed("BitBlt failed".into()));
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.width,
                biHeight: -self.height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };

            let lines = GetDIBits(
                self.mem_dc,
                self.bitmap,
                0,
                self.height as u32,
                self.bgra_buf.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            SelectObject(self.mem_dc, old_obj);

            if lines == 0 {
                return Err(PlatformError::CaptureFailed("GetDIBits failed".into()));
            }
        }

        // Convert BGRA -> RGBA8888 (opaque alpha).
        let mut rgba = Vec::with_capacity(self.bgra_buf.len());
        for px in self.bgra_buf.chunks_exact(4) {
            rgba.push(px[2]); // R
            rgba.push(px[1]); // G
            rgba.push(px[0]); // B
            rgba.push(255); // A
        }

        ScreenFrame::new(self.width as u32, self.height as u32, rgba)
    }

    fn backend_name(&self) -> &'static str {
        "win32-gdi"
    }
}

/// Win32 `SendInput`-based mouse and keyboard injector.
pub struct WinInputInjector;

impl WinInputInjector {
    pub fn new() -> Self {
        Self
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), PlatformError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if sent == 0 {
            return Err(PlatformError::InputFailed(
                "SendInput returned 0 (possibly blocked by UIPI/elevated window)".into(),
            ));
        }
        Ok(())
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_input(vk: u16, pressed: bool) -> INPUT {
        let flags = if pressed { 0 } else { KEYEVENTF_KEYUP };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
}

impl Default for WinInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl InputInjector for WinInputInjector {
    fn inject_pointer(
        &mut self,
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        button: u8,
        delta_y: f32,
    ) -> Result<(), PlatformError> {
        let x = x_norm.clamp(0.0, 1.0);
        let y = y_norm.clamp(0.0, 1.0);

        // Map primary-monitor normalized coords into virtual-desktop absolute space (0..=65535).
        let (pw, ph) = primary_screen_size();
        let (vx, vy, vw, vh) = virtual_screen_rect();
        let abs_x = if vw > 1 {
            let px = (x * (pw.max(1) - 1) as f32) - vx as f32;
            ((px / (vw - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
        } else {
            (x * 65535.0).round() as i32
        };
        let abs_y = if vh > 1 {
            let py = (y * (ph.max(1) - 1) as f32) - vy as f32;
            ((py / (vh - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
        } else {
            (y * 65535.0).round() as i32
        };

        let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

        let mut batch = Vec::with_capacity(2);
        match action {
            PointerAction::Move => {
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
            }
            PointerAction::Down => {
                let btn_flag = match button {
                    1 => MOUSEEVENTF_RIGHTDOWN,
                    2 => MOUSEEVENTF_MIDDLEDOWN,
                    _ => MOUSEEVENTF_LEFTDOWN,
                };
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, 0, btn_flag));
            }
            PointerAction::Up => {
                let btn_flag = match button {
                    1 => MOUSEEVENTF_RIGHTUP,
                    2 => MOUSEEVENTF_MIDDLEUP,
                    _ => MOUSEEVENTF_LEFTUP,
                };
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, 0, btn_flag));
            }
            PointerAction::Scroll => {
                let wheel = (delta_y * 120.0).round() as i32 as u32;
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, wheel, MOUSEEVENTF_WHEEL));
            }
        }
        Self::send_inputs(&batch)
    }

    fn inject_key(
        &mut self,
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    ) -> Result<(), PlatformError> {
        let Some(vk) = u16::try_from(key_code).ok().filter(|&v| v > 0 && v < 255) else {
            return Ok(());
        };
        let mut batch = Vec::with_capacity(6);
        if pressed {
            if (modifiers & MOD_CTRL) != 0 && vk != VK_CONTROL {
                batch.push(Self::key_input(VK_CONTROL, true));
            }
            if (modifiers & MOD_ALT) != 0 && vk != VK_MENU {
                batch.push(Self::key_input(VK_MENU, true));
            }
            if (modifiers & MOD_SHIFT) != 0 && vk != VK_SHIFT {
                batch.push(Self::key_input(VK_SHIFT, true));
            }
            if (modifiers & MOD_META) != 0 && vk != VK_LWIN {
                batch.push(Self::key_input(VK_LWIN, true));
            }
            batch.push(Self::key_input(vk, true));
        } else {
            batch.push(Self::key_input(vk, false));
            if (modifiers & MOD_META) != 0 && vk != VK_LWIN {
                batch.push(Self::key_input(VK_LWIN, false));
            }
            if (modifiers & MOD_SHIFT) != 0 && vk != VK_SHIFT {
                batch.push(Self::key_input(VK_SHIFT, false));
            }
            if (modifiers & MOD_ALT) != 0 && vk != VK_MENU {
                batch.push(Self::key_input(VK_MENU, false));
            }
            if (modifiers & MOD_CTRL) != 0 && vk != VK_CONTROL {
                batch.push(Self::key_input(VK_CONTROL, false));
            }
        }
        Self::send_inputs(&batch)
    }

    fn inject_android_nav(&mut self, action: AndroidNavButton) -> Result<(), PlatformError> {
        let batch = match action {
            AndroidNavButton::Back => vec![
                Self::key_input(VK_MENU, true),
                Self::key_input(VK_LEFT, true),
                Self::key_input(VK_LEFT, false),
                Self::key_input(VK_MENU, false),
            ],
            AndroidNavButton::Home => vec![
                Self::key_input(VK_LWIN, true),
                Self::key_input(VK_LWIN, false),
            ],
            AndroidNavButton::Recents => vec![
                Self::key_input(VK_MENU, true),
                Self::key_input(VK_TAB, true),
                Self::key_input(VK_TAB, false),
                Self::key_input(VK_MENU, false),
            ],
            AndroidNavButton::Notifications => vec![
                Self::key_input(VK_LWIN, true),
                Self::key_input(b'N' as u16, true),
                Self::key_input(b'N' as u16, false),
                Self::key_input(VK_LWIN, false),
            ],
            AndroidNavButton::PowerDialog => vec![
                Self::key_input(VK_ESCAPE, true),
                Self::key_input(VK_ESCAPE, false),
            ],
        };
        Self::send_inputs(&batch)
    }

    fn backend_name(&self) -> &'static str {
        "win32-sendinput"
    }
}

fn primary_screen_size() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

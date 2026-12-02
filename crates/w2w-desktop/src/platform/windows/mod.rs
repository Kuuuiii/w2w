//! Windows platform facade: hybrid DXGI -> FastGDI capturer, `SendInput` injector,
//! display capability probe, thread priority, locale detection, and config directory.

mod dxgi_capture;
mod gdi_capture;
mod input;

use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::null;
use std::time::{Duration, Instant};

use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub use dxgi_capture::DxgiScreenCapturer;
pub use gdi_capture::FastGdiScreenCapturer;
pub use input::WinInputInjector;

use crate::logger::{log_info, log_warn};
use crate::platform::{CaptureOutcome, PlatformError, ScreenCapturer, ScreenFrame};

/// Hybrid Windows screen capturer preferring DXGI Desktop Duplication (120 FPS, ~0% idle CPU)
/// with seamless automatic fallback to `FastGdiScreenCapturer` on UAC secure desktop, RDP,
/// headless sessions, or unsupported GPUs.
pub struct WinScreenCapturer {
    dxgi: Option<DxgiScreenCapturer>,
    gdi: Option<FastGdiScreenCapturer>,
    dxgi_retry_after: Option<Instant>,
}

impl WinScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        match DxgiScreenCapturer::new() {
            Ok(dxgi) => {
                log_info(
                    "capture",
                    "Initialized Windows DXGI Desktop Duplication capturer",
                );
                Ok(Self {
                    dxgi: Some(dxgi),
                    gdi: None,
                    dxgi_retry_after: None,
                })
            }
            Err(dxgi_err) => {
                log_warn(
                    "capture",
                    format!(
                        "DXGI Desktop Duplication unavailable ({dxgi_err}); falling back to FastGDI CreateDIBSection"
                    ),
                );
                let gdi = FastGdiScreenCapturer::new()?;
                Ok(Self {
                    dxgi: None,
                    gdi: Some(gdi),
                    dxgi_retry_after: None,
                })
            }
        }
    }

    fn capture_via_gdi(&mut self) -> Result<ScreenFrame, PlatformError> {
        if self.gdi.is_none() {
            self.gdi = Some(FastGdiScreenCapturer::new()?);
        }
        self.gdi.as_mut().expect("gdi initialized").capture_frame()
    }
}

impl ScreenCapturer for WinScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        if let Some(dxgi) = self.dxgi.as_mut() {
            match dxgi.capture_if_changed_timeout(32) {
                Ok(CaptureOutcome::Frame(frame)) => return Ok(frame),
                Ok(CaptureOutcome::Unchanged) => {
                    // For explicit single-frame requests (e.g. self-test on static desktop),
                    // return an immediate live frame via FastGDI instead of failing on timeout.
                    return self.capture_via_gdi();
                }
                Err(err) => {
                    log_warn(
                        "capture",
                        format!("DXGI capture failed ({err}); switching to FastGDI fallback"),
                    );
                    self.dxgi = None;
                    self.dxgi_retry_after = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }
        self.capture_via_gdi()
    }

    fn capture_frame_if_changed(&mut self) -> Result<CaptureOutcome, PlatformError> {
        // Periodically attempt to recover DXGI if it was lost temporarily (e.g. after UAC prompt).
        if self.dxgi.is_none() {
            if let Some(retry_at) = self.dxgi_retry_after {
                if Instant::now() >= retry_at {
                    match DxgiScreenCapturer::new() {
                        Ok(dxgi) => {
                            log_info(
                                "capture",
                                "Recovered Windows DXGI Desktop Duplication capturer",
                            );
                            self.dxgi = Some(dxgi);
                            self.dxgi_retry_after = None;
                        }
                        Err(_) => {
                            self.dxgi_retry_after = Some(Instant::now() + Duration::from_secs(10));
                        }
                    }
                }
            }
        }

        if let Some(dxgi) = self.dxgi.as_mut() {
            match dxgi.capture_frame_if_changed() {
                Ok(outcome) => return Ok(outcome),
                Err(err) => {
                    log_warn(
                        "capture",
                        format!("DXGI capture failed ({err}); seamlessly falling back to FastGDI"),
                    );
                    self.dxgi = None;
                    self.dxgi_retry_after = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }

        self.capture_via_gdi().map(CaptureOutcome::Frame)
    }

    fn backend_name(&self) -> &'static str {
        if self.dxgi.is_some() {
            "win32-dxgi"
        } else {
            "win32-gdi-dib"
        }
    }
}

/// Elevate the current Windows thread priority for Gaming Mode workers via `windows-sys`.
pub fn set_gaming_thread_priority(is_input: bool) {
    let prio = if is_input {
        THREAD_PRIORITY_HIGHEST
    } else {
        THREAD_PRIORITY_ABOVE_NORMAL
    };
    // SAFETY: `GetCurrentThread()` returns a pseudo-handle valid for `SetThreadPriority`.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), prio);
    }
}

/// Query primary monitor `(width, height, refresh_hz)` via `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)`.
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    // SAFETY: `DEVMODEW` is a Win32 POD struct valid when zeroed and `dmSize` is initialized.
    unsafe {
        let mut dm: DEVMODEW = std::mem::zeroed();
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
            let w = dm.dmPelsWidth.clamp(320, u16::MAX as u32) as u16;
            let h = dm.dmPelsHeight.clamp(240, u16::MAX as u32) as u16;
            let hz = if dm.dmDisplayFrequency >= 24 && dm.dmDisplayFrequency <= 1000 {
                dm.dmDisplayFrequency as u16
            } else {
                60
            };
            return (w, h, hz);
        }
    }
    let (w, h) = primary_screen_size();
    (
        w.clamp(320, u16::MAX as i32) as u16,
        h.clamp(240, u16::MAX as i32) as u16,
        60,
    )
}

/// Detect the Windows user locale name via `GetUserDefaultLocaleName` (e.g. `"zh-CN"`).
pub fn detect_os_locale() -> Option<String> {
    let mut buf = [0u16; 85];
    // SAFETY: `buf` has space for `buf.len()` UTF-16 code units as passed to `GetUserDefaultLocaleName`.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len > 1 {
        let slice = &buf[..(len as usize - 1)];
        return Some(String::from_utf16_lossy(slice));
    }
    None
}

/// Return `%APPDATA%\w2w` configuration directory.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("w2w"))
}

pub(crate) fn primary_screen_size() -> (i32, i32) {
    // SAFETY: `GetSystemMetrics` is a stateless Win32 display query.
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

pub(crate) fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    // SAFETY: `GetSystemMetrics` is a stateless Win32 display query.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_windows_display_capabilities_returns_valid_mode() {
        let (w, h, hz) = detect_local_display_capabilities();
        assert!(w >= 320);
        assert!(h >= 240);
        assert!(hz >= 24);
    }
}

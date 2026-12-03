//! Cross-platform screen capture, input injection, locale, and config directory abstractions
//! for Windows, Linux, and macOS.

use std::path::PathBuf;

use thiserror::Error;
use w2w_proto::{hid_usage_to_win_vk, AndroidNavButton, GamingInputPacket, PointerAction};

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod synthetic;
#[cfg(target_os = "windows")]
pub mod windows;

pub use synthetic::{NoopInputInjector, SyntheticCapturer};

/// Keyboard modifier bitmask aligned with `w2w-proto::ControlMessage::KeyEvent`.
pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_META: u8 = 0x08;

/// Platform environment notice rendered in the Host view (localized by the UI layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformHostNotice {
    WaylandPortal,
    MacosPermissions,
}

/// Platform capture / input injection errors.
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("screen capture failed: {0}")]
    CaptureFailed(String),

    #[error("input injection failed: {0}")]
    InputFailed(String),

    #[error("Wayland session detected without X11/XWayland access: {0}")]
    WaylandPortalRequired(String),

    #[error("display unavailable: {0}")]
    DisplayUnavailable(String),
}

/// Pixel channel order of a tightly packed 32-bit desktop frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// `[R, G, B, A]`
    Rgba,
    /// `[B, G, R, A]` (native Win32 DXGI/GDI, X11 little-endian ZPixmap, macOS CoreGraphics)
    Bgra,
}

/// Result of a change-aware screen capture call.
#[derive(Debug)]
pub enum CaptureOutcome {
    /// A newly captured desktop frame is available.
    Frame(ScreenFrame),
    /// The display output did not change since the last captured frame.
    Unchanged,
}

/// Compute target even dimensions capping `max(width, height)` to `max_side` while preserving
/// aspect ratio for both landscape and portrait monitors.
pub fn fit_even_dims_max_side(width: u32, height: u32, max_side: u32) -> (u32, u32) {
    let max_s = max_side.max(16) & !1;
    let long_edge = width.max(height);
    let (tw, th) = if long_edge > max_s {
        let scale = max_s as f64 / long_edge as f64;
        if width >= height {
            let w = max_s;
            let h = (((height as f64 * scale).round() as u32).max(16)) & !1;
            (w, h)
        } else {
            let h = max_s;
            let w = (((width as f64 * scale).round() as u32).max(16)) & !1;
            (w, h)
        }
    } else {
        let w = (width & !1).max(16);
        let h = (height & !1).max(16);
        (w, h)
    };
    (tw.max(16) & !1, th.max(16) & !1)
}

/// Fast strided FNV-1a pixel hash (~2048 sampled pixels) for zero-cost static-frame skipping.
pub fn fast_frame_hash(width: u32, height: u32, pixels: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash ^= width as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    hash ^= height as u64;
    hash = hash.wrapping_mul(0x0100_0000_01b3);

    let total_px = pixels.len() / 4;
    if total_px == 0 {
        return hash;
    }
    let step = (total_px / 2048).max(1);
    let mut idx = 0usize;
    while idx < total_px {
        let off = idx * 4;
        // Mask out alpha byte so BGRX/BGRA alpha variations don't cause false changes.
        let word = u32::from_le_bytes([pixels[off], pixels[off + 1], pixels[off + 2], 0]);
        hash ^= word as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        idx += step;
    }
    hash
}

/// Captured 32-bit desktop frame (`PixelFormat::Rgba` or `PixelFormat::Bgra`).
#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// Tightly packed 32-bit pixels (`width * height * 4` bytes) in [`Self::format`] channel order.
    pub rgba: Vec<u8>,
}

impl ScreenFrame {
    /// Construct a validated RGBA8888 frame.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PlatformError> {
        Self::new_with_format(width, height, PixelFormat::Rgba, rgba)
    }

    /// Construct a validated 32-bit frame with explicit [`PixelFormat`].
    pub fn new_with_format(
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: Vec<u8>,
    ) -> Result<Self, PlatformError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PlatformError::CaptureFailed("frame dimensions overflow".into()))?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return Err(PlatformError::CaptureFailed(format!(
                "invalid pixel buffer: got {} bytes for {}x{} (expected {})",
                pixels.len(),
                width,
                height,
                expected
            )));
        }
        Ok(Self {
            width,
            height,
            format,
            rgba: pixels,
        })
    }

    /// Downscale (nearest fast) capping `max(width, height)` to `max_side` and aligning to even
    /// dimensions for H.264 / JPEG compatibility, preserving aspect ratio for portrait & landscape.
    pub fn fit_even_max_side(&self, max_side: u32) -> ScreenFrame {
        let (target_w, target_h) = fit_even_dims_max_side(self.width, self.height, max_side);

        if target_w == self.width && target_h == self.height {
            return self.clone();
        }

        let mut out = vec![0u8; (target_w * target_h * 4) as usize];
        let src_w = self.width as usize;
        let src_h = self.height as usize;
        let dst_w = target_w as usize;
        let dst_h = target_h as usize;

        for y in 0..dst_h {
            let sy = (y * src_h / dst_h).min(src_h - 1);
            let src_row = sy * src_w * 4;
            let dst_row = y * dst_w * 4;
            for x in 0..dst_w {
                let sx = (x * src_w / dst_w).min(src_w - 1);
                let si = src_row + sx * 4;
                let di = dst_row + x * 4;
                out[di..di + 4].copy_from_slice(&self.rgba[si..si + 4]);
            }
        }

        ScreenFrame {
            width: target_w,
            height: target_h,
            format: self.format,
            rgba: out,
        }
    }
}

/// Unified desktop screen capture trait.
pub trait ScreenCapturer: Send {
    /// Capture the current primary display as tightly packed 32-bit pixels (RGBA or BGRA).
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError>;

    /// Change-aware capture returning [`CaptureOutcome::Unchanged`] when the OS compositor
    /// reports no new desktop frame (e.g. DXGI Desktop Duplication `DXGI_ERROR_WAIT_TIMEOUT`).
    fn capture_frame_if_changed(&mut self) -> Result<CaptureOutcome, PlatformError> {
        self.capture_frame().map(CaptureOutcome::Frame)
    }

    /// Human-readable backend identifier (e.g. `"win32-dxgi"`, `"win32-gdi-dib"`, `"x11rb"`, `"macos-coregraphics"`).
    fn backend_name(&self) -> &'static str;
}

/// Unified desktop input injection trait.
pub trait InputInjector: Send {
    /// Inject a normalized (`0.0..=1.0`) pointer event.
    fn inject_pointer(
        &mut self,
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        button: u8,
        delta_y: f32,
    ) -> Result<(), PlatformError>;

    /// Inject a cross-platform keyboard press/release event.
    fn inject_key(
        &mut self,
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    ) -> Result<(), PlatformError>;

    /// Execute an Android-style navigation action mapped onto desktop shortcuts.
    fn inject_android_nav(&mut self, action: AndroidNavButton) -> Result<(), PlatformError>;

    /// Inject a binary Gaming Mode input packet (`W2I` UDP fast path).
    ///
    /// Default fallback maps `MouseAbs` and `KeyScan` onto [`Self::inject_pointer`] and
    /// [`Self::inject_key`] for non-Windows platforms.
    fn inject_gaming_input(&mut self, pkt: &GamingInputPacket) -> Result<(), PlatformError> {
        match *pkt {
            GamingInputPacket::MouseRel {
                buttons_mask,
                changed_mask,
                wheel_v,
                ..
            } => {
                for bit in 0..3u8 {
                    let mask = 1u8 << bit;
                    if (changed_mask & mask) != 0 {
                        let action = if (buttons_mask & mask) != 0 {
                            PointerAction::Down
                        } else {
                            PointerAction::Up
                        };
                        self.inject_pointer(action, 0.5, 0.5, bit, 0.0)?;
                    }
                }
                if wheel_v != 0 {
                    self.inject_pointer(
                        PointerAction::Scroll,
                        0.5,
                        0.5,
                        0,
                        wheel_v as f32 / 120.0,
                    )?;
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

    /// Human-readable backend identifier.
    fn backend_name(&self) -> &'static str;
}

/// Create the native screen capturer for the current desktop operating system.
pub fn create_native_capturer() -> Result<Box<dyn ScreenCapturer>, PlatformError> {
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WinScreenCapturer::new()?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxScreenCapturer::new()?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacScreenCapturer::new()?))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Ok(Box::new(SyntheticCapturer::new(640, 360)))
    }
}

/// Create the native input injector for the current desktop operating system.
pub fn create_native_injector() -> Result<Box<dyn InputInjector>, PlatformError> {
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WinInputInjector::new()))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxInputInjector::new()?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacInputInjector::new()))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Ok(Box::new(NoopInputInjector))
    }
}

/// Optional platform environment notice shown in the Host view (e.g. Wayland portal or macOS permissions).
pub fn platform_host_notice() -> Option<PlatformHostNotice> {
    #[cfg(target_os = "linux")]
    {
        linux::platform_host_notice()
    }
    #[cfg(target_os = "macos")]
    {
        Some(PlatformHostNotice::MacosPermissions)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Detect the OS user locale string (e.g. `"zh-CN"`, `"ja-JP"`, `"en_US.UTF-8"`).
pub fn detect_os_locale() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        windows::detect_os_locale()
    }
    #[cfg(target_os = "macos")]
    {
        macos::detect_os_locale()
    }
    #[cfg(target_os = "linux")]
    {
        linux::detect_os_locale()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Return the per-user configuration directory for `w2w` (`%APPDATA%/w2w`, `~/Library/Application Support/w2w`, or `$XDG_CONFIG_HOME/w2w`).
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        windows::config_dir()
    }
    #[cfg(target_os = "macos")]
    {
        macos::config_dir()
    }
    #[cfg(target_os = "linux")]
    {
        linux::config_dir()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Cross-platform RAII guard registering the current thread for low-jitter Gaming scheduling
/// (Windows MMCSS `"Games"` via dynamically loaded `avrt.dll`, zero `timeBeginPeriod(1)`;
/// zero-cost no-op on Linux/macOS).
pub struct GamingMmcssGuard {
    #[cfg(target_os = "windows")]
    _inner: windows::MmcssGuard,
}

/// Register the current thread under Windows MMCSS `"Games"` scheduling (no-op on non-Windows).
pub fn enter_gaming_mmcss() -> GamingMmcssGuard {
    GamingMmcssGuard {
        #[cfg(target_os = "windows")]
        _inner: windows::MmcssGuard::enter_games(),
    }
}

/// Elevate the current Gaming Mode worker thread priority on Windows:
/// - `is_input = true`: `THREAD_PRIORITY_HIGHEST` (+2) for sub-millisecond `W2I` input receive.
/// - `is_input = false`: `THREAD_PRIORITY_ABOVE_NORMAL` (+1) for capture/encode/tx.
///
/// No-op on non-Windows platforms.
pub fn set_gaming_thread_priority(is_input: bool) {
    #[cfg(target_os = "windows")]
    {
        windows::set_gaming_thread_priority(is_input);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = is_input;
    }
}

/// Detect the local primary display's native `(width, height, refresh_hz)`.
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    #[cfg(target_os = "windows")]
    {
        windows::detect_local_display_capabilities()
    }
    #[cfg(target_os = "macos")]
    {
        macos::detect_local_display_capabilities()
    }
    #[cfg(target_os = "linux")]
    {
        linux::detect_local_display_capabilities()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        (1920, 1080, 60)
    }
}

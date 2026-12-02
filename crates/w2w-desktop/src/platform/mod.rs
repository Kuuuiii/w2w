//! Cross-platform screen capture and input injection abstractions for Windows, Linux, and macOS.

use thiserror::Error;
use w2w_proto::{AndroidNavButton, PointerAction};

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

/// Keyboard modifier bitmask aligned with `w2w-proto::ControlMessage::KeyEvent`.
pub const MOD_SHIFT: u8 = 0x01;
pub const MOD_CTRL: u8 = 0x02;
pub const MOD_ALT: u8 = 0x04;
pub const MOD_META: u8 = 0x08;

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

/// Captured RGBA8888 desktop frame.
#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8888 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl ScreenFrame {
    /// Construct a validated RGBA frame.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PlatformError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PlatformError::CaptureFailed("frame dimensions overflow".into()))?;
        if width == 0 || height == 0 || rgba.len() != expected {
            return Err(PlatformError::CaptureFailed(format!(
                "invalid RGBA buffer: got {} bytes for {}x{} (expected {})",
                rgba.len(),
                width,
                height,
                expected
            )));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Downscale (bilinear-box / nearest fast) and ensure even dimensions for H.264 compatibility.
    pub fn fit_even_max_width(&self, max_width: u32) -> ScreenFrame {
        let max_w = max_width.max(16) & !1;
        let (target_w, target_h) = if self.width > max_w {
            let scale = max_w as f64 / self.width as f64;
            let tw = max_w;
            let th = (((self.height as f64 * scale).round() as u32).max(16)) & !1;
            (tw, th)
        } else {
            let tw = (self.width & !1).max(16);
            let th = (self.height & !1).max(16);
            (tw, th)
        };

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
            rgba: out,
        }
    }
}

/// Unified desktop screen capture trait.
pub trait ScreenCapturer: Send {
    /// Capture the current primary display as tightly packed RGBA8888 pixels.
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError>;

    /// Human-readable backend identifier (e.g. `"win32-gdi"`, `"x11rb"`, `"macos-coregraphics"`).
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

    /// Human-readable backend identifier.
    fn backend_name(&self) -> &'static str;
}

/// Deterministic synthetic capturer used as a headless fallback and in automated self-tests.
pub struct SyntheticCapturer {
    width: u32,
    height: u32,
    tick: u32,
}

impl SyntheticCapturer {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: (width.max(32)) & !1,
            height: (height.max(32)) & !1,
            tick: 0,
        }
    }
}

impl ScreenCapturer for SyntheticCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut rgba = vec![0u8; w * h * 4];
        let phase = (self.tick.wrapping_mul(11)) as usize;
        self.tick = self.tick.wrapping_add(1);

        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                let bar = ((x + phase) / 40) % 4;
                let (r, g, b) = match bar {
                    0 => (32u8, 128u8, 224u8),
                    1 => (48u8, 192u8, 128u8),
                    2 => (224u8, 160u8, 48u8),
                    _ => (40u8, 48u8, 64u8),
                };
                let grad = ((y * 255) / h.max(1)) as u8;
                rgba[idx] = r.saturating_add(grad / 6);
                rgba[idx + 1] = g.saturating_add(grad / 8);
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
        ScreenFrame::new(self.width, self.height, rgba)
    }

    fn backend_name(&self) -> &'static str {
        "synthetic-rgba"
    }
}

/// No-op input injector used in headless tests or when display input access is unavailable.
pub struct NoopInputInjector;

impl InputInjector for NoopInputInjector {
    fn inject_pointer(
        &mut self,
        _action: PointerAction,
        _x_norm: f32,
        _y_norm: f32,
        _button: u8,
        _delta_y: f32,
    ) -> Result<(), PlatformError> {
        Ok(())
    }

    fn inject_key(
        &mut self,
        _key_code: u32,
        _pressed: bool,
        _modifiers: u8,
    ) -> Result<(), PlatformError> {
        Ok(())
    }

    fn inject_android_nav(&mut self, _action: AndroidNavButton) -> Result<(), PlatformError> {
        Ok(())
    }

    fn backend_name(&self) -> &'static str {
        "noop"
    }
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

/// Optional platform environment notice shown in the Host view (e.g. Wayland portal guidance).
pub fn platform_host_notice() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        linux::wayland_environment_notice()
    }
    #[cfg(target_os = "macos")]
    {
        Some(
            "macOS requires Screen Recording and Accessibility permissions in System Settings > Privacy & Security."
                .to_string(),
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_frame_fit_even_max_width_scales_and_aligns_to_even() {
        let mut cap = SyntheticCapturer::new(1920, 1080);
        let frame = cap.capture_frame().unwrap();
        let scaled = frame.fit_even_max_width(1280);
        assert_eq!(scaled.width, 1280);
        assert_eq!(scaled.height % 2, 0);
        assert_eq!(scaled.rgba.len(), (scaled.width * scaled.height * 4) as usize);

        // Odd dimensions must align down to even for H.264 YUV420
        let odd_rgba = vec![255u8; 321 * 181 * 4];
        let odd = ScreenFrame::new(321, 181, odd_rgba).unwrap();
        let aligned = odd.fit_even_max_width(1280);
        assert_eq!(aligned.width, 320);
        assert_eq!(aligned.height, 180);
    }
}

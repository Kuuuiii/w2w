//! Deterministic synthetic screen capturer and no-op input injector for headless/CI testing.

use w2w_proto::{AndroidNavButton, PointerAction};

use super::{InputInjector, PlatformError, ScreenCapturer, ScreenFrame};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::fast_frame_hash;

    #[test]
    fn screen_frame_fit_even_max_side_handles_landscape_portrait_and_odd_dims() {
        // Landscape 1920x1080 capped to 1280 -> 1280x720
        let mut cap = SyntheticCapturer::new(1920, 1080);
        let frame = cap.capture_frame().unwrap();
        let scaled = frame.fit_even_max_side(1280);
        assert_eq!(scaled.width, 1280);
        assert_eq!(scaled.height, 720);
        assert_eq!(scaled.width % 2, 0);
        assert_eq!(scaled.height % 2, 0);
        assert_eq!(
            scaled.rgba.len(),
            (scaled.width * scaled.height * 4) as usize
        );

        // Portrait 1080x1920 capped to 1280 -> 720x1280 (preserves portrait aspect ratio!)
        let portrait_rgba = vec![128u8; 1080 * 1920 * 4];
        let portrait = ScreenFrame::new(1080, 1920, portrait_rgba).unwrap();
        let scaled_portrait = portrait.fit_even_max_side(1280);
        assert_eq!(scaled_portrait.width, 720);
        assert_eq!(scaled_portrait.height, 1280);
        assert_eq!(scaled_portrait.width % 2, 0);
        assert_eq!(scaled_portrait.height % 2, 0);

        // Odd dimensions must align down to even for H.264 YUV420
        let odd_rgba = vec![255u8; 321 * 181 * 4];
        let odd = ScreenFrame::new(321, 181, odd_rgba).unwrap();
        let aligned = odd.fit_even_max_side(1280);
        assert_eq!(aligned.width, 320);
        assert_eq!(aligned.height, 180);
    }

    #[test]
    fn fast_frame_hash_detects_pixel_change_and_ignores_alpha() {
        let mut a = [10u8, 20, 30, 255].repeat(64 * 64);
        let mut b = a.clone();
        // Changing alpha only must not change the hash (handles BGRX -> BGRA).
        b[3] = 0;
        assert_eq!(fast_frame_hash(64, 64, &a), fast_frame_hash(64, 64, &b));

        // Changing RGB must change the hash.
        a[0] = 200;
        assert_ne!(fast_frame_hash(64, 64, &a), fast_frame_hash(64, 64, &b));
    }
}

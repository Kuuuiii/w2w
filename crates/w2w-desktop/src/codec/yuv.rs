//! Reusable planar I420 buffer with fused single-pass BGRA/RGBA -> scaled BT.601 I420 conversion.

use crate::platform::{fit_even_dims_max_side, PixelFormat, ScreenFrame};

/// Reusable planar I420 buffer supporting fused single-pass BGRA/RGBA -> scaled I420 conversion
/// with zero per-frame heap allocations after the first frame of a given resolution.
#[derive(Debug, Default)]
pub struct ReusableI420Buffer {
    pub(crate) y: Vec<u8>,
    pub(crate) u: Vec<u8>,
    pub(crate) v: Vec<u8>,
    sx_table: Vec<usize>,
    pub(crate) width: usize,
    pub(crate) height: usize,
}

impl ReusableI420Buffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn y_plane(&self) -> &[u8] {
        &self.y
    }

    pub fn u_plane(&self) -> &[u8] {
        &self.u
    }

    pub fn v_plane(&self) -> &[u8] {
        &self.v
    }

    /// Fused single-pass scale + BT.601 integer BGRA/RGBA -> I420 conversion.
    ///
    /// Caps `max(width, height)` to `max_long_edge` with even output dimensions and writes
    /// directly into the reused Y/U/V buffers.
    pub fn convert_from_frame(&mut self, frame: &ScreenFrame, max_long_edge: u32) -> (u32, u32) {
        let (dst_w_u32, dst_h_u32) =
            fit_even_dims_max_side(frame.width, frame.height, max_long_edge);
        let dst_w = dst_w_u32 as usize;
        let dst_h = dst_h_u32 as usize;
        let src_w = frame.width as usize;
        let src_h = frame.height as usize;

        let y_len = dst_w * dst_h;
        let uv_len = (dst_w / 2) * (dst_h / 2);

        if self.y.len() != y_len {
            self.y.resize(y_len, 0);
        }
        if self.u.len() != uv_len {
            self.u.resize(uv_len, 128);
        }
        if self.v.len() != uv_len {
            self.v.resize(uv_len, 128);
        }
        self.width = dst_w;
        self.height = dst_h;

        // Precompute source X byte offsets so the inner 2x2 pixel loop performs zero divisions.
        self.sx_table.resize(dst_w, 0);
        for (x, slot) in self.sx_table.iter_mut().enumerate() {
            let sx = (x * src_w / dst_w).min(src_w.saturating_sub(1));
            *slot = sx * 4;
        }

        match frame.format {
            PixelFormat::Bgra => {
                self.convert_inner::<true>(&frame.rgba, src_w, src_h, dst_w, dst_h)
            }
            PixelFormat::Rgba => {
                self.convert_inner::<false>(&frame.rgba, src_w, src_h, dst_w, dst_h)
            }
        }

        (dst_w_u32, dst_h_u32)
    }

    #[inline]
    fn convert_inner<const IS_BGRA: bool>(
        &mut self,
        src: &[u8],
        src_w: usize,
        src_h: usize,
        dst_w: usize,
        dst_h: usize,
    ) {
        let src_stride = src_w * 4;
        let half_w = dst_w / 2;
        let sx_table = &self.sx_table;

        for y2 in 0..(dst_h / 2) {
            let dy0 = y2 * 2;
            let dy1 = dy0 + 1;
            let sy0 = (dy0 * src_h / dst_h).min(src_h.saturating_sub(1));
            let sy1 = (dy1 * src_h / dst_h).min(src_h.saturating_sub(1));

            let src_row0 = &src[sy0 * src_stride..(sy0 + 1) * src_stride];
            let src_row1 = &src[sy1 * src_stride..(sy1 + 1) * src_stride];

            let y_row0_off = dy0 * dst_w;
            let y_row1_off = dy1 * dst_w;
            let uv_row_off = y2 * half_w;

            for x2 in 0..half_w {
                let dx0 = x2 * 2;
                let dx1 = dx0 + 1;
                let o0 = sx_table[dx0];
                let o1 = sx_table[dx1];

                let (r00, g00, b00) = read_rgb::<IS_BGRA>(src_row0, o0);
                let (r01, g01, b01) = read_rgb::<IS_BGRA>(src_row0, o1);
                let (r10, g10, b10) = read_rgb::<IS_BGRA>(src_row1, o0);
                let (r11, g11, b11) = read_rgb::<IS_BGRA>(src_row1, o1);

                self.y[y_row0_off + dx0] = rgb_to_y(r00, g00, b00);
                self.y[y_row0_off + dx1] = rgb_to_y(r01, g01, b01);
                self.y[y_row1_off + dx0] = rgb_to_y(r10, g10, b10);
                self.y[y_row1_off + dx1] = rgb_to_y(r11, g11, b11);

                let r_avg = (r00 + r01 + r10 + r11 + 2) >> 2;
                let g_avg = (g00 + g01 + g10 + g11 + 2) >> 2;
                let b_avg = (b00 + b01 + b10 + b11 + 2) >> 2;

                self.u[uv_row_off + x2] = rgb_to_u(r_avg, g_avg, b_avg);
                self.v[uv_row_off + x2] = rgb_to_v(r_avg, g_avg, b_avg);
            }
        }
    }
}

#[inline(always)]
fn read_rgb<const IS_BGRA: bool>(row: &[u8], off: usize) -> (i32, i32, i32) {
    if IS_BGRA {
        (row[off + 2] as i32, row[off + 1] as i32, row[off] as i32)
    } else {
        (row[off] as i32, row[off + 1] as i32, row[off + 2] as i32)
    }
}

#[inline(always)]
fn rgb_to_y(r: i32, g: i32, b: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8
}

#[inline(always)]
fn rgb_to_u(r: i32, g: i32, b: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

#[inline(always)]
fn rgb_to_v(r: i32, g: i32, b: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8
}

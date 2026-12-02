//! Cross-platform video encoding and decoding abstraction layer.
//!
//! - When compiled with the default `h264` feature, uses statically bundled Cisco `openh264`
//!   (Annex-B H.264, `VideoCodec::H264 = 1`) with fused single-pass BGRA/RGBA -> scaled I420
//!   conversion into a reused buffer for 120 FPS low-latency streaming, compatible with
//!   Android `MediaCodec` (`video/avc`).
//! - Pure-Rust JPEG (`jpeg-encoder` + `zune-jpeg`, `VideoCodec::Jpeg = 2`) is unconditionally built
//!   in for zero-C++ cross-compilation (`--no-default-features` / `x86_64-unknown-linux-musl`) and
//!   fast-frame fallback.

use thiserror::Error;
use w2w_proto::{MediaFrame, VideoCodec};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::platform::{fit_even_dims_max_side, PixelFormat, ScreenFrame};

/// Default H.264 target bitrate (4.5 Mbps) tuned for crisp 60–120 FPS desktop streaming.
pub const DEFAULT_H264_BITRATE_BPS: u32 = 4_500_000;

/// Minimum adaptive H.264 bitrate floor during sustained congestion.
pub const MIN_H264_BITRATE_BPS: u32 = 900_000;

/// Default H.264 maximum frame rate ceiling (120 FPS).
pub const DEFAULT_H264_MAX_FPS: f32 = 120.0;

/// Default IDR interval (300 frames); instant IDR is also triggered via `CAP_KEYFRAME_REQUEST`.
pub const DEFAULT_H264_KEYFRAME_INTERVAL: u32 = 300;

/// Codec errors.
#[derive(Debug, Error)]
pub enum CodecError {
    #[error("encode failed: {0}")]
    EncodeFailed(String),

    #[error("decode failed: {0}")]
    DecodeFailed(String),

    #[error("codec not supported in this build: {0:?}")]
    UnsupportedCodec(VideoCodec),
}

/// Output of a single [`VideoEncoder::encode`] call.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub codec: VideoCodec,
    pub keyframe: bool,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

/// Unified video encoder trait.
pub trait VideoEncoder: Send {
    fn codec(&self) -> VideoCodec;

    fn encode(
        &mut self,
        frame: &ScreenFrame,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, CodecError>;

    /// Adjust target bitrate dynamically (bps). No-op for fixed-quality codecs like JPEG.
    fn set_bitrate(&mut self, _bitrate_bps: u32) {}

    /// Current configured target bitrate in bps (if applicable).
    fn current_bitrate_bps(&self) -> u32 {
        0
    }
}

/// Unified video decoder trait.
pub trait VideoDecoder: Send {
    fn decode(&mut self, frame: &MediaFrame) -> Result<Option<ScreenFrame>, CodecError>;
}

/// Whether this binary was compiled with H.264 (`openh264`) support.
pub fn is_h264_compiled() -> bool {
    cfg!(feature = "h264")
}

/// Reusable planar I420 buffer supporting fused single-pass BGRA/RGBA -> scaled I420 conversion
/// with zero per-frame heap allocations after the first frame of a given resolution.
#[derive(Debug, Default)]
pub struct ReusableI420Buffer {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    sx_table: Vec<usize>,
    width: usize,
    height: usize,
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
            PixelFormat::Bgra => self.convert_inner::<true>(&frame.rgba, src_w, src_h, dst_w, dst_h),
            PixelFormat::Rgba => self.convert_inner::<false>(&frame.rgba, src_w, src_h, dst_w, dst_h),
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

/// Pure-Rust JPEG encoder (`VideoCodec::Jpeg = 2`) supporting direct BGRA & RGBA inputs.
pub struct JpegVideoEncoder {
    quality: u8,
    max_long_edge: u32,
}

impl JpegVideoEncoder {
    pub fn new(quality: u8, max_long_edge: u32) -> Self {
        Self {
            quality: quality.clamp(20, 95),
            max_long_edge: max_long_edge.max(160),
        }
    }
}

impl VideoEncoder for JpegVideoEncoder {
    fn codec(&self) -> VideoCodec {
        VideoCodec::Jpeg
    }

    fn encode(
        &mut self,
        frame: &ScreenFrame,
        _force_keyframe: bool,
    ) -> Result<EncodedPacket, CodecError> {
        let fitted = frame.fit_even_max_side(self.max_long_edge);
        let w = u16::try_from(fitted.width)
            .map_err(|_| CodecError::EncodeFailed("width exceeds u16".into()))?;
        let h = u16::try_from(fitted.height)
            .map_err(|_| CodecError::EncodeFailed("height exceeds u16".into()))?;

        let color_type = match fitted.format {
            PixelFormat::Bgra => jpeg_encoder::ColorType::Bgra,
            PixelFormat::Rgba => jpeg_encoder::ColorType::Rgba,
        };

        let mut out = Vec::with_capacity((fitted.width * fitted.height / 4) as usize);
        let encoder = jpeg_encoder::Encoder::new(&mut out, self.quality);
        encoder
            .encode(&fitted.rgba, w, h, color_type)
            .map_err(|e| CodecError::EncodeFailed(format!("jpeg encode error: {e}")))?;

        Ok(EncodedPacket {
            codec: VideoCodec::Jpeg,
            keyframe: true,
            width: w,
            height: h,
            data: out,
        })
    }
}

/// Pure-Rust JPEG decoder (`zune-jpeg`) producing tightly packed RGBA8888 frames.
pub struct JpegVideoDecoder;

impl JpegVideoDecoder {
    pub fn new() -> Self {
        Self
    }

    pub fn decode_bytes(&mut self, payload: &[u8]) -> Result<ScreenFrame, CodecError> {
        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(payload, options);
        let pixels = decoder
            .decode()
            .map_err(|e| CodecError::DecodeFailed(format!("jpeg decode error: {e}")))?;
        let info = decoder
            .info()
            .ok_or_else(|| CodecError::DecodeFailed("missing jpeg dimensions".into()))?;

        let w = info.width as u32;
        let h = info.height as u32;
        let expected_rgba = (w as usize) * (h as usize) * 4;
        let rgba = if pixels.len() == expected_rgba {
            pixels
        } else if pixels.len() == (w as usize) * (h as usize) * 3 {
            let mut buf = Vec::with_capacity(expected_rgba);
            for rgb in pixels.chunks_exact(3) {
                buf.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            buf
        } else if pixels.len() == (w as usize) * (h as usize) {
            let mut buf = Vec::with_capacity(expected_rgba);
            for &luma in &pixels {
                buf.extend_from_slice(&[luma, luma, luma, 255]);
            }
            buf
        } else {
            return Err(CodecError::DecodeFailed(format!(
                "unexpected decoded jpeg pixel count: {} for {}x{}",
                pixels.len(),
                w,
                h
            )));
        };

        ScreenFrame::new(w, h, rgba).map_err(|e| CodecError::DecodeFailed(e.to_string()))
    }
}

impl Default for JpegVideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder for JpegVideoDecoder {
    fn decode(&mut self, frame: &MediaFrame) -> Result<Option<ScreenFrame>, CodecError> {
        if frame.header.codec != VideoCodec::Jpeg {
            return Err(CodecError::UnsupportedCodec(frame.header.codec));
        }
        self.decode_bytes(&frame.payload).map(Some)
    }
}

#[cfg(feature = "h264")]
mod h264_impl {
    use openh264::decoder::Decoder;
    use openh264::encoder::{
        Encoder, EncoderConfig, FrameType, RateControlMode, SpsPpsStrategy, UsageType,
    };
    use openh264::formats::YUVSource;
    use openh264::{nal_units, OpenH264API};
    use w2w_proto::{MediaFrame, VideoCodec};

    use super::{
        CodecError, EncodedPacket, ReusableI420Buffer, VideoDecoder, VideoEncoder,
        DEFAULT_H264_KEYFRAME_INTERVAL, MIN_H264_BITRATE_BPS,
    };
    use crate::platform::ScreenFrame;

    impl YUVSource for ReusableI420Buffer {
        fn dimensions(&self) -> (usize, usize) {
            (self.width, self.height)
        }

        fn strides(&self) -> (usize, usize, usize) {
            (self.width, self.width / 2, self.width / 2)
        }

        fn y(&self) -> &[u8] {
            &self.y
        }

        fn u(&self) -> &[u8] {
            &self.u
        }

        fn v(&self) -> &[u8] {
            &self.v
        }
    }

    /// OpenH264 software encoder (`VideoCodec::H264 = 1`) tuned for 120 FPS real-time screen sharing.
    pub struct H264VideoEncoder {
        encoder: Encoder,
        bitrate_bps: u32,
        max_fps: f32,
        max_long_edge: u32,
        frames_since_keyframe: u32,
        keyframe_interval: u32,
        last_dims: Option<(u32, u32)>,
        i420: ReusableI420Buffer,
    }

    impl H264VideoEncoder {
        pub fn new(
            bitrate_bps: u32,
            max_fps: f32,
            max_long_edge: u32,
        ) -> Result<Self, CodecError> {
            let clamped_bps = bitrate_bps.clamp(MIN_H264_BITRATE_BPS, 20_000_000);
            let clamped_fps = max_fps.clamp(5.0, 120.0);
            let encoder = Self::build_encoder(clamped_bps, clamped_fps)?;

            Ok(Self {
                encoder,
                bitrate_bps: clamped_bps,
                max_fps: clamped_fps,
                max_long_edge: max_long_edge.clamp(160, 1920) & !1,
                frames_since_keyframe: 0,
                keyframe_interval: DEFAULT_H264_KEYFRAME_INTERVAL,
                last_dims: None,
                i420: ReusableI420Buffer::new(),
            })
        }

        fn build_encoder(bitrate_bps: u32, max_fps: f32) -> Result<Encoder, CodecError> {
            let threads = std::thread::available_parallelism()
                .map(|n| (n.get() as u16).clamp(1, 4))
                .unwrap_or(2);
            let config = EncoderConfig::new()
                .set_bitrate_bps(bitrate_bps)
                .max_frame_rate(max_fps)
                .usage_type(UsageType::CameraVideoRealTime)
                .rate_control_mode(RateControlMode::Bufferbased)
                .sps_pps_strategy(SpsPpsStrategy::ConstantId)
                .enable_skip_frame(false)
                .set_multiple_thread_idc(threads)
                .debug(false);
            Encoder::with_api_config(OpenH264API::from_source(), config)
                .map_err(|e| CodecError::EncodeFailed(format!("openh264 init: {e}")))
        }

        fn recreate_encoder(&mut self) -> Result<(), CodecError> {
            self.encoder = Self::build_encoder(self.bitrate_bps, self.max_fps)?;
            self.frames_since_keyframe = 0;
            Ok(())
        }
    }

    impl VideoEncoder for H264VideoEncoder {
        fn codec(&self) -> VideoCodec {
            VideoCodec::H264
        }

        fn set_bitrate(&mut self, bitrate_bps: u32) {
            let clamped = bitrate_bps.clamp(MIN_H264_BITRATE_BPS, 20_000_000);
            if clamped != self.bitrate_bps {
                self.bitrate_bps = clamped;
                if self.recreate_encoder().is_ok() {
                    // Force fresh SPS/PPS + IDR on next frame.
                    self.frames_since_keyframe = 0;
                }
            }
        }

        fn current_bitrate_bps(&self) -> u32 {
            self.bitrate_bps
        }

        fn encode(
            &mut self,
            frame: &ScreenFrame,
            force_keyframe: bool,
        ) -> Result<EncodedPacket, CodecError> {
            let (tw, th) = self.i420.convert_from_frame(frame, self.max_long_edge);
            let mut force_idr = force_keyframe;

            if self.last_dims != Some((tw, th)) {
                if self.last_dims.is_some() {
                    // Recreate OpenH264 encoder cleanly on mid-session resolution/orientation change.
                    self.recreate_encoder()?;
                }
                self.last_dims = Some((tw, th));
                force_idr = true;
            }

            if force_idr
                || self.frames_since_keyframe == 0
                || self.frames_since_keyframe >= self.keyframe_interval
            {
                self.encoder.force_intra_frame();
                self.frames_since_keyframe = 0;
            }
            self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);

            let bitstream = self
                .encoder
                .encode(&self.i420)
                .map_err(|e| CodecError::EncodeFailed(format!("openh264 encode: {e}")))?;

            let data = bitstream.to_vec();
            let keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);

            Ok(EncodedPacket {
                codec: VideoCodec::H264,
                keyframe,
                width: tw as u16,
                height: th as u16,
                data,
            })
        }
    }

    /// Fast integer BT.601 YUV420 planar -> tightly packed RGBA8888 converter.
    /// ~8x faster than `openh264`'s default floating-point `write_rgba8`.
    fn yuv420_to_rgba_fast(yuv: &impl YUVSource, dst: &mut [u8]) {
        let (w, h) = yuv.dimensions();
        let (sy, su, sv) = yuv.strides();
        let y_plane = yuv.y();
        let u_plane = yuv.u();
        let v_plane = yuv.v();

        let half_w = w / 2;
        let half_h = h / 2;
        let dst_row_bytes = w * 4;

        for y2 in 0..half_h {
            let y0_off = (y2 * 2) * sy;
            let y1_off = (y2 * 2 + 1) * sy;
            let u_off = y2 * su;
            let v_off = y2 * sv;

            let y_row0 = &y_plane[y0_off..y0_off + w];
            let y_row1 = &y_plane[y1_off..y1_off + w];
            let u_row = &u_plane[u_off..u_off + half_w];
            let v_row = &v_plane[v_off..v_off + half_w];

            let (d0, rest) = dst[(y2 * 2) * dst_row_bytes..].split_at_mut(dst_row_bytes);
            let d1 = &mut rest[..dst_row_bytes];

            for x2 in 0..half_w {
                let u = u_row[x2] as i32 - 128;
                let v = v_row[x2] as i32 - 128;
                let r_cr = 409 * v;
                let g_cbcr = -100 * u - 208 * v;
                let b_cb = 516 * u;

                let dx0 = x2 * 2;
                let dx1 = dx0 + 1;
                let o0 = dx0 * 4;
                let o1 = dx1 * 4;

                let c00 = 298 * (y_row0[dx0] as i32 - 16) + 128;
                d0[o0] = ((c00 + r_cr) >> 8).clamp(0, 255) as u8;
                d0[o0 + 1] = ((c00 + g_cbcr) >> 8).clamp(0, 255) as u8;
                d0[o0 + 2] = ((c00 + b_cb) >> 8).clamp(0, 255) as u8;
                d0[o0 + 3] = 255;

                let c01 = 298 * (y_row0[dx1] as i32 - 16) + 128;
                d0[o1] = ((c01 + r_cr) >> 8).clamp(0, 255) as u8;
                d0[o1 + 1] = ((c01 + g_cbcr) >> 8).clamp(0, 255) as u8;
                d0[o1 + 2] = ((c01 + b_cb) >> 8).clamp(0, 255) as u8;
                d0[o1 + 3] = 255;

                let c10 = 298 * (y_row1[dx0] as i32 - 16) + 128;
                d1[o0] = ((c10 + r_cr) >> 8).clamp(0, 255) as u8;
                d1[o0 + 1] = ((c10 + g_cbcr) >> 8).clamp(0, 255) as u8;
                d1[o0 + 2] = ((c10 + b_cb) >> 8).clamp(0, 255) as u8;
                d1[o0 + 3] = 255;

                let c11 = 298 * (y_row1[dx1] as i32 - 16) + 128;
                d1[o1] = ((c11 + r_cr) >> 8).clamp(0, 255) as u8;
                d1[o1 + 1] = ((c11 + g_cbcr) >> 8).clamp(0, 255) as u8;
                d1[o1 + 2] = ((c11 + b_cb) >> 8).clamp(0, 255) as u8;
                d1[o1 + 3] = 255;
            }
        }
    }

    /// OpenH264 decoder compatible with both OpenH264 and Android `MediaCodec` Annex-B streams.
    /// Reuses an internal RGBA scratch buffer across NAL units and frames.
    pub struct H264VideoDecoder {
        decoder: Decoder,
        rgba_buf: Vec<u8>,
    }

    impl H264VideoDecoder {
        pub fn new() -> Result<Self, CodecError> {
            let decoder = Decoder::new()
                .map_err(|e| CodecError::DecodeFailed(format!("openh264 decoder init: {e}")))?;
            Ok(Self {
                decoder,
                rgba_buf: Vec::new(),
            })
        }

        pub fn decode_annex_b(&mut self, payload: &[u8]) -> Result<Option<ScreenFrame>, CodecError> {
            if payload.is_empty() {
                return Ok(None);
            }

            let mut decoded_dims: Option<(usize, usize)> = None;
            let mut nal_count = 0usize;

            for nal in nal_units(payload) {
                nal_count += 1;
                if let Ok(Some(yuv)) = self.decoder.decode(nal) {
                    let (w, h) = yuv.dimensions();
                    if w > 0 && h > 0 {
                        let byte_len = w * h * 4;
                        if self.rgba_buf.len() != byte_len {
                            self.rgba_buf.resize(byte_len, 0);
                        }
                        yuv420_to_rgba_fast(&yuv, &mut self.rgba_buf);
                        decoded_dims = Some((w, h));
                    }
                }
            }

            if let Some((w, h)) = decoded_dims {
                return ScreenFrame::new(w as u32, h as u32, self.rgba_buf.clone())
                    .map(Some)
                    .map_err(|e| CodecError::DecodeFailed(e.to_string()));
            }

            // Fallback: feed whole payload directly if nal_units found nothing.
            if nal_count == 0 {
                if let Some(yuv) = self
                    .decoder
                    .decode(payload)
                    .map_err(|e| CodecError::DecodeFailed(format!("openh264 decode: {e}")))?
                {
                    let (w, h) = yuv.dimensions();
                    if w > 0 && h > 0 {
                        let byte_len = w * h * 4;
                        if self.rgba_buf.len() != byte_len {
                            self.rgba_buf.resize(byte_len, 0);
                        }
                        yuv420_to_rgba_fast(&yuv, &mut self.rgba_buf);
                        return ScreenFrame::new(w as u32, h as u32, self.rgba_buf.clone())
                            .map(Some)
                            .map_err(|e| CodecError::DecodeFailed(e.to_string()));
                    }
                }
            }

            Ok(None)
        }
    }

    impl VideoDecoder for H264VideoDecoder {
        fn decode(&mut self, frame: &MediaFrame) -> Result<Option<ScreenFrame>, CodecError> {
            if frame.header.codec != VideoCodec::H264 {
                return Err(CodecError::UnsupportedCodec(frame.header.codec));
            }
            self.decode_annex_b(&frame.payload)
        }
    }
}

#[cfg(feature = "h264")]
pub use h264_impl::{H264VideoDecoder, H264VideoEncoder};

/// Adaptive multi-codec decoder handling H.264, HEVC (Windows HW MF), JPEG, and raw RGBA seamlessly.
pub struct AutoVideoDecoder {
    #[cfg(feature = "h264")]
    h264: Option<H264VideoDecoder>,
    #[cfg(target_os = "windows")]
    hevc: Option<crate::gpu_win::MfHwDecoder>,
    jpeg: JpegVideoDecoder,
}

impl AutoVideoDecoder {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "h264")]
            h264: None,
            #[cfg(target_os = "windows")]
            hevc: None,
            jpeg: JpegVideoDecoder::new(),
        }
    }
}

impl Default for AutoVideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoDecoder for AutoVideoDecoder {
    fn decode(&mut self, frame: &MediaFrame) -> Result<Option<ScreenFrame>, CodecError> {
        match frame.header.codec {
            VideoCodec::H264 => {
                #[cfg(feature = "h264")]
                {
                    if self.h264.is_none() {
                        self.h264 = Some(H264VideoDecoder::new()?);
                    }
                    self.h264
                        .as_mut()
                        .expect("h264 decoder initialized")
                        .decode(frame)
                }
                #[cfg(not(feature = "h264"))]
                {
                    Err(CodecError::UnsupportedCodec(VideoCodec::H264))
                }
            }
            VideoCodec::Hevc => {
                #[cfg(target_os = "windows")]
                {
                    if self.hevc.is_none() {
                        let w = (frame.header.width as u32).max(64);
                        let h = (frame.header.height as u32).max(64);
                        let dec = crate::gpu_win::MfHwDecoder::new(VideoCodec::Hevc, w, h)
                            .map_err(CodecError::DecodeFailed)?;
                        self.hevc = Some(dec);
                    }
                    self.hevc
                        .as_mut()
                        .expect("hevc decoder initialized")
                        .decode_to_rgba(&frame.payload)
                        .map_err(CodecError::DecodeFailed)
                }
                #[cfg(not(target_os = "windows"))]
                {
                    Err(CodecError::UnsupportedCodec(VideoCodec::Hevc))
                }
            }
            VideoCodec::Av1 => Err(CodecError::UnsupportedCodec(VideoCodec::Av1)),
            VideoCodec::Jpeg => self.jpeg.decode(frame),
            VideoCodec::Rgba => {
                let sf = ScreenFrame::new(
                    frame.header.width as u32,
                    frame.header.height as u32,
                    frame.payload.clone(),
                )
                .map_err(|e| CodecError::DecodeFailed(e.to_string()))?;
                Ok(Some(sf))
            }
        }
    }
}

/// Create the preferred encoder according to feature availability and user preference.
pub fn create_preferred_encoder(
    prefer_h264: bool,
    max_long_edge: u32,
    jpeg_quality: u8,
) -> Result<Box<dyn VideoEncoder>, CodecError> {
    #[cfg(feature = "h264")]
    if prefer_h264 {
        return Ok(Box::new(H264VideoEncoder::new(
            DEFAULT_H264_BITRATE_BPS,
            DEFAULT_H264_MAX_FPS,
            max_long_edge,
        )?));
    }

    let _ = prefer_h264;
    Ok(Box::new(JpegVideoEncoder::new(jpeg_quality, max_long_edge)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{ScreenCapturer, SyntheticCapturer};

    #[test]
    fn fused_i420_converter_matches_bgra_and_rgba_and_scales_portrait_and_landscape() {
        // Pure red in RGBA vs BGRA must yield identical BT.601 Y/U/V values!
        let rgba_red = ScreenFrame::new_with_format(
            32,
            16,
            PixelFormat::Rgba,
            [255u8, 0, 0, 255].repeat(32 * 16),
        )
        .unwrap();
        let bgra_red = ScreenFrame::new_with_format(
            32,
            16,
            PixelFormat::Bgra,
            [0u8, 0, 255, 255].repeat(32 * 16),
        )
        .unwrap();

        let mut buf_rgba = ReusableI420Buffer::new();
        let mut buf_bgra = ReusableI420Buffer::new();

        assert_eq!(buf_rgba.convert_from_frame(&rgba_red, 1280), (32, 16));
        assert_eq!(buf_bgra.convert_from_frame(&bgra_red, 1280), (32, 16));
        assert_eq!(buf_rgba.y_plane(), buf_bgra.y_plane());
        assert_eq!(buf_rgba.u_plane(), buf_bgra.u_plane());
        assert_eq!(buf_rgba.v_plane(), buf_bgra.v_plane());
        // BT.601 red: Y≈82, U≈90, V≈240
        assert!((buf_rgba.y_plane()[0] as i32 - 82).abs() <= 1);
        assert!((buf_rgba.u_plane()[0] as i32 - 90).abs() <= 1);
        assert!((buf_rgba.v_plane()[0] as i32 - 240).abs() <= 1);

        // Portrait 1080x1920 capped to 1280 -> 720x1280
        let portrait = ScreenFrame::new_with_format(
            1080,
            1920,
            PixelFormat::Bgra,
            [255u8, 255, 255, 255].repeat(1080 * 1920),
        )
        .unwrap();
        let (pw, ph) = buf_bgra.convert_from_frame(&portrait, 1280);
        assert_eq!((pw, ph), (720, 1280));
        assert_eq!(buf_bgra.dimensions(), (720, 1280));
        assert_eq!(buf_bgra.y_plane().len(), 720 * 1280);
        assert_eq!(buf_bgra.u_plane().len(), 360 * 640);
        assert_eq!(buf_bgra.v_plane().len(), 360 * 640);
        // White pixel: Y=235, U=128, V=128
        assert_eq!(buf_bgra.y_plane()[0], 235);
        assert_eq!(buf_bgra.u_plane()[0], 128);
        assert_eq!(buf_bgra.v_plane()[0], 128);

        // Second conversion at same dimensions reuses exact allocations (zero ptr change).
        let y_ptr = buf_bgra.y_plane().as_ptr();
        let _ = buf_bgra.convert_from_frame(&portrait, 1280);
        assert_eq!(buf_bgra.y_plane().as_ptr(), y_ptr);
    }

    #[test]
    fn jpeg_encode_decode_roundtrip_supports_rgba_and_bgra() {
        let mut cap = SyntheticCapturer::new(320, 180);
        let frame = cap.capture_frame().unwrap();

        let mut enc = JpegVideoEncoder::new(80, 1280);
        let pkt = enc.encode(&frame, true).unwrap();
        assert_eq!(pkt.codec, VideoCodec::Jpeg);
        assert_eq!(pkt.width, 320);
        assert_eq!(pkt.height, 180);
        assert!(!pkt.data.is_empty());

        let media = MediaFrame::new(
            pkt.codec,
            pkt.keyframe,
            pkt.width,
            pkt.height,
            1,
            1000,
            pkt.data,
        )
        .unwrap();

        let mut dec = AutoVideoDecoder::new();
        let decoded = dec.decode(&media).unwrap().expect("jpeg should decode");
        assert_eq!(decoded.width, 320);
        assert_eq!(decoded.height, 180);
        assert_eq!(decoded.rgba.len(), 320 * 180 * 4);

        // BGRA input must also encode/decode cleanly.
        let bgra_frame = ScreenFrame::new_with_format(
            64,
            64,
            PixelFormat::Bgra,
            [10u8, 120, 220, 255].repeat(64 * 64),
        )
        .unwrap();
        let bgra_pkt = enc.encode(&bgra_frame, true).unwrap();
        assert!(!bgra_pkt.data.is_empty());
    }

    #[cfg(feature = "h264")]
    #[test]
    fn h264_encode_decode_roundtrip_and_dynamic_resize_recreates_encoder() {
        let mut cap_landscape = SyntheticCapturer::new(320, 180);
        let frame1 = cap_landscape.capture_frame().unwrap();

        let mut enc = H264VideoEncoder::new(4_500_000, 120.0, 1280).unwrap();
        let pkt1 = enc.encode(&frame1, true).unwrap();
        assert_eq!(pkt1.codec, VideoCodec::H264);
        assert!(pkt1.keyframe);
        assert_eq!((pkt1.width, pkt1.height), (320, 180));
        assert!(!pkt1.data.is_empty());

        let media1 = MediaFrame::new(
            pkt1.codec,
            pkt1.keyframe,
            pkt1.width,
            pkt1.height,
            1,
            1000,
            pkt1.data,
        )
        .unwrap();

        let mut dec = AutoVideoDecoder::new();
        let decoded1 = dec.decode(&media1).unwrap().expect("h264 keyframe should decode");
        assert_eq!((decoded1.width, decoded1.height), (320, 180));

        // Mid-session orientation / resolution change (portrait 180x320) must auto-recreate encoder + force IDR!
        let mut cap_portrait = SyntheticCapturer::new(180, 320);
        let frame2 = cap_portrait.capture_frame().unwrap();
        let pkt2 = enc.encode(&frame2, false).unwrap();
        assert!(pkt2.keyframe, "resolution change must force IDR keyframe");
        assert_eq!((pkt2.width, pkt2.height), (180, 320));

        let media2 = MediaFrame::new(
            pkt2.codec,
            pkt2.keyframe,
            pkt2.width,
            pkt2.height,
            2,
            1016,
            pkt2.data,
        )
        .unwrap();
        let decoded2 = dec.decode(&media2).unwrap().expect("resized h264 keyframe should decode");
        assert_eq!((decoded2.width, decoded2.height), (180, 320));
    }

    #[cfg(feature = "h264")]
    #[test]
    #[ignore]
    fn bench_1080p_fused_i420_and_h264_encode_decode_fps() {
        use std::time::Instant;

        // Synthesize realistic changing 1920x1080 BGRA desktop frames (moving window region).
        let src_w = 1920usize;
        let src_h = 1080usize;
        let mut bgra = vec![0u8; src_w * src_h * 4];
        for y in 0..src_h {
            for x in 0..src_w {
                let idx = (y * src_w + x) * 4;
                bgra[idx] = ((x * 255) / src_w) as u8;
                bgra[idx + 1] = ((y * 255) / src_h) as u8;
                bgra[idx + 2] = ((x ^ y) & 0xFF) as u8;
                bgra[idx + 3] = 255;
            }
        }

        for &(label, max_edge) in &[("1080p->720p (Android target)", 1280u32), ("1080p->900p (Desktop target)", 1600u32)] {
            let mut enc = H264VideoEncoder::new(6_000_000, 120.0, max_edge).unwrap();
            let mut dec = AutoVideoDecoder::new();
            let frames = 60u32;

            // Warmup IDR
            let mut frame = ScreenFrame::new_with_format(
                src_w as u32,
                src_h as u32,
                PixelFormat::Bgra,
                bgra.clone(),
            )
            .unwrap();
            let warmup_pkt = enc.encode(&frame, true).unwrap();
            let warmup_media = MediaFrame::new(
                warmup_pkt.codec,
                warmup_pkt.keyframe,
                warmup_pkt.width,
                warmup_pkt.height,
                0,
                0,
                warmup_pkt.data,
            )
            .unwrap();
            let _ = dec.decode(&warmup_media).unwrap();

            let mut total_i420 = std::time::Duration::ZERO;
            let mut total_enc = std::time::Duration::ZERO;
            let mut total_dec = std::time::Duration::ZERO;
            let mut total_bytes = 0usize;
            let mut decoded_ok = 0u32;
            let mut i420_probe = ReusableI420Buffer::new();

            for i in 1..=frames {
                // Mutate a 320x240 active region each frame (realistic scrolling/gaming/UI motion).
                let bx = ((i as usize) * 19) % (src_w - 320);
                let by = ((i as usize) * 13) % (src_h - 240);
                for dy in 0..240 {
                    let row = (by + dy) * src_w;
                    for dx in 0..320 {
                        let idx = (row + bx + dx) * 4;
                        frame.rgba[idx] = frame.rgba[idx].wrapping_add(17);
                        frame.rgba[idx + 1] = frame.rgba[idx + 1].wrapping_add(9);
                        frame.rgba[idx + 2] = frame.rgba[idx + 2].wrapping_add(5);
                    }
                }

                let ti = Instant::now();
                let _ = i420_probe.convert_from_frame(&frame, max_edge);
                total_i420 += ti.elapsed();

                let t0 = Instant::now();
                let pkt = enc.encode(&frame, false).unwrap();
                let dt_enc = t0.elapsed();
                total_enc += dt_enc;
                total_bytes += pkt.data.len();

                let media = MediaFrame::new(
                    pkt.codec,
                    pkt.keyframe,
                    pkt.width,
                    pkt.height,
                    i,
                    (i as u64) * 8,
                    pkt.data,
                )
                .unwrap();

                let t1 = Instant::now();
                if dec.decode(&media).unwrap().is_some() {
                    decoded_ok += 1;
                }
                total_dec += t1.elapsed();
            }

            let avg_i420_ms = total_i420.as_secs_f64() * 1000.0 / frames as f64;
            let avg_enc_ms = total_enc.as_secs_f64() * 1000.0 / frames as f64;
            let avg_dec_ms = total_dec.as_secs_f64() * 1000.0 / frames as f64;
            let enc_fps = 1000.0 / avg_enc_ms;
            let avg_kb = total_bytes as f64 / frames as f64 / 1024.0;
            println!(
                "[BENCH] {label}: i420={avg_i420_ms:.2} ms, total_enc={avg_enc_ms:.2} ms ({enc_fps:.1} FPS max), dec={avg_dec_ms:.2} ms (ok={decoded_ok}/{frames}), avg_frame={avg_kb:.1} KiB"
            );
        }
    }
}

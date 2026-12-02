//! Statically bundled Cisco `openh264` Annex-B H.264 encoder & decoder (`feature = "h264"`).

use openh264::decoder::Decoder;
use openh264::encoder::{
    Encoder, EncoderConfig, FrameType, RateControlMode, SpsPpsStrategy, UsageType,
};
use openh264::formats::YUVSource;
use openh264::{nal_units, OpenH264API};
use w2w_proto::{MediaFrame, VideoCodec};

use super::yuv::ReusableI420Buffer;
use super::{
    CodecError, EncodedPacket, VideoDecoder, VideoEncoder, DEFAULT_H264_KEYFRAME_INTERVAL,
    MIN_H264_BITRATE_BPS,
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
    pub fn new(bitrate_bps: u32, max_fps: f32, max_long_edge: u32) -> Result<Self, CodecError> {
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

//! Cross-platform video encoding and decoding abstraction layer.
//!
//! - When compiled with the default `h264` feature, uses statically bundled Cisco `openh264`
//!   (Annex-B H.264, `VideoCodec::H264 = 1`) for low-bandwidth screen streaming, compatible with
//!   Android `MediaCodec` (`video/avc`).
//! - Pure-Rust JPEG (`jpeg-encoder` + `zune-jpeg`, `VideoCodec::Jpeg = 2`) is unconditionally built
//!   in for zero-C++ cross-compilation (`--no-default-features` / `x86_64-unknown-linux-musl`) and
//!   fast-frame fallback.

use thiserror::Error;
use w2w_proto::{MediaFrame, VideoCodec};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::platform::ScreenFrame;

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
}

/// Unified video decoder trait.
pub trait VideoDecoder: Send {
    fn decode(&mut self, frame: &MediaFrame) -> Result<Option<ScreenFrame>, CodecError>;
}

/// Whether this binary was compiled with H.264 (`openh264`) support.
pub fn is_h264_compiled() -> bool {
    cfg!(feature = "h264")
}

/// Pure-Rust JPEG encoder (`VideoCodec::Jpeg = 2`).
pub struct JpegVideoEncoder {
    quality: u8,
    max_width: u32,
}

impl JpegVideoEncoder {
    pub fn new(quality: u8, max_width: u32) -> Self {
        Self {
            quality: quality.clamp(20, 95),
            max_width: max_width.max(160),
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
        let fitted = frame.fit_even_max_width(self.max_width);
        let w = u16::try_from(fitted.width)
            .map_err(|_| CodecError::EncodeFailed("width exceeds u16".into()))?;
        let h = u16::try_from(fitted.height)
            .map_err(|_| CodecError::EncodeFailed("height exceeds u16".into()))?;

        let mut out = Vec::with_capacity((fitted.width * fitted.height / 4) as usize);
        let encoder = jpeg_encoder::Encoder::new(&mut out, self.quality);
        encoder
            .encode(&fitted.rgba, w, h, jpeg_encoder::ColorType::Rgba)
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
        // Handle grayscale or RGB output safely if the source JPEG had non-4-channel output.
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
    use openh264::encoder::{Encoder, EncoderConfig, FrameType, SpsPpsStrategy, UsageType};
    use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};
    use openh264::{nal_units, OpenH264API};
    use w2w_proto::{MediaFrame, VideoCodec};

    use super::{CodecError, EncodedPacket, VideoDecoder, VideoEncoder};
    use crate::platform::ScreenFrame;

    /// OpenH264 software encoder (`VideoCodec::H264 = 1`) configured for real-time screen sharing.
    pub struct H264VideoEncoder {
        encoder: Encoder,
        max_width: u32,
        frames_since_keyframe: u32,
        keyframe_interval: u32,
    }

    impl H264VideoEncoder {
        pub fn new(bitrate_bps: u32, max_fps: f32, max_width: u32) -> Result<Self, CodecError> {
            let config = EncoderConfig::new()
                .set_bitrate_bps(bitrate_bps.max(250_000))
                .max_frame_rate(max_fps.clamp(5.0, 60.0))
                .usage_type(UsageType::ScreenContentRealTime)
                .sps_pps_strategy(SpsPpsStrategy::ConstantId)
                .enable_skip_frame(false)
                .debug(false);
            let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
                .map_err(|e| CodecError::EncodeFailed(format!("openh264 init: {e}")))?;

            Ok(Self {
                encoder,
                max_width: max_width.clamp(160, 1920) & !1,
                frames_since_keyframe: 0,
                keyframe_interval: 60,
            })
        }
    }

    impl VideoEncoder for H264VideoEncoder {
        fn codec(&self) -> VideoCodec {
            VideoCodec::H264
        }

        fn encode(
            &mut self,
            frame: &ScreenFrame,
            force_keyframe: bool,
        ) -> Result<EncodedPacket, CodecError> {
            let fitted = frame.fit_even_max_width(self.max_width);
            let w = fitted.width as usize;
            let h = fitted.height as usize;

            if force_keyframe
                || self.frames_since_keyframe == 0
                || self.frames_since_keyframe >= self.keyframe_interval
            {
                self.encoder.force_intra_frame();
                self.frames_since_keyframe = 0;
            }
            self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);

            let rgba_src = RgbaSliceU8::new(&fitted.rgba, (w, h));
            let yuv = YUVBuffer::from_rgb_source(rgba_src);
            let bitstream = self
                .encoder
                .encode(&yuv)
                .map_err(|e| CodecError::EncodeFailed(format!("openh264 encode: {e}")))?;

            let data = bitstream.to_vec();
            let keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);

            Ok(EncodedPacket {
                codec: VideoCodec::H264,
                keyframe,
                width: fitted.width as u16,
                height: fitted.height as u16,
                data,
            })
        }
    }

    /// OpenH264 decoder compatible with both OpenH264 and Android `MediaCodec` Annex-B streams.
    pub struct H264VideoDecoder {
        decoder: Decoder,
    }

    impl H264VideoDecoder {
        pub fn new() -> Result<Self, CodecError> {
            let decoder = Decoder::new()
                .map_err(|e| CodecError::DecodeFailed(format!("openh264 decoder init: {e}")))?;
            Ok(Self { decoder })
        }

        pub fn decode_annex_b(&mut self, payload: &[u8]) -> Result<Option<ScreenFrame>, CodecError> {
            if payload.is_empty() {
                return Ok(None);
            }

            // First try feeding individual NAL units (handles SPS + PPS + IDR from MediaCodec & OpenH264).
            let mut latest_frame: Option<ScreenFrame> = None;
            let mut nal_count = 0usize;
            for nal in nal_units(payload) {
                nal_count += 1;
                if let Ok(Some(yuv)) = self.decoder.decode(nal) {
                    let (w, h) = yuv.dimensions();
                    if w > 0 && h > 0 {
                        let mut rgba = vec![0u8; w * h * 4];
                        yuv.write_rgba8(&mut rgba);
                        latest_frame = Some(
                            ScreenFrame::new(w as u32, h as u32, rgba)
                                .map_err(|e| CodecError::DecodeFailed(e.to_string()))?,
                        );
                    }
                }
            }

            if latest_frame.is_some() {
                return Ok(latest_frame);
            }

            // Fallback: feed whole payload directly if nal_units found nothing or returned none.
            if nal_count == 0 {
                if let Some(yuv) = self
                    .decoder
                    .decode(payload)
                    .map_err(|e| CodecError::DecodeFailed(format!("openh264 decode: {e}")))?
                {
                    let (w, h) = yuv.dimensions();
                    if w > 0 && h > 0 {
                        let mut rgba = vec![0u8; w * h * 4];
                        yuv.write_rgba8(&mut rgba);
                        return Ok(Some(
                            ScreenFrame::new(w as u32, h as u32, rgba)
                                .map_err(|e| CodecError::DecodeFailed(e.to_string()))?,
                        ));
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

/// Adaptive multi-codec decoder handling H.264, JPEG, and raw RGBA seamlessly.
pub struct AutoVideoDecoder {
    #[cfg(feature = "h264")]
    h264: Option<H264VideoDecoder>,
    jpeg: JpegVideoDecoder,
}

impl AutoVideoDecoder {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "h264")]
            h264: None,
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
    max_width: u32,
    jpeg_quality: u8,
) -> Result<Box<dyn VideoEncoder>, CodecError> {
    #[cfg(feature = "h264")]
    if prefer_h264 {
        return Ok(Box::new(H264VideoEncoder::new(2_400_000, 30.0, max_width)?));
    }

    let _ = prefer_h264;
    Ok(Box::new(JpegVideoEncoder::new(jpeg_quality, max_width)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{ScreenCapturer, SyntheticCapturer};

    #[test]
    fn jpeg_encode_decode_roundtrip_preserves_dimensions() {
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
    }

    #[cfg(feature = "h264")]
    #[test]
    fn h264_encode_decode_roundtrip_preserves_dimensions() {
        let mut cap = SyntheticCapturer::new(320, 180);
        let frame = cap.capture_frame().unwrap();

        let mut enc = H264VideoEncoder::new(1_500_000, 30.0, 1280).unwrap();
        let pkt = enc.encode(&frame, true).unwrap();
        assert_eq!(pkt.codec, VideoCodec::H264);
        assert!(pkt.keyframe);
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
        let decoded = dec.decode(&media).unwrap().expect("h264 keyframe should decode");
        assert_eq!(decoded.width, 320);
        assert_eq!(decoded.height, 180);
        assert_eq!(decoded.rgba.len(), 320 * 180 * 4);
    }
}

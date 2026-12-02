//! Pure-Rust JPEG video encoder (`jpeg-encoder`) and decoder (`zune-jpeg`).

use w2w_proto::{MediaFrame, VideoCodec};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::{CodecError, EncodedPacket, VideoDecoder, VideoEncoder};
use crate::platform::{PixelFormat, ScreenFrame};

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
            for rgb in pixels.as_chunks::<3>().0 {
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

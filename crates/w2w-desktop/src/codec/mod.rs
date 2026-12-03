//! Cross-platform video encoding and decoding abstraction layer (`yuv`, `h264`, `jpeg`).

#[cfg(feature = "h264")]
pub mod h264;
pub mod jpeg;
pub mod yuv;

#[cfg(feature = "h264")]
pub use h264::{H264VideoDecoder, H264VideoEncoder};
pub use jpeg::{JpegVideoDecoder, JpegVideoEncoder};
pub use yuv::ReusableI420Buffer;

use thiserror::Error;
use w2w_proto::{MediaFrame, VideoCodec};

use crate::platform::ScreenFrame;

/// Default H.264 target bitrate (4.5 Mbps) tuned for crisp 60-120 FPS desktop streaming.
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

/// Inspect Annex-B NAL start codes to detect H.264 IDR/SPS (NAL types 5/7) or HEVC IDR/CRA/VPS
/// (NAL types 19..=21 or 32). Non-interframe codecs (JPEG/RGBA) always return `true`.
pub fn is_encoded_keyframe(codec: VideoCodec, header_keyframe: bool, data: &[u8]) -> bool {
    match codec {
        VideoCodec::Jpeg | VideoCodec::Rgba => true,
        VideoCodec::Av1 => header_keyframe,
        VideoCodec::H264 | VideoCodec::Hevc => {
            if header_keyframe {
                return true;
            }
            let mut i = 0usize;
            while i + 4 < data.len() {
                let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                    3
                } else if i + 5 <= data.len()
                    && data[i] == 0
                    && data[i + 1] == 0
                    && data[i + 2] == 0
                    && data[i + 3] == 1
                {
                    4
                } else {
                    i += 1;
                    continue;
                };
                let nal_byte = data[i + sc_len];
                match codec {
                    VideoCodec::H264 => {
                        let nal_type = nal_byte & 0x1F;
                        if nal_type == 5 || nal_type == 7 {
                            return true;
                        }
                    }
                    VideoCodec::Hevc => {
                        let nal_type = (nal_byte >> 1) & 0x3F;
                        if (19..=21).contains(&nal_type) || nal_type == 32 {
                            return true;
                        }
                    }
                    _ => {}
                }
                i += sc_len + 1;
            }
            false
        }
    }
}

/// Adaptive multi-codec decoder handling H.264 (Windows MF HW first -> OpenH264 fallback),
/// HEVC (Windows HW MF), JPEG, and raw RGBA seamlessly.
pub struct AutoVideoDecoder {
    #[cfg(target_os = "windows")]
    h264_hw: Option<crate::gpu_win::MfHwDecoder>,
    #[cfg(target_os = "windows")]
    h264_hw_failed: bool,
    #[cfg(feature = "h264")]
    h264: Option<H264VideoDecoder>,
    #[cfg(target_os = "windows")]
    hevc: Option<crate::gpu_win::MfHwDecoder>,
    jpeg: JpegVideoDecoder,
}

impl AutoVideoDecoder {
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            h264_hw: None,
            #[cfg(target_os = "windows")]
            h264_hw_failed: false,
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
                #[cfg(target_os = "windows")]
                if !self.h264_hw_failed {
                    if self.h264_hw.is_none() {
                        let w = (frame.header.width as u32).max(64);
                        let h = (frame.header.height as u32).max(64);
                        match crate::gpu_win::MfHwDecoder::new(VideoCodec::H264, w, h) {
                            Ok(dec) => {
                                self.h264_hw = Some(dec);
                            }
                            Err(err) => {
                                crate::logger::log_warn(
                                    "codec",
                                    format!(
                                        "Windows MF H.264 HW decoder unavailable ({err}); falling back to OpenH264"
                                    ),
                                );
                                self.h264_hw_failed = true;
                            }
                        }
                    }
                    if let Some(hw) = self.h264_hw.as_mut() {
                        match hw.decode_to_rgba(&frame.payload) {
                            Ok(decoded) => return Ok(decoded),
                            Err(err) => {
                                crate::logger::log_warn(
                                    "codec",
                                    format!(
                                        "Windows MF H.264 HW decode error ({err}); switching to OpenH264 fallback"
                                    ),
                                );
                                self.h264_hw = None;
                                self.h264_hw_failed = true;
                            }
                        }
                    }
                }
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
    use crate::platform::{PixelFormat, ScreenCapturer, SyntheticCapturer};

    #[test]
    fn fused_i420_converter_matches_bgra_and_rgba_and_scales_portrait_and_landscape() {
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
        assert!((buf_rgba.y_plane()[0] as i32 - 82).abs() <= 1);
        assert!((buf_rgba.u_plane()[0] as i32 - 90).abs() <= 1);
        assert!((buf_rgba.v_plane()[0] as i32 - 240).abs() <= 1);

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
        assert_eq!(buf_bgra.y_plane()[0], 235);
        assert_eq!(buf_bgra.u_plane()[0], 128);
        assert_eq!(buf_bgra.v_plane()[0], 128);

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
        let decoded1 = dec
            .decode(&media1)
            .unwrap()
            .expect("h264 keyframe should decode");
        assert_eq!((decoded1.width, decoded1.height), (320, 180));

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
        let decoded2 = dec
            .decode(&media2)
            .unwrap()
            .expect("resized h264 keyframe should decode");
        assert_eq!((decoded2.width, decoded2.height), (180, 320));
    }
}

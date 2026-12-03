//! Unified compile-time static-dispatch GPU acceleration abstraction (`gpu`).
//!
//! All platform backends implement the zero-cost traits defined here and are selected at compile
//! time via [`NativeHwPipeline`] (zero vtable indirection, 0 ns runtime dispatch overhead on the
//! hot capture / encode / decode / present path):
//! - **Windows**: [`WindowsD3d11Pipeline`] (`#[inline(always)]` zero-cost wrapper over `crate::gpu_win`).
//! - **Linux (glibc)**: `crate::gpu_linux::LinuxHwPipeline` (runtime `dlopen` VA-API / NVENC / PipeWire / Wayland Portal).
//! - **macOS**: `crate::gpu_macos::MacOsHwPipeline` (ScreenCaptureKit / VideoToolbox / CoreAudio).
//! - **Linux (musl) / Other**: [`SoftwareFallbackPipeline`].

use w2w_proto::{VideoCodec, CODEC_BIT_H264_8_420};

/// Video frame color-space and transfer metadata for end-to-end HDR/SDR fidelity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpaceMetadata {
    /// Rec.709 limited/studio range (16..235 luma) — standard SDR video default.
    #[default]
    Bt709Studio,
    /// Rec.709 full range (0..255 luma) — crisp desktop text / UI capture.
    Bt709Full,
    /// Rec.2020 PQ (SMPTE ST 2084) 10-bit HDR10 pipeline.
    Bt2020Pq10,
}

impl ColorSpaceMetadata {
    /// Returns `true` when this color space carries 10-bit HDR10 PQ luminance.
    #[inline(always)]
    pub const fn is_hdr10(self) -> bool {
        matches!(self, Self::Bt2020Pq10)
    }
}

/// GPU / CPU video surface chroma subsampling and pixel layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChromaFormat {
    /// 8-bit 4:2:0 semi-planar Y + interleaved UV (`DXGI_FORMAT_NV12`, `VA_FOURCC_NV12`, `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`).
    #[default]
    Nv12,
    /// 10-bit 4:2:0 semi-planar Y + interleaved UV (`DXGI_FORMAT_P010`, HDR10).
    P010,
    /// 8-bit 4:4:4 full-chroma layout for sharp desktop text.
    Yuv444,
    /// 8-bit packed BGRA (`[B, G, R, A]`, native desktop compositor surface).
    Bgra8,
}

impl ChromaFormat {
    /// Returns `true` for 10-bit pixel layouts.
    #[inline(always)]
    pub const fn is_10bit(self) -> bool {
        matches!(self, Self::P010)
    }
}

/// Cross-platform hardware video & display capability summary returned by [`NativeHwPipeline::probe_capabilities`].
#[derive(Debug, Clone)]
pub struct HwPipelineCapabilities {
    pub backend_name: &'static str,
    pub adapter_name: String,
    pub h264_hw_enc: bool,
    pub hevc_hw_enc: bool,
    pub av1_hw_enc: bool,
    pub h264_hw_dec: bool,
    pub hevc_hw_dec: bool,
    pub av1_hw_dec: bool,
    /// Asymmetric encoder codec bitmask (`w2w_proto::CODEC_BIT_*`).
    pub enc_codecs: u16,
    /// Asymmetric decoder codec bitmask (`w2w_proto::CODEC_BIT_*`).
    pub dec_codecs: u16,
    /// True if hardware encoder supports Gradual Decoder Refresh (intra-refresh).
    pub supports_gdr_enc: bool,
    /// True if hardware decoder accepts intra-refresh bitstreams.
    pub supports_gdr_dec: bool,
    /// True only when an HDR10 display + 10-bit pipeline is verified active.
    pub hdr10_display: bool,
    /// True when the active backend captures into GPU/DMA surfaces without CPU readback.
    pub zero_copy_capture: bool,
    pub native_width: u16,
    pub native_height: u16,
    pub native_refresh_hz: u16,
}

impl Default for HwPipelineCapabilities {
    fn default() -> Self {
        Self {
            backend_name: "software-fallback",
            adapter_name: "Software CPU".into(),
            h264_hw_enc: false,
            hevc_hw_enc: false,
            av1_hw_enc: false,
            h264_hw_dec: false,
            hevc_hw_dec: false,
            av1_hw_dec: false,
            enc_codecs: CODEC_BIT_H264_8_420,
            dec_codecs: CODEC_BIT_H264_8_420,
            supports_gdr_enc: false,
            supports_gdr_dec: false,
            hdr10_display: false,
            zero_copy_capture: false,
            native_width: 1920,
            native_height: 1080,
            native_refresh_hz: 60,
        }
    }
}

/// Zero-cost trait describing a GPU or system-memory video surface.
pub trait GpuSurface {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn chroma_format(&self) -> ChromaFormat;
    fn color_space(&self) -> ColorSpaceMetadata;
}

/// Zero-cost hardware desktop capture backend producing [`Self::Surface`] handles.
pub trait HwCaptureBackend {
    type Surface: GpuSurface;

    /// Capture the next desktop frame, waiting up to `timeout_ms` milliseconds.
    /// Returns `Ok(None)` on timeout / unchanged output.
    fn capture_surface(&mut self, timeout_ms: u32) -> Result<Option<Self::Surface>, String>;

    fn backend_name(&self) -> &'static str;
}

/// Zero-cost hardware video encoder consuming [`Self::Surface`] handles.
pub trait HwVideoEncoder {
    type Surface: GpuSurface;

    /// Encode `surface` into Annex-B `out_bitstream`. Returns `Ok(true)` if the output is a keyframe.
    fn encode_surface(
        &mut self,
        surface: &Self::Surface,
        force_idr: bool,
        out_bitstream: &mut Vec<u8>,
    ) -> Result<bool, String>;

    /// Dynamically adjust target bitrate (throttled internally to avoid driver stalls).
    fn set_bitrate_bps(&mut self, bitrate_bps: u32);

    fn codec(&self) -> VideoCodec;
    fn backend_name(&self) -> &'static str;
}

/// Zero-cost hardware video decoder outputting [`Self::Surface`] handles.
pub trait HwVideoDecoder {
    type Surface: GpuSurface;

    /// Decode an Annex-B access unit into a GPU surface (or `Ok(None)` if decoder needs more input).
    fn decode_to_surface(&mut self, bitstream: &[u8]) -> Result<Option<Self::Surface>, String>;

    fn codec(&self) -> VideoCodec;
    fn backend_name(&self) -> &'static str;
}

/// Zero-cost GPU surface presenter (Flip-Model SwapChain / Metal / Wayland dmabuf).
pub trait GpuSurfacePresenter {
    type Surface: GpuSurface;

    fn present_surface(&mut self, surface: &Self::Surface) -> Result<(), String>;
    fn backend_name(&self) -> &'static str;
}

/// Compile-time hardware pipeline provider trait.
pub trait HwPipelineProvider {
    fn probe_capabilities() -> HwPipelineCapabilities;
}

/// CPU-backed BGRA/NV12 surface for fallback or upload-staged paths.
#[derive(Debug, Clone)]
pub struct CpuVideoSurface {
    pub width: u32,
    pub height: u32,
    pub chroma: ChromaFormat,
    pub color: ColorSpaceMetadata,
    pub data: Vec<u8>,
}

impl GpuSurface for CpuVideoSurface {
    #[inline(always)]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline(always)]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn chroma_format(&self) -> ChromaFormat {
        self.chroma
    }

    #[inline(always)]
    fn color_space(&self) -> ColorSpaceMetadata {
        self.color
    }
}

/// Pure software fallback pipeline (used on Linux `musl` static builds and unsupported OS targets).
pub struct SoftwareFallbackPipeline;

impl SoftwareFallbackPipeline {
    #[inline(always)]
    pub fn probe_capabilities() -> HwPipelineCapabilities {
        let (w, h, hz) = crate::platform::detect_local_display_capabilities();
        HwPipelineCapabilities {
            native_width: w,
            native_height: h,
            native_refresh_hz: hz,
            ..HwPipelineCapabilities::default()
        }
    }
}

impl HwPipelineProvider for SoftwareFallbackPipeline {
    #[inline(always)]
    fn probe_capabilities() -> HwPipelineCapabilities {
        Self::probe_capabilities()
    }
}

/// Zero-cost Windows D3D11 + Media Foundation static-dispatch wrapper over `crate::gpu_win`.
#[cfg(target_os = "windows")]
pub struct WindowsD3d11Pipeline;

#[cfg(target_os = "windows")]
impl GpuSurface for crate::gpu_win::CapturedNv12Frame {
    #[inline(always)]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline(always)]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn chroma_format(&self) -> ChromaFormat {
        ChromaFormat::Nv12
    }

    #[inline(always)]
    fn color_space(&self) -> ColorSpaceMetadata {
        ColorSpaceMetadata::Bt709Studio
    }
}

#[cfg(target_os = "windows")]
impl GpuSurface for crate::gpu_win::DecodedVramFrame {
    #[inline(always)]
    fn width(&self) -> u32 {
        self.width
    }

    #[inline(always)]
    fn height(&self) -> u32 {
        self.height
    }

    #[inline(always)]
    fn chroma_format(&self) -> ChromaFormat {
        ChromaFormat::Nv12
    }

    #[inline(always)]
    fn color_space(&self) -> ColorSpaceMetadata {
        ColorSpaceMetadata::Bt709Studio
    }
}

#[cfg(target_os = "windows")]
impl HwCaptureBackend for crate::gpu_win::ZeroCopyDxgiCapturer {
    type Surface = crate::gpu_win::CapturedNv12Frame;

    #[inline(always)]
    fn capture_surface(&mut self, timeout_ms: u32) -> Result<Option<Self::Surface>, String> {
        self.acquire_nv12_frame(timeout_ms)
    }

    #[inline(always)]
    fn backend_name(&self) -> &'static str {
        "win32-d3d11-dxgi-zerocopy"
    }
}

#[cfg(target_os = "windows")]
impl HwVideoEncoder for crate::gpu_win::MfHwEncoder {
    type Surface = crate::gpu_win::CapturedNv12Frame;

    #[inline(always)]
    fn encode_surface(
        &mut self,
        surface: &Self::Surface,
        force_idr: bool,
        out_bitstream: &mut Vec<u8>,
    ) -> Result<bool, String> {
        self.encode_vram_nv12(&surface.texture, force_idr, out_bitstream)
    }

    #[inline(always)]
    fn set_bitrate_bps(&mut self, bitrate_bps: u32) {
        self.set_bitrate_live(bitrate_bps);
    }

    #[inline(always)]
    fn codec(&self) -> VideoCodec {
        crate::gpu_win::MfHwEncoder::codec(self)
    }

    #[inline(always)]
    fn backend_name(&self) -> &'static str {
        "win32-mf-hw-mft"
    }
}

/// Zero-cost wrapper binding a Windows [`crate::gpu_win::MfHwDecoder`] with its configured [`VideoCodec`].
#[cfg(target_os = "windows")]
pub struct WindowsD3d11Decoder {
    inner: crate::gpu_win::MfHwDecoder,
    codec: VideoCodec,
}

#[cfg(target_os = "windows")]
impl WindowsD3d11Decoder {
    #[inline(always)]
    pub fn new(inner: crate::gpu_win::MfHwDecoder, codec: VideoCodec) -> Self {
        Self { inner, codec }
    }

    #[inline(always)]
    pub fn inner(&self) -> &crate::gpu_win::MfHwDecoder {
        &self.inner
    }

    #[inline(always)]
    pub fn inner_mut(&mut self) -> &mut crate::gpu_win::MfHwDecoder {
        &mut self.inner
    }
}

#[cfg(target_os = "windows")]
impl HwVideoDecoder for WindowsD3d11Decoder {
    type Surface = crate::gpu_win::DecodedVramFrame;

    #[inline(always)]
    fn decode_to_surface(&mut self, bitstream: &[u8]) -> Result<Option<Self::Surface>, String> {
        self.inner.decode_to_vram_nv12(bitstream)
    }

    #[inline(always)]
    fn codec(&self) -> VideoCodec {
        self.codec
    }

    #[inline(always)]
    fn backend_name(&self) -> &'static str {
        "win32-mf-hw-mft"
    }
}

#[cfg(target_os = "windows")]
impl WindowsD3d11Pipeline {
    #[inline(always)]
    pub fn probe_capabilities() -> HwPipelineCapabilities {
        let caps = crate::gpu_win::probe_hw_video_capabilities();
        HwPipelineCapabilities {
            backend_name: "win32-d3d11-mf",
            adapter_name: caps.adapter_name,
            h264_hw_enc: caps.h264_hw_enc,
            hevc_hw_enc: caps.hevc_hw_enc,
            av1_hw_enc: caps.av1_hw_enc,
            h264_hw_dec: caps.h264_hw_dec,
            hevc_hw_dec: caps.hevc_hw_dec,
            av1_hw_dec: caps.av1_hw_dec,
            enc_codecs: caps.enc_codecs,
            dec_codecs: caps.dec_codecs,
            supports_gdr_enc: caps.supports_gdr_enc,
            supports_gdr_dec: caps.supports_gdr_dec,
            hdr10_display: caps.hdr10_display,
            zero_copy_capture: caps.h264_hw_enc || caps.hevc_hw_enc,
            native_width: caps.native_width,
            native_height: caps.native_height,
            native_refresh_hz: caps.native_refresh_hz,
        }
    }
}

#[cfg(target_os = "windows")]
impl HwPipelineProvider for WindowsD3d11Pipeline {
    #[inline(always)]
    fn probe_capabilities() -> HwPipelineCapabilities {
        Self::probe_capabilities()
    }
}

/// Compile-time monomorphized native GPU pipeline for the active target OS.
#[cfg(target_os = "windows")]
pub type NativeHwPipeline = WindowsD3d11Pipeline;

/// Compile-time monomorphized native GPU pipeline for Linux (glibc, runtime `dlopen`).
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
pub type NativeHwPipeline = crate::gpu_linux::LinuxHwPipeline;

/// Compile-time monomorphized native GPU pipeline for macOS (ScreenCaptureKit + VideoToolbox).
#[cfg(target_os = "macos")]
pub type NativeHwPipeline = crate::gpu_macos::MacOsHwPipeline;

/// Compile-time fallback pipeline for Linux `musl` static builds and other OS targets.
#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    all(target_os = "linux", not(target_env = "musl"))
)))]
pub type NativeHwPipeline = SoftwareFallbackPipeline;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_hw_pipeline_probe_returns_valid_display_and_h264_baseline() {
        let caps = NativeHwPipeline::probe_capabilities();
        assert!(!caps.backend_name.is_empty());
        assert!(!caps.adapter_name.is_empty());
        assert!(caps.native_width >= 320);
        assert!(caps.native_height >= 240);
        assert!(caps.native_refresh_hz >= 24);
        assert_ne!(caps.enc_codecs & CODEC_BIT_H264_8_420, 0);
        assert_ne!(caps.dec_codecs & CODEC_BIT_H264_8_420, 0);
    }

    #[test]
    fn software_fallback_pipeline_reports_honest_baseline() {
        let caps = SoftwareFallbackPipeline::probe_capabilities();
        assert_eq!(caps.backend_name, "software-fallback");
        assert!(!caps.h264_hw_enc);
        assert!(!caps.hevc_hw_enc);
        assert!(!caps.av1_hw_enc);
        assert!(!caps.hdr10_display);
        assert!(!caps.zero_copy_capture);
        assert_eq!(caps.enc_codecs, CODEC_BIT_H264_8_420);
        assert_eq!(caps.dec_codecs, CODEC_BIT_H264_8_420);
    }

    #[test]
    fn color_space_and_chroma_format_helpers_match_semantics() {
        assert!(!ColorSpaceMetadata::Bt709Studio.is_hdr10());
        assert!(!ColorSpaceMetadata::Bt709Full.is_hdr10());
        assert!(ColorSpaceMetadata::Bt2020Pq10.is_hdr10());

        assert!(!ChromaFormat::Nv12.is_10bit());
        assert!(ChromaFormat::P010.is_10bit());
        assert!(!ChromaFormat::Yuv444.is_10bit());
        assert!(!ChromaFormat::Bgra8.is_10bit());

        let surface = CpuVideoSurface {
            width: 1280,
            height: 720,
            chroma: ChromaFormat::Bgra8,
            color: ColorSpaceMetadata::Bt709Full,
            data: Vec::new(),
        };
        assert_eq!(surface.width(), 1280);
        assert_eq!(surface.height(), 720);
        assert_eq!(surface.chroma_format(), ChromaFormat::Bgra8);
        assert_eq!(surface.color_space(), ColorSpaceMetadata::Bt709Full);
    }
}

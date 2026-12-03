//! Linux first-wave runtime-`dlopen` GPU acceleration & PipeWire / Wayland Portal subsystem.
//!
//! Strictly zero build-time C `.so` linkage (`libva`, `libpipewire`, `libdbus`, `libnvidia-encode`,
//! `libnvcuvid`, `libcuda`, `libvulkan` NEVER appear in ELF `DT_NEEDED`). Gated under
//! `#[cfg(all(target_os = "linux", not(target_env = "musl")))]` so `musl` static builds stay clean.

pub mod dlopen;
pub mod nvenc;
pub mod pipewire;
pub mod vaapi;
pub mod wayland_portal;

use std::sync::OnceLock;

use w2w_proto::{CODEC_BIT_AV1_8_420, CODEC_BIT_H264_8_420, CODEC_BIT_HEVC_8_420};

use crate::gpu::{HwPipelineCapabilities, HwPipelineProvider};

/// Compile-time Linux hardware pipeline implementation combining VA-API, NVENC, Wayland Portal,
/// and PipeWire runtime `dlopen` probes.
pub struct LinuxHwPipeline;

impl LinuxHwPipeline {
    /// Probe Linux hardware video capabilities (cached once per process, with fresh display geometry).
    pub fn probe_capabilities() -> HwPipelineCapabilities {
        probe_linux_hw_capabilities()
    }
}

impl HwPipelineProvider for LinuxHwPipeline {
    #[inline(always)]
    fn probe_capabilities() -> HwPipelineCapabilities {
        probe_linux_hw_capabilities()
    }
}

/// Probe Linux VA-API & NVENC hardware codecs + live XRandR display metrics via runtime `dlopen`.
pub fn probe_linux_hw_capabilities() -> HwPipelineCapabilities {
    static CACHED: OnceLock<HwPipelineCapabilities> = OnceLock::new();
    let mut caps = CACHED
        .get_or_init(probe_linux_hw_capabilities_uncached)
        .clone();
    let (w, h, hz) = crate::platform::detect_local_display_capabilities();
    caps.native_width = w;
    caps.native_height = h;
    caps.native_refresh_hz = hz;
    caps
}

fn probe_linux_hw_capabilities_uncached() -> HwPipelineCapabilities {
    let va = vaapi::probe_vaapi_capabilities();
    let nv = nvenc::probe_nvenc_capabilities();
    let (w, h, hz) = crate::platform::detect_local_display_capabilities();

    let h264_hw_enc = va.h264_enc || nv.h264_enc;
    let hevc_hw_enc = va.hevc_enc || nv.hevc_enc;
    let av1_hw_enc = va.av1_enc || nv.av1_enc;
    let h264_hw_dec = va.h264_dec || nv.h264_dec;
    let hevc_hw_dec = va.hevc_dec || nv.hevc_dec;
    let av1_hw_dec = va.av1_dec;

    let mut enc_codecs = CODEC_BIT_H264_8_420;
    if hevc_hw_enc {
        enc_codecs |= CODEC_BIT_HEVC_8_420;
    }
    if av1_hw_enc {
        enc_codecs |= CODEC_BIT_AV1_8_420;
    }

    let mut dec_codecs = CODEC_BIT_H264_8_420;
    if hevc_hw_dec {
        dec_codecs |= CODEC_BIT_HEVC_8_420;
    }
    if av1_hw_dec {
        dec_codecs |= CODEC_BIT_AV1_8_420;
    }

    let (backend_name, adapter_name) = if nv.available {
        (
            "linux-nvenc-dlopen",
            format!(
                "NVIDIA NVENC {}.{}",
                nv.api_version_major, nv.api_version_minor
            ),
        )
    } else if va.available {
        (
            "linux-vaapi-dlopen",
            format!("{} ({})", va.vendor_string, va.device_path),
        )
    } else {
        ("linux-software-fallback", "Linux Software CPU".into())
    };

    HwPipelineCapabilities {
        backend_name,
        adapter_name,
        h264_hw_enc,
        hevc_hw_enc,
        av1_hw_enc,
        h264_hw_dec,
        hevc_hw_dec,
        av1_hw_dec,
        enc_codecs,
        dec_codecs,
        supports_gdr_enc: false,
        supports_gdr_dec: h264_hw_dec || hevc_hw_dec,
        hdr10_display: false,
        zero_copy_capture: false,
        native_width: w,
        native_height: h,
        native_refresh_hz: hz,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_hw_capability_probe_is_crash_free_in_headless_ci() {
        let caps = probe_linux_hw_capabilities();
        assert!(!caps.backend_name.is_empty());
        assert!(!caps.adapter_name.is_empty());
        assert!(caps.native_width >= 320);
        assert!(caps.native_height >= 240);
        assert!(caps.native_refresh_hz >= 24);
        assert_ne!(caps.enc_codecs & CODEC_BIT_H264_8_420, 0);
        assert_ne!(caps.dec_codecs & CODEC_BIT_H264_8_420, 0);
    }
}

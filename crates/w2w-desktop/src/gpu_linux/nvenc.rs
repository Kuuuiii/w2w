//! Runtime `dlopen` NVIDIA NVENC / NVDEC capability probe (`libnvidia-encode.so.1`, `libnvcuvid.so.1`).
//!
//! Zero build-time CUDA or Video Codec SDK linkage; returns cleanly unavailable when NVIDIA drivers
//! are not present.

use std::ffi::c_uint;
use std::path::Path;

use super::dlopen::DynLib;

type NvEncStatus = c_uint;
const NV_ENC_SUCCESS: NvEncStatus = 0;

type FnNvEncodeApiGetMaxSupportedVersion = unsafe extern "C" fn(version: *mut u32) -> NvEncStatus;

/// Probed NVIDIA NVENC / NVDEC hardware capabilities on Linux.
#[derive(Debug, Clone, Default)]
pub struct NvencCapabilities {
    pub available: bool,
    pub h264_enc: bool,
    pub hevc_enc: bool,
    pub av1_enc: bool,
    pub h264_dec: bool,
    pub hevc_dec: bool,
    pub api_version_major: u32,
    pub api_version_minor: u32,
}

/// Probe NVIDIA NVENC & NVDEC availability via runtime `dlopen`.
pub fn probe_nvenc_capabilities() -> NvencCapabilities {
    // Guard against container/stub libraries when no NVIDIA kernel device exists.
    if !Path::new("/dev/nvidiactl").exists() && !Path::new("/dev/nvidia0").exists() {
        return NvencCapabilities::default();
    }

    let mut caps = NvencCapabilities::default();

    if let Ok(lib_enc) = DynLib::open("libnvidia-encode.so.1") {
        // SAFETY: `NvEncodeAPIGetMaxSupportedVersion` matches `nvEncodeAPI.h` ABI.
        if let Ok(get_ver) = unsafe {
            lib_enc
                .symbol::<FnNvEncodeApiGetMaxSupportedVersion>("NvEncodeAPIGetMaxSupportedVersion")
        } {
            let mut version: u32 = 0;
            // SAFETY: `version` is a valid stack pointer.
            let st = unsafe { get_ver(&mut version) };
            if st == NV_ENC_SUCCESS && version > 0 {
                let major = version >> 4;
                let minor = version & 0x0F;
                caps.available = true;
                caps.api_version_major = major;
                caps.api_version_minor = minor;
                caps.h264_enc = major >= 8;
                caps.hevc_enc = major >= 8;
                // Ada Lovelace / NVENC SDK 12+ supports AV1; keep conservative false unless queried per-GPU.
                caps.av1_enc = false;
            }
        }
    }

    if let Ok(lib_dec) = DynLib::open("libnvcuvid.so.1") {
        // SAFETY: Checking exported symbol presence without invoking it requires no GPU context.
        let has_dec_api = unsafe {
            lib_dec
                .symbol::<*const std::ffi::c_void>("cuvidGetDecoderCaps")
                .is_ok()
        };
        if has_dec_api {
            caps.available = true;
            caps.h264_dec = true;
            caps.hevc_dec = true;
        }
    }

    caps
}

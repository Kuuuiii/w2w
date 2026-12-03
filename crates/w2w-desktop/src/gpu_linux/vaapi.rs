//! Runtime `dlopen` VA-API hardware capability probe (`libva.so.2` + `libva-drm.so.2`).
//!
//! Probes `/dev/dri/renderD128`..`/dev/dri/renderD135` without any build-time `libva` linkage.
//! Gracefully reports unavailable when `.so` files are absent or `/dev/dri` is inaccessible
//! (e.g. headless CI or software-only VMs).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::OpenOptions;
use std::os::unix::io::AsRawFd;

use super::dlopen::DynLib;

type VaDisplay = *mut c_void;
type VaStatus = c_int;
type VaProfile = c_int;
type VaEntrypoint = c_int;

const VA_STATUS_SUCCESS: VaStatus = 0;

// Standard `va/va.h` VAProfile enum values.
const VA_PROFILE_H264_MAIN: VaProfile = 6;
const VA_PROFILE_H264_HIGH: VaProfile = 7;
const VA_PROFILE_H264_CONSTRAINED_BASELINE: VaProfile = 13;
const VA_PROFILE_HEVC_MAIN: VaProfile = 17;
const VA_PROFILE_HEVC_MAIN10: VaProfile = 18;
const VA_PROFILE_AV1_PROFILE0: VaProfile = 32;

// Standard `va/va.h` VAEntrypoint enum values.
const VA_ENTRYPOINT_VLD: VaEntrypoint = 1;
const VA_ENTRYPOINT_ENC_SLICE: VaEntrypoint = 6;
const VA_ENTRYPOINT_ENC_SLICE_LP: VaEntrypoint = 8;

type FnVaGetDisplayDrm = unsafe extern "C" fn(fd: c_int) -> VaDisplay;
type FnVaInitialize =
    unsafe extern "C" fn(dpy: VaDisplay, major: *mut c_int, minor: *mut c_int) -> VaStatus;
type FnVaTerminate = unsafe extern "C" fn(dpy: VaDisplay) -> VaStatus;
type FnVaMaxNumProfiles = unsafe extern "C" fn(dpy: VaDisplay) -> c_int;
type FnVaQueryConfigProfiles = unsafe extern "C" fn(
    dpy: VaDisplay,
    profile_list: *mut VaProfile,
    num_profiles: *mut c_int,
) -> VaStatus;
type FnVaMaxNumEntrypoints = unsafe extern "C" fn(dpy: VaDisplay) -> c_int;
type FnVaQueryConfigEntrypoints = unsafe extern "C" fn(
    dpy: VaDisplay,
    profile: VaProfile,
    entrypoint_list: *mut VaEntrypoint,
    num_entrypoints: *mut c_int,
) -> VaStatus;
type FnVaQueryVendorString = unsafe extern "C" fn(dpy: VaDisplay) -> *const c_char;

/// Probed Linux VA-API hardware acceleration capabilities.
#[derive(Debug, Clone, Default)]
pub struct VaapiCapabilities {
    pub available: bool,
    pub device_path: String,
    pub vendor_string: String,
    pub h264_enc: bool,
    pub h264_dec: bool,
    pub hevc_enc: bool,
    pub hevc_dec: bool,
    pub av1_enc: bool,
    pub av1_dec: bool,
}

struct VaDisplayGuard {
    dpy: VaDisplay,
    terminate: FnVaTerminate,
}

impl Drop for VaDisplayGuard {
    fn drop(&mut self) {
        if !self.dpy.is_null() {
            // SAFETY: `self.dpy` was initialized via `vaInitialize` and `libva` remains loaded
            // for the entire lifetime of `VaDisplayGuard`.
            unsafe {
                let _ = (self.terminate)(self.dpy);
            }
            self.dpy = std::ptr::null_mut();
        }
    }
}

/// Probe Linux VA-API H.264 / HEVC / AV1 encode & decode entrypoints across `/dev/dri/renderD128..=135`.
pub fn probe_vaapi_capabilities() -> VaapiCapabilities {
    let Ok(libva) = DynLib::open("libva.so.2") else {
        return VaapiCapabilities::default();
    };
    let Ok(libva_drm) = DynLib::open("libva-drm.so.2") else {
        return VaapiCapabilities::default();
    };

    // SAFETY: Function pointer signatures strictly match `va/va.h` and `va/va_drm.h` stable ABI.
    let (
        va_get_display_drm,
        va_initialize,
        va_terminate,
        va_max_num_profiles,
        va_query_config_profiles,
        va_max_num_entrypoints,
        va_query_config_entrypoints,
        va_query_vendor_string,
    ) = unsafe {
        let Ok(f0) = libva_drm.symbol::<FnVaGetDisplayDrm>("vaGetDisplayDRM") else {
            return VaapiCapabilities::default();
        };
        let Ok(f1) = libva.symbol::<FnVaInitialize>("vaInitialize") else {
            return VaapiCapabilities::default();
        };
        let Ok(f2) = libva.symbol::<FnVaTerminate>("vaTerminate") else {
            return VaapiCapabilities::default();
        };
        let Ok(f3) = libva.symbol::<FnVaMaxNumProfiles>("vaMaxNumProfiles") else {
            return VaapiCapabilities::default();
        };
        let Ok(f4) = libva.symbol::<FnVaQueryConfigProfiles>("vaQueryConfigProfiles") else {
            return VaapiCapabilities::default();
        };
        let Ok(f5) = libva.symbol::<FnVaMaxNumEntrypoints>("vaMaxNumEntrypoints") else {
            return VaapiCapabilities::default();
        };
        let Ok(f6) = libva.symbol::<FnVaQueryConfigEntrypoints>("vaQueryConfigEntrypoints") else {
            return VaapiCapabilities::default();
        };
        let f7 = libva
            .symbol::<FnVaQueryVendorString>("vaQueryVendorString")
            .ok();
        (f0, f1, f2, f3, f4, f5, f6, f7)
    };

    for idx in 128u32..=135u32 {
        let path = format!("/dev/dri/renderD{idx}");
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };

        // SAFETY: `file.as_raw_fd()` is an open DRM render node fd owned by `file` across the probe.
        let dpy = unsafe { va_get_display_drm(file.as_raw_fd()) };
        if dpy.is_null() {
            continue;
        }

        let mut major: c_int = 0;
        let mut minor: c_int = 0;
        // SAFETY: `dpy` is non-null; `major` and `minor` are valid stack output pointers.
        if unsafe { va_initialize(dpy, &mut major, &mut minor) } != VA_STATUS_SUCCESS {
            continue;
        }
        let _guard = VaDisplayGuard {
            dpy,
            terminate: va_terminate,
        };

        let vendor_string = va_query_vendor_string
            .and_then(|f| {
                // SAFETY: `dpy` is initialized; `vaQueryVendorString` returns static C string or NULL.
                let ptr = unsafe { f(dpy) };
                if ptr.is_null() {
                    None
                } else {
                    // SAFETY: Non-null NUL-terminated vendor string owned by libva display.
                    Some(
                        unsafe { CStr::from_ptr(ptr) }
                            .to_string_lossy()
                            .into_owned(),
                    )
                }
            })
            .unwrap_or_else(|| format!("VA-API {major}.{minor}"));

        // SAFETY: `dpy` is an initialized VA-API display.
        let max_profiles = unsafe { va_max_num_profiles(dpy) };
        let max_entrypoints = unsafe { va_max_num_entrypoints(dpy) };
        if max_profiles <= 0 || max_entrypoints <= 0 {
            continue;
        }

        let mut profiles = vec![0 as VaProfile; (max_profiles as usize).min(256)];
        let mut num_profiles: c_int = 0;
        // SAFETY: `profiles` buffer has `profiles.len()` slots >= queried cap.
        let st = unsafe { va_query_config_profiles(dpy, profiles.as_mut_ptr(), &mut num_profiles) };
        if st != VA_STATUS_SUCCESS || num_profiles <= 0 {
            continue;
        }
        let profile_count = (num_profiles as usize).min(profiles.len());

        let mut caps = VaapiCapabilities {
            available: true,
            device_path: path,
            vendor_string,
            ..VaapiCapabilities::default()
        };

        let mut entrypoints = vec![0 as VaEntrypoint; (max_entrypoints as usize).min(64)];
        for &profile in &profiles[..profile_count] {
            let mut num_ep: c_int = 0;
            // SAFETY: `dpy` is valid and `entrypoints` is sized to `max_entrypoints`.
            if unsafe {
                va_query_config_entrypoints(dpy, profile, entrypoints.as_mut_ptr(), &mut num_ep)
            } != VA_STATUS_SUCCESS
                || num_ep <= 0
            {
                continue;
            }
            let ep_slice = &entrypoints[..(num_ep as usize).min(entrypoints.len())];
            let has_enc = ep_slice
                .iter()
                .any(|&e| e == VA_ENTRYPOINT_ENC_SLICE || e == VA_ENTRYPOINT_ENC_SLICE_LP);
            let has_dec = ep_slice.contains(&VA_ENTRYPOINT_VLD);

            match profile {
                VA_PROFILE_H264_MAIN
                | VA_PROFILE_H264_HIGH
                | VA_PROFILE_H264_CONSTRAINED_BASELINE => {
                    caps.h264_enc |= has_enc;
                    caps.h264_dec |= has_dec;
                }
                VA_PROFILE_HEVC_MAIN | VA_PROFILE_HEVC_MAIN10 => {
                    caps.hevc_enc |= has_enc;
                    caps.hevc_dec |= has_dec;
                }
                VA_PROFILE_AV1_PROFILE0 => {
                    caps.av1_enc |= has_enc;
                    caps.av1_dec |= has_dec;
                }
                _ => {}
            }
        }

        if caps.h264_enc || caps.h264_dec || caps.hevc_enc || caps.hevc_dec {
            return caps;
        }
    }

    VaapiCapabilities::default()
}

//! Typed Media Foundation COM wrappers, RAII buffer locks (`LockedMediaBuffer`,
//! `Locked2dBuffer`), `MfGuard`, and shared MFT / sample helpers.

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::{null, null_mut};

use super::d3d11::{D3d11Device, D3d11Texture2D, IID_ID3D11TEXTURE2D};
use super::loaders::{load_mfplat, load_ole32};
use super::unknown::{CoInitGuard, Guid, HResult, PropVariant, Unknown, S_OK};

// Media Foundation error codes
pub const MF_E_NOTACCEPTING: HResult = 0xC00D_36B5u32 as i32;
pub const MF_E_NO_EVENTS_AVAILABLE: HResult = 0xC00D_3E80u32 as i32;
pub const MF_E_TRANSFORM_STREAM_CHANGE: HResult = 0xC00D_6D61u32 as i32;
pub const MF_E_TRANSFORM_NEED_MORE_INPUT: HResult = 0xC00D_6D72u32 as i32;

// Media Foundation constants
pub const MF_VERSION: u32 = (0x0002 << 16) | 0x0070;
pub const MFSTARTUP_LITE: u32 = 0x1;

pub const MFT_ENUM_FLAG_SYNCMFT: u32 = 0x0000_0001;
pub const MFT_ENUM_FLAG_ASYNCMFT: u32 = 0x0000_0002;
pub const MFT_ENUM_FLAG_HARDWARE: u32 = 0x0000_0004;
pub const MFT_ENUM_FLAG_SORTANDFILTER: u32 = 0x0000_0040;

pub const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0x0;
pub const MFT_MESSAGE_SET_D3D_MANAGER: u32 = 0x2;
pub const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
pub const MFT_MESSAGE_NOTIFY_END_OF_STREAM: u32 = 0x1000_0002;
pub const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;

pub const ME_TRANSFORM_NEED_INPUT: u32 = 601;
pub const ME_TRANSFORM_HAVE_OUTPUT: u32 = 602;

pub const MF_EVENT_FLAG_NO_WAIT: u32 = 0x0000_0001;

pub const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x0000_0100;
pub const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES: u32 = 0x0000_0200;

pub const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

// Media Foundation IIDs
pub const IID_IMFTRANSFORM: Guid = Guid::new(
    0xbf94_c121,
    0x5b05,
    0x4e6f,
    [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d],
);
pub const IID_IMFMEDIAEVENTGENERATOR: Guid = Guid::new(
    0x2cd0_bd52,
    0xbcd5,
    0x4b89,
    [0xb6, 0x2c, 0xea, 0xdc, 0x0c, 0x03, 0x1e, 0x7d],
);
pub const IID_ICODECAPI: Guid = Guid::new(
    0x901d_b4c7,
    0x31ce,
    0x41a2,
    [0x85, 0xdc, 0x8f, 0xa0, 0xbf, 0x41, 0xb8, 0xda],
);
pub const IID_IMFDXGIBUFFER: Guid = Guid::new(
    0xe717_4cfa,
    0x1c9e,
    0x48b1,
    [0x88, 0x66, 0x62, 0x62, 0x26, 0xbf, 0xc2, 0x58],
);
pub const IID_IMF2DBUFFER: Guid = Guid::new(
    0x7dc9_d5f9,
    0x9ed9,
    0x44ec,
    [0x9b, 0xbf, 0x06, 0x00, 0xbb, 0x58, 0x9f, 0xbb],
);

// MFT categories & video media subtypes
pub const MFT_CATEGORY_VIDEO_ENCODER: Guid = Guid::new(
    0xf79e_ac7d,
    0xe545,
    0x4387,
    [0xbd, 0xee, 0xd6, 0x47, 0xd7, 0xbd, 0xe4, 0x2a],
);
pub const MFT_CATEGORY_VIDEO_DECODER: Guid = Guid::new(
    0xd6c0_2d4b,
    0x6833,
    0x45b4,
    [0x97, 0x1a, 0x05, 0xa4, 0xb0, 0x4b, 0xab, 0x91],
);

pub const MF_MEDIA_TYPE_VIDEO: Guid = Guid::new(
    0x7364_6976,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
);
pub const MF_VIDEO_FORMAT_H264: Guid = Guid::from_fcc(*b"H264");
pub const MF_VIDEO_FORMAT_HEVC: Guid = Guid::from_fcc(*b"HEVC");
pub const MF_VIDEO_FORMAT_NV12: Guid = Guid::from_fcc(*b"NV12");

// MF attribute GUIDs
pub const MF_MT_MAJOR_TYPE: Guid = Guid::new(
    0x48eb_a18e,
    0xf8c9,
    0x4687,
    [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f],
);
pub const MF_MT_SUBTYPE: Guid = Guid::new(
    0xf7e3_4c9a,
    0x42e8,
    0x4714,
    [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5],
);
pub const MF_MT_AVG_BITRATE: Guid = Guid::new(
    0x2033_2624,
    0xfb0d,
    0x4d9e,
    [0xbd, 0x0d, 0xcb, 0xf6, 0x78, 0x6c, 0x10, 0x2e],
);
pub const MF_MT_INTERLACE_MODE: Guid = Guid::new(
    0xe272_4bb8,
    0xe676,
    0x4806,
    [0xb4, 0xb2, 0xa8, 0xd6, 0xef, 0xb4, 0x4c, 0xcd],
);
pub const MF_MT_FRAME_SIZE: Guid = Guid::new(
    0x1652_c33d,
    0xd6b2,
    0x4012,
    [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d],
);
pub const MF_MT_FRAME_RATE: Guid = Guid::new(
    0xc459_a2e8,
    0x3d2c,
    0x4e44,
    [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0],
);
pub const MF_MT_PIXEL_ASPECT_RATIO: Guid = Guid::new(
    0xc637_6a1e,
    0x8d0a,
    0x4027,
    [0xbe, 0x45, 0x6d, 0x9a, 0x0a, 0xd3, 0x9b, 0xb6],
);
pub const MF_MT_GEOMETRIC_APERTURE: Guid = Guid::new(
    0x6675_8743,
    0x7e5f,
    0x400d,
    [0x98, 0x0a, 0xaa, 0x85, 0x96, 0xc8, 0x56, 0x96],
);
pub const MF_MT_MINIMUM_DISPLAY_APERTURE: Guid = Guid::new(
    0xd738_8766,
    0x18fe,
    0x48c6,
    [0xa1, 0x77, 0xee, 0x89, 0x48, 0x67, 0xc8, 0xc4],
);

pub const MF_TRANSFORM_ASYNC: Guid = Guid::new(
    0xf81a_699a,
    0x649a,
    0x497d,
    [0x8c, 0x73, 0x29, 0xf8, 0xfe, 0xd6, 0xad, 0x7a],
);
pub const MF_TRANSFORM_ASYNC_UNLOCK: Guid = Guid::new(
    0xe566_6d6b,
    0x3422,
    0x4eb6,
    [0xa4, 0x21, 0xda, 0x7d, 0xb1, 0xf8, 0xe2, 0x07],
);
pub const MFT_FRIENDLY_NAME_ATTRIBUTE: Guid = Guid::new(
    0x314f_fbae,
    0x5b41,
    0x4c95,
    [0x9c, 0x19, 0x4e, 0x7d, 0x58, 0x6f, 0xac, 0xe3],
);
pub const MF_LOW_LATENCY: Guid = Guid::new(
    0x9c27_891a,
    0xed7a,
    0x40e1,
    [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee],
);
pub const MF_SAMPLE_EXTENSION_CLEAN_POINT: Guid = Guid::new(
    0x9cdf_01d8,
    0xa0f0,
    0x43ba,
    [0xb0, 0x77, 0xea, 0xa0, 0x6c, 0xbd, 0x72, 0x8a],
);

// ICodecAPI parameter GUIDs
pub const CODECAPI_AV_LOW_LATENCY_MODE: Guid = Guid::new(
    0x9c27_891a,
    0xed7a,
    0x40e1,
    [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee],
);
pub const CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT: Guid = Guid::new(
    0x8d39_0aac,
    0xdc5c,
    0x4200,
    [0xb5, 0x7f, 0x81, 0x4d, 0x04, 0xba, 0xba, 0xb2],
);
pub const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: Guid = Guid::new(
    0x1c06_08e9,
    0x370c,
    0x4710,
    [0x8a, 0x58, 0xcb, 0x61, 0x81, 0xc4, 0x24, 0x23],
);
pub const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: Guid = Guid::new(
    0xf722_2374,
    0x2144,
    0x4815,
    [0xb5, 0x50, 0xa3, 0x7f, 0x8e, 0x12, 0xee, 0x52],
);
pub const CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE: Guid = Guid::new(
    0x9651_eae4,
    0x39b9,
    0x4ebf,
    [0x85, 0xef, 0xd7, 0xf4, 0x44, 0xec, 0x74, 0x65],
);
pub const CODECAPI_AV_ENC_COMMON_BUFFER_SIZE: Guid = Guid::new(
    0x0db9_6574,
    0xb6a4,
    0x4c8b,
    [0x81, 0x06, 0x37, 0x73, 0xde, 0x03, 0x10, 0xcd],
);
pub const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: Guid = Guid::new(
    0x398c_1b98,
    0x8353,
    0x475a,
    [0x9e, 0xf2, 0x8f, 0x26, 0x5d, 0x26, 0x03, 0x45],
);
pub const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: Guid = Guid::new(
    0x9833_2df8,
    0x03cd,
    0x476b,
    [0x89, 0xfa, 0x3f, 0x9e, 0x44, 0x2d, 0xec, 0x9f],
);
pub const CODECAPI_AV_ENC_MPV_GOP_SIZE: Guid = Guid::new(
    0x95f3_1b26,
    0x95a4,
    0x41aa,
    [0x93, 0x03, 0x24, 0x6a, 0x7f, 0xc6, 0xee, 0xf1],
);

// =============================================================================
// C-ABI Layout Structs
// =============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MftRegisterTypeInfo {
    pub guid_major_type: Guid,
    pub guid_subtype: Guid,
}

// C-ABI layout matching MFT_OUTPUT_STREAM_INFO (`cb_alignment` populated by GetOutputStreamInfo).
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MftOutputStreamInfo {
    pub dw_flags: u32,
    pub cb_size: u32,
    pub cb_alignment: u32,
}

// C-ABI layout matching MFT_OUTPUT_DATA_BUFFER (populated by IMFTransform::ProcessOutput).
#[allow(dead_code)]
#[repr(C)]
pub struct MftOutputDataBuffer {
    pub dw_stream_id: u32,
    pub p_sample: *mut c_void,
    pub dw_status: u32,
    pub p_events: *mut c_void,
}

impl Default for MftOutputDataBuffer {
    fn default() -> Self {
        Self {
            dw_stream_id: 0,
            p_sample: null_mut(),
            dw_status: 0,
            p_events: null_mut(),
        }
    }
}

#[inline]
pub const fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

#[inline]
pub const fn unpack_u64(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

// =============================================================================
// MF Startup RAII Guard
// =============================================================================

/// RAII guard for `MFStartup(MF_VERSION, MFSTARTUP_LITE)` / `MFShutdown`.
pub struct MfGuard {
    _co: CoInitGuard,
}

impl MfGuard {
    pub fn startup() -> Result<Self, String> {
        let co = CoInitGuard::init_multithreaded()?;
        let mf = load_mfplat()?;
        // SAFETY: `MFStartup` initializes Media Foundation reference count for this process.
        let hr = unsafe { (mf.mf_startup)(MF_VERSION, MFSTARTUP_LITE) };
        if hr < S_OK {
            return Err(format!("MFStartup failed: 0x{:08X}", hr as u32));
        }
        Ok(Self { _co: co })
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        if let Ok(mf) = load_mfplat() {
            // SAFETY: Matches the prior successful `MFStartup`.
            unsafe {
                let _ = (mf.mf_shutdown)();
            }
        }
    }
}

// =============================================================================
// Typed Media Foundation COM Wrappers
// =============================================================================

pub struct MfAttributes(Unknown);
pub struct MfActivate(Unknown);
pub struct MfTransform(Unknown);
#[derive(Clone)]
pub struct MfEventGenerator(Unknown);
pub struct CodecApi(Unknown);
pub struct MfDxgiDeviceManager(Unknown);
pub struct MfSample(Unknown);
pub struct MfMediaBuffer(Unknown);
pub struct MfDxgiBuffer(Unknown);
pub struct Mf2dBuffer(Unknown);

impl MfAttributes {
    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    pub fn get_uint32(&self, key: &Guid) -> Result<u32, HResult> {
        // SAFETY: `IMFAttributes::GetUINT32` is at vtable slot 7.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult,
            >(self.0.vtbl_slot(7));
            let mut val: u32 = 0;
            let hr = f(self.0.as_ptr(), key, &mut val);
            if hr >= S_OK {
                Ok(val)
            } else {
                Err(hr)
            }
        }
    }

    pub fn get_uint64(&self, key: &Guid) -> Result<u64, HResult> {
        // SAFETY: `IMFAttributes::GetUINT64` is at vtable slot 8.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> HResult,
            >(self.0.vtbl_slot(8));
            let mut val: u64 = 0;
            let hr = f(self.0.as_ptr(), key, &mut val);
            if hr >= S_OK {
                Ok(val)
            } else {
                Err(hr)
            }
        }
    }

    pub fn get_guid(&self, key: &Guid) -> Result<Guid, HResult> {
        // SAFETY: `IMFAttributes::GetGUID` is at vtable slot 10.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut Guid) -> HResult,
            >(self.0.vtbl_slot(10));
            let mut val = Guid::default();
            let hr = f(self.0.as_ptr(), key, &mut val);
            if hr >= S_OK {
                Ok(val)
            } else {
                Err(hr)
            }
        }
    }

    pub fn get_blob(&self, key: &Guid, dst: &mut [u8]) -> Result<usize, HResult> {
        // SAFETY: `IMFAttributes::GetBlob` is at vtable slot 15.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const Guid,
                    *mut u8,
                    u32,
                    *mut u32,
                ) -> HResult,
            >(self.0.vtbl_slot(15));
            let mut blob_size: u32 = 0;
            let hr = f(
                self.0.as_ptr(),
                key,
                dst.as_mut_ptr(),
                dst.len() as u32,
                &mut blob_size,
            );
            if hr >= S_OK {
                Ok(blob_size as usize)
            } else {
                Err(hr)
            }
        }
    }

    pub fn get_string(&self, key: &Guid) -> Option<String> {
        // SAFETY: `IMFAttributes::GetStringLength` (slot 11) and `GetString` (slot 12).
        unsafe {
            let get_len = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult,
            >(self.0.vtbl_slot(11));
            let mut len: u32 = 0;
            if get_len(self.0.as_ptr(), key, &mut len) < S_OK || len == 0 {
                return None;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let get_str = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const Guid,
                    *mut u16,
                    u32,
                    *mut u32,
                ) -> HResult,
            >(self.0.vtbl_slot(12));
            let mut written: u32 = 0;
            if get_str(
                self.0.as_ptr(),
                key,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut written,
            ) < S_OK
            {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..end]))
        }
    }

    pub fn set_uint32(&self, key: &Guid, value: u32) -> Result<(), HResult> {
        // SAFETY: `IMFAttributes::SetUINT32` is at vtable slot 21.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> HResult,
            >(self.0.vtbl_slot(21));
            let hr = f(self.0.as_ptr(), key, value);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }

    pub fn set_uint64(&self, key: &Guid, value: u64) -> Result<(), HResult> {
        // SAFETY: `IMFAttributes::SetUINT64` is at vtable slot 22.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> HResult,
            >(self.0.vtbl_slot(22));
            let hr = f(self.0.as_ptr(), key, value);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }

    pub fn set_guid(&self, key: &Guid, value: &Guid) -> Result<(), HResult> {
        // SAFETY: `IMFAttributes::SetGUID` is at vtable slot 24.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> HResult,
            >(self.0.vtbl_slot(24));
            let hr = f(self.0.as_ptr(), key, value);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }
}

impl MfActivate {
    /// Read the friendly name attribute (`MFT_FRIENDLY_NAME_ATTRIBUTE`) from this `IMFActivate`.
    /// `IMFActivate` inherits from `IMFAttributes`.
    pub fn friendly_name(&self) -> String {
        let attrs = MfAttributes(self.0.clone());
        attrs
            .get_string(&MFT_FRIENDLY_NAME_ATTRIBUTE)
            .unwrap_or_else(|| "Unknown MFT".to_string())
    }

    /// `IMFActivate::ActivateObject(IID_IMFTransform)` (slot 33).
    pub fn activate_transform(&self) -> Result<MfTransform, String> {
        // SAFETY: `IMFActivate::ActivateObject` is at vtable slot 33.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(33));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), &IID_IMFTRANSFORM, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "IMFActivate::ActivateObject failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(MfTransform)
                .ok_or_else(|| "ActivateObject returned null IMFTransform".into())
        }
    }

    /// `IMFActivate::ShutdownObject` (slot 34).
    pub fn shutdown(&self) {
        // SAFETY: `IMFActivate::ShutdownObject` is at vtable slot 34.
        unsafe {
            let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> HResult>(
                self.0.vtbl_slot(34),
            );
            let _ = f(self.0.as_ptr());
        }
    }
}

impl CodecApi {
    /// `ICodecAPI::SetValue` (slot 9).
    pub fn set_value(&self, key: &Guid, mut val: PropVariant) -> Result<(), HResult> {
        // SAFETY: `ICodecAPI::SetValue` is at vtable slot 9.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut PropVariant) -> HResult,
            >(self.0.vtbl_slot(9));
            let hr = f(self.0.as_ptr(), key, &mut val);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }
}

impl MfDxgiDeviceManager {
    /// Create an `IMFDXGIDeviceManager` bound to `device` via `ResetDevice` (slot 7).
    pub fn create(device: &D3d11Device) -> Result<(Self, u32), String> {
        let mf = load_mfplat()?;
        let mut reset_token: u32 = 0;
        let mut mgr_raw: *mut c_void = null_mut();
        // SAFETY: `MFCreateDXGIDeviceManager` initializes `reset_token` and `mgr_raw`.
        let hr = unsafe { (mf.mf_create_dxgi_device_manager)(&mut reset_token, &mut mgr_raw) };
        if hr < S_OK {
            return Err(format!(
                "MFCreateDXGIDeviceManager failed: 0x{:08X}",
                hr as u32
            ));
        }
        let mgr = Unknown::from_raw(mgr_raw).ok_or("MFCreateDXGIDeviceManager returned null")?;
        // SAFETY: `IMFDXGIDeviceManager::ResetDevice` is at vtable slot 7.
        let hr2 = unsafe {
            let reset = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HResult,
            >(mgr.vtbl_slot(7));
            reset(mgr.as_ptr(), device.as_ptr(), reset_token)
        };
        if hr2 < S_OK {
            return Err(format!(
                "IMFDXGIDeviceManager::ResetDevice failed: 0x{:08X}",
                hr2 as u32
            ));
        }
        Ok((Self(mgr), reset_token))
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl MfTransform {
    pub fn query_codec_api(&self) -> Option<CodecApi> {
        self.0.query_interface(&IID_ICODECAPI).ok().map(CodecApi)
    }

    pub fn query_event_generator(&self) -> Result<MfEventGenerator, HResult> {
        self.0
            .query_interface(&IID_IMFMEDIAEVENTGENERATOR)
            .map(MfEventGenerator)
    }

    /// `IMFTransform::GetAttributes` (slot 8).
    pub fn get_attributes(&self) -> Result<MfAttributes, HResult> {
        // SAFETY: `IMFTransform::GetAttributes` is at vtable slot 8.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(8));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), &mut raw);
            if hr >= S_OK {
                Unknown::from_raw(raw).map(MfAttributes).ok_or(hr)
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::GetOutputStreamInfo` (slot 7).
    pub fn get_output_stream_info(&self, stream_id: u32) -> Result<MftOutputStreamInfo, HResult> {
        // SAFETY: `IMFTransform::GetOutputStreamInfo` is at vtable slot 7.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut MftOutputStreamInfo) -> HResult,
            >(self.0.vtbl_slot(7));
            let mut info = MftOutputStreamInfo::default();
            let hr = f(self.0.as_ptr(), stream_id, &mut info);
            if hr >= S_OK {
                Ok(info)
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::GetInputAvailableType` (slot 13).
    pub fn get_input_available_type(
        &self,
        stream_id: u32,
        type_index: u32,
    ) -> Result<MfAttributes, HResult> {
        // SAFETY: `IMFTransform::GetInputAvailableType` is at vtable slot 13.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(13));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), stream_id, type_index, &mut raw);
            if hr >= S_OK {
                Unknown::from_raw(raw).map(MfAttributes).ok_or(hr)
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::GetOutputAvailableType` (slot 14).
    pub fn get_output_available_type(
        &self,
        stream_id: u32,
        type_index: u32,
    ) -> Result<MfAttributes, HResult> {
        // SAFETY: `IMFTransform::GetOutputAvailableType` is at vtable slot 14.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(14));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), stream_id, type_index, &mut raw);
            if hr >= S_OK {
                Unknown::from_raw(raw).map(MfAttributes).ok_or(hr)
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::SetInputType` (slot 15).
    pub fn set_input_type(&self, stream_id: u32, media_type: &MfAttributes) -> Result<(), HResult> {
        // SAFETY: `IMFTransform::SetInputType` is at vtable slot 15.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
            >(self.0.vtbl_slot(15));
            let hr = f(self.0.as_ptr(), stream_id, media_type.as_ptr(), 0);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::SetOutputType` (slot 16).
    pub fn set_output_type(
        &self,
        stream_id: u32,
        media_type: &MfAttributes,
    ) -> Result<(), HResult> {
        // SAFETY: `IMFTransform::SetOutputType` is at vtable slot 16.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
            >(self.0.vtbl_slot(16));
            let hr = f(self.0.as_ptr(), stream_id, media_type.as_ptr(), 0);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::ProcessMessage` (slot 23).
    pub fn process_message(&self, message: u32, param: usize) -> Result<(), HResult> {
        // SAFETY: `IMFTransform::ProcessMessage` is at vtable slot 23.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, usize) -> HResult,
            >(self.0.vtbl_slot(23));
            let hr = f(self.0.as_ptr(), message, param);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::ProcessInput` (slot 24).
    pub fn process_input(&self, stream_id: u32, sample: &MfSample) -> Result<(), HResult> {
        // SAFETY: `IMFTransform::ProcessInput` is at vtable slot 24.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
            >(self.0.vtbl_slot(24));
            let hr = f(self.0.as_ptr(), stream_id, sample.as_ptr(), 0);
            if hr >= S_OK {
                Ok(())
            } else {
                Err(hr)
            }
        }
    }

    /// `IMFTransform::ProcessOutput` (slot 25).
    /// Always releases any returned `p_events` collection automatically.
    pub fn process_output(
        &self,
        caller_sample: Option<MfSample>,
    ) -> Result<Option<MfSample>, HResult> {
        let mut out_buf = MftOutputDataBuffer::default();
        let caller_provided = caller_sample.is_some();
        if let Some(ref s) = caller_sample {
            out_buf.p_sample = s.as_ptr();
        }
        let mut status: u32 = 0;
        // SAFETY: `IMFTransform::ProcessOutput` is at vtable slot 25.
        let hr = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    u32,
                    *mut MftOutputDataBuffer,
                    *mut u32,
                ) -> HResult,
            >(self.0.vtbl_slot(25));
            f(self.0.as_ptr(), 0, 1, &mut out_buf, &mut status)
        };
        if !out_buf.p_events.is_null() {
            let _drop_events = Unknown::from_raw(out_buf.p_events);
        }
        if hr < S_OK {
            return Err(hr);
        }
        if caller_provided {
            Ok(caller_sample)
        } else {
            Ok(Unknown::from_raw(out_buf.p_sample).map(MfSample))
        }
    }
}

impl MfEventGenerator {
    /// `IMFMediaEventGenerator::GetEvent` (slot 3) + `IMFMediaEvent::GetType` (slot 33).
    pub fn get_event_type(&self, flags: u32) -> Result<u32, HResult> {
        // SAFETY: `IMFMediaEventGenerator::GetEvent` is at vtable slot 3.
        let event = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(3));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), flags, &mut raw);
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).ok_or(hr)?
        };
        // SAFETY: `IMFMediaEvent::GetType` is at vtable slot 33.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
            >(event.vtbl_slot(33));
            let mut ev_type: u32 = 0;
            let hr = f(event.as_ptr(), &mut ev_type);
            if hr < S_OK {
                return Err(hr);
            }
            Ok(ev_type)
        }
    }
}

/// RAII lock guard on `IMFMediaBuffer`; calls `Unlock` (slot 4) on drop.
pub struct LockedMediaBuffer<'a> {
    buffer: &'a MfMediaBuffer,
    ptr: *mut u8,
    max_len: usize,
    cur_len: usize,
}

impl<'a> LockedMediaBuffer<'a> {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        if self.ptr.is_null() || self.cur_len == 0 {
            &[]
        } else {
            // SAFETY: `ptr` is locked and valid for at least `cur_len <= max_len` bytes until drop.
            unsafe { std::slice::from_raw_parts(self.ptr, self.cur_len.min(self.max_len)) }
        }
    }

    #[inline]
    pub fn as_slice_at_least(&self, min_len: usize) -> &[u8] {
        let len = self.cur_len.max(min_len).min(self.max_len);
        if self.ptr.is_null() || len == 0 {
            &[]
        } else {
            // SAFETY: `ptr` is locked and valid for `len <= max_len` bytes until drop.
            unsafe { std::slice::from_raw_parts(self.ptr, len) }
        }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.ptr.is_null() || self.max_len == 0 {
            &mut []
        } else {
            // SAFETY: `ptr` is exclusively locked for `max_len` bytes until drop.
            unsafe { std::slice::from_raw_parts_mut(self.ptr, self.max_len) }
        }
    }
}

impl Drop for LockedMediaBuffer<'_> {
    fn drop(&mut self) {
        // SAFETY: `IMFMediaBuffer::Unlock` is at vtable slot 4; matches prior `Lock`.
        unsafe {
            let unlock = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void) -> HResult,
            >(self.buffer.0.vtbl_slot(4));
            let _ = unlock(self.buffer.0.as_ptr());
        }
    }
}

/// RAII lock guard on `IMF2DBuffer`; calls `Unlock2D` (slot 4) on drop.
pub struct Locked2dBuffer<'a> {
    buffer: &'a Mf2dBuffer,
    scan0: *mut u8,
    pitch: i32,
}

impl<'a> Locked2dBuffer<'a> {
    #[inline]
    pub fn pitch(&self) -> i32 {
        self.pitch
    }

    /// Borrow `byte_len` bytes starting at `scan0`.
    ///
    /// # Safety
    /// Caller must ensure `byte_len` is within the locked 2D surface dimensions (`pitch * rows`).
    #[inline]
    pub unsafe fn as_slice(&self, byte_len: usize) -> &[u8] {
        // SAFETY: `scan0` is non-null (verified on `Lock2D`) and valid until `Unlock2D` on drop.
        std::slice::from_raw_parts(self.scan0, byte_len)
    }
}

impl Drop for Locked2dBuffer<'_> {
    fn drop(&mut self) {
        // SAFETY: `IMF2DBuffer::Unlock2D` is at vtable slot 4; matches prior `Lock2D`.
        unsafe {
            let unlock2d = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void) -> HResult,
            >(self.buffer.0.vtbl_slot(4));
            let _ = unlock2d(self.buffer.0.as_ptr());
        }
    }
}

impl MfMediaBuffer {
    /// `IMFMediaBuffer::Lock` (slot 3), returning an RAII unlock guard.
    pub fn lock(&self) -> Result<LockedMediaBuffer<'_>, HResult> {
        let mut ptr: *mut u8 = null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        // SAFETY: `IMFMediaBuffer::Lock` is at vtable slot 3.
        let hr = unsafe {
            let lock_fn = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> HResult,
            >(self.0.vtbl_slot(3));
            lock_fn(self.0.as_ptr(), &mut ptr, &mut max_len, &mut cur_len)
        };
        if hr < S_OK || ptr.is_null() {
            return Err(hr);
        }
        Ok(LockedMediaBuffer {
            buffer: self,
            ptr,
            max_len: max_len as usize,
            cur_len: cur_len as usize,
        })
    }

    /// `IMFMediaBuffer::SetCurrentLength` (slot 6).
    pub fn set_current_length(&self, len: u32) -> Result<(), HResult> {
        // SAFETY: `IMFMediaBuffer::SetCurrentLength` is at vtable slot 6.
        let hr = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32) -> HResult,
            >(self.0.vtbl_slot(6));
            f(self.0.as_ptr(), len)
        };
        if hr >= S_OK {
            Ok(())
        } else {
            Err(hr)
        }
    }

    pub fn query_dxgi_buffer(&self) -> Option<MfDxgiBuffer> {
        self.0
            .query_interface(&IID_IMFDXGIBUFFER)
            .ok()
            .map(MfDxgiBuffer)
    }

    pub fn query_2d_buffer(&self) -> Option<Mf2dBuffer> {
        self.0
            .query_interface(&IID_IMF2DBUFFER)
            .ok()
            .map(Mf2dBuffer)
    }
}

impl MfDxgiBuffer {
    /// `IMFDXGIBuffer::GetResource` (slot 3) + `GetSubresourceIndex` (slot 4).
    pub fn get_texture2d(&self) -> Result<(D3d11Texture2D, u32), String> {
        // SAFETY: `IMFDXGIBuffer::GetResource` (slot 3) and `GetSubresourceIndex` (slot 4).
        unsafe {
            let get_res = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(3));
            let mut raw: *mut c_void = null_mut();
            let hr = get_res(self.0.as_ptr(), &IID_ID3D11TEXTURE2D, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "IMFDXGIBuffer::GetResource failed: 0x{:08X}",
                    hr as u32
                ));
            }
            let tex = Unknown::from_raw(raw)
                .map(D3d11Texture2D::from_unknown)
                .ok_or("IMFDXGIBuffer::GetResource returned null")?;

            let get_idx = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
            >(self.0.vtbl_slot(4));
            let mut sub_idx: u32 = 0;
            let _ = get_idx(self.0.as_ptr(), &mut sub_idx);
            Ok((tex, sub_idx))
        }
    }
}

impl Mf2dBuffer {
    /// `IMF2DBuffer::Lock2D` (slot 3), returning an RAII unlock guard.
    pub fn lock_2d(&self) -> Result<Locked2dBuffer<'_>, HResult> {
        let mut scan0: *mut u8 = null_mut();
        let mut pitch: i32 = 0;
        // SAFETY: `IMF2DBuffer::Lock2D` is at vtable slot 3.
        let hr = unsafe {
            let lock2d = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut i32) -> HResult,
            >(self.0.vtbl_slot(3));
            lock2d(self.0.as_ptr(), &mut scan0, &mut pitch)
        };
        if hr < S_OK || scan0.is_null() {
            return Err(hr);
        }
        Ok(Locked2dBuffer {
            buffer: self,
            scan0,
            pitch,
        })
    }
}

impl MfSample {
    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// Read `MFSampleExtension_CleanPoint` attribute (`IMFSample` inherits `IMFAttributes`).
    pub fn is_clean_point(&self) -> bool {
        let attrs = MfAttributes(self.0.clone());
        attrs
            .get_uint32(&MF_SAMPLE_EXTENSION_CLEAN_POINT)
            .unwrap_or(0)
            != 0
    }

    fn add_buffer(&self, buf: &MfMediaBuffer) -> Result<(), String> {
        // SAFETY: `IMFSample::AddBuffer` is at vtable slot 42.
        let hr = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
            >(self.0.vtbl_slot(42));
            f(self.0.as_ptr(), buf.0.as_ptr())
        };
        if hr < S_OK {
            return Err(format!("IMFSample::AddBuffer failed: 0x{:08X}", hr as u32));
        }
        Ok(())
    }

    fn set_timing(&self, sample_time_100ns: i64, sample_dur_100ns: i64) {
        // SAFETY: `IMFSample::SetSampleTime` (slot 36) and `SetSampleDuration` (slot 38).
        unsafe {
            let set_time = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, i64) -> HResult,
            >(self.0.vtbl_slot(36));
            let _ = set_time(self.0.as_ptr(), sample_time_100ns);
            let set_dur = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, i64) -> HResult,
            >(self.0.vtbl_slot(38));
            let _ = set_dur(self.0.as_ptr(), sample_dur_100ns);
        }
    }

    /// `IMFSample::GetBufferByIndex` (slot 40).
    pub fn get_buffer_by_index(&self, idx: u32) -> Result<MfMediaBuffer, String> {
        // SAFETY: `IMFSample::GetBufferByIndex` is at vtable slot 40.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(40));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), idx, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "IMFSample::GetBufferByIndex failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(MfMediaBuffer)
                .ok_or_else(|| "GetBufferByIndex returned null".into())
        }
    }

    /// `IMFSample::ConvertToContiguousBuffer` (slot 41).
    pub fn convert_to_contiguous_buffer(&self) -> Result<MfMediaBuffer, String> {
        // SAFETY: `IMFSample::ConvertToContiguousBuffer` is at vtable slot 41.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(41));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "ConvertToContiguousBuffer failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(MfMediaBuffer)
                .ok_or_else(|| "ConvertToContiguousBuffer returned null".into())
        }
    }

    /// Create a zero-copy `IMFSample` backed by a D3D11 VRAM texture via `MFCreateDXGISurfaceBuffer`.
    pub fn create_dxgi(
        texture: &D3d11Texture2D,
        sample_time_100ns: i64,
        sample_dur_100ns: i64,
    ) -> Result<Self, String> {
        let mf = load_mfplat()?;
        let mut buf_raw: *mut c_void = null_mut();
        // SAFETY: `MFCreateDXGISurfaceBuffer` wraps the D3D11 texture with a refcounted buffer.
        let hr = unsafe {
            (mf.mf_create_dxgi_surface_buffer)(
                &IID_ID3D11TEXTURE2D,
                texture.as_ptr(),
                0,
                0,
                &mut buf_raw,
            )
        };
        if hr < S_OK {
            return Err(format!(
                "MFCreateDXGISurfaceBuffer failed: 0x{:08X}",
                hr as u32
            ));
        }
        let buf = Unknown::from_raw(buf_raw)
            .map(MfMediaBuffer)
            .ok_or("MFCreateDXGISurfaceBuffer returned null")?;
        let sample = create_empty_sample()?;
        sample.add_buffer(&buf)?;
        sample.set_timing(sample_time_100ns, sample_dur_100ns);
        Ok(sample)
    }

    /// Create an `IMFSample` backed by an empty memory buffer of `capacity` bytes.
    pub fn create_memory(capacity: u32) -> Result<Self, String> {
        let mf = load_mfplat()?;
        let mut buf_raw: *mut c_void = null_mut();
        // SAFETY: `MFCreateMemoryBuffer` allocates a refcounted media buffer.
        let hr = unsafe { (mf.mf_create_memory_buffer)(capacity, &mut buf_raw) };
        if hr < S_OK {
            return Err(format!("MFCreateMemoryBuffer failed: 0x{:08X}", hr as u32));
        }
        let buf = Unknown::from_raw(buf_raw)
            .map(MfMediaBuffer)
            .ok_or("MFCreateMemoryBuffer returned null")?;
        let sample = create_empty_sample()?;
        sample.add_buffer(&buf)?;
        Ok(sample)
    }

    /// Create an `IMFSample` populated with `bytes` and timestamps (used by hardware decoder input).
    pub fn create_input_bytes(
        bytes: &[u8],
        sample_time_100ns: i64,
        sample_dur_100ns: i64,
    ) -> Result<Self, String> {
        let mf = load_mfplat()?;
        let mut buf_raw: *mut c_void = null_mut();
        // SAFETY: `MFCreateMemoryBuffer` allocates a refcounted buffer of at least `bytes.len()`.
        let hr = unsafe { (mf.mf_create_memory_buffer)(bytes.len().max(16) as u32, &mut buf_raw) };
        if hr < S_OK {
            return Err(format!("MFCreateMemoryBuffer failed: 0x{:08X}", hr as u32));
        }
        let buf = Unknown::from_raw(buf_raw)
            .map(MfMediaBuffer)
            .ok_or("MFCreateMemoryBuffer returned null")?;
        {
            let mut locked = buf
                .lock()
                .map_err(|e| format!("IMFMediaBuffer::Lock failed: 0x{:08X}", e as u32))?;
            let dst = locked.as_mut_slice();
            if dst.len() < bytes.len() {
                return Err("MF memory buffer smaller than requested input bytes".into());
            }
            dst[..bytes.len()].copy_from_slice(bytes);
        }
        let _ = buf.set_current_length(bytes.len() as u32);
        let sample = create_empty_sample()?;
        sample.add_buffer(&buf)?;
        sample.set_timing(sample_time_100ns, sample_dur_100ns);
        Ok(sample)
    }

    /// Copy the sample's contiguous encoded bytes into caller-reused `dst`.
    pub fn copy_bytes_into(&self, dst: &mut Vec<u8>) -> Result<(), String> {
        let buf = self.convert_to_contiguous_buffer()?;
        let locked = buf
            .lock()
            .map_err(|hr| format!("IMFMediaBuffer::Lock failed: 0x{:08X}", hr as u32))?;
        dst.clear();
        dst.extend_from_slice(locked.as_slice());
        Ok(())
    }
}

fn create_empty_sample() -> Result<MfSample, String> {
    let mf = load_mfplat()?;
    let mut sample_raw: *mut c_void = null_mut();
    // SAFETY: `MFCreateSample` allocates a refcounted `IMFSample`.
    let hr = unsafe { (mf.mf_create_sample)(&mut sample_raw) };
    if hr < S_OK {
        return Err(format!("MFCreateSample failed: 0x{:08X}", hr as u32));
    }
    Unknown::from_raw(sample_raw)
        .map(MfSample)
        .ok_or_else(|| "MFCreateSample returned null".into())
}

/// Enumerate `IMFActivate` handles for a given MFT category, flags, and optional input/output types.
pub fn enum_mft_activates(
    category: Guid,
    flags: u32,
    input_type: Option<&MftRegisterTypeInfo>,
    output_type: Option<&MftRegisterTypeInfo>,
) -> Result<Vec<MfActivate>, String> {
    let mf = load_mfplat()?;
    let ole = load_ole32()?;
    let mut activates_ptr: *mut *mut c_void = null_mut();
    let mut count: u32 = 0;

    // SAFETY: `MFTEnumEx` allocates an array of `IMFActivate*` via CoTaskMemAlloc.
    let hr = unsafe {
        (mf.mft_enum_ex)(
            category,
            flags,
            input_type.map_or(null(), |t| t as *const _),
            output_type.map_or(null(), |t| t as *const _),
            &mut activates_ptr,
            &mut count,
        )
    };
    if hr < S_OK {
        return Err(format!("MFTEnumEx failed: 0x{:08X}", hr as u32));
    }
    let mut out = Vec::with_capacity(count as usize);
    if !activates_ptr.is_null() {
        // SAFETY: `activates_ptr` holds `count` owned `IMFActivate*` entries freed with `CoTaskMemFree`.
        unsafe {
            for i in 0..(count as usize) {
                let raw = *activates_ptr.add(i);
                if let Some(unk) = Unknown::from_raw(raw) {
                    out.push(MfActivate(unk));
                }
            }
            (ole.co_task_mem_free)(activates_ptr.cast());
        }
    }
    Ok(out)
}

/// Create and populate a progressive video `IMFMediaType` (`MfAttributes`).
pub fn create_video_media_type(
    subtype: &Guid,
    width: u32,
    height: u32,
    fps: u32,
    avg_bitrate_bps: Option<u32>,
) -> Result<MfAttributes, String> {
    let mf = load_mfplat()?;
    let mut raw: *mut c_void = null_mut();
    // SAFETY: `MFCreateMediaType` allocates a refcounted `IMFMediaType`.
    let hr = unsafe { (mf.mf_create_media_type)(&mut raw) };
    if hr < S_OK {
        return Err(format!("MFCreateMediaType failed: 0x{:08X}", hr as u32));
    }
    let mt = Unknown::from_raw(raw)
        .map(MfAttributes)
        .ok_or("MFCreateMediaType returned null")?;
    mt.set_guid(&MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO)
        .map_err(|e| format!("SetGUID(MAJOR_TYPE): 0x{:08X}", e as u32))?;
    mt.set_guid(&MF_MT_SUBTYPE, subtype)
        .map_err(|e| format!("SetGUID(SUBTYPE): 0x{:08X}", e as u32))?;
    mt.set_uint32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE)
        .map_err(|e| format!("SetUINT32(INTERLACE): 0x{:08X}", e as u32))?;
    mt.set_uint64(&MF_MT_FRAME_SIZE, pack_u64(width, height))
        .map_err(|e| format!("SetUINT64(FRAME_SIZE): 0x{:08X}", e as u32))?;
    mt.set_uint64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))
        .map_err(|e| format!("SetUINT64(FRAME_RATE): 0x{:08X}", e as u32))?;
    mt.set_uint64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
        .map_err(|e| format!("SetUINT64(PAR): 0x{:08X}", e as u32))?;
    if let Some(bps) = avg_bitrate_bps {
        mt.set_uint32(&MF_MT_AVG_BITRATE, bps)
            .map_err(|e| format!("SetUINT32(AVG_BITRATE): 0x{:08X}", e as u32))?;
    }
    Ok(mt)
}

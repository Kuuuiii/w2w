//! Pure-Rust COM, D3D11, DXGI, Media Foundation, and D3DCompiler dynamic loader bindings.
//!
//! Zero link-time dependency on `mfplat.lib`, `d3d11.lib`, `dxgi.lib`, or `d3dcompiler.lib`,
//! ensuring 100% clean compilation under both `x86_64-pc-windows-gnu` (MinGW) and MSVC.

#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::{size_of, transmute};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

pub type HResult = i32;

pub const S_OK: HResult = 0;
pub const S_FALSE: HResult = 1;
pub const RPC_E_CHANGED_MODE: HResult = 0x8001_0106u32 as i32;

// DXGI errors
pub const DXGI_ERROR_INVALID_CALL: HResult = 0x887A_0001u32 as i32;
pub const DXGI_ERROR_NOT_FOUND: HResult = 0x887A_0002u32 as i32;
pub const DXGI_ERROR_DEVICE_REMOVED: HResult = 0x887A_0005u32 as i32;
pub const DXGI_ERROR_ACCESS_LOST: HResult = 0x887A_0026u32 as i32;
pub const DXGI_ERROR_WAIT_TIMEOUT: HResult = 0x887A_0027u32 as i32;

// Media Foundation errors
pub const MF_E_NOTACCEPTING: HResult = 0xC00D_36B5u32 as i32;
pub const MF_E_NO_EVENTS_AVAILABLE: HResult = 0xC00D_3E80u32 as i32;
pub const MF_E_TRANSFORM_STREAM_CHANGE: HResult = 0xC00D_6D61u32 as i32;
pub const MF_E_TRANSFORM_NEED_MORE_INPUT: HResult = 0xC00D_6D72u32 as i32;

// COM constants
pub const COINIT_MULTITHREADED: u32 = 0x0;

// D3D11 constants
pub const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
pub const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
pub const D3D11_CREATE_DEVICE_VIDEO_SUPPORT: u32 = 0x800;
pub const D3D11_SDK_VERSION: u32 = 7;

pub const D3D_FEATURE_LEVEL_11_1: u32 = 0xB100;
pub const D3D_FEATURE_LEVEL_11_0: u32 = 0xB000;
pub const D3D_FEATURE_LEVEL_10_1: u32 = 0xA100;
pub const D3D_FEATURE_LEVEL_10_0: u32 = 0xA000;

pub const D3D11_USAGE_DEFAULT: u32 = 0;
pub const D3D11_USAGE_STAGING: u32 = 3;
pub const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
pub const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
pub const D3D11_BIND_DECODER: u32 = 0x200;
pub const D3D11_BIND_VIDEO_ENCODER: u32 = 0x400;
pub const D3D11_CPU_ACCESS_WRITE: u32 = 0x10000;
pub const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
pub const D3D11_MAP_READ: u32 = 1;
pub const D3D11_MAP_WRITE: u32 = 2;

pub const D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE: u32 = 0;
pub const D3D11_VIDEO_USAGE_PLAYBACK_NORMAL: u32 = 0;
pub const D3D11_VIDEO_USAGE_OPTIMAL_SPEED: u32 = 1;
pub const D3D11_VPIV_DIMENSION_TEXTURE2D: u32 = 1;
pub const D3D11_VPOV_DIMENSION_TEXTURE2D: u32 = 1;

pub const D3D_SRV_DIMENSION_TEXTURE2D: u32 = 4;
pub const D3D_SRV_DIMENSION_TEXTURE2DARRAY: u32 = 5;
pub const D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;
pub const D3D11_FILTER_MIN_MAG_MIP_LINEAR: u32 = 0x15;
pub const D3D11_TEXTURE_ADDRESS_CLAMP: u32 = 3;
pub const D3D11_COMPARISON_NEVER: u32 = 1;

// DXGI formats & flags
pub const DXGI_FORMAT_R16G16B16A16_FLOAT: u32 = 10;
pub const DXGI_FORMAT_R10G10B10A2_UNORM: u32 = 24;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
pub const DXGI_FORMAT_R8G8_UNORM: u32 = 49;
pub const DXGI_FORMAT_R8_UNORM: u32 = 61;
pub const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
pub const DXGI_FORMAT_NV12: u32 = 103;

pub const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 0x20;
pub const DXGI_SCALING_STRETCH: u32 = 0;
pub const DXGI_SCALING_NONE: u32 = 1;
pub const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
pub const DXGI_ALPHA_MODE_IGNORE: u32 = 3;
pub const DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT: u32 = 0x40;
pub const DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: u32 = 0x800;
pub const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x200;
pub const DXGI_MWA_NO_ALT_ENTER: u32 = 0x2;

// Media Foundation constants
pub const MF_VERSION: u32 = (0x0002 << 16) | 0x0070;
pub const MFSTARTUP_LITE: u32 = 0x1;

pub const MFT_ENUM_FLAG_SYNCMFT: u32 = 0x0000_0001;
pub const MFT_ENUM_FLAG_ASYNCMFT: u32 = 0x0000_0002;
pub const MFT_ENUM_FLAG_HARDWARE: u32 = 0x0000_0004;
pub const MFT_ENUM_FLAG_SORTANDFILTER: u32 = 0x0000_0040;

pub const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0x0;
pub const MFT_MESSAGE_COMMAND_DRAIN: u32 = 0x1;
pub const MFT_MESSAGE_SET_D3D_MANAGER: u32 = 0x2;
pub const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
pub const MFT_MESSAGE_NOTIFY_END_OF_STREAM: u32 = 0x1000_0002;
pub const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;

pub const ME_TRANSFORM_NEED_INPUT: u32 = 601;
pub const ME_TRANSFORM_HAVE_OUTPUT: u32 = 602;
pub const ME_TRANSFORM_DRAIN_COMPLETE: u32 = 603;

pub const MF_EVENT_FLAG_NO_WAIT: u32 = 0x0000_0001;

pub const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x0000_0100;
pub const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES: u32 = 0x0000_0200;
pub const MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE: u32 = 0x0000_0100;

pub const MF_VIDEO_INTERLACE_PROGRESSIVE: u32 = 2;

// =============================================================================
// GUIDs (verified 1:1 against Windows SDK / MinGW headers)
// =============================================================================

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self {
            data1,
            data2,
            data3,
            data4,
        }
    }

    pub const fn from_fcc(fcc: [u8; 4]) -> Self {
        Self {
            data1: u32::from_le_bytes(fcc),
            data2: 0x0000,
            data3: 0x0010,
            data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
        }
    }
}

// D3D11 / DXGI IIDs
pub const IID_ID3D10MULTITHREAD: Guid =
    Guid::new(0x9b7e4e00, 0x342c, 0x4106, [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0]);
pub const IID_ID3D11TEXTURE2D: Guid =
    Guid::new(0x6f15aaf2, 0xd208, 0x4e89, [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c]);
pub const IID_ID3D11VIDEODEVICE: Guid =
    Guid::new(0x10ec4d5b, 0x975a, 0x4689, [0xb9, 0xe4, 0xd0, 0xaa, 0xc3, 0x0f, 0xe3, 0x33]);
pub const IID_ID3D11VIDEOCONTEXT: Guid =
    Guid::new(0x61f21c45, 0x3c0e, 0x4a74, [0x9c, 0xea, 0x67, 0x10, 0x0d, 0x9a, 0xd5, 0xe4]);

pub const IID_IDXGIDEVICE: Guid =
    Guid::new(0x54ec77fa, 0x1377, 0x44e6, [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c]);
pub const IID_IDXGIADAPTER1: Guid =
    Guid::new(0x29038f61, 0x3839, 0x4626, [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05]);
pub const IID_IDXGIFACTORY1: Guid =
    Guid::new(0x770aae78, 0xf26f, 0x4dba, [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87]);
pub const IID_IDXGIFACTORY2: Guid =
    Guid::new(0x50c83a1c, 0xe072, 0x4c48, [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0]);
pub const IID_IDXGIOUTPUT1: Guid =
    Guid::new(0x00cddea8, 0x939b, 0x4b83, [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc]);
pub const IID_IDXGIOUTPUT5: Guid =
    Guid::new(0x80a07424, 0xab52, 0x42eb, [0x83, 0x3c, 0x0c, 0x42, 0xfd, 0x28, 0x2d, 0x98]);
pub const IID_IDXGISWAPCHAIN3: Guid =
    Guid::new(0x94d99bdb, 0xf1f8, 0x4ab0, [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1]);

// Media Foundation IIDs
pub const IID_IMFTRANSFORM: Guid =
    Guid::new(0xbf94c121, 0x5b05, 0x4e6f, [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d]);
pub const IID_IMFMEDIAEVENTGENERATOR: Guid =
    Guid::new(0x2cd0bd52, 0xbcd5, 0x4b89, [0xb6, 0x2c, 0xea, 0xdc, 0x0c, 0x03, 0x1e, 0x7d]);
pub const IID_ICODECAPI: Guid =
    Guid::new(0x901db4c7, 0x31ce, 0x41a2, [0x85, 0xdc, 0x8f, 0xa0, 0xbf, 0x41, 0xb8, 0xda]);
pub const IID_IMFDXGIBUFFER: Guid =
    Guid::new(0xe7174cfa, 0x1c9e, 0x48b1, [0x88, 0x66, 0x62, 0x62, 0x26, 0xbf, 0xc2, 0x58]);
pub const IID_IMF2DBUFFER: Guid =
    Guid::new(0x7dc9d5f9, 0x9ed9, 0x44ec, [0x9b, 0xbf, 0x06, 0x00, 0xbb, 0x58, 0x9f, 0xbb]);

// MFT categories & media types
pub const MFT_CATEGORY_VIDEO_ENCODER: Guid =
    Guid::new(0xf79eac7d, 0xe545, 0x4387, [0xbd, 0xee, 0xd6, 0x47, 0xd7, 0xbd, 0xe4, 0x2a]);
pub const MFT_CATEGORY_VIDEO_DECODER: Guid =
    Guid::new(0xd6c02d4b, 0x6833, 0x45b4, [0x97, 0x1a, 0x05, 0xa4, 0xb0, 0x4b, 0xab, 0x91]);

pub const MF_MEDIA_TYPE_VIDEO: Guid =
    Guid::new(0x73646976, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
pub const MF_VIDEO_FORMAT_H264: Guid = Guid::from_fcc(*b"H264");
pub const MF_VIDEO_FORMAT_HEVC: Guid = Guid::from_fcc(*b"HEVC");
pub const MF_VIDEO_FORMAT_NV12: Guid = Guid::from_fcc(*b"NV12");

// MF attribute GUIDs
pub const MF_MT_MAJOR_TYPE: Guid =
    Guid::new(0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
pub const MF_MT_SUBTYPE: Guid =
    Guid::new(0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
pub const MF_MT_AVG_BITRATE: Guid =
    Guid::new(0x20332624, 0xfb0d, 0x4d9e, [0xbd, 0x0d, 0xcb, 0xf6, 0x78, 0x6c, 0x10, 0x2e]);
pub const MF_MT_INTERLACE_MODE: Guid =
    Guid::new(0xe2724bb8, 0xe676, 0x4806, [0xb4, 0xb2, 0xa8, 0xd6, 0xef, 0xb4, 0x4c, 0xcd]);
pub const MF_MT_FRAME_SIZE: Guid =
    Guid::new(0x1652c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d]);
pub const MF_MT_FRAME_RATE: Guid =
    Guid::new(0xc459a2e8, 0x3d2c, 0x4e44, [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0]);
pub const MF_MT_PIXEL_ASPECT_RATIO: Guid =
    Guid::new(0xc6376a1e, 0x8d0a, 0x4027, [0xbe, 0x45, 0x6d, 0x9a, 0x0a, 0xd3, 0x9b, 0xb6]);
pub const MF_MT_GEOMETRIC_APERTURE: Guid =
    Guid::new(0x66758743, 0x7e5f, 0x400d, [0x98, 0x0a, 0xaa, 0x85, 0x96, 0xc8, 0x56, 0x96]);
pub const MF_MT_MINIMUM_DISPLAY_APERTURE: Guid =
    Guid::new(0xd7388766, 0x18fe, 0x48c6, [0xa1, 0x77, 0xee, 0x89, 0x48, 0x67, 0xc8, 0xc4]);
pub const MF_MT_ALL_SAMPLES_INDEPENDENT: Guid =
    Guid::new(0xc9173739, 0x5e56, 0x461c, [0xb7, 0x13, 0x46, 0xfb, 0x99, 0x5c, 0xb9, 0x5f]);

pub const MF_TRANSFORM_ASYNC: Guid =
    Guid::new(0xf81a699a, 0x649a, 0x497d, [0x8c, 0x73, 0x29, 0xf8, 0xfe, 0xd6, 0xad, 0x7a]);
pub const MF_TRANSFORM_ASYNC_UNLOCK: Guid =
    Guid::new(0xe5666d6b, 0x3422, 0x4eb6, [0xa4, 0x21, 0xda, 0x7d, 0xb1, 0xf8, 0xe2, 0x07]);
pub const MF_SA_D3D11_AWARE: Guid =
    Guid::new(0x206b4fc8, 0xfcf9, 0x4c51, [0xaf, 0xe3, 0x97, 0x64, 0x36, 0x9e, 0x33, 0xa0]);
pub const MFT_FRIENDLY_NAME_ATTRIBUTE: Guid =
    Guid::new(0x314ffbae, 0x5b41, 0x4c95, [0x9c, 0x19, 0x4e, 0x7d, 0x58, 0x6f, 0xac, 0xe3]);
pub const MF_LOW_LATENCY: Guid =
    Guid::new(0x9c27891a, 0xed7a, 0x40e1, [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee]);
pub const MF_SAMPLE_EXTENSION_CLEAN_POINT: Guid =
    Guid::new(0x9cdf01d8, 0xa0f0, 0x43ba, [0xb0, 0x77, 0xea, 0xa0, 0x6c, 0xbd, 0x72, 0x8a]);

// ICodecAPI parameter GUIDs
pub const CODECAPI_AV_LOW_LATENCY_MODE: Guid =
    Guid::new(0x9c27891a, 0xed7a, 0x40e1, [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee]);
pub const CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT: Guid =
    Guid::new(0x8d390aac, 0xdc5c, 0x4200, [0xb5, 0x7f, 0x81, 0x4d, 0x04, 0xba, 0xba, 0xb2]);
pub const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: Guid =
    Guid::new(0x1c0608e9, 0x370c, 0x4710, [0x8a, 0x58, 0xcb, 0x61, 0x81, 0xc4, 0x24, 0x23]);
pub const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: Guid =
    Guid::new(0xf7222374, 0x2144, 0x4815, [0xb5, 0x50, 0xa3, 0x7f, 0x8e, 0x12, 0xee, 0x52]);
pub const CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE: Guid =
    Guid::new(0x9651eae4, 0x39b9, 0x4ebf, [0x85, 0xef, 0xd7, 0xf4, 0x44, 0xec, 0x74, 0x65]);
pub const CODECAPI_AV_ENC_COMMON_BUFFER_SIZE: Guid =
    Guid::new(0x0db96574, 0xb6a4, 0x4c8b, [0x81, 0x06, 0x37, 0x73, 0xde, 0x03, 0x10, 0xcd]);
pub const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: Guid =
    Guid::new(0x398c1b98, 0x8353, 0x475a, [0x9e, 0xf2, 0x8f, 0x26, 0x5d, 0x26, 0x03, 0x45]);
pub const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: Guid =
    Guid::new(0x98332df8, 0x03cd, 0x476b, [0x89, 0xfa, 0x3f, 0x9e, 0x44, 0x2d, 0xec, 0x9f]);
pub const CODECAPI_AV_ENC_MPV_GOP_SIZE: Guid =
    Guid::new(0x95f31b26, 0x95a4, 0x41aa, [0x93, 0x03, 0x24, 0x6a, 0x7f, 0xc6, 0xee, 0xf1]);

// =============================================================================
// ComPtr & PropVariant (VARIANT-compatible for VT_BOOL / VT_UI4)
// =============================================================================

/// Safe RAII wrapper around a raw COM interface pointer.
pub struct ComPtr {
    ptr: *mut c_void,
}

impl ComPtr {
    #[inline]
    pub fn from_raw(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr })
        }
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.ptr
    }

    /// Increment reference count (`IUnknown::AddRef`, vtable slot 1) and return an owned clone.
    pub fn add_ref(&self) -> Self {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 = transmute(self.vtbl_slot(1));
            f(self.ptr);
        }
        Self { ptr: self.ptr }
    }

    #[inline]
    pub unsafe fn vtbl_slot(&self, index: usize) -> *const c_void {
        let vtbl = *(self.ptr as *const *const *const c_void);
        *vtbl.add(index)
    }

    pub fn query_interface(&self, iid: &Guid) -> Result<ComPtr, HResult> {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult =
                transmute(self.vtbl_slot(0));
            let mut out: *mut c_void = null_mut();
            let hr = f(self.ptr, iid, &mut out);
            if hr >= S_OK {
                ComPtr::from_raw(out).ok_or(hr)
            } else {
                Err(hr)
            }
        }
    }
}

impl Clone for ComPtr {
    fn clone(&self) -> Self {
        self.add_ref()
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    transmute(self.vtbl_slot(2));
                release(self.ptr);
            }
            self.ptr = null_mut();
        }
    }
}

unsafe impl Send for ComPtr {}
unsafe impl Sync for ComPtr {}

/// Win32 `VARIANT` / `PROPVARIANT` compatible container for `VT_BOOL` and `VT_UI4` (`ICodecAPI::SetValue`).
#[repr(C)]
pub struct PropVariant {
    pub vt: u16,
    pub reserved1: u16,
    pub reserved2: u16,
    pub reserved3: u16,
    pub data: [u64; 2],
}

pub const VT_EMPTY: u16 = 0;
pub const VT_BOOL: u16 = 11;
pub const VT_UI4: u16 = 19;

impl PropVariant {
    pub const fn empty() -> Self {
        Self {
            vt: VT_EMPTY,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            data: [0, 0],
        }
    }

    pub const fn from_bool(v: bool) -> Self {
        // VARIANT_TRUE = -1i16 (0xFFFF), VARIANT_FALSE = 0
        let raw: u64 = if v { 0xFFFF } else { 0 };
        Self {
            vt: VT_BOOL,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            data: [raw, 0],
        }
    }

    pub const fn from_u32(v: u32) -> Self {
        Self {
            vt: VT_UI4,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            data: [v as u64, 0],
        }
    }
}

impl Drop for PropVariant {
    fn drop(&mut self) {
        // Scalar VT_BOOL / VT_UI4 / VT_EMPTY hold no heap allocations; zero out cleanly.
        self.vt = VT_EMPTY;
        self.data = [0, 0];
    }
}

// =============================================================================
// Shared C-ABI structs
// =============================================================================

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiSampleDesc {
    pub count: u32,
    pub quality: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiRational {
    pub numerator: u32,
    pub denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11Texture2dDesc {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub array_size: u32,
    pub format: u32,
    pub sample_desc: DxgiSampleDesc,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d11MappedSubresource {
    pub p_data: *mut c_void,
    pub row_pitch: u32,
    pub depth_pitch: u32,
}

impl Default for D3d11MappedSubresource {
    fn default() -> Self {
        Self {
            p_data: null_mut(),
            row_pitch: 0,
            depth_pitch: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11Box {
    pub left: u32,
    pub top: u32,
    pub front: u32,
    pub right: u32,
    pub bottom: u32,
    pub back: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MftRegisterTypeInfo {
    pub guid_major_type: Guid,
    pub guid_subtype: Guid,
}

impl Default for Guid {
    fn default() -> Self {
        Self::new(0, 0, 0, [0; 8])
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MftOutputStreamInfo {
    pub dw_flags: u32,
    pub cb_size: u32,
    pub cb_alignment: u32,
}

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

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxgiAdapterDesc1 {
    pub description: [u16; 128],
    pub vendor_id: u32,
    pub device_id: u32,
    pub sub_sys_id: u32,
    pub revision: u32,
    pub dedicated_video_memory: usize,
    pub dedicated_system_memory: usize,
    pub shared_system_memory: usize,
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
    pub flags: u32,
}

impl Default for DxgiAdapterDesc1 {
    fn default() -> Self {
        Self {
            description: [0; 128],
            vendor_id: 0,
            device_id: 0,
            sub_sys_id: 0,
            revision: 0,
            dedicated_video_memory: 0,
            dedicated_system_memory: 0,
            shared_system_memory: 0,
            adapter_luid_low: 0,
            adapter_luid_high: 0,
            flags: 0,
        }
    }
}

// =============================================================================
// Dynamic DLL Function Loaders
// =============================================================================

pub type D3d11CreateDeviceFn = unsafe extern "system" fn(
    p_adapter: *mut c_void,
    driver_type: u32,
    software: HMODULE,
    flags: u32,
    p_feature_levels: *const u32,
    feature_levels: u32,
    sdk_version: u32,
    pp_device: *mut *mut c_void,
    p_feature_level: *mut u32,
    pp_immediate_context: *mut *mut c_void,
) -> HResult;

pub type CreateDxgiFactory1Fn =
    unsafe extern "system" fn(riid: *const Guid, pp_factory: *mut *mut c_void) -> HResult;

pub type CoInitializeExFn =
    unsafe extern "system" fn(pv_reserved: *mut c_void, dw_coinit: u32) -> HResult;
pub type CoUninitializeFn = unsafe extern "system" fn();
pub type CoTaskMemFreeFn = unsafe extern "system" fn(pv: *mut c_void);

pub type MfStartupFn = unsafe extern "system" fn(version: u32, dw_flags: u32) -> HResult;
pub type MfShutdownFn = unsafe extern "system" fn() -> HResult;
pub type MftEnumExFn = unsafe extern "system" fn(
    guid_category: Guid,
    flags: u32,
    p_input_type: *const MftRegisterTypeInfo,
    p_output_type: *const MftRegisterTypeInfo,
    ppp_mft_activate: *mut *mut *mut c_void,
    pnum_mft_activate: *mut u32,
) -> HResult;
pub type MfCreateMediaTypeFn = unsafe extern "system" fn(pp_mf_type: *mut *mut c_void) -> HResult;
pub type MfCreateSampleFn = unsafe extern "system" fn(pp_sample: *mut *mut c_void) -> HResult;
pub type MfCreateMemoryBufferFn =
    unsafe extern "system" fn(cb_max_length: u32, pp_buffer: *mut *mut c_void) -> HResult;
pub type MfCreateDxgiSurfaceBufferFn = unsafe extern "system" fn(
    riid: *const Guid,
    punk_surface: *mut c_void,
    subresource_index: u32,
    bottom_up_when_linear: i32,
    pp_buffer: *mut *mut c_void,
) -> HResult;
pub type MfCreateDxgiDeviceManagerFn = unsafe extern "system" fn(
    reset_token: *mut u32,
    pp_device_manager: *mut *mut c_void,
) -> HResult;

pub type D3dCompileFn = unsafe extern "system" fn(
    p_src_data: *const c_void,
    src_data_size: usize,
    p_source_name: *const u8,
    p_defines: *const c_void,
    p_include: *const c_void,
    p_entrypoint: *const u8,
    p_target: *const u8,
    flags1: u32,
    flags2: u32,
    pp_code: *mut *mut c_void,
    pp_error_msgs: *mut *mut c_void,
) -> HResult;

pub struct Ole32Api {
    pub co_initialize_ex: CoInitializeExFn,
    pub co_uninitialize: CoUninitializeFn,
    pub co_task_mem_free: CoTaskMemFreeFn,
}

pub struct MfPlatApi {
    pub mf_startup: MfStartupFn,
    pub mf_shutdown: MfShutdownFn,
    pub mft_enum_ex: MftEnumExFn,
    pub mf_create_media_type: MfCreateMediaTypeFn,
    pub mf_create_sample: MfCreateSampleFn,
    pub mf_create_memory_buffer: MfCreateMemoryBufferFn,
    pub mf_create_dxgi_surface_buffer: MfCreateDxgiSurfaceBufferFn,
    pub mf_create_dxgi_device_manager: MfCreateDxgiDeviceManagerFn,
}

static D3D11_CREATE_DEVICE: OnceLock<Result<D3d11CreateDeviceFn, String>> = OnceLock::new();
static CREATE_DXGI_FACTORY1: OnceLock<Result<CreateDxgiFactory1Fn, String>> = OnceLock::new();
static OLE32_API: OnceLock<Result<Ole32Api, String>> = OnceLock::new();
static MFPLAT_API: OnceLock<Result<MfPlatApi, String>> = OnceLock::new();
static D3D_COMPILE: OnceLock<Result<D3dCompileFn, String>> = OnceLock::new();

unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Result<T, String> {
    let proc = GetProcAddress(module, name.as_ptr());
    match proc {
        Some(fp) => Ok(std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, T>(&fp)),
        None => Err(format!(
            "GetProcAddress({}) returned null",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        )),
    }
}

pub fn load_d3d11_create_device() -> Result<D3d11CreateDeviceFn, String> {
    D3D11_CREATE_DEVICE
        .get_or_init(|| unsafe {
            let m = LoadLibraryA(c"d3d11.dll".as_ptr().cast());
            if m.is_null() {
                return Err("LoadLibraryA(\"d3d11.dll\") failed".into());
            }
            load_sym(m, b"D3D11CreateDevice\0")
        })
        .clone()
}

pub fn load_create_dxgi_factory1() -> Result<CreateDxgiFactory1Fn, String> {
    CREATE_DXGI_FACTORY1
        .get_or_init(|| unsafe {
            let m = LoadLibraryA(c"dxgi.dll".as_ptr().cast());
            if m.is_null() {
                return Err("LoadLibraryA(\"dxgi.dll\") failed".into());
            }
            load_sym(m, b"CreateDXGIFactory1\0")
        })
        .clone()
}

pub fn load_ole32() -> Result<&'static Ole32Api, String> {
    OLE32_API
        .get_or_init(|| unsafe {
            let m = LoadLibraryA(c"ole32.dll".as_ptr().cast());
            if m.is_null() {
                return Err("LoadLibraryA(\"ole32.dll\") failed".into());
            }
            Ok(Ole32Api {
                co_initialize_ex: load_sym(m, b"CoInitializeEx\0")?,
                co_uninitialize: load_sym(m, b"CoUninitialize\0")?,
                co_task_mem_free: load_sym(m, b"CoTaskMemFree\0")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn load_mfplat() -> Result<&'static MfPlatApi, String> {
    MFPLAT_API
        .get_or_init(|| unsafe {
            let m = LoadLibraryA(c"mfplat.dll".as_ptr().cast());
            if m.is_null() {
                return Err("LoadLibraryA(\"mfplat.dll\") failed".into());
            }
            Ok(MfPlatApi {
                mf_startup: load_sym(m, b"MFStartup\0")?,
                mf_shutdown: load_sym(m, b"MFShutdown\0")?,
                mft_enum_ex: load_sym(m, b"MFTEnumEx\0")?,
                mf_create_media_type: load_sym(m, b"MFCreateMediaType\0")?,
                mf_create_sample: load_sym(m, b"MFCreateSample\0")?,
                mf_create_memory_buffer: load_sym(m, b"MFCreateMemoryBuffer\0")?,
                mf_create_dxgi_surface_buffer: load_sym(m, b"MFCreateDXGISurfaceBuffer\0")?,
                mf_create_dxgi_device_manager: load_sym(m, b"MFCreateDXGIDeviceManager\0")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn load_d3d_compile() -> Result<D3dCompileFn, String> {
    D3D_COMPILE
        .get_or_init(|| unsafe {
            let m = LoadLibraryA(c"d3dcompiler_47.dll".as_ptr().cast());
            if m.is_null() {
                return Err("LoadLibraryA(\"d3dcompiler_47.dll\") failed".into());
            }
            load_sym(m, b"D3DCompile\0")
        })
        .clone()
}

// =============================================================================
// RAII Guards for COM & Media Foundation
// =============================================================================

/// RAII guard for `CoInitializeEx(NULL, COINIT_MULTITHREADED)`.
pub struct CoInitGuard {
    should_uninit: bool,
}

impl CoInitGuard {
    pub fn init_multithreaded() -> Result<Self, String> {
        let ole = load_ole32()?;
        let hr = unsafe { (ole.co_initialize_ex)(null_mut(), COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in another apartment; do not call CoUninitialize.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(format!("CoInitializeEx failed: 0x{:08X}", hr as u32))
        }
    }
}

impl Drop for CoInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            if let Ok(ole) = load_ole32() {
                unsafe {
                    (ole.co_uninitialize)();
                }
            }
        }
    }
}

/// RAII guard for `MFStartup(MF_VERSION, MFSTARTUP_LITE)` / `MFShutdown`.
pub struct MfGuard {
    _co: CoInitGuard,
}

impl MfGuard {
    pub fn startup() -> Result<Self, String> {
        let co = CoInitGuard::init_multithreaded()?;
        let mf = load_mfplat()?;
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
            unsafe {
                let _ = (mf.mf_shutdown)();
            }
        }
    }
}

// =============================================================================
// Shared D3D11 / Media Foundation Helpers
// =============================================================================

#[inline]
pub const fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

#[inline]
pub const fn unpack_u64(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

/// Create a hardware D3D11 device with `BGRA_SUPPORT | VIDEO_SUPPORT` and multithread protection enabled.
pub fn create_d3d11_video_device() -> Result<(ComPtr, ComPtr), String> {
    let create_device = load_d3d11_create_device()?;
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];

    let mut device_raw: *mut c_void = null_mut();
    let mut context_raw: *mut c_void = null_mut();
    let mut chosen_level: u32 = 0;

    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    let mut hr = unsafe {
        create_device(
            null_mut(),
            D3D_DRIVER_TYPE_HARDWARE,
            null_mut(),
            flags,
            feature_levels.as_ptr(),
            feature_levels.len() as u32,
            D3D11_SDK_VERSION,
            &mut device_raw,
            &mut chosen_level,
            &mut context_raw,
        )
    };
    if hr < S_OK {
        // Retry without 11_1 in case the driver only advertises 11_0.
        hr = unsafe {
            create_device(
                null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                null_mut(),
                flags,
                feature_levels[1..].as_ptr(),
                (feature_levels.len() - 1) as u32,
                D3D11_SDK_VERSION,
                &mut device_raw,
                &mut chosen_level,
                &mut context_raw,
            )
        };
    }
    if hr < S_OK {
        return Err(format!("D3D11CreateDevice(VIDEO_SUPPORT) failed: 0x{:08X}", hr as u32));
    }

    let device = ComPtr::from_raw(device_raw).ok_or("D3D11CreateDevice returned null device")?;
    let context = ComPtr::from_raw(context_raw).ok_or("D3D11CreateDevice returned null context")?;

    // Enable ID3D10Multithread::SetMultithreadProtected(TRUE) (vtable slot 5) for shared MF+DXGI access.
    if let Ok(mt) = device.query_interface(&IID_ID3D10MULTITHREAD) {
        unsafe {
            let set_mt: unsafe extern "system" fn(*mut c_void, i32) -> i32 =
                transmute(mt.vtbl_slot(5));
            let _ = set_mt(mt.as_ptr(), 1);
        }
    }

    Ok((device, context))
}

/// Create an `IMFDXGIDeviceManager` bound to `device` via `ResetDevice`.
pub fn create_dxgi_device_manager(device: &ComPtr) -> Result<(ComPtr, u32), String> {
    let mf = load_mfplat()?;
    let mut reset_token: u32 = 0;
    let mut mgr_raw: *mut c_void = null_mut();
    let hr = unsafe { (mf.mf_create_dxgi_device_manager)(&mut reset_token, &mut mgr_raw) };
    if hr < S_OK {
        return Err(format!("MFCreateDXGIDeviceManager failed: 0x{:08X}", hr as u32));
    }
    let mgr = ComPtr::from_raw(mgr_raw).ok_or("MFCreateDXGIDeviceManager returned null")?;

    // IMFDXGIDeviceManager::ResetDevice (slot 7)
    let hr2 = unsafe {
        let reset: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HResult =
            transmute(mgr.vtbl_slot(7));
        reset(mgr.as_ptr(), device.as_ptr(), reset_token)
    };
    if hr2 < S_OK {
        return Err(format!(
            "IMFDXGIDeviceManager::ResetDevice failed: 0x{:08X}",
            hr2 as u32
        ));
    }
    Ok((mgr, reset_token))
}

// IMFAttributes helper calls (vtable slots verified against mfobjects.h)
pub fn attr_get_uint32(attrs: &ComPtr, key: &Guid) -> Result<u32, HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult =
            transmute(attrs.vtbl_slot(7));
        let mut val: u32 = 0;
        let hr = f(attrs.as_ptr(), key, &mut val);
        if hr >= S_OK {
            Ok(val)
        } else {
            Err(hr)
        }
    }
}

pub fn attr_get_uint64(attrs: &ComPtr, key: &Guid) -> Result<u64, HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> HResult =
            transmute(attrs.vtbl_slot(8));
        let mut val: u64 = 0;
        let hr = f(attrs.as_ptr(), key, &mut val);
        if hr >= S_OK {
            Ok(val)
        } else {
            Err(hr)
        }
    }
}

pub fn attr_get_guid(attrs: &ComPtr, key: &Guid) -> Result<Guid, HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut Guid) -> HResult =
            transmute(attrs.vtbl_slot(10));
        let mut val = Guid::default();
        let hr = f(attrs.as_ptr(), key, &mut val);
        if hr >= S_OK {
            Ok(val)
        } else {
            Err(hr)
        }
    }
}

pub fn attr_get_blob(attrs: &ComPtr, key: &Guid, dst: &mut [u8]) -> Result<usize, HResult> {
    unsafe {
        // IMFAttributes::GetBlob (slot 15)
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const Guid,
            *mut u8,
            u32,
            *mut u32,
        ) -> HResult = transmute(attrs.vtbl_slot(15));
        let mut blob_size: u32 = 0;
        let hr = f(
            attrs.as_ptr(),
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

pub fn attr_get_string(attrs: &ComPtr, key: &Guid) -> Option<String> {
    unsafe {
        // GetStringLength (slot 11), GetString (slot 12)
        let get_len: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult =
            transmute(attrs.vtbl_slot(11));
        let mut len: u32 = 0;
        if get_len(attrs.as_ptr(), key, &mut len) < S_OK || len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let get_str: unsafe extern "system" fn(
            *mut c_void,
            *const Guid,
            *mut u16,
            u32,
            *mut u32,
        ) -> HResult = transmute(attrs.vtbl_slot(12));
        let mut written: u32 = 0;
        if get_str(attrs.as_ptr(), key, buf.as_mut_ptr(), buf.len() as u32, &mut written) < S_OK {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

pub fn attr_set_uint32(attrs: &ComPtr, key: &Guid, value: u32) -> Result<(), HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> HResult =
            transmute(attrs.vtbl_slot(21));
        let hr = f(attrs.as_ptr(), key, value);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

pub fn attr_set_uint64(attrs: &ComPtr, key: &Guid, value: u64) -> Result<(), HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> HResult =
            transmute(attrs.vtbl_slot(22));
        let hr = f(attrs.as_ptr(), key, value);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

pub fn attr_set_guid(attrs: &ComPtr, key: &Guid, value: &Guid) -> Result<(), HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> HResult =
            transmute(attrs.vtbl_slot(24));
        let hr = f(attrs.as_ptr(), key, value);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

/// Set an `ICodecAPI` parameter (`ICodecAPI::SetValue`, slot 9).
pub fn codec_api_set_value(codec_api: &ComPtr, key: &Guid, mut val: PropVariant) -> Result<(), HResult> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut PropVariant) -> HResult =
            transmute(codec_api.vtbl_slot(9));
        let hr = f(codec_api.as_ptr(), key, &mut val);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

/// Enumerate `IMFActivate` handles for a given MFT category, flags, and optional input/output types.
pub fn enum_mft_activates(
    category: Guid,
    flags: u32,
    input_type: Option<&MftRegisterTypeInfo>,
    output_type: Option<&MftRegisterTypeInfo>,
) -> Result<Vec<ComPtr>, String> {
    let mf = load_mfplat()?;
    let ole = load_ole32()?;
    let mut activates_ptr: *mut *mut c_void = null_mut();
    let mut count: u32 = 0;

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
        unsafe {
            for i in 0..(count as usize) {
                let raw = *activates_ptr.add(i);
                if let Some(cp) = ComPtr::from_raw(raw) {
                    out.push(cp);
                }
            }
            (ole.co_task_mem_free)(activates_ptr.cast());
        }
    }
    Ok(out)
}

/// Read the friendly name attribute of an `IMFActivate`.
pub fn activate_friendly_name(activate: &ComPtr) -> String {
    attr_get_string(activate, &MFT_FRIENDLY_NAME_ATTRIBUTE)
        .unwrap_or_else(|| "Unknown MFT".to_string())
}

/// Activate an `IMFActivate` into an `IMFTransform` (slot 33: `ActivateObject`).
pub fn activate_mft(activate: &ComPtr) -> Result<ComPtr, String> {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult =
            transmute(activate.vtbl_slot(33));
        let mut raw: *mut c_void = null_mut();
        let hr = f(activate.as_ptr(), &IID_IMFTRANSFORM, &mut raw);
        if hr < S_OK {
            return Err(format!("IMFActivate::ActivateObject failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or_else(|| "ActivateObject returned null IMFTransform".into())
    }
}

/// Shut down an `IMFActivate` (`ShutdownObject`, slot 34) when tearing down a hardware MFT.
pub fn shutdown_activate(activate: &ComPtr) {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void) -> HResult = transmute(activate.vtbl_slot(34));
        let _ = f(activate.as_ptr());
    }
}

// =============================================================================
// Hardware Video Capability Probe
// =============================================================================

/// Probed Windows hardware video & primary display capabilities.
#[derive(Debug, Clone)]
pub struct HwVideoCapabilities {
    pub h264_hw_enc: bool,
    pub hevc_hw_enc: bool,
    pub h264_hw_dec: bool,
    pub hevc_hw_dec: bool,
    pub h264_enc_name: String,
    pub hevc_enc_name: String,
    pub h264_dec_name: String,
    pub hevc_dec_name: String,
    pub adapter_name: String,
    pub native_width: u16,
    pub native_height: u16,
    pub native_refresh_hz: u16,
}

impl Default for HwVideoCapabilities {
    fn default() -> Self {
        Self {
            h264_hw_enc: false,
            hevc_hw_enc: false,
            h264_hw_dec: false,
            hevc_hw_dec: false,
            h264_enc_name: String::new(),
            hevc_enc_name: String::new(),
            h264_dec_name: String::new(),
            hevc_dec_name: String::new(),
            adapter_name: "Unknown GPU".into(),
            native_width: 1920,
            native_height: 1080,
            native_refresh_hz: 60,
        }
    }
}

/// Probe primary GPU adapter name, native monitor mode, and Hardware MFT encode/decode support.
pub fn probe_hw_video_capabilities() -> HwVideoCapabilities {
    let mut caps = HwVideoCapabilities::default();

    let (w, h, hz) = crate::platform::detect_local_display_capabilities();
    caps.native_width = w;
    caps.native_height = h;
    caps.native_refresh_hz = hz;

    // Query primary DXGI adapter description.
    if let Ok(create_factory) = load_create_dxgi_factory1() {
        let mut factory_raw: *mut c_void = null_mut();
        let hr = unsafe { create_factory(&IID_IDXGIFACTORY1, &mut factory_raw) };
        if hr >= S_OK {
            if let Some(factory) = ComPtr::from_raw(factory_raw) {
                // IDXGIFactory1::EnumAdapters1 (slot 12)
                let mut adapter_raw: *mut c_void = null_mut();
                let hr_a = unsafe {
                    let enum_a: unsafe extern "system" fn(
                        *mut c_void,
                        u32,
                        *mut *mut c_void,
                    ) -> HResult = transmute(factory.vtbl_slot(12));
                    enum_a(factory.as_ptr(), 0, &mut adapter_raw)
                };
                if hr_a >= S_OK {
                    if let Some(adapter1) = ComPtr::from_raw(adapter_raw) {
                        // IDXGIAdapter1::GetDesc1 (slot 10)
                        let mut desc = DxgiAdapterDesc1::default();
                        let hr_d = unsafe {
                            let get_desc1: unsafe extern "system" fn(
                                *mut c_void,
                                *mut DxgiAdapterDesc1,
                            ) -> HResult = transmute(adapter1.vtbl_slot(10));
                            get_desc1(adapter1.as_ptr(), &mut desc)
                        };
                        if hr_d >= S_OK {
                            let end = desc
                                .description
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(desc.description.len());
                            let name = String::from_utf16_lossy(&desc.description[..end]);
                            if !name.trim().is_empty() {
                                caps.adapter_name = name;
                            }
                        }
                    }
                }
            }
        }
    }

    // Probe Media Foundation Hardware MFTs for H.264 & HEVC encode & decode.
    if let Ok(_mf_guard) = MfGuard::startup() {
        let hw_flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;

        let h264_type = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: MF_VIDEO_FORMAT_H264,
        };
        let hevc_type = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: MF_VIDEO_FORMAT_HEVC,
        };

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_ENCODER,
            hw_flags,
            None,
            Some(&h264_type),
        ) {
            if let Some(first) = list.first() {
                caps.h264_hw_enc = true;
                caps.h264_enc_name = activate_friendly_name(first);
            }
        }

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_ENCODER,
            hw_flags,
            None,
            Some(&hevc_type),
        ) {
            if let Some(first) = list.first() {
                caps.hevc_hw_enc = true;
                caps.hevc_enc_name = activate_friendly_name(first);
            }
        }

        let dec_flags = MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_SORTANDFILTER;

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            dec_flags,
            Some(&h264_type),
            None,
        ) {
            if let Some(first) = list.first() {
                caps.h264_hw_dec = true;
                caps.h264_dec_name = activate_friendly_name(first);
            }
        }

        if let Ok(list) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            dec_flags,
            Some(&hevc_type),
            None,
        ) {
            if let Some(first) = list.first() {
                caps.hevc_hw_dec = true;
                caps.hevc_dec_name = activate_friendly_name(first);
            }
        }
    }

    caps
}

/// Compile-time layout assertions for critical COM ABI structs.
const _: () = {
    assert!(size_of::<Guid>() == 16);
    assert!(size_of::<PropVariant>() == 24);
};

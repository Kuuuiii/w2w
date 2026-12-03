//! Typed D3D11 / DXGI COM wrappers, ABI structs, and RAII guards (`MappedSubresource`,
//! `DuplicationFrameGuard`).
//!
//! Shared cleanly between `platform::windows::dxgi_capture` and `gpu_win::*` with zero
//! duplicated COM bindings and zero raw `vtbl_slot` calls outside `win_com`.

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT};

use super::loaders::{load_create_dxgi_factory1, load_d3d11_create_device, load_d3d_compile};
use super::unknown::{Guid, HResult, Unknown, S_OK};

// DXGI error codes
pub const DXGI_ERROR_INVALID_CALL: HResult = 0x887A_0001u32 as i32;
pub const DXGI_ERROR_ACCESS_LOST: HResult = 0x887A_0026u32 as i32;
pub const DXGI_ERROR_WAIT_TIMEOUT: HResult = 0x887A_0027u32 as i32;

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
pub const D3D11_BIND_CONSTANT_BUFFER: u32 = 0x4;
pub const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
pub const D3D11_BIND_RENDER_TARGET: u32 = 0x20;
pub const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
pub const D3D11_MAP_READ: u32 = 1;

pub const D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE: u32 = 0;
pub const D3D11_VIDEO_USAGE_OPTIMAL_SPEED: u32 = 1;
pub const D3D11_VPIV_DIMENSION_TEXTURE2D: u32 = 1;
pub const D3D11_VPOV_DIMENSION_TEXTURE2D: u32 = 1;

pub const D3D_SRV_DIMENSION_TEXTURE2D: u32 = 4;
pub const D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST: u32 = 4;
pub const D3D11_FILTER_MIN_MAG_MIP_LINEAR: u32 = 0x15;
pub const D3D11_TEXTURE_ADDRESS_CLAMP: u32 = 3;
pub const D3D11_COMPARISON_NEVER: u32 = 1;

// DXGI formats & swap-chain flags
pub const DXGI_FORMAT_R16G16B16A16_FLOAT: u32 = 10;
pub const DXGI_FORMAT_R10G10B10A2_UNORM: u32 = 24;
pub const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
pub const DXGI_FORMAT_R8G8_UNORM: u32 = 49;
pub const DXGI_FORMAT_R8_UNORM: u32 = 61;
pub const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;
pub const DXGI_FORMAT_NV12: u32 = 103;

pub const DXGI_USAGE_RENDER_TARGET_OUTPUT: u32 = 0x20;
pub const DXGI_SCALING_STRETCH: u32 = 0;
pub const DXGI_SWAP_EFFECT_FLIP_DISCARD: u32 = 4;
pub const DXGI_ALPHA_MODE_IGNORE: u32 = 3;
pub const DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT: u32 = 0x40;
pub const DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING: u32 = 0x800;
pub const DXGI_PRESENT_ALLOW_TEARING: u32 = 0x200;
pub const DXGI_MWA_NO_ALT_ENTER: u32 = 0x2;

// D3D11 / DXGI IIDs
pub const IID_ID3D10MULTITHREAD: Guid = Guid::new(
    0x9b7e_4e00,
    0x342c,
    0x4106,
    [0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0],
);
pub const IID_ID3D11TEXTURE2D: Guid = Guid::new(
    0x6f15_aaf2,
    0xd208,
    0x4e89,
    [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
);
pub const IID_ID3D11VIDEODEVICE: Guid = Guid::new(
    0x10ec_4d5b,
    0x975a,
    0x4689,
    [0xb9, 0xe4, 0xd0, 0xaa, 0xc3, 0x0f, 0xe3, 0x33],
);
pub const IID_ID3D11VIDEOCONTEXT: Guid = Guid::new(
    0x61f2_1c45,
    0x3c0e,
    0x4a74,
    [0x9c, 0xea, 0x67, 0x10, 0x0d, 0x9a, 0xd5, 0xe4],
);

pub const IID_IDXGIDEVICE: Guid = Guid::new(
    0x54ec_77fa,
    0x1377,
    0x44e6,
    [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
);
pub const IID_IDXGIFACTORY1: Guid = Guid::new(
    0x770a_ae78,
    0xf26f,
    0x4dba,
    [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
);
pub const IID_IDXGIFACTORY2: Guid = Guid::new(
    0x50c8_3a1c,
    0xe072,
    0x4c48,
    [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
);
pub const IID_IDXGIOUTPUT1: Guid = Guid::new(
    0x00cd_dea8,
    0x939b,
    0x4b83,
    [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
);
pub const IID_IDXGIOUTPUT5: Guid = Guid::new(
    0x80a0_7424,
    0xab52,
    0x42eb,
    [0x83, 0x3c, 0x0c, 0x42, 0xfd, 0x28, 0x2d, 0x98],
);
pub const IID_IDXGISWAPCHAIN3: Guid = Guid::new(
    0x94d9_9bdb,
    0xf1f8,
    0x4ab0,
    [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1],
);

// =============================================================================
// C-ABI Layout Structs (fields match Windows SDK d3d11.h / dxgi1_2.h exactly)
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

// C-ABI layout matching D3D11_MAPPED_SUBRESOURCE (`depth_pitch` written by D3D11 runtime).
#[allow(dead_code)]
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
#[derive(Clone, Copy)]
struct D3d11SubresourceData {
    p_sys_mem: *const c_void,
    sys_mem_pitch: u32,
    sys_mem_slice_pitch: u32,
}

// C-ABI layout matching DXGI_ADAPTER_DESC1 (all fields populated by IDXGIAdapter1::GetDesc1).
#[allow(dead_code)]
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

// C-ABI layout matching DXGI_OUTDUPL_POINTER_POSITION (populated by AcquireNextFrame).
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiOutduplPointerPosition {
    pub position_x: i32,
    pub position_y: i32,
    pub visible: i32,
}

// C-ABI layout matching DXGI_OUTDUPL_FRAME_INFO (populated by AcquireNextFrame).
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DxgiOutduplFrameInfo {
    pub last_present_time: i64,
    pub last_mouse_update_time: i64,
    pub accumulated_frames: u32,
    pub rects_coalesced: i32,
    pub protected_content_masked_out: i32,
    pub pointer_position: DxgiOutduplPointerPosition,
    pub total_metadata_buffer_size: u32,
    pub pointer_shape_buffer_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11VideoProcessorContentDesc {
    pub input_frame_format: u32,
    pub input_frame_rate: DxgiRational,
    pub input_width: u32,
    pub input_height: u32,
    pub output_frame_rate: DxgiRational,
    pub output_width: u32,
    pub output_height: u32,
    pub usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11VideoProcessorInputViewDesc {
    pub fourcc: u32,
    pub view_dimension: u32,
    pub mip_slice: u32,
    pub array_slice: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11VideoProcessorOutputViewDesc {
    pub view_dimension: u32,
    pub mip_slice: u32,
    pub first_array_slice: u32,
    pub array_size: u32,
}

#[repr(C)]
struct D3d11VideoProcessorStream {
    enable: i32,
    output_index: u32,
    input_frame_or_field: u32,
    past_frames: u32,
    future_frames: u32,
    pp_past_surfaces: *mut *mut c_void,
    p_input_surface: *mut c_void,
    pp_future_surfaces: *mut *mut c_void,
    pp_past_surfaces_right: *mut *mut c_void,
    p_input_surface_right: *mut c_void,
    pp_future_surfaces_right: *mut *mut c_void,
}

impl Default for D3d11VideoProcessorStream {
    fn default() -> Self {
        Self {
            enable: 0,
            output_index: 0,
            input_frame_or_field: 0,
            past_frames: 0,
            future_frames: 0,
            pp_past_surfaces: null_mut(),
            p_input_surface: null_mut(),
            pp_future_surfaces: null_mut(),
            pp_past_surfaces_right: null_mut(),
            p_input_surface_right: null_mut(),
            pp_future_surfaces_right: null_mut(),
        }
    }
}

/// Bitfield matching `D3D11_VIDEO_PROCESSOR_COLOR_SPACE`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11VideoProcessorColorSpace {
    pub bits: u32,
}

impl D3d11VideoProcessorColorSpace {
    /// Full-range sRGB / RGB input (`Usage=0, RGB_Range=0, YCbCr_Matrix=1 (BT.709), Nominal_Range=2 (0..255)`).
    pub const fn rgb_full() -> Self {
        Self {
            bits: (1 << 2) | (2 << 4),
        }
    }

    /// Studio-range BT.709 NV12 output (`Usage=0, RGB_Range=1, YCbCr_Matrix=1 (BT.709), Nominal_Range=1 (16..235)`).
    pub const fn yuv_bt709_studio() -> Self {
        Self {
            bits: (1 << 1) | (1 << 2) | (1 << 4),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxgiSwapChainDesc1 {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub stereo: i32,
    pub sample_desc: DxgiSampleDesc,
    pub buffer_usage: u32,
    pub buffer_count: u32,
    pub scaling: u32,
    pub swap_effect: u32,
    pub alpha_mode: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d11Viewport {
    pub top_left_x: f32,
    pub top_left_y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d11SrvDesc2D {
    pub format: u32,
    pub view_dimension: u32,
    pub most_detailed_mip: u32,
    pub mip_levels: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct D3d11BufferDesc {
    pub byte_width: u32,
    pub usage: u32,
    pub bind_flags: u32,
    pub cpu_access_flags: u32,
    pub misc_flags: u32,
    pub structure_byte_stride: u32,
}

// C-ABI layout matching DXGI_OUTPUT_DESC (populated by IDXGIOutput::GetDesc).
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxgiOutputDesc {
    pub device_name: [u16; 32],
    pub desktop_coordinates: RECT,
    pub attached_to_desktop: i32,
    pub rotation: u32,
    pub monitor: *mut c_void,
}

impl Default for DxgiOutputDesc {
    fn default() -> Self {
        Self {
            device_name: [0; 32],
            desktop_coordinates: RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            attached_to_desktop: 0,
            rotation: 0,
            monitor: null_mut(),
        }
    }
}

/// Returns `true` when a DXGI output represents the Windows primary monitor anchored at `(0, 0)`.
#[inline]
pub fn is_primary_desktop_rect(rc: RECT, attached_to_desktop: bool) -> bool {
    attached_to_desktop && rc.left == 0 && rc.top == 0 && rc.right > rc.left && rc.bottom > rc.top
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct D3d11SamplerDesc {
    pub filter: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub mip_lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison_func: u32,
    pub border_color: [f32; 4],
    pub min_lod: f32,
    pub max_lod: f32,
}

// =============================================================================
// Typed COM Interface Wrappers
// =============================================================================

#[derive(Clone)]
pub struct D3d11Device(Unknown);
#[derive(Clone)]
pub struct D3d11Context(Unknown);
#[derive(Clone)]
pub struct D3d11Texture2D(Unknown);
pub struct D3d11Buffer(Unknown);
pub struct D3d11VideoDevice(Unknown);
pub struct D3d11VideoContext(Unknown);
pub struct D3d11VideoProcessorEnumerator(Unknown);
pub struct D3d11VideoProcessor(Unknown);
pub struct D3d11VideoProcessorInputView(Unknown);
pub struct D3d11VideoProcessorOutputView(Unknown);
pub struct D3d11RenderTargetView(Unknown);
pub struct D3d11ShaderResourceView(Unknown);
pub struct D3d11VertexShader(Unknown);
pub struct D3d11PixelShader(Unknown);
pub struct D3d11SamplerState(Unknown);
pub struct D3dBlob(Unknown);

pub struct DxgiDevice(Unknown);
pub struct DxgiAdapter(Unknown);
pub struct DxgiAdapter1(Unknown);
pub struct DxgiFactory1(Unknown);
pub struct DxgiFactory2(Unknown);
pub struct DxgiOutput(Unknown);
pub struct DxgiOutput1(Unknown);
pub struct DxgiOutput5(Unknown);
pub struct DxgiDuplication(Unknown);
pub struct DxgiSwapChain3(Unknown);

impl D3d11Device {
    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    pub fn query_dxgi_device(&self) -> Result<DxgiDevice, HResult> {
        self.0.query_interface(&IID_IDXGIDEVICE).map(DxgiDevice)
    }

    pub fn query_video_device(&self) -> Result<D3d11VideoDevice, HResult> {
        self.0
            .query_interface(&IID_ID3D11VIDEODEVICE)
            .map(D3d11VideoDevice)
    }

    /// Enable `ID3D10Multithread::SetMultithreadProtected(TRUE)` (slot 5) for shared MF+DXGI access.
    pub fn enable_multithread_protection(&self) {
        if let Ok(mt) = self.0.query_interface(&IID_ID3D10MULTITHREAD) {
            // SAFETY: `ID3D10Multithread::SetMultithreadProtected` is at vtable slot 5.
            unsafe {
                let set_mt = transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void, i32) -> i32,
                >(mt.vtbl_slot(5));
                let _ = set_mt(mt.as_ptr(), 1);
            }
        }
    }

    /// `ID3D11Device::CreateBuffer` (slot 3).
    pub fn create_buffer(
        &self,
        desc: &D3d11BufferDesc,
        init_data: Option<&[u8]>,
    ) -> Result<D3d11Buffer, String> {
        let sub_data = init_data.map(|bytes| D3d11SubresourceData {
            p_sys_mem: bytes.as_ptr().cast(),
            sys_mem_pitch: 0,
            sys_mem_slice_pitch: 0,
        });
        // SAFETY: `ID3D11Device::CreateBuffer` is at vtable slot 3.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const D3d11BufferDesc,
                    *const D3d11SubresourceData,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(3));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                desc,
                sub_data.as_ref().map_or(null(), |d| d as *const _),
                &mut raw,
            );
            if hr < S_OK {
                return Err(format!("CreateBuffer failed: 0x{:08X}", hr as u32));
            }
            Unknown::from_raw(raw)
                .map(D3d11Buffer)
                .ok_or_else(|| "CreateBuffer returned null".into())
        }
    }

    /// `ID3D11Device::CreateTexture2D` (slot 5).
    pub fn create_texture2d(
        &self,
        desc: &D3d11Texture2dDesc,
        init_data: Option<&[u8]>,
    ) -> Result<D3d11Texture2D, String> {
        create_d3d11_texture2d(self, desc, init_data)
    }

    /// `ID3D11Device::CreateShaderResourceView` (slot 7).
    pub fn create_srv(
        &self,
        tex: &D3d11Texture2D,
        desc: &D3d11SrvDesc2D,
    ) -> Result<D3d11ShaderResourceView, String> {
        // SAFETY: `ID3D11Device::CreateShaderResourceView` is at vtable slot 7.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const D3d11SrvDesc2D,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(7));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), tex.as_ptr(), desc, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "CreateShaderResourceView failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(D3d11ShaderResourceView)
                .ok_or_else(|| "CreateShaderResourceView returned null".into())
        }
    }

    /// `ID3D11Device::CreateRenderTargetView` (slot 9).
    pub fn create_rtv(&self, tex: &D3d11Texture2D) -> Result<D3d11RenderTargetView, String> {
        // SAFETY: `ID3D11Device::CreateRenderTargetView` is at vtable slot 9.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const c_void,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(9));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), tex.as_ptr(), null(), &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "CreateRenderTargetView failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(D3d11RenderTargetView)
                .ok_or_else(|| "CreateRenderTargetView returned null".into())
        }
    }

    /// `ID3D11Device::CreateVertexShader` (slot 12).
    pub fn create_vertex_shader(&self, bytecode: &[u8]) -> Result<D3d11VertexShader, String> {
        // SAFETY: `ID3D11Device::CreateVertexShader` is at vtable slot 12.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const c_void,
                    usize,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(12));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                bytecode.as_ptr().cast(),
                bytecode.len(),
                null_mut(),
                &mut raw,
            );
            if hr < S_OK {
                return Err(format!("CreateVertexShader failed: 0x{:08X}", hr as u32));
            }
            Unknown::from_raw(raw)
                .map(D3d11VertexShader)
                .ok_or_else(|| "CreateVertexShader returned null".into())
        }
    }

    /// `ID3D11Device::CreatePixelShader` (slot 15).
    pub fn create_pixel_shader(&self, bytecode: &[u8]) -> Result<D3d11PixelShader, String> {
        // SAFETY: `ID3D11Device::CreatePixelShader` is at vtable slot 15.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const c_void,
                    usize,
                    *mut c_void,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(15));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                bytecode.as_ptr().cast(),
                bytecode.len(),
                null_mut(),
                &mut raw,
            );
            if hr < S_OK {
                return Err(format!("CreatePixelShader failed: 0x{:08X}", hr as u32));
            }
            Unknown::from_raw(raw)
                .map(D3d11PixelShader)
                .ok_or_else(|| "CreatePixelShader returned null".into())
        }
    }

    /// `ID3D11Device::CreateSamplerState` (slot 23).
    pub fn create_sampler_state(
        &self,
        desc: &D3d11SamplerDesc,
    ) -> Result<D3d11SamplerState, String> {
        // SAFETY: `ID3D11Device::CreateSamplerState` is at vtable slot 23.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const D3d11SamplerDesc,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(23));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), desc, &mut raw);
            if hr < S_OK {
                return Err(format!("CreateSamplerState failed: 0x{:08X}", hr as u32));
            }
            Unknown::from_raw(raw)
                .map(D3d11SamplerState)
                .ok_or_else(|| "CreateSamplerState returned null".into())
        }
    }
}

impl D3d11Texture2D {
    pub(crate) fn from_unknown(unk: Unknown) -> Self {
        Self(unk)
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    /// `ID3D11Texture2D::GetDesc` (slot 10).
    pub fn desc(&self) -> D3d11Texture2dDesc {
        let mut desc = D3d11Texture2dDesc::default();
        // SAFETY: `ID3D11Texture2D::GetDesc` is at vtable slot 10.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc),
            >(self.0.vtbl_slot(10));
            f(self.0.as_ptr(), &mut desc);
        }
        desc
    }
}

/// RAII guard for a mapped staging `ID3D11Texture2D` subresource; calls `Unmap` on drop.
pub struct MappedSubresource<'a> {
    context: &'a D3d11Context,
    texture: &'a D3d11Texture2D,
    subresource: u32,
    mapped: D3d11MappedSubresource,
}

impl<'a> MappedSubresource<'a> {
    #[inline]
    pub fn data_ptr(&self) -> *const u8 {
        self.mapped.p_data as *const u8
    }

    #[inline]
    pub fn row_pitch(&self) -> usize {
        self.mapped.row_pitch as usize
    }

    /// Borrow `byte_len` bytes of the mapped texture memory.
    ///
    /// # Safety
    /// Caller must ensure `byte_len` does not exceed the mapped staging texture allocation.
    #[inline]
    pub unsafe fn as_slice(&self, byte_len: usize) -> &[u8] {
        // SAFETY: `p_data` is non-null (verified on Map) and remains valid until `Unmap` on drop.
        std::slice::from_raw_parts(self.mapped.p_data as *const u8, byte_len)
    }
}

impl Drop for MappedSubresource<'_> {
    fn drop(&mut self) {
        // SAFETY: `ID3D11DeviceContext::Unmap` is at vtable slot 15; matches the prior `Map`.
        unsafe {
            let unmap = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, u32),
            >(self.context.0.vtbl_slot(15));
            unmap(
                self.context.0.as_ptr(),
                self.texture.as_ptr(),
                self.subresource,
            );
        }
    }
}

impl D3d11Context {
    pub fn query_video_context(&self) -> Result<D3d11VideoContext, HResult> {
        self.0
            .query_interface(&IID_ID3D11VIDEOCONTEXT)
            .map(D3d11VideoContext)
    }

    /// `ID3D11DeviceContext::Map` (slot 14) with `D3D11_MAP_READ`, returning an RAII unmap guard.
    pub fn map_read<'a>(
        &'a self,
        texture: &'a D3d11Texture2D,
        subresource: u32,
    ) -> Result<MappedSubresource<'a>, HResult> {
        let mut mapped = D3d11MappedSubresource::default();
        // SAFETY: `ID3D11DeviceContext::Map` is at vtable slot 14.
        let hr = unsafe {
            let map_fn = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    *mut D3d11MappedSubresource,
                ) -> HResult,
            >(self.0.vtbl_slot(14));
            map_fn(
                self.0.as_ptr(),
                texture.as_ptr(),
                subresource,
                D3D11_MAP_READ,
                0,
                &mut mapped,
            )
        };
        if hr < S_OK || mapped.p_data.is_null() {
            return Err(hr);
        }
        Ok(MappedSubresource {
            context: self,
            texture,
            subresource,
            mapped,
        })
    }

    /// `ID3D11DeviceContext::CopyResource` (slot 47).
    pub fn copy_resource(&self, dst: &D3d11Texture2D, src: &D3d11Texture2D) {
        // SAFETY: `ID3D11DeviceContext::CopyResource` is at vtable slot 47.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void),
            >(self.0.vtbl_slot(47));
            f(self.0.as_ptr(), dst.as_ptr(), src.as_ptr());
        }
    }

    /// `ID3D11DeviceContext::CopySubresourceRegion` (slot 46).
    pub fn copy_subresource_region(
        &self,
        dst: &D3d11Texture2D,
        dst_sub: u32,
        src: &D3d11Texture2D,
        src_sub: u32,
        src_box: &D3d11Box,
    ) {
        // SAFETY: `ID3D11DeviceContext::CopySubresourceRegion` is at vtable slot 46.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    u32,
                    *mut c_void,
                    u32,
                    *const D3d11Box,
                ),
            >(self.0.vtbl_slot(46));
            f(
                self.0.as_ptr(),
                dst.as_ptr(),
                dst_sub,
                0,
                0,
                0,
                src.as_ptr(),
                src_sub,
                src_box,
            );
        }
    }

    /// `ID3D11DeviceContext::UpdateSubresource` (slot 48).
    pub fn update_subresource(&self, dst: &D3d11Texture2D, data: &[u8], row_pitch: u32) {
        // SAFETY: `ID3D11DeviceContext::UpdateSubresource` is at vtable slot 48.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    *const D3d11Box,
                    *const c_void,
                    u32,
                    u32,
                ),
            >(self.0.vtbl_slot(48));
            f(
                self.0.as_ptr(),
                dst.as_ptr(),
                0,
                null(),
                data.as_ptr().cast(),
                row_pitch,
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::UpdateSubresource` (slot 48) for a constant/vertex buffer.
    pub fn update_buffer(&self, dst: &D3d11Buffer, data: &[u8]) {
        // SAFETY: `ID3D11DeviceContext::UpdateSubresource` is at vtable slot 48.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    *const D3d11Box,
                    *const c_void,
                    u32,
                    u32,
                ),
            >(self.0.vtbl_slot(48));
            f(
                self.0.as_ptr(),
                dst.0.as_ptr(),
                0,
                null(),
                data.as_ptr().cast(),
                0,
                0,
            );
        }
    }

    /// `ID3D11DeviceContext::VSSetConstantBuffers` (slot 7) for a single buffer.
    pub fn vs_set_constant_buffer(&self, start_slot: u32, buf: &D3d11Buffer) {
        let ptr = buf.0.as_ptr();
        // SAFETY: `ID3D11DeviceContext::VSSetConstantBuffers` is at vtable slot 7.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void),
            >(self.0.vtbl_slot(7));
            f(self.0.as_ptr(), start_slot, 1, &ptr);
        }
    }

    /// `ID3D11DeviceContext::ClearRenderTargetView` (slot 50).
    pub fn clear_rtv(&self, rtv: &D3d11RenderTargetView, rgba: &[f32; 4]) {
        // SAFETY: `ID3D11DeviceContext::ClearRenderTargetView` is at vtable slot 50.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, *const [f32; 4]),
            >(self.0.vtbl_slot(50));
            f(self.0.as_ptr(), rtv.0.as_ptr(), rgba);
        }
    }

    /// `ID3D11DeviceContext::OMSetRenderTargets` (slot 33) with a single RTV.
    pub fn om_set_render_target(&self, rtv: &D3d11RenderTargetView) {
        let ptr = rtv.0.as_ptr();
        // SAFETY: `ID3D11DeviceContext::OMSetRenderTargets` is at vtable slot 33.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void),
            >(self.0.vtbl_slot(33));
            f(self.0.as_ptr(), 1, &ptr, null_mut());
        }
    }

    /// Unbind RTVs before `IDXGISwapChain::ResizeBuffers` (`OMSetRenderTargets`, slot 33).
    pub fn om_unbind_render_targets(&self) {
        let null_rtv: *mut c_void = null_mut();
        // SAFETY: `ID3D11DeviceContext::OMSetRenderTargets` is at vtable slot 33.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void),
            >(self.0.vtbl_slot(33));
            f(self.0.as_ptr(), 1, &null_rtv, null_mut());
        }
    }

    /// `ID3D11DeviceContext::RSSetViewports` (slot 44).
    pub fn rs_set_viewport(&self, vp: &D3d11Viewport) {
        // SAFETY: `ID3D11DeviceContext::RSSetViewports` is at vtable slot 44.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *const D3d11Viewport),
            >(self.0.vtbl_slot(44));
            f(self.0.as_ptr(), 1, vp);
        }
    }

    /// `ID3D11DeviceContext::IASetPrimitiveTopology` (slot 24).
    pub fn ia_set_primitive_topology(&self, topology: u32) {
        // SAFETY: `ID3D11DeviceContext::IASetPrimitiveTopology` is at vtable slot 24.
        unsafe {
            let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void, u32)>(
                self.0.vtbl_slot(24),
            );
            f(self.0.as_ptr(), topology);
        }
    }

    /// `ID3D11DeviceContext::VSSetShader` (slot 11).
    pub fn vs_set_shader(&self, vs: &D3d11VertexShader) {
        // SAFETY: `ID3D11DeviceContext::VSSetShader` is at vtable slot 11.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32),
            >(self.0.vtbl_slot(11));
            f(self.0.as_ptr(), vs.0.as_ptr(), null(), 0);
        }
    }

    /// `ID3D11DeviceContext::PSSetShader` (slot 9).
    pub fn ps_set_shader(&self, ps: &D3d11PixelShader) {
        // SAFETY: `ID3D11DeviceContext::PSSetShader` is at vtable slot 9.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32),
            >(self.0.vtbl_slot(9));
            f(self.0.as_ptr(), ps.0.as_ptr(), null(), 0);
        }
    }

    /// `ID3D11DeviceContext::PSSetShaderResources` (slot 8) for 2 SRVs (Y + UV).
    pub fn ps_set_shader_resources_2(
        &self,
        srv0: &D3d11ShaderResourceView,
        srv1: &D3d11ShaderResourceView,
    ) {
        let srvs = [srv0.0.as_ptr(), srv1.0.as_ptr()];
        // SAFETY: `ID3D11DeviceContext::PSSetShaderResources` is at vtable slot 8.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void),
            >(self.0.vtbl_slot(8));
            f(self.0.as_ptr(), 0, 2, srvs.as_ptr());
        }
    }

    /// Unbind 2 pixel shader SRV slots (`PSSetShaderResources`, slot 8).
    pub fn ps_unbind_shader_resources_2(&self) {
        let nulls: [*mut c_void; 2] = [null_mut(), null_mut()];
        // SAFETY: `ID3D11DeviceContext::PSSetShaderResources` is at vtable slot 8.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void),
            >(self.0.vtbl_slot(8));
            f(self.0.as_ptr(), 0, 2, nulls.as_ptr());
        }
    }

    /// `ID3D11DeviceContext::PSSetSamplers` (slot 10).
    pub fn ps_set_sampler(&self, sampler: &D3d11SamplerState) {
        let ptr = sampler.0.as_ptr();
        // SAFETY: `ID3D11DeviceContext::PSSetSamplers` is at vtable slot 10.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void),
            >(self.0.vtbl_slot(10));
            f(self.0.as_ptr(), 0, 1, &ptr);
        }
    }

    /// `ID3D11DeviceContext::Draw` (slot 13).
    pub fn draw(&self, vertex_count: u32, start_vertex: u32) {
        // SAFETY: `ID3D11DeviceContext::Draw` is at vtable slot 13.
        unsafe {
            let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void, u32, u32)>(
                self.0.vtbl_slot(13),
            );
            f(self.0.as_ptr(), vertex_count, start_vertex);
        }
    }
}

impl D3d11VideoDevice {
    /// `ID3D11VideoDevice::CreateVideoProcessorEnumerator` (slot 10).
    pub fn create_video_processor_enumerator(
        &self,
        desc: &D3d11VideoProcessorContentDesc,
    ) -> Result<D3d11VideoProcessorEnumerator, String> {
        // SAFETY: `ID3D11VideoDevice::CreateVideoProcessorEnumerator` is at vtable slot 10.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *const D3d11VideoProcessorContentDesc,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(10));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), desc, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "CreateVideoProcessorEnumerator failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(D3d11VideoProcessorEnumerator)
                .ok_or_else(|| "CreateVideoProcessorEnumerator returned null".into())
        }
    }

    /// `ID3D11VideoDevice::CreateVideoProcessor` (slot 4).
    pub fn create_video_processor(
        &self,
        enumerator: &D3d11VideoProcessorEnumerator,
        rate_conversion_index: u32,
    ) -> Result<D3d11VideoProcessor, String> {
        // SAFETY: `ID3D11VideoDevice::CreateVideoProcessor` is at vtable slot 4.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(4));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                enumerator.0.as_ptr(),
                rate_conversion_index,
                &mut raw,
            );
            if hr < S_OK {
                return Err(format!("CreateVideoProcessor failed: 0x{:08X}", hr as u32));
            }
            Unknown::from_raw(raw)
                .map(D3d11VideoProcessor)
                .ok_or_else(|| "CreateVideoProcessor returned null".into())
        }
    }

    /// `ID3D11VideoDevice::CreateVideoProcessorInputView` (slot 8).
    pub fn create_video_processor_input_view(
        &self,
        resource: &D3d11Texture2D,
        enumerator: &D3d11VideoProcessorEnumerator,
        desc: &D3d11VideoProcessorInputViewDesc,
    ) -> Result<D3d11VideoProcessorInputView, HResult> {
        // SAFETY: `ID3D11VideoDevice::CreateVideoProcessorInputView` is at vtable slot 8.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    *const D3d11VideoProcessorInputViewDesc,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(8));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                resource.as_ptr(),
                enumerator.0.as_ptr(),
                desc,
                &mut raw,
            );
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw)
                .map(D3d11VideoProcessorInputView)
                .ok_or(hr)
        }
    }

    /// `ID3D11VideoDevice::CreateVideoProcessorOutputView` (slot 9).
    pub fn create_video_processor_output_view(
        &self,
        resource: &D3d11Texture2D,
        enumerator: &D3d11VideoProcessorEnumerator,
        desc: &D3d11VideoProcessorOutputViewDesc,
    ) -> Result<D3d11VideoProcessorOutputView, String> {
        // SAFETY: `ID3D11VideoDevice::CreateVideoProcessorOutputView` is at vtable slot 9.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    *const D3d11VideoProcessorOutputViewDesc,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(9));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                resource.as_ptr(),
                enumerator.0.as_ptr(),
                desc,
                &mut raw,
            );
            if hr < S_OK {
                return Err(format!(
                    "CreateVideoProcessorOutputView failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(D3d11VideoProcessorOutputView)
                .ok_or_else(|| "CreateVideoProcessorOutputView returned null".into())
        }
    }
}

impl D3d11VideoContext {
    /// Configure output target rect, color spaces, source/dest stream rects, and disable auto-processing.
    pub fn configure_nv12_stream(
        &self,
        processor: &D3d11VideoProcessor,
        src_rect: &RECT,
        dst_rect: &RECT,
        in_cs: &D3d11VideoProcessorColorSpace,
        out_cs: &D3d11VideoProcessorColorSpace,
    ) {
        // SAFETY: `ID3D11VideoContext` vtable slots 13, 15, 28, 30, 31, 37 match Windows SDK d3d11.h.
        unsafe {
            let set_target = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const RECT),
            >(self.0.vtbl_slot(13));
            set_target(self.0.as_ptr(), processor.0.as_ptr(), 1, dst_rect);

            let set_out_cs = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const D3d11VideoProcessorColorSpace,
                ),
            >(self.0.vtbl_slot(15));
            set_out_cs(self.0.as_ptr(), processor.0.as_ptr(), out_cs);

            let set_in_cs = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    *const D3d11VideoProcessorColorSpace,
                ),
            >(self.0.vtbl_slot(28));
            set_in_cs(self.0.as_ptr(), processor.0.as_ptr(), 0, in_cs);

            let set_src_rect = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, u32, i32, *const RECT),
            >(self.0.vtbl_slot(30));
            set_src_rect(self.0.as_ptr(), processor.0.as_ptr(), 0, 1, src_rect);

            let set_dst_rect = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, u32, i32, *const RECT),
            >(self.0.vtbl_slot(31));
            set_dst_rect(self.0.as_ptr(), processor.0.as_ptr(), 0, 1, dst_rect);

            let set_auto = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, u32, i32),
            >(self.0.vtbl_slot(37));
            set_auto(self.0.as_ptr(), processor.0.as_ptr(), 0, 0);
        }
    }

    /// `ID3D11VideoContext::VideoProcessorBlt` (slot 53).
    pub fn video_processor_blt(
        &self,
        processor: &D3d11VideoProcessor,
        output_view: &D3d11VideoProcessorOutputView,
        input_view: &D3d11VideoProcessorInputView,
    ) -> Result<(), HResult> {
        let stream = D3d11VideoProcessorStream {
            enable: 1,
            p_input_surface: input_view.0.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `ID3D11VideoContext::VideoProcessorBlt` is at vtable slot 53.
        let hr = unsafe {
            let blt = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    *const D3d11VideoProcessorStream,
                ) -> HResult,
            >(self.0.vtbl_slot(53));
            blt(
                self.0.as_ptr(),
                processor.0.as_ptr(),
                output_view.0.as_ptr(),
                0,
                1,
                &stream,
            )
        };
        if hr >= S_OK {
            Ok(())
        } else {
            Err(hr)
        }
    }
}

impl D3dBlob {
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `ID3D10Blob::GetBufferPointer` (slot 3) and `GetBufferSize` (slot 4)
        // return a valid immutable slice owned by `self` for its lifetime.
        unsafe {
            let get_ptr = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void) -> *const u8,
            >(self.0.vtbl_slot(3));
            let get_len = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> usize>(
                self.0.vtbl_slot(4),
            );
            let ptr = get_ptr(self.0.as_ptr());
            let len = get_len(self.0.as_ptr());
            if ptr.is_null() || len == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(ptr, len)
            }
        }
    }
}

impl DxgiDevice {
    /// `IDXGIDevice::GetAdapter` (slot 7).
    pub fn get_adapter(&self) -> Result<DxgiAdapter, HResult> {
        // SAFETY: `IDXGIDevice::GetAdapter` is at vtable slot 7.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(7));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), &mut raw);
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).map(DxgiAdapter).ok_or(hr)
        }
    }
}

impl DxgiAdapter {
    /// `IDXGIAdapter::EnumOutputs` (slot 7).
    pub fn enum_output(&self, index: u32) -> Result<DxgiOutput, HResult> {
        // SAFETY: `IDXGIAdapter::EnumOutputs` is at vtable slot 7.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(7));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), index, &mut raw);
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).map(DxgiOutput).ok_or(hr)
        }
    }

    /// Enumerate outputs on this adapter and prefer the Windows primary monitor anchored at
    /// `DesktopCoordinates (left == 0, top == 0)` with `AttachedToDesktop != 0`, falling back
    /// to output `0` if none matches. Returns `(output, desktop_coordinates)`.
    pub fn select_primary_output(&self) -> Result<(DxgiOutput, RECT), HResult> {
        let mut fallback: Option<(DxgiOutput, RECT)> = None;
        for index in 0..16u32 {
            let output = match self.enum_output(index) {
                Ok(out) => out,
                Err(hr) => {
                    if index == 0 {
                        return Err(hr);
                    }
                    break;
                }
            };
            let desc = output.get_desc().unwrap_or_default();
            if is_primary_desktop_rect(desc.desktop_coordinates, desc.attached_to_desktop != 0) {
                return Ok((output, desc.desktop_coordinates));
            }
            if fallback.is_none() {
                fallback = Some((output, desc.desktop_coordinates));
            }
        }
        fallback.ok_or(DXGI_ERROR_INVALID_CALL)
    }

    /// `IDXGIObject::GetParent` (slot 6) -> `IDXGIFactory2`.
    pub fn get_parent_factory2(&self) -> Result<DxgiFactory2, HResult> {
        // SAFETY: `IDXGIObject::GetParent` is at vtable slot 6.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(6));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), &IID_IDXGIFACTORY2, &mut raw);
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).map(DxgiFactory2).ok_or(hr)
        }
    }
}

impl DxgiAdapter1 {
    /// `IDXGIAdapter1::GetDesc1` (slot 10).
    pub fn get_desc1(&self) -> Result<DxgiAdapterDesc1, HResult> {
        let mut desc = DxgiAdapterDesc1::default();
        // SAFETY: `IDXGIAdapter1::GetDesc1` is at vtable slot 10.
        let hr = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> HResult,
            >(self.0.vtbl_slot(10));
            f(self.0.as_ptr(), &mut desc)
        };
        if hr >= S_OK {
            Ok(desc)
        } else {
            Err(hr)
        }
    }
}

impl DxgiFactory1 {
    /// `IDXGIFactory1::EnumAdapters1` (slot 12).
    pub fn enum_adapter1(&self, index: u32) -> Result<DxgiAdapter1, HResult> {
        // SAFETY: `IDXGIFactory1::EnumAdapters1` is at vtable slot 12.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(12));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), index, &mut raw);
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).map(DxgiAdapter1).ok_or(hr)
        }
    }
}

impl DxgiFactory2 {
    /// `IDXGIFactory::MakeWindowAssociation` (slot 8).
    ///
    /// # Safety
    /// `hwnd` must be a valid Win32 window handle belonging to the current process.
    pub unsafe fn make_window_association(&self, hwnd: HWND, flags: u32) {
        // SAFETY: `IDXGIFactory::MakeWindowAssociation` is at vtable slot 8; caller guarantees `hwnd` is valid.
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut c_void, HWND, u32) -> HResult,
        >(self.0.vtbl_slot(8));
        let _ = f(self.0.as_ptr(), hwnd, flags);
    }

    /// `IDXGIFactory2::CreateSwapChainForHwnd` (slot 15), querying `IDXGISwapChain3`.
    ///
    /// # Safety
    /// `hwnd` must be a valid Win32 window handle belonging to the current process.
    pub unsafe fn create_swap_chain_for_hwnd(
        &self,
        device: &D3d11Device,
        hwnd: HWND,
        desc: &DxgiSwapChainDesc1,
    ) -> Result<DxgiSwapChain3, HResult> {
        // SAFETY: `IDXGIFactory2::CreateSwapChainForHwnd` is at vtable slot 15; caller guarantees `hwnd` is valid.
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                HWND,
                *const DxgiSwapChainDesc1,
                *const c_void,
                *mut c_void,
                *mut *mut c_void,
            ) -> HResult,
        >(self.0.vtbl_slot(15));
        let mut raw: *mut c_void = null_mut();
        let hr = f(
            self.0.as_ptr(),
            device.as_ptr(),
            hwnd,
            desc,
            null(),
            null_mut(),
            &mut raw,
        );
        if hr < S_OK {
            return Err(hr);
        }
        let sc1 = Unknown::from_raw(raw).ok_or(hr)?;
        sc1.query_interface(&IID_IDXGISWAPCHAIN3)
            .map(DxgiSwapChain3)
    }
}

impl DxgiOutput {
    /// `IDXGIOutput::GetDesc` (slot 7) reading `DesktopCoordinates` and monitor attachment status.
    pub fn get_desc(&self) -> Result<DxgiOutputDesc, HResult> {
        let mut desc = DxgiOutputDesc::default();
        // SAFETY: `IDXGIOutput::GetDesc` is at vtable slot 7.
        let hr = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut DxgiOutputDesc) -> HResult,
            >(self.0.vtbl_slot(7));
            f(self.0.as_ptr(), &mut desc)
        };
        if hr >= S_OK {
            Ok(desc)
        } else {
            Err(hr)
        }
    }

    pub fn query_output1(&self) -> Result<DxgiOutput1, HResult> {
        self.0.query_interface(&IID_IDXGIOUTPUT1).map(DxgiOutput1)
    }

    pub fn query_output5(&self) -> Option<DxgiOutput5> {
        self.0
            .query_interface(&IID_IDXGIOUTPUT5)
            .ok()
            .map(DxgiOutput5)
    }
}

impl DxgiOutput1 {
    /// `IDXGIOutput1::DuplicateOutput` (slot 22).
    pub fn duplicate_output(&self, device: &D3d11Device) -> Result<DxgiDuplication, HResult> {
        // SAFETY: `IDXGIOutput1::DuplicateOutput` is at vtable slot 22.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> HResult,
            >(self.0.vtbl_slot(22));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), device.as_ptr(), &mut raw);
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).map(DxgiDuplication).ok_or(hr)
        }
    }
}

impl DxgiOutput5 {
    /// `IDXGIOutput5::DuplicateOutput1` (slot 26) supporting SDR + HDR10/FP16 surfaces.
    pub fn duplicate_output1(
        &self,
        device: &D3d11Device,
        formats: &[u32],
    ) -> Result<DxgiDuplication, HResult> {
        // SAFETY: `IDXGIOutput5::DuplicateOutput1` is at vtable slot 26.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    *const u32,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(26));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.0.as_ptr(),
                device.as_ptr(),
                0,
                formats.len() as u32,
                formats.as_ptr(),
                &mut raw,
            );
            if hr < S_OK {
                return Err(hr);
            }
            Unknown::from_raw(raw).map(DxgiDuplication).ok_or(hr)
        }
    }
}

/// RAII guard for an acquired DXGI Desktop Duplication frame; calls `ReleaseFrame` on drop.
pub struct DuplicationFrameGuard<'a> {
    duplication: &'a DxgiDuplication,
    desktop_resource: Option<Unknown>,
}

impl DuplicationFrameGuard<'_> {
    /// Query the acquired desktop resource for `ID3D11Texture2D`.
    pub fn texture2d(&self) -> Result<D3d11Texture2D, HResult> {
        let res = self
            .desktop_resource
            .as_ref()
            .ok_or(DXGI_ERROR_INVALID_CALL)?;
        res.query_interface(&IID_ID3D11TEXTURE2D)
            .map(D3d11Texture2D)
    }
}

impl Drop for DuplicationFrameGuard<'_> {
    fn drop(&mut self) {
        // Drop the acquired desktop resource COM ref before calling ReleaseFrame.
        self.desktop_resource = None;
        // SAFETY: `IDXGIOutputDuplication::ReleaseFrame` is at vtable slot 14.
        unsafe {
            let release_frame = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void) -> HResult,
            >(self.duplication.0.vtbl_slot(14));
            let _ = release_frame(self.duplication.0.as_ptr());
        }
    }
}

impl DxgiDuplication {
    /// `IDXGIOutputDuplication::AcquireNextFrame` (slot 8).
    /// Returns `Ok(None)` on `DXGI_ERROR_WAIT_TIMEOUT`.
    pub fn acquire_next_frame(
        &self,
        timeout_ms: u32,
    ) -> Result<Option<DuplicationFrameGuard<'_>>, HResult> {
        let mut frame_info = DxgiOutduplFrameInfo::default();
        let mut desktop_res_raw: *mut c_void = null_mut();
        // SAFETY: `IDXGIOutputDuplication::AcquireNextFrame` is at vtable slot 8.
        let hr = unsafe {
            let acquire = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    *mut DxgiOutduplFrameInfo,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(8));
            acquire(
                self.0.as_ptr(),
                timeout_ms,
                &mut frame_info,
                &mut desktop_res_raw,
            )
        };
        if hr == DXGI_ERROR_WAIT_TIMEOUT {
            return Ok(None);
        }
        if hr < S_OK {
            return Err(hr);
        }
        let guard = DuplicationFrameGuard {
            duplication: self,
            desktop_resource: Unknown::from_raw(desktop_res_raw),
        };
        if guard.desktop_resource.is_none() {
            return Err(DXGI_ERROR_INVALID_CALL);
        }
        Ok(Some(guard))
    }
}

impl DxgiSwapChain3 {
    /// `IDXGISwapChain2::SetMaximumFrameLatency` (slot 31).
    pub fn set_maximum_frame_latency(&self, max_latency: u32) {
        // SAFETY: `IDXGISwapChain2::SetMaximumFrameLatency` is at vtable slot 31.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32) -> HResult,
            >(self.0.vtbl_slot(31));
            let _ = f(self.0.as_ptr(), max_latency);
        }
    }

    /// `IDXGISwapChain2::GetFrameLatencyWaitableObject` (slot 33).
    pub fn get_frame_latency_waitable_object(&self) -> *mut c_void {
        // SAFETY: `IDXGISwapChain2::GetFrameLatencyWaitableObject` is at vtable slot 33.
        unsafe {
            let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> *mut c_void>(
                self.0.vtbl_slot(33),
            );
            f(self.0.as_ptr())
        }
    }

    /// `IDXGISwapChain::GetBuffer(0)` (slot 9) -> `ID3D11Texture2D`.
    pub fn get_backbuffer_texture(&self) -> Result<D3d11Texture2D, String> {
        // SAFETY: `IDXGISwapChain::GetBuffer` is at vtable slot 9.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    *const Guid,
                    *mut *mut c_void,
                ) -> HResult,
            >(self.0.vtbl_slot(9));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.0.as_ptr(), 0, &IID_ID3D11TEXTURE2D, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "SwapChain::GetBuffer(0) failed: 0x{:08X}",
                    hr as u32
                ));
            }
            Unknown::from_raw(raw)
                .map(D3d11Texture2D)
                .ok_or_else(|| "GetBuffer(0) returned null".into())
        }
    }

    /// `IDXGISwapChain::ResizeBuffers` (slot 13).
    /// Caller MUST drop all back-buffer RTV references before invoking this!
    pub fn resize_buffers(
        &self,
        buffer_count: u32,
        width: u32,
        height: u32,
        format: u32,
        flags: u32,
    ) -> Result<(), HResult> {
        // SAFETY: `IDXGISwapChain::ResizeBuffers` is at vtable slot 13.
        let hr = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> HResult,
            >(self.0.vtbl_slot(13));
            f(self.0.as_ptr(), buffer_count, width, height, format, flags)
        };
        if hr >= S_OK {
            Ok(())
        } else {
            Err(hr)
        }
    }

    /// `IDXGISwapChain::Present` (slot 8).
    pub fn present(&self, sync_interval: u32, flags: u32) {
        // SAFETY: `IDXGISwapChain::Present` is at vtable slot 8.
        unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32) -> HResult,
            >(self.0.vtbl_slot(8));
            let _ = f(self.0.as_ptr(), sync_interval, flags);
        }
    }
}

// =============================================================================
// Shared Free Helpers
// =============================================================================

/// Create a hardware D3D11 device with caller-specified `flags`.
pub fn create_d3d11_device(flags: u32) -> Result<(D3d11Device, D3d11Context), String> {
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

    // SAFETY: `D3D11CreateDevice` writes COM interface pointers on success.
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
        // SAFETY: Same valid `D3D11CreateDevice` call with shorter feature-level slice.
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
        return Err(format!("D3D11CreateDevice failed: 0x{:08X}", hr as u32));
    }

    let device = Unknown::from_raw(device_raw)
        .map(D3d11Device)
        .ok_or("D3D11CreateDevice returned null device")?;
    let context = Unknown::from_raw(context_raw)
        .map(D3d11Context)
        .ok_or("D3D11CreateDevice returned null context")?;
    Ok((device, context))
}

/// Create a hardware D3D11 device with `BGRA_SUPPORT | VIDEO_SUPPORT` and multithread protection enabled.
pub fn create_d3d11_video_device() -> Result<(D3d11Device, D3d11Context), String> {
    let (device, context) =
        create_d3d11_device(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT)?;
    device.enable_multithread_protection();
    Ok((device, context))
}

/// Create an `ID3D11Texture2D` (vtable slot 5 on `ID3D11Device`).
pub fn create_d3d11_texture2d(
    device: &D3d11Device,
    desc: &D3d11Texture2dDesc,
    init_data: Option<&[u8]>,
) -> Result<D3d11Texture2D, String> {
    let sub_data = init_data.map(|bytes| D3d11SubresourceData {
        p_sys_mem: bytes.as_ptr().cast(),
        sys_mem_pitch: desc.width,
        sys_mem_slice_pitch: 0,
    });
    // SAFETY: `ID3D11Device::CreateTexture2D` is at vtable slot 5.
    unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(
                *mut c_void,
                *const D3d11Texture2dDesc,
                *const D3d11SubresourceData,
                *mut *mut c_void,
            ) -> HResult,
        >(device.0.vtbl_slot(5));
        let mut raw: *mut c_void = null_mut();
        let hr = f(
            device.as_ptr(),
            desc,
            sub_data.as_ref().map_or(null(), |d| d as *const _),
            &mut raw,
        );
        if hr < S_OK {
            return Err(format!(
                "ID3D11Device::CreateTexture2D failed: 0x{:08X}",
                hr as u32
            ));
        }
        Unknown::from_raw(raw)
            .map(D3d11Texture2D)
            .ok_or_else(|| "CreateTexture2D returned null".into())
    }
}

/// Create an `IDXGIFactory1` via dynamically loaded `CreateDXGIFactory1`.
pub fn create_dxgi_factory1() -> Result<DxgiFactory1, String> {
    let create_factory = load_create_dxgi_factory1()?;
    let mut factory_raw: *mut c_void = null_mut();
    // SAFETY: `CreateDXGIFactory1` populates `factory_raw` with an owned COM pointer on success.
    let hr = unsafe { create_factory(&IID_IDXGIFACTORY1, &mut factory_raw) };
    if hr < S_OK {
        return Err(format!("CreateDXGIFactory1 failed: 0x{:08X}", hr as u32));
    }
    Unknown::from_raw(factory_raw)
        .map(DxgiFactory1)
        .ok_or_else(|| "CreateDXGIFactory1 returned null".into())
}

/// Compile an HLSL shader entrypoint via dynamically loaded `d3dcompiler_47.dll`.
pub fn compile_hlsl(
    src: &str,
    source_name_nul: &[u8],
    entry_nul: &[u8],
    target_nul: &[u8],
) -> Result<D3dBlob, String> {
    let d3d_compile = load_d3d_compile()?;
    let mut blob_raw: *mut c_void = null_mut();
    let mut err_raw: *mut c_void = null_mut();
    // SAFETY: All name/entry/target pointers are null-terminated ASCII slices and `src` is valid for `src.len()`.
    let hr = unsafe {
        d3d_compile(
            src.as_ptr().cast(),
            src.len(),
            source_name_nul.as_ptr(),
            null(),
            null(),
            entry_nul.as_ptr(),
            target_nul.as_ptr(),
            0,
            0,
            &mut blob_raw,
            &mut err_raw,
        )
    };
    let _err_blob = Unknown::from_raw(err_raw);
    if hr < S_OK {
        return Err(format!("D3DCompile failed: 0x{:08X}", hr as u32));
    }
    Unknown::from_raw(blob_raw)
        .map(D3dBlob)
        .ok_or_else(|| "D3DCompile returned null shader blob".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dxgi_output_desc_abi_layout_and_primary_rect_detection() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<DxgiOutputDesc>(), 96);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::size_of::<DxgiOutputDesc>(), 92);

        let primary = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        let left_secondary = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let right_secondary = RECT {
            left: 2560,
            top: 0,
            right: 4480,
            bottom: 1080,
        };

        assert!(is_primary_desktop_rect(primary, true));
        assert!(!is_primary_desktop_rect(primary, false));
        assert!(!is_primary_desktop_rect(left_secondary, true));
        assert!(!is_primary_desktop_rect(right_secondary, true));
    }
}

//! `OnceLock` dynamic DLL loaders for `d3d11.dll`, `dxgi.dll`, `ole32.dll`, `mfplat.dll`,
//! and `d3dcompiler_47.dll`.
//!
//! Zero link-time dependency on `.lib` import libraries ensures clean compilation under both
//! `x86_64-pc-windows-gnu` (MinGW) and MSVC.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

use super::mf::MftRegisterTypeInfo;
use super::unknown::{Guid, HResult};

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
pub type CoCreateInstanceFn = unsafe extern "system" fn(
    rclsid: *const Guid,
    p_unk_outer: *mut c_void,
    dw_cls_context: u32,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HResult;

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
    pub co_create_instance: CoCreateInstanceFn,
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

/// Resolve a null-terminated exported symbol from a loaded DLL module.
///
/// # Safety
/// `module` must be a valid loaded module handle, `name` must be null-terminated,
/// and `T` must match the symbol's exact ABI function pointer signature.
unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> Result<T, String> {
    // SAFETY: Caller guarantees `module` is valid and `name` is null-terminated.
    let proc = GetProcAddress(module, name.as_ptr());
    match proc {
        Some(fp) => Ok(std::mem::transmute_copy::<
            unsafe extern "system" fn() -> isize,
            T,
        >(&fp)),
        None => Err(format!(
            "GetProcAddress({}) returned null",
            String::from_utf8_lossy(&name[..name.len().saturating_sub(1)])
        )),
    }
}

pub fn load_d3d11_create_device() -> Result<D3d11CreateDeviceFn, String> {
    D3D11_CREATE_DEVICE
        .get_or_init(|| {
            // SAFETY: Loading standard system DLL `d3d11.dll` and resolving `D3D11CreateDevice`.
            unsafe {
                let m = LoadLibraryA(c"d3d11.dll".as_ptr().cast());
                if m.is_null() {
                    return Err("LoadLibraryA(\"d3d11.dll\") failed".into());
                }
                load_sym(m, b"D3D11CreateDevice\0")
            }
        })
        .clone()
}

pub fn load_create_dxgi_factory1() -> Result<CreateDxgiFactory1Fn, String> {
    CREATE_DXGI_FACTORY1
        .get_or_init(|| {
            // SAFETY: Loading standard system DLL `dxgi.dll` and resolving `CreateDXGIFactory1`.
            unsafe {
                let m = LoadLibraryA(c"dxgi.dll".as_ptr().cast());
                if m.is_null() {
                    return Err("LoadLibraryA(\"dxgi.dll\") failed".into());
                }
                load_sym(m, b"CreateDXGIFactory1\0")
            }
        })
        .clone()
}

pub fn load_ole32() -> Result<&'static Ole32Api, String> {
    OLE32_API
        .get_or_init(|| {
            // SAFETY: Loading standard system DLL `ole32.dll` and resolving COM entry points.
            unsafe {
                let m = LoadLibraryA(c"ole32.dll".as_ptr().cast());
                if m.is_null() {
                    return Err("LoadLibraryA(\"ole32.dll\") failed".into());
                }
                Ok(Ole32Api {
                    co_initialize_ex: load_sym(m, b"CoInitializeEx\0")?,
                    co_uninitialize: load_sym(m, b"CoUninitialize\0")?,
                    co_task_mem_free: load_sym(m, b"CoTaskMemFree\0")?,
                    co_create_instance: load_sym(m, b"CoCreateInstance\0")?,
                })
            }
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn load_mfplat() -> Result<&'static MfPlatApi, String> {
    MFPLAT_API
        .get_or_init(|| {
            // SAFETY: Loading standard system DLL `mfplat.dll` and resolving MF entry points.
            unsafe {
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
            }
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub fn load_d3d_compile() -> Result<D3dCompileFn, String> {
    D3D_COMPILE
        .get_or_init(|| {
            // SAFETY: Loading `d3dcompiler_47.dll` and resolving `D3DCompile`.
            unsafe {
                let m = LoadLibraryA(c"d3dcompiler_47.dll".as_ptr().cast());
                if m.is_null() {
                    return Err("LoadLibraryA(\"d3dcompiler_47.dll\") failed".into());
                }
                load_sym(m, b"D3DCompile\0")
            }
        })
        .clone()
}

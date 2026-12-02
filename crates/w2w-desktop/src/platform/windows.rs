//! Windows ultra-low-latency screen capture (DXGI Desktop Duplication + Fast GDI `CreateDIBSection` fallback)
//! and input injection (`SendInput`).

use std::ffi::c_void;
use std::mem::{size_of, transmute};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use w2w_proto::{
    hid_usage_to_win_scancode, AndroidNavButton, GamingInputPacket, KeyState6Kro, PointerAction,
};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplaySettingsW,
    GdiFlush, GetDC, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DEVMODEW,
    DIB_RGB_COLORS, ENUM_CURRENT_SETTINGS, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_CONTROL, VK_ESCAPE,
    VK_LEFT, VK_LWIN, VK_MENU, VK_SHIFT, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::{
    CaptureOutcome, InputInjector, PixelFormat, PlatformError, ScreenCapturer, ScreenFrame,
    MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT,
};
use crate::logger::{log_info, log_warn};

// =============================================================================
// Pure-Rust COM / D3D11 / DXGI Desktop Duplication Bindings (MinGW GNU & MSVC)
// =============================================================================

type HResult = i32;

const S_OK: HResult = 0;
const DXGI_ERROR_INVALID_CALL: HResult = 0x887A_0001u32 as i32;
const DXGI_ERROR_ACCESS_LOST: HResult = 0x887A_0026u32 as i32;
const DXGI_ERROR_WAIT_TIMEOUT: HResult = 0x887A_0027u32 as i32;

const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D11_CREATE_DEVICE_BGRA_SUPPORT: u32 = 0x20;
const D3D11_SDK_VERSION: u32 = 7;
const D3D11_USAGE_STAGING: u32 = 3;
const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
const D3D11_MAP_READ: u32 = 1;

const D3D_FEATURE_LEVEL_11_0: u32 = 0xB000;
const D3D_FEATURE_LEVEL_10_1: u32 = 0xA100;
const D3D_FEATURE_LEVEL_10_0: u32 = 0xA000;

const DXGI_FORMAT_R8G8B8A8_UNORM: u32 = 28;
const DXGI_FORMAT_B8G8R8A8_UNORM: u32 = 87;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const IID_IDXGIDEVICE: Guid = Guid {
    data1: 0x54ec_77fa,
    data2: 0x1377,
    data3: 0x44e6,
    data4: [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
};

const IID_IDXGIOUTPUT1: Guid = Guid {
    data1: 0x00cd_dea8,
    data2: 0x939b,
    data3: 0x4b83,
    data4: [0xa3, 0x40, 0xa6, 0x85, 0x22, 0x66, 0x66, 0xcc],
};

const IID_ID3D11TEXTURE2D: Guid = Guid {
    data1: 0x6f15_aaf2,
    data2: 0xd208,
    data3: 0x4e89,
    data4: [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DxgiSampleDesc {
    count: u32,
    quality: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11Texture2dDesc {
    width: u32,
    height: u32,
    mip_levels: u32,
    array_size: u32,
    format: u32,
    sample_desc: DxgiSampleDesc,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11MappedSubresource {
    p_data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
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
struct DxgiOutduplPointerPosition {
    position_x: i32,
    position_y: i32,
    visible: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DxgiOutduplFrameInfo {
    last_present_time: i64,
    last_mouse_update_time: i64,
    accumulated_frames: u32,
    rects_coalesced: i32,
    protected_content_masked_out: i32,
    pointer_position: DxgiOutduplPointerPosition,
    total_metadata_buffer_size: u32,
    pointer_shape_buffer_size: u32,
}

type D3d11CreateDeviceFn = unsafe extern "system" fn(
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

static D3D11_CREATE_DEVICE: OnceLock<Result<D3d11CreateDeviceFn, String>> = OnceLock::new();

fn load_d3d11_create_device() -> Result<D3d11CreateDeviceFn, String> {
    D3D11_CREATE_DEVICE
        .get_or_init(|| unsafe {
            let module = LoadLibraryA(c"d3d11.dll".as_ptr().cast());
            if module.is_null() {
                return Err("LoadLibraryA(\"d3d11.dll\") returned null".into());
            }
            let proc = GetProcAddress(module, c"D3D11CreateDevice".as_ptr().cast());
            match proc {
                Some(fp) => Ok(transmute::<unsafe extern "system" fn() -> isize, D3d11CreateDeviceFn>(fp)),
                None => Err("GetProcAddress(\"D3D11CreateDevice\") returned null".into()),
            }
        })
        .clone()
}

/// Safe RAII wrapper around a raw COM interface pointer.
struct ComPtr {
    ptr: *mut c_void,
}

impl ComPtr {
    fn from_raw(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self { ptr })
        }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.ptr
    }

    #[inline]
    unsafe fn vtbl_slot(&self, index: usize) -> *const c_void {
        let vtbl = *(self.ptr as *const *const *const c_void);
        *vtbl.add(index)
    }

    fn query_interface(&self, iid: &Guid) -> Result<ComPtr, HResult> {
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

// COM objects inside DxgiScreenCapturer are exclusively owned and accessed by one capture thread.
unsafe impl Send for ComPtr {}

// =============================================================================
// DXGI Desktop Duplication Capturer (120 FPS capable, ~0% idle CPU)
// =============================================================================

/// Hardware-accelerated DXGI 1.2 Desktop Duplication screen capturer.
pub struct DxgiScreenCapturer {
    device: ComPtr,
    context: ComPtr,
    output1: ComPtr,
    duplication: ComPtr,
    staging: Option<ComPtr>,
    staging_w: u32,
    staging_h: u32,
    staging_fmt: u32,
    reusable_pixels: Vec<u8>,
}

impl DxgiScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        let create_device = load_d3d11_create_device().map_err(PlatformError::CaptureFailed)?;
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];

        let mut device_raw: *mut c_void = null_mut();
        let mut context_raw: *mut c_void = null_mut();
        let mut chosen_level: u32 = 0;

        let hr = unsafe {
            create_device(
                null_mut(),
                D3D_DRIVER_TYPE_HARDWARE,
                null_mut(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                feature_levels.as_ptr(),
                feature_levels.len() as u32,
                D3D11_SDK_VERSION,
                &mut device_raw,
                &mut chosen_level,
                &mut context_raw,
            )
        };
        if hr < S_OK {
            return Err(PlatformError::CaptureFailed(format!(
                "D3D11CreateDevice failed: HRESULT 0x{:08X}",
                hr as u32
            )));
        }

        let device = ComPtr::from_raw(device_raw)
            .ok_or_else(|| PlatformError::CaptureFailed("D3D11CreateDevice returned null device".into()))?;
        let context = ComPtr::from_raw(context_raw)
            .ok_or_else(|| PlatformError::CaptureFailed("D3D11CreateDevice returned null context".into()))?;

        // ID3D11Device -> IDXGIDevice
        let dxgi_device = device.query_interface(&IID_IDXGIDEVICE).map_err(|hr| {
            PlatformError::CaptureFailed(format!("QI IDXGIDevice failed: 0x{:08X}", hr as u32))
        })?;

        // IDXGIDevice::GetAdapter (slot 7) -> IDXGIAdapter
        let adapter = unsafe {
            let get_adapter: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
                transmute(dxgi_device.vtbl_slot(7));
            let mut adapter_raw: *mut c_void = null_mut();
            let hr = get_adapter(dxgi_device.as_ptr(), &mut adapter_raw);
            if hr < S_OK {
                return Err(PlatformError::CaptureFailed(format!(
                    "IDXGIDevice::GetAdapter failed: 0x{:08X}",
                    hr as u32
                )));
            }
            ComPtr::from_raw(adapter_raw)
                .ok_or_else(|| PlatformError::CaptureFailed("GetAdapter returned null".into()))?
        };

        // IDXGIAdapter::EnumOutputs(0) (slot 7) -> IDXGIOutput
        let output = unsafe {
            let enum_outputs: unsafe extern "system" fn(
                *mut c_void,
                u32,
                *mut *mut c_void,
            ) -> HResult = transmute(adapter.vtbl_slot(7));
            let mut output_raw: *mut c_void = null_mut();
            let hr = enum_outputs(adapter.as_ptr(), 0, &mut output_raw);
            if hr < S_OK {
                return Err(PlatformError::DisplayUnavailable(format!(
                    "IDXGIAdapter::EnumOutputs(0) failed: 0x{:08X}",
                    hr as u32
                )));
            }
            ComPtr::from_raw(output_raw)
                .ok_or_else(|| PlatformError::DisplayUnavailable("EnumOutputs(0) returned null".into()))?
        };

        // IDXGIOutput -> IDXGIOutput1
        let output1 = output.query_interface(&IID_IDXGIOUTPUT1).map_err(|hr| {
            PlatformError::CaptureFailed(format!("QI IDXGIOutput1 failed: 0x{:08X}", hr as u32))
        })?;

        let duplication = Self::create_duplication(&output1, &device)?;

        Ok(Self {
            device,
            context,
            output1,
            duplication,
            staging: None,
            staging_w: 0,
            staging_h: 0,
            staging_fmt: 0,
            reusable_pixels: Vec::new(),
        })
    }

    fn create_duplication(output1: &ComPtr, device: &ComPtr) -> Result<ComPtr, PlatformError> {
        // IDXGIOutput1::DuplicateOutput (slot 22)
        unsafe {
            let duplicate_output: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut *mut c_void,
            ) -> HResult = transmute(output1.vtbl_slot(22));
            let mut dupl_raw: *mut c_void = null_mut();
            let hr = duplicate_output(output1.as_ptr(), device.as_ptr(), &mut dupl_raw);
            if hr < S_OK {
                return Err(PlatformError::CaptureFailed(format!(
                    "IDXGIOutput1::DuplicateOutput failed: 0x{:08X}",
                    hr as u32
                )));
            }
            ComPtr::from_raw(dupl_raw)
                .ok_or_else(|| PlatformError::CaptureFailed("DuplicateOutput returned null".into()))
        }
    }

    fn reinit_duplication(&mut self) -> Result<(), PlatformError> {
        self.staging = None;
        self.staging_w = 0;
        self.staging_h = 0;
        self.staging_fmt = 0;
        // Drop old duplication before recreating to avoid DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.
        let new_dupl = Self::create_duplication(&self.output1, &self.device)?;
        self.duplication = new_dupl;
        Ok(())
    }

    fn ensure_staging(
        &mut self,
        width: u32,
        height: u32,
        format: u32,
    ) -> Result<(), PlatformError> {
        if self.staging.is_some()
            && self.staging_w == width
            && self.staging_h == height
            && self.staging_fmt == format
        {
            return Ok(());
        }

        let desc = D3d11Texture2dDesc {
            width,
            height,
            mip_levels: 1,
            array_size: 1,
            format,
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            usage: D3D11_USAGE_STAGING,
            bind_flags: 0,
            cpu_access_flags: D3D11_CPU_ACCESS_READ,
            misc_flags: 0,
        };

        // ID3D11Device::CreateTexture2D (slot 5)
        let tex = unsafe {
            let create_tex: unsafe extern "system" fn(
                *mut c_void,
                *const D3d11Texture2dDesc,
                *const c_void,
                *mut *mut c_void,
            ) -> HResult = transmute(self.device.vtbl_slot(5));
            let mut tex_raw: *mut c_void = null_mut();
            let hr = create_tex(self.device.as_ptr(), &desc, null(), &mut tex_raw);
            if hr < S_OK {
                return Err(PlatformError::CaptureFailed(format!(
                    "ID3D11Device::CreateTexture2D(staging) failed: 0x{:08X}",
                    hr as u32
                )));
            }
            ComPtr::from_raw(tex_raw)
                .ok_or_else(|| PlatformError::CaptureFailed("CreateTexture2D returned null".into()))?
        };

        self.staging = Some(tex);
        self.staging_w = width;
        self.staging_h = height;
        self.staging_fmt = format;
        self.reusable_pixels
            .resize((width as usize) * (height as usize) * 4, 0);
        Ok(())
    }

    fn acquire_once(&mut self, timeout_ms: u32) -> Result<CaptureOutcome, (HResult, String)> {
        let mut frame_info = DxgiOutduplFrameInfo::default();
        let mut desktop_res_raw: *mut c_void = null_mut();

        // IDXGIOutputDuplication::AcquireNextFrame (slot 8)
        let hr = unsafe {
            let acquire: unsafe extern "system" fn(
                *mut c_void,
                u32,
                *mut DxgiOutduplFrameInfo,
                *mut *mut c_void,
            ) -> HResult = transmute(self.duplication.vtbl_slot(8));
            acquire(
                self.duplication.as_ptr(),
                timeout_ms,
                &mut frame_info,
                &mut desktop_res_raw,
            )
        };

        if hr == DXGI_ERROR_WAIT_TIMEOUT {
            return Ok(CaptureOutcome::Unchanged);
        }
        if hr < S_OK {
            return Err((
                hr,
                format!("DXGI AcquireNextFrame failed: 0x{:08X}", hr as u32),
            ));
        }

        // Guard ensuring ReleaseFrame (slot 14) is ALWAYS invoked on every exit path!
        // Safety: `self.duplication` lives for the entire duration of `acquire_once`.
        struct ReleaseFrameGuard(*mut c_void);
        impl Drop for ReleaseFrameGuard {
            fn drop(&mut self) {
                unsafe {
                    let vtbl = *(self.0 as *const *const *const c_void);
                    let release_frame: unsafe extern "system" fn(*mut c_void) -> HResult =
                        transmute(*vtbl.add(14));
                    let _ = release_frame(self.0);
                }
            }
        }
        let _release_guard = ReleaseFrameGuard(self.duplication.as_ptr());

        let desktop_res = ComPtr::from_raw(desktop_res_raw)
            .ok_or((hr, "AcquireNextFrame returned null resource".to_string()))?;

        let src_tex = desktop_res.query_interface(&IID_ID3D11TEXTURE2D).map_err(|e| {
            (e, format!("QI ID3D11Texture2D failed: 0x{:08X}", e as u32))
        })?;

        // ID3D11Texture2D::GetDesc (slot 10)
        let mut desc = D3d11Texture2dDesc::default();
        unsafe {
            let get_desc: unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc) =
                transmute(src_tex.vtbl_slot(10));
            get_desc(src_tex.as_ptr(), &mut desc);
        }

        if desc.width == 0 || desc.height == 0 {
            return Err((
                DXGI_ERROR_INVALID_CALL,
                "DXGI texture has zero dimensions".to_string(),
            ));
        }

        let pixel_format = match desc.format {
            DXGI_FORMAT_B8G8R8A8_UNORM => PixelFormat::Bgra,
            DXGI_FORMAT_R8G8B8A8_UNORM => PixelFormat::Rgba,
            other => {
                return Err((
                    DXGI_ERROR_INVALID_CALL,
                    format!("Unsupported DXGI pixel format {other}"),
                ));
            }
        };

        self.ensure_staging(desc.width, desc.height, desc.format)
            .map_err(|e| (DXGI_ERROR_INVALID_CALL, e.to_string()))?;

        let staging = self.staging.as_ref().expect("staging texture initialized");

        // ID3D11DeviceContext::CopyResource (slot 47)
        unsafe {
            let copy_resource: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) =
                transmute(self.context.vtbl_slot(47));
            copy_resource(self.context.as_ptr(), staging.as_ptr(), src_tex.as_ptr());
        }

        // ID3D11DeviceContext::Map (slot 14)
        let mut mapped = D3d11MappedSubresource::default();
        let map_hr = unsafe {
            let map_fn: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                u32,
                u32,
                *mut D3d11MappedSubresource,
            ) -> HResult = transmute(self.context.vtbl_slot(14));
            map_fn(
                self.context.as_ptr(),
                staging.as_ptr(),
                0,
                D3D11_MAP_READ,
                0,
                &mut mapped,
            )
        };
        if map_hr < S_OK || mapped.p_data.is_null() {
            return Err((
                map_hr,
                format!("ID3D11DeviceContext::Map failed: 0x{:08X}", map_hr as u32),
            ));
        }

        let w = desc.width as usize;
        let h = desc.height as usize;
        let row_bytes = w * 4;
        let pitch = mapped.row_pitch as usize;

        if pitch < row_bytes {
            unsafe {
                let unmap: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) =
                    transmute(self.context.vtbl_slot(15));
                unmap(self.context.as_ptr(), staging.as_ptr(), 0);
            }
            return Err((
                DXGI_ERROR_INVALID_CALL,
                format!("DXGI row pitch ({pitch}) < row bytes ({row_bytes})"),
            ));
        }

        // Copy tightly packed BGRA/RGBA rows into reusable buffer.
        self.reusable_pixels.resize(row_bytes * h, 0);
        unsafe {
            let src_base = mapped.p_data as *const u8;
            if pitch == row_bytes {
                std::ptr::copy_nonoverlapping(
                    src_base,
                    self.reusable_pixels.as_mut_ptr(),
                    row_bytes * h,
                );
            } else {
                for y in 0..h {
                    let src_row = src_base.add(y * pitch);
                    let dst_row = self.reusable_pixels.as_mut_ptr().add(y * row_bytes);
                    std::ptr::copy_nonoverlapping(src_row, dst_row, row_bytes);
                }
            }

            // ID3D11DeviceContext::Unmap (slot 15)
            let unmap: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) =
                transmute(self.context.vtbl_slot(15));
            unmap(self.context.as_ptr(), staging.as_ptr(), 0);
        }

        let frame = ScreenFrame::new_with_format(
            desc.width,
            desc.height,
            pixel_format,
            self.reusable_pixels.clone(),
        )
        .map_err(|e| (DXGI_ERROR_INVALID_CALL, e.to_string()))?;

        Ok(CaptureOutcome::Frame(frame))
    }

    pub fn capture_if_changed_timeout(
        &mut self,
        timeout_ms: u32,
    ) -> Result<CaptureOutcome, PlatformError> {
        match self.acquire_once(timeout_ms) {
            Ok(outcome) => Ok(outcome),
            Err((hr, msg))
                if hr == DXGI_ERROR_ACCESS_LOST || hr == DXGI_ERROR_INVALID_CALL =>
            {
                log_warn(
                    "capture",
                    format!("DXGI duplication lost ({msg}); attempting clean re-init"),
                );
                self.reinit_duplication()?;
                self.acquire_once(16)
                    .map_err(|(_, retry_msg)| PlatformError::CaptureFailed(retry_msg))
            }
            Err((_, msg)) => Err(PlatformError::CaptureFailed(msg)),
        }
    }
}

impl ScreenCapturer for DxgiScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        match self.capture_if_changed_timeout(50)? {
            CaptureOutcome::Frame(frame) => Ok(frame),
            CaptureOutcome::Unchanged => {
                if !self.reusable_pixels.is_empty() && self.staging_w > 0 && self.staging_h > 0 {
                    let fmt = if self.staging_fmt == DXGI_FORMAT_R8G8B8A8_UNORM {
                        PixelFormat::Rgba
                    } else {
                        PixelFormat::Bgra
                    };
                    ScreenFrame::new_with_format(
                        self.staging_w,
                        self.staging_h,
                        fmt,
                        self.reusable_pixels.clone(),
                    )
                } else {
                    Err(PlatformError::CaptureFailed(
                        "DXGI timed out before first frame arrived".into(),
                    ))
                }
            }
        }
    }

    fn capture_frame_if_changed(&mut self) -> Result<CaptureOutcome, PlatformError> {
        self.capture_if_changed_timeout(4)
    }

    fn backend_name(&self) -> &'static str {
        "win32-dxgi"
    }
}

// =============================================================================
// Fast GDI CreateDIBSection Capturer (Fallback & Secondary Backend)
// =============================================================================

/// High-speed Win32 GDI screen capturer using a top-down 32-bit `CreateDIBSection`
/// (`biHeight = -height`, zero `GetDIBits` copy, `SRCCOPY` only without `CAPTUREBLT` stall,
/// zero BGRA->RGBA swap).
pub struct FastGdiScreenCapturer {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    dib_bits: *mut u8,
    width: i32,
    height: i32,
}

// Win32 GDI handles owned exclusively by a single capturer thread.
unsafe impl Send for FastGdiScreenCapturer {}

impl FastGdiScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        let mut cap = Self {
            mem_dc: null_mut(),
            bitmap: null_mut(),
            old_obj: null_mut(),
            dib_bits: null_mut(),
            width: 0,
            height: 0,
        };
        let (w, h) = primary_screen_size();
        if w <= 0 || h <= 0 {
            return Err(PlatformError::DisplayUnavailable(
                "Win32 GetSystemMetrics reported empty display".into(),
            ));
        }
        cap.ensure_surface(w, h)?;
        Ok(cap)
    }

    fn ensure_surface(&mut self, width: i32, height: i32) -> Result<(), PlatformError> {
        if self.width == width
            && self.height == height
            && !self.mem_dc.is_null()
            && !self.bitmap.is_null()
            && !self.dib_bits.is_null()
        {
            return Ok(());
        }
        self.release_gdi();

        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(PlatformError::CaptureFailed(
                    "GetDC(NULL) returned null".into(),
                ));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return Err(PlatformError::CaptureFailed(
                    "CreateCompatibleDC returned null".into(),
                ));
            }

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down 32-bit BGRA DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };

            let mut bits: *mut c_void = null_mut();
            let bitmap = CreateDIBSection(
                screen_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                null_mut(),
                0,
            );
            ReleaseDC(null_mut(), screen_dc);

            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(mem_dc);
                return Err(PlatformError::CaptureFailed(
                    "CreateDIBSection returned null".into(),
                ));
            }

            let old_obj = SelectObject(mem_dc, bitmap);
            self.mem_dc = mem_dc;
            self.bitmap = bitmap;
            self.old_obj = old_obj;
            self.dib_bits = bits.cast();
            self.width = width;
            self.height = height;
        }
        Ok(())
    }

    fn release_gdi(&mut self) {
        unsafe {
            if !self.mem_dc.is_null() && !self.old_obj.is_null() {
                SelectObject(self.mem_dc, self.old_obj);
                self.old_obj = null_mut();
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
                self.bitmap = null_mut();
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
                self.mem_dc = null_mut();
            }
            self.dib_bits = null_mut();
            self.width = 0;
            self.height = 0;
        }
    }
}

impl Drop for FastGdiScreenCapturer {
    fn drop(&mut self) {
        self.release_gdi();
    }
}

impl ScreenCapturer for FastGdiScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        let (w, h) = primary_screen_size();
        if w <= 0 || h <= 0 {
            return Err(PlatformError::DisplayUnavailable(
                "primary screen dimensions are zero".into(),
            ));
        }
        self.ensure_surface(w, h)?;

        unsafe {
            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return Err(PlatformError::CaptureFailed("GetDC(NULL) failed".into()));
            }
            // SRCCOPY only — deliberately omits CAPTUREBLT to eliminate DWM stall!
            let blt_ok = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width,
                self.height,
                screen_dc,
                0,
                0,
                SRCCOPY,
            );
            ReleaseDC(null_mut(), screen_dc);

            if blt_ok == 0 {
                return Err(PlatformError::CaptureFailed("BitBlt(SRCCOPY) failed".into()));
            }
            GdiFlush();

            let byte_len = (self.width as usize) * (self.height as usize) * 4;
            let slice = std::slice::from_raw_parts(self.dib_bits, byte_len);
            ScreenFrame::new_with_format(
                self.width as u32,
                self.height as u32,
                PixelFormat::Bgra,
                slice.to_vec(),
            )
        }
    }

    fn backend_name(&self) -> &'static str {
        "win32-gdi-dib"
    }
}

// =============================================================================
// Hybrid Windows Capturer: DXGI Primary -> Seamless FastGDI Fallback
// =============================================================================

/// Hybrid Windows screen capturer preferring DXGI Desktop Duplication (120 FPS, ~0% idle CPU)
/// with seamless automatic fallback to `FastGdiScreenCapturer` on UAC secure desktop, RDP,
/// headless sessions, or unsupported GPUs.
pub struct WinScreenCapturer {
    dxgi: Option<DxgiScreenCapturer>,
    gdi: Option<FastGdiScreenCapturer>,
    dxgi_retry_after: Option<Instant>,
}

impl WinScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        match DxgiScreenCapturer::new() {
            Ok(dxgi) => {
                log_info("capture", "Initialized Windows DXGI Desktop Duplication capturer");
                Ok(Self {
                    dxgi: Some(dxgi),
                    gdi: None,
                    dxgi_retry_after: None,
                })
            }
            Err(dxgi_err) => {
                log_warn(
                    "capture",
                    format!("DXGI Desktop Duplication unavailable ({dxgi_err}); falling back to FastGDI CreateDIBSection"),
                );
                let gdi = FastGdiScreenCapturer::new()?;
                Ok(Self {
                    dxgi: None,
                    gdi: Some(gdi),
                    dxgi_retry_after: None,
                })
            }
        }
    }

    fn capture_via_gdi(&mut self) -> Result<ScreenFrame, PlatformError> {
        if self.gdi.is_none() {
            self.gdi = Some(FastGdiScreenCapturer::new()?);
        }
        self.gdi.as_mut().expect("gdi initialized").capture_frame()
    }
}

impl ScreenCapturer for WinScreenCapturer {
    fn capture_frame(&mut self) -> Result<ScreenFrame, PlatformError> {
        if let Some(dxgi) = self.dxgi.as_mut() {
            match dxgi.capture_if_changed_timeout(32) {
                Ok(CaptureOutcome::Frame(frame)) => return Ok(frame),
                Ok(CaptureOutcome::Unchanged) => {
                    // For explicit single-frame requests (e.g. self-test on static desktop),
                    // return an immediate live frame via FastGDI instead of failing on timeout.
                    return self.capture_via_gdi();
                }
                Err(err) => {
                    log_warn(
                        "capture",
                        format!("DXGI capture failed ({err}); switching to FastGDI fallback"),
                    );
                    self.dxgi = None;
                    self.dxgi_retry_after = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }
        self.capture_via_gdi()
    }

    fn capture_frame_if_changed(&mut self) -> Result<CaptureOutcome, PlatformError> {
        // Periodically attempt to recover DXGI if it was lost temporarily (e.g. after UAC prompt).
        if self.dxgi.is_none() {
            if let Some(retry_at) = self.dxgi_retry_after {
                if Instant::now() >= retry_at {
                    match DxgiScreenCapturer::new() {
                        Ok(dxgi) => {
                            log_info("capture", "Recovered Windows DXGI Desktop Duplication capturer");
                            self.dxgi = Some(dxgi);
                            self.dxgi_retry_after = None;
                        }
                        Err(_) => {
                            self.dxgi_retry_after = Some(Instant::now() + Duration::from_secs(10));
                        }
                    }
                }
            }
        }

        if let Some(dxgi) = self.dxgi.as_mut() {
            match dxgi.capture_frame_if_changed() {
                Ok(outcome) => return Ok(outcome),
                Err(err) => {
                    log_warn(
                        "capture",
                        format!("DXGI capture failed ({err}); seamlessly falling back to FastGDI"),
                    );
                    self.dxgi = None;
                    self.dxgi_retry_after = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }

        self.capture_via_gdi().map(CaptureOutcome::Frame)
    }

    fn backend_name(&self) -> &'static str {
        if self.dxgi.is_some() {
            "win32-dxgi"
        } else {
            "win32-gdi-dib"
        }
    }
}

// =============================================================================
// Win32 SendInput Mouse & Keyboard Injector
// =============================================================================

/// Win32 `SendInput`-based mouse and keyboard injector with zero-allocation Gaming Mode fast path.
pub struct WinInputInjector {
    key_state: KeyState6Kro,
    held_modifiers: u8,
}

impl WinInputInjector {
    pub fn new() -> Self {
        Self {
            key_state: KeyState6Kro::new(),
            held_modifiers: 0,
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), PlatformError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if sent == 0 {
            return Err(PlatformError::InputFailed(
                "SendInput returned 0 (possibly blocked by UIPI/elevated window)".into(),
            ));
        }
        Ok(())
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_input(vk: u16, pressed: bool) -> INPUT {
        let flags = if pressed { 0 } else { KEYEVENTF_KEYUP };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn scancode_input(scancode: u16, extended: bool, pressed: bool) -> INPUT {
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: scancode,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Build a zero-allocation stack batch of Win32 `INPUT` records for a binary Gaming Mode packet.
    /// Returns the number of populated entries in `out[..len]`.
    pub(crate) fn build_gaming_input_batch(
        &mut self,
        pkt: &GamingInputPacket,
        out: &mut [INPUT; 16],
    ) -> usize {
        let mut len = 0usize;
        let mut push = |inp: INPUT| {
            if len < out.len() {
                out[len] = inp;
                len += 1;
            }
        };

        match *pkt {
            GamingInputPacket::MouseRel {
                dx,
                dy,
                buttons_mask,
                changed_mask,
                wheel_v,
                wheel_h,
                ..
            } => {
                // Relative raw delta (NO MOUSEEVENTF_ABSOLUTE -> native 3D FPS camera look!)
                if dx != 0 || dy != 0 {
                    push(Self::mouse_input(dx, dy, 0, MOUSEEVENTF_MOVE));
                }
                if (changed_mask & (1 << 0)) != 0 {
                    let f = if (buttons_mask & (1 << 0)) != 0 {
                        MOUSEEVENTF_LEFTDOWN
                    } else {
                        MOUSEEVENTF_LEFTUP
                    };
                    push(Self::mouse_input(0, 0, 0, f));
                }
                if (changed_mask & (1 << 1)) != 0 {
                    let f = if (buttons_mask & (1 << 1)) != 0 {
                        MOUSEEVENTF_RIGHTDOWN
                    } else {
                        MOUSEEVENTF_RIGHTUP
                    };
                    push(Self::mouse_input(0, 0, 0, f));
                }
                if (changed_mask & (1 << 2)) != 0 {
                    let f = if (buttons_mask & (1 << 2)) != 0 {
                        MOUSEEVENTF_MIDDLEDOWN
                    } else {
                        MOUSEEVENTF_MIDDLEUP
                    };
                    push(Self::mouse_input(0, 0, 0, f));
                }
                if (changed_mask & (1 << 3)) != 0 {
                    let f = if (buttons_mask & (1 << 3)) != 0 {
                        MOUSEEVENTF_XDOWN
                    } else {
                        MOUSEEVENTF_XUP
                    };
                    push(Self::mouse_input(0, 0, 0x0001, f));
                }
                if (changed_mask & (1 << 4)) != 0 {
                    let f = if (buttons_mask & (1 << 4)) != 0 {
                        MOUSEEVENTF_XDOWN
                    } else {
                        MOUSEEVENTF_XUP
                    };
                    push(Self::mouse_input(0, 0, 0x0002, f));
                }
                if wheel_v != 0 {
                    push(Self::mouse_input(0, 0, wheel_v as i32 as u32, MOUSEEVENTF_WHEEL));
                }
                if wheel_h != 0 {
                    push(Self::mouse_input(0, 0, wheel_h as i32 as u32, MOUSEEVENTF_HWHEEL));
                }
            }
            GamingInputPacket::MouseAbs {
                x_u16,
                y_u16,
                action,
                button,
                wheel_v,
                ..
            } => {
                let x = x_u16 as f32 / 65535.0;
                let y = y_u16 as f32 / 65535.0;
                let (pw, ph) = primary_screen_size();
                let (vx, vy, vw, vh) = virtual_screen_rect();
                let abs_x = if vw > 1 {
                    let px = (x * (pw.max(1) - 1) as f32) - vx as f32;
                    ((px / (vw - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
                } else {
                    x_u16 as i32
                };
                let abs_y = if vh > 1 {
                    let py = (y * (ph.max(1) - 1) as f32) - vy as f32;
                    ((py / (vh - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
                } else {
                    y_u16 as i32
                };
                let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
                push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                match action {
                    1 => {
                        let f = match button {
                            1 => MOUSEEVENTF_RIGHTDOWN,
                            2 => MOUSEEVENTF_MIDDLEDOWN,
                            _ => MOUSEEVENTF_LEFTDOWN,
                        };
                        push(Self::mouse_input(abs_x, abs_y, 0, f));
                    }
                    2 => {
                        let f = match button {
                            1 => MOUSEEVENTF_RIGHTUP,
                            2 => MOUSEEVENTF_MIDDLEUP,
                            _ => MOUSEEVENTF_LEFTUP,
                        };
                        push(Self::mouse_input(abs_x, abs_y, 0, f));
                    }
                    3 if wheel_v != 0 => {
                        push(Self::mouse_input(
                            abs_x,
                            abs_y,
                            wheel_v as i32 as u32,
                            MOUSEEVENTF_WHEEL,
                        ));
                    }
                    _ => {}
                }
            }
            GamingInputPacket::KeyScan {
                hid_usage,
                pressed,
                modifiers,
                active_count,
                active_keys,
                ..
            } => {
                // Reconcile 6-KRO active non-modifier keys (self-heals dropped UDP key-up packets!).
                let delta = self.key_state.reconcile(active_count, &active_keys);
                let mut emitted_primary = false;
                for ch in delta.as_slice() {
                    if ch.hid_usage == hid_usage {
                        emitted_primary = true;
                    }
                    let (sc, ext) = hid_usage_to_win_scancode(ch.hid_usage);
                    if sc != 0 {
                        push(Self::scancode_input(sc, ext, ch.pressed));
                    }
                }
                // Handle modifier keys (HID 0xE0..=0xE7) or primary key if not in 6-KRO delta.
                if !emitted_primary && hid_usage != 0 {
                    let (sc, ext) = hid_usage_to_win_scancode(hid_usage);
                    if sc != 0 {
                        push(Self::scancode_input(sc, ext, pressed));
                    }
                }
                // Reconcile modifier bitmask changes if a modifier key-up packet was lost.
                let mod_diff = self.held_modifiers ^ modifiers;
                if mod_diff != 0 && !(0xE0..=0xE7).contains(&hid_usage) {
                    let pairs = [
                        (MOD_SHIFT, 0xE1u8),
                        (MOD_CTRL, 0xE0u8),
                        (MOD_ALT, 0xE2u8),
                        (MOD_META, 0xE3u8),
                    ];
                    for (bit, mod_hid) in pairs {
                        if (mod_diff & bit) != 0 {
                            let down = (modifiers & bit) != 0;
                            let (sc, ext) = hid_usage_to_win_scancode(mod_hid);
                            if sc != 0 {
                                push(Self::scancode_input(sc, ext, down));
                            }
                        }
                    }
                }
                self.held_modifiers = modifiers;
            }
            GamingInputPacket::GamepadState { .. } => {}
        }

        len
    }
}

impl Default for WinInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl InputInjector for WinInputInjector {
    fn inject_pointer(
        &mut self,
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        button: u8,
        delta_y: f32,
    ) -> Result<(), PlatformError> {
        let x = x_norm.clamp(0.0, 1.0);
        let y = y_norm.clamp(0.0, 1.0);

        // Map primary-monitor normalized coords into virtual-desktop absolute space (0..=65535).
        let (pw, ph) = primary_screen_size();
        let (vx, vy, vw, vh) = virtual_screen_rect();
        let abs_x = if vw > 1 {
            let px = (x * (pw.max(1) - 1) as f32) - vx as f32;
            ((px / (vw - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
        } else {
            (x * 65535.0).round() as i32
        };
        let abs_y = if vh > 1 {
            let py = (y * (ph.max(1) - 1) as f32) - vy as f32;
            ((py / (vh - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
        } else {
            (y * 65535.0).round() as i32
        };

        let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

        let mut batch = Vec::with_capacity(2);
        match action {
            PointerAction::Move => {
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
            }
            PointerAction::Down => {
                let btn_flag = match button {
                    1 => MOUSEEVENTF_RIGHTDOWN,
                    2 => MOUSEEVENTF_MIDDLEDOWN,
                    _ => MOUSEEVENTF_LEFTDOWN,
                };
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, 0, btn_flag));
            }
            PointerAction::Up => {
                let btn_flag = match button {
                    1 => MOUSEEVENTF_RIGHTUP,
                    2 => MOUSEEVENTF_MIDDLEUP,
                    _ => MOUSEEVENTF_LEFTUP,
                };
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, 0, btn_flag));
            }
            PointerAction::Scroll => {
                let wheel = (delta_y * 120.0).round() as i32 as u32;
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, wheel, MOUSEEVENTF_WHEEL));
            }
        }
        Self::send_inputs(&batch)
    }

    fn inject_key(
        &mut self,
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    ) -> Result<(), PlatformError> {
        let Some(vk) = u16::try_from(key_code).ok().filter(|&v| v > 0 && v < 255) else {
            return Ok(());
        };
        let mut batch = Vec::with_capacity(6);
        if pressed {
            if (modifiers & MOD_CTRL) != 0 && vk != VK_CONTROL {
                batch.push(Self::key_input(VK_CONTROL, true));
            }
            if (modifiers & MOD_ALT) != 0 && vk != VK_MENU {
                batch.push(Self::key_input(VK_MENU, true));
            }
            if (modifiers & MOD_SHIFT) != 0 && vk != VK_SHIFT {
                batch.push(Self::key_input(VK_SHIFT, true));
            }
            if (modifiers & MOD_META) != 0 && vk != VK_LWIN {
                batch.push(Self::key_input(VK_LWIN, true));
            }
            batch.push(Self::key_input(vk, true));
        } else {
            batch.push(Self::key_input(vk, false));
            if (modifiers & MOD_META) != 0 && vk != VK_LWIN {
                batch.push(Self::key_input(VK_LWIN, false));
            }
            if (modifiers & MOD_SHIFT) != 0 && vk != VK_SHIFT {
                batch.push(Self::key_input(VK_SHIFT, false));
            }
            if (modifiers & MOD_ALT) != 0 && vk != VK_MENU {
                batch.push(Self::key_input(VK_MENU, false));
            }
            if (modifiers & MOD_CTRL) != 0 && vk != VK_CONTROL {
                batch.push(Self::key_input(VK_CONTROL, false));
            }
        }
        Self::send_inputs(&batch)
    }

    fn inject_android_nav(&mut self, action: AndroidNavButton) -> Result<(), PlatformError> {
        let batch = match action {
            AndroidNavButton::Back => vec![
                Self::key_input(VK_MENU, true),
                Self::key_input(VK_LEFT, true),
                Self::key_input(VK_LEFT, false),
                Self::key_input(VK_MENU, false),
            ],
            AndroidNavButton::Home => vec![
                Self::key_input(VK_LWIN, true),
                Self::key_input(VK_LWIN, false),
            ],
            AndroidNavButton::Recents => vec![
                Self::key_input(VK_MENU, true),
                Self::key_input(VK_TAB, true),
                Self::key_input(VK_TAB, false),
                Self::key_input(VK_MENU, false),
            ],
            AndroidNavButton::Notifications => vec![
                Self::key_input(VK_LWIN, true),
                Self::key_input(b'N' as u16, true),
                Self::key_input(b'N' as u16, false),
                Self::key_input(VK_LWIN, false),
            ],
            AndroidNavButton::PowerDialog => vec![
                Self::key_input(VK_ESCAPE, true),
                Self::key_input(VK_ESCAPE, false),
            ],
        };
        Self::send_inputs(&batch)
    }

    fn inject_gaming_input(&mut self, pkt: &GamingInputPacket) -> Result<(), PlatformError> {
        // Zero-allocation stack batch (`[INPUT; 16]`) for 1000Hz Gaming Mode input injection.
        let mut stack_buf: [INPUT; 16] = unsafe { std::mem::zeroed() };
        let count = self.build_gaming_input_batch(pkt, &mut stack_buf);
        if count == 0 {
            return Ok(());
        }
        Self::send_inputs(&stack_buf[..count])
    }

    fn backend_name(&self) -> &'static str {
        "win32-sendinput"
    }
}

/// Elevate the current Windows thread priority for Gaming Mode workers.
pub fn set_gaming_thread_priority(is_input: bool) {
    const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
    const THREAD_PRIORITY_HIGHEST: i32 = 2;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(h_thread: *mut c_void, n_priority: i32) -> i32;
    }

    let prio = if is_input {
        THREAD_PRIORITY_HIGHEST
    } else {
        THREAD_PRIORITY_ABOVE_NORMAL
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), prio);
    }
}

/// Query primary monitor `(width, height, refresh_hz)` via `EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS)`.
pub fn detect_local_display_capabilities() -> (u16, u16, u16) {
    unsafe {
        let mut dm: DEVMODEW = std::mem::zeroed();
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
            let w = dm.dmPelsWidth.clamp(320, u16::MAX as u32) as u16;
            let h = dm.dmPelsHeight.clamp(240, u16::MAX as u32) as u16;
            let hz = if dm.dmDisplayFrequency >= 24 && dm.dmDisplayFrequency <= 1000 {
                dm.dmDisplayFrequency as u16
            } else {
                60
            };
            return (w, h, hz);
        }
    }
    let (w, h) = primary_screen_size();
    (
        w.clamp(320, u16::MAX as i32) as u16,
        h.clamp(240, u16::MAX as i32) as u16,
        60,
    )
}

fn primary_screen_size() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_gaming_input_zero_alloc_batch_mouse_rel_and_6kro_keyscan() {
        let mut inj = WinInputInjector::new();
        let mut buf: [INPUT; 16] = unsafe { std::mem::zeroed() };

        // 1. Relative mouse move + Left button down + wheel
        let pkt = GamingInputPacket::MouseRel {
            input_seq: 1,
            ts_us_low: 100,
            dx: -15,
            dy: 22,
            buttons_mask: 0x01,
            changed_mask: 0x01,
            wheel_v: 120,
            wheel_h: 0,
        };
        let n = inj.build_gaming_input_batch(&pkt, &mut buf);
        assert_eq!(n, 3);
        unsafe {
            assert_eq!(buf[0].r#type, INPUT_MOUSE);
            assert_eq!(buf[0].Anonymous.mi.dx, -15);
            assert_eq!(buf[0].Anonymous.mi.dy, 22);
            assert_eq!(buf[0].Anonymous.mi.dwFlags, MOUSEEVENTF_MOVE);
            assert_eq!(buf[1].Anonymous.mi.dwFlags, MOUSEEVENTF_LEFTDOWN);
            assert_eq!(buf[2].Anonymous.mi.dwFlags, MOUSEEVENTF_WHEEL);
            assert_eq!(buf[2].Anonymous.mi.mouseData as i32, 120);
        }

        // 2. KeyScan press W (HID 0x1A -> scancode 0x11) + Space (HID 0x2C -> scancode 0x39)
        let k_down = GamingInputPacket::KeyScan {
            input_seq: 2,
            ts_us_low: 200,
            hid_usage: 0x1A,
            pressed: true,
            modifiers: 0,
            active_count: 2,
            active_keys: [0x1A, 0x2C, 0, 0, 0, 0],
        };
        let kn = inj.build_gaming_input_batch(&k_down, &mut buf);
        assert_eq!(kn, 2);
        unsafe {
            assert_eq!(buf[0].r#type, INPUT_KEYBOARD);
            assert_eq!(buf[0].Anonymous.ki.wScan, 0x11);
            assert_eq!(buf[0].Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE);
            assert_eq!(buf[1].Anonymous.ki.wScan, 0x39);
            assert_eq!(buf[1].Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE);
        }

        // 3. Simulate lost Space-up packet: next snapshot only has W active -> Space auto-released!
        let k_heal = GamingInputPacket::KeyScan {
            input_seq: 3,
            ts_us_low: 300,
            hid_usage: 0x1A,
            pressed: true,
            modifiers: 0,
            active_count: 1,
            active_keys: [0x1A, 0, 0, 0, 0, 0],
        };
        let hn = inj.build_gaming_input_batch(&k_heal, &mut buf);
        assert!(hn >= 1);
        unsafe {
            assert_eq!(buf[0].Anonymous.ki.wScan, 0x39);
            assert_eq!(
                buf[0].Anonymous.ki.dwFlags,
                KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP
            );
        }

        // 4. Extended key (RightArrow HID 0x4F -> scancode 0x4D, extended=true)
        let k_ext = GamingInputPacket::KeyScan {
            input_seq: 4,
            ts_us_low: 400,
            hid_usage: 0x4F,
            pressed: true,
            modifiers: 0,
            active_count: 1,
            active_keys: [0x4F, 0, 0, 0, 0, 0],
        };
        let en = inj.build_gaming_input_batch(&k_ext, &mut buf);
        assert_eq!(en, 2); // W up + RightArrow down
        unsafe {
            assert_eq!(buf[1].Anonymous.ki.wScan, 0x4D);
            assert_eq!(
                buf[1].Anonymous.ki.dwFlags,
                KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY
            );
        }
    }

    #[test]
    fn detect_windows_display_capabilities_returns_valid_mode() {
        let (w, h, hz) = detect_local_display_capabilities();
        assert!(w >= 320);
        assert!(h >= 240);
        assert!(hz >= 24);
    }
}

//! Zero-copy Windows DXGI `DuplicateOutput1` + `ID3D11VideoProcessorBlt` NV12 VRAM capture.
//!
//! Captures the primary display directly inside GPU VRAM (including HDR10/FP16 games via
//! `IDXGIOutput5::DuplicateOutput1`) and converts/scales into a 3-surface `DXGI_FORMAT_NV12`
//! VRAM ring with **0 MB/s PCIe CPU readback**.

#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::RECT;

use super::com::{
    create_d3d11_video_device, ComPtr, D3d11Texture2dDesc, DxgiRational, DxgiSampleDesc, HResult,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_INVALID_CALL, DXGI_ERROR_WAIT_TIMEOUT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R8G8B8A8_UNORM, IID_ID3D11TEXTURE2D, IID_ID3D11VIDEOCONTEXT,
    IID_ID3D11VIDEODEVICE, IID_IDXGIDEVICE, IID_IDXGIOUTPUT1, IID_IDXGIOUTPUT5, S_OK,
};
use crate::logger::{log_info, log_warn};

const NV12_RING_SIZE: usize = 3;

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

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11VideoProcessorContentDesc {
    input_frame_format: u32,
    input_frame_rate: DxgiRational,
    input_width: u32,
    input_height: u32,
    output_frame_rate: DxgiRational,
    output_width: u32,
    output_height: u32,
    usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11VideoProcessorInputViewDesc {
    fourcc: u32,
    view_dimension: u32,
    mip_slice: u32,
    array_slice: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11VideoProcessorOutputViewDesc {
    view_dimension: u32,
    mip_slice: u32,
    first_array_slice: u32,
    array_size: u32,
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

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11SubresourceData {
    p_sys_mem: *const c_void,
    sys_mem_pitch: u32,
    sys_mem_slice_pitch: u32,
}

/// Bitfield matching `D3D11_VIDEO_PROCESSOR_COLOR_SPACE`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct D3d11VideoProcessorColorSpace {
    bits: u32,
}

impl D3d11VideoProcessorColorSpace {
    /// Full-range sRGB / RGB input (`Usage=0, RGB_Range=0, YCbCr_Matrix=1 (BT.709), Nominal_Range=2 (0..255)`).
    const fn rgb_full() -> Self {
        // Usage: bit 0 = 0 (playback)
        // RGB_Range: bit 1 = 0 (Full 0..255)
        // YCbCr_Matrix: bit 2 = 1 (BT.709)
        // YCbCr_xvYCC: bit 3 = 0
        // Nominal_Range: bits 4..5 = 2 (0..255)
        Self {
            bits: (1 << 2) | (2 << 4),
        }
    }

    /// Studio-range BT.709 NV12 output (`Usage=0, RGB_Range=1, YCbCr_Matrix=1 (BT.709), Nominal_Range=1 (16..235)`).
    const fn yuv_bt709_studio() -> Self {
        Self {
            bits: (1 << 1) | (1 << 2) | (1 << 4),
        }
    }
}

/// A captured VRAM NV12 surface ready for zero-copy hardware Media Foundation encoding.
pub struct CapturedNv12Frame {
    pub texture: ComPtr,
    pub width: u32,
    pub height: u32,
    pub src_width: u32,
    pub src_height: u32,
    pub ring_index: usize,
}

struct VideoProcessorState {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    enumerator: ComPtr,
    processor: ComPtr,
    ring_textures: [ComPtr; NV12_RING_SIZE],
    ring_output_views: [ComPtr; NV12_RING_SIZE],
}

/// Single-adapter Zero-Copy DXGI Desktop Duplication + `ID3D11VideoProcessorBlt` NV12 capturer.
pub struct ZeroCopyDxgiCapturer {
    device: ComPtr,
    context: ComPtr,
    video_device: ComPtr,
    video_context: ComPtr,
    output1: ComPtr,
    output5: Option<ComPtr>,
    duplication: ComPtr,
    used_duplicate_output1: bool,
    max_width: u32,
    max_height: u32,
    vp: Option<VideoProcessorState>,
    ring_cursor: usize,
}

impl ZeroCopyDxgiCapturer {
    /// Create a zero-copy DXGI capturer capping output NV12 dimensions to `max_width x max_height`
    /// (typically `1920 x 1080` for Gaming Mode 1080p→1080p).
    pub fn new(max_width: u32, max_height: u32) -> Result<Self, String> {
        let (device, context) = create_d3d11_video_device()?;

        let video_device = device
            .query_interface(&IID_ID3D11VIDEODEVICE)
            .map_err(|hr| format!("QI ID3D11VideoDevice failed: 0x{:08X}", hr as u32))?;
        let video_context = context
            .query_interface(&IID_ID3D11VIDEOCONTEXT)
            .map_err(|hr| format!("QI ID3D11VideoContext failed: 0x{:08X}", hr as u32))?;

        let dxgi_device = device
            .query_interface(&IID_IDXGIDEVICE)
            .map_err(|hr| format!("QI IDXGIDevice failed: 0x{:08X}", hr as u32))?;

        // IDXGIDevice::GetAdapter (slot 7)
        let adapter = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
                transmute(dxgi_device.vtbl_slot(7));
            let mut raw: *mut c_void = null_mut();
            let hr = f(dxgi_device.as_ptr(), &mut raw);
            if hr < S_OK {
                return Err(format!("IDXGIDevice::GetAdapter failed: 0x{:08X}", hr as u32));
            }
            ComPtr::from_raw(raw).ok_or("GetAdapter returned null")?
        };

        // IDXGIAdapter::EnumOutputs(0) (slot 7)
        let output = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult =
                transmute(adapter.vtbl_slot(7));
            let mut raw: *mut c_void = null_mut();
            let hr = f(adapter.as_ptr(), 0, &mut raw);
            if hr < S_OK {
                return Err(format!("IDXGIAdapter::EnumOutputs(0) failed: 0x{:08X}", hr as u32));
            }
            ComPtr::from_raw(raw).ok_or("EnumOutputs(0) returned null")?
        };

        let output1 = output
            .query_interface(&IID_IDXGIOUTPUT1)
            .map_err(|hr| format!("QI IDXGIOutput1 failed: 0x{:08X}", hr as u32))?;
        let output5 = output.query_interface(&IID_IDXGIOUTPUT5).ok();

        let (duplication, used_duplicate_output1) =
            Self::create_duplication(&device, &output1, output5.as_ref())?;

        log_info(
            "gpu_win",
            format!(
                "ZeroCopyDxgiCapturer initialized (DuplicateOutput1={}, cap={}x{})",
                used_duplicate_output1, max_width, max_height
            ),
        );

        Ok(Self {
            device,
            context,
            video_device,
            video_context,
            output1,
            output5,
            duplication,
            used_duplicate_output1,
            max_width: (max_width.max(64)) & !1,
            max_height: (max_height.max(64)) & !1,
            vp: None,
            ring_cursor: 0,
        })
    }

    pub fn device(&self) -> &ComPtr {
        &self.device
    }

    pub fn context(&self) -> &ComPtr {
        &self.context
    }

    pub fn used_duplicate_output1(&self) -> bool {
        self.used_duplicate_output1
    }

    pub fn current_nv12_size(&self) -> Option<(u32, u32)> {
        self.vp.as_ref().map(|v| (v.dst_w, v.dst_h))
    }

    fn create_duplication(
        device: &ComPtr,
        output1: &ComPtr,
        output5: Option<&ComPtr>,
    ) -> Result<(ComPtr, bool), String> {
        if let Some(out5) = output5 {
            // IDXGIOutput5::DuplicateOutput1 (slot 26) supporting SDR + HDR10/FP16 game surfaces!
            let formats = [
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                DXGI_FORMAT_R10G10B10A2_UNORM,
            ];
            let mut dupl_raw: *mut c_void = null_mut();
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    *const u32,
                    *mut *mut c_void,
                ) -> HResult = transmute(out5.vtbl_slot(26));
                f(
                    out5.as_ptr(),
                    device.as_ptr(),
                    0,
                    formats.len() as u32,
                    formats.as_ptr(),
                    &mut dupl_raw,
                )
            };
            if hr >= S_OK {
                if let Some(dupl) = ComPtr::from_raw(dupl_raw) {
                    return Ok((dupl, true));
                }
            }
            log_warn(
                "gpu_win",
                format!(
                    "IDXGIOutput5::DuplicateOutput1 returned 0x{:08X}; falling back to IDXGIOutput1::DuplicateOutput",
                    hr as u32
                ),
            );
        }

        // IDXGIOutput1::DuplicateOutput (slot 22)
        let mut dupl_raw: *mut c_void = null_mut();
        let hr = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut *mut c_void,
            ) -> HResult = transmute(output1.vtbl_slot(22));
            f(output1.as_ptr(), device.as_ptr(), &mut dupl_raw)
        };
        if hr < S_OK {
            return Err(format!(
                "IDXGIOutput1::DuplicateOutput failed: 0x{:08X}",
                hr as u32
            ));
        }
        let dupl = ComPtr::from_raw(dupl_raw).ok_or("DuplicateOutput returned null")?;
        Ok((dupl, false))
    }

    fn reinit_duplication(&mut self) -> Result<(), String> {
        let (dupl, used1) =
            Self::create_duplication(&self.device, &self.output1, self.output5.as_ref())?;
        self.duplication = dupl;
        self.used_duplicate_output1 = used1;
        Ok(())
    }

    fn compute_target_dims(&self, src_w: u32, src_h: u32) -> (u32, u32) {
        if src_w <= self.max_width && src_h <= self.max_height {
            return ((src_w.max(16)) & !1, (src_h.max(16)) & !1);
        }
        let scale_w = self.max_width as f64 / src_w.max(1) as f64;
        let scale_h = self.max_height as f64 / src_h.max(1) as f64;
        let scale = scale_w.min(scale_h);
        let dst_w = (((src_w as f64 * scale).round() as u32).clamp(16, self.max_width)) & !1;
        let dst_h = (((src_h as f64 * scale).round() as u32).clamp(16, self.max_height)) & !1;
        (dst_w, dst_h)
    }

    fn ensure_video_processor(&mut self, src_w: u32, src_h: u32) -> Result<(), String> {
        let (dst_w, dst_h) = self.compute_target_dims(src_w, src_h);
        if let Some(vp) = &self.vp {
            if vp.src_w == src_w && vp.src_h == src_h && vp.dst_w == dst_w && vp.dst_h == dst_h {
                return Ok(());
            }
        }

        let content_desc = D3d11VideoProcessorContentDesc {
            input_frame_format: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            input_frame_rate: DxgiRational {
                numerator: 240,
                denominator: 1,
            },
            input_width: src_w,
            input_height: src_h,
            output_frame_rate: DxgiRational {
                numerator: 240,
                denominator: 1,
            },
            output_width: dst_w,
            output_height: dst_h,
            usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };

        // ID3D11VideoDevice::CreateVideoProcessorEnumerator (slot 10)
        let enumerator = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *const D3d11VideoProcessorContentDesc,
                *mut *mut c_void,
            ) -> HResult = transmute(self.video_device.vtbl_slot(10));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.video_device.as_ptr(), &content_desc, &mut raw);
            if hr < S_OK {
                return Err(format!(
                    "CreateVideoProcessorEnumerator failed: 0x{:08X}",
                    hr as u32
                ));
            }
            ComPtr::from_raw(raw).ok_or("CreateVideoProcessorEnumerator returned null")?
        };

        // ID3D11VideoDevice::CreateVideoProcessor (slot 4)
        let processor = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                *mut *mut c_void,
            ) -> HResult = transmute(self.video_device.vtbl_slot(4));
            let mut raw: *mut c_void = null_mut();
            let hr = f(self.video_device.as_ptr(), enumerator.as_ptr(), 0, &mut raw);
            if hr < S_OK {
                return Err(format!("CreateVideoProcessor failed: 0x{:08X}", hr as u32));
            }
            ComPtr::from_raw(raw).ok_or("CreateVideoProcessor returned null")?
        };

        // Configure color spaces and rects once for this resolution pair.
        let src_rect = RECT {
            left: 0,
            top: 0,
            right: src_w as i32,
            bottom: src_h as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: dst_w as i32,
            bottom: dst_h as i32,
        };
        let in_cs = D3d11VideoProcessorColorSpace::rgb_full();
        let out_cs = D3d11VideoProcessorColorSpace::yuv_bt709_studio();

        unsafe {
            // VideoProcessorSetOutputTargetRect (slot 13)
            let set_target: unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *const RECT) =
                transmute(self.video_context.vtbl_slot(13));
            set_target(self.video_context.as_ptr(), processor.as_ptr(), 1, &dst_rect);

            // VideoProcessorSetOutputColorSpace (slot 15)
            let set_out_cs: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const D3d11VideoProcessorColorSpace,
            ) = transmute(self.video_context.vtbl_slot(15));
            set_out_cs(self.video_context.as_ptr(), processor.as_ptr(), &out_cs);

            // VideoProcessorSetStreamColorSpace (slot 28)
            let set_in_cs: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                *const D3d11VideoProcessorColorSpace,
            ) = transmute(self.video_context.vtbl_slot(28));
            set_in_cs(self.video_context.as_ptr(), processor.as_ptr(), 0, &in_cs);

            // VideoProcessorSetStreamSourceRect (slot 30)
            let set_src_rect: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                i32,
                *const RECT,
            ) = transmute(self.video_context.vtbl_slot(30));
            set_src_rect(self.video_context.as_ptr(), processor.as_ptr(), 0, 1, &src_rect);

            // VideoProcessorSetStreamDestRect (slot 31)
            let set_dst_rect: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                i32,
                *const RECT,
            ) = transmute(self.video_context.vtbl_slot(31));
            set_dst_rect(self.video_context.as_ptr(), processor.as_ptr(), 0, 1, &dst_rect);

            // VideoProcessorSetStreamAutoProcessingMode (slot 37) = FALSE (skip expensive denoise/sharpen)
            let set_auto: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, i32) =
                transmute(self.video_context.vtbl_slot(37));
            set_auto(self.video_context.as_ptr(), processor.as_ptr(), 0, 0);
        }

        // Pre-allocate 3-surface NV12 VRAM ring + output views.
        let mut textures: Vec<ComPtr> = Vec::with_capacity(NV12_RING_SIZE);
        let mut views: Vec<ComPtr> = Vec::with_capacity(NV12_RING_SIZE);
        let tex_desc = D3d11Texture2dDesc {
            width: dst_w,
            height: dst_h,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_NV12,
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            usage: D3D11_USAGE_DEFAULT,
            bind_flags: D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
            cpu_access_flags: 0,
            misc_flags: 0,
        };
        let vpov_desc = D3d11VideoProcessorOutputViewDesc {
            view_dimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            mip_slice: 0,
            first_array_slice: 0,
            array_size: 0,
        };

        for _ in 0..NV12_RING_SIZE {
            let tex = create_d3d11_texture2d(&self.device, &tex_desc, None)?;
            // ID3D11VideoDevice::CreateVideoProcessorOutputView (slot 9)
            let view = unsafe {
                let f: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *mut c_void,
                    *const D3d11VideoProcessorOutputViewDesc,
                    *mut *mut c_void,
                ) -> HResult = transmute(self.video_device.vtbl_slot(9));
                let mut raw: *mut c_void = null_mut();
                let hr = f(
                    self.video_device.as_ptr(),
                    tex.as_ptr(),
                    enumerator.as_ptr(),
                    &vpov_desc,
                    &mut raw,
                );
                if hr < S_OK {
                    return Err(format!(
                        "CreateVideoProcessorOutputView(NV12) failed: 0x{:08X}",
                        hr as u32
                    ));
                }
                ComPtr::from_raw(raw).ok_or("CreateVideoProcessorOutputView returned null")?
            };
            textures.push(tex);
            views.push(view);
        }

        let ring_textures: [ComPtr; NV12_RING_SIZE] = textures
            .try_into()
            .map_err(|_| "failed to build NV12 ring textures".to_string())?;
        let ring_output_views: [ComPtr; NV12_RING_SIZE] = views
            .try_into()
            .map_err(|_| "failed to build NV12 ring views".to_string())?;

        self.vp = Some(VideoProcessorState {
            src_w,
            src_h,
            dst_w,
            dst_h,
            enumerator,
            processor,
            ring_textures,
            ring_output_views,
        });
        self.ring_cursor = 0;

        log_info(
            "gpu_win",
            format!(
                "Initialized ID3D11VideoProcessorBlt NV12 ring ({src_w}x{src_h} -> {dst_w}x{dst_h}, {NV12_RING_SIZE} VRAM surfaces)"
            ),
        );
        Ok(())
    }

    fn acquire_once(&mut self, timeout_ms: u32) -> Result<Option<CapturedNv12Frame>, (HResult, String)> {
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
            return Ok(None);
        }
        if hr < S_OK {
            return Err((
                hr,
                format!("DXGI AcquireNextFrame failed: 0x{:08X}", hr as u32),
            ));
        }

        // RAII guard guaranteeing IDXGIOutputDuplication::ReleaseFrame (slot 14) runs on EVERY exit path.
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
        let src_tex = desktop_res
            .query_interface(&IID_ID3D11TEXTURE2D)
            .map_err(|e| (e, format!("QI ID3D11Texture2D failed: 0x{:08X}", e as u32)))?;

        // ID3D11Texture2D::GetDesc (slot 10)
        let mut desc = D3d11Texture2dDesc::default();
        unsafe {
            let get_desc: unsafe extern "system" fn(*mut c_void, *mut D3d11Texture2dDesc) =
                transmute(src_tex.vtbl_slot(10));
            get_desc(src_tex.as_ptr(), &mut desc);
        }
        if desc.width == 0 || desc.height == 0 {
            return Err((DXGI_ERROR_INVALID_CALL, "DXGI frame has zero dimensions".into()));
        }

        self.ensure_video_processor(desc.width, desc.height)
            .map_err(|e| (DXGI_ERROR_INVALID_CALL, e))?;

        let vp = self.vp.as_ref().expect("video processor initialized");
        let slot = self.ring_cursor % NV12_RING_SIZE;
        self.ring_cursor = self.ring_cursor.wrapping_add(1);

        // Create transient input view on the acquired desktop texture (zero-copy VRAM handle).
        let vpiv_desc = D3d11VideoProcessorInputViewDesc {
            fourcc: 0,
            view_dimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            mip_slice: 0,
            array_slice: 0,
        };
        let input_view = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *const D3d11VideoProcessorInputViewDesc,
                *mut *mut c_void,
            ) -> HResult = transmute(self.video_device.vtbl_slot(8));
            let mut raw: *mut c_void = null_mut();
            let hr = f(
                self.video_device.as_ptr(),
                src_tex.as_ptr(),
                vp.enumerator.as_ptr(),
                &vpiv_desc,
                &mut raw,
            );
            if hr < S_OK {
                return Err((
                    hr,
                    format!("CreateVideoProcessorInputView failed: 0x{:08X}", hr as u32),
                ));
            }
            ComPtr::from_raw(raw).ok_or((hr, "CreateVideoProcessorInputView returned null".into()))?
        };

        let mut stream = D3d11VideoProcessorStream::default();
        stream.enable = 1;
        stream.p_input_surface = input_view.as_ptr();

        // ID3D11VideoContext::VideoProcessorBlt (slot 53): pure VRAM RGBA/BGRA/HDR -> NV12 scale+CSC!
        let blt_hr = unsafe {
            let blt: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                u32,
                u32,
                *const D3d11VideoProcessorStream,
            ) -> HResult = transmute(self.video_context.vtbl_slot(53));
            blt(
                self.video_context.as_ptr(),
                vp.processor.as_ptr(),
                vp.ring_output_views[slot].as_ptr(),
                0,
                1,
                &stream,
            )
        };
        if blt_hr < S_OK {
            return Err((
                blt_hr,
                format!("VideoProcessorBlt(NV12) failed: 0x{:08X}", blt_hr as u32),
            ));
        }

        // Drop input view before ReleaseFrameGuard runs.
        drop(input_view);

        Ok(Some(CapturedNv12Frame {
            texture: vp.ring_textures[slot].add_ref(),
            width: vp.dst_w,
            height: vp.dst_h,
            src_width: desc.width,
            src_height: desc.height,
            ring_index: slot,
        }))
    }

    /// Event-driven zero-copy capture returning `Ok(None)` on `DXGI_ERROR_WAIT_TIMEOUT` (0 FPS when idle)
    /// and automatically recovering from `DXGI_ERROR_ACCESS_LOST`.
    pub fn acquire_nv12_frame(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<CapturedNv12Frame>, String> {
        match self.acquire_once(timeout_ms) {
            Ok(opt) => Ok(opt),
            Err((hr, msg))
                if hr == DXGI_ERROR_ACCESS_LOST || hr == DXGI_ERROR_INVALID_CALL =>
            {
                log_warn(
                    "gpu_win",
                    format!("Zero-copy DXGI duplication lost ({msg}); recreating cleanly"),
                );
                self.reinit_duplication()?;
                self.acquire_once(16).map_err(|(_, retry_msg)| retry_msg)
            }
            Err((_, msg)) => Err(msg),
        }
    }

    /// Return the most recently filled NV12 VRAM surface (useful for IDR refresh when desktop is static).
    pub fn last_nv12_frame(&self) -> Option<CapturedNv12Frame> {
        let vp = self.vp.as_ref()?;
        if self.ring_cursor == 0 {
            return None;
        }
        let slot = self.ring_cursor.wrapping_sub(1) % NV12_RING_SIZE;
        Some(CapturedNv12Frame {
            texture: vp.ring_textures[slot].add_ref(),
            width: vp.dst_w,
            height: vp.dst_h,
            src_width: vp.src_w,
            src_height: vp.src_h,
            ring_index: slot,
        })
    }
}

/// Helper to create an `ID3D11Texture2D` (vtable slot 5 on `ID3D11Device`).
pub fn create_d3d11_texture2d(
    device: &ComPtr,
    desc: &D3d11Texture2dDesc,
    init_data: Option<&[u8]>,
) -> Result<ComPtr, String> {
    let sub_data = init_data.map(|bytes| D3d11SubresourceData {
        p_sys_mem: bytes.as_ptr().cast(),
        sys_mem_pitch: desc.width,
        sys_mem_slice_pitch: 0,
    });
    unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const D3d11Texture2dDesc,
            *const D3d11SubresourceData,
            *mut *mut c_void,
        ) -> HResult = transmute(device.vtbl_slot(5));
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
        ComPtr::from_raw(raw).ok_or_else(|| "CreateTexture2D returned null".into())
    }
}

/// Create a GPU VRAM `DXGI_FORMAT_NV12` texture populated with a deterministic moving test pattern
/// (for headless/CI verification and 1080p@240fps hardware encoder benchmarks).
pub fn create_test_nv12_texture(
    device: &ComPtr,
    width: u32,
    height: u32,
    phase: u32,
) -> Result<ComPtr, String> {
    let w = (width.max(16)) & !1;
    let h = (height.max(16)) & !1;
    let y_size = (w as usize) * (h as usize);
    let uv_size = (w as usize) * ((h as usize) / 2);
    let mut nv12 = vec![128u8; y_size + uv_size];

    // Moving color-bar + gradient luma/chroma pattern so HW encoders do realistic motion estimation.
    let shift = (phase.wrapping_mul(17)) as usize;
    for y in 0..(h as usize) {
        let row = &mut nv12[y * (w as usize)..(y + 1) * (w as usize)];
        let grad = ((y * 180) / (h as usize)) as u8;
        for (x, px) in row.iter_mut().enumerate() {
            let bar = ((x + shift) / 160) & 3;
            let base = match bar {
                0 => 40u8,
                1 => 110u8,
                2 => 180u8,
                _ => 220u8,
            };
            *px = base.saturating_add(grad / 5).clamp(16, 235);
        }
    }
    let uv_base = &mut nv12[y_size..];
    for y in 0..((h as usize) / 2) {
        let row = &mut uv_base[y * (w as usize)..(y + 1) * (w as usize)];
        for x2 in 0..((w as usize) / 2) {
            let bar = ((x2 * 2 + shift) / 160) & 3;
            let (u, v) = match bar {
                0 => (200u8, 90u8),
                1 => (90u8, 80u8),
                2 => (70u8, 210u8),
                _ => (128u8, 128u8),
            };
            row[x2 * 2] = u;
            row[x2 * 2 + 1] = v;
        }
    }

    let desc = D3d11Texture2dDesc {
        width: w,
        height: h,
        mip_levels: 1,
        array_size: 1,
        format: DXGI_FORMAT_NV12,
        sample_desc: DxgiSampleDesc {
            count: 1,
            quality: 0,
        },
        usage: D3D11_USAGE_DEFAULT,
        bind_flags: D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
        cpu_access_flags: 0,
        misc_flags: 0,
    };
    create_d3d11_texture2d(device, &desc, Some(&nv12))
}

//! Zero-copy Windows DXGI `DuplicateOutput1` + `ID3D11VideoProcessorBlt` NV12 VRAM capture.
//!
//! Captures the primary display directly inside GPU VRAM (including HDR10/FP16 games via
//! `IDXGIOutput5::DuplicateOutput1`) and converts/scales into a 3-surface `DXGI_FORMAT_NV12`
//! VRAM ring with **0 MB/s PCIe CPU readback**.

use windows_sys::Win32::Foundation::RECT;

use crate::logger::{log_info, log_warn};
use crate::win_com::d3d11::{
    create_d3d11_texture2d, create_d3d11_video_device, D3d11Context, D3d11Device, D3d11Texture2D,
    D3d11Texture2dDesc, D3d11VideoContext, D3d11VideoDevice, D3d11VideoProcessor,
    D3d11VideoProcessorColorSpace, D3d11VideoProcessorContentDesc, D3d11VideoProcessorEnumerator,
    D3d11VideoProcessorInputViewDesc, D3d11VideoProcessorOutputView,
    D3d11VideoProcessorOutputViewDesc, DxgiDuplication, DxgiOutput1, DxgiOutput5, DxgiRational,
    DxgiSampleDesc, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_INVALID_CALL, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
};
use crate::win_com::HResult;

const NV12_RING_SIZE: usize = 3;

/// A captured VRAM NV12 surface ready for zero-copy hardware Media Foundation encoding.
pub struct CapturedNv12Frame {
    pub texture: D3d11Texture2D,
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
    enumerator: D3d11VideoProcessorEnumerator,
    processor: D3d11VideoProcessor,
    ring_textures: [D3d11Texture2D; NV12_RING_SIZE],
    ring_output_views: [D3d11VideoProcessorOutputView; NV12_RING_SIZE],
}

/// Single-adapter Zero-Copy DXGI Desktop Duplication + `ID3D11VideoProcessorBlt` NV12 capturer.
pub struct ZeroCopyDxgiCapturer {
    device: D3d11Device,
    _context: D3d11Context,
    video_device: D3d11VideoDevice,
    video_context: D3d11VideoContext,
    output1: DxgiOutput1,
    output5: Option<DxgiOutput5>,
    duplication: DxgiDuplication,
    capture_rect: RECT,
    used_duplicate_output1: bool,
    max_width: u32,
    max_height: u32,
    vp: Option<VideoProcessorState>,
    ring_cursor: usize,
}

impl ZeroCopyDxgiCapturer {
    /// Create a zero-copy DXGI capturer capping output NV12 dimensions to `max_width x max_height`
    /// (typically `1920 x 1080` for Gaming Mode 1080p->1080p).
    pub fn new(max_width: u32, max_height: u32) -> Result<Self, String> {
        let (device, context) = create_d3d11_video_device()?;

        let video_device = device
            .query_video_device()
            .map_err(|hr| format!("QI ID3D11VideoDevice failed: 0x{:08X}", hr as u32))?;
        let video_context = context
            .query_video_context()
            .map_err(|hr| format!("QI ID3D11VideoContext failed: 0x{:08X}", hr as u32))?;

        let dxgi_device = device
            .query_dxgi_device()
            .map_err(|hr| format!("QI IDXGIDevice failed: 0x{:08X}", hr as u32))?;
        let adapter = dxgi_device
            .get_adapter()
            .map_err(|hr| format!("IDXGIDevice::GetAdapter failed: 0x{:08X}", hr as u32))?;
        let (output, capture_rect) = adapter
            .select_primary_output()
            .map_err(|hr| format!("IDXGIAdapter::EnumOutputs failed: 0x{:08X}", hr as u32))?;

        let output1 = output
            .query_output1()
            .map_err(|hr| format!("QI IDXGIOutput1 failed: 0x{:08X}", hr as u32))?;
        let output5 = output.query_output5();

        let (duplication, used_duplicate_output1) =
            Self::create_duplication(&device, &output1, output5.as_ref())?;

        log_info(
            "gpu_win",
            format!(
                "ZeroCopyDxgiCapturer initialized (DuplicateOutput1={used_duplicate_output1}, rect=({}, {})..({}, {}), cap={max_width}x{max_height})",
                capture_rect.left, capture_rect.top, capture_rect.right, capture_rect.bottom
            ),
        );

        Ok(Self {
            device,
            _context: context,
            video_device,
            video_context,
            output1,
            output5,
            duplication,
            capture_rect,
            used_duplicate_output1,
            max_width: (max_width.max(64)) & !1,
            max_height: (max_height.max(64)) & !1,
            vp: None,
            ring_cursor: 0,
        })
    }

    pub fn capture_rect(&self) -> RECT {
        self.capture_rect
    }

    pub fn device(&self) -> &D3d11Device {
        &self.device
    }

    pub fn used_duplicate_output1(&self) -> bool {
        self.used_duplicate_output1
    }

    fn create_duplication(
        device: &D3d11Device,
        output1: &DxgiOutput1,
        output5: Option<&DxgiOutput5>,
    ) -> Result<(DxgiDuplication, bool), String> {
        if let Some(out5) = output5 {
            let formats = [
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                DXGI_FORMAT_R10G10B10A2_UNORM,
            ];
            match out5.duplicate_output1(device, &formats) {
                Ok(dupl) => return Ok((dupl, true)),
                Err(hr) => {
                    log_warn(
                        "gpu_win",
                        format!(
                            "IDXGIOutput5::DuplicateOutput1 returned 0x{:08X}; falling back to IDXGIOutput1::DuplicateOutput",
                            hr as u32
                        ),
                    );
                }
            }
        }

        let dupl = output1
            .duplicate_output(device)
            .map_err(|hr| format!("IDXGIOutput1::DuplicateOutput failed: 0x{:08X}", hr as u32))?;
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

    fn build_video_processor(
        device: &D3d11Device,
        video_device: &D3d11VideoDevice,
        video_context: &D3d11VideoContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<VideoProcessorState, String> {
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

        let enumerator = video_device.create_video_processor_enumerator(&content_desc)?;
        let processor = video_device.create_video_processor(&enumerator, 0)?;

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
        video_context.configure_nv12_stream(
            &processor,
            &src_rect,
            &dst_rect,
            &D3d11VideoProcessorColorSpace::rgb_full(),
            &D3d11VideoProcessorColorSpace::yuv_bt709_studio(),
        );

        let mut textures = Vec::with_capacity(NV12_RING_SIZE);
        let mut views = Vec::with_capacity(NV12_RING_SIZE);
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
            let tex = create_d3d11_texture2d(device, &tex_desc, None)?;
            let view =
                video_device.create_video_processor_output_view(&tex, &enumerator, &vpov_desc)?;
            textures.push(tex);
            views.push(view);
        }

        let ring_textures: [D3d11Texture2D; NV12_RING_SIZE] = textures
            .try_into()
            .map_err(|_| "failed to build NV12 ring textures".to_string())?;
        let ring_output_views: [D3d11VideoProcessorOutputView; NV12_RING_SIZE] =
            views
                .try_into()
                .map_err(|_| "failed to build NV12 ring views".to_string())?;

        log_info(
            "gpu_win",
            format!(
                "Initialized ID3D11VideoProcessorBlt NV12 ring ({src_w}x{src_h} -> {dst_w}x{dst_h}, {NV12_RING_SIZE} VRAM surfaces)"
            ),
        );

        Ok(VideoProcessorState {
            src_w,
            src_h,
            dst_w,
            dst_h,
            enumerator,
            processor,
            ring_textures,
            ring_output_views,
        })
    }

    fn acquire_once(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<CapturedNv12Frame>, (HResult, String)> {
        let Some(frame_guard) = self
            .duplication
            .acquire_next_frame(timeout_ms)
            .map_err(|hr| {
                (
                    hr,
                    format!("DXGI AcquireNextFrame failed: 0x{:08X}", hr as u32),
                )
            })?
        else {
            return Ok(None);
        };

        let src_tex = frame_guard
            .texture2d()
            .map_err(|e| (e, format!("QI ID3D11Texture2D failed: 0x{:08X}", e as u32)))?;

        let desc = src_tex.desc();
        if desc.width == 0 || desc.height == 0 {
            return Err((
                DXGI_ERROR_INVALID_CALL,
                "DXGI frame has zero dimensions".into(),
            ));
        }

        let (dst_w, dst_h) = self.compute_target_dims(desc.width, desc.height);
        let needs_vp = match &self.vp {
            Some(vp) => {
                vp.src_w != desc.width
                    || vp.src_h != desc.height
                    || vp.dst_w != dst_w
                    || vp.dst_h != dst_h
            }
            None => true,
        };
        if needs_vp {
            let new_vp = Self::build_video_processor(
                &self.device,
                &self.video_device,
                &self.video_context,
                desc.width,
                desc.height,
                dst_w,
                dst_h,
            )
            .map_err(|e| (DXGI_ERROR_INVALID_CALL, e))?;
            self.vp = Some(new_vp);
            self.ring_cursor = 0;
        }

        let vp = self.vp.as_ref().expect("video processor initialized");
        let slot = self.ring_cursor % NV12_RING_SIZE;
        self.ring_cursor = self.ring_cursor.wrapping_add(1);

        let vpiv_desc = D3d11VideoProcessorInputViewDesc {
            fourcc: 0,
            view_dimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            mip_slice: 0,
            array_slice: 0,
        };
        let input_view = self
            .video_device
            .create_video_processor_input_view(&src_tex, &vp.enumerator, &vpiv_desc)
            .map_err(|hr| {
                (
                    hr,
                    format!("CreateVideoProcessorInputView failed: 0x{:08X}", hr as u32),
                )
            })?;

        self.video_context
            .video_processor_blt(&vp.processor, &vp.ring_output_views[slot], &input_view)
            .map_err(|hr| {
                (
                    hr,
                    format!("VideoProcessorBlt(NV12) failed: 0x{:08X}", hr as u32),
                )
            })?;

        drop(input_view);
        drop(src_tex);
        drop(frame_guard);

        Ok(Some(CapturedNv12Frame {
            texture: vp.ring_textures[slot].clone(),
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
            Err((hr, msg)) if hr == DXGI_ERROR_ACCESS_LOST || hr == DXGI_ERROR_INVALID_CALL => {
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
            texture: vp.ring_textures[slot].clone(),
            width: vp.dst_w,
            height: vp.dst_h,
            src_width: vp.src_w,
            src_height: vp.src_h,
            ring_index: slot,
        })
    }
}

/// Create a GPU VRAM `DXGI_FORMAT_NV12` texture populated with a deterministic moving test pattern
/// (for headless/CI verification and 1080p@240fps hardware encoder benchmarks).
pub fn create_test_nv12_texture(
    device: &D3d11Device,
    width: u32,
    height: u32,
    phase: u32,
) -> Result<D3d11Texture2D, String> {
    let w = (width.max(16)) & !1;
    let h = (height.max(16)) & !1;
    let y_size = (w as usize) * (h as usize);
    let uv_size = (w as usize) * ((h as usize) / 2);
    let mut nv12 = vec![128u8; y_size + uv_size];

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

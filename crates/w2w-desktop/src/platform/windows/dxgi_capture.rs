//! Hardware-accelerated Windows DXGI 1.2 Desktop Duplication screen capturer
//! built on `crate::win_com::d3d11` (`DuplicationFrameGuard` + `MappedSubresource`).

use windows_sys::Win32::Foundation::RECT;

use crate::logger::{log_info, log_warn};
use crate::platform::{CaptureOutcome, PixelFormat, PlatformError, ScreenCapturer, ScreenFrame};
use crate::win_com::d3d11::{
    create_d3d11_device, D3d11Context, D3d11Device, D3d11Texture2D, D3d11Texture2dDesc,
    DxgiDuplication, DxgiOutput1, DxgiSampleDesc, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_USAGE_STAGING, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_INVALID_CALL, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
};
use crate::win_com::HResult;

/// Hardware-accelerated DXGI 1.2 Desktop Duplication screen capturer (120 FPS capable, ~0% idle CPU).
pub struct DxgiScreenCapturer {
    device: D3d11Device,
    context: D3d11Context,
    output1: DxgiOutput1,
    duplication: DxgiDuplication,
    capture_rect: RECT,
    staging: Option<D3d11Texture2D>,
    staging_w: u32,
    staging_h: u32,
    staging_fmt: u32,
    reusable_pixels: Vec<u8>,
}

impl DxgiScreenCapturer {
    pub fn new() -> Result<Self, PlatformError> {
        let (device, context) = create_d3d11_device(D3D11_CREATE_DEVICE_BGRA_SUPPORT)
            .map_err(PlatformError::CaptureFailed)?;

        let dxgi_device = device.query_dxgi_device().map_err(|hr| {
            PlatformError::CaptureFailed(format!("QI IDXGIDevice failed: 0x{:08X}", hr as u32))
        })?;
        let adapter = dxgi_device.get_adapter().map_err(|hr| {
            PlatformError::CaptureFailed(format!(
                "IDXGIDevice::GetAdapter failed: 0x{:08X}",
                hr as u32
            ))
        })?;
        let (output, capture_rect) = adapter.select_primary_output().map_err(|hr| {
            PlatformError::DisplayUnavailable(format!(
                "IDXGIAdapter::EnumOutputs failed: 0x{:08X}",
                hr as u32
            ))
        })?;
        let output1 = output.query_output1().map_err(|hr| {
            PlatformError::CaptureFailed(format!("QI IDXGIOutput1 failed: 0x{:08X}", hr as u32))
        })?;

        let duplication = output1.duplicate_output(&device).map_err(|hr| {
            PlatformError::CaptureFailed(format!(
                "IDXGIOutput1::DuplicateOutput failed: 0x{:08X}",
                hr as u32
            ))
        })?;

        log_info(
            "capture",
            format!(
                "DXGI capture locked to primary output rect ({}, {})..({}, {})",
                capture_rect.left, capture_rect.top, capture_rect.right, capture_rect.bottom
            ),
        );

        Ok(Self {
            device,
            context,
            output1,
            duplication,
            capture_rect,
            staging: None,
            staging_w: 0,
            staging_h: 0,
            staging_fmt: 0,
            reusable_pixels: Vec::new(),
        })
    }

    /// Virtual desktop rectangle of the captured DXGI monitor.
    pub fn capture_rect(&self) -> RECT {
        self.capture_rect
    }

    fn reinit_duplication(&mut self) -> Result<(), PlatformError> {
        self.staging = None;
        self.staging_w = 0;
        self.staging_h = 0;
        self.staging_fmt = 0;
        let new_dupl = self.output1.duplicate_output(&self.device).map_err(|hr| {
            PlatformError::CaptureFailed(format!(
                "IDXGIOutput1::DuplicateOutput re-init failed: 0x{:08X}",
                hr as u32
            ))
        })?;
        self.duplication = new_dupl;
        Ok(())
    }

    fn acquire_once(&mut self, timeout_ms: u32) -> Result<CaptureOutcome, (HResult, String)> {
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
            return Ok(CaptureOutcome::Unchanged);
        };

        let src_tex = frame_guard
            .texture2d()
            .map_err(|e| (e, format!("QI ID3D11Texture2D failed: 0x{:08X}", e as u32)))?;

        let desc = src_tex.desc();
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

        // Release duplication guard only after CopyResource completes; ensure staging texture first.
        // Drop borrows of `self.duplication` before mutating `self.staging` by copying into staging
        // only after creating staging if needed? Wait: `frame_guard` borrows `&self.duplication`!
        // Because Rust splits field borrows when `acquire_next_frame` is called on `self.duplication`,
        // we create staging directly via `self.device` inline or drop `frame_guard` after copy.
        let need_new_staging = self.staging.is_none()
            || self.staging_w != desc.width
            || self.staging_h != desc.height
            || self.staging_fmt != desc.format;
        if need_new_staging {
            let st_desc = D3d11Texture2dDesc {
                width: desc.width,
                height: desc.height,
                mip_levels: 1,
                array_size: 1,
                format: desc.format,
                sample_desc: DxgiSampleDesc {
                    count: 1,
                    quality: 0,
                },
                usage: D3D11_USAGE_STAGING,
                bind_flags: 0,
                cpu_access_flags: D3D11_CPU_ACCESS_READ,
                misc_flags: 0,
            };
            let tex = self
                .device
                .create_texture2d(&st_desc, None)
                .map_err(|e| (DXGI_ERROR_INVALID_CALL, e))?;
            self.staging = Some(tex);
            self.staging_w = desc.width;
            self.staging_h = desc.height;
            self.staging_fmt = desc.format;
        }

        let staging = self.staging.as_ref().expect("staging texture initialized");
        self.context.copy_resource(staging, &src_tex);

        // Explicitly drop src_tex & frame_guard so ReleaseFrame runs immediately after GPU copy!
        drop(src_tex);
        drop(frame_guard);

        let mapped = self.context.map_read(staging, 0).map_err(|hr| {
            (
                hr,
                format!("ID3D11DeviceContext::Map failed: 0x{:08X}", hr as u32),
            )
        })?;

        let w = desc.width as usize;
        let h = desc.height as usize;
        let row_bytes = w * 4;
        let pitch = mapped.row_pitch();
        if pitch < row_bytes {
            return Err((
                DXGI_ERROR_INVALID_CALL,
                format!("DXGI row pitch ({pitch}) < row bytes ({row_bytes})"),
            ));
        }

        self.reusable_pixels.resize(row_bytes * h, 0);
        // SAFETY: `mapped` is valid for `pitch * h` bytes and `reusable_pixels` has length `row_bytes * h`.
        unsafe {
            let src_base = mapped.data_ptr();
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
        }
        drop(mapped);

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
            Err((hr, msg)) if hr == DXGI_ERROR_ACCESS_LOST || hr == DXGI_ERROR_INVALID_CALL => {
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

//! Universal Windows Media Foundation Hardware MFT Video Decoder (H.264 & HEVC).
//!
//! Supports zero-copy D3D11 VRAM NV12 decoding (`decode_to_vram_nv12`) for the dedicated
//! D3D11 Flip-Model 240Hz viewer AND fast RGBA output (`decode_to_rgba`) for `egui` window mode.

#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::{null, null_mut};

use w2w_proto::VideoCodec;

use super::capture::create_d3d11_texture2d;
use super::com::{
    activate_friendly_name, activate_mft, attr_get_blob, attr_get_guid, attr_get_uint32,
    attr_get_uint64, attr_set_uint32, codec_api_set_value, create_d3d11_video_device,
    create_dxgi_device_manager, enum_mft_activates, shutdown_activate, unpack_u64, ComPtr,
    D3d11Box, D3d11MappedSubresource, D3d11Texture2dDesc, DxgiSampleDesc, Guid, HResult, MfGuard,
    MftOutputDataBuffer, MftRegisterTypeInfo, PropVariant, CODECAPI_AV_LOW_LATENCY_MODE,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, DXGI_FORMAT_NV12, IID_ICODECAPI, IID_ID3D11TEXTURE2D, IID_IMF2DBUFFER,
    IID_IMFDXGIBUFFER, IID_IMFMEDIAEVENTGENERATOR, MFT_CATEGORY_VIDEO_DECODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_EVENT_FLAG_NO_WAIT, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MEDIA_TYPE_VIDEO, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MF_VIDEO_FORMAT_H264, MF_VIDEO_FORMAT_HEVC, MF_VIDEO_FORMAT_NV12, ME_TRANSFORM_HAVE_OUTPUT,
    ME_TRANSFORM_NEED_INPUT, S_OK,
};
use super::mf_encoder::{
    create_input_bytes_sample, create_memory_sample, create_video_media_type, event_gen_get_type,
    mft_get_attributes, mft_get_output_available_type, mft_get_output_stream_info,
    mft_process_input, mft_process_message, mft_set_input_type, mft_set_output_type,
};
use crate::logger::{log_info, log_warn};
use crate::platform::ScreenFrame;

/// A decoded NV12 frame living directly in GPU VRAM (`DXGI_FORMAT_NV12`, single slice,
/// `D3D11_BIND_SHADER_RESOURCE`) ready for zero-copy D3D11 HLSL presentation.
pub struct DecodedVramFrame {
    pub texture: ComPtr,
    pub width: u32,
    pub height: u32,
}

/// Hardware-accelerated Windows Media Foundation Video Decoder (H.264 & HEVC).
pub struct MfHwDecoder {
    // Field drop order is CRITICAL: release child COM interfaces -> MFT -> activate -> DXGI/D3D11 -> MFShutdown LAST!
    event_gen: Option<ComPtr>,
    mft: Option<ComPtr>,
    activate: ComPtr,
    vram_out_tex: Option<ComPtr>,
    staging_nv12: Option<ComPtr>,
    _dxgi_mgr: Option<ComPtr>,
    context: ComPtr,
    device: ComPtr,
    codec: VideoCodec,
    mft_name: String,
    width: u32,
    height: u32,
    d3d11_active: bool,
    is_async: bool,
    provides_samples: bool,
    output_buf_size: u32,
    need_input_tokens: u32,
    next_pts_100ns: i64,
    vram_out_dims: (u32, u32),
    staging_dims: (u32, u32),
    rgba_scratch: Vec<u8>,
    _mf: MfGuard,
}

impl MfHwDecoder {
    /// Create a hardware Media Foundation decoder sharing an existing `ID3D11Device` + `ID3D11DeviceContext`
    /// (zero-copy VRAM output for `D3d11GamingViewer` or benchmarks).
    pub fn with_device(
        device: ComPtr,
        context: ComPtr,
        codec: VideoCodec,
        initial_width: u32,
        initial_height: u32,
    ) -> Result<Self, String> {
        let subtype = match codec {
            VideoCodec::H264 => MF_VIDEO_FORMAT_H264,
            VideoCodec::Hevc => MF_VIDEO_FORMAT_HEVC,
            other => {
                return Err(format!(
                    "MfHwDecoder only supports H.264 and HEVC, got {other:?}"
                ));
            }
        };

        let mf_guard = MfGuard::startup()?;
        let in_info = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: subtype,
        };

        // Try dedicated HW decoder MFTs first, then inbox DXVA/D3D11-capable sync/async MFTs
        // (Windows' built-in Microsoft H264/HEVC decoders register as SYNCMFT + D3D11-aware!).
        let mut activates = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&in_info),
            None,
        )
        .unwrap_or_default();

        if let Ok(extra) = enum_mft_activates(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&in_info),
            None,
        ) {
            activates.extend(extra);
        }

        if activates.is_empty() {
            return Err(format!(
                "No Windows Media Foundation decoder found for {codec:?}"
            ));
        }

        let w = (initial_width.max(64)) & !1;
        let h = (initial_height.max(64)) & !1;
        let mut last_err = String::from("no usable decoder MFT");

        for activate in activates {
            let name = activate_friendly_name(&activate);
            match Self::try_init_activate(
                device.clone(),
                context.clone(),
                activate,
                name.clone(),
                codec,
                subtype,
                w,
                h,
            ) {
                Ok(dec) => {
                    drop(mf_guard);
                    log_info(
                        "gpu_win",
                        format!(
                            "MfHwDecoder ready: '{}' ({:?}, {}x{}, d3d11_hw={}, async={})",
                            dec.mft_name, dec.codec, dec.width, dec.height, dec.d3d11_active, dec.is_async
                        ),
                    );
                    return Ok(dec);
                }
                Err(err) => {
                    log_warn("gpu_win", format!("MF decoder '{name}' skipped: {err}"));
                    last_err = format!("{name}: {err}");
                }
            }
        }

        Err(format!(
            "Failed to initialize MF decoder ({codec:?}): {last_err}"
        ))
    }

    /// Create a standalone `MfHwDecoder` owning its own hardware D3D11 video device (used by `AutoVideoDecoder`).
    pub fn new(codec: VideoCodec, initial_width: u32, initial_height: u32) -> Result<Self, String> {
        let (device, context) = create_d3d11_video_device()?;
        Self::with_device(device, context, codec, initial_width, initial_height)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_init_activate(
        device: ComPtr,
        context: ComPtr,
        activate: ComPtr,
        mft_name: String,
        codec: VideoCodec,
        subtype: Guid,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let mft = activate_mft(&activate)?;

        let mut is_async = false;
        if let Ok(attrs) = mft_get_attributes(&mft) {
            if attr_get_uint32(&attrs, &MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                attr_set_uint32(&attrs, &MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|hr| format!("MF_TRANSFORM_ASYNC_UNLOCK failed: 0x{:08X}", hr as u32))?;
                is_async = true;
            }
            let _ = attr_set_uint32(&attrs, &MF_LOW_LATENCY, 1);
        }

        if let Ok(api) = mft.query_interface(&IID_ICODECAPI) {
            let _ = codec_api_set_value(
                &api,
                &CODECAPI_AV_LOW_LATENCY_MODE,
                PropVariant::from_bool(true),
            );
        }

        // Attach IMFDXGIDeviceManager to unlock zero-copy hardware D3D11 DXVA decoding.
        let mut dxgi_mgr_opt = None;
        let mut d3d11_active = false;
        if let Ok((mgr, _token)) = create_dxgi_device_manager(&device) {
            if mft_process_message(&mft, MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_ptr() as usize).is_ok()
            {
                d3d11_active = true;
                dxgi_mgr_opt = Some(mgr);
            }
        }

        let in_type = create_video_media_type(&subtype, width, height, 240, None)?;
        mft_set_input_type(&mft, 0, &in_type)
            .map_err(|hr| format!("Decoder SetInputType({codec:?}) failed: 0x{:08X}", hr as u32))?;

        let (out_w, out_h) = select_nv12_output_type(&mft, width, height)?;

        let stream_info = mft_get_output_stream_info(&mft, 0).unwrap_or_default();
        let provides_samples = d3d11_active
            || (stream_info.dw_flags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))
                != 0;
        let output_buf_size = stream_info
            .cb_size
            .max(out_w.saturating_mul(out_h).saturating_mul(3) / 2)
            .max(512 * 1024);

        let event_gen = if is_async {
            Some(
                mft.query_interface(&IID_IMFMEDIAEVENTGENERATOR)
                    .map_err(|hr| format!("QI IMFMediaEventGenerator failed: 0x{:08X}", hr as u32))?,
            )
        } else {
            None
        };

        mft_process_message(&mft, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|hr| format!("NOTIFY_BEGIN_STREAMING failed: 0x{:08X}", hr as u32))?;
        mft_process_message(&mft, MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|hr| format!("NOTIFY_START_OF_STREAM failed: 0x{:08X}", hr as u32))?;

        let own_mf = MfGuard::startup()?;

        Ok(Self {
            event_gen,
            mft: Some(mft),
            activate,
            vram_out_tex: None,
            staging_nv12: None,
            _dxgi_mgr: dxgi_mgr_opt,
            context,
            device,
            codec,
            mft_name,
            width: out_w,
            height: out_h,
            d3d11_active,
            is_async,
            provides_samples,
            output_buf_size,
            need_input_tokens: 0,
            next_pts_100ns: 0,
            vram_out_dims: (0, 0),
            staging_dims: (0, 0),
            rgba_scratch: Vec::new(),
            _mf: own_mf,
        })
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    pub fn mft_name(&self) -> &str {
        &self.mft_name
    }

    pub fn is_d3d11_hw(&self) -> bool {
        self.d3d11_active
    }

    pub fn device(&self) -> &ComPtr {
        &self.device
    }

    pub fn context(&self) -> &ComPtr {
        &self.context
    }

    /// Feed one Annex-B access unit and drain the decoded `IMFSample` (handling `MF_E_TRANSFORM_STREAM_CHANGE`).
    fn decode_sample(&mut self, annex_b: &[u8]) -> Result<Option<ComPtr>, String> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        let sample_in = create_input_bytes_sample(annex_b, self.next_pts_100ns, 41_666)?;
        self.next_pts_100ns = self.next_pts_100ns.saturating_add(41_666);

        if self.is_async {
            let event_gen = self
                .event_gen
                .as_ref()
                .ok_or("async decoder missing event generator")?
                .clone();

            let mut pre_sample: Option<ComPtr> = None;
            while self.need_input_tokens == 0 {
                let ev = event_gen_get_type(&event_gen, 0)?;
                match ev {
                    ME_TRANSFORM_NEED_INPUT => self.need_input_tokens += 1,
                    ME_TRANSFORM_HAVE_OUTPUT => {
                        if let Some(s) = self.process_output_sample()? {
                            pre_sample = Some(s);
                        }
                    }
                    _ => {}
                }
            }
            self.need_input_tokens -= 1;
            let mft = self.mft.as_ref().ok_or("decoder MFT already dropped")?;
            mft_process_input(mft, 0, &sample_in)
                .map_err(|hr| format!("Async decoder ProcessInput failed: 0x{:08X}", hr as u32))?;

            if let Some(s) = pre_sample {
                if let Ok(ME_TRANSFORM_HAVE_OUTPUT) =
                    event_gen_get_type(&event_gen, MF_EVENT_FLAG_NO_WAIT)
                {
                    if let Some(s2) = self.process_output_sample()? {
                        return Ok(Some(s2));
                    }
                }
                return Ok(Some(s));
            }

            for _ in 0..8 {
                let ev = event_gen_get_type(&event_gen, 0)?;
                match ev {
                    ME_TRANSFORM_HAVE_OUTPUT => {
                        return self.process_output_sample();
                    }
                    ME_TRANSFORM_NEED_INPUT => {
                        self.need_input_tokens += 1;
                        if let Ok(ME_TRANSFORM_HAVE_OUTPUT) =
                            event_gen_get_type(&event_gen, MF_EVENT_FLAG_NO_WAIT)
                        {
                            return self.process_output_sample();
                        }
                        return Ok(None);
                    }
                    _ => {}
                }
            }
            return Ok(None);
        }

        // Synchronous MFT (including Microsoft H.264 & HEVC DXVA/D3D11 hardware decoders).
        let mut latest_sample: Option<ComPtr> = None;
        let mft_res = {
            let mft = self.mft.as_ref().ok_or("decoder MFT already dropped")?;
            mft_process_input(mft, 0, &sample_in)
        };
        match mft_res {
            Ok(()) => {}
            Err(hr) if hr == MF_E_NOTACCEPTING => {
                // Drain output first, then re-submit input.
                latest_sample = self.process_output_sample()?;
                let mft = self.mft.as_ref().ok_or("decoder MFT already dropped")?;
                mft_process_input(mft, 0, &sample_in)
                    .map_err(|e| format!("Decoder ProcessInput retry failed: 0x{:08X}", e as u32))?;
            }
            Err(hr) => {
                return Err(format!("Decoder ProcessInput failed: 0x{:08X}", hr as u32));
            }
        }

        // Drain all ready outputs (handles MF_E_TRANSFORM_STREAM_CHANGE automatically in-place).
        for _ in 0..4 {
            match self.process_output_sample()? {
                Some(s) => latest_sample = Some(s),
                None => break,
            }
        }

        Ok(latest_sample)
    }

    fn process_output_sample(&mut self) -> Result<Option<ComPtr>, String> {
        for _attempt in 0..3 {
            let mut owned_sample: Option<ComPtr> = None;
            let mut out_buf = MftOutputDataBuffer::default();
            if !self.provides_samples {
                let s = create_memory_sample(self.output_buf_size)?;
                out_buf.p_sample = s.as_ptr();
                owned_sample = Some(s);
            }

            let mft = self.mft.as_ref().ok_or("decoder MFT already dropped")?;
            let mut status: u32 = 0;
            let hr = unsafe {
                let f: unsafe extern "system" fn(
                    *mut c_void,
                    u32,
                    u32,
                    *mut MftOutputDataBuffer,
                    *mut u32,
                ) -> HResult = transmute(mft.vtbl_slot(25));
                f(mft.as_ptr(), 0, 1, &mut out_buf, &mut status)
            };

            if !out_buf.p_events.is_null() {
                let _drop_ev = ComPtr::from_raw(out_buf.p_events);
            }

            if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                let (w, h) = select_nv12_output_type(mft, self.width, self.height)?;
                self.width = w;
                self.height = h;
                if let Ok(info) = mft_get_output_stream_info(mft, 0) {
                    self.provides_samples = self.d3d11_active
                        || (info.dw_flags
                            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES
                                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))
                            != 0;
                    self.output_buf_size = info
                        .cb_size
                        .max(w.saturating_mul(h).saturating_mul(3) / 2)
                        .max(512 * 1024);
                }
                continue;
            }
            if hr < S_OK {
                return Err(format!(
                    "IMFTransform::ProcessOutput(decoder) failed: 0x{:08X}",
                    hr as u32
                ));
            }

            let sample = if self.provides_samples {
                ComPtr::from_raw(out_buf.p_sample)
            } else {
                owned_sample
            };
            return Ok(sample);
        }
        Ok(None)
    }

    fn ensure_vram_out_tex(&mut self, w: u32, h: u32) -> Result<&ComPtr, String> {
        if self.vram_out_tex.is_some() && self.vram_out_dims == (w, h) {
            return Ok(self.vram_out_tex.as_ref().unwrap());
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
            bind_flags: D3D11_BIND_SHADER_RESOURCE,
            cpu_access_flags: 0,
            misc_flags: 0,
        };
        let tex = create_d3d11_texture2d(&self.device, &desc, None)?;
        self.vram_out_tex = Some(tex);
        self.vram_out_dims = (w, h);
        Ok(self.vram_out_tex.as_ref().unwrap())
    }

    fn ensure_staging_nv12(&mut self, w: u32, h: u32) -> Result<&ComPtr, String> {
        if self.staging_nv12.is_some() && self.staging_dims == (w, h) {
            return Ok(self.staging_nv12.as_ref().unwrap());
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
            usage: D3D11_USAGE_STAGING,
            bind_flags: 0,
            cpu_access_flags: D3D11_CPU_ACCESS_READ,
            misc_flags: 0,
        };
        let tex = create_d3d11_texture2d(&self.device, &desc, None)?;
        self.staging_nv12 = Some(tex);
        self.staging_dims = (w, h);
        Ok(self.staging_nv12.as_ref().unwrap())
    }

    /// Decode one Annex-B frame directly to a zero-copy GPU VRAM `DXGI_FORMAT_NV12` texture
    /// (`D3D11_BIND_SHADER_RESOURCE`, single slice) for `D3d11GamingViewer`.
    pub fn decode_to_vram_nv12(
        &mut self,
        annex_b: &[u8],
    ) -> Result<Option<DecodedVramFrame>, String> {
        let Some(sample) = self.decode_sample(annex_b)? else {
            return Ok(None);
        };
        let w = self.width;
        let h = self.height;

        let media_buf = sample_get_buffer_by_index(&sample, 0)?;

        // Fast path: D3D11 DXVA output surface -> GPU-only CopySubresourceRegion into single-slice NV12 texture!
        if let Ok(dxgi_buf) = media_buf.query_interface(&IID_IMFDXGIBUFFER) {
            let (src_tex, sub_idx) = dxgi_buffer_get_texture(&dxgi_buf)?;
            let dst_tex = self.ensure_vram_out_tex(w, h)?.clone();
            let src_box = D3d11Box {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            unsafe {
                // ID3D11DeviceContext::CopySubresourceRegion (slot 46)
                let copy_sub: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    u32,
                    *mut c_void,
                    u32,
                    *const D3d11Box,
                ) = transmute(self.context.vtbl_slot(46));
                copy_sub(
                    self.context.as_ptr(),
                    dst_tex.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    src_tex.as_ptr(),
                    sub_idx,
                    &src_box,
                );
            }
            return Ok(Some(DecodedVramFrame {
                texture: dst_tex,
                width: w,
                height: h,
            }));
        }

        // Software MFT fallback: upload CPU NV12 buffer to VRAM texture via UpdateSubresource.
        let (nv12_bytes, pitch) = extract_cpu_nv12(&media_buf, w, h)?;
        let dst_tex = self.ensure_vram_out_tex(w, h)?.clone();
        unsafe {
            // ID3D11DeviceContext::UpdateSubresource (slot 48)
            let upd: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                u32,
                *const D3d11Box,
                *const c_void,
                u32,
                u32,
            ) = transmute(self.context.vtbl_slot(48));
            upd(
                self.context.as_ptr(),
                dst_tex.as_ptr(),
                0,
                null(),
                nv12_bytes.as_ptr().cast(),
                pitch,
                0,
            );
        }
        Ok(Some(DecodedVramFrame {
            texture: dst_tex,
            width: w,
            height: h,
        }))
    }

    /// Decode one Annex-B frame to tightly packed RGBA8888 (for standard `egui` window mode).
    pub fn decode_to_rgba(&mut self, annex_b: &[u8]) -> Result<Option<ScreenFrame>, String> {
        let Some(sample) = self.decode_sample(annex_b)? else {
            return Ok(None);
        };
        let w = self.width;
        let h = self.height;
        let media_buf = sample_get_buffer_by_index(&sample, 0)?;

        let rgba_len = (w as usize) * (h as usize) * 4;
        if self.rgba_scratch.len() != rgba_len {
            self.rgba_scratch.resize(rgba_len, 255);
        }

        if let Ok(dxgi_buf) = media_buf.query_interface(&IID_IMFDXGIBUFFER) {
            let (src_tex, sub_idx) = dxgi_buffer_get_texture(&dxgi_buf)?;
            let staging = self.ensure_staging_nv12(w, h)?.clone();
            let src_box = D3d11Box {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            unsafe {
                let copy_sub: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    u32,
                    *mut c_void,
                    u32,
                    *const D3d11Box,
                ) = transmute(self.context.vtbl_slot(46));
                copy_sub(
                    self.context.as_ptr(),
                    staging.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    src_tex.as_ptr(),
                    sub_idx,
                    &src_box,
                );

                // ID3D11DeviceContext::Map (slot 14)
                let map_fn: unsafe extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    u32,
                    u32,
                    u32,
                    *mut D3d11MappedSubresource,
                ) -> HResult = transmute(self.context.vtbl_slot(14));
                let mut mapped = D3d11MappedSubresource::default();
                let hr = map_fn(
                    self.context.as_ptr(),
                    staging.as_ptr(),
                    0,
                    D3D11_MAP_READ,
                    0,
                    &mut mapped,
                );
                if hr < S_OK || mapped.p_data.is_null() {
                    return Err(format!("Staging NV12 Map failed: 0x{:08X}", hr as u32));
                }

                let pitch = mapped.row_pitch as usize;
                let total_bytes = pitch * ((h as usize) + (h as usize) / 2);
                let src_slice = std::slice::from_raw_parts(mapped.p_data as *const u8, total_bytes);
                nv12_to_rgba_bt709(src_slice, pitch, w as usize, h as usize, &mut self.rgba_scratch);

                // ID3D11DeviceContext::Unmap (slot 15)
                let unmap_fn: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) =
                    transmute(self.context.vtbl_slot(15));
                unmap_fn(self.context.as_ptr(), staging.as_ptr(), 0);
            }
        } else {
            let (nv12_bytes, pitch) = extract_cpu_nv12(&media_buf, w, h)?;
            nv12_to_rgba_bt709(
                &nv12_bytes,
                pitch as usize,
                w as usize,
                h as usize,
                &mut self.rgba_scratch,
            );
        }

        let sf = ScreenFrame::new(w, h, self.rgba_scratch.clone()).map_err(|e| e.to_string())?;
        Ok(Some(sf))
    }
}

impl Drop for MfHwDecoder {
    fn drop(&mut self) {
        if let Some(mft) = &self.mft {
            let _ = mft_process_message(mft, MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = mft_process_message(mft, MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
        self.event_gen = None;
        self.mft = None;
        shutdown_activate(&self.activate);
    }
}

fn read_display_aperture(mt: &ComPtr) -> Option<(u32, u32)> {
    // MFVideoArea = { MFOffset OffsetX (4B), MFOffset OffsetY (4B), SIZE Area (cx: i32, cy: i32) } = 16 bytes
    let mut blob = [0u8; 16];
    for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        if let Ok(n) = attr_get_blob(mt, key, &mut blob) {
            if n >= 16 {
                let cx = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
                let cy = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
                if cx >= 16 && cy >= 16 {
                    return Some((cx as u32, cy as u32));
                }
            }
        }
    }
    None
}

fn select_nv12_output_type(mft: &ComPtr, fallback_w: u32, fallback_h: u32) -> Result<(u32, u32), String> {
    for idx in 0..32u32 {
        let Ok(mt) = mft_get_output_available_type(mft, 0, idx) else {
            break;
        };
        if attr_get_guid(&mt, &MF_MT_SUBTYPE).ok() == Some(MF_VIDEO_FORMAT_NV12) {
            mft_set_output_type(mft, 0, &mt)
                .map_err(|hr| format!("Decoder SetOutputType(NV12) failed: 0x{:08X}", hr as u32))?;
            // Prefer exact cropped display aperture (e.g. 1920x1080 instead of 1920x1088 macroblock size!).
            if let Some((aw, ah)) = read_display_aperture(&mt) {
                return Ok((aw & !1, ah & !1));
            }
            let (w, h) = attr_get_uint64(&mt, &MF_MT_FRAME_SIZE)
                .map(unpack_u64)
                .unwrap_or((fallback_w, fallback_h));
            return Ok((w.max(16) & !1, h.max(16) & !1));
        }
    }
    Err("Decoder did not offer MFVideoFormat_NV12 output type".into())
}

fn sample_get_buffer_by_index(sample: &ComPtr, idx: u32) -> Result<ComPtr, String> {
    unsafe {
        // IMFSample::GetBufferByIndex (slot 40)
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult =
            transmute(sample.vtbl_slot(40));
        let mut raw: *mut c_void = null_mut();
        let hr = f(sample.as_ptr(), idx, &mut raw);
        if hr < S_OK {
            return Err(format!("IMFSample::GetBufferByIndex failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or_else(|| "GetBufferByIndex returned null".into())
    }
}

fn dxgi_buffer_get_texture(dxgi_buf: &ComPtr) -> Result<(ComPtr, u32), String> {
    unsafe {
        // IMFDXGIBuffer::GetResource (slot 3)
        let get_res: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult =
            transmute(dxgi_buf.vtbl_slot(3));
        let mut raw: *mut c_void = null_mut();
        let hr = get_res(dxgi_buf.as_ptr(), &IID_ID3D11TEXTURE2D, &mut raw);
        if hr < S_OK {
            return Err(format!("IMFDXGIBuffer::GetResource failed: 0x{:08X}", hr as u32));
        }
        let tex = ComPtr::from_raw(raw).ok_or("IMFDXGIBuffer::GetResource returned null")?;

        // IMFDXGIBuffer::GetSubresourceIndex (slot 4)
        let get_idx: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult =
            transmute(dxgi_buf.vtbl_slot(4));
        let mut sub_idx: u32 = 0;
        let _ = get_idx(dxgi_buf.as_ptr(), &mut sub_idx);
        Ok((tex, sub_idx))
    }
}

fn extract_cpu_nv12(media_buf: &ComPtr, w: u32, h: u32) -> Result<(Vec<u8>, u32), String> {
    let total_rows = (h as usize) + (h as usize) / 2;
    if let Ok(buf2d) = media_buf.query_interface(&IID_IMF2DBUFFER) {
        unsafe {
            // IMF2DBuffer::Lock2D (slot 3), Unlock2D (slot 4)
            let lock2d: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut i32) -> HResult =
                transmute(buf2d.vtbl_slot(3));
            let mut scan0: *mut u8 = null_mut();
            let mut pitch: i32 = 0;
            let hr = lock2d(buf2d.as_ptr(), &mut scan0, &mut pitch);
            if hr >= S_OK && !scan0.is_null() && pitch >= w as i32 {
                let p = pitch as usize;
                let slice = std::slice::from_raw_parts(scan0, p * total_rows);
                let out = slice.to_vec();
                let unlock2d: unsafe extern "system" fn(*mut c_void) -> HResult =
                    transmute(buf2d.vtbl_slot(4));
                let _ = unlock2d(buf2d.as_ptr());
                return Ok((out, pitch as u32));
            }
        }
    }

    unsafe {
        let lock_fn: unsafe extern "system" fn(
            *mut c_void,
            *mut *mut u8,
            *mut u32,
            *mut u32,
        ) -> HResult = transmute(media_buf.vtbl_slot(3));
        let mut ptr: *mut u8 = null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        let hr = lock_fn(media_buf.as_ptr(), &mut ptr, &mut max_len, &mut cur_len);
        if hr < S_OK || ptr.is_null() {
            return Err(format!("Decoder buffer Lock failed: 0x{:08X}", hr as u32));
        }
        let needed = (w as usize) * total_rows;
        let avail = (cur_len as usize).max(needed);
        let slice = std::slice::from_raw_parts(ptr, avail.min(max_len as usize));
        let out = slice.to_vec();
        let unlock_fn: unsafe extern "system" fn(*mut c_void) -> HResult =
            transmute(media_buf.vtbl_slot(4));
        let _ = unlock_fn(media_buf.as_ptr());
        Ok((out, w))
    }
}

/// Fast integer BT.709 NV12 -> tightly packed RGBA8888 converter.
pub fn nv12_to_rgba_bt709(src: &[u8], pitch: usize, width: usize, height: usize, dst: &mut [u8]) {
    let uv_base = pitch * height;
    let half_w = width / 2;
    let half_h = height / 2;
    let dst_row_bytes = width * 4;

    if src.len() < uv_base + pitch * half_h || dst.len() < dst_row_bytes * height {
        return;
    }

    for y2 in 0..half_h {
        let y_row0 = &src[(y2 * 2) * pitch..(y2 * 2) * pitch + width];
        let y_row1 = &src[(y2 * 2 + 1) * pitch..(y2 * 2 + 1) * pitch + width];
        let uv_row = &src[uv_base + y2 * pitch..uv_base + y2 * pitch + width];

        let (d0, rest) = dst[(y2 * 2) * dst_row_bytes..].split_at_mut(dst_row_bytes);
        let d1 = &mut rest[..dst_row_bytes];

        for x2 in 0..half_w {
            let u = uv_row[x2 * 2] as i32 - 128;
            let v = uv_row[x2 * 2 + 1] as i32 - 128;

            // BT.709 studio-range fixed-point (scaled by 256):
            // R = 1.164*(Y-16) + 1.793*V
            // G = 1.164*(Y-16) - 0.213*U - 0.533*V
            // B = 1.164*(Y-16) + 2.112*U
            let r_v = 459 * v;
            let g_uv = -55 * u - 136 * v;
            let b_u = 541 * u;

            let dx0 = x2 * 2;
            let dx1 = dx0 + 1;
            let o0 = dx0 * 4;
            let o1 = dx1 * 4;

            let c00 = 298 * (y_row0[dx0] as i32 - 16) + 128;
            d0[o0] = ((c00 + r_v) >> 8).clamp(0, 255) as u8;
            d0[o0 + 1] = ((c00 + g_uv) >> 8).clamp(0, 255) as u8;
            d0[o0 + 2] = ((c00 + b_u) >> 8).clamp(0, 255) as u8;
            d0[o0 + 3] = 255;

            let c01 = 298 * (y_row0[dx1] as i32 - 16) + 128;
            d0[o1] = ((c01 + r_v) >> 8).clamp(0, 255) as u8;
            d0[o1 + 1] = ((c01 + g_uv) >> 8).clamp(0, 255) as u8;
            d0[o1 + 2] = ((c01 + b_u) >> 8).clamp(0, 255) as u8;
            d0[o1 + 3] = 255;

            let c10 = 298 * (y_row1[dx0] as i32 - 16) + 128;
            d1[o0] = ((c10 + r_v) >> 8).clamp(0, 255) as u8;
            d1[o0 + 1] = ((c10 + g_uv) >> 8).clamp(0, 255) as u8;
            d1[o0 + 2] = ((c10 + b_u) >> 8).clamp(0, 255) as u8;
            d1[o0 + 3] = 255;

            let c11 = 298 * (y_row1[dx1] as i32 - 16) + 128;
            d1[o1] = ((c11 + r_v) >> 8).clamp(0, 255) as u8;
            d1[o1 + 1] = ((c11 + g_uv) >> 8).clamp(0, 255) as u8;
            d1[o1 + 2] = ((c11 + b_u) >> 8).clamp(0, 255) as u8;
            d1[o1 + 3] = 255;
        }
    }
}

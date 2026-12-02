//! Universal Windows Media Foundation Hardware Async MFT Video Encoder (H.264 & HEVC).
//!
//! Works across NVIDIA NVENC, AMD AMF, and Intel QSV via OS `mfplat.dll` with zero external
//! SDK or FFmpeg dependencies, ingesting `ID3D11Texture2D` NV12 VRAM surfaces directly via
//! `IMFDXGIDeviceManager` + `MFCreateDXGISurfaceBuffer` (0 MB/s PCIe CPU readback).

#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::transmute;
use std::ptr::null_mut;

use w2w_proto::VideoCodec;

use super::com::{
    activate_friendly_name, activate_mft, attr_get_guid, attr_get_uint32, attr_set_guid,
    attr_set_uint32, attr_set_uint64, codec_api_set_value, create_dxgi_device_manager,
    enum_mft_activates, load_mfplat, pack_u64, shutdown_activate, ComPtr, Guid, HResult, MfGuard,
    MftOutputDataBuffer, MftOutputStreamInfo, MftRegisterTypeInfo, PropVariant,
    CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
    CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED,
    CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
    CODECAPI_AV_ENC_MPV_GOP_SIZE, CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME,
    CODECAPI_AV_LOW_LATENCY_MODE, IID_ICODECAPI, IID_ID3D11TEXTURE2D, IID_IMFMEDIAEVENTGENERATOR,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_EVENT_FLAG_NO_WAIT, MF_E_NO_EVENTS_AVAILABLE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MEDIA_TYPE_VIDEO, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_SAMPLE_EXTENSION_CLEAN_POINT, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MF_VIDEO_FORMAT_H264, MF_VIDEO_FORMAT_HEVC, MF_VIDEO_FORMAT_NV12,
    MF_VIDEO_INTERLACE_PROGRESSIVE, ME_TRANSFORM_HAVE_OUTPUT, ME_TRANSFORM_NEED_INPUT, S_OK,
};
use crate::logger::{log_info, log_warn};

/// Configuration for [`MfHwEncoder`].
#[derive(Debug, Clone, Copy)]
pub struct MfEncoderConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

/// Hardware-accelerated Windows Media Foundation Async MFT video encoder (NVENC / AMF / QSV).
pub struct MfHwEncoder {
    // Field drop order is CRITICAL: release child COM interfaces -> MFT -> activate -> DXGI mgr -> MFShutdown LAST!
    event_gen: Option<ComPtr>,
    codec_api: Option<ComPtr>,
    mft: Option<ComPtr>,
    activate: ComPtr,
    _dxgi_mgr: ComPtr,
    codec: VideoCodec,
    mft_name: String,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    frame_duration_100ns: i64,
    next_pts_100ns: i64,
    provides_samples: bool,
    output_buf_size: u32,
    need_input_tokens: u32,
    is_async: bool,
    _mf: MfGuard,
}

impl MfHwEncoder {
    /// Create a hardware Media Foundation encoder bound to `d3d11_device` (zero-copy VRAM input).
    pub fn new(d3d11_device: &ComPtr, cfg: MfEncoderConfig) -> Result<Self, String> {
        let subtype = match cfg.codec {
            VideoCodec::H264 => MF_VIDEO_FORMAT_H264,
            VideoCodec::Hevc => MF_VIDEO_FORMAT_HEVC,
            other => {
                return Err(format!(
                    "MfHwEncoder only supports H.264 and HEVC, got {other:?}"
                ));
            }
        };

        let width = (cfg.width.max(64)) & !1;
        let height = (cfg.height.max(64)) & !1;
        let fps = cfg.fps.clamp(15, 240);
        let bitrate_bps = cfg.bitrate_bps.clamp(1_000_000, 120_000_000);

        let mf_guard = MfGuard::startup()?;
        let out_info = MftRegisterTypeInfo {
            guid_major_type: MF_MEDIA_TYPE_VIDEO,
            guid_subtype: subtype,
        };
        let activates = enum_mft_activates(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&out_info),
        )?;
        if activates.is_empty() {
            return Err(format!(
                "No Windows Media Foundation hardware encoder found for {:?}",
                cfg.codec
            ));
        }

        let mut last_err = String::from("no usable hardware encoder MFT");
        for activate in activates {
            let name = activate_friendly_name(&activate);
            match Self::try_init_activate(
                d3d11_device,
                activate,
                name.clone(),
                cfg.codec,
                subtype,
                width,
                height,
                fps,
                bitrate_bps,
            ) {
                Ok(enc) => {
                    drop(mf_guard);
                    log_info(
                        "gpu_win",
                        format!(
                            "MfHwEncoder ready: '{}' ({:?}, {}x{} @ {}fps, {} kbps, async={})",
                            enc.mft_name,
                            enc.codec,
                            enc.width,
                            enc.height,
                            enc.fps,
                            enc.bitrate_bps / 1000,
                            enc.is_async
                        ),
                    );
                    return Ok(enc);
                }
                Err(err) => {
                    log_warn(
                        "gpu_win",
                        format!("Hardware MFT encoder '{name}' skipped: {err}"),
                    );
                    last_err = format!("{name}: {err}");
                }
            }
        }

        Err(format!(
            "Failed to initialize hardware MF encoder ({:?}): {last_err}",
            cfg.codec
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn try_init_activate(
        d3d11_device: &ComPtr,
        activate: ComPtr,
        mft_name: String,
        codec: VideoCodec,
        subtype: Guid,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let mft = activate_mft(&activate)?;

        // Check & unlock Async MFT attributes.
        let mut is_async = false;
        if let Ok(attrs) = mft_get_attributes(&mft) {
            if attr_get_uint32(&attrs, &MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                attr_set_uint32(&attrs, &MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|hr| format!("MF_TRANSFORM_ASYNC_UNLOCK failed: 0x{:08X}", hr as u32))?;
                is_async = true;
            }
            let _ = attr_set_uint32(&attrs, &MF_LOW_LATENCY, 1);
        }

        // Bind shared D3D11 device via IMFDXGIDeviceManager for 0-copy VRAM NV12 input.
        let (dxgi_mgr, _reset_token) = create_dxgi_device_manager(d3d11_device)?;
        mft_process_message(&mft, MFT_MESSAGE_SET_D3D_MANAGER, dxgi_mgr.as_ptr() as usize)
            .map_err(|hr| format!("MFT_MESSAGE_SET_D3D_MANAGER failed: 0x{:08X}", hr as u32))?;

        let codec_api = mft.query_interface(&IID_ICODECAPI).ok();
        if let Some(api) = &codec_api {
            configure_low_latency_codec_api(api, bitrate_bps, fps);
        }

        // Configure Output Media Type (H.264 / HEVC) FIRST (required by MF encoders).
        let out_type = create_video_media_type(
            &subtype,
            width,
            height,
            fps,
            Some(bitrate_bps),
        )?;
        mft_set_output_type(&mft, 0, &out_type)
            .map_err(|hr| format!("SetOutputType({codec:?}) failed: 0x{:08X}", hr as u32))?;

        // Configure Input Media Type (NV12).
        let in_type = create_video_media_type(&MF_VIDEO_FORMAT_NV12, width, height, fps, None)?;
        if let Err(hr1) = mft_set_input_type(&mft, 0, &in_type) {
            // Fallback: pick NV12 from GetInputAvailableType and stamp frame size & rate.
            let mut set_ok = false;
            for idx in 0..16u32 {
                let Ok(avail) = mft_get_input_available_type(&mft, 0, idx) else {
                    break;
                };
                if attr_get_guid(&avail, &MF_MT_SUBTYPE).ok() == Some(MF_VIDEO_FORMAT_NV12) {
                    let _ = attr_set_uint64(&avail, &MF_MT_FRAME_SIZE, pack_u64(width, height));
                    let _ = attr_set_uint64(&avail, &MF_MT_FRAME_RATE, pack_u64(fps, 1));
                    let _ = attr_set_uint32(&avail, &MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE);
                    let _ = attr_set_uint64(&avail, &MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1));
                    if mft_set_input_type(&mft, 0, &avail).is_ok() {
                        set_ok = true;
                        break;
                    }
                }
            }
            if !set_ok {
                return Err(format!("SetInputType(NV12) failed: 0x{:08X}", hr1 as u32));
            }
        }

        // Re-apply low-latency ICodecAPI settings post-negotiation (some drivers reset defaults on SetInputType).
        if let Some(api) = &codec_api {
            configure_low_latency_codec_api(api, bitrate_bps, fps);
        }

        let stream_info = mft_get_output_stream_info(&mft, 0).unwrap_or_default();
        let provides_samples = (stream_info.dw_flags
            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES))
            != 0;
        let output_buf_size = stream_info.cb_size.max(512 * 1024);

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

        let frame_duration_100ns = (10_000_000i64 / (fps as i64)).max(1);

        let own_mf = MfGuard::startup()?;

        Ok(Self {
            event_gen,
            codec_api,
            mft: Some(mft),
            activate,
            _dxgi_mgr: dxgi_mgr,
            codec,
            mft_name,
            width,
            height,
            fps,
            bitrate_bps,
            frame_duration_100ns,
            next_pts_100ns: 0,
            provides_samples,
            output_buf_size,
            need_input_tokens: 0,
            is_async,
            _mf: own_mf,
        })
    }

    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    pub fn mft_name(&self) -> &str {
        &self.mft_name
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    /// Update encoder target bitrate in-place via `ICodecAPI` WITHOUT restarting the MFT!
    pub fn set_bitrate_live(&mut self, bitrate_bps: u32) {
        let clamped = bitrate_bps.clamp(1_000_000, 120_000_000);
        if clamped == self.bitrate_bps {
            return;
        }
        self.bitrate_bps = clamped;
        if let Some(api) = &self.codec_api {
            let _ = codec_api_set_value(
                api,
                &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE,
                PropVariant::from_u32(clamped),
            );
            let max_bps = clamped.saturating_add(clamped / 4);
            let _ = codec_api_set_value(
                api,
                &CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
                PropVariant::from_u32(max_bps),
            );
        }
    }

    /// Encode one GPU VRAM `DXGI_FORMAT_NV12` texture directly into caller-reused `out_bytes`
    /// (0 heap allocations after warmup). Returns `Ok(is_keyframe)`; if the MFT buffered an initial
    /// warmup frame, `out_bytes` will be empty and `Ok(false)` is returned.
    pub fn encode_vram_nv12(
        &mut self,
        nv12_tex: &ComPtr,
        force_keyframe: bool,
        out_bytes: &mut Vec<u8>,
    ) -> Result<bool, String> {
        out_bytes.clear();

        if force_keyframe {
            if let Some(api) = &self.codec_api {
                let _ = codec_api_set_value(
                    api,
                    &CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME,
                    PropVariant::from_u32(1),
                );
            }
        }

        let sample = create_dxgi_sample(
            nv12_tex,
            self.next_pts_100ns,
            self.frame_duration_100ns,
        )?;
        self.next_pts_100ns = self.next_pts_100ns.saturating_add(self.frame_duration_100ns);

        if self.is_async {
            let event_gen = self
                .event_gen
                .as_ref()
                .ok_or("async MFT missing IMFMediaEventGenerator")?
                .clone();

            // Wait until the MFT signals METransformNeedInput (draining any stale output first).
            let mut pre_output_keyframe: Option<bool> = None;
            while self.need_input_tokens == 0 {
                let ev_type = event_gen_get_type(&event_gen, 0)?;
                match ev_type {
                    ME_TRANSFORM_NEED_INPUT => {
                        self.need_input_tokens += 1;
                    }
                    ME_TRANSFORM_HAVE_OUTPUT => {
                        let kf = self.drain_one_output(out_bytes)?;
                        if !out_bytes.is_empty() {
                            pre_output_keyframe = Some(kf);
                        }
                    }
                    _ => {}
                }
            }

            self.need_input_tokens -= 1;
            let mft = self.mft.as_ref().ok_or("encoder MFT already dropped")?;
            mft_process_input(mft, 0, &sample)
                .map_err(|hr| format!("IMFTransform::ProcessInput failed: 0x{:08X}", hr as u32))?;

            if let Some(kf) = pre_output_keyframe {
                // Non-blocking drain if output for the newly pushed frame is already ready.
                if let Ok(ME_TRANSFORM_HAVE_OUTPUT) =
                    event_gen_get_type(&event_gen, MF_EVENT_FLAG_NO_WAIT)
                {
                    let kf2 = self.drain_one_output(out_bytes)?;
                    return Ok(kf2);
                }
                return Ok(kf);
            }

            // Wait for the encoded output frame (low-latency 0 B-frame mode emits 1:1).
            for _ in 0..8 {
                let ev_type = event_gen_get_type(&event_gen, 0)?;
                match ev_type {
                    ME_TRANSFORM_HAVE_OUTPUT => {
                        return self.drain_one_output(out_bytes);
                    }
                    ME_TRANSFORM_NEED_INPUT => {
                        self.need_input_tokens += 1;
                        // Check if output is immediately queued right behind NeedInput.
                        match event_gen_get_type(&event_gen, MF_EVENT_FLAG_NO_WAIT) {
                            Ok(ME_TRANSFORM_HAVE_OUTPUT) => {
                                return self.drain_one_output(out_bytes);
                            }
                            Ok(ME_TRANSFORM_NEED_INPUT) => {
                                self.need_input_tokens += 1;
                                return Ok(false);
                            }
                            Err(ref e) if e.contains("C00D3E80") => {
                                // MFT wants one more warmup frame before first output.
                                return Ok(false);
                            }
                            _ => return Ok(false),
                        }
                    }
                    _ => {}
                }
            }
            Ok(false)
        } else {
            // Synchronous hardware MFT fallback path.
            let mft = self.mft.as_ref().ok_or("encoder MFT already dropped")?;
            mft_process_input(mft, 0, &sample)
                .map_err(|hr| format!("Sync MFT ProcessInput failed: 0x{:08X}", hr as u32))?;
            self.drain_one_output(out_bytes)
        }
    }

    fn drain_one_output(&mut self, out_bytes: &mut Vec<u8>) -> Result<bool, String> {
        let mut owned_sample: Option<ComPtr> = None;
        let mut out_buf = MftOutputDataBuffer::default();
        if !self.provides_samples {
            let s = create_memory_sample(self.output_buf_size)?;
            out_buf.p_sample = s.as_ptr();
            owned_sample = Some(s);
        }

        let mft = self.mft.as_ref().ok_or("encoder MFT already dropped")?;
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
            let _drop_events = ComPtr::from_raw(out_buf.p_events);
        }

        if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
            return Ok(false);
        }
        if hr == MF_E_TRANSFORM_STREAM_CHANGE {
            if let Ok(info) = mft_get_output_stream_info(mft, 0) {
                self.output_buf_size = info.cb_size.max(512 * 1024);
            }
            return Ok(false);
        }
        if hr < S_OK {
            return Err(format!(
                "IMFTransform::ProcessOutput(encoder) failed: 0x{:08X}",
                hr as u32
            ));
        }

        let sample = if self.provides_samples {
            ComPtr::from_raw(out_buf.p_sample)
        } else {
            owned_sample
        };
        let Some(sample) = sample else {
            return Ok(false);
        };

        let clean_point = attr_get_uint32(&sample, &MF_SAMPLE_EXTENSION_CLEAN_POINT).unwrap_or(0) != 0;
        copy_sample_bytes_into(&sample, out_bytes)?;
        let is_kf = clean_point || detect_annex_b_keyframe(self.codec, out_bytes);
        Ok(is_kf)
    }
}

impl Drop for MfHwEncoder {
    fn drop(&mut self) {
        if let Some(mft) = &self.mft {
            let _ = mft_process_message(mft, MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = mft_process_message(mft, MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
        self.event_gen = None;
        self.codec_api = None;
        self.mft = None;
        shutdown_activate(&self.activate);
    }
}

fn configure_low_latency_codec_api(api: &ComPtr, bitrate_bps: u32, fps: u32) {
    let _ = codec_api_set_value(api, &CODECAPI_AV_LOW_LATENCY_MODE, PropVariant::from_bool(true));
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
        PropVariant::from_u32(0),
    );
    // eAVEncCommonRateControlMode_CBR = 0
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE,
        PropVariant::from_u32(0),
    );
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE,
        PropVariant::from_u32(bitrate_bps),
    );
    let max_bps = bitrate_bps.saturating_add(bitrate_bps / 4);
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
        PropVariant::from_u32(max_bps),
    );
    // Tight VBV buffer (~2 frames, min 64 KiB) to prevent multi-millisecond IDR burst spikes.
    let vbv_bytes = ((bitrate_bps as u64 / 8) * 2 / fps.max(1) as u64).clamp(65_536, 512_000) as u32;
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_COMMON_BUFFER_SIZE,
        PropVariant::from_u32(vbv_bytes),
    );
    // Fast low-latency preset (33/100 balances speed & crisp text).
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED,
        PropVariant::from_u32(33),
    );
    let _ = codec_api_set_value(
        api,
        &CODECAPI_AV_ENC_MPV_GOP_SIZE,
        PropVariant::from_u32((fps * 4).clamp(60, 960)),
    );
}

// =============================================================================
// Shared MF Transform Helpers (used by both mf_encoder and mf_decoder)
// =============================================================================

pub fn create_video_media_type(
    subtype: &Guid,
    width: u32,
    height: u32,
    fps: u32,
    avg_bitrate_bps: Option<u32>,
) -> Result<ComPtr, String> {
    let mf = load_mfplat()?;
    let mut raw: *mut c_void = null_mut();
    let hr = unsafe { (mf.mf_create_media_type)(&mut raw) };
    if hr < S_OK {
        return Err(format!("MFCreateMediaType failed: 0x{:08X}", hr as u32));
    }
    let mt = ComPtr::from_raw(raw).ok_or("MFCreateMediaType returned null")?;
    attr_set_guid(&mt, &MF_MT_MAJOR_TYPE, &MF_MEDIA_TYPE_VIDEO)
        .map_err(|e| format!("SetGUID(MAJOR_TYPE): 0x{:08X}", e as u32))?;
    attr_set_guid(&mt, &MF_MT_SUBTYPE, subtype)
        .map_err(|e| format!("SetGUID(SUBTYPE): 0x{:08X}", e as u32))?;
    attr_set_uint32(&mt, &MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE)
        .map_err(|e| format!("SetUINT32(INTERLACE): 0x{:08X}", e as u32))?;
    attr_set_uint64(&mt, &MF_MT_FRAME_SIZE, pack_u64(width, height))
        .map_err(|e| format!("SetUINT64(FRAME_SIZE): 0x{:08X}", e as u32))?;
    attr_set_uint64(&mt, &MF_MT_FRAME_RATE, pack_u64(fps, 1))
        .map_err(|e| format!("SetUINT64(FRAME_RATE): 0x{:08X}", e as u32))?;
    attr_set_uint64(&mt, &MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))
        .map_err(|e| format!("SetUINT64(PAR): 0x{:08X}", e as u32))?;
    if let Some(bps) = avg_bitrate_bps {
        attr_set_uint32(&mt, &MF_MT_AVG_BITRATE, bps)
            .map_err(|e| format!("SetUINT32(AVG_BITRATE): 0x{:08X}", e as u32))?;
    }
    Ok(mt)
}

pub fn mft_get_attributes(mft: &ComPtr) -> Result<ComPtr, HResult> {
    unsafe {
        // IMFTransform::GetAttributes (slot 8)
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            transmute(mft.vtbl_slot(8));
        let mut raw: *mut c_void = null_mut();
        let hr = f(mft.as_ptr(), &mut raw);
        if hr >= S_OK {
            ComPtr::from_raw(raw).ok_or(hr)
        } else {
            Err(hr)
        }
    }
}

pub fn mft_get_output_stream_info(mft: &ComPtr, stream_id: u32) -> Result<MftOutputStreamInfo, HResult> {
    unsafe {
        // IMFTransform::GetOutputStreamInfo (slot 7)
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut MftOutputStreamInfo) -> HResult =
            transmute(mft.vtbl_slot(7));
        let mut info = MftOutputStreamInfo::default();
        let hr = f(mft.as_ptr(), stream_id, &mut info);
        if hr >= S_OK { Ok(info) } else { Err(hr) }
    }
}

pub fn mft_get_input_available_type(
    mft: &ComPtr,
    stream_id: u32,
    type_index: u32,
) -> Result<ComPtr, HResult> {
    unsafe {
        // IMFTransform::GetInputAvailableType (slot 13)
        let f: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult =
            transmute(mft.vtbl_slot(13));
        let mut raw: *mut c_void = null_mut();
        let hr = f(mft.as_ptr(), stream_id, type_index, &mut raw);
        if hr >= S_OK {
            ComPtr::from_raw(raw).ok_or(hr)
        } else {
            Err(hr)
        }
    }
}

pub fn mft_get_output_available_type(
    mft: &ComPtr,
    stream_id: u32,
    type_index: u32,
) -> Result<ComPtr, HResult> {
    unsafe {
        // IMFTransform::GetOutputAvailableType (slot 14)
        let f: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult =
            transmute(mft.vtbl_slot(14));
        let mut raw: *mut c_void = null_mut();
        let hr = f(mft.as_ptr(), stream_id, type_index, &mut raw);
        if hr >= S_OK {
            ComPtr::from_raw(raw).ok_or(hr)
        } else {
            Err(hr)
        }
    }
}

pub fn mft_set_input_type(mft: &ComPtr, stream_id: u32, media_type: &ComPtr) -> Result<(), HResult> {
    unsafe {
        // IMFTransform::SetInputType (slot 15)
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult =
            transmute(mft.vtbl_slot(15));
        let hr = f(mft.as_ptr(), stream_id, media_type.as_ptr(), 0);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

pub fn mft_set_output_type(mft: &ComPtr, stream_id: u32, media_type: &ComPtr) -> Result<(), HResult> {
    unsafe {
        // IMFTransform::SetOutputType (slot 16)
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult =
            transmute(mft.vtbl_slot(16));
        let hr = f(mft.as_ptr(), stream_id, media_type.as_ptr(), 0);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

pub fn mft_process_message(mft: &ComPtr, message: u32, param: usize) -> Result<(), HResult> {
    unsafe {
        // IMFTransform::ProcessMessage (slot 23)
        let f: unsafe extern "system" fn(*mut c_void, u32, usize) -> HResult =
            transmute(mft.vtbl_slot(23));
        let hr = f(mft.as_ptr(), message, param);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

pub fn mft_process_input(mft: &ComPtr, stream_id: u32, sample: &ComPtr) -> Result<(), HResult> {
    unsafe {
        // IMFTransform::ProcessInput (slot 24)
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult =
            transmute(mft.vtbl_slot(24));
        let hr = f(mft.as_ptr(), stream_id, sample.as_ptr(), 0);
        if hr >= S_OK { Ok(()) } else { Err(hr) }
    }
}

pub fn event_gen_get_type(event_gen: &ComPtr, flags: u32) -> Result<u32, String> {
    let event = unsafe {
        // IMFMediaEventGenerator::GetEvent (slot 3)
        let f: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult =
            transmute(event_gen.vtbl_slot(3));
        let mut raw: *mut c_void = null_mut();
        let hr = f(event_gen.as_ptr(), flags, &mut raw);
        if hr == MF_E_NO_EVENTS_AVAILABLE {
            return Err("MF_E_NO_EVENTS_AVAILABLE (0xC00D3E80)".into());
        }
        if hr < S_OK {
            return Err(format!("IMFMediaEventGenerator::GetEvent failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or("GetEvent returned null event")?
    };

    // IMFMediaEvent::GetType (slot 33)
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult =
            transmute(event.vtbl_slot(33));
        let mut ev_type: u32 = 0;
        let hr = f(event.as_ptr(), &mut ev_type);
        if hr < S_OK {
            return Err(format!("IMFMediaEvent::GetType failed: 0x{:08X}", hr as u32));
        }
        Ok(ev_type)
    }
}

pub fn create_dxgi_sample(
    texture: &ComPtr,
    sample_time_100ns: i64,
    sample_dur_100ns: i64,
) -> Result<ComPtr, String> {
    let mf = load_mfplat()?;
    let mut buf_raw: *mut c_void = null_mut();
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
        return Err(format!("MFCreateDXGISurfaceBuffer failed: 0x{:08X}", hr as u32));
    }
    let buf = ComPtr::from_raw(buf_raw).ok_or("MFCreateDXGISurfaceBuffer returned null")?;

    let mut sample_raw: *mut c_void = null_mut();
    let hr2 = unsafe { (mf.mf_create_sample)(&mut sample_raw) };
    if hr2 < S_OK {
        return Err(format!("MFCreateSample failed: 0x{:08X}", hr2 as u32));
    }
    let sample = ComPtr::from_raw(sample_raw).ok_or("MFCreateSample returned null")?;

    unsafe {
        // IMFSample::AddBuffer (slot 42)
        let add_buf: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult =
            transmute(sample.vtbl_slot(42));
        let hr3 = add_buf(sample.as_ptr(), buf.as_ptr());
        if hr3 < S_OK {
            return Err(format!("IMFSample::AddBuffer failed: 0x{:08X}", hr3 as u32));
        }
        // IMFSample::SetSampleTime (slot 36)
        let set_time: unsafe extern "system" fn(*mut c_void, i64) -> HResult =
            transmute(sample.vtbl_slot(36));
        let _ = set_time(sample.as_ptr(), sample_time_100ns);
        // IMFSample::SetSampleDuration (slot 38)
        let set_dur: unsafe extern "system" fn(*mut c_void, i64) -> HResult =
            transmute(sample.vtbl_slot(38));
        let _ = set_dur(sample.as_ptr(), sample_dur_100ns);
    }
    Ok(sample)
}

pub fn create_memory_sample(capacity: u32) -> Result<ComPtr, String> {
    let mf = load_mfplat()?;
    let mut buf_raw: *mut c_void = null_mut();
    let hr = unsafe { (mf.mf_create_memory_buffer)(capacity, &mut buf_raw) };
    if hr < S_OK {
        return Err(format!("MFCreateMemoryBuffer failed: 0x{:08X}", hr as u32));
    }
    let buf = ComPtr::from_raw(buf_raw).ok_or("MFCreateMemoryBuffer returned null")?;

    let mut sample_raw: *mut c_void = null_mut();
    let hr2 = unsafe { (mf.mf_create_sample)(&mut sample_raw) };
    if hr2 < S_OK {
        return Err(format!("MFCreateSample failed: 0x{:08X}", hr2 as u32));
    }
    let sample = ComPtr::from_raw(sample_raw).ok_or("MFCreateSample returned null")?;

    unsafe {
        let add_buf: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult =
            transmute(sample.vtbl_slot(42));
        let hr3 = add_buf(sample.as_ptr(), buf.as_ptr());
        if hr3 < S_OK {
            return Err(format!("IMFSample::AddBuffer failed: 0x{:08X}", hr3 as u32));
        }
    }
    Ok(sample)
}

pub fn create_input_bytes_sample(
    bytes: &[u8],
    sample_time_100ns: i64,
    sample_dur_100ns: i64,
) -> Result<ComPtr, String> {
    let mf = load_mfplat()?;
    let mut buf_raw: *mut c_void = null_mut();
    let hr = unsafe { (mf.mf_create_memory_buffer)(bytes.len().max(16) as u32, &mut buf_raw) };
    if hr < S_OK {
        return Err(format!("MFCreateMemoryBuffer failed: 0x{:08X}", hr as u32));
    }
    let buf = ComPtr::from_raw(buf_raw).ok_or("MFCreateMemoryBuffer returned null")?;

    unsafe {
        // IMFMediaBuffer::Lock (slot 3)
        let lock_fn: unsafe extern "system" fn(
            *mut c_void,
            *mut *mut u8,
            *mut u32,
            *mut u32,
        ) -> HResult = transmute(buf.vtbl_slot(3));
        let mut ptr: *mut u8 = null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        let hr_l = lock_fn(buf.as_ptr(), &mut ptr, &mut max_len, &mut cur_len);
        if hr_l < S_OK || ptr.is_null() {
            return Err(format!("IMFMediaBuffer::Lock failed: 0x{:08X}", hr_l as u32));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        // IMFMediaBuffer::Unlock (slot 4)
        let unlock_fn: unsafe extern "system" fn(*mut c_void) -> HResult =
            transmute(buf.vtbl_slot(4));
        let _ = unlock_fn(buf.as_ptr());
        // IMFMediaBuffer::SetCurrentLength (slot 6)
        let set_len: unsafe extern "system" fn(*mut c_void, u32) -> HResult =
            transmute(buf.vtbl_slot(6));
        let _ = set_len(buf.as_ptr(), bytes.len() as u32);
    }

    let mut sample_raw: *mut c_void = null_mut();
    let hr2 = unsafe { (mf.mf_create_sample)(&mut sample_raw) };
    if hr2 < S_OK {
        return Err(format!("MFCreateSample failed: 0x{:08X}", hr2 as u32));
    }
    let sample = ComPtr::from_raw(sample_raw).ok_or("MFCreateSample returned null")?;
    unsafe {
        let add_buf: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult =
            transmute(sample.vtbl_slot(42));
        let hr3 = add_buf(sample.as_ptr(), buf.as_ptr());
        if hr3 < S_OK {
            return Err(format!("IMFSample::AddBuffer failed: 0x{:08X}", hr3 as u32));
        }
        let set_time: unsafe extern "system" fn(*mut c_void, i64) -> HResult =
            transmute(sample.vtbl_slot(36));
        let _ = set_time(sample.as_ptr(), sample_time_100ns);
        let set_dur: unsafe extern "system" fn(*mut c_void, i64) -> HResult =
            transmute(sample.vtbl_slot(38));
        let _ = set_dur(sample.as_ptr(), sample_dur_100ns);
    }
    Ok(sample)
}

pub fn copy_sample_bytes_into(sample: &ComPtr, dst: &mut Vec<u8>) -> Result<(), String> {
    // IMFSample::ConvertToContiguousBuffer (slot 41)
    let buf = unsafe {
        let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
            transmute(sample.vtbl_slot(41));
        let mut raw: *mut c_void = null_mut();
        let hr = f(sample.as_ptr(), &mut raw);
        if hr < S_OK {
            return Err(format!("ConvertToContiguousBuffer failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or("ConvertToContiguousBuffer returned null")?
    };

    unsafe {
        let lock_fn: unsafe extern "system" fn(
            *mut c_void,
            *mut *mut u8,
            *mut u32,
            *mut u32,
        ) -> HResult = transmute(buf.vtbl_slot(3));
        let mut ptr: *mut u8 = null_mut();
        let mut max_len: u32 = 0;
        let mut cur_len: u32 = 0;
        let hr = lock_fn(buf.as_ptr(), &mut ptr, &mut max_len, &mut cur_len);
        if hr < S_OK {
            return Err(format!("IMFMediaBuffer::Lock failed: 0x{:08X}", hr as u32));
        }
        dst.clear();
        if !ptr.is_null() && cur_len > 0 {
            let slice = std::slice::from_raw_parts(ptr, cur_len as usize);
            dst.extend_from_slice(slice);
        }
        let unlock_fn: unsafe extern "system" fn(*mut c_void) -> HResult =
            transmute(buf.vtbl_slot(4));
        let _ = unlock_fn(buf.as_ptr());
    }
    Ok(())
}

/// Inspect Annex-B NAL headers to detect H.264 IDR (type 5 / SPS 7) or HEVC IDR/CRA (types 19..=21 / VPS 32).
fn detect_annex_b_keyframe(codec: VideoCodec, data: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 < data.len() {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 5 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };
        let nal_byte = data[i + sc_len];
        match codec {
            VideoCodec::H264 => {
                let nal_type = nal_byte & 0x1F;
                if nal_type == 5 || nal_type == 7 {
                    return true;
                }
            }
            VideoCodec::Hevc => {
                let nal_type = (nal_byte >> 1) & 0x3F;
                if (19..=21).contains(&nal_type) || nal_type == 32 {
                    return true;
                }
            }
            _ => {}
        }
        i += sc_len + 1;
    }
    false
}

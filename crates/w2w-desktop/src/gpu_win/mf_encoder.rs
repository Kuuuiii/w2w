//! Universal Windows Media Foundation Hardware Async MFT Video Encoder (H.264 & HEVC).
//!
//! Works across NVIDIA NVENC, AMD AMF, and Intel QSV via OS `mfplat.dll` with zero external
//! SDK or FFmpeg dependencies, ingesting `ID3D11Texture2D` NV12 VRAM surfaces directly via
//! `IMFDXGIDeviceManager` + `MFCreateDXGISurfaceBuffer` (0 MB/s PCIe CPU readback).

use std::time::{Duration, Instant};

use w2w_proto::VideoCodec;

/// Minimum live bitrate delta (500 kbps) required before invoking `ICodecAPI::SetValue`.
const LIVE_BITRATE_MIN_DELTA_BPS: u32 = 500_000;

/// Minimum interval (200 ms) between live `ICodecAPI::SetValue` bitrate updates to avoid
/// GPU driver lock contention from 50 Hz UDP congestion feedback.
const LIVE_BITRATE_MIN_INTERVAL: Duration = Duration::from_millis(200);

use super::capabilities::CODECAPI_AV_ENC_VIDEO_GRADUAL_INTRA_REFRESH;
use super::mf_pipeline::{
    unlock_mft_if_async, MfPipelineInit, MfStreamPipeline, StreamChangeAction,
};
use crate::logger::{log_info, log_warn};
use crate::win_com::d3d11::{D3d11Device, D3d11Texture2D};
use crate::win_com::mf::{
    create_video_media_type, enum_mft_activates, pack_u64, CodecApi, MfActivate,
    MfDxgiDeviceManager, MfGuard, MfSample, MftRegisterTypeInfo,
    CODECAPI_AV_ENC_COMMON_BUFFER_SIZE, CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
    CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED,
    CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
    CODECAPI_AV_ENC_MPV_GOP_SIZE, CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME,
    CODECAPI_AV_LOW_LATENCY_MODE, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_SET_D3D_MANAGER, MF_MEDIA_TYPE_VIDEO,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_VIDEO_FORMAT_H264, MF_VIDEO_FORMAT_HEVC, MF_VIDEO_FORMAT_NV12,
    MF_VIDEO_INTERLACE_PROGRESSIVE,
};
use crate::win_com::{Guid, PropVariant};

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
    // Drop `codec_api` BEFORE `pipeline` releases the MFT and calls MFShutdown.
    codec_api: Option<CodecApi>,
    pipeline: MfStreamPipeline,
    codec: VideoCodec,
    mft_name: String,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
    last_bitrate_update: Option<Instant>,
    frame_duration_100ns: i64,
    next_pts_100ns: i64,
}

impl MfHwEncoder {
    /// Create a hardware Media Foundation encoder bound to `d3d11_device` (zero-copy VRAM input).
    pub fn new(d3d11_device: &D3d11Device, cfg: MfEncoderConfig) -> Result<Self, String> {
        let subtype = match cfg.codec {
            VideoCodec::H264 => MF_VIDEO_FORMAT_H264,
            VideoCodec::Hevc => MF_VIDEO_FORMAT_HEVC,
            other => {
                return Err(format!(
                    "MfHwEncoder only supports H.264 and HEVC, got {other:?}"
                ));
            }
        };

        let normalized = MfEncoderConfig {
            codec: cfg.codec,
            width: (cfg.width.max(64)) & !1,
            height: (cfg.height.max(64)) & !1,
            fps: cfg.fps.clamp(15, 360),
            bitrate_bps: cfg.bitrate_bps.clamp(1_000_000, 120_000_000),
        };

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
                normalized.codec
            ));
        }

        let mut last_err = String::from("no usable hardware encoder MFT");
        for activate in activates {
            let name = activate.friendly_name();
            match Self::try_init_activate(
                d3d11_device,
                activate,
                name.clone(),
                subtype,
                &normalized,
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
                            enc.pipeline.is_async()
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
            normalized.codec
        ))
    }

    fn try_init_activate(
        d3d11_device: &D3d11Device,
        activate: MfActivate,
        mft_name: String,
        subtype: Guid,
        cfg: &MfEncoderConfig,
    ) -> Result<Self, String> {
        let mft = activate.activate_transform()?;
        let is_async = unlock_mft_if_async(&mft)?;

        // Bind shared D3D11 device via IMFDXGIDeviceManager for 0-copy VRAM NV12 input.
        let (dxgi_mgr, _reset_token) = MfDxgiDeviceManager::create(d3d11_device)?;
        mft.process_message(MFT_MESSAGE_SET_D3D_MANAGER, dxgi_mgr.as_ptr() as usize)
            .map_err(|hr| format!("MFT_MESSAGE_SET_D3D_MANAGER failed: 0x{:08X}", hr as u32))?;

        let codec_api = mft.query_codec_api();
        if let Some(api) = &codec_api {
            configure_low_latency_codec_api(api, cfg.bitrate_bps, cfg.fps);
        }

        // Configure Output Media Type (H.264 / HEVC) FIRST (required by MF encoders).
        let out_type = create_video_media_type(
            &subtype,
            cfg.width,
            cfg.height,
            cfg.fps,
            Some(cfg.bitrate_bps),
        )?;
        mft.set_output_type(0, &out_type)
            .map_err(|hr| format!("SetOutputType({:?}) failed: 0x{:08X}", cfg.codec, hr as u32))?;

        // Configure Input Media Type (NV12).
        let in_type =
            create_video_media_type(&MF_VIDEO_FORMAT_NV12, cfg.width, cfg.height, cfg.fps, None)?;
        if let Err(hr1) = mft.set_input_type(0, &in_type) {
            let mut set_ok = false;
            for idx in 0..16u32 {
                let Ok(avail) = mft.get_input_available_type(0, idx) else {
                    break;
                };
                if avail.get_guid(&MF_MT_SUBTYPE).ok() == Some(MF_VIDEO_FORMAT_NV12) {
                    let _ = avail.set_uint64(&MF_MT_FRAME_SIZE, pack_u64(cfg.width, cfg.height));
                    let _ = avail.set_uint64(&MF_MT_FRAME_RATE, pack_u64(cfg.fps, 1));
                    let _ = avail.set_uint32(&MF_MT_INTERLACE_MODE, MF_VIDEO_INTERLACE_PROGRESSIVE);
                    let _ = avail.set_uint64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1));
                    if mft.set_input_type(0, &avail).is_ok() {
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
            configure_low_latency_codec_api(api, cfg.bitrate_bps, cfg.fps);
        }

        let pipeline = MfStreamPipeline::start(
            mft,
            activate,
            Some(dxgi_mgr),
            MfPipelineInit {
                is_async,
                force_provides_samples: false,
                min_output_buf_size: 512 * 1024,
                role_label: "encoder",
            },
        )?;

        let frame_duration_100ns = (10_000_000i64 / (cfg.fps as i64)).max(1);

        Ok(Self {
            codec_api,
            pipeline,
            codec: cfg.codec,
            mft_name,
            width: cfg.width,
            height: cfg.height,
            fps: cfg.fps,
            bitrate_bps: cfg.bitrate_bps,
            last_bitrate_update: None,
            frame_duration_100ns,
            next_pts_100ns: 0,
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

    /// Optional Gradual Decoding Refresh (GDR / Intra-Refresh) configuration hook via `ICodecAPI`.
    /// Call ONLY when `probe_hw_video_capabilities().supports_gdr_enc` and peer `CAP_INTRA_REFRESH`
    /// are both true. Returns `true` if the driver accepted the setting.
    pub fn configure_gdr(&mut self, wave_frames: u32) -> bool {
        let Some(api) = &self.codec_api else {
            return false;
        };
        let period = wave_frames.clamp(0, 120);
        let ok = api
            .set_value(
                &CODECAPI_AV_ENC_VIDEO_GRADUAL_INTRA_REFRESH,
                PropVariant::from_u32(period),
            )
            .is_ok();
        if ok && period > 0 {
            log_info(
                "gpu_win",
                format!(
                    "MfHwEncoder '{}' enabled Gradual Intra-Refresh (wave={period} frames)",
                    self.mft_name
                ),
            );
        }
        ok
    }

    /// Update encoder target bitrate in-place via `ICodecAPI` WITHOUT restarting the MFT.
    ///
    /// Throttled to require a delta `>= 500 kbps` and at least `200 ms` between live driver
    /// updates so 50 Hz congestion ticks never stall the GPU encoder queue.
    pub fn set_bitrate_live(&mut self, bitrate_bps: u32) {
        let clamped = bitrate_bps.clamp(1_000_000, 120_000_000);
        if clamped.abs_diff(self.bitrate_bps) < LIVE_BITRATE_MIN_DELTA_BPS {
            return;
        }
        let now = Instant::now();
        if let Some(last) = self.last_bitrate_update {
            if now.duration_since(last) < LIVE_BITRATE_MIN_INTERVAL {
                return;
            }
        }
        self.bitrate_bps = clamped;
        self.last_bitrate_update = Some(now);
        if let Some(api) = &self.codec_api {
            let _ = api.set_value(
                &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE,
                PropVariant::from_u32(clamped),
            );
            let max_bps = clamped.saturating_add(clamped / 4);
            let _ = api.set_value(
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
        nv12_tex: &D3d11Texture2D,
        force_keyframe: bool,
        out_bytes: &mut Vec<u8>,
    ) -> Result<bool, String> {
        out_bytes.clear();

        if force_keyframe {
            if let Some(api) = &self.codec_api {
                let _ = api.set_value(
                    &CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME,
                    PropVariant::from_u32(1),
                );
            }
        }

        let sample_in =
            MfSample::create_dxgi(nv12_tex, self.next_pts_100ns, self.frame_duration_100ns)?;
        self.next_pts_100ns = self
            .next_pts_100ns
            .saturating_add(self.frame_duration_100ns);

        let sample_out = self.pipeline.process_frame(&sample_in, false, |_| {
            Ok(StreamChangeAction::Done {
                force_provides_samples: false,
                min_buf_size: 512 * 1024,
            })
        })?;

        let Some(sample) = sample_out else {
            return Ok(false);
        };

        let clean_point = sample.is_clean_point();
        sample.copy_bytes_into(out_bytes)?;
        let is_kf = clean_point || detect_annex_b_keyframe(self.codec, out_bytes);
        Ok(is_kf)
    }
}

fn configure_low_latency_codec_api(api: &CodecApi, bitrate_bps: u32, fps: u32) {
    let _ = api.set_value(&CODECAPI_AV_LOW_LATENCY_MODE, PropVariant::from_bool(true));
    let _ = api.set_value(
        &CODECAPI_AV_ENC_MPV_DEFAULT_BPICTURE_COUNT,
        PropVariant::from_u32(0),
    );
    // eAVEncCommonRateControlMode_CBR = 0
    let _ = api.set_value(
        &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE,
        PropVariant::from_u32(0),
    );
    let _ = api.set_value(
        &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE,
        PropVariant::from_u32(bitrate_bps),
    );
    let max_bps = bitrate_bps.saturating_add(bitrate_bps / 4);
    let _ = api.set_value(
        &CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
        PropVariant::from_u32(max_bps),
    );
    let vbv_bytes =
        ((bitrate_bps as u64 / 8) * 2 / fps.max(1) as u64).clamp(65_536, 512_000) as u32;
    let _ = api.set_value(
        &CODECAPI_AV_ENC_COMMON_BUFFER_SIZE,
        PropVariant::from_u32(vbv_bytes),
    );
    let _ = api.set_value(
        &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED,
        PropVariant::from_u32(33),
    );
    let _ = api.set_value(
        &CODECAPI_AV_ENC_MPV_GOP_SIZE,
        PropVariant::from_u32((fps * 4).clamp(60, 960)),
    );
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

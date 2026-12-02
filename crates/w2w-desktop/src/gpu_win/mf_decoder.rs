//! Universal Windows Media Foundation Hardware MFT Video Decoder (H.264 & HEVC).
//!
//! Supports zero-copy D3D11 VRAM NV12 decoding (`decode_to_vram_nv12`) for the dedicated
//! D3D11 Flip-Model 240Hz viewer AND fast RGBA output (`decode_to_rgba`) for `egui` window mode.
//! Depends only on `win_com` and `mf_pipeline` (zero dependency on `mf_encoder` or `capture`).

use w2w_proto::VideoCodec;

use super::mf_pipeline::{
    unlock_mft_if_async, MfPipelineInit, MfStreamPipeline, StreamChangeAction,
};
use crate::logger::{log_info, log_warn};
use crate::platform::ScreenFrame;
use crate::win_com::d3d11::{
    create_d3d11_texture2d, create_d3d11_video_device, D3d11Box, D3d11Context, D3d11Device,
    D3d11Texture2D, D3d11Texture2dDesc, DxgiSampleDesc, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CPU_ACCESS_READ, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, DXGI_FORMAT_NV12,
};
use crate::win_com::mf::{
    create_video_media_type, enum_mft_activates, unpack_u64, MfActivate, MfAttributes,
    MfDxgiDeviceManager, MfGuard, MfMediaBuffer, MfSample, MfTransform, MftRegisterTypeInfo,
    CODECAPI_AV_LOW_LATENCY_MODE, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_SET_D3D_MANAGER, MF_MEDIA_TYPE_VIDEO, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_VIDEO_FORMAT_H264, MF_VIDEO_FORMAT_HEVC,
    MF_VIDEO_FORMAT_NV12,
};
use crate::win_com::{Guid, PropVariant};

/// A decoded NV12 frame living directly in GPU VRAM (`DXGI_FORMAT_NV12`, single slice,
/// `D3D11_BIND_SHADER_RESOURCE`) ready for zero-copy D3D11 HLSL presentation.
pub struct DecodedVramFrame {
    pub texture: D3d11Texture2D,
    pub width: u32,
    pub height: u32,
}

struct DecoderInitSpec {
    codec: VideoCodec,
    subtype: Guid,
    width: u32,
    height: u32,
}

/// Hardware-accelerated Windows Media Foundation Video Decoder (H.264 & HEVC).
pub struct MfHwDecoder {
    // Drop `pipeline` BEFORE D3D11 textures/device so MF releases VRAM resources cleanly.
    pipeline: MfStreamPipeline,
    vram_out_tex: Option<D3d11Texture2D>,
    staging_nv12: Option<D3d11Texture2D>,
    context: D3d11Context,
    device: D3d11Device,
    mft_name: String,
    width: u32,
    height: u32,
    d3d11_active: bool,
    next_pts_100ns: i64,
    vram_out_dims: (u32, u32),
    staging_dims: (u32, u32),
    rgba_scratch: Vec<u8>,
}

impl MfHwDecoder {
    /// Create a hardware Media Foundation decoder sharing an existing `ID3D11Device` + `ID3D11DeviceContext`
    /// (zero-copy VRAM output for `D3d11GamingViewer` or benchmarks).
    pub fn with_device(
        device: D3d11Device,
        context: D3d11Context,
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

        // Try dedicated HW decoder MFTs first, then inbox DXVA/D3D11-capable sync/async MFTs.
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

        let spec = DecoderInitSpec {
            codec,
            subtype,
            width: (initial_width.max(64)) & !1,
            height: (initial_height.max(64)) & !1,
        };
        let mut last_err = String::from("no usable decoder MFT");

        for activate in activates {
            let name = activate.friendly_name();
            match Self::try_init_activate(
                device.clone(),
                context.clone(),
                activate,
                name.clone(),
                &spec,
            ) {
                Ok(dec) => {
                    drop(mf_guard);
                    log_info(
                        "gpu_win",
                        format!(
                            "MfHwDecoder ready: '{}' ({:?}, {}x{}, d3d11_hw={}, async={})",
                            dec.mft_name,
                            spec.codec,
                            dec.width,
                            dec.height,
                            dec.d3d11_active,
                            dec.pipeline.is_async()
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

    fn try_init_activate(
        device: D3d11Device,
        context: D3d11Context,
        activate: MfActivate,
        mft_name: String,
        spec: &DecoderInitSpec,
    ) -> Result<Self, String> {
        let mft = activate.activate_transform()?;
        let is_async = unlock_mft_if_async(&mft)?;

        if let Some(api) = mft.query_codec_api() {
            let _ = api.set_value(&CODECAPI_AV_LOW_LATENCY_MODE, PropVariant::from_bool(true));
        }

        // Attach IMFDXGIDeviceManager to unlock zero-copy hardware D3D11 DXVA decoding.
        let mut dxgi_mgr_opt = None;
        let mut d3d11_active = false;
        if let Ok((mgr, _token)) = MfDxgiDeviceManager::create(&device) {
            if mft
                .process_message(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_ptr() as usize)
                .is_ok()
            {
                d3d11_active = true;
                dxgi_mgr_opt = Some(mgr);
            }
        }

        let in_type = create_video_media_type(&spec.subtype, spec.width, spec.height, 240, None)?;
        mft.set_input_type(0, &in_type).map_err(|hr| {
            format!(
                "Decoder SetInputType({:?}) failed: 0x{:08X}",
                spec.codec, hr as u32
            )
        })?;

        let (out_w, out_h) = select_nv12_output_type(&mft, spec.width, spec.height)?;
        let min_buf = out_w
            .saturating_mul(out_h)
            .saturating_mul(3)
            .saturating_div(2)
            .max(512 * 1024);

        let pipeline = MfStreamPipeline::start(
            mft,
            activate,
            dxgi_mgr_opt,
            MfPipelineInit {
                is_async,
                force_provides_samples: d3d11_active,
                min_output_buf_size: min_buf,
                role_label: "decoder",
            },
        )?;

        Ok(Self {
            pipeline,
            vram_out_tex: None,
            staging_nv12: None,
            context,
            device,
            mft_name,
            width: out_w,
            height: out_h,
            d3d11_active,
            next_pts_100ns: 0,
            vram_out_dims: (0, 0),
            staging_dims: (0, 0),
            rgba_scratch: Vec::new(),
        })
    }

    pub fn mft_name(&self) -> &str {
        &self.mft_name
    }

    pub fn is_d3d11_hw(&self) -> bool {
        self.d3d11_active
    }

    fn decode_sample(&mut self, annex_b: &[u8]) -> Result<Option<MfSample>, String> {
        if annex_b.is_empty() {
            return Ok(None);
        }
        let sample_in = MfSample::create_input_bytes(annex_b, self.next_pts_100ns, 41_666)?;
        self.next_pts_100ns = self.next_pts_100ns.saturating_add(41_666);

        let d3d11_active = self.d3d11_active;
        let width = &mut self.width;
        let height = &mut self.height;

        self.pipeline.process_frame(&sample_in, true, |mft| {
            let (w, h) = select_nv12_output_type(mft, *width, *height)?;
            *width = w;
            *height = h;
            let min_buf = w
                .saturating_mul(h)
                .saturating_mul(3)
                .saturating_div(2)
                .max(512 * 1024);
            Ok(StreamChangeAction::Retry {
                force_provides_samples: d3d11_active,
                min_buf_size: min_buf,
            })
        })
    }

    fn ensure_vram_out_tex(&mut self, w: u32, h: u32) -> Result<&D3d11Texture2D, String> {
        if self.vram_out_tex.is_none() || self.vram_out_dims != (w, h) {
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
        }
        Ok(self
            .vram_out_tex
            .as_ref()
            .expect("vram_out_tex initialized"))
    }

    fn ensure_staging_nv12(&mut self, w: u32, h: u32) -> Result<&D3d11Texture2D, String> {
        if self.staging_nv12.is_none() || self.staging_dims != (w, h) {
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
        }
        Ok(self
            .staging_nv12
            .as_ref()
            .expect("staging_nv12 initialized"))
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
        let media_buf = sample.get_buffer_by_index(0)?;

        // Fast path: D3D11 DXVA output surface -> GPU-only CopySubresourceRegion into single-slice NV12 texture!
        if let Some(dxgi_buf) = media_buf.query_dxgi_buffer() {
            let (src_tex, sub_idx) = dxgi_buf.get_texture2d()?;
            let dst_tex = self.ensure_vram_out_tex(w, h)?.clone();
            let src_box = D3d11Box {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            self.context
                .copy_subresource_region(&dst_tex, 0, &src_tex, sub_idx, &src_box);
            return Ok(Some(DecodedVramFrame {
                texture: dst_tex,
                width: w,
                height: h,
            }));
        }

        // Software MFT fallback: upload CPU NV12 buffer to VRAM texture via UpdateSubresource.
        let (nv12_bytes, pitch) = extract_cpu_nv12(&media_buf, w, h)?;
        let dst_tex = self.ensure_vram_out_tex(w, h)?.clone();
        self.context
            .update_subresource(&dst_tex, &nv12_bytes, pitch);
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
        let media_buf = sample.get_buffer_by_index(0)?;

        let rgba_len = (w as usize) * (h as usize) * 4;
        if self.rgba_scratch.len() != rgba_len {
            self.rgba_scratch.resize(rgba_len, 255);
        }

        if let Some(dxgi_buf) = media_buf.query_dxgi_buffer() {
            let (src_tex, sub_idx) = dxgi_buf.get_texture2d()?;
            let staging = self.ensure_staging_nv12(w, h)?.clone();
            let src_box = D3d11Box {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            self.context
                .copy_subresource_region(&staging, 0, &src_tex, sub_idx, &src_box);

            let mapped = self
                .context
                .map_read(&staging, 0)
                .map_err(|hr| format!("Staging NV12 Map failed: 0x{:08X}", hr as u32))?;
            let pitch = mapped.row_pitch();
            let total_bytes = pitch * ((h as usize) + (h as usize) / 2);
            // SAFETY: Staging NV12 texture holds `h + h/2` rows of `pitch` bytes each.
            let src_slice = unsafe { mapped.as_slice(total_bytes) };
            nv12_to_rgba_bt709(
                src_slice,
                pitch,
                w as usize,
                h as usize,
                &mut self.rgba_scratch,
            );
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

fn read_display_aperture(mt: &MfAttributes) -> Option<(u32, u32)> {
    // MFVideoArea = { MFOffset OffsetX (4B), MFOffset OffsetY (4B), SIZE Area (cx: i32, cy: i32) } = 16 bytes
    let mut blob = [0u8; 16];
    for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        if let Ok(n) = mt.get_blob(key, &mut blob) {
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

fn select_nv12_output_type(
    mft: &MfTransform,
    fallback_w: u32,
    fallback_h: u32,
) -> Result<(u32, u32), String> {
    for idx in 0..32u32 {
        let Ok(mt) = mft.get_output_available_type(0, idx) else {
            break;
        };
        if mt.get_guid(&MF_MT_SUBTYPE).ok() == Some(MF_VIDEO_FORMAT_NV12) {
            mft.set_output_type(0, &mt)
                .map_err(|hr| format!("Decoder SetOutputType(NV12) failed: 0x{:08X}", hr as u32))?;
            // Prefer exact cropped display aperture (e.g. 1920x1080 instead of 1920x1088 macroblock size!).
            if let Some((aw, ah)) = read_display_aperture(&mt) {
                return Ok((aw & !1, ah & !1));
            }
            let (w, h) = mt
                .get_uint64(&MF_MT_FRAME_SIZE)
                .map(unpack_u64)
                .unwrap_or((fallback_w, fallback_h));
            return Ok((w.max(16) & !1, h.max(16) & !1));
        }
    }
    Err("Decoder did not offer MFVideoFormat_NV12 output type".into())
}

fn extract_cpu_nv12(media_buf: &MfMediaBuffer, w: u32, h: u32) -> Result<(Vec<u8>, u32), String> {
    let total_rows = (h as usize) + (h as usize) / 2;
    if let Some(buf2d) = media_buf.query_2d_buffer() {
        if let Ok(locked2d) = buf2d.lock_2d() {
            let pitch = locked2d.pitch();
            if pitch >= w as i32 {
                let p = pitch as usize;
                // SAFETY: `IMF2DBuffer::Lock2D` guarantees `pitch * (h + h/2)` bytes for NV12.
                let slice = unsafe { locked2d.as_slice(p * total_rows) };
                return Ok((slice.to_vec(), pitch as u32));
            }
        }
    }

    let locked = media_buf
        .lock()
        .map_err(|hr| format!("Decoder buffer Lock failed: 0x{:08X}", hr as u32))?;
    let needed = (w as usize) * total_rows;
    Ok((locked.as_slice_at_least(needed).to_vec(), w))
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

//! Pure-D3D11 Flip-Model 240Hz swap-chain presenter (`IDXGISwapChain3`) + HLSL NV12 -> BT.709 RGB shader
//! with 0°/90°/180°/270° rotation, `content_rect` UV cropping, and shared Fit viewport geometry.
//!
//! Includes RAII `WaitableHandle` and drops the back-buffer `ID3D11RenderTargetView` BEFORE
//! `IDXGISwapChain::ResizeBuffers` so window resizing never fails with `DXGI_ERROR_INVALID_CALL`.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};

use super::hud::{D3d11EmbeddedHud, HUD_ROWS};
use crate::logger::log_warn;
use crate::win_com::d3d11::{
    compile_hlsl, D3d11Buffer, D3d11BufferDesc, D3d11Context, D3d11Device, D3d11PixelShader,
    D3d11RenderTargetView, D3d11SamplerDesc, D3d11SamplerState, D3d11ShaderResourceView,
    D3d11SrvDesc2D, D3d11Texture2D, D3d11VertexShader, D3d11Viewport, DxgiSampleDesc,
    DxgiSwapChain3, DxgiSwapChainDesc1, D3D11_BIND_CONSTANT_BUFFER, D3D11_COMPARISON_NEVER,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D, DXGI_ALPHA_MODE_IGNORE,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM,
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

/// Embedded HLSL NV12 -> BT.709 RGB shader (fullscreen triangle via `SV_VertexID`) with a 32-byte
/// affine UV transform constant buffer supporting 0°/90°/180°/270° rotation and `content_rect` crop.
const NV12_HLSL_SHADER: &str = r#"
cbuffer TransformCB : register(b0) {
    float4 uv_origin_dx;
    float4 uv_dy_pad;
};
struct VSOut { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id << 1) & 2, id & 2);
    o.uv = uv_origin_dx.xy + p.x * uv_origin_dx.zw + p.y * uv_dy_pad.xy;
    o.pos = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
Texture2D<float> texY : register(t0);
Texture2D<float2> texUV : register(t1);
SamplerState samp : register(s0);
float4 PSMain(VSOut i) : SV_TARGET {
    float y = (texY.Sample(samp, i.uv) - 0.0627451) * 1.16438356;
    float2 uv = texUV.Sample(samp, i.uv) - 0.5;
    float r = y + 1.792741 * uv.y;
    float g = y - 0.213249 * uv.x - 0.532909 * uv.y;
    float b = y + 2.112402 * uv.x;
    return float4(saturate(float3(r, g, b)), 1.0);
}
"#;

/// Currently presented Fit viewport rectangle in Win32 client pixels + normalized rotation.
/// Shared on the viewer thread between `D3d11Presenter` and `ViewerWindowState` so unlocked
/// absolute mouse events map accurately onto the active remote content (ignoring black bars).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PresentedViewport {
    pub vp_x: f32,
    pub vp_y: f32,
    pub vp_w: f32,
    pub vp_h: f32,
    pub rotation_deg: u16,
}

impl PresentedViewport {
    pub(super) fn full_window(w: u32, h: u32) -> Self {
        Self {
            vp_x: 0.0,
            vp_y: 0.0,
            vp_w: w.max(1) as f32,
            vp_h: h.max(1) as f32,
            rotation_deg: 0,
        }
    }

    /// Map a Win32 client pixel `(cx, cy)` to normalized remote active-content `[0..=65535]`.
    /// Returns `None` when `!clamp_outside` and the point falls on black letterbox/pillarbox bars.
    pub(super) fn map_client_to_u16(
        &self,
        cx: f32,
        cy: f32,
        clamp_outside: bool,
    ) -> Option<(u16, u16)> {
        if self.vp_w <= 1.0 || self.vp_h <= 1.0 {
            return None;
        }
        let inside = cx >= self.vp_x
            && cx <= self.vp_x + self.vp_w
            && cy >= self.vp_y
            && cy <= self.vp_y + self.vp_h;
        if !clamp_outside && !inside {
            return None;
        }
        let rx = ((cx - self.vp_x) / self.vp_w).clamp(0.0, 1.0);
        let ry = ((cy - self.vp_y) / self.vp_h).clamp(0.0, 1.0);
        let (u, v) = match normalize_rotation(self.rotation_deg) {
            90 => (ry, 1.0 - rx),
            180 => (1.0 - rx, 1.0 - ry),
            270 => (1.0 - ry, rx),
            _ => (rx, ry),
        };
        let x_u16 = (u.clamp(0.0, 1.0) * 65535.0).round() as u16;
        let y_u16 = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        Some((x_u16, y_u16))
    }
}

pub(super) fn normalize_rotation(rotation_deg: u16) -> u16 {
    (((rotation_deg % 360) + 45) / 90 % 4) * 90
}

pub(super) fn sanitize_content_rect(content_rect: [f32; 4]) -> [f32; 4] {
    let [l, t, r, b] = content_rect;
    if !l.is_finite() || !t.is_finite() || !r.is_finite() || !b.is_finite() {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let left = l.clamp(0.0, 0.99);
    let top = t.clamp(0.0, 0.99);
    let right = r.clamp(left + 0.01, 1.0);
    let bottom = b.clamp(top + 0.01, 1.0);
    [left, top, right, bottom]
}

/// Compute the 32-byte `TransformCB` payload `[origin.x, origin.y, dx.x, dx.y, dy.x, dy.y, 0, 0]`
/// mapping viewport-space `p in [0,1]^2` to cropped & clockwise-rotated NV12 texture UVs.
pub(super) fn compute_uv_affine(rotation_deg: u16, content_rect: [f32; 4]) -> [f32; 8] {
    let [l, t, r, b] = sanitize_content_rect(content_rect);
    let cw = r - l;
    let ch = b - t;
    match normalize_rotation(rotation_deg) {
        90 => [l, b, 0.0, -ch, cw, 0.0, 0.0, 0.0],
        180 => [r, b, -cw, 0.0, 0.0, -ch, 0.0, 0.0],
        270 => [r, t, 0.0, ch, -cw, 0.0, 0.0, 0.0],
        _ => [l, t, cw, 0.0, 0.0, ch, 0.0, 0.0],
    }
}

/// Compute the aspect-ratio-preserving Fit viewport after applying `content_rect` crop and rotation.
pub(super) fn compute_fit_viewport(
    win_w: u32,
    win_h: u32,
    video_w: u32,
    video_h: u32,
    rotation_deg: u16,
    content_rect: [f32; 4],
) -> PresentedViewport {
    let [l, t, r, b] = sanitize_content_rect(content_rect);
    let rot = normalize_rotation(rotation_deg);
    let eff_w = (video_w.max(1) as f32) * (r - l);
    let eff_h = (video_h.max(1) as f32) * (b - t);
    let (oriented_w, oriented_h) = if rot == 90 || rot == 270 {
        (eff_h, eff_w)
    } else {
        (eff_w, eff_h)
    };
    let ww = win_w.max(1) as f32;
    let wh = win_h.max(1) as f32;
    let scale = (ww / oriented_w.max(1.0)).min(wh / oriented_h.max(1.0));
    let vp_w = (oriented_w * scale).round().clamp(1.0, ww);
    let vp_h = (oriented_h * scale).round().clamp(1.0, wh);
    let vp_x = ((ww - vp_w) * 0.5).floor();
    let vp_y = ((wh - vp_h) * 0.5).floor();
    PresentedViewport {
        vp_x,
        vp_y,
        vp_w,
        vp_h,
        rotation_deg: rot,
    }
}

fn affine_to_bytes(affine: &[f32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, val) in affine.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&val.to_ne_bytes());
    }
    out
}

/// RAII wrapper around a Win32 frame-latency waitable `HANDLE`; calls `CloseHandle` on drop.
struct WaitableHandle(HANDLE);

impl WaitableHandle {
    fn from_raw(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for WaitableHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null Win32 handle returned by DXGI.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(super) struct D3d11Presenter {
    device: D3d11Device,
    context: D3d11Context,
    swap_chain: DxgiSwapChain3,
    /// Optional so `resize()` drops the back-buffer RTV BEFORE calling `ResizeBuffers`.
    rtv: Option<D3d11RenderTargetView>,
    vs: D3d11VertexShader,
    ps: D3d11PixelShader,
    sampler: D3d11SamplerState,
    transform_cb: D3d11Buffer,
    last_uv_affine: [f32; 8],
    shared_viewport: Rc<Cell<PresentedViewport>>,
    latency_waitable: Option<WaitableHandle>,
    allow_tearing: bool,
    win_w: u32,
    win_h: u32,
    cached_tex_ptr: *mut c_void,
    srv_y: Option<D3d11ShaderResourceView>,
    srv_uv: Option<D3d11ShaderResourceView>,
    hud: Option<D3d11EmbeddedHud>,
}

/// 3-buffer Flip-Discard swap-chain count eliminating pipeline bubbles at 240–360Hz VRR.
pub(super) const SWAPCHAIN_BUFFER_COUNT: u32 = 3;

impl D3d11Presenter {
    pub(super) fn new(
        device: D3d11Device,
        context: D3d11Context,
        hwnd: HWND,
        w: u32,
        h: u32,
        shared_viewport: Rc<Cell<PresentedViewport>>,
    ) -> Result<Self, String> {
        let dxgi_dev = device
            .query_dxgi_device()
            .map_err(|hr| format!("QI IDXGIDevice failed: 0x{:08X}", hr as u32))?;
        let adapter = dxgi_dev
            .get_adapter()
            .map_err(|hr| format!("GetAdapter failed: 0x{:08X}", hr as u32))?;
        let factory2 = adapter
            .get_parent_factory2()
            .map_err(|hr| format!("GetParent(IDXGIFactory2) failed: 0x{:08X}", hr as u32))?;

        // Disable DXGI Alt+Enter takeover so our borderless window manages fullscreen cleanly.
        // SAFETY: `hwnd` is a live window created on the current thread by `create_borderless_window`.
        unsafe {
            factory2.make_window_association(hwnd, DXGI_MWA_NO_ALT_ENTER);
        }

        let mut allow_tearing = true;
        let mut sc_desc = DxgiSwapChainDesc1 {
            width: w,
            height: h,
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            stereo: 0,
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            buffer_usage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            buffer_count: SWAPCHAIN_BUFFER_COUNT,
            scaling: DXGI_SCALING_STRETCH,
            swap_effect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            alpha_mode: DXGI_ALPHA_MODE_IGNORE,
            flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
                | DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
        };

        // SAFETY: `hwnd` is a valid live Win32 window created on this thread.
        let swap_chain = match unsafe {
            factory2.create_swap_chain_for_hwnd(&device, hwnd, &sc_desc)
        } {
            Ok(sc) => sc,
            Err(_) => {
                // Retry without ALLOW_TEARING if monitor/driver lacks tearing support.
                allow_tearing = false;
                sc_desc.flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
                // SAFETY: `hwnd` is a valid live Win32 window created on this thread.
                unsafe { factory2.create_swap_chain_for_hwnd(&device, hwnd, &sc_desc) }
                    .map_err(|hr| format!("CreateSwapChainForHwnd failed: 0x{:08X}", hr as u32))?
            }
        };

        swap_chain.set_maximum_frame_latency(1);
        let latency_waitable =
            WaitableHandle::from_raw(swap_chain.get_frame_latency_waitable_object());

        let rtv = create_backbuffer_rtv(&device, &swap_chain)?;
        let (vs, ps) = compile_nv12_shaders(&device)?;
        let sampler = create_linear_sampler(&device)?;
        let init_affine = compute_uv_affine(0, [0.0, 0.0, 1.0, 1.0]);
        let init_bytes = affine_to_bytes(&init_affine);
        let cb_desc = D3d11BufferDesc {
            byte_width: 32,
            usage: D3D11_USAGE_DEFAULT,
            bind_flags: D3D11_BIND_CONSTANT_BUFFER,
            cpu_access_flags: 0,
            misc_flags: 0,
            structure_byte_stride: 0,
        };
        let transform_cb = device.create_buffer(&cb_desc, Some(&init_bytes))?;
        let hud = match D3d11EmbeddedHud::new(&device) {
            Ok(h) => Some(h),
            Err(err) => {
                log_warn("gpu_win", format!("Embedded D3D11 HUD init skipped: {err}"));
                None
            }
        };
        shared_viewport.set(PresentedViewport::full_window(w, h));

        Ok(Self {
            device,
            context,
            swap_chain,
            rtv: Some(rtv),
            vs,
            ps,
            sampler,
            transform_cb,
            last_uv_affine: init_affine,
            shared_viewport,
            latency_waitable,
            allow_tearing,
            win_w: w,
            win_h: h,
            cached_tex_ptr: null_mut(),
            srv_y: None,
            srv_uv: None,
            hud,
        })
    }

    pub(super) fn allow_tearing(&self) -> bool {
        self.allow_tearing
    }

    /// Borrow the DXGI frame-latency waitable `HANDLE` for unified `MsgWaitForMultipleObjects`
    /// waiting alongside Win32 input messages and `new_frame_event`.
    pub(super) fn latency_waitable_raw(&self) -> Option<HANDLE> {
        self.latency_waitable.as_ref().map(WaitableHandle::raw)
    }

    pub(super) fn resize(&mut self, w: u32, h: u32) -> Result<(), String> {
        if w == 0 || h == 0 || (w == self.win_w && h == self.win_h) {
            return Ok(());
        }
        // CRITICAL: Unbind and DROP the back-buffer RTV COM reference BEFORE `ResizeBuffers`!
        self.context.om_unbind_render_targets();
        self.rtv = None;

        let flags = if self.allow_tearing {
            DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING | DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        } else {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        };
        self.swap_chain
            .resize_buffers(
                SWAPCHAIN_BUFFER_COUNT,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                flags,
            )
            .map_err(|hr| format!("SwapChain ResizeBuffers failed: 0x{:08X}", hr as u32))?;

        self.rtv = Some(create_backbuffer_rtv(&self.device, &self.swap_chain)?);
        self.win_w = w;
        self.win_h = h;
        Ok(())
    }

    pub(super) fn present_nv12(
        &mut self,
        nv12_tex: &D3d11Texture2D,
        video_w: u32,
        video_h: u32,
        rotation_deg: u16,
        content_rect: [f32; 4],
        hud_lines: Option<&[String; HUD_ROWS]>,
    ) -> Result<(), String> {
        let Some(rtv) = self.rtv.as_ref() else {
            return Err("SwapChain back-buffer RTV unavailable".into());
        };

        // Create Y (R8_UNORM) + UV (R8G8_UNORM) SRVs once per VRAM texture identity.
        if self.cached_tex_ptr != nv12_tex.as_ptr() || self.srv_y.is_none() || self.srv_uv.is_none()
        {
            let y_desc = D3d11SrvDesc2D {
                format: DXGI_FORMAT_R8_UNORM,
                view_dimension: D3D_SRV_DIMENSION_TEXTURE2D,
                most_detailed_mip: 0,
                mip_levels: 1,
                _pad0: 0,
                _pad1: 0,
            };
            let uv_desc = D3d11SrvDesc2D {
                format: DXGI_FORMAT_R8G8_UNORM,
                view_dimension: D3D_SRV_DIMENSION_TEXTURE2D,
                most_detailed_mip: 0,
                mip_levels: 1,
                _pad0: 0,
                _pad1: 0,
            };
            self.srv_y = Some(self.device.create_srv(nv12_tex, &y_desc)?);
            self.srv_uv = Some(self.device.create_srv(nv12_tex, &uv_desc)?);
            self.cached_tex_ptr = nv12_tex.as_ptr();
        }

        // Aspect-ratio-preserving Fit viewport accounting for `content_rect` crop and rotation.
        let vp_info = compute_fit_viewport(
            self.win_w,
            self.win_h,
            video_w,
            video_h,
            rotation_deg,
            content_rect,
        );
        self.shared_viewport.set(vp_info);
        let vp = D3d11Viewport {
            top_left_x: vp_info.vp_x,
            top_left_y: vp_info.vp_y,
            width: vp_info.vp_w,
            height: vp_info.vp_h,
            min_depth: 0.0,
            max_depth: 1.0,
        };

        let affine = compute_uv_affine(rotation_deg, content_rect);
        if affine != self.last_uv_affine {
            let bytes = affine_to_bytes(&affine);
            self.context.update_buffer(&self.transform_cb, &bytes);
            self.last_uv_affine = affine;
        }

        let clear_black = [0.0f32, 0.0, 0.0, 1.0];
        let srv_y = self.srv_y.as_ref().expect("Y SRV initialized");
        let srv_uv = self.srv_uv.as_ref().expect("UV SRV initialized");

        self.context.clear_rtv(rtv, &clear_black);
        self.context.om_set_render_target(rtv);
        self.context.rs_set_viewport(&vp);
        self.context
            .ia_set_primitive_topology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.context.vs_set_shader(&self.vs);
        self.context.vs_set_constant_buffer(0, &self.transform_cb);
        self.context.ps_set_shader(&self.ps);
        self.context.ps_set_shader_resources_2(srv_y, srv_uv);
        self.context.ps_set_sampler(&self.sampler);
        self.context.draw(3, 0);

        // Unbind video SRVs so the decoder can safely overwrite the NV12 texture on the next frame.
        self.context.ps_unbind_shader_resources_2();

        // Zero-DWM Embedded Telemetry HUD (1 single draw call, <= 13 KiB VRAM, 100% Independent Flip).
        if let (Some(lines), Some(hud)) = (hud_lines, self.hud.as_mut()) {
            hud.update_text(&self.context, lines);
            hud.draw(&self.context, self.win_w, self.win_h);
        }

        let flags = if self.allow_tearing {
            DXGI_PRESENT_ALLOW_TEARING
        } else {
            0
        };
        self.swap_chain.present(0, flags);
        Ok(())
    }
}

fn create_backbuffer_rtv(
    device: &D3d11Device,
    swap_chain: &DxgiSwapChain3,
) -> Result<D3d11RenderTargetView, String> {
    let backbuf = swap_chain.get_backbuffer_texture()?;
    device.create_rtv(&backbuf)
}

fn create_linear_sampler(device: &D3d11Device) -> Result<D3d11SamplerState, String> {
    let desc = D3d11SamplerDesc {
        filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        address_u: D3D11_TEXTURE_ADDRESS_CLAMP,
        address_v: D3D11_TEXTURE_ADDRESS_CLAMP,
        address_w: D3D11_TEXTURE_ADDRESS_CLAMP,
        mip_lod_bias: 0.0,
        max_anisotropy: 1,
        comparison_func: D3D11_COMPARISON_NEVER,
        border_color: [0.0; 4],
        min_lod: 0.0,
        max_lod: f32::MAX,
    };
    device.create_sampler_state(&desc)
}

fn compile_nv12_shaders(
    device: &D3d11Device,
) -> Result<(D3d11VertexShader, D3d11PixelShader), String> {
    let vs_blob = compile_hlsl(
        NV12_HLSL_SHADER,
        b"w2w_nv12.hlsl\0",
        b"VSMain\0",
        b"vs_5_0\0",
    )?;
    let ps_blob = compile_hlsl(
        NV12_HLSL_SHADER,
        b"w2w_nv12.hlsl\0",
        b"PSMain\0",
        b"ps_5_0\0",
    )?;
    let vs = device.create_vertex_shader(vs_blob.as_bytes())?;
    let ps = device.create_pixel_shader(ps_blob.as_bytes())?;
    Ok((vs, ps))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn eval_uv(affine: [f32; 8], px: f32, py: f32) -> (f32, f32) {
        (
            affine[0] + px * affine[2] + py * affine[4],
            affine[1] + px * affine[3] + py * affine[5],
        )
    }

    #[test]
    fn d3d11_uv_affine_matches_rotation_and_content_crop_and_inverse_pointer() {
        let content = [0.1, 0.2, 0.9, 0.8]; // 800x600 effective inside 1000x1000
        let map_c = |u: f32, v: f32| (0.1 + u * 0.8, 0.2 + v * 0.6);

        for rot in [0u16, 90, 180, 270] {
            let affine = compute_uv_affine(rot, content);
            let vp = compute_fit_viewport(1920, 1080, 1000, 1000, rot, content);

            // Effective aspect ratio: 4:3 for 0/180 -> 1440x1080; 3:4 for 90/270 -> 810x1080
            if rot == 0 || rot == 180 {
                assert!(approx(vp.vp_w, 1440.0) && approx(vp.vp_h, 1080.0));
                assert!(approx(vp.vp_x, 240.0) && approx(vp.vp_y, 0.0));
            } else {
                assert!(approx(vp.vp_w, 810.0) && approx(vp.vp_h, 1080.0));
                assert!(approx(vp.vp_x, 555.0) && approx(vp.vp_y, 0.0));
            }

            // Clicking in pillarbox bar returns None when not dragging, clamps when dragging
            assert_eq!(vp.map_client_to_u16(10.0, 540.0, false), None);
            assert!(vp.map_client_to_u16(10.0, 540.0, true).is_some());

            // Verify every corner's inverse-mapped normalized coord matches the shader's sampled UV!
            for (px, py) in [(0.0f32, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                let (su, sv) = eval_uv(affine, px, py);
                let cx = vp.vp_x + px * vp.vp_w;
                let cy = vp.vp_y + py * vp.vp_h;
                let (xu, yu) = vp.map_client_to_u16(cx, cy, true).unwrap();
                let (eu, ev) = map_c(xu as f32 / 65535.0, yu as f32 / 65535.0);
                assert!(
                    (su - eu).abs() < 1e-3 && (sv - ev).abs() < 1e-3,
                    "rot={rot} corner=({px},{py}): shader=({su},{sv}) != inverse=({eu},{ev})"
                );
            }
        }
    }

    #[test]
    fn d3d11_nv12_hlsl_shader_compiles_cleanly() {
        let vs = compile_hlsl(
            NV12_HLSL_SHADER,
            b"w2w_nv12.hlsl\0",
            b"VSMain\0",
            b"vs_5_0\0",
        )
        .expect("VSMain must compile cleanly");
        let ps = compile_hlsl(
            NV12_HLSL_SHADER,
            b"w2w_nv12.hlsl\0",
            b"PSMain\0",
            b"ps_5_0\0",
        )
        .expect("PSMain must compile cleanly");
        assert!(!vs.as_bytes().is_empty());
        assert!(!ps.as_bytes().is_empty());
    }
}

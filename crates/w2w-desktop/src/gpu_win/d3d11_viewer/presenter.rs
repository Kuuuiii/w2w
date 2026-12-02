//! Pure-D3D11 Flip-Model 240Hz swap-chain presenter (`IDXGISwapChain3`) + HLSL NV12 -> BT.709 RGB shader.
//!
//! Includes RAII `WaitableHandle` and drops the back-buffer `ID3D11RenderTargetView` BEFORE
//! `IDXGISwapChain::ResizeBuffers` so window resizing never fails with `DXGI_ERROR_INVALID_CALL`.

use std::ffi::c_void;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::win_com::d3d11::{
    compile_hlsl, D3d11Context, D3d11Device, D3d11PixelShader, D3d11RenderTargetView,
    D3d11SamplerDesc, D3d11SamplerState, D3d11ShaderResourceView, D3d11SrvDesc2D, D3d11Texture2D,
    D3d11VertexShader, D3d11Viewport, DxgiSampleDesc, DxgiSwapChain3, DxgiSwapChainDesc1,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D, DXGI_ALPHA_MODE_IGNORE,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM,
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

/// Embedded 25-line HLSL NV12 -> BT.709 RGB shader (fullscreen triangle via `SV_VertexID`).
const NV12_HLSL_SHADER: &str = r#"
struct VSOut { float4 pos : SV_POSITION; float2 uv : TEXCOORD0; };
VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 uv = float2((id << 1) & 2, id & 2);
    o.uv = uv;
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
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

    fn wait(&self, timeout_ms: u32) {
        // SAFETY: `self.0` is an owned non-null Win32 waitable object handle.
        unsafe {
            let _ = WaitForSingleObject(self.0, timeout_ms);
        }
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
    latency_waitable: Option<WaitableHandle>,
    allow_tearing: bool,
    win_w: u32,
    win_h: u32,
    cached_tex_ptr: *mut c_void,
    srv_y: Option<D3d11ShaderResourceView>,
    srv_uv: Option<D3d11ShaderResourceView>,
}

impl D3d11Presenter {
    pub(super) fn new(
        device: D3d11Device,
        context: D3d11Context,
        hwnd: HWND,
        w: u32,
        h: u32,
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
            buffer_count: 2,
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

        Ok(Self {
            device,
            context,
            swap_chain,
            rtv: Some(rtv),
            vs,
            ps,
            sampler,
            latency_waitable,
            allow_tearing,
            win_w: w,
            win_h: h,
            cached_tex_ptr: null_mut(),
            srv_y: None,
            srv_uv: None,
        })
    }

    pub(super) fn allow_tearing(&self) -> bool {
        self.allow_tearing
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
            .resize_buffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, flags)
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
    ) -> Result<(), String> {
        if let Some(waitable) = &self.latency_waitable {
            waitable.wait(4);
        }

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

        // Aspect-ratio-preserving Fit viewport.
        let win_w = self.win_w.max(1) as f32;
        let win_h = self.win_h.max(1) as f32;
        let vid_w = video_w.max(1) as f32;
        let vid_h = video_h.max(1) as f32;
        let scale = (win_w / vid_w).min(win_h / vid_h);
        let vp_w = (vid_w * scale).round();
        let vp_h = (vid_h * scale).round();
        let vp = D3d11Viewport {
            top_left_x: ((win_w - vp_w) * 0.5).floor(),
            top_left_y: ((win_h - vp_h) * 0.5).floor(),
            width: vp_w,
            height: vp_h,
            min_depth: 0.0,
            max_depth: 1.0,
        };

        let clear_black = [0.0f32, 0.0, 0.0, 1.0];
        let srv_y = self.srv_y.as_ref().expect("Y SRV initialized");
        let srv_uv = self.srv_uv.as_ref().expect("UV SRV initialized");

        self.context.clear_rtv(rtv, &clear_black);
        self.context.om_set_render_target(rtv);
        self.context.rs_set_viewport(&vp);
        self.context
            .ia_set_primitive_topology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.context.vs_set_shader(&self.vs);
        self.context.ps_set_shader(&self.ps);
        self.context.ps_set_shader_resources_2(srv_y, srv_uv);
        self.context.ps_set_sampler(&self.sampler);
        self.context.draw(3, 0);

        // Unbind SRVs so the decoder can safely overwrite the NV12 texture on the next frame.
        self.context.ps_unbind_shader_resources_2();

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

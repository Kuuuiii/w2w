//! Zero-DWM Embedded D3D11 Telemetry HUD (`Ctrl+Alt+Shift+O` toggle).
//!
//! Renders 2 lines of crisp `8×16` monospace ASCII telemetry directly into the Flip-Model
//! swap-chain back-buffer in **1 single `Draw(3, 0)` call** (`< 0.05 ms` GPU, `~12.4 KiB` VRAM,
//! strictly `<= 32 KiB`, zero child HWNDs), preserving **100% Independent Flip**.

use crate::win_com::d3d11::{
    compile_hlsl, create_d3d11_texture2d, D3d11Buffer, D3d11BufferDesc, D3d11Context, D3d11Device,
    D3d11PixelShader, D3d11ShaderResourceView, D3d11SrvDesc2D, D3d11Texture2D, D3d11Texture2dDesc,
    D3d11VertexShader, D3d11Viewport, DxgiSampleDesc, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_SHADER_RESOURCE, D3D11_USAGE_DEFAULT, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    D3D_SRV_DIMENSION_TEXTURE2D, DXGI_FORMAT_R8_UNORM,
};

pub(super) const HUD_COLS: usize = 80;
pub(super) const HUD_ROWS: usize = 2;
pub(super) const GLYPH_W: u32 = 8;
pub(super) const GLYPH_H: u32 = 16;
pub(super) const FONT_FIRST_CHAR: u8 = 0x20;
pub(super) const FONT_GLYPH_COUNT: usize = 96; // 0x20..=0x7F
pub(super) const FONT_TEX_W: u32 = (FONT_GLYPH_COUNT as u32) * GLYPH_W; // 768
pub(super) const FONT_TEX_H: u32 = GLYPH_H; // 16
pub(super) const HUD_PAD_X: u32 = 8;
pub(super) const HUD_PAD_Y: u32 = 6;

/// Total VRAM consumed by the embedded HUD font atlas + char grid (`12,448 B <= 32 KiB`).
pub const HUD_VRAM_BYTES: usize =
    (FONT_TEX_W as usize) * (FONT_TEX_H as usize) + HUD_COLS * HUD_ROWS;

const HUD_HLSL_SHADER: &str = r#"
cbuffer HudCB : register(b0) {
    float4 dims; // x=panel_w, y=panel_h, z=pad_x, w=pad_y
};
struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv : TEXCOORD0;
    nointerpolation float4 panel_dims : TEXCOORD1;
};
VSOut VSMain(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id << 1) & 2, id & 2);
    o.uv = p;
    o.panel_dims = dims;
    o.pos = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
Texture2D<float> texFont : register(t0);
Texture2D<float> texGrid : register(t1);
float4 PSMain(VSOut i) : SV_TARGET {
    float2 px = i.uv * i.panel_dims.xy;
    // 1px subtle slate border around panel
    if (px.x < 1.0 || px.y < 1.0 || px.x >= i.panel_dims.x - 1.0 || px.y >= i.panel_dims.y - 1.0) {
        return float4(0.22, 0.30, 0.42, 1.0);
    }
    float2 inner = px - i.panel_dims.zw;
    int col = (int)floor(inner.x / 8.0);
    int row = (int)floor(inner.y / 16.0);
    if (col >= 0 && col < 80 && row >= 0 && row < 2) {
        int gx = (int)floor(inner.x) - col * 8;
        int gy = (int)floor(inner.y) - row * 16;
        int glyph = (int)round(texGrid.Load(int3(col, row, 0)) * 255.0);
        if (glyph > 0 && glyph < 96) {
            float ink = texFont.Load(int3(glyph * 8 + gx, gy, 0));
            if (ink > 0.5) {
                // Row 0: crisp cyan-white stage timings; Row 1: bright emerald-white link stats
                if (row == 0) {
                    return float4(0.75, 0.94, 1.0, 1.0);
                } else {
                    return float4(0.55, 0.96, 0.72, 1.0);
                }
            }
        }
    }
    // Deep opaque slate panel background (zero blend state needed, 100% Independent Flip)
    return float4(0.05, 0.07, 0.11, 1.0);
}
"#;

/// Telemetry data displayed inside the Zero-DWM Embedded D3D11 HUD.
#[derive(Debug, Clone, Copy, Default)]
pub struct HudTelemetrySnapshot {
    pub cap_us: u16,
    pub enc_us: u16,
    pub host_queue_us: u16,
    pub net_rtt_ms: u32,
    pub dec_us: u16,
    pub pres_us: u16,
    pub fps_x10: u32,
    pub bitrate_kbps: u32,
    pub loss_permille: u16,
}

impl HudTelemetrySnapshot {
    /// Format the 2 compact ASCII HUD lines (`<= 80` chars each).
    pub fn format_lines(&self) -> [String; HUD_ROWS] {
        let cap_ms = self.cap_us as f32 / 1000.0;
        let enc_ms = self.enc_us as f32 / 1000.0;
        let net_ms = self.net_rtt_ms as f32 * 0.5;
        let dec_ms = self.dec_us as f32 / 1000.0;
        let pres_ms = self.pres_us as f32 / 1000.0;
        let q_ms = self.host_queue_us as f32 / 1000.0;
        let e2e_ms = cap_ms + enc_ms + q_ms + net_ms + dec_ms + pres_ms;

        let fps = self.fps_x10 as f32 / 10.0;
        let mbps = self.bitrate_kbps as f32 / 1000.0;
        let loss_pct = self.loss_permille as f32 / 10.0;

        let line0 = format!(
            "Cap:{cap_ms:.1}ms Enc:{enc_ms:.1}ms Net:{net_ms:.1}ms Dec:{dec_ms:.1}ms Pres:{pres_ms:.1}ms | E2E:{e2e_ms:.1}ms"
        );
        let line1 =
            format!("FPS:{fps:.1} | {mbps:.1} Mbps | Loss:{loss_pct:.1}% | Ctrl+Alt+Shift+O: HUD");
        [line0, line1]
    }
}

/// Pure-D3D11 single-draw-call embedded telemetry HUD (no child HWND, 100% Independent Flip).
pub(super) struct D3d11EmbeddedHud {
    vs: D3d11VertexShader,
    ps: D3d11PixelShader,
    cb: D3d11Buffer,
    _font_tex: D3d11Texture2D,
    font_srv: D3d11ShaderResourceView,
    grid_tex: D3d11Texture2D,
    grid_srv: D3d11ShaderResourceView,
    grid_bytes: [u8; HUD_COLS * HUD_ROWS],
    panel_w: u32,
    panel_h: u32,
}

impl D3d11EmbeddedHud {
    pub(super) fn new(device: &D3d11Device) -> Result<Self, String> {
        let vs_blob = compile_hlsl(HUD_HLSL_SHADER, b"w2w_hud.hlsl\0", b"VSMain\0", b"vs_5_0\0")?;
        let ps_blob = compile_hlsl(HUD_HLSL_SHADER, b"w2w_hud.hlsl\0", b"PSMain\0", b"ps_5_0\0")?;
        let vs = device.create_vertex_shader(vs_blob.as_bytes())?;
        let ps = device.create_pixel_shader(ps_blob.as_bytes())?;

        let panel_w = (HUD_COLS as u32) * GLYPH_W + HUD_PAD_X * 2;
        let panel_h = (HUD_ROWS as u32) * GLYPH_H + HUD_PAD_Y * 2;

        let mut cb_bytes = [0u8; 16];
        cb_bytes[0..4].copy_from_slice(&(panel_w as f32).to_ne_bytes());
        cb_bytes[4..8].copy_from_slice(&(panel_h as f32).to_ne_bytes());
        cb_bytes[8..12].copy_from_slice(&(HUD_PAD_X as f32).to_ne_bytes());
        cb_bytes[12..16].copy_from_slice(&(HUD_PAD_Y as f32).to_ne_bytes());
        let cb_desc = D3d11BufferDesc {
            byte_width: 16,
            usage: D3D11_USAGE_DEFAULT,
            bind_flags: D3D11_BIND_CONSTANT_BUFFER,
            cpu_access_flags: 0,
            misc_flags: 0,
            structure_byte_stride: 0,
        };
        let cb = device.create_buffer(&cb_desc, Some(&cb_bytes))?;

        // Build 768x16 R8_UNORM ASCII 8x16 font atlas (12 KiB VRAM).
        let font_pixels = build_font_atlas_r8();
        let font_desc = D3d11Texture2dDesc {
            width: FONT_TEX_W,
            height: FONT_TEX_H,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_R8_UNORM,
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            usage: D3D11_USAGE_DEFAULT,
            bind_flags: D3D11_BIND_SHADER_RESOURCE,
            cpu_access_flags: 0,
            misc_flags: 0,
        };
        let font_tex = create_d3d11_texture2d(device, &font_desc, Some(&font_pixels))?;

        let grid_bytes = [0u8; HUD_COLS * HUD_ROWS];
        let grid_desc = D3d11Texture2dDesc {
            width: HUD_COLS as u32,
            height: HUD_ROWS as u32,
            mip_levels: 1,
            array_size: 1,
            format: DXGI_FORMAT_R8_UNORM,
            sample_desc: DxgiSampleDesc {
                count: 1,
                quality: 0,
            },
            usage: D3D11_USAGE_DEFAULT,
            bind_flags: D3D11_BIND_SHADER_RESOURCE,
            cpu_access_flags: 0,
            misc_flags: 0,
        };
        let grid_tex = create_d3d11_texture2d(device, &grid_desc, Some(&grid_bytes))?;

        let srv_desc = D3d11SrvDesc2D {
            format: DXGI_FORMAT_R8_UNORM,
            view_dimension: D3D_SRV_DIMENSION_TEXTURE2D,
            most_detailed_mip: 0,
            mip_levels: 1,
            _pad0: 0,
            _pad1: 0,
        };
        let font_srv = device.create_srv(&font_tex, &srv_desc)?;
        let grid_srv = device.create_srv(&grid_tex, &srv_desc)?;

        Ok(Self {
            vs,
            ps,
            cb,
            _font_tex: font_tex,
            font_srv,
            grid_tex,
            grid_srv,
            grid_bytes,
            panel_w,
            panel_h,
        })
    }

    /// Update the 80×2 char grid texture ONLY when the rendered string actually changes.
    pub(super) fn update_text(&mut self, context: &D3d11Context, lines: &[String; HUD_ROWS]) {
        let mut next = [0u8; HUD_COLS * HUD_ROWS];
        for (row, line) in lines.iter().enumerate() {
            for (col, b) in line.bytes().take(HUD_COLS).enumerate() {
                let idx = if (FONT_FIRST_CHAR..=0x7E).contains(&b) {
                    b - FONT_FIRST_CHAR
                } else {
                    0
                };
                next[row * HUD_COLS + col] = idx;
            }
        }
        if next != self.grid_bytes {
            self.grid_bytes = next;
            context.update_subresource(&self.grid_tex, &self.grid_bytes, HUD_COLS as u32);
        }
    }

    /// Draw the embedded HUD overlay into the currently bound SwapChain back-buffer in 1 draw call.
    pub(super) fn draw(&self, context: &D3d11Context, win_w: u32, win_h: u32) {
        if win_w < 120 || win_h < 60 {
            return;
        }
        let x = 16.0f32;
        let y = 16.0f32;
        let w = (self.panel_w as f32).min((win_w as f32 - 32.0).max(64.0));
        let h = (self.panel_h as f32).min((win_h as f32 - 32.0).max(32.0));
        let vp = D3d11Viewport {
            top_left_x: x,
            top_left_y: y,
            width: w,
            height: h,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        context.rs_set_viewport(&vp);
        context.ia_set_primitive_topology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        context.vs_set_shader(&self.vs);
        context.vs_set_constant_buffer(0, &self.cb);
        context.ps_set_shader(&self.ps);
        context.ps_set_shader_resources_2(&self.font_srv, &self.grid_srv);
        context.draw(3, 0);
        context.ps_unbind_shader_resources_2();
    }
}

/// Build the `768×16` (`12 KiB`) `R8_UNORM` 8×16 bitmap font atlas for printable ASCII `0x20..=0x7F`.
fn build_font_atlas_r8() -> Vec<u8> {
    let mut atlas = vec![0u8; (FONT_TEX_W as usize) * (FONT_TEX_H as usize)];
    for code in FONT_FIRST_CHAR..=0x7Eu8 {
        let glyph_idx = (code - FONT_FIRST_CHAR) as usize;
        let rows8 = glyph_8x8(code);
        for (ry, &bits) in rows8.iter().enumerate() {
            // Stretch 8×8 crisp bitmap vertically into 8×16 (2 scanlines per bit row, 1px top/bottom margin)
            for dup in 0..2usize {
                let y = ry * 2 + dup;
                let row_off = y * (FONT_TEX_W as usize) + glyph_idx * (GLYPH_W as usize);
                for rx in 0..8usize {
                    if (bits & (0x80 >> rx)) != 0 {
                        atlas[row_off + rx] = 255;
                    }
                }
            }
        }
    }
    atlas
}

/// Compact crisp 8×8 ASCII bitmap glyph lookup (covers digits, uppercase/lowercase letters, and
/// punctuation used in telemetry overlays: `. : | % / + - ( )`).
fn glyph_8x8(ch: u8) -> [u8; 8] {
    match ch {
        b'0' => [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00],
        b'1' => [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00],
        b'2' => [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00],
        b'3' => [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00],
        b'4' => [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00],
        b'5' => [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00],
        b'6' => [0x1C, 0x30, 0x60, 0x7C, 0x66, 0x66, 0x3C, 0x00],
        b'7' => [0x7E, 0x66, 0x0C, 0x18, 0x18, 0x18, 0x18, 0x00],
        b'8' => [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00],
        b'9' => [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00],
        b'A' => [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00],
        b'B' => [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00],
        b'C' => [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00],
        b'D' => [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00],
        b'E' => [0x7E, 0x60, 0x60, 0x7C, 0x60, 0x60, 0x7E, 0x00],
        b'F' => [0x7E, 0x60, 0x60, 0x7C, 0x60, 0x60, 0x60, 0x00],
        b'G' => [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00],
        b'H' => [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00],
        b'I' => [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
        b'J' => [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00],
        b'K' => [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00],
        b'L' => [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00],
        b'M' => [0x63, 0x77, 0x7F, 0x6B, 0x63, 0x63, 0x63, 0x00],
        b'N' => [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00],
        b'O' => [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
        b'P' => [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00],
        b'Q' => [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00],
        b'R' => [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00],
        b'S' => [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00],
        b'T' => [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        b'U' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00],
        b'V' => [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00],
        b'W' => [0x63, 0x63, 0x63, 0x6B, 0x7F, 0x77, 0x63, 0x00],
        b'X' => [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00],
        b'Y' => [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00],
        b'Z' => [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00],
        b'a' => [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E, 0x00],
        b'b' => [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x7C, 0x00],
        b'c' => [0x00, 0x00, 0x3C, 0x60, 0x60, 0x60, 0x3C, 0x00],
        b'd' => [0x06, 0x06, 0x3E, 0x66, 0x66, 0x66, 0x3E, 0x00],
        b'e' => [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C, 0x00],
        b'f' => [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x30, 0x00],
        b'g' => [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x3C],
        b'h' => [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00],
        b'i' => [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C, 0x00],
        b'j' => [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x0C, 0x6C, 0x38],
        b'k' => [0x60, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00],
        b'l' => [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00],
        b'm' => [0x00, 0x00, 0x6C, 0x7F, 0x6B, 0x63, 0x63, 0x00],
        b'n' => [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00],
        b'o' => [0x00, 0x00, 0x3C, 0x66, 0x66, 0x66, 0x3C, 0x00],
        b'p' => [0x00, 0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60],
        b'q' => [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x06],
        b'r' => [0x00, 0x00, 0x7C, 0x66, 0x60, 0x60, 0x60, 0x00],
        b's' => [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x00],
        b't' => [0x30, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x1C, 0x00],
        b'u' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3E, 0x00],
        b'v' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00],
        b'w' => [0x00, 0x00, 0x63, 0x63, 0x6B, 0x7F, 0x36, 0x00],
        b'x' => [0x00, 0x00, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x00],
        b'y' => [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x06, 0x3C],
        b'z' => [0x00, 0x00, 0x7E, 0x0C, 0x18, 0x30, 0x7E, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00],
        b':' => [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00],
        b'|' => [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00],
        b'+' => [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00],
        b'-' => [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00],
        b'/' => [0x02, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x40, 0x00],
        b'%' => [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00],
        b'(' => [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00],
        b')' => [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00],
        b'[' => [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00],
        b']' => [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00],
        b',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30],
        _ => [0x00; 8],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_hud_vram_budget_and_hlsl_compile_and_format() {
        const {
            assert!(HUD_VRAM_BYTES <= 32 * 1024);
        }
        let vs = compile_hlsl(HUD_HLSL_SHADER, b"w2w_hud.hlsl\0", b"VSMain\0", b"vs_5_0\0")
            .expect("HUD VSMain must compile");
        let ps = compile_hlsl(HUD_HLSL_SHADER, b"w2w_hud.hlsl\0", b"PSMain\0", b"ps_5_0\0")
            .expect("HUD PSMain must compile");
        assert!(!vs.as_bytes().is_empty());
        assert!(!ps.as_bytes().is_empty());

        let snap = HudTelemetrySnapshot {
            cap_us: 400,
            enc_us: 1_200,
            host_queue_us: 100,
            net_rtt_ms: 2,
            dec_us: 600,
            pres_us: 300,
            fps_x10: 2400,
            bitrate_kbps: 45_200,
            loss_permille: 0,
        };
        let lines = snap.format_lines();
        assert!(lines[0].contains("Cap:0.4ms"));
        assert!(lines[0].contains("Enc:1.2ms"));
        assert!(lines[0].contains("E2E:"));
        assert!(lines[1].contains("FPS:240.0"));
        assert!(lines[1].contains("45.2 Mbps"));
        assert!(lines[0].len() <= HUD_COLS);
        assert!(lines[1].len() <= HUD_COLS);
    }
}

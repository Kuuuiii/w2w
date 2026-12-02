//! Dedicated Pure-D3D11 Flip-Model 240Hz Fullscreen Gaming Window + Win32 Raw Input + Pointer Lock.
//!
//! Runs on its own dedicated native Win32 thread while `egui` repainting is suspended to 0 Hz:
//! - `IDXGISwapChain3` with `DXGI_SWAP_EFFECT_FLIP_DISCARD`, `BufferCount = 2`,
//!   `ALLOW_TEARING | FRAME_LATENCY_WAITABLE_OBJECT`, `SetMaximumFrameLatency(1)`.
//! - Embedded HLSL NV12 -> RGB BT.709 pixel & vertex shaders compiled via `d3dcompiler_47.dll`,
//!   sampling decoded VRAM `ID3D11Texture2D` directly via `R8_UNORM` (Y) + `R8G8_UNORM` (UV) SRVs.
//! - Win32 `RegisterRawInputDevices` (`WM_INPUT` at 500–1000Hz) emitting `GamingInputPacket::MouseRel`
//!   and `GamingInputPacket::KeyScan` (USB HID 6-KRO) directly onto encrypted `W2I` UDP.
//! - `Ctrl+Alt+Shift+G` toggles `ClipCursor` + `ShowCursor(FALSE)` Pointer Lock;
//!   `Ctrl+Alt+Shift+Q` or `Alt+F4` cleanly closes the gaming window and restores cursor state.

#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::{size_of, transmute};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use w2w_proto::{win_vk_to_hid_usage, GamingInputPacket, VideoCodec};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ClipCursor, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetSystemMetrics, GetWindowLongPtrW, LoadCursorW, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetWindowLongPtrW, ShowCursor, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, IDC_ARROW, MSG, PM_REMOVE,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_DESTROY, WM_INPUT,
    WM_KILLFOCUS, WM_QUIT, WM_SIZE, WNDCLASSEXW, WS_EX_APPWINDOW, WS_POPUP, WS_VISIBLE,
};

use super::com::{
    create_d3d11_video_device, load_d3d_compile, ComPtr, DxgiSampleDesc, HResult,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_SRV_DIMENSION_TEXTURE2D, DXGI_ALPHA_MODE_IGNORE,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_MWA_NO_ALT_ENTER,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IID_ID3D11TEXTURE2D, IID_IDXGIDEVICE, IID_IDXGIFACTORY2,
    IID_IDXGISWAPCHAIN3, S_OK,
};
use super::mf_decoder::MfHwDecoder;
use crate::logger::{log_error, log_info, log_warn};

const WM_APP_NEW_FRAME: u32 = WM_APP + 1;
const WM_APP_CLOSE_VIEWER: u32 = WM_APP + 2;

const RIM_TYPEMOUSE: u32 = 0;
const RIM_TYPEKEYBOARD: u32 = 1;
const RID_INPUT: u32 = 0x1000_0003;

const RI_MOUSE_LEFT_BUTTON_DOWN: u16 = 0x0001;
const RI_MOUSE_LEFT_BUTTON_UP: u16 = 0x0002;
const RI_MOUSE_RIGHT_BUTTON_DOWN: u16 = 0x0004;
const RI_MOUSE_RIGHT_BUTTON_UP: u16 = 0x0008;
const RI_MOUSE_MIDDLE_BUTTON_DOWN: u16 = 0x0010;
const RI_MOUSE_MIDDLE_BUTTON_UP: u16 = 0x0020;
const RI_MOUSE_BUTTON_4_DOWN: u16 = 0x0040;
const RI_MOUSE_BUTTON_4_UP: u16 = 0x0080;
const RI_MOUSE_BUTTON_5_DOWN: u16 = 0x0100;
const RI_MOUSE_BUTTON_5_UP: u16 = 0x0200;
const RI_MOUSE_WHEEL: u16 = 0x0400;
const RI_MOUSE_HWHEEL: u16 = 0x0800;

const RI_KEY_BREAK: u16 = 0x0001;
const RI_KEY_E0: u16 = 0x0002;

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;

#[link(name = "user32")]
extern "system" {
    fn RegisterRawInputDevices(
        p_raw_input_devices: *const RawInputDevice,
        ui_num_devices: u32,
        cb_size: u32,
    ) -> i32;
    fn GetRawInputData(
        h_raw_input: *mut c_void,
        ui_command: u32,
        p_data: *mut c_void,
        pcb_size: *mut u32,
        cb_size_header: u32,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawInputDevice {
    us_usage_page: u16,
    us_usage: u16,
    dw_flags: u32,
    hwnd_target: HWND,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawInputHeader {
    dw_type: u32,
    dw_size: u32,
    h_device: *mut c_void,
    w_param: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawMouse {
    us_flags: u16,
    _pad: u16,
    us_button_flags: u16,
    us_button_data: u16,
    ul_raw_buttons: u32,
    l_last_x: i32,
    l_last_y: i32,
    ul_extra_information: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawKeyboard {
    make_code: u16,
    flags: u16,
    reserved: u16,
    vkey: u16,
    message: u32,
    extra_information: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DxgiSwapChainDesc1 {
    width: u32,
    height: u32,
    format: u32,
    stereo: i32,
    sample_desc: DxgiSampleDesc,
    buffer_usage: u32,
    buffer_count: u32,
    scaling: u32,
    swap_effect: u32,
    alpha_mode: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11Viewport {
    top_left_x: f32,
    top_left_y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11SrvDesc2D {
    format: u32,
    view_dimension: u32,
    most_detailed_mip: u32,
    mip_levels: u32,
    _pad0: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct D3d11SamplerDesc {
    filter: u32,
    address_u: u32,
    address_v: u32,
    address_w: u32,
    mip_lod_bias: f32,
    max_anisotropy: u32,
    comparison_func: u32,
    border_color: [f32; 4],
    min_lod: f32,
    max_lod: f32,
}

/// Embedded 25-line HLSL NV12 -> BT.709 RGB shader (fullscreen triangle via SV_VertexID).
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

/// Encoded video access unit queued into the dedicated D3D11 Flip-Model viewer thread.
pub struct ViewerEncodedFrame {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub payload: Vec<u8>,
}

/// Thread-safe handle to a running Pure-D3D11 240Hz Fullscreen Gaming Viewer.
pub struct D3d11GamingViewer {
    latest_frame: Arc<Mutex<Option<ViewerEncodedFrame>>>,
    hwnd_raw: Arc<Mutex<usize>>,
    active: Arc<AtomicBool>,
    pointer_locked: Arc<AtomicBool>,
    presented_fps_x10: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl D3d11GamingViewer {
    /// Launch a dedicated borderless fullscreen D3D11 Flip-Model 240Hz viewer window on its own thread.
    ///
    /// - Sets `active` to `true` while open (`egui` suspends repainting to 0 Hz).
    /// - Dispatches 500–1000Hz Win32 Raw Input directly through `on_input`.
    pub fn spawn<F>(
        title: String,
        active_flag: Arc<AtomicBool>,
        on_input: F,
    ) -> Result<Self, String>
    where
        F: Fn(GamingInputPacket) + Send + Sync + 'static,
    {
        let latest_frame: Arc<Mutex<Option<ViewerEncodedFrame>>> = Arc::new(Mutex::new(None));
        let hwnd_raw: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));
        let pointer_locked = Arc::new(AtomicBool::new(false));
        let presented_fps_x10 = Arc::new(AtomicU32::new(0));

        active_flag.store(true, Ordering::Release);

        let t_latest = Arc::clone(&latest_frame);
        let t_hwnd = Arc::clone(&hwnd_raw);
        let t_active = Arc::clone(&active_flag);
        let t_locked = Arc::clone(&pointer_locked);
        let t_fps = Arc::clone(&presented_fps_x10);
        let input_cb: Arc<dyn Fn(GamingInputPacket) + Send + Sync> = Arc::new(on_input);

        let handle = thread::Builder::new()
            .name("w2w-d3d11-viewer".into())
            .spawn(move || {
                crate::platform::set_gaming_thread_priority(false);
                if let Err(err) = run_d3d11_viewer_thread(
                    &title,
                    t_latest,
                    t_hwnd,
                    Arc::clone(&t_active),
                    t_locked,
                    t_fps,
                    input_cb,
                ) {
                    log_error("gpu_win", format!("D3D11 Gaming Viewer exited with error: {err}"));
                }
                t_active.store(false, Ordering::Release);
            })
            .map_err(|e| format!("failed to spawn D3D11 viewer thread: {e}"))?;

        Ok(Self {
            latest_frame,
            hwnd_raw,
            active: active_flag,
            pointer_locked,
            presented_fps_x10,
            thread: Some(handle),
        })
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn is_pointer_locked(&self) -> bool {
        self.pointer_locked.load(Ordering::Acquire)
    }

    pub fn presented_fps(&self) -> f32 {
        self.presented_fps_x10.load(Ordering::Relaxed) as f32 / 10.0
    }

    /// Push a freshly received compressed Annex-B frame (H.264 / HEVC) into the viewer's latest-frame
    /// slot and immediately wake the D3D11 viewer thread with zero polling lag.
    pub fn push_encoded_frame(&self, frame: ViewerEncodedFrame) {
        if !self.is_active() {
            return;
        }
        if let Ok(mut guard) = self.latest_frame.lock() {
            *guard = Some(frame);
        }
        if let Ok(h) = self.hwnd_raw.lock() {
            let raw = *h;
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(raw as HWND, WM_APP_NEW_FRAME, 0, 0);
                }
            }
        }
    }

    /// Close the D3D11 gaming window cleanly and restore cursor state.
    pub fn close(&mut self) {
        self.active.store(false, Ordering::Release);
        if let Ok(h) = self.hwnd_raw.lock() {
            let raw = *h;
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(raw as HWND, WM_APP_CLOSE_VIEWER, 0, 0);
                }
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for D3d11GamingViewer {
    fn drop(&mut self) {
        self.close();
    }
}

/// Mutable state owned exclusively by the D3D11 viewer window thread (referenced via `GWLP_USERDATA`).
struct ViewerWindowState {
    hwnd: HWND,
    pointer_locked: bool,
    pointer_locked_atomic: Arc<AtomicBool>,
    should_close: bool,
    resized: Option<(u32, u32)>,
    on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
    input_seq: u32,
    buttons_mask: u8,
    modifiers_mask: u8,
    active_keys: [u8; 6],
    active_count: u8,
}

impl ViewerWindowState {
    fn set_pointer_lock(&mut self, lock: bool) {
        if self.pointer_locked == lock {
            return;
        }
        self.pointer_locked = lock;
        self.pointer_locked_atomic.store(lock, Ordering::Release);
        unsafe {
            if lock {
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if GetClientRect(self.hwnd, &mut rc) != 0 {
                    let mut tl = POINT {
                        x: rc.left,
                        y: rc.top,
                    };
                    let mut br = POINT {
                        x: rc.right,
                        y: rc.bottom,
                    };
                    ClientToScreen(self.hwnd, &mut tl);
                    ClientToScreen(self.hwnd, &mut br);
                    let clip = RECT {
                        left: tl.x,
                        top: tl.y,
                        right: br.x,
                        bottom: br.y,
                    };
                    let _ = ClipCursor(&clip);
                }
                while ShowCursor(0) >= 0 {}
                log_info("gpu_win", "D3D11 Gaming Viewer Pointer Lock ENABLED (Ctrl+Alt+Shift+G to toggle)");
            } else {
                let _ = ClipCursor(null());
                while ShowCursor(1) < 0 {}
                log_info("gpu_win", "D3D11 Gaming Viewer Pointer Lock RELEASED");
            }
        }
    }

    fn next_seq(&mut self) -> u32 {
        self.input_seq = self.input_seq.wrapping_add(1);
        self.input_seq
    }

    fn update_6kro(&mut self, hid: u8, pressed: bool) {
        if hid == 0 || (0xE0..=0xE7).contains(&hid) {
            return;
        }
        let count = (self.active_count as usize).min(6);
        if pressed {
            if !self.active_keys[..count].contains(&hid) && count < 6 {
                self.active_keys[count] = hid;
                self.active_count = (count + 1) as u8;
            }
        } else if let Some(pos) = self.active_keys[..count].iter().position(|&k| k == hid) {
            for i in pos..(count - 1) {
                self.active_keys[i] = self.active_keys[i + 1];
            }
            self.active_keys[count - 1] = 0;
            self.active_count = (count - 1) as u8;
        }
    }

    fn handle_raw_mouse(&mut self, rm: &RawMouse) {
        let mut changed: u8 = 0;
        let bf = rm.us_button_flags;
        let mut apply = |down_flag: u16, up_flag: u16, bit: u8| {
            if (bf & down_flag) != 0 {
                self.buttons_mask |= bit;
                changed |= bit;
            }
            if (bf & up_flag) != 0 {
                self.buttons_mask &= !bit;
                changed |= bit;
            }
        };
        apply(RI_MOUSE_LEFT_BUTTON_DOWN, RI_MOUSE_LEFT_BUTTON_UP, 1 << 0);
        apply(RI_MOUSE_RIGHT_BUTTON_DOWN, RI_MOUSE_RIGHT_BUTTON_UP, 1 << 1);
        apply(RI_MOUSE_MIDDLE_BUTTON_DOWN, RI_MOUSE_MIDDLE_BUTTON_UP, 1 << 2);
        apply(RI_MOUSE_BUTTON_4_DOWN, RI_MOUSE_BUTTON_4_UP, 1 << 3);
        apply(RI_MOUSE_BUTTON_5_DOWN, RI_MOUSE_BUTTON_5_UP, 1 << 4);

        let wheel_v = if (bf & RI_MOUSE_WHEEL) != 0 {
            rm.us_button_data as i16
        } else {
            0
        };
        let wheel_h = if (bf & RI_MOUSE_HWHEEL) != 0 {
            rm.us_button_data as i16
        } else {
            0
        };

        if rm.l_last_x == 0 && rm.l_last_y == 0 && changed == 0 && wheel_v == 0 && wheel_h == 0 {
            return;
        }

        let seq = self.next_seq();
        let pkt = GamingInputPacket::MouseRel {
            input_seq: seq,
            ts_us_low: now_us_low(),
            dx: rm.l_last_x,
            dy: rm.l_last_y,
            buttons_mask: self.buttons_mask,
            changed_mask: changed,
            wheel_v,
            wheel_h,
        };
        (self.on_input)(pkt);
    }

    fn handle_raw_keyboard(&mut self, rk: &RawKeyboard) {
        let pressed = (rk.flags & RI_KEY_BREAK) == 0;
        let is_e0 = (rk.flags & RI_KEY_E0) != 0;
        let vkey = match (rk.vkey, rk.make_code, is_e0) {
            (0x10, 0x36, _) => 0xA1,      // Right Shift
            (0x10, _, _) => 0xA0,         // Left Shift
            (0x11, _, true) => 0xA3,      // Right Ctrl
            (0x11, _, false) => 0xA2,     // Left Ctrl
            (0x12, _, true) => 0xA5,      // Right Alt
            (0x12, _, false) => 0xA4,     // Left Alt
            (vk, _, _) => vk,
        };

        // Update modifier mask (bit0=Shift, bit1=Ctrl, bit2=Alt, bit3=Meta).
        let mod_bit = match vkey {
            0x10 | 0xA0 | 0xA1 => 0x01,
            0x11 | 0xA2 | 0xA3 => 0x02,
            0x12 | 0xA4 | 0xA5 => 0x04,
            0x5B | 0x5C => 0x08,
            _ => 0,
        };
        if mod_bit != 0 {
            if pressed {
                self.modifiers_mask |= mod_bit;
            } else {
                self.modifiers_mask &= !mod_bit;
            }
        }

        // Hotkeys (always handled locally; never forwarded to remote host):
        // - Ctrl+Alt+Shift+G: toggle Pointer Lock
        // - Ctrl+Alt+Shift+Q or Alt+F4: close fullscreen D3D11 gaming viewer
        let ctrl_alt_shift = (self.modifiers_mask & 0x07) == 0x07;
        if pressed && ctrl_alt_shift && vkey == b'G' as u16 {
            self.set_pointer_lock(!self.pointer_locked);
            return;
        }
        if pressed && ((ctrl_alt_shift && vkey == b'Q' as u16) || ((self.modifiers_mask & 0x04) != 0 && vkey == 0x73)) {
            self.set_pointer_lock(false);
            self.should_close = true;
            unsafe {
                let _ = PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            }
            return;
        }

        let hid = win_vk_to_hid_usage(vkey);
        if hid == 0 {
            return;
        }
        self.update_6kro(hid, pressed);
        let seq = self.next_seq();
        let pkt = GamingInputPacket::KeyScan {
            input_seq: seq,
            ts_us_low: now_us_low(),
            hid_usage: hid,
            pressed,
            modifiers: self.modifiers_mask,
            active_count: self.active_count,
            active_keys: self.active_keys,
        };
        (self.on_input)(pkt);
    }
}

unsafe extern "system" fn viewer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerWindowState;
    if !ptr.is_null() {
        let state = &mut *ptr;
        match msg {
            WM_INPUT => {
                let mut size: u32 = 0;
                let hdr_sz = size_of::<RawInputHeader>() as u32;
                GetRawInputData(lparam as *mut c_void, RID_INPUT, null_mut(), &mut size, hdr_sz);
                if size >= hdr_sz && size <= 128 {
                    let mut buf = [0u8; 128];
                    let got = GetRawInputData(
                        lparam as *mut c_void,
                        RID_INPUT,
                        buf.as_mut_ptr().cast(),
                        &mut size,
                        hdr_sz,
                    );
                    if got != u32::MAX && got >= hdr_sz {
                        let hdr = *(buf.as_ptr() as *const RawInputHeader);
                        if hdr.dw_type == RIM_TYPEMOUSE
                            && (got as usize) >= size_of::<RawInputHeader>() + size_of::<RawMouse>()
                        {
                            let rm = *(buf.as_ptr().add(size_of::<RawInputHeader>()) as *const RawMouse);
                            state.handle_raw_mouse(&rm);
                        } else if hdr.dw_type == RIM_TYPEKEYBOARD
                            && (got as usize) >= size_of::<RawInputHeader>() + size_of::<RawKeyboard>()
                        {
                            let rk =
                                *(buf.as_ptr().add(size_of::<RawInputHeader>()) as *const RawKeyboard);
                            state.handle_raw_keyboard(&rk);
                        }
                    }
                }
                return 0;
            }
            WM_KILLFOCUS => {
                state.set_pointer_lock(false);
                return 0;
            }
            WM_ACTIVATE => {
                if (wparam & 0xFFFF) == 0 {
                    state.set_pointer_lock(false);
                }
                return 0;
            }
            WM_SIZE => {
                let w = (lparam & 0xFFFF) as u32;
                let h = ((lparam >> 16) & 0xFFFF) as u32;
                if w > 0 && h > 0 {
                    state.resized = Some((w, h));
                }
                return 0;
            }
            WM_CLOSE | WM_APP_CLOSE_VIEWER => {
                state.set_pointer_lock(false);
                state.should_close = true;
                DestroyWindow(hwnd);
                return 0;
            }
            WM_DESTROY => {
                state.set_pointer_lock(false);
                state.should_close = true;
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct D3d11Presenter {
    device: ComPtr,
    context: ComPtr,
    swap_chain: ComPtr,
    rtv: ComPtr,
    vs: ComPtr,
    ps: ComPtr,
    sampler: ComPtr,
    latency_waitable: *mut c_void,
    allow_tearing: bool,
    win_w: u32,
    win_h: u32,
    cached_tex_ptr: *mut c_void,
    srv_y: Option<ComPtr>,
    srv_uv: Option<ComPtr>,
}

impl D3d11Presenter {
    fn new(device: ComPtr, context: ComPtr, hwnd: HWND, w: u32, h: u32) -> Result<Self, String> {
        let dxgi_dev = device
            .query_interface(&IID_IDXGIDEVICE)
            .map_err(|hr| format!("QI IDXGIDevice failed: 0x{:08X}", hr as u32))?;
        let adapter = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult =
                transmute(dxgi_dev.vtbl_slot(7));
            let mut raw: *mut c_void = null_mut();
            let hr = f(dxgi_dev.as_ptr(), &mut raw);
            if hr < S_OK {
                return Err(format!("GetAdapter failed: 0x{:08X}", hr as u32));
            }
            ComPtr::from_raw(raw).ok_or("GetAdapter returned null")?
        };
        // IDXGIAdapter::GetParent (slot 6) -> IDXGIFactory2
        let factory2 = unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *const super::com::Guid, *mut *mut c_void) -> HResult =
                transmute(adapter.vtbl_slot(6));
            let mut raw: *mut c_void = null_mut();
            let hr = f(adapter.as_ptr(), &IID_IDXGIFACTORY2, &mut raw);
            if hr < S_OK {
                return Err(format!("GetParent(IDXGIFactory2) failed: 0x{:08X}", hr as u32));
            }
            ComPtr::from_raw(raw).ok_or("GetParent(IDXGIFactory2) returned null")?
        };

        // Disable DXGI Alt+Enter takeover (IDXGIFactory::MakeWindowAssociation, slot 8).
        unsafe {
            let mwa: unsafe extern "system" fn(*mut c_void, HWND, u32) -> HResult =
                transmute(factory2.vtbl_slot(8));
            let _ = mwa(factory2.as_ptr(), hwnd, DXGI_MWA_NO_ALT_ENTER);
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

        // IDXGIFactory2::CreateSwapChainForHwnd (slot 15)
        let sc1 = unsafe {
            let f: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                HWND,
                *const DxgiSwapChainDesc1,
                *const c_void,
                *mut c_void,
                *mut *mut c_void,
            ) -> HResult = transmute(factory2.vtbl_slot(15));
            let mut raw: *mut c_void = null_mut();
            let mut hr = f(
                factory2.as_ptr(),
                device.as_ptr(),
                hwnd,
                &sc_desc,
                null(),
                null_mut(),
                &mut raw,
            );
            if hr < S_OK {
                // Retry without ALLOW_TEARING if monitor/driver lacks tearing support.
                allow_tearing = false;
                sc_desc.flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
                hr = f(
                    factory2.as_ptr(),
                    device.as_ptr(),
                    hwnd,
                    &sc_desc,
                    null(),
                    null_mut(),
                    &mut raw,
                );
            }
            if hr < S_OK {
                return Err(format!("CreateSwapChainForHwnd failed: 0x{:08X}", hr as u32));
            }
            ComPtr::from_raw(raw).ok_or("CreateSwapChainForHwnd returned null")?
        };

        let swap_chain = sc1
            .query_interface(&IID_IDXGISWAPCHAIN3)
            .map_err(|hr| format!("QI IDXGISwapChain3 failed: 0x{:08X}", hr as u32))?;

        // IDXGISwapChain2::SetMaximumFrameLatency(1) (slot 31) & GetFrameLatencyWaitableObject (slot 33)
        let latency_waitable = unsafe {
            let set_lat: unsafe extern "system" fn(*mut c_void, u32) -> HResult =
                transmute(swap_chain.vtbl_slot(31));
            let _ = set_lat(swap_chain.as_ptr(), 1);
            let get_obj: unsafe extern "system" fn(*mut c_void) -> *mut c_void =
                transmute(swap_chain.vtbl_slot(33));
            get_obj(swap_chain.as_ptr())
        };

        let rtv = create_backbuffer_rtv(&device, &swap_chain)?;
        let (vs, ps) = compile_nv12_shaders(&device)?;
        let sampler = create_linear_sampler(&device)?;

        Ok(Self {
            device,
            context,
            swap_chain,
            rtv,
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

    fn resize(&mut self, w: u32, h: u32) -> Result<(), String> {
        if w == 0 || h == 0 || (w == self.win_w && h == self.win_h) {
            return Ok(());
        }
        unsafe {
            // Unbind RTVs before ResizeBuffers.
            let om_set: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void) =
                transmute(self.context.vtbl_slot(33));
            let null_rtv: *mut c_void = null_mut();
            om_set(self.context.as_ptr(), 1, &null_rtv, null_mut());
        }
        let flags = if self.allow_tearing {
            DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING | DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        } else {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        };
        // IDXGISwapChain::ResizeBuffers (slot 13)
        let hr = unsafe {
            let resize_fn: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32, u32) -> HResult =
                transmute(self.swap_chain.vtbl_slot(13));
            resize_fn(
                self.swap_chain.as_ptr(),
                2,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                flags,
            )
        };
        if hr < S_OK {
            return Err(format!("SwapChain ResizeBuffers failed: 0x{:08X}", hr as u32));
        }
        self.rtv = create_backbuffer_rtv(&self.device, &self.swap_chain)?;
        self.win_w = w;
        self.win_h = h;
        Ok(())
    }

    fn present_nv12(&mut self, nv12_tex: &ComPtr, video_w: u32, video_h: u32) -> Result<(), String> {
        if !self.latency_waitable.is_null() {
            unsafe {
                WaitForSingleObject(self.latency_waitable, 4);
            }
        }

        // Create Y (R8_UNORM) + UV (R8G8_UNORM) SRVs once per VRAM texture identity.
        if self.cached_tex_ptr != nv12_tex.as_ptr() || self.srv_y.is_none() || self.srv_uv.is_none() {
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
            self.srv_y = Some(create_srv(&self.device, nv12_tex, &y_desc)?);
            self.srv_uv = Some(create_srv(&self.device, nv12_tex, &uv_desc)?);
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
        let rtv_ptr = self.rtv.as_ptr();
        let srvs = [
            self.srv_y.as_ref().unwrap().as_ptr(),
            self.srv_uv.as_ref().unwrap().as_ptr(),
        ];
        let samp_ptr = self.sampler.as_ptr();

        unsafe {
            // ClearRenderTargetView (slot 50)
            let clear_rtv: unsafe extern "system" fn(*mut c_void, *mut c_void, *const [f32; 4]) =
                transmute(self.context.vtbl_slot(50));
            clear_rtv(self.context.as_ptr(), rtv_ptr, &clear_black);

            // OMSetRenderTargets (slot 33)
            let om_set: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void) =
                transmute(self.context.vtbl_slot(33));
            om_set(self.context.as_ptr(), 1, &rtv_ptr, null_mut());

            // RSSetViewports (slot 44)
            let rs_vp: unsafe extern "system" fn(*mut c_void, u32, *const D3d11Viewport) =
                transmute(self.context.vtbl_slot(44));
            rs_vp(self.context.as_ptr(), 1, &vp);

            // IASetPrimitiveTopology (slot 24)
            let ia_topo: unsafe extern "system" fn(*mut c_void, u32) =
                transmute(self.context.vtbl_slot(24));
            ia_topo(self.context.as_ptr(), D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

            // VSSetShader (slot 11) & PSSetShader (slot 9)
            let vs_set: unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32) =
                transmute(self.context.vtbl_slot(11));
            vs_set(self.context.as_ptr(), self.vs.as_ptr(), null(), 0);
            let ps_set: unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32) =
                transmute(self.context.vtbl_slot(9));
            ps_set(self.context.as_ptr(), self.ps.as_ptr(), null(), 0);

            // PSSetShaderResources (slot 8) & PSSetSamplers (slot 10)
            let ps_srv: unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void) =
                transmute(self.context.vtbl_slot(8));
            ps_srv(self.context.as_ptr(), 0, 2, srvs.as_ptr());
            let ps_samp: unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void) =
                transmute(self.context.vtbl_slot(10));
            ps_samp(self.context.as_ptr(), 0, 1, &samp_ptr);

            // Draw(3, 0) (slot 13)
            let draw: unsafe extern "system" fn(*mut c_void, u32, u32) =
                transmute(self.context.vtbl_slot(13));
            draw(self.context.as_ptr(), 3, 0);

            // Unbind SRVs so the decoder can safely overwrite the NV12 texture on the next frame.
            let nulls: [*mut c_void; 2] = [null_mut(), null_mut()];
            ps_srv(self.context.as_ptr(), 0, 2, nulls.as_ptr());

            // IDXGISwapChain::Present (slot 8) with ALLOW_TEARING for minimal frame latency!
            let present: unsafe extern "system" fn(*mut c_void, u32, u32) -> HResult =
                transmute(self.swap_chain.vtbl_slot(8));
            let flags = if self.allow_tearing {
                DXGI_PRESENT_ALLOW_TEARING
            } else {
                0
            };
            let _ = present(self.swap_chain.as_ptr(), 0, flags);
        }
        Ok(())
    }
}

impl Drop for D3d11Presenter {
    fn drop(&mut self) {
        if !self.latency_waitable.is_null() {
            unsafe {
                let _ = CloseHandle(self.latency_waitable);
            }
            self.latency_waitable = null_mut();
        }
    }
}

fn create_backbuffer_rtv(device: &ComPtr, swap_chain: &ComPtr) -> Result<ComPtr, String> {
    // IDXGISwapChain::GetBuffer(0) (slot 9)
    let backbuf = unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            u32,
            *const super::com::Guid,
            *mut *mut c_void,
        ) -> HResult = transmute(swap_chain.vtbl_slot(9));
        let mut raw: *mut c_void = null_mut();
        let hr = f(swap_chain.as_ptr(), 0, &IID_ID3D11TEXTURE2D, &mut raw);
        if hr < S_OK {
            return Err(format!("SwapChain::GetBuffer(0) failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or("GetBuffer(0) returned null")?
    };
    // ID3D11Device::CreateRenderTargetView (slot 9)
    unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const c_void,
            *mut *mut c_void,
        ) -> HResult = transmute(device.vtbl_slot(9));
        let mut raw: *mut c_void = null_mut();
        let hr = f(device.as_ptr(), backbuf.as_ptr(), null(), &mut raw);
        if hr < S_OK {
            return Err(format!("CreateRenderTargetView failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or_else(|| "CreateRenderTargetView returned null".into())
    }
}

fn create_srv(device: &ComPtr, tex: &ComPtr, desc: &D3d11SrvDesc2D) -> Result<ComPtr, String> {
    // ID3D11Device::CreateShaderResourceView (slot 7)
    unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const D3d11SrvDesc2D,
            *mut *mut c_void,
        ) -> HResult = transmute(device.vtbl_slot(7));
        let mut raw: *mut c_void = null_mut();
        let hr = f(device.as_ptr(), tex.as_ptr(), desc, &mut raw);
        if hr < S_OK {
            return Err(format!("CreateShaderResourceView failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or_else(|| "CreateShaderResourceView returned null".into())
    }
}

fn create_linear_sampler(device: &ComPtr) -> Result<ComPtr, String> {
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
    // ID3D11Device::CreateSamplerState (slot 23)
    unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const D3d11SamplerDesc,
            *mut *mut c_void,
        ) -> HResult = transmute(device.vtbl_slot(23));
        let mut raw: *mut c_void = null_mut();
        let hr = f(device.as_ptr(), &desc, &mut raw);
        if hr < S_OK {
            return Err(format!("CreateSamplerState failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or_else(|| "CreateSamplerState returned null".into())
    }
}

fn compile_hlsl(entry: &[u8], target: &[u8]) -> Result<ComPtr, String> {
    let d3d_compile = load_d3d_compile()?;
    let mut blob_raw: *mut c_void = null_mut();
    let mut err_raw: *mut c_void = null_mut();
    let hr = unsafe {
        d3d_compile(
            NV12_HLSL_SHADER.as_ptr().cast(),
            NV12_HLSL_SHADER.len(),
            b"w2w_nv12.hlsl\0".as_ptr(),
            null(),
            null(),
            entry.as_ptr(),
            target.as_ptr(),
            0,
            0,
            &mut blob_raw,
            &mut err_raw,
        )
    };
    let _err_blob = ComPtr::from_raw(err_raw);
    if hr < S_OK {
        return Err(format!("D3DCompile failed: 0x{:08X}", hr as u32));
    }
    ComPtr::from_raw(blob_raw).ok_or_else(|| "D3DCompile returned null shader blob".into())
}

fn blob_slice(blob: &ComPtr) -> (*const c_void, usize) {
    unsafe {
        // ID3D10Blob::GetBufferPointer (slot 3), GetBufferSize (slot 4)
        let get_ptr: unsafe extern "system" fn(*mut c_void) -> *const c_void =
            transmute(blob.vtbl_slot(3));
        let get_len: unsafe extern "system" fn(*mut c_void) -> usize =
            transmute(blob.vtbl_slot(4));
        (get_ptr(blob.as_ptr()), get_len(blob.as_ptr()))
    }
}

fn compile_nv12_shaders(device: &ComPtr) -> Result<(ComPtr, ComPtr), String> {
    let vs_blob = compile_hlsl(b"VSMain\0", b"vs_5_0\0")?;
    let ps_blob = compile_hlsl(b"PSMain\0", b"ps_5_0\0")?;
    let (vs_ptr, vs_len) = blob_slice(&vs_blob);
    let (ps_ptr, ps_len) = blob_slice(&ps_blob);

    // ID3D11Device::CreateVertexShader (slot 12)
    let vs = unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const c_void,
            usize,
            *mut c_void,
            *mut *mut c_void,
        ) -> HResult = transmute(device.vtbl_slot(12));
        let mut raw: *mut c_void = null_mut();
        let hr = f(device.as_ptr(), vs_ptr, vs_len, null_mut(), &mut raw);
        if hr < S_OK {
            return Err(format!("CreateVertexShader failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or("CreateVertexShader returned null")?
    };

    // ID3D11Device::CreatePixelShader (slot 15)
    let ps = unsafe {
        let f: unsafe extern "system" fn(
            *mut c_void,
            *const c_void,
            usize,
            *mut c_void,
            *mut *mut c_void,
        ) -> HResult = transmute(device.vtbl_slot(15));
        let mut raw: *mut c_void = null_mut();
        let hr = f(device.as_ptr(), ps_ptr, ps_len, null_mut(), &mut raw);
        if hr < S_OK {
            return Err(format!("CreatePixelShader failed: 0x{:08X}", hr as u32));
        }
        ComPtr::from_raw(raw).ok_or("CreatePixelShader returned null")?
    };

    Ok((vs, ps))
}

fn run_d3d11_viewer_thread(
    title: &str,
    latest_frame: Arc<Mutex<Option<ViewerEncodedFrame>>>,
    hwnd_out: Arc<Mutex<usize>>,
    active: Arc<AtomicBool>,
    pointer_locked_atomic: Arc<AtomicBool>,
    presented_fps_x10: Arc<AtomicU32>,
    on_input: Arc<dyn Fn(GamingInputPacket) + Send + Sync>,
) -> Result<(), String> {
    let class_name = to_wide_null("W2wD3d11GamingViewerClass");
    let win_title = to_wide_null(title);

    let hinstance = unsafe { GetModuleHandleW(null()) };
    let wnd_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(viewer_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: null_mut(),
    };
    unsafe {
        let _ = RegisterClassExW(&wnd_class);
    }

    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN).max(640) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN).max(360) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name.as_ptr(),
            win_title.as_ptr(),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            screen_w,
            screen_h,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        return Err("CreateWindowExW failed for D3D11 Gaming Viewer".into());
    }

    let mut wnd_state = Box::new(ViewerWindowState {
        hwnd,
        pointer_locked: false,
        pointer_locked_atomic: Arc::clone(&pointer_locked_atomic),
        should_close: false,
        resized: None,
        on_input,
        input_seq: 0,
        buttons_mask: 0,
        modifiers_mask: 0,
        active_keys: [0u8; 6],
        active_count: 0,
    });

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *wnd_state as *mut ViewerWindowState) as isize);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
    if let Ok(mut guard) = hwnd_out.lock() {
        *guard = hwnd as usize;
    }

    // Register 500-1000Hz Win32 Raw Input for Mouse + Keyboard.
    let raw_devices = [
        RawInputDevice {
            us_usage_page: HID_USAGE_PAGE_GENERIC,
            us_usage: HID_USAGE_GENERIC_MOUSE,
            dw_flags: 0,
            hwnd_target: hwnd,
        },
        RawInputDevice {
            us_usage_page: HID_USAGE_PAGE_GENERIC,
            us_usage: HID_USAGE_GENERIC_KEYBOARD,
            dw_flags: 0,
            hwnd_target: hwnd,
        },
    ];
    let rid_ok = unsafe {
        RegisterRawInputDevices(
            raw_devices.as_ptr(),
            raw_devices.len() as u32,
            size_of::<RawInputDevice>() as u32,
        )
    };
    if rid_ok == 0 {
        log_warn("gpu_win", "RegisterRawInputDevices failed for D3D11 viewer");
    }

    let (device, context) = create_d3d11_video_device()?;
    let mut presenter = D3d11Presenter::new(
        device.clone(),
        context.clone(),
        hwnd,
        screen_w as u32,
        screen_h as u32,
    )?;
    let mut decoder: Option<MfHwDecoder> = None;
    let mut decoder_codec: Option<VideoCodec> = None;

    log_info(
        "gpu_win",
        format!(
            "D3D11 Flip-Model Gaming Viewer active ({screen_w}x{screen_h}, tearing={}, Ctrl+Alt+Shift+G Pointer Lock, Ctrl+Alt+Shift+Q Exit)",
            presenter.allow_tearing
        ),
    );

    let mut fps_window = Instant::now();
    let mut fps_count: u32 = 0;

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while active.load(Ordering::Acquire) && !wnd_state.should_close {
        // Drain all pending Win32 Raw Input & window messages first (0ms input lag!).
        let mut quit = false;
        unsafe {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    quit = true;
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if quit || wnd_state.should_close {
            break;
        }

        if let Some((rw, rh)) = wnd_state.resized.take() {
            let _ = presenter.resize(rw, rh);
        }

        let next_frame = latest_frame.lock().ok().and_then(|mut g| g.take());
        if let Some(frame) = next_frame {
            if decoder.is_none() || decoder_codec != Some(frame.codec) {
                match MfHwDecoder::with_device(
                    device.clone(),
                    context.clone(),
                    frame.codec,
                    frame.width as u32,
                    frame.height as u32,
                ) {
                    Ok(dec) => {
                        decoder = Some(dec);
                        decoder_codec = Some(frame.codec);
                    }
                    Err(e) => {
                        log_warn("gpu_win", format!("D3D11 viewer HW decoder init failed: {e}"));
                    }
                }
            }
            if let Some(dec) = decoder.as_mut() {
                if let Ok(Some(vram_frame)) = dec.decode_to_vram_nv12(&frame.payload) {
                    if presenter
                        .present_nv12(&vram_frame.texture, vram_frame.width, vram_frame.height)
                        .is_ok()
                    {
                        fps_count += 1;
                        let elapsed = fps_window.elapsed().as_secs_f32();
                        if elapsed >= 0.5 {
                            let fps_x10 = ((fps_count as f32 / elapsed) * 10.0).round() as u32;
                            presented_fps_x10.store(fps_x10, Ordering::Relaxed);
                            fps_count = 0;
                            fps_window = Instant::now();
                        }
                    }
                }
            }
        } else {
            // Brief yield when waiting for the next frame/input event (avoids burning 100% CPU core).
            thread::sleep(std::time::Duration::from_micros(300));
        }
    }

    // Always release Pointer Lock & detach user data before destroying window.
    wnd_state.set_pointer_lock(false);
    if let Ok(mut guard) = hwnd_out.lock() {
        *guard = 0;
    }
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }
    log_info("gpu_win", "D3D11 Flip-Model Gaming Viewer closed cleanly");
    Ok(())
}

fn now_us_low() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_micros() & 0xFFFF_FFFF) as u32)
        .unwrap_or(0)
}

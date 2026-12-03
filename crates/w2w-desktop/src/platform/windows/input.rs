//! Win32 `SendInput` mouse & keyboard injector with zero-allocation 6-KRO Gaming Mode fast path.

use std::mem::size_of;
use std::time::{Duration, Instant};

use w2w_proto::{
    hid_usage_to_win_scancode, AndroidNavButton, GamingInputPacket, KeyState6Kro, PointerAction,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, VK_CONTROL, VK_ESCAPE,
    VK_LEFT, VK_LWIN, VK_MENU, VK_SHIFT, VK_TAB,
};

use super::{primary_screen_size, virtual_screen_rect};
use crate::platform::{InputInjector, PlatformError, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};

/// Map primary-monitor normalized coords (`0.0..=1.0`) into Win32 `MOUSEEVENTF_VIRTUALDESK`
/// absolute space (`0..=65535`).
pub(crate) fn norm_to_virtual_abs(x_norm: f32, y_norm: f32) -> (i32, i32) {
    let (pw, ph) = primary_screen_size();
    let (vx, vy, vw, vh) = virtual_screen_rect();
    norm_to_virtual_abs_with_metrics(x_norm, y_norm, (pw, ph), (vx, vy, vw, vh))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn norm_to_virtual_abs_with_metrics(
    x_norm: f32,
    y_norm: f32,
    primary_size: (i32, i32),
    virtual_rect: (i32, i32, i32, i32),
) -> (i32, i32) {
    let x = x_norm.clamp(0.0, 1.0);
    let y = y_norm.clamp(0.0, 1.0);
    let (pw, ph) = primary_size;
    let (vx, vy, vw, vh) = virtual_rect;
    let abs_x = if vw > 1 {
        let px = (x * (pw.max(1) - 1) as f32) - vx as f32;
        ((px / (vw - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
    } else {
        (x * 65535.0).round() as i32
    };
    let abs_y = if vh > 1 {
        let py = (y * (ph.max(1) - 1) as f32) - vy as f32;
        ((py / (vh - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as i32
    } else {
        (y * 65535.0).round() as i32
    };
    (abs_x, abs_y)
}

/// Maximum coalescing window (`1000 µs` = 1 ms) for 1000Hz–8000Hz raw relative mouse reports.
pub const MOUSE_REL_COALESCE_WINDOW: Duration = Duration::from_micros(1_000);

/// Absolute per-axis delta threshold above which a relative mouse report bypasses coalescing
/// and flushes immediately (`|dx| > 500 || |dy| > 500`).
pub const MOUSE_REL_FLICK_BARRIER: i32 = 500;

/// Zero-allocation 1000Hz+ raw mouse coalescer with immediate flush barriers on button edges,
/// scroll wheel events, keyboard (`KeyScan`) events, or large flick deltas (`|dx| > 500 || |dy| > 500`).
#[derive(Debug, Clone)]
pub struct MouseRelCoalescer {
    pending: Option<PendingMouseRel>,
    window: Duration,
}

#[derive(Debug, Clone, Copy)]
struct PendingMouseRel {
    first_at: Instant,
    input_seq: u32,
    ts_us_low: u32,
    dx: i32,
    dy: i32,
    buttons_mask: u8,
}

impl Default for MouseRelCoalescer {
    fn default() -> Self {
        Self::new()
    }
}

impl MouseRelCoalescer {
    /// Create a coalescer with the canonical `1000 µs` window.
    pub const fn new() -> Self {
        Self {
            pending: None,
            window: MOUSE_REL_COALESCE_WINDOW,
        }
    }

    /// True if there is an unflushed pure-relative mouse delta buffered.
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Immediately flush and return any pending relative mouse delta (used as a zero-latency
    /// ordering barrier before `KeyScan`, focus loss, or pointer-lock release).
    pub fn flush_now(&mut self) -> Option<GamingInputPacket> {
        let p = self.pending.take()?;
        if p.dx == 0 && p.dy == 0 {
            return None;
        }
        Some(GamingInputPacket::MouseRel {
            input_seq: p.input_seq,
            ts_us_low: p.ts_us_low,
            dx: p.dx,
            dy: p.dy,
            buttons_mask: p.buttons_mask,
            changed_mask: 0,
            wheel_v: 0,
            wheel_h: 0,
        })
    }

    /// Flush pending relative motion if the `1000 µs` coalescing window has elapsed by `now`.
    pub fn poll_flush(&mut self, now: Instant) -> Option<GamingInputPacket> {
        let due = self
            .pending
            .is_some_and(|p| now.saturating_duration_since(p.first_at) >= self.window);
        if due {
            self.flush_now()
        } else {
            None
        }
    }

    /// Ingest one `GamingInputPacket` (typically `MouseRel` or `KeyScan`) at timestamp `now`.
    ///
    /// Returns `[first, second]` zero-alloc packets ready to transmit immediately:
    /// - Pure relative moves (`changed_mask == 0 && wheel_v == 0 && wheel_h == 0 && |dx| <= 500 && |dy| <= 500`)
    ///   accumulate inside the `1000 µs` window and emit once the window expires.
    /// - Any button change, scroll wheel, flick (`|dx| > 500 || |dy| > 500`), or non-`MouseRel`
    ///   packet (`KeyScan`, `MouseAbs`, `GamepadState`) acts as a **zero-latency flush barrier**,
    ///   immediately emitting any pending relative motion and the barrier event!
    pub fn push(&mut self, pkt: GamingInputPacket, now: Instant) -> [Option<GamingInputPacket>; 2] {
        match pkt {
            GamingInputPacket::MouseRel {
                input_seq,
                ts_us_low,
                dx,
                dy,
                buttons_mask,
                changed_mask,
                wheel_v,
                wheel_h,
            } => {
                let is_barrier = changed_mask != 0
                    || wheel_v != 0
                    || wheel_h != 0
                    || dx.abs() > MOUSE_REL_FLICK_BARRIER
                    || dy.abs() > MOUSE_REL_FLICK_BARRIER;

                if is_barrier {
                    // Merge any buffered pure-relative delta directly into this barrier MouseRel
                    // packet if total stays within i32 bounds, preserving exact causality with 1 packet!
                    if let Some(p) = self.pending.take() {
                        let merged = GamingInputPacket::MouseRel {
                            input_seq,
                            ts_us_low,
                            dx: p.dx.saturating_add(dx),
                            dy: p.dy.saturating_add(dy),
                            buttons_mask,
                            changed_mask,
                            wheel_v,
                            wheel_h,
                        };
                        return [Some(merged), None];
                    }
                    return [Some(pkt), None];
                }

                // Pure relative move
                if dx == 0 && dy == 0 {
                    return [self.poll_flush(now), None];
                }

                if let Some(p) = self.pending.as_mut() {
                    let combined_dx = p.dx.saturating_add(dx);
                    let combined_dy = p.dy.saturating_add(dy);
                    let elapsed_due = now.saturating_duration_since(p.first_at) >= self.window;
                    let flick_due = combined_dx.abs() > MOUSE_REL_FLICK_BARRIER
                        || combined_dy.abs() > MOUSE_REL_FLICK_BARRIER;
                    p.dx = combined_dx;
                    p.dy = combined_dy;
                    p.input_seq = input_seq;
                    p.ts_us_low = ts_us_low;
                    p.buttons_mask = buttons_mask;
                    if elapsed_due || flick_due {
                        return [self.flush_now(), None];
                    }
                    [None, None]
                } else {
                    self.pending = Some(PendingMouseRel {
                        first_at: now,
                        input_seq,
                        ts_us_low,
                        dx,
                        dy,
                        buttons_mask,
                    });
                    [None, None]
                }
            }
            other => {
                // KeyScan / MouseAbs / GamepadState: flush pending relative delta first!
                if let Some(flushed) = self.flush_now() {
                    [Some(flushed), Some(other)]
                } else {
                    [Some(other), None]
                }
            }
        }
    }
}

/// Win32 `SendInput`-based mouse and keyboard injector with zero-allocation Gaming Mode fast path.
pub struct WinInputInjector {
    key_state: KeyState6Kro,
    held_modifiers: u8,
}

impl WinInputInjector {
    pub fn new() -> Self {
        Self {
            key_state: KeyState6Kro::new(),
            held_modifiers: 0,
        }
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), PlatformError> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: `inputs` is a valid contiguous slice of Win32 `INPUT` records.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        };
        if sent == 0 {
            return Err(PlatformError::InputFailed(
                "SendInput returned 0 (possibly blocked by UIPI/elevated window)".into(),
            ));
        }
        Ok(())
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_input(vk: u16, pressed: bool) -> INPUT {
        let flags = if pressed { 0 } else { KEYEVENTF_KEYUP };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn scancode_input(scancode: u16, extended: bool, pressed: bool) -> INPUT {
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !pressed {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: scancode,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Build a zero-allocation stack batch of Win32 `INPUT` records for a binary Gaming Mode packet.
    /// Returns the number of populated entries in `out[..len]`.
    pub(crate) fn build_gaming_input_batch(
        &mut self,
        pkt: &GamingInputPacket,
        out: &mut [INPUT; 16],
    ) -> usize {
        let mut len = 0usize;
        let mut push = |inp: INPUT| {
            if len < out.len() {
                out[len] = inp;
                len += 1;
            }
        };

        match *pkt {
            GamingInputPacket::MouseRel {
                dx,
                dy,
                buttons_mask,
                changed_mask,
                wheel_v,
                wheel_h,
                ..
            } => {
                // Relative raw delta (NO MOUSEEVENTF_ABSOLUTE -> native 3D FPS camera look!)
                if dx != 0 || dy != 0 {
                    push(Self::mouse_input(dx, dy, 0, MOUSEEVENTF_MOVE));
                }
                if (changed_mask & (1 << 0)) != 0 {
                    let f = if (buttons_mask & (1 << 0)) != 0 {
                        MOUSEEVENTF_LEFTDOWN
                    } else {
                        MOUSEEVENTF_LEFTUP
                    };
                    push(Self::mouse_input(0, 0, 0, f));
                }
                if (changed_mask & (1 << 1)) != 0 {
                    let f = if (buttons_mask & (1 << 1)) != 0 {
                        MOUSEEVENTF_RIGHTDOWN
                    } else {
                        MOUSEEVENTF_RIGHTUP
                    };
                    push(Self::mouse_input(0, 0, 0, f));
                }
                if (changed_mask & (1 << 2)) != 0 {
                    let f = if (buttons_mask & (1 << 2)) != 0 {
                        MOUSEEVENTF_MIDDLEDOWN
                    } else {
                        MOUSEEVENTF_MIDDLEUP
                    };
                    push(Self::mouse_input(0, 0, 0, f));
                }
                if (changed_mask & (1 << 3)) != 0 {
                    let f = if (buttons_mask & (1 << 3)) != 0 {
                        MOUSEEVENTF_XDOWN
                    } else {
                        MOUSEEVENTF_XUP
                    };
                    push(Self::mouse_input(0, 0, 0x0001, f));
                }
                if (changed_mask & (1 << 4)) != 0 {
                    let f = if (buttons_mask & (1 << 4)) != 0 {
                        MOUSEEVENTF_XDOWN
                    } else {
                        MOUSEEVENTF_XUP
                    };
                    push(Self::mouse_input(0, 0, 0x0002, f));
                }
                if wheel_v != 0 {
                    push(Self::mouse_input(
                        0,
                        0,
                        wheel_v as i32 as u32,
                        MOUSEEVENTF_WHEEL,
                    ));
                }
                if wheel_h != 0 {
                    push(Self::mouse_input(
                        0,
                        0,
                        wheel_h as i32 as u32,
                        MOUSEEVENTF_HWHEEL,
                    ));
                }
            }
            GamingInputPacket::MouseAbs {
                x_u16,
                y_u16,
                action,
                button,
                wheel_v,
                ..
            } => {
                let (abs_x, abs_y) =
                    norm_to_virtual_abs(x_u16 as f32 / 65535.0, y_u16 as f32 / 65535.0);
                let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
                push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                match action {
                    1 => {
                        let f = match button {
                            1 => MOUSEEVENTF_RIGHTDOWN,
                            2 => MOUSEEVENTF_MIDDLEDOWN,
                            _ => MOUSEEVENTF_LEFTDOWN,
                        };
                        push(Self::mouse_input(abs_x, abs_y, 0, f));
                    }
                    2 => {
                        let f = match button {
                            1 => MOUSEEVENTF_RIGHTUP,
                            2 => MOUSEEVENTF_MIDDLEUP,
                            _ => MOUSEEVENTF_LEFTUP,
                        };
                        push(Self::mouse_input(abs_x, abs_y, 0, f));
                    }
                    3 if wheel_v != 0 => {
                        push(Self::mouse_input(
                            abs_x,
                            abs_y,
                            wheel_v as i32 as u32,
                            MOUSEEVENTF_WHEEL,
                        ));
                    }
                    _ => {}
                }
            }
            GamingInputPacket::KeyScan {
                hid_usage,
                pressed,
                modifiers,
                active_count,
                active_keys,
                ..
            } => {
                // Reconcile 6-KRO active non-modifier keys (self-heals dropped UDP key-up packets!).
                let delta = self.key_state.reconcile(active_count, &active_keys);
                let mut emitted_primary = false;
                for ch in delta.as_slice() {
                    if ch.hid_usage == hid_usage {
                        emitted_primary = true;
                    }
                    let (sc, ext) = hid_usage_to_win_scancode(ch.hid_usage);
                    if sc != 0 {
                        push(Self::scancode_input(sc, ext, ch.pressed));
                    }
                }
                // Handle modifier keys (HID 0xE0..=0xE7) or primary key if not in 6-KRO delta.
                if !emitted_primary && hid_usage != 0 {
                    let (sc, ext) = hid_usage_to_win_scancode(hid_usage);
                    if sc != 0 {
                        push(Self::scancode_input(sc, ext, pressed));
                    }
                }
                // Reconcile modifier bitmask changes if a modifier key-up packet was lost.
                let mod_diff = self.held_modifiers ^ modifiers;
                if mod_diff != 0 && !(0xE0..=0xE7).contains(&hid_usage) {
                    let pairs = [
                        (MOD_SHIFT, 0xE1u8),
                        (MOD_CTRL, 0xE0u8),
                        (MOD_ALT, 0xE2u8),
                        (MOD_META, 0xE3u8),
                    ];
                    for (bit, mod_hid) in pairs {
                        if (mod_diff & bit) != 0 {
                            let down = (modifiers & bit) != 0;
                            let (sc, ext) = hid_usage_to_win_scancode(mod_hid);
                            if sc != 0 {
                                push(Self::scancode_input(sc, ext, down));
                            }
                        }
                    }
                }
                self.held_modifiers = modifiers;
            }
            GamingInputPacket::GamepadState { .. } => {}
        }

        len
    }
}

impl Default for WinInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl InputInjector for WinInputInjector {
    fn inject_pointer(
        &mut self,
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        button: u8,
        delta_y: f32,
    ) -> Result<(), PlatformError> {
        let (abs_x, abs_y) = norm_to_virtual_abs(x_norm, y_norm);
        let move_flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

        let mut batch = Vec::with_capacity(2);
        match action {
            PointerAction::Move => {
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
            }
            PointerAction::Down => {
                let btn_flag = match button {
                    1 => MOUSEEVENTF_RIGHTDOWN,
                    2 => MOUSEEVENTF_MIDDLEDOWN,
                    _ => MOUSEEVENTF_LEFTDOWN,
                };
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, 0, btn_flag));
            }
            PointerAction::Up => {
                let btn_flag = match button {
                    1 => MOUSEEVENTF_RIGHTUP,
                    2 => MOUSEEVENTF_MIDDLEUP,
                    _ => MOUSEEVENTF_LEFTUP,
                };
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, 0, btn_flag));
            }
            PointerAction::Scroll => {
                let wheel = (delta_y * 120.0).round() as i32 as u32;
                batch.push(Self::mouse_input(abs_x, abs_y, 0, move_flags));
                batch.push(Self::mouse_input(abs_x, abs_y, wheel, MOUSEEVENTF_WHEEL));
            }
        }
        Self::send_inputs(&batch)
    }

    fn inject_key(
        &mut self,
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    ) -> Result<(), PlatformError> {
        let Some(vk) = u16::try_from(key_code).ok().filter(|&v| v > 0 && v < 255) else {
            return Ok(());
        };
        let mut batch = Vec::with_capacity(6);
        if pressed {
            if (modifiers & MOD_CTRL) != 0 && vk != VK_CONTROL {
                batch.push(Self::key_input(VK_CONTROL, true));
            }
            if (modifiers & MOD_ALT) != 0 && vk != VK_MENU {
                batch.push(Self::key_input(VK_MENU, true));
            }
            if (modifiers & MOD_SHIFT) != 0 && vk != VK_SHIFT {
                batch.push(Self::key_input(VK_SHIFT, true));
            }
            if (modifiers & MOD_META) != 0 && vk != VK_LWIN {
                batch.push(Self::key_input(VK_LWIN, true));
            }
            batch.push(Self::key_input(vk, true));
        } else {
            batch.push(Self::key_input(vk, false));
            if (modifiers & MOD_META) != 0 && vk != VK_LWIN {
                batch.push(Self::key_input(VK_LWIN, false));
            }
            if (modifiers & MOD_SHIFT) != 0 && vk != VK_SHIFT {
                batch.push(Self::key_input(VK_SHIFT, false));
            }
            if (modifiers & MOD_ALT) != 0 && vk != VK_MENU {
                batch.push(Self::key_input(VK_MENU, false));
            }
            if (modifiers & MOD_CTRL) != 0 && vk != VK_CONTROL {
                batch.push(Self::key_input(VK_CONTROL, false));
            }
        }
        Self::send_inputs(&batch)
    }

    fn inject_android_nav(&mut self, action: AndroidNavButton) -> Result<(), PlatformError> {
        let batch = match action {
            AndroidNavButton::Back => vec![
                Self::key_input(VK_MENU, true),
                Self::key_input(VK_LEFT, true),
                Self::key_input(VK_LEFT, false),
                Self::key_input(VK_MENU, false),
            ],
            AndroidNavButton::Home => vec![
                Self::key_input(VK_LWIN, true),
                Self::key_input(VK_LWIN, false),
            ],
            AndroidNavButton::Recents => vec![
                Self::key_input(VK_MENU, true),
                Self::key_input(VK_TAB, true),
                Self::key_input(VK_TAB, false),
                Self::key_input(VK_MENU, false),
            ],
            AndroidNavButton::Notifications => vec![
                Self::key_input(VK_LWIN, true),
                Self::key_input(b'N' as u16, true),
                Self::key_input(b'N' as u16, false),
                Self::key_input(VK_LWIN, false),
            ],
            AndroidNavButton::PowerDialog => vec![
                Self::key_input(VK_ESCAPE, true),
                Self::key_input(VK_ESCAPE, false),
            ],
        };
        Self::send_inputs(&batch)
    }

    fn inject_gaming_input(&mut self, pkt: &GamingInputPacket) -> Result<(), PlatformError> {
        // SAFETY: `INPUT` is a plain Win32 C union struct; all populated slots are written before reading.
        let mut stack_buf: [INPUT; 16] = unsafe { std::mem::zeroed() };
        let count = self.build_gaming_input_batch(pkt, &mut stack_buf);
        if count == 0 {
            return Ok(());
        }
        Self::send_inputs(&stack_buf[..count])
    }

    fn backend_name(&self) -> &'static str {
        "win32-sendinput"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_gaming_input_zero_alloc_batch_mouse_rel_and_6kro_keyscan() {
        let mut inj = WinInputInjector::new();
        // SAFETY: `INPUT` is a plain Win32 C struct valid when zeroed.
        let mut buf: [INPUT; 16] = unsafe { std::mem::zeroed() };

        // 1. Relative mouse move + Left button down + wheel
        let pkt = GamingInputPacket::MouseRel {
            input_seq: 1,
            ts_us_low: 100,
            dx: -15,
            dy: 22,
            buttons_mask: 0x01,
            changed_mask: 0x01,
            wheel_v: 120,
            wheel_h: 0,
        };
        let n = inj.build_gaming_input_batch(&pkt, &mut buf);
        assert_eq!(n, 3);
        // SAFETY: Slots 0..3 were populated as `INPUT_MOUSE` by `build_gaming_input_batch`.
        unsafe {
            assert_eq!(buf[0].r#type, INPUT_MOUSE);
            assert_eq!(buf[0].Anonymous.mi.dx, -15);
            assert_eq!(buf[0].Anonymous.mi.dy, 22);
            assert_eq!(buf[0].Anonymous.mi.dwFlags, MOUSEEVENTF_MOVE);
            assert_eq!(buf[1].Anonymous.mi.dwFlags, MOUSEEVENTF_LEFTDOWN);
            assert_eq!(buf[2].Anonymous.mi.dwFlags, MOUSEEVENTF_WHEEL);
            assert_eq!(buf[2].Anonymous.mi.mouseData as i32, 120);
        }

        // 2. KeyScan press W (HID 0x1A -> scancode 0x11) + Space (HID 0x2C -> scancode 0x39)
        let k_down = GamingInputPacket::KeyScan {
            input_seq: 2,
            ts_us_low: 200,
            hid_usage: 0x1A,
            pressed: true,
            modifiers: 0,
            active_count: 2,
            active_keys: [0x1A, 0x2C, 0, 0, 0, 0],
        };
        let kn = inj.build_gaming_input_batch(&k_down, &mut buf);
        assert_eq!(kn, 2);
        // SAFETY: Slots 0..2 were populated as `INPUT_KEYBOARD`.
        unsafe {
            assert_eq!(buf[0].r#type, INPUT_KEYBOARD);
            assert_eq!(buf[0].Anonymous.ki.wScan, 0x11);
            assert_eq!(buf[0].Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE);
            assert_eq!(buf[1].Anonymous.ki.wScan, 0x39);
            assert_eq!(buf[1].Anonymous.ki.dwFlags, KEYEVENTF_SCANCODE);
        }

        // 3. Simulate lost Space-up packet: next snapshot only has W active -> Space auto-released!
        let k_heal = GamingInputPacket::KeyScan {
            input_seq: 3,
            ts_us_low: 300,
            hid_usage: 0x1A,
            pressed: true,
            modifiers: 0,
            active_count: 1,
            active_keys: [0x1A, 0, 0, 0, 0, 0],
        };
        let hn = inj.build_gaming_input_batch(&k_heal, &mut buf);
        assert!(hn >= 1);
        // SAFETY: Slot 0 was populated as `INPUT_KEYBOARD`.
        unsafe {
            assert_eq!(buf[0].Anonymous.ki.wScan, 0x39);
            assert_eq!(
                buf[0].Anonymous.ki.dwFlags,
                KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP
            );
        }

        // 4. Extended key (RightArrow HID 0x4F -> scancode 0x4D, extended=true)
        let k_ext = GamingInputPacket::KeyScan {
            input_seq: 4,
            ts_us_low: 400,
            hid_usage: 0x4F,
            pressed: true,
            modifiers: 0,
            active_count: 1,
            active_keys: [0x4F, 0, 0, 0, 0, 0],
        };
        let en = inj.build_gaming_input_batch(&k_ext, &mut buf);
        assert_eq!(en, 2); // W up + RightArrow down
                           // SAFETY: Slot 1 was populated as `INPUT_KEYBOARD`.
        unsafe {
            assert_eq!(buf[1].Anonymous.ki.wScan, 0x4D);
            assert_eq!(
                buf[1].Anonymous.ki.dwFlags,
                KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY
            );
        }
    }

    #[test]
    fn norm_to_virtual_abs_aligns_primary_monitor_with_negative_left_secondary() {
        // Secondary 1920x1080 on the left (-1920..0), Primary 1920x1080 at (0..1920)
        // Virtual desktop: vx = -1920, vy = 0, vw = 3840, vh = 1080
        let primary = (1920, 1080);
        let virtual_desk = (-1920, 0, 3840, 1080);

        let (x0, y0) = norm_to_virtual_abs_with_metrics(0.0, 0.0, primary, virtual_desk);
        // Primary left edge sits at pixel 1920 out of 3839 -> ~32776
        assert!((x0 - 32776).abs() <= 20, "x0={x0}");
        assert_eq!(y0, 0);

        let (x1, y1) = norm_to_virtual_abs_with_metrics(1.0, 1.0, primary, virtual_desk);
        assert_eq!(x1, 65535);
        assert_eq!(y1, 65535);
    }

    #[test]
    fn mouse_rel_coalescer_batches_1000us_window_and_flushes_barriers_immediately() {
        let mut c = MouseRelCoalescer::new();
        let t0 = Instant::now();

        let mk_move = |seq: u32, dx: i32, dy: i32| GamingInputPacket::MouseRel {
            input_seq: seq,
            ts_us_low: seq * 250,
            dx,
            dy,
            buttons_mask: 0,
            changed_mask: 0,
            wheel_v: 0,
            wheel_h: 0,
        };

        // 1. Pure relative moves within < 1000us coalesce silently
        assert_eq!(c.push(mk_move(1, 5, -3), t0), [None, None]);
        assert!(c.has_pending());
        assert_eq!(
            c.push(mk_move(2, 7, 10), t0 + Duration::from_micros(300)),
            [None, None]
        );
        assert_eq!(c.poll_flush(t0 + Duration::from_micros(900)), None);

        // At >= 1000us, accumulated delta (12, 7) flushes cleanly
        let flushed = c
            .poll_flush(t0 + Duration::from_micros(1_000))
            .expect("must flush after 1000us window");
        assert!(!c.has_pending());
        assert_eq!(
            flushed,
            GamingInputPacket::MouseRel {
                input_seq: 2,
                ts_us_low: 500,
                dx: 12,
                dy: 7,
                buttons_mask: 0,
                changed_mask: 0,
                wheel_v: 0,
                wheel_h: 0,
            }
        );

        // 2. Button state change barrier flushes pending motion immediately with zero lag
        let t1 = t0 + Duration::from_millis(5);
        assert_eq!(c.push(mk_move(3, 4, -2), t1), [None, None]);
        let btn_pkt = GamingInputPacket::MouseRel {
            input_seq: 4,
            ts_us_low: 1_000,
            dx: 1,
            dy: 1,
            buttons_mask: 1,
            changed_mask: 1,
            wheel_v: 0,
            wheel_h: 0,
        };
        let out_btn = c.push(btn_pkt, t1 + Duration::from_micros(100));
        assert!(!c.has_pending());
        assert_eq!(
            out_btn,
            [
                Some(GamingInputPacket::MouseRel {
                    input_seq: 4,
                    ts_us_low: 1_000,
                    dx: 5,
                    dy: -1,
                    buttons_mask: 1,
                    changed_mask: 1,
                    wheel_v: 0,
                    wheel_h: 0,
                }),
                None
            ]
        );

        // 3. Wheel barrier flushes immediately
        let t2 = t1 + Duration::from_millis(5);
        assert_eq!(c.push(mk_move(5, 2, 3), t2), [None, None]);
        let wheel_pkt = GamingInputPacket::MouseRel {
            input_seq: 6,
            ts_us_low: 1_500,
            dx: 0,
            dy: 0,
            buttons_mask: 0,
            changed_mask: 0,
            wheel_v: 120,
            wheel_h: 0,
        };
        let out_wheel = c.push(wheel_pkt, t2 + Duration::from_micros(50));
        assert!(!c.has_pending());
        assert!(matches!(
            out_wheel,
            [
                Some(GamingInputPacket::MouseRel {
                    dx: 2,
                    dy: 3,
                    wheel_v: 120,
                    ..
                }),
                None
            ]
        ));

        // 4. KeyScan barrier flushes pending mouse move FIRST, then emits KeyScan
        let t3 = t2 + Duration::from_millis(5);
        assert_eq!(c.push(mk_move(7, -8, 6), t3), [None, None]);
        let key_pkt = GamingInputPacket::KeyScan {
            input_seq: 8,
            ts_us_low: 2_000,
            hid_usage: 0x1A,
            pressed: true,
            modifiers: 0,
            active_count: 1,
            active_keys: [0x1A, 0, 0, 0, 0, 0],
        };
        let out_key = c.push(key_pkt, t3 + Duration::from_micros(100));
        assert!(!c.has_pending());
        assert_eq!(out_key[0], Some(mk_move(7, -8, 6)));
        assert_eq!(out_key[1], Some(key_pkt));

        // 5. Large flick (|dx| > 500 or |dy| > 500) bypasses coalescing immediately
        let t4 = t3 + Duration::from_millis(5);
        let flick = mk_move(9, 501, 0);
        assert_eq!(c.push(flick, t4), [Some(flick), None]);
        assert!(!c.has_pending());
    }
}

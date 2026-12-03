//! Win32 `SendInput` mouse & keyboard injector with zero-allocation 6-KRO Gaming Mode fast path.

use std::mem::size_of;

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
}

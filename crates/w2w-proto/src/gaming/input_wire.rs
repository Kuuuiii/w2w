//! Fixed 24-byte big-endian binary Gaming Mode input packets (`"W2I"` envelope).

use crate::error::ProtoError;
use crate::gaming::{GAMEPAD_MAX_PAD_IDX, UDP_INPUT_PAYLOAD_LEN};

/// Opcode byte (`UdpEnvelopeHeader::packet_type`) when `magic == UDP_INPUT_MAGIC` (`"W2I"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GamingInputOpcode {
    MouseRel = 0x01,
    MouseAbs = 0x02,
    KeyScan = 0x03,
    GamepadState = 0x04,
}

impl GamingInputOpcode {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for GamingInputOpcode {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::MouseRel),
            0x02 => Ok(Self::MouseAbs),
            0x03 => Ok(Self::KeyScan),
            0x04 => Ok(Self::GamepadState),
            other => Err(ProtoError::InvalidField(format!(
                "unknown gaming input opcode: 0x{other:02x}"
            ))),
        }
    }
}

/// Fixed 24-byte big-endian binary Gaming Mode input packet (envelope magic `"W2I"`,
/// `packet_type = opcode.as_u8()`).
///
/// Common prefix for all variants:
/// - `[0..4]` `input_seq`: `u32` BE
/// - `[4..8]` `ts_us_low`: `u32` BE
///
/// Variant layouts (zero-padded to exact 24 bytes):
/// - `MouseRel` (`0x01`): `[8..12] dx:i32`, `[12..16] dy:i32`, `[16] buttons_mask:u8`,
///   `[17] changed_mask:u8`, `[18..20] wheel_v:i16`, `[20..22] wheel_h:i16`, `[22..24] 0`
/// - `MouseAbs` (`0x02`): `[8..10] x_u16:u16`, `[10..12] y_u16:u16`, `[12] action:u8`,
///   `[13] button:u8`, `[14..16] wheel_v:i16`, `[16..24] 0`
/// - `KeyScan` (`0x03`): `[8] hid_usage:u8`, `[9] pressed:u8 (0/1)`, `[10] modifiers:u8`,
///   `[11] active_count:u8 (0..=6)`, `[12..18] active_keys:[u8;6]`, `[18..24] 0`
/// - `GamepadState` (`0x04`): `[8..10] buttons:u16`, `[10] lt:u8`, `[11] rt:u8`,
///   `[12..14] lx:i16`, `[14..16] ly:i16`, `[16..18] rx:i16`, `[18..20] ry:i16`,
///   `[20] pad_idx:u8 (0..=3)`, `[21] flags:u8 (bit0=CONNECTED)`, `[22..24] 0`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamingInputPacket {
    MouseRel {
        input_seq: u32,
        ts_us_low: u32,
        dx: i32,
        dy: i32,
        buttons_mask: u8,
        changed_mask: u8,
        wheel_v: i16,
        wheel_h: i16,
    },
    MouseAbs {
        input_seq: u32,
        ts_us_low: u32,
        x_u16: u16,
        y_u16: u16,
        action: u8,
        button: u8,
        wheel_v: i16,
    },
    KeyScan {
        input_seq: u32,
        ts_us_low: u32,
        hid_usage: u8,
        pressed: bool,
        modifiers: u8,
        active_count: u8,
        active_keys: [u8; 6],
    },
    GamepadState {
        input_seq: u32,
        ts_us_low: u32,
        buttons: u16,
        lt: u8,
        rt: u8,
        lx: i16,
        ly: i16,
        rx: i16,
        ry: i16,
        pad_idx: u8,
        flags: u8,
    },
}

impl GamingInputPacket {
    /// Opcode carried in `UdpEnvelopeHeader::packet_type` with magic `"W2I"`.
    pub const fn opcode(&self) -> GamingInputOpcode {
        match self {
            GamingInputPacket::MouseRel { .. } => GamingInputOpcode::MouseRel,
            GamingInputPacket::MouseAbs { .. } => GamingInputOpcode::MouseAbs,
            GamingInputPacket::KeyScan { .. } => GamingInputOpcode::KeyScan,
            GamingInputPacket::GamepadState { .. } => GamingInputOpcode::GamepadState,
        }
    }

    /// Monotonic input sequence number.
    pub const fn input_seq(&self) -> u32 {
        match *self {
            GamingInputPacket::MouseRel { input_seq, .. }
            | GamingInputPacket::MouseAbs { input_seq, .. }
            | GamingInputPacket::KeyScan { input_seq, .. }
            | GamingInputPacket::GamepadState { input_seq, .. } => input_seq,
        }
    }

    /// Low 32 bits of sender microsecond timestamp.
    pub const fn ts_us_low(&self) -> u32 {
        match *self {
            GamingInputPacket::MouseRel { ts_us_low, .. }
            | GamingInputPacket::MouseAbs { ts_us_low, .. }
            | GamingInputPacket::KeyScan { ts_us_low, .. }
            | GamingInputPacket::GamepadState { ts_us_low, .. } => ts_us_low,
        }
    }

    /// Zero-allocation encode into `dst[..24]`. Returns `Ok(24)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        if dst.len() < UDP_INPUT_PAYLOAD_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_INPUT_PAYLOAD_LEN,
                actual: dst.len(),
            });
        }
        dst[..UDP_INPUT_PAYLOAD_LEN].fill(0);
        match *self {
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
                dst[0..4].copy_from_slice(&input_seq.to_be_bytes());
                dst[4..8].copy_from_slice(&ts_us_low.to_be_bytes());
                dst[8..12].copy_from_slice(&dx.to_be_bytes());
                dst[12..16].copy_from_slice(&dy.to_be_bytes());
                dst[16] = buttons_mask;
                dst[17] = changed_mask;
                dst[18..20].copy_from_slice(&wheel_v.to_be_bytes());
                dst[20..22].copy_from_slice(&wheel_h.to_be_bytes());
            }
            GamingInputPacket::MouseAbs {
                input_seq,
                ts_us_low,
                x_u16,
                y_u16,
                action,
                button,
                wheel_v,
            } => {
                dst[0..4].copy_from_slice(&input_seq.to_be_bytes());
                dst[4..8].copy_from_slice(&ts_us_low.to_be_bytes());
                dst[8..10].copy_from_slice(&x_u16.to_be_bytes());
                dst[10..12].copy_from_slice(&y_u16.to_be_bytes());
                dst[12] = action;
                dst[13] = button;
                dst[14..16].copy_from_slice(&wheel_v.to_be_bytes());
            }
            GamingInputPacket::KeyScan {
                input_seq,
                ts_us_low,
                hid_usage,
                pressed,
                modifiers,
                active_count,
                active_keys,
            } => {
                if active_count > 6 {
                    return Err(ProtoError::InvalidField(format!(
                        "key_scan active_count {active_count} exceeds 6"
                    )));
                }
                dst[0..4].copy_from_slice(&input_seq.to_be_bytes());
                dst[4..8].copy_from_slice(&ts_us_low.to_be_bytes());
                dst[8] = hid_usage;
                dst[9] = u8::from(pressed);
                dst[10] = modifiers;
                dst[11] = active_count;
                dst[12..18].copy_from_slice(&active_keys);
            }
            GamingInputPacket::GamepadState {
                input_seq,
                ts_us_low,
                buttons,
                lt,
                rt,
                lx,
                ly,
                rx,
                ry,
                pad_idx,
                flags,
            } => {
                if pad_idx > GAMEPAD_MAX_PAD_IDX {
                    return Err(ProtoError::InvalidField(format!(
                        "gamepad_state pad_idx {pad_idx} exceeds max {GAMEPAD_MAX_PAD_IDX}"
                    )));
                }
                dst[0..4].copy_from_slice(&input_seq.to_be_bytes());
                dst[4..8].copy_from_slice(&ts_us_low.to_be_bytes());
                dst[8..10].copy_from_slice(&buttons.to_be_bytes());
                dst[10] = lt;
                dst[11] = rt;
                dst[12..14].copy_from_slice(&lx.to_be_bytes());
                dst[14..16].copy_from_slice(&ly.to_be_bytes());
                dst[16..18].copy_from_slice(&rx.to_be_bytes());
                dst[18..20].copy_from_slice(&ry.to_be_bytes());
                dst[20] = pad_idx;
                dst[21] = flags;
            }
        }
        Ok(UDP_INPUT_PAYLOAD_LEN)
    }

    /// Zero-allocation decode from `src[..24]` given `opcode` from `UdpEnvelopeHeader::packet_type`.
    pub fn decode(opcode: GamingInputOpcode, src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < UDP_INPUT_PAYLOAD_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_INPUT_PAYLOAD_LEN,
                actual: src.len(),
            });
        }
        let input_seq = u32::from_be_bytes([src[0], src[1], src[2], src[3]]);
        let ts_us_low = u32::from_be_bytes([src[4], src[5], src[6], src[7]]);
        match opcode {
            GamingInputOpcode::MouseRel => Ok(GamingInputPacket::MouseRel {
                input_seq,
                ts_us_low,
                dx: i32::from_be_bytes([src[8], src[9], src[10], src[11]]),
                dy: i32::from_be_bytes([src[12], src[13], src[14], src[15]]),
                buttons_mask: src[16],
                changed_mask: src[17],
                wheel_v: i16::from_be_bytes([src[18], src[19]]),
                wheel_h: i16::from_be_bytes([src[20], src[21]]),
            }),
            GamingInputOpcode::MouseAbs => Ok(GamingInputPacket::MouseAbs {
                input_seq,
                ts_us_low,
                x_u16: u16::from_be_bytes([src[8], src[9]]),
                y_u16: u16::from_be_bytes([src[10], src[11]]),
                action: src[12],
                button: src[13],
                wheel_v: i16::from_be_bytes([src[14], src[15]]),
            }),
            GamingInputOpcode::KeyScan => {
                let active_count = src[11];
                if active_count > 6 {
                    return Err(ProtoError::InvalidField(format!(
                        "key_scan active_count {active_count} exceeds 6"
                    )));
                }
                let mut active_keys = [0u8; 6];
                active_keys.copy_from_slice(&src[12..18]);
                Ok(GamingInputPacket::KeyScan {
                    input_seq,
                    ts_us_low,
                    hid_usage: src[8],
                    pressed: src[9] != 0,
                    modifiers: src[10],
                    active_count,
                    active_keys,
                })
            }
            GamingInputOpcode::GamepadState => {
                let pad_idx = src[20];
                if pad_idx > GAMEPAD_MAX_PAD_IDX {
                    return Err(ProtoError::InvalidField(format!(
                        "gamepad_state pad_idx {pad_idx} exceeds max {GAMEPAD_MAX_PAD_IDX}"
                    )));
                }
                Ok(GamingInputPacket::GamepadState {
                    input_seq,
                    ts_us_low,
                    buttons: u16::from_be_bytes([src[8], src[9]]),
                    lt: src[10],
                    rt: src[11],
                    lx: i16::from_be_bytes([src[12], src[13]]),
                    ly: i16::from_be_bytes([src[14], src[15]]),
                    rx: i16::from_be_bytes([src[16], src[17]]),
                    ry: i16::from_be_bytes([src[18], src[19]]),
                    pad_idx,
                    flags: src[21],
                })
            }
        }
    }
}

//! Zero-allocation binary wire protocol for w2w v1.1.0 Gaming Mode
//! (direct encrypted UDP media `W2U` + binary input `W2I` + USB HID 6-KRO reconciliation).
//!
//! All multi-byte integers are encoded in big-endian (network byte order) to match Android Kotlin
//! `ByteBuffer` byte-for-byte.

use crate::error::ProtoError;

/// 3-byte envelope magic for encrypted UDP Gaming Mode media/control packets (`"W2U"`).
pub const UDP_MEDIA_MAGIC: [u8; 3] = *b"W2U";

/// 3-byte envelope magic for encrypted UDP Gaming Mode binary input packets (`"W2I"`).
pub const UDP_INPUT_MAGIC: [u8; 3] = *b"W2I";

/// Fixed unencrypted (AAD-authenticated) UDP envelope header length in bytes:
/// `[0..3] magic`, `[3] packet_type`, `[4..12] packet_seq (u64 BE)`.
pub const UDP_ENVELOPE_HEADER_LEN: usize = 12;

/// AES-128-GCM authentication tag length in bytes.
pub const UDP_GCM_TAG_LEN: usize = 16;

/// Path-MTU-safe maximum UDP datagram length in bytes (IPv4/IPv6/VPN safe).
pub const UDP_MAX_DATAGRAM_LEN: usize = 1200;

/// Maximum plaintext payload length inside one UDP datagram (`1200 - 12 - 16 = 1172`).
pub const UDP_MAX_PLAINTEXT_LEN: usize =
    UDP_MAX_DATAGRAM_LEN - UDP_ENVELOPE_HEADER_LEN - UDP_GCM_TAG_LEN;

/// Fixed binary header length of [`MediaDataHeader`] in bytes.
pub const UDP_MEDIA_DATA_HEADER_LEN: usize = 26;

/// Maximum encoded video shard bytes per [`UdpPacketType::MediaData`] datagram (`1172 - 26 = 1146`).
pub const UDP_MAX_SHARD_PAYLOAD: usize = UDP_MAX_PLAINTEXT_LEN - UDP_MEDIA_DATA_HEADER_LEN;

/// Fixed binary header length of [`FecParityHeader`] in bytes.
pub const UDP_FEC_HEADER_LEN: usize = 14;

/// Fixed plaintext payload length of every [`GamingInputPacket`] in bytes.
pub const UDP_INPUT_PAYLOAD_LEN: usize = 24;

/// Maximum number of missing shard indices carried in a single [`NackPacket`].
pub const UDP_NACK_MAX_MISSING: usize = 32;

/// Fixed binary length of [`FeedbackPacket`] in bytes.
pub const UDP_FEEDBACK_LEN: usize = 24;

/// Fixed binary length of [`ProbePacket`] in bytes.
pub const UDP_PROBE_LEN: usize = 16;

/// [`FeedbackPacket::flags`] bit 0: receiver requests an immediate IDR keyframe.
pub const FEEDBACK_FLAG_REQUEST_IDR: u16 = 0x0001;

/// Packet type byte (`UdpEnvelopeHeader::packet_type`) when `magic == UDP_MEDIA_MAGIC` (`"W2U"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UdpPacketType {
    MediaData = 0x01,
    FecParity = 0x02,
    Nack = 0x03,
    Feedback = 0x04,
    ProbePing = 0x05,
    ProbePong = 0x06,
}

impl UdpPacketType {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for UdpPacketType {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::MediaData),
            0x02 => Ok(Self::FecParity),
            0x03 => Ok(Self::Nack),
            0x04 => Ok(Self::Feedback),
            0x05 => Ok(Self::ProbePing),
            0x06 => Ok(Self::ProbePong),
            other => Err(ProtoError::InvalidField(format!(
                "unknown udp packet type: 0x{other:02x}"
            ))),
        }
    }
}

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

/// 12-byte big-endian UDP envelope header authenticated as AES-128-GCM AAD.
///
/// Layout:
/// - `[0..3]`  `magic`: `"W2U"` or `"W2I"`
/// - `[3]`     `packet_type`: [`UdpPacketType`] or [`GamingInputOpcode`]
/// - `[4..12]` `packet_seq`: `u64` BE (strictly monotonic per sender; feeds GCM nonce & anti-replay)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpEnvelopeHeader {
    pub magic: [u8; 3],
    pub packet_type: u8,
    pub packet_seq: u64,
}

impl UdpEnvelopeHeader {
    /// Zero-allocation encode into `dst[..12]`. Returns `Ok(12)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        if dst.len() < UDP_ENVELOPE_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_ENVELOPE_HEADER_LEN,
                actual: dst.len(),
            });
        }
        dst[0..3].copy_from_slice(&self.magic);
        dst[3] = self.packet_type;
        dst[4..12].copy_from_slice(&self.packet_seq.to_be_bytes());
        Ok(UDP_ENVELOPE_HEADER_LEN)
    }

    /// Zero-allocation decode from `src[..12]`.
    pub fn decode(src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < UDP_ENVELOPE_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_ENVELOPE_HEADER_LEN,
                actual: src.len(),
            });
        }
        let magic = [src[0], src[1], src[2]];
        if magic != UDP_MEDIA_MAGIC && magic != UDP_INPUT_MAGIC {
            return Err(ProtoError::InvalidField(format!(
                "invalid udp envelope magic: {magic:?}"
            )));
        }
        let packet_type = src[3];
        let packet_seq = u64::from_be_bytes([
            src[4], src[5], src[6], src[7], src[8], src[9], src[10], src[11],
        ]);
        Ok(Self {
            magic,
            packet_type,
            packet_seq,
        })
    }
}

/// 26-byte big-endian header preceding raw video shard bytes in a [`UdpPacketType::MediaData`] packet.
///
/// Layout:
/// - `[0..4]`   `frame_seq`: `u32`
/// - `[4..6]`   `shard_idx`: `u16`
/// - `[6..8]`   `data_shards`: `u16`
/// - `[8..10]`  `parity_shards`: `u16`
/// - `[10]`     `codec`: `u8` (`VideoCodec as u8`)
/// - `[11]`     `flags`: `u8` (same bit layout as `MediaFrameHeader::flags`)
/// - `[12..14]` `width`: `u16`
/// - `[14..16]` `height`: `u16`
/// - `[16..24]` `timestamp_us`: `u64`
/// - `[24..26]` `shard_len`: `u16`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaDataHeader {
    pub frame_seq: u32,
    pub shard_idx: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub codec: u8,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub timestamp_us: u64,
    pub shard_len: u16,
}

impl MediaDataHeader {
    /// Zero-allocation encode into `dst[..26]`. Returns `Ok(26)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        if dst.len() < UDP_MEDIA_DATA_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_MEDIA_DATA_HEADER_LEN,
                actual: dst.len(),
            });
        }
        if self.data_shards == 0 || self.shard_idx >= self.data_shards {
            return Err(ProtoError::InvalidField(format!(
                "invalid media shard index {}/{}",
                self.shard_idx, self.data_shards
            )));
        }
        if (self.shard_len as usize) > UDP_MAX_SHARD_PAYLOAD {
            return Err(ProtoError::InvalidField(format!(
                "shard_len {} exceeds max {}",
                self.shard_len, UDP_MAX_SHARD_PAYLOAD
            )));
        }
        dst[0..4].copy_from_slice(&self.frame_seq.to_be_bytes());
        dst[4..6].copy_from_slice(&self.shard_idx.to_be_bytes());
        dst[6..8].copy_from_slice(&self.data_shards.to_be_bytes());
        dst[8..10].copy_from_slice(&self.parity_shards.to_be_bytes());
        dst[10] = self.codec;
        dst[11] = self.flags;
        dst[12..14].copy_from_slice(&self.width.to_be_bytes());
        dst[14..16].copy_from_slice(&self.height.to_be_bytes());
        dst[16..24].copy_from_slice(&self.timestamp_us.to_be_bytes());
        dst[24..26].copy_from_slice(&self.shard_len.to_be_bytes());
        Ok(UDP_MEDIA_DATA_HEADER_LEN)
    }

    /// Zero-allocation decode from `src[..26]`.
    pub fn decode(src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < UDP_MEDIA_DATA_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_MEDIA_DATA_HEADER_LEN,
                actual: src.len(),
            });
        }
        let frame_seq = u32::from_be_bytes([src[0], src[1], src[2], src[3]]);
        let shard_idx = u16::from_be_bytes([src[4], src[5]]);
        let data_shards = u16::from_be_bytes([src[6], src[7]]);
        let parity_shards = u16::from_be_bytes([src[8], src[9]]);
        let codec = src[10];
        let flags = src[11];
        let width = u16::from_be_bytes([src[12], src[13]]);
        let height = u16::from_be_bytes([src[14], src[15]]);
        let timestamp_us = u64::from_be_bytes([
            src[16], src[17], src[18], src[19], src[20], src[21], src[22], src[23],
        ]);
        let shard_len = u16::from_be_bytes([src[24], src[25]]);

        if data_shards == 0 || shard_idx >= data_shards {
            return Err(ProtoError::InvalidField(format!(
                "invalid media shard index {shard_idx}/{data_shards}"
            )));
        }
        if (shard_len as usize) > UDP_MAX_SHARD_PAYLOAD {
            return Err(ProtoError::InvalidField(format!(
                "shard_len {shard_len} exceeds max {UDP_MAX_SHARD_PAYLOAD}"
            )));
        }

        Ok(Self {
            frame_seq,
            shard_idx,
            data_shards,
            parity_shards,
            codec,
            flags,
            width,
            height,
            timestamp_us,
            shard_len,
        })
    }
}

/// 14-byte big-endian header preceding parity bytes in a [`UdpPacketType::FecParity`] packet.
///
/// Layout:
/// - `[0..4]`   `frame_seq`: `u32`
/// - `[4..6]`   `parity_idx`: `u16`
/// - `[6..8]`   `data_shards`: `u16`
/// - `[8..10]`  `parity_shards`: `u16`
/// - `[10..12]` `parity_len`: `u16`
/// - `[12..14]` `last_shard_len`: `u16`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FecParityHeader {
    pub frame_seq: u32,
    pub parity_idx: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub parity_len: u16,
    pub last_shard_len: u16,
}

impl FecParityHeader {
    /// Zero-allocation encode into `dst[..14]`. Returns `Ok(14)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        if dst.len() < UDP_FEC_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_FEC_HEADER_LEN,
                actual: dst.len(),
            });
        }
        if self.data_shards == 0
            || self.parity_shards == 0
            || self.parity_idx >= self.parity_shards
        {
            return Err(ProtoError::InvalidField(format!(
                "invalid fec parity index {}/{} for {} data shards",
                self.parity_idx, self.parity_shards, self.data_shards
            )));
        }
        if (self.parity_len as usize) > UDP_MAX_SHARD_PAYLOAD
            || self.last_shard_len > self.parity_len
        {
            return Err(ProtoError::InvalidField(format!(
                "invalid fec lengths parity_len={} last_shard_len={}",
                self.parity_len, self.last_shard_len
            )));
        }
        dst[0..4].copy_from_slice(&self.frame_seq.to_be_bytes());
        dst[4..6].copy_from_slice(&self.parity_idx.to_be_bytes());
        dst[6..8].copy_from_slice(&self.data_shards.to_be_bytes());
        dst[8..10].copy_from_slice(&self.parity_shards.to_be_bytes());
        dst[10..12].copy_from_slice(&self.parity_len.to_be_bytes());
        dst[12..14].copy_from_slice(&self.last_shard_len.to_be_bytes());
        Ok(UDP_FEC_HEADER_LEN)
    }

    /// Zero-allocation decode from `src[..14]`.
    pub fn decode(src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < UDP_FEC_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_FEC_HEADER_LEN,
                actual: src.len(),
            });
        }
        let frame_seq = u32::from_be_bytes([src[0], src[1], src[2], src[3]]);
        let parity_idx = u16::from_be_bytes([src[4], src[5]]);
        let data_shards = u16::from_be_bytes([src[6], src[7]]);
        let parity_shards = u16::from_be_bytes([src[8], src[9]]);
        let parity_len = u16::from_be_bytes([src[10], src[11]]);
        let last_shard_len = u16::from_be_bytes([src[12], src[13]]);

        if data_shards == 0 || parity_shards == 0 || parity_idx >= parity_shards {
            return Err(ProtoError::InvalidField(format!(
                "invalid fec parity index {parity_idx}/{parity_shards} for {data_shards} data shards"
            )));
        }
        if (parity_len as usize) > UDP_MAX_SHARD_PAYLOAD || last_shard_len > parity_len {
            return Err(ProtoError::InvalidField(format!(
                "invalid fec lengths parity_len={parity_len} last_shard_len={last_shard_len}"
            )));
        }

        Ok(Self {
            frame_seq,
            parity_idx,
            data_shards,
            parity_shards,
            parity_len,
            last_shard_len,
        })
    }
}

/// Selective NACK packet requesting retransmission of up to 32 missing shards for `frame_seq`.
///
/// Layout:
/// - `[0..4]`         `frame_seq`: `u32` BE
/// - `[4..6]`         `count`: `u16` BE (`0..=32`)
/// - `[6..6+2*count]` `missing[0..count]`: `[u16]` BE
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NackPacket {
    pub frame_seq: u32,
    pub count: u16,
    pub missing: [u16; UDP_NACK_MAX_MISSING],
}

impl NackPacket {
    /// Create an empty NACK packet for `frame_seq`.
    pub const fn new(frame_seq: u32) -> Self {
        Self {
            frame_seq,
            count: 0,
            missing: [0u16; UDP_NACK_MAX_MISSING],
        }
    }

    /// Push a missing shard index; returns `false` if already at the 32-shard capacity.
    pub fn push(&mut self, shard_idx: u16) -> bool {
        let idx = self.count as usize;
        if idx >= UDP_NACK_MAX_MISSING {
            return false;
        }
        self.missing[idx] = shard_idx;
        self.count += 1;
        true
    }

    /// Slice of valid missing shard indices.
    pub fn missing_slice(&self) -> &[u16] {
        let n = (self.count as usize).min(UDP_NACK_MAX_MISSING);
        &self.missing[..n]
    }

    /// Wire length in bytes (`6 + 2 * count`).
    pub fn encoded_len(&self) -> usize {
        6 + 2 * ((self.count as usize).min(UDP_NACK_MAX_MISSING))
    }

    /// Zero-allocation encode into `dst`. Returns bytes written (`6 + 2 * count`).
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        let count = self.count as usize;
        if count > UDP_NACK_MAX_MISSING {
            return Err(ProtoError::InvalidField(format!(
                "nack count {count} exceeds max {UDP_NACK_MAX_MISSING}"
            )));
        }
        let needed = 6 + 2 * count;
        if dst.len() < needed {
            return Err(ProtoError::BufferTooShort {
                needed,
                actual: dst.len(),
            });
        }
        dst[0..4].copy_from_slice(&self.frame_seq.to_be_bytes());
        dst[4..6].copy_from_slice(&self.count.to_be_bytes());
        for (i, &shard) in self.missing[..count].iter().enumerate() {
            let off = 6 + i * 2;
            dst[off..off + 2].copy_from_slice(&shard.to_be_bytes());
        }
        Ok(needed)
    }

    /// Zero-allocation decode from `src`.
    pub fn decode(src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < 6 {
            return Err(ProtoError::BufferTooShort {
                needed: 6,
                actual: src.len(),
            });
        }
        let frame_seq = u32::from_be_bytes([src[0], src[1], src[2], src[3]]);
        let count = u16::from_be_bytes([src[4], src[5]]);
        if (count as usize) > UDP_NACK_MAX_MISSING {
            return Err(ProtoError::InvalidField(format!(
                "nack count {count} exceeds max {UDP_NACK_MAX_MISSING}"
            )));
        }
        let needed = 6 + 2 * (count as usize);
        if src.len() < needed {
            return Err(ProtoError::BufferTooShort {
                needed,
                actual: src.len(),
            });
        }
        let mut missing = [0u16; UDP_NACK_MAX_MISSING];
        for (i, slot) in missing.iter_mut().take(count as usize).enumerate() {
            let off = 6 + i * 2;
            *slot = u16::from_be_bytes([src[off], src[off + 1]]);
        }
        Ok(Self {
            frame_seq,
            count,
            missing,
        })
    }
}

/// 24-byte big-endian 50Hz receiver feedback packet for delay-gradient congestion control.
///
/// Layout:
/// - `[0..4]`   `last_frame_seq`: `u32`
/// - `[4..12]`  `echoed_ts_us`: `u64`
/// - `[12..16]` `recv_delta_us`: `i32`
/// - `[16..18]` `loss_permille`: `u16` (`0..=1000`)
/// - `[18..22]` `recv_bitrate_kbps`: `u32`
/// - `[22..24]` `flags`: `u16` (bit 0 = [`FEEDBACK_FLAG_REQUEST_IDR`])
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackPacket {
    pub last_frame_seq: u32,
    pub echoed_ts_us: u64,
    pub recv_delta_us: i32,
    pub loss_permille: u16,
    pub recv_bitrate_kbps: u32,
    pub flags: u16,
}

impl FeedbackPacket {
    /// Returns `true` if bit 0 (`FEEDBACK_FLAG_REQUEST_IDR`) is set.
    pub const fn requests_idr(&self) -> bool {
        (self.flags & FEEDBACK_FLAG_REQUEST_IDR) != 0
    }

    /// Zero-allocation encode into `dst[..24]`. Returns `Ok(24)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        if dst.len() < UDP_FEEDBACK_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_FEEDBACK_LEN,
                actual: dst.len(),
            });
        }
        dst[0..4].copy_from_slice(&self.last_frame_seq.to_be_bytes());
        dst[4..12].copy_from_slice(&self.echoed_ts_us.to_be_bytes());
        dst[12..16].copy_from_slice(&self.recv_delta_us.to_be_bytes());
        dst[16..18].copy_from_slice(&self.loss_permille.to_be_bytes());
        dst[18..22].copy_from_slice(&self.recv_bitrate_kbps.to_be_bytes());
        dst[22..24].copy_from_slice(&self.flags.to_be_bytes());
        Ok(UDP_FEEDBACK_LEN)
    }

    /// Zero-allocation decode from `src[..24]`.
    pub fn decode(src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < UDP_FEEDBACK_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_FEEDBACK_LEN,
                actual: src.len(),
            });
        }
        Ok(Self {
            last_frame_seq: u32::from_be_bytes([src[0], src[1], src[2], src[3]]),
            echoed_ts_us: u64::from_be_bytes([
                src[4], src[5], src[6], src[7], src[8], src[9], src[10], src[11],
            ]),
            recv_delta_us: i32::from_be_bytes([src[12], src[13], src[14], src[15]]),
            loss_permille: u16::from_be_bytes([src[16], src[17]]),
            recv_bitrate_kbps: u32::from_be_bytes([src[18], src[19], src[20], src[21]]),
            flags: u16::from_be_bytes([src[22], src[23]]),
        })
    }
}

/// 16-byte big-endian reachability & RTT probe payload (`ProbePing` / `ProbePong`).
///
/// Layout:
/// - `[0..8]`  `nonce`: `u64`
/// - `[8..16]` `sent_us`: `u64`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbePacket {
    pub nonce: u64,
    pub sent_us: u64,
}

impl ProbePacket {
    /// Zero-allocation encode into `dst[..16]`. Returns `Ok(16)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        if dst.len() < UDP_PROBE_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_PROBE_LEN,
                actual: dst.len(),
            });
        }
        dst[0..8].copy_from_slice(&self.nonce.to_be_bytes());
        dst[8..16].copy_from_slice(&self.sent_us.to_be_bytes());
        Ok(UDP_PROBE_LEN)
    }

    /// Zero-allocation decode from `src[..16]`.
    pub fn decode(src: &[u8]) -> Result<Self, ProtoError> {
        if src.len() < UDP_PROBE_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: UDP_PROBE_LEN,
                actual: src.len(),
            });
        }
        Ok(Self {
            nonce: u64::from_be_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]),
            sent_us: u64::from_be_bytes([
                src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
            ]),
        })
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
///   `[12..14] lx:i16`, `[14..16] ly:i16`, `[16..18] rx:i16`, `[18..20] ry:i16`, `[20..24] 0`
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
            } => {
                dst[0..4].copy_from_slice(&input_seq.to_be_bytes());
                dst[4..8].copy_from_slice(&ts_us_low.to_be_bytes());
                dst[8..10].copy_from_slice(&buttons.to_be_bytes());
                dst[10] = lt;
                dst[11] = rt;
                dst[12..14].copy_from_slice(&lx.to_be_bytes());
                dst[14..16].copy_from_slice(&ly.to_be_bytes());
                dst[16..18].copy_from_slice(&rx.to_be_bytes());
                dst[18..20].copy_from_slice(&ry.to_be_bytes());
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
            GamingInputOpcode::GamepadState => Ok(GamingInputPacket::GamepadState {
                input_seq,
                ts_us_low,
                buttons: u16::from_be_bytes([src[8], src[9]]),
                lt: src[10],
                rt: src[11],
                lx: i16::from_be_bytes([src[12], src[13]]),
                ly: i16::from_be_bytes([src[14], src[15]]),
                rx: i16::from_be_bytes([src[16], src[17]]),
                ry: i16::from_be_bytes([src[18], src[19]]),
            }),
        }
    }
}

// ============================================================================
// USB HID Usage Page 0x07 (Keyboard/Keypad) <-> Windows VK / PS/2 Set 1 Scancode
// ============================================================================

/// Convert a Windows Virtual-Key code (`VK_*`) to its USB HID Usage Page `0x07` usage ID.
/// Returns `0` for unmapped keys.
pub const fn win_vk_to_hid_usage(vk: u16) -> u8 {
    match vk {
        // Letters A..=Z -> HID 0x04..=0x1D
        0x41..=0x5A => (vk - 0x41 + 0x04) as u8,
        // Digits 1..=9 -> HID 0x1E..=0x26; Digit 0 -> HID 0x27
        0x31..=0x39 => (vk - 0x31 + 0x1E) as u8,
        0x30 => 0x27,
        // Control & editing
        0x0D => 0x28, // VK_RETURN -> Enter
        0x1B => 0x29, // VK_ESCAPE -> Escape
        0x08 => 0x2A, // VK_BACK -> Backspace
        0x09 => 0x2B, // VK_TAB -> Tab
        0x20 => 0x2C, // VK_SPACE -> Space
        0xBD => 0x2D, // VK_OEM_MINUS -> -
        0xBB => 0x2E, // VK_OEM_PLUS -> =
        0xDB => 0x2F, // VK_OEM_4 -> [
        0xDD => 0x30, // VK_OEM_6 -> ]
        0xDC => 0x31, // VK_OEM_5 -> \
        0xBA => 0x33, // VK_OEM_1 -> ;
        0xDE => 0x34, // VK_OEM_7 -> '
        0xC0 => 0x35, // VK_OEM_3 -> `
        0xBC => 0x36, // VK_OEM_COMMA -> ,
        0xBE => 0x37, // VK_OEM_PERIOD -> .
        0xBF => 0x38, // VK_OEM_2 -> /
        0x14 => 0x39, // VK_CAPITAL -> CapsLock
        // Function keys F1..=F12 -> HID 0x3A..=0x45
        0x70..=0x7B => (vk - 0x70 + 0x3A) as u8,
        // Navigation & system
        0x2C => 0x46, // VK_SNAPSHOT -> PrintScreen
        0x91 => 0x47, // VK_SCROLL -> ScrollLock
        0x13 => 0x48, // VK_PAUSE -> Pause
        0x2D => 0x49, // VK_INSERT -> Insert
        0x24 => 0x4A, // VK_HOME -> Home
        0x21 => 0x4B, // VK_PRIOR -> PageUp
        0x2E => 0x4C, // VK_DELETE -> Delete
        0x23 => 0x4D, // VK_END -> End
        0x22 => 0x4E, // VK_NEXT -> PageDown
        0x27 => 0x4F, // VK_RIGHT -> RightArrow
        0x25 => 0x50, // VK_LEFT -> LeftArrow
        0x28 => 0x51, // VK_DOWN -> DownArrow
        0x26 => 0x52, // VK_UP -> UpArrow
        // Numpad
        0x90 => 0x53, // VK_NUMLOCK
        0x6F => 0x54, // VK_DIVIDE -> KP /
        0x6A => 0x55, // VK_MULTIPLY -> KP *
        0x6D => 0x56, // VK_SUBTRACT -> KP -
        0x6B => 0x57, // VK_ADD -> KP +
        0x61..=0x69 => (vk - 0x61 + 0x59) as u8, // VK_NUMPAD1..=9 -> 0x59..=0x61
        0x60 => 0x62, // VK_NUMPAD0
        0x6E => 0x63, // VK_DECIMAL -> KP .
        // Modifiers (left/right & generic)
        0x11 | 0xA2 => 0xE0, // VK_CONTROL / VK_LCONTROL -> LeftCtrl
        0x10 | 0xA0 => 0xE1, // VK_SHIFT / VK_LSHIFT -> LeftShift
        0x12 | 0xA4 => 0xE2, // VK_MENU / VK_LMENU -> LeftAlt
        0x5B => 0xE3,        // VK_LWIN -> LeftGUI
        0xA3 => 0xE4,        // VK_RCONTROL -> RightCtrl
        0xA1 => 0xE5,        // VK_RSHIFT -> RightShift
        0xA5 => 0xE6,        // VK_RMENU -> RightAlt
        0x5C => 0xE7,        // VK_RWIN -> RightGUI
        _ => 0,
    }
}

/// Convert a USB HID Usage Page `0x07` usage ID to a Windows Virtual-Key code (`VK_*`).
/// Returns `0` for unmapped usages.
pub const fn hid_usage_to_win_vk(usage: u8) -> u16 {
    match usage {
        // Letters A..=Z
        0x04..=0x1D => (usage - 0x04) as u16 + 0x41,
        // Digits 1..=9, 0
        0x1E..=0x26 => (usage - 0x1E) as u16 + 0x31,
        0x27 => 0x30,
        // Control & editing
        0x28 => 0x0D, // Enter
        0x29 => 0x1B, // Escape
        0x2A => 0x08, // Backspace
        0x2B => 0x09, // Tab
        0x2C => 0x20, // Space
        0x2D => 0xBD, // -
        0x2E => 0xBB, // =
        0x2F => 0xDB, // [
        0x30 => 0xDD, // ]
        0x31 | 0x32 => 0xDC, // \ (US & non-US #)
        0x33 => 0xBA, // ;
        0x34 => 0xDE, // '
        0x35 => 0xC0, // `
        0x36 => 0xBC, // ,
        0x37 => 0xBE, // .
        0x38 => 0xBF, // /
        0x39 => 0x14, // CapsLock
        // Function keys F1..=F12
        0x3A..=0x45 => (usage - 0x3A) as u16 + 0x70,
        // Navigation & system
        0x46 => 0x2C, // PrintScreen
        0x47 => 0x91, // ScrollLock
        0x48 => 0x13, // Pause
        0x49 => 0x2D, // Insert
        0x4A => 0x24, // Home
        0x4B => 0x21, // PageUp
        0x4C => 0x2E, // Delete
        0x4D => 0x23, // End
        0x4E => 0x22, // PageDown
        0x4F => 0x27, // Right
        0x50 => 0x25, // Left
        0x51 => 0x28, // Down
        0x52 => 0x26, // Up
        // Numpad
        0x53 => 0x90, // NumLock
        0x54 => 0x6F, // KP /
        0x55 => 0x6A, // KP *
        0x56 => 0x6D, // KP -
        0x57 => 0x6B, // KP +
        0x58 => 0x0D, // KP Enter
        0x59..=0x61 => (usage - 0x59) as u16 + 0x61, // KP 1..=9
        0x62 => 0x60, // KP 0
        0x63 => 0x6E, // KP .
        // Modifiers
        0xE0 => 0xA2, // LeftCtrl
        0xE1 => 0xA0, // LeftShift
        0xE2 => 0xA4, // LeftAlt
        0xE3 => 0x5B, // LeftGUI
        0xE4 => 0xA3, // RightCtrl
        0xE5 => 0xA1, // RightShift
        0xE6 => 0xA5, // RightAlt
        0xE7 => 0x5C, // RightGUI
        _ => 0,
    }
}

/// Convert a USB HID Usage Page `0x07` usage ID to a Windows PS/2 Set 1 make scancode `(scancode, extended)`.
/// Suitable for `SendInput` with `KEYEVENTF_SCANCODE` (and `KEYEVENTF_EXTENDEDKEY` when `extended == true`).
/// Returns `(0, false)` for unmapped usages.
pub const fn hid_usage_to_win_scancode(usage: u8) -> (u16, bool) {
    match usage {
        // Letters A..=Z
        0x04 => (0x1E, false), // A
        0x05 => (0x30, false), // B
        0x06 => (0x2E, false), // C
        0x07 => (0x20, false), // D
        0x08 => (0x12, false), // E
        0x09 => (0x21, false), // F
        0x0A => (0x22, false), // G
        0x0B => (0x23, false), // H
        0x0C => (0x17, false), // I
        0x0D => (0x24, false), // J
        0x0E => (0x25, false), // K
        0x0F => (0x26, false), // L
        0x10 => (0x32, false), // M
        0x11 => (0x31, false), // N
        0x12 => (0x18, false), // O
        0x13 => (0x19, false), // P
        0x14 => (0x10, false), // Q
        0x15 => (0x13, false), // R
        0x16 => (0x1F, false), // S
        0x17 => (0x14, false), // T
        0x18 => (0x16, false), // U
        0x19 => (0x2F, false), // V
        0x1A => (0x11, false), // W
        0x1B => (0x2D, false), // X
        0x1C => (0x15, false), // Y
        0x1D => (0x2C, false), // Z
        // Digits 1..=9, 0
        0x1E => (0x02, false), // 1
        0x1F => (0x03, false), // 2
        0x20 => (0x04, false), // 3
        0x21 => (0x05, false), // 4
        0x22 => (0x06, false), // 5
        0x23 => (0x07, false), // 6
        0x24 => (0x08, false), // 7
        0x25 => (0x09, false), // 8
        0x26 => (0x0A, false), // 9
        0x27 => (0x0B, false), // 0
        // Control & editing
        0x28 => (0x1C, false), // Enter
        0x29 => (0x01, false), // Escape
        0x2A => (0x0E, false), // Backspace
        0x2B => (0x0F, false), // Tab
        0x2C => (0x39, false), // Space
        0x2D => (0x0C, false), // -
        0x2E => (0x0D, false), // =
        0x2F => (0x1A, false), // [
        0x30 => (0x1B, false), // ]
        0x31 | 0x32 => (0x2B, false), // \
        0x33 => (0x27, false), // ;
        0x34 => (0x28, false), // '
        0x35 => (0x29, false), // `
        0x36 => (0x33, false), // ,
        0x37 => (0x34, false), // .
        0x38 => (0x35, false), // /
        0x39 => (0x3A, false), // CapsLock
        // Function keys F1..=F12
        0x3A => (0x3B, false), // F1
        0x3B => (0x3C, false), // F2
        0x3C => (0x3D, false), // F3
        0x3D => (0x3E, false), // F4
        0x3E => (0x3F, false), // F5
        0x3F => (0x40, false), // F6
        0x40 => (0x41, false), // F7
        0x41 => (0x42, false), // F8
        0x42 => (0x43, false), // F9
        0x43 => (0x44, false), // F10
        0x44 => (0x57, false), // F11
        0x45 => (0x58, false), // F12
        // Navigation & system
        0x46 => (0x37, true),  // PrintScreen
        0x47 => (0x46, false), // ScrollLock
        0x48 => (0x45, false), // Pause
        0x49 => (0x52, true),  // Insert
        0x4A => (0x47, true),  // Home
        0x4B => (0x49, true),  // PageUp
        0x4C => (0x53, true),  // Delete
        0x4D => (0x4F, true),  // End
        0x4E => (0x51, true),  // PageDown
        0x4F => (0x4D, true),  // RightArrow
        0x50 => (0x4B, true),  // LeftArrow
        0x51 => (0x50, true),  // DownArrow
        0x52 => (0x48, true),  // UpArrow
        // Numpad
        0x53 => (0x45, true),  // NumLock
        0x54 => (0x35, true),  // KP /
        0x55 => (0x37, false), // KP *
        0x56 => (0x4A, false), // KP -
        0x57 => (0x4E, false), // KP +
        0x58 => (0x1C, true),  // KP Enter
        0x59 => (0x4F, false), // KP 1
        0x5A => (0x50, false), // KP 2
        0x5B => (0x51, false), // KP 3
        0x5C => (0x4B, false), // KP 4
        0x5D => (0x4C, false), // KP 5
        0x5E => (0x4D, false), // KP 6
        0x5F => (0x47, false), // KP 7
        0x60 => (0x48, false), // KP 8
        0x61 => (0x49, false), // KP 9
        0x62 => (0x52, false), // KP 0
        0x63 => (0x53, false), // KP .
        // Modifiers
        0xE0 => (0x1D, false), // LeftCtrl
        0xE1 => (0x2A, false), // LeftShift
        0xE2 => (0x38, false), // LeftAlt
        0xE3 => (0x5B, true),  // LeftGUI
        0xE4 => (0x1D, true),  // RightCtrl
        0xE5 => (0x36, false), // RightShift
        0xE6 => (0x38, true),  // RightAlt
        0xE7 => (0x5C, true),  // RightGUI
        _ => (0, false),
    }
}

// ============================================================================
// Zero-allocation 6-KRO Keyboard State Reconciler (self-healing under UDP loss)
// ============================================================================

/// A synthesized key press or release emitted by [`KeyState6Kro`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyChange {
    pub hid_usage: u8,
    pub pressed: bool,
}

/// Fixed-capacity zero-allocation buffer of key transitions (up to 6 releases + 6 presses = 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyDelta6Kro {
    events: [KeyChange; 12],
    len: u8,
}

impl KeyDelta6Kro {
    /// Slice of emitted key transitions (releases first, then presses).
    pub fn as_slice(&self) -> &[KeyChange] {
        &self.events[..(self.len as usize).min(12)]
    }

    /// Number of emitted key transitions.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// True if no key transitions were emitted.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, change: KeyChange) {
        let idx = self.len as usize;
        if idx < self.events.len() {
            self.events[idx] = change;
            self.len += 1;
        }
    }
}

/// Zero-allocation 6-Key Rollover (6-KRO) state tracker that reconciles remote `active_keys`
/// snapshots against locally injected held keys, self-healing any dropped UDP key-up/key-down
/// datagrams on the very next packet without heap allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyState6Kro {
    held: [u8; 6],
    held_len: u8,
}

impl KeyState6Kro {
    /// Create an empty tracker with no held keys.
    pub const fn new() -> Self {
        Self {
            held: [0u8; 6],
            held_len: 0,
        }
    }

    /// Currently held HID usages.
    pub fn held_keys(&self) -> &[u8] {
        &self.held[..(self.held_len as usize).min(6)]
    }

    /// Returns `true` if `hid_usage` is currently tracked as held.
    pub fn is_held(&self, hid_usage: u8) -> bool {
        hid_usage != 0 && self.held_keys().contains(&hid_usage)
    }

    /// Reconcile a remote 6-KRO `active_keys[0..active_count]` snapshot against locally held keys.
    ///
    /// Emits:
    /// 1. `KeyChange { hid_usage, pressed: false }` for every locally held key absent from the remote snapshot.
    /// 2. `KeyChange { hid_usage, pressed: true }` for every key present in the remote snapshot not yet held locally.
    pub fn reconcile(&mut self, active_count: u8, active_keys: &[u8; 6]) -> KeyDelta6Kro {
        let mut delta = KeyDelta6Kro::default();

        // Deduplicate non-zero keys in remote snapshot into a fixed stack array.
        let mut remote = [0u8; 6];
        let mut remote_len = 0usize;
        let count = (active_count as usize).min(6);
        for &k in &active_keys[..count] {
            if k != 0 && !remote[..remote_len].contains(&k) {
                remote[remote_len] = k;
                remote_len += 1;
            }
        }

        // 1. Emit key-up for any locally held key no longer in remote snapshot.
        let prev_len = (self.held_len as usize).min(6);
        for &k in &self.held[..prev_len] {
            if !remote[..remote_len].contains(&k) {
                delta.push(KeyChange {
                    hid_usage: k,
                    pressed: false,
                });
            }
        }

        // 2. Emit key-down for any newly active remote key not yet held locally.
        for &k in &remote[..remote_len] {
            if !self.held[..prev_len].contains(&k) {
                delta.push(KeyChange {
                    hid_usage: k,
                    pressed: true,
                });
            }
        }

        // 3. Commit reconciled state.
        self.held = remote;
        self.held_len = remote_len as u8;
        delta
    }

    /// Release all currently held keys (e.g., on disconnect or focus loss) without heap allocation.
    pub fn release_all(&mut self) -> KeyDelta6Kro {
        self.reconcile(0, &[0u8; 6])
    }
}

//! Big-endian wire headers and packets for encrypted UDP Gaming Mode media, FEC, NACK,
//! congestion feedback, RTT probing, and real-time audio (`"W2U"` envelope).
//!
//! # Monotonic Microsecond Clock Contract
//!
//! All microsecond timestamps carried in [`MediaDataHeader::timestamp_us`],
//! [`FeedbackPacket::echoed_ts_us`], and [`ProbePacket::sent_us`] use the **sender's own local
//! monotonic clock** (e.g. `Instant::now() - session_epoch`, never wall-clock Unix time):
//! - The sender stamps `MediaDataHeader::timestamp_us` with its local monotonic microseconds.
//! - The receiver **must echo `timestamp_us` verbatim** into [`FeedbackPacket::echoed_ts_us`]
//!   without applying any local clock offset or unit conversion.
//! - On receipt of [`FeedbackPacket`], the sender computes true round-trip time solely on its own
//!   clock as `sender_now_us.saturating_sub(fb.echoed_ts_us)`, completely immune to cross-host
//!   clock skew or NTP adjustments.

use crate::error::ProtoError;
use crate::gaming::{
    FEEDBACK_FLAG_REQUEST_IDR, UDP_ENVELOPE_HEADER_LEN, UDP_FEC_HEADER_LEN, UDP_FEEDBACK_LEN,
    UDP_INPUT_MAGIC, UDP_MAX_SHARD_PAYLOAD, UDP_MEDIA_DATA_HEADER_LEN, UDP_MEDIA_MAGIC,
    UDP_NACK_MAX_MISSING, UDP_PROBE_LEN,
};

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
    /// Real-time audio frame (`AudioFrameHeader` + encoded audio payload, e.g. IMA-ADPCM).
    AudioData = 0x07,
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
            0x07 => Ok(Self::AudioData),
            other => Err(ProtoError::InvalidField(format!(
                "unknown udp packet type: 0x{other:02x}"
            ))),
        }
    }
}

/// 12-byte big-endian UDP envelope header authenticated as AES-128-GCM AAD.
///
/// Layout:
/// - `[0..3]`  `magic`: `"W2U"` or `"W2I"`
/// - `[3]`     `packet_type`: [`UdpPacketType`] or [`crate::gaming::GamingInputOpcode`]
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
/// - `[16..24]` `timestamp_us`: `u64` (sender-local monotonic microseconds; echoed verbatim in [`FeedbackPacket::echoed_ts_us`])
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
    /// Sender-local monotonic clock timestamp in microseconds (relative to sender session start,
    /// NOT wall-clock epoch). Receivers must echo this value verbatim in
    /// [`FeedbackPacket::echoed_ts_us`] so the sender can measure RTT without clock sync.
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
        if self.data_shards == 0 || self.parity_shards == 0 || self.parity_idx >= self.parity_shards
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
/// - `[4..12]`  `echoed_ts_us`: `u64` (verbatim echo of the latest [`MediaDataHeader::timestamp_us`])
/// - `[12..16]` `recv_delta_us`: `i32` (inter-frame one-way delay delta in microseconds: `(recv_dt - send_dt)`)
/// - `[16..18]` `loss_permille`: `u16` (`0..=1000`)
/// - `[18..22]` `recv_bitrate_kbps`: `u32`
/// - `[22..24]` `flags`: `u16` (bit 0 = [`FEEDBACK_FLAG_REQUEST_IDR`])
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackPacket {
    pub last_frame_seq: u32,
    /// Verbatim copy of the sender-local monotonic microsecond timestamp from the most recently
    /// received [`MediaDataHeader::timestamp_us`]. Never converted to the receiver's clock domain;
    /// the sender computes RTT as `sender_now_us.saturating_sub(echoed_ts_us)`.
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
/// - `[8..16]` `sent_us`: `u64` (sender-local monotonic microseconds; echoed verbatim in `ProbePong`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbePacket {
    pub nonce: u64,
    /// Sender-local monotonic clock timestamp in microseconds; echoed verbatim in `ProbePong`.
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

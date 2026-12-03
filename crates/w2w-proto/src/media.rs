use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::ProtoError;
use crate::types::{
    MEDIA_CHUNK_HEADER_LEN, MEDIA_CHUNK_MAGIC, MEDIA_FRAME_HEADER_LEN, MEDIA_FRAME_MAGIC,
};

/// Bit 0 in `MediaFrameHeader::flags` marks a keyframe (IDR / full refresh).
pub const FRAME_FLAG_KEYFRAME: u8 = 0x01;

/// Bits 1..=2 in `MediaFrameHeader::flags` encode clockwise display rotation:
/// `0 = 0°`, `1 = 90°`, `2 = 180°`, `3 = 270°`.
pub const FRAME_FLAG_ROTATION_MASK: u8 = 0x06;

/// Bit 3 in `MediaFrameHeader::flags` marks a frame produced in Gaming Mode (ultra-low latency).
pub const FRAME_FLAG_GAMING_MODE: u8 = 0x08;

/// Bit 4 in `MediaFrameHeader::flags` marks a Gradual Decoding Refresh (GDR) intra-refresh wave frame.
pub const FRAME_FLAG_INTRA_REFRESH: u8 = 0x10;

/// Bit 5 in `MediaFrameHeader::flags` marks an HDR10 (BT.2020 + ST.2084 PQ) frame.
pub const FRAME_FLAG_HDR10_PQ: u8 = 0x20;

/// Bit 6 in `MediaFrameHeader::flags` marks a 4:4:4 chroma subsampling frame.
pub const FRAME_FLAG_CHROMA_444: u8 = 0x40;

/// Maximum safe single-frame payload size (32 MiB) to guard against malformed headers.
pub const MAX_MEDIA_FRAME_PAYLOAD: usize = 32 * 1024 * 1024;

/// Video payload codec identifier, byte-identical across Rust desktop and Android Kotlin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VideoCodec {
    /// H.264 / AVC Annex-B bitstream (`1`).
    H264 = 1,
    /// Baseline JPEG still frame fallback (`2`).
    Jpeg = 2,
    /// Uncompressed 32-bit RGBA pixels (`3`).
    Rgba = 3,
    /// H.265 / HEVC Annex-B bitstream (`4`).
    Hevc = 4,
    /// AV1 OBU bitstream (`5`, reserved).
    Av1 = 5,
}

impl VideoCodec {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for VideoCodec {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(VideoCodec::H264),
            2 => Ok(VideoCodec::Jpeg),
            3 => Ok(VideoCodec::Rgba),
            4 => Ok(VideoCodec::Hevc),
            5 => Ok(VideoCodec::Av1),
            other => Err(ProtoError::UnknownCodec(other)),
        }
    }
}

/// Fixed 24-byte big-endian media frame header shared across Windows, macOS, Linux, and Android.
///
/// Layout (big-endian):
/// - `[0..2]`   `magic`: `"W2"` (`[0x57, 0x32]`)
/// - `[2]`      `codec`: `1=H264`, `2=JPEG`, `3=RGBA`, `4=HEVC`, `5=AV1`
/// - `[3]`      `flags`: bit 0 = keyframe, bits 1..=2 = rotation (`0=0°`, `1=90°`, `2=180°`, `3=270°`), bit 3 = gaming mode
/// - `[4..6]`   `width`: `u16`
/// - `[6..8]`   `height`: `u16`
/// - `[8..12]`  `seq`: `u32`
/// - `[12..20]` `timestamp_ms`: `u64`
/// - `[20..24]` `payload_len`: `u32`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaFrameHeader {
    pub codec: VideoCodec,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub seq: u32,
    pub timestamp_ms: u64,
    pub payload_len: u32,
}

impl MediaFrameHeader {
    /// Returns true if bit 0 (`FRAME_FLAG_KEYFRAME`) is set.
    pub fn is_keyframe(&self) -> bool {
        (self.flags & FRAME_FLAG_KEYFRAME) != 0
    }

    /// Returns true if bit 3 (`FRAME_FLAG_GAMING_MODE`) is set.
    pub fn is_gaming_mode(&self) -> bool {
        (self.flags & FRAME_FLAG_GAMING_MODE) != 0
    }

    /// Returns true if bit 4 (`FRAME_FLAG_INTRA_REFRESH`) is set.
    pub fn is_intra_refresh(&self) -> bool {
        (self.flags & FRAME_FLAG_INTRA_REFRESH) != 0
    }

    /// Returns true if bit 5 (`FRAME_FLAG_HDR10_PQ`) is set.
    pub fn is_hdr10_pq(&self) -> bool {
        (self.flags & FRAME_FLAG_HDR10_PQ) != 0
    }

    /// Returns true if bit 6 (`FRAME_FLAG_CHROMA_444`) is set.
    pub fn is_chroma_444(&self) -> bool {
        (self.flags & FRAME_FLAG_CHROMA_444) != 0
    }

    /// Decode clockwise rotation in degrees (`0`, `90`, `180`, or `270`) from `flags` bits 1..=2.
    pub fn rotation_deg(&self) -> u16 {
        match (self.flags & FRAME_FLAG_ROTATION_MASK) >> 1 {
            1 => 90,
            2 => 180,
            3 => 270,
            _ => 0,
        }
    }

    /// Return a copy of this header with clockwise rotation bits (`FRAME_FLAG_ROTATION_MASK`)
    /// updated, preserving bit 0 (`FRAME_FLAG_KEYFRAME`) and all other flag bits.
    pub fn with_rotation_deg(mut self, deg: u16) -> Self {
        let quadrant = (((deg % 360) + 45) / 90) % 4;
        let rot_bits = ((quadrant as u8) & 0x03) << 1;
        self.flags = (self.flags & !FRAME_FLAG_ROTATION_MASK) | rot_bits;
        self
    }

    /// Encode header into its canonical 24-byte big-endian wire representation.
    pub fn encode(&self) -> [u8; MEDIA_FRAME_HEADER_LEN] {
        let mut out = [0u8; MEDIA_FRAME_HEADER_LEN];
        out[0..2].copy_from_slice(&MEDIA_FRAME_MAGIC);
        out[2] = self.codec.as_u8();
        out[3] = self.flags;
        out[4..6].copy_from_slice(&self.width.to_be_bytes());
        out[6..8].copy_from_slice(&self.height.to_be_bytes());
        out[8..12].copy_from_slice(&self.seq.to_be_bytes());
        out[12..20].copy_from_slice(&self.timestamp_ms.to_be_bytes());
        out[20..24].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    /// Decode a 24-byte big-endian wire header.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() < MEDIA_FRAME_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: MEDIA_FRAME_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let magic = [bytes[0], bytes[1]];
        if magic != MEDIA_FRAME_MAGIC {
            return Err(ProtoError::InvalidFrameMagic(magic));
        }
        let codec = VideoCodec::try_from(bytes[2])?;
        let flags = bytes[3];
        let width = u16::from_be_bytes([bytes[4], bytes[5]]);
        let height = u16::from_be_bytes([bytes[6], bytes[7]]);
        let seq = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let timestamp_ms = u64::from_be_bytes([
            bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17], bytes[18], bytes[19],
        ]);
        let payload_len = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);

        if (payload_len as usize) > MAX_MEDIA_FRAME_PAYLOAD {
            return Err(ProtoError::PayloadTooLarge {
                limit: MAX_MEDIA_FRAME_PAYLOAD,
            });
        }

        Ok(Self {
            codec,
            flags,
            width,
            height,
            seq,
            timestamp_ms,
            payload_len,
        })
    }
}

/// Complete framed video packet (24-byte big-endian header + encoded media payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFrame {
    pub header: MediaFrameHeader,
    pub payload: Vec<u8>,
}

impl MediaFrame {
    /// Construct a media frame with `payload_len` automatically synced from `payload.len()`.
    pub fn new(
        codec: VideoCodec,
        keyframe: bool,
        width: u16,
        height: u16,
        seq: u32,
        timestamp_ms: u64,
        payload: Vec<u8>,
    ) -> Result<Self, ProtoError> {
        if payload.len() > MAX_MEDIA_FRAME_PAYLOAD {
            return Err(ProtoError::PayloadTooLarge {
                limit: MAX_MEDIA_FRAME_PAYLOAD,
            });
        }
        let flags = if keyframe { FRAME_FLAG_KEYFRAME } else { 0 };
        let header = MediaFrameHeader {
            codec,
            flags,
            width,
            height,
            seq,
            timestamp_ms,
            payload_len: payload.len() as u32,
        };
        Ok(Self { header, payload })
    }

    /// Serialize header + payload into contiguous bytes.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        if self.payload.len() != self.header.payload_len as usize {
            return Err(ProtoError::PayloadLengthMismatch {
                declared: self.header.payload_len as usize,
                actual: self.payload.len(),
            });
        }
        let mut buf = Vec::with_capacity(MEDIA_FRAME_HEADER_LEN + self.payload.len());
        buf.extend_from_slice(&self.header.encode());
        buf.extend_from_slice(&self.payload);
        Ok(buf)
    }

    /// Deserialize header + payload from contiguous bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let header = MediaFrameHeader::decode(bytes)?;
        let expected_total = MEDIA_FRAME_HEADER_LEN + header.payload_len as usize;
        if bytes.len() < expected_total {
            return Err(ProtoError::PayloadLengthMismatch {
                declared: header.payload_len as usize,
                actual: bytes.len().saturating_sub(MEDIA_FRAME_HEADER_LEN),
            });
        }
        let payload = bytes[MEDIA_FRAME_HEADER_LEN..expected_total].to_vec();
        Ok(Self { header, payload })
    }

    /// Split an encoded [`MediaFrame`] into SCTP DataChannel-friendly chunks.
    pub fn to_chunks(&self, max_chunk_payload: usize) -> Result<Vec<Vec<u8>>, ProtoError> {
        if max_chunk_payload == 0 {
            return Err(ProtoError::InvalidField(
                "max_chunk_payload must be > 0".into(),
            ));
        }
        let encoded = self.encode()?;
        let total_chunks = encoded.len().div_ceil(max_chunk_payload);
        if total_chunks > u16::MAX as usize {
            return Err(ProtoError::PayloadTooLarge {
                limit: max_chunk_payload * (u16::MAX as usize),
            });
        }
        let total_u16 = total_chunks as u16;
        let mut out = Vec::with_capacity(total_chunks);
        for (idx, slice) in encoded.chunks(max_chunk_payload).enumerate() {
            let chunk = MediaChunk {
                frame_seq: self.header.seq,
                chunk_idx: idx as u16,
                total_chunks: total_u16,
                data: slice.to_vec(),
            };
            out.push(chunk.encode());
        }
        Ok(out)
    }
}

/// Chunk wrapper for transporting large [`MediaFrame`]s over WebRTC DataChannels.
///
/// Layout (big-endian, 12-byte header):
/// - `[0..2]`   `magic`: `"WC"`
/// - `[2..6]`   `frame_seq`: `u32`
/// - `[6..8]`   `chunk_idx`: `u16`
/// - `[8..10]`  `total_chunks`: `u16`
/// - `[10..12]` `reserved`: `u16` (0)
/// - `[12..]`   `data`: chunk bytes
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaChunk {
    pub frame_seq: u32,
    pub chunk_idx: u16,
    pub total_chunks: u16,
    pub data: Vec<u8>,
}

impl MediaChunk {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MEDIA_CHUNK_HEADER_LEN + self.data.len());
        out.extend_from_slice(&MEDIA_CHUNK_MAGIC);
        out.extend_from_slice(&self.frame_seq.to_be_bytes());
        out.extend_from_slice(&self.chunk_idx.to_be_bytes());
        out.extend_from_slice(&self.total_chunks.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&self.data);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() < MEDIA_CHUNK_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: MEDIA_CHUNK_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let magic = [bytes[0], bytes[1]];
        if magic != MEDIA_CHUNK_MAGIC {
            return Err(ProtoError::InvalidChunkMagic(magic));
        }
        let frame_seq = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let chunk_idx = u16::from_be_bytes([bytes[6], bytes[7]]);
        let total_chunks = u16::from_be_bytes([bytes[8], bytes[9]]);
        if total_chunks == 0 || chunk_idx >= total_chunks {
            return Err(ProtoError::InvalidField(format!(
                "invalid chunk index {chunk_idx}/{total_chunks}"
            )));
        }
        Ok(Self {
            frame_seq,
            chunk_idx,
            total_chunks,
            data: bytes[MEDIA_CHUNK_HEADER_LEN..].to_vec(),
        })
    }
}

struct PartialFrame {
    total_chunks: usize,
    received: usize,
    parts: Vec<Option<Vec<u8>>>,
}

/// Bounded reassembler that accepts either raw `W2` media frames or `WC` chunked packets.
#[derive(Debug, Default)]
pub struct MediaFrameReassembler {
    in_flight: HashMap<u32, PartialFrame>,
    max_in_flight: usize,
}

impl std::fmt::Debug for PartialFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PartialFrame")
            .field("total_chunks", &self.total_chunks)
            .field("received", &self.received)
            .finish()
    }
}

impl MediaFrameReassembler {
    /// Create a reassembler keeping at most `max_in_flight` incomplete frames in memory.
    pub fn new(max_in_flight: usize) -> Self {
        Self {
            in_flight: HashMap::new(),
            max_in_flight: max_in_flight.max(1),
        }
    }

    /// Feed a binary packet from the media DataChannel. Returns `Ok(Some(frame))` once a full
    /// [`MediaFrame`] is ready.
    pub fn push_packet(&mut self, bytes: &[u8]) -> Result<Option<MediaFrame>, ProtoError> {
        if bytes.len() >= 2 && bytes[0..2] == MEDIA_FRAME_MAGIC {
            return MediaFrame::decode(bytes).map(Some);
        }

        let chunk = MediaChunk::decode(bytes)?;
        if chunk.total_chunks == 1 {
            return MediaFrame::decode(&chunk.data).map(Some);
        }

        if !self.in_flight.contains_key(&chunk.frame_seq)
            && self.in_flight.len() >= self.max_in_flight
        {
            if let Some(&oldest_seq) = self.in_flight.keys().min() {
                self.in_flight.remove(&oldest_seq);
            }
        }

        let entry = self
            .in_flight
            .entry(chunk.frame_seq)
            .or_insert_with(|| PartialFrame {
                total_chunks: chunk.total_chunks as usize,
                received: 0,
                parts: vec![None; chunk.total_chunks as usize],
            });

        if entry.total_chunks != chunk.total_chunks as usize {
            self.in_flight.remove(&chunk.frame_seq);
            return Err(ProtoError::InvalidField(
                "inconsistent total_chunks for frame".into(),
            ));
        }

        let idx = chunk.chunk_idx as usize;
        if entry.parts[idx].is_none() {
            entry.parts[idx] = Some(chunk.data);
            entry.received += 1;
        }

        if entry.received == entry.total_chunks {
            let complete = self.in_flight.remove(&chunk.frame_seq).unwrap();
            let total_len: usize = complete
                .parts
                .iter()
                .map(|p| p.as_ref().map_or(0, Vec::len))
                .sum();
            let mut merged = Vec::with_capacity(total_len);
            for part in complete.parts.into_iter().flatten() {
                merged.extend_from_slice(&part);
            }
            return MediaFrame::decode(&merged).map(Some);
        }

        Ok(None)
    }
}

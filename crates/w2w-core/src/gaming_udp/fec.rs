//! Interleaved/striped XOR forward error correction (FEC) parity builder and fixed 8-frame
//! O(1) sender-side retransmit ring for selective NACK recovery.

#![forbid(unsafe_code)]

use w2w_proto::{FecParityHeader, MediaDataHeader, UDP_MAX_SHARD_PAYLOAD};

use crate::error::CoreError;
use crate::gaming_udp::{
    DEFAULT_RETRANSMIT_SLOT_CAPACITY, MAX_PARITY_SHARDS, MAX_SHARDS_PER_FRAME,
    RETRANSMIT_RING_SLOTS,
};

/// Zero-allocation interleaved/striped XOR FEC parity generator.
///
/// For `K` data shards and `P` parity shards (`P > 0`), parity shard `p` (`0..P`) XORs every
/// data shard `i` where `i % P == p`, zero-padding the final shard if shorter than `stride_len`.
/// This recovers any burst loss of up to `P` consecutive data shards!
#[derive(Debug, Clone)]
pub struct FecStripeBuilder {
    scratch: [u8; UDP_MAX_SHARD_PAYLOAD],
}

impl Default for FecStripeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl FecStripeBuilder {
    /// Create a reusable zero-allocation striped XOR FEC builder.
    pub const fn new() -> Self {
        Self {
            scratch: [0u8; UDP_MAX_SHARD_PAYLOAD],
        }
    }

    /// Compute the number of parity shards `P` for `data_shards` given `fec_ratio` (`0.0` disables FEC).
    pub fn compute_parity_count(data_shards: usize, fec_ratio: f32) -> usize {
        if data_shards == 0 || !fec_ratio.is_finite() || fec_ratio <= 0.0 {
            return 0;
        }
        let raw = ((data_shards as f32) * fec_ratio).ceil() as usize;
        raw.clamp(1, data_shards.min(MAX_PARITY_SHARDS))
    }

    /// Compute parity shard `parity_idx` directly into caller-provided `dst` (zero heap allocations).
    /// Returns the matching [`FecParityHeader`]; valid parity bytes sit in `dst[..hdr.parity_len]`.
    pub fn build_parity_into(
        frame_seq: u32,
        frame_data: &[u8],
        stride_len: usize,
        parity_shards: usize,
        parity_idx: usize,
        dst: &mut [u8],
    ) -> Result<FecParityHeader, CoreError> {
        if frame_data.is_empty() {
            return Err(CoreError::Crypto("cannot build FEC for empty frame".into()));
        }
        if stride_len == 0 || stride_len > UDP_MAX_SHARD_PAYLOAD {
            return Err(CoreError::Crypto(format!(
                "invalid FEC stride_len {stride_len}"
            )));
        }
        let data_shards = frame_data.len().div_ceil(stride_len);
        if data_shards > MAX_SHARDS_PER_FRAME {
            return Err(CoreError::Crypto(format!(
                "frame requires {data_shards} shards, exceeding MAX_SHARDS_PER_FRAME"
            )));
        }
        if parity_shards == 0 || parity_idx >= parity_shards || parity_shards > MAX_PARITY_SHARDS {
            return Err(CoreError::Crypto(format!(
                "invalid parity_idx {parity_idx}/{parity_shards}"
            )));
        }

        let parity_len = if data_shards == 1 {
            frame_data.len()
        } else {
            stride_len
        };
        if dst.len() < parity_len {
            return Err(CoreError::Crypto(format!(
                "FEC dst buffer too small: need {parity_len}, got {}",
                dst.len()
            )));
        }
        let last_shard_len = frame_data.len() - (data_shards - 1) * stride_len;

        dst[..parity_len].fill(0);
        let mut shard_idx = parity_idx;
        while shard_idx < data_shards {
            let start = shard_idx * stride_len;
            let end = (start + stride_len).min(frame_data.len());
            let slice = &frame_data[start..end];
            for (d, &s) in dst[..slice.len()].iter_mut().zip(slice.iter()) {
                *d ^= s;
            }
            shard_idx += parity_shards;
        }

        Ok(FecParityHeader {
            frame_seq,
            parity_idx: parity_idx as u16,
            data_shards: data_shards as u16,
            parity_shards: parity_shards as u16,
            parity_len: parity_len as u16,
            last_shard_len: last_shard_len as u16,
        })
    }

    /// Compute parity shard `parity_idx` into this builder's internal stack scratch buffer.
    pub fn build_parity(
        &mut self,
        frame_seq: u32,
        frame_data: &[u8],
        stride_len: usize,
        parity_shards: usize,
        parity_idx: usize,
    ) -> Result<(FecParityHeader, &[u8]), CoreError> {
        let hdr = Self::build_parity_into(
            frame_seq,
            frame_data,
            stride_len,
            parity_shards,
            parity_idx,
            &mut self.scratch,
        )?;
        Ok((hdr, &self.scratch[..hdr.parity_len as usize]))
    }
}

/// Frame metadata stored alongside encoded bytes in [`UdpRetransmitRing`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetransmitFrameMeta {
    pub frame_seq: u32,
    pub codec: u8,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub timestamp_us: u64,
    pub stride_len: u16,
    pub parity_shards: u16,
}

struct RetransmitSlot {
    valid: bool,
    meta: RetransmitFrameMeta,
    data_shards: u16,
    buf: Vec<u8>,
}

impl RetransmitSlot {
    fn new() -> Self {
        Self {
            valid: false,
            meta: RetransmitFrameMeta {
                frame_seq: 0,
                codec: 0,
                flags: 0,
                width: 0,
                height: 0,
                timestamp_us: 0,
                stride_len: UDP_MAX_SHARD_PAYLOAD as u16,
                parity_shards: 0,
            },
            data_shards: 0,
            buf: Vec::with_capacity(DEFAULT_RETRANSMIT_SLOT_CAPACITY),
        }
    }
}

/// Fixed 8-slot sender-side retransmit ring (pre-allocated to 2 MiB total) enabling O(1),
/// zero-allocation NACK shard lookup by `(frame_seq, shard_idx)`.
pub struct UdpRetransmitRing {
    slots: [RetransmitSlot; RETRANSMIT_RING_SLOTS],
}

impl Default for UdpRetransmitRing {
    fn default() -> Self {
        Self::new()
    }
}

impl UdpRetransmitRing {
    /// Pre-allocate 8 frame slots (`8 × 256 KiB = 2 MiB`).
    pub fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| RetransmitSlot::new()),
        }
    }

    /// Store a recently sent encoded frame in slot `(frame_seq & 7)` with zero allocations
    /// for frames up to 256 KiB.
    pub fn store_frame(&mut self, mut meta: RetransmitFrameMeta, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let stride = (meta.stride_len as usize).clamp(1, UDP_MAX_SHARD_PAYLOAD);
        meta.stride_len = stride as u16;
        let data_shards = data.len().div_ceil(stride);
        if data_shards > u16::MAX as usize {
            return;
        }

        let slot = &mut self.slots[(meta.frame_seq as usize) & (RETRANSMIT_RING_SLOTS - 1)];
        slot.buf.clear();
        slot.buf.extend_from_slice(data);
        slot.meta = meta;
        slot.data_shards = data_shards as u16;
        slot.valid = true;
    }

    /// O(1) zero-allocation lookup of `(MediaDataHeader, shard_bytes)` for selective NACK reply.
    pub fn get_shard(&self, frame_seq: u32, shard_idx: u16) -> Option<(MediaDataHeader, &[u8])> {
        let slot = &self.slots[(frame_seq as usize) & (RETRANSMIT_RING_SLOTS - 1)];
        if !slot.valid || slot.meta.frame_seq != frame_seq || shard_idx >= slot.data_shards {
            return None;
        }
        let stride = slot.meta.stride_len as usize;
        let start = (shard_idx as usize) * stride;
        if start >= slot.buf.len() {
            return None;
        }
        let end = (start + stride).min(slot.buf.len());
        let slice = &slot.buf[start..end];
        let hdr = MediaDataHeader {
            frame_seq,
            shard_idx,
            data_shards: slot.data_shards,
            parity_shards: slot.meta.parity_shards,
            codec: slot.meta.codec,
            flags: slot.meta.flags,
            width: slot.meta.width,
            height: slot.meta.height,
            timestamp_us: slot.meta.timestamp_us,
            shard_len: slice.len() as u16,
        };
        Some((hdr, slice))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2w_proto::{VideoCodec, FRAME_FLAG_GAMING_MODE};

    #[test]
    fn retransmit_ring_o1_lookup_and_eviction() {
        let mut ring = UdpRetransmitRing::new();
        for seq in 0u32..10 {
            let payload = vec![seq as u8; 2500]; // 3 shards at 1146 stride
            ring.store_frame(
                RetransmitFrameMeta {
                    frame_seq: seq,
                    codec: VideoCodec::Hevc.as_u8(),
                    flags: FRAME_FLAG_GAMING_MODE,
                    width: 1920,
                    height: 1080,
                    timestamp_us: seq as u64 * 4166,
                    stride_len: UDP_MAX_SHARD_PAYLOAD as u16,
                    parity_shards: 1,
                },
                &payload,
            );
        }

        // Frames 0 and 1 were evicted by frames 8 and 9
        assert!(ring.get_shard(0, 0).is_none());
        assert!(ring.get_shard(1, 0).is_none());

        // Frames 2..=9 are all present with exact shard lengths
        for seq in 2u32..10 {
            let (h0, s0) = ring.get_shard(seq, 0).unwrap();
            assert_eq!(h0.frame_seq, seq);
            assert_eq!(h0.data_shards, 3);
            assert_eq!(s0.len(), UDP_MAX_SHARD_PAYLOAD);
            assert!(s0.iter().all(|&b| b == seq as u8));

            let (h2, s2) = ring.get_shard(seq, 2).unwrap();
            assert_eq!(h2.shard_len as usize, 2500 - 2 * UDP_MAX_SHARD_PAYLOAD);
            assert_eq!(s2.len(), h2.shard_len as usize);

            // Out-of-range shard returns None
            assert!(ring.get_shard(seq, 3).is_none());
        }
    }
}

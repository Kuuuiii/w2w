//! Zero-allocation 4-slot UDP video frame reassembler ring with automatic striped XOR FEC &
//! interleaved Cauchy RS-FEC recovery and RTT-adaptive selective NACK (`rtt < 4 ms`) vs IDR
//! (`rtt >= 4 ms`) signaling.

#![forbid(unsafe_code)]

use w2w_proto::{
    FecParityHeader, MediaDataHeader, NackPacket, RsFecParityHeader, UDP_MAX_SHARD_PAYLOAD,
};

use crate::gaming_udp::rs_fec::{
    compute_k_group, CauchyRsDecoder, RS_MAX_GROUPS, RS_MAX_K, RS_MAX_P,
};
use crate::gaming_udp::{
    DEFAULT_SLOT_CAPACITY, MAX_PARITY_SHARDS, MAX_SHARDS_PER_FRAME, NACK_RTT_THRESHOLD_US,
    REASSEMBLER_SLOTS,
};

/// Action returned by [`UdpMediaReassembler`] after ingesting a media data or FEC parity shard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReassemblyAction {
    /// Frame is still collecting shards; no action needed yet.
    Pending,
    /// Slot `slot_idx` (`0..4`) now holds a complete frame; borrow zero-copy via `frame_bytes(slot_idx)`.
    Completed(usize),
    /// Low-RTT (`< 4ms`) selective NACK packet ready to transmit back to host.
    SendNack(NackPacket),
    /// Unrecoverable loss at `rtt_us >= 4ms` (or exhausted slot); request an immediate IDR keyframe.
    RequestIdr,
}

/// Metadata for a completed frame inside a [`UdpMediaReassembler`] slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletedFrameMeta {
    pub frame_seq: u32,
    pub codec: u8,
    pub flags: u8,
    pub width: u16,
    pub height: u16,
    pub timestamp_us: u64,
    pub len: usize,
}

struct FrameSlot {
    active: bool,
    completed: bool,
    frame_seq: u32,
    codec: u8,
    flags: u8,
    width: u16,
    height: u16,
    timestamp_us: u64,
    data_shards: u16,
    parity_shards: u16,
    stride_len: usize,
    stride_confirmed: bool,
    last_shard_len: Option<usize>,
    last_shard_staged: bool,
    last_shard_staging: [u8; UDP_MAX_SHARD_PAYLOAD],
    received_data_count: u16,
    received_data_bits: [u64; MAX_SHARDS_PER_FRAME / 64],
    received_parity_bits: [u64; MAX_PARITY_SHARDS / 64],
    data_buf: Vec<u8>,
    parity_buf: Vec<u8>,
    rs_active: bool,
    rs_total_groups: u8,
    rs_p_group: u8,
    rs_parity_len: usize,
    rs_group_parity_mask: [u16; RS_MAX_GROUPS],
    nack_sent: bool,
    idr_requested: bool,
    total_frame_len: usize,
}

impl FrameSlot {
    fn new(default_stride: usize) -> Self {
        Self {
            active: false,
            completed: false,
            frame_seq: 0,
            codec: 0,
            flags: 0,
            width: 0,
            height: 0,
            timestamp_us: 0,
            data_shards: 0,
            parity_shards: 0,
            stride_len: default_stride,
            stride_confirmed: false,
            last_shard_len: None,
            last_shard_staged: false,
            last_shard_staging: [0u8; UDP_MAX_SHARD_PAYLOAD],
            received_data_count: 0,
            received_data_bits: [0u64; MAX_SHARDS_PER_FRAME / 64],
            received_parity_bits: [0u64; MAX_PARITY_SHARDS / 64],
            data_buf: vec![0u8; DEFAULT_SLOT_CAPACITY],
            parity_buf: vec![0u8; MAX_PARITY_SHARDS * UDP_MAX_SHARD_PAYLOAD],
            rs_active: false,
            rs_total_groups: 0,
            rs_p_group: 0,
            rs_parity_len: 0,
            rs_group_parity_mask: [0u16; RS_MAX_GROUPS],
            nack_sent: false,
            idr_requested: false,
            total_frame_len: 0,
        }
    }

    fn reset(
        &mut self,
        frame_seq: u32,
        data_shards: u16,
        parity_shards: u16,
        default_stride: usize,
    ) {
        self.active = true;
        self.completed = false;
        self.frame_seq = frame_seq;
        self.codec = 0;
        self.flags = 0;
        self.width = 0;
        self.height = 0;
        self.timestamp_us = 0;
        self.data_shards = data_shards;
        self.parity_shards = parity_shards;
        self.stride_len = default_stride;
        self.stride_confirmed = false;
        self.last_shard_len = None;
        self.last_shard_staged = false;
        self.received_data_count = 0;
        self.received_data_bits = [0u64; MAX_SHARDS_PER_FRAME / 64];
        self.received_parity_bits = [0u64; MAX_PARITY_SHARDS / 64];
        self.rs_active = false;
        self.rs_total_groups = 0;
        self.rs_p_group = 0;
        self.rs_parity_len = 0;
        self.rs_group_parity_mask = [0u16; RS_MAX_GROUPS];
        self.nack_sent = false;
        self.idr_requested = false;
        self.total_frame_len = 0;
    }

    #[inline]
    fn has_data(&self, idx: usize) -> bool {
        if idx >= MAX_SHARDS_PER_FRAME {
            return false;
        }
        (self.received_data_bits[idx / 64] & (1u64 << (idx % 64))) != 0
    }

    #[inline]
    fn mark_data(&mut self, idx: usize) {
        if idx < MAX_SHARDS_PER_FRAME && !self.has_data(idx) {
            self.received_data_bits[idx / 64] |= 1u64 << (idx % 64);
            self.received_data_count += 1;
        }
    }

    #[inline]
    fn has_parity(&self, p: usize) -> bool {
        if p >= MAX_PARITY_SHARDS {
            return false;
        }
        (self.received_parity_bits[p / 64] & (1u64 << (p % 64))) != 0
    }

    #[inline]
    fn mark_parity(&mut self, p: usize) {
        if p < MAX_PARITY_SHARDS {
            self.received_parity_bits[p / 64] |= 1u64 << (p % 64);
        }
    }

    fn ensure_data_capacity(&mut self, required_bytes: usize) {
        if self.data_buf.len() < required_bytes {
            self.data_buf.resize(required_bytes, 0);
        }
    }

    fn ensure_parity_capacity(&mut self, required_bytes: usize) {
        if self.parity_buf.len() < required_bytes {
            self.parity_buf.resize(required_bytes, 0);
        }
    }

    /// Flush staged last-shard bytes into `data_buf` once `stride_len` is confirmed.
    fn flush_staged_last_shard(&mut self) {
        if self.last_shard_staged && self.stride_confirmed {
            if let Some(last_len) = self.last_shard_len {
                let last_idx = (self.data_shards as usize).saturating_sub(1);
                let offset = last_idx * self.stride_len;
                self.ensure_data_capacity(offset + last_len);
                self.data_buf[offset..offset + last_len]
                    .copy_from_slice(&self.last_shard_staging[..last_len]);
                self.last_shard_staged = false;
            }
        }
    }

    /// Attempt striped XOR FEC recovery across all received parity stripes.
    fn try_recover_stripes(&mut self) {
        let k = self.data_shards as usize;
        let p_total = (self.parity_shards as usize).min(MAX_PARITY_SHARDS);
        if k == 0 || p_total == 0 || !self.stride_confirmed {
            return;
        }
        self.flush_staged_last_shard();

        for p in 0..p_total {
            if !self.has_parity(p) {
                continue;
            }
            let mut missing_count = 0usize;
            let mut missing_idx = 0usize;
            let mut i = p;
            while i < k {
                if !self.has_data(i) {
                    missing_count += 1;
                    missing_idx = i;
                    if missing_count > 1 {
                        break;
                    }
                }
                i += p_total;
            }
            if missing_count != 1 {
                continue;
            }

            let recover_len = if missing_idx == k - 1 {
                match self.last_shard_len {
                    Some(l) => l,
                    None => continue,
                }
            } else {
                self.stride_len
            };

            let dst_off = missing_idx * self.stride_len;
            self.ensure_data_capacity(dst_off + recover_len);

            let parity_off = p * UDP_MAX_SHARD_PAYLOAD;
            self.data_buf[dst_off..dst_off + recover_len]
                .copy_from_slice(&self.parity_buf[parity_off..parity_off + recover_len]);

            let mut j = p;
            while j < k {
                if j != missing_idx {
                    let j_len = if j == k - 1 {
                        self.last_shard_len.unwrap_or(self.stride_len)
                    } else {
                        self.stride_len
                    };
                    let xor_len = recover_len.min(j_len);
                    let src_off = j * self.stride_len;
                    for b in 0..xor_len {
                        self.data_buf[dst_off + b] ^= self.data_buf[src_off + b];
                    }
                }
                j += p_total;
            }

            self.mark_data(missing_idx);
        }
    }

    /// Attempt interleaved Cauchy RS-FEC recovery across every group that has enough parity shards.
    fn try_recover_rs(&mut self, decoder: &mut CauchyRsDecoder) {
        let k = self.data_shards as usize;
        let total_groups = self.rs_total_groups as usize;
        let p_group = self.rs_p_group as usize;
        let parity_len = self.rs_parity_len;
        if !self.rs_active
            || !self.stride_confirmed
            || k == 0
            || total_groups == 0
            || total_groups > RS_MAX_GROUPS
            || p_group == 0
            || p_group > RS_MAX_P
            || parity_len == 0
        {
            return;
        }
        self.flush_staged_last_shard();

        for g in 0..total_groups {
            let k_g = compute_k_group(k, total_groups, g);
            if k_g == 0 || k_g > RS_MAX_K {
                continue;
            }
            let mask = self.rs_group_parity_mask[g];
            if mask == 0 {
                continue;
            }

            let mut missing_locals = [0usize; RS_MAX_P];
            let mut missing_count = 0usize;
            let mut too_many_missing = false;
            let mut need_last_len = false;

            for c in 0..k_g {
                let global_idx = c * total_groups + g;
                if !self.has_data(global_idx) {
                    if missing_count >= RS_MAX_P {
                        too_many_missing = true;
                        break;
                    }
                    missing_locals[missing_count] = c;
                    missing_count += 1;
                    if global_idx == k - 1 {
                        need_last_len = true;
                    }
                }
            }

            if too_many_missing
                || missing_count == 0
                || (mask.count_ones() as usize) < missing_count
            {
                continue;
            }
            if need_last_len && self.last_shard_len.is_none() {
                continue;
            }

            let decode_ok = {
                let mut present_slices: [(usize, &[u8]); RS_MAX_K] = [(0, &[]); RS_MAX_K];
                let mut present_count = 0usize;
                for c in 0..k_g {
                    let global_idx = c * total_groups + g;
                    if self.has_data(global_idx) {
                        let start = global_idx * self.stride_len;
                        let len = if global_idx == k - 1 {
                            self.last_shard_len.unwrap_or(self.stride_len)
                        } else {
                            self.stride_len
                        };
                        if start + len <= self.data_buf.len() {
                            present_slices[present_count] = (c, &self.data_buf[start..start + len]);
                            present_count += 1;
                        }
                    }
                }

                let mut avail_parities: [(usize, &[u8]); RS_MAX_P] = [(0, &[]); RS_MAX_P];
                let mut p_found = 0usize;
                for r in 0..p_group {
                    if (mask & (1u16 << r)) != 0 {
                        let p_slot = g * p_group + r;
                        let p_off = p_slot * UDP_MAX_SHARD_PAYLOAD;
                        if p_off + parity_len <= self.parity_buf.len() {
                            avail_parities[p_found] =
                                (r, &self.parity_buf[p_off..p_off + parity_len]);
                            p_found += 1;
                            if p_found == missing_count {
                                break;
                            }
                        }
                    }
                }

                if p_found < missing_count {
                    false
                } else {
                    decoder
                        .recover_group(
                            k_g,
                            parity_len,
                            &present_slices[..present_count],
                            &missing_locals[..missing_count],
                            &avail_parities[..missing_count],
                        )
                        .is_ok()
                }
            };

            if decode_ok {
                for (b, &local_c) in missing_locals[..missing_count].iter().enumerate() {
                    let global_idx = local_c * total_groups + g;
                    let recover_len = if global_idx == k - 1 {
                        self.last_shard_len.unwrap_or(self.stride_len)
                    } else {
                        self.stride_len
                    };
                    let dst_off = global_idx * self.stride_len;
                    self.ensure_data_capacity(dst_off + recover_len);
                    self.data_buf[dst_off..dst_off + recover_len]
                        .copy_from_slice(decoder.recovered_shard(b, recover_len));
                    self.mark_data(global_idx);
                }
            }
        }
    }

    fn try_finalize(&mut self) -> bool {
        let k = self.data_shards as usize;
        if k == 0 || (self.received_data_count as usize) < k {
            return false;
        }
        let last_len = match self.last_shard_len {
            Some(l) => l,
            None => return false,
        };
        if k == 1 {
            self.stride_len = last_len;
            self.stride_confirmed = true;
        }
        if !self.stride_confirmed {
            return false;
        }
        self.flush_staged_last_shard();
        self.total_frame_len = (k - 1) * self.stride_len + last_len;
        self.completed = true;
        true
    }

    fn build_nack(&self) -> NackPacket {
        let mut nack = NackPacket::new(self.frame_seq);
        let k = self.data_shards as usize;
        for i in 0..k {
            if !self.has_data(i) && !nack.push(i as u16) {
                break;
            }
        }
        nack
    }
}

#[inline]
fn seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
fn seq_le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

/// Zero-allocation 4-slot UDP video frame reassembler with automatic striped XOR FEC & interleaved
/// Cauchy RS-FEC recovery and RTT-adaptive NACK (`rtt < 4ms`) vs IDR (`rtt >= 4ms`) signaling.
pub struct UdpMediaReassembler {
    slots: [FrameSlot; REASSEMBLER_SLOTS],
    rs_decoder: CauchyRsDecoder,
    default_stride: usize,
    last_completed_seq: Option<u32>,
    rtt_us: u64,
}

impl Default for UdpMediaReassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl UdpMediaReassembler {
    /// Pre-allocate a 4-slot reassembler with the standard `UDP_MAX_SHARD_PAYLOAD` (1146 B) stride.
    pub fn new() -> Self {
        Self::with_stride(UDP_MAX_SHARD_PAYLOAD)
    }

    /// Pre-allocate a 4-slot reassembler with a custom default shard stride (useful for tests).
    pub fn with_stride(default_stride: usize) -> Self {
        let stride = default_stride.clamp(1, UDP_MAX_SHARD_PAYLOAD);
        Self {
            slots: [
                FrameSlot::new(stride),
                FrameSlot::new(stride),
                FrameSlot::new(stride),
                FrameSlot::new(stride),
            ],
            rs_decoder: CauchyRsDecoder::new(),
            default_stride: stride,
            last_completed_seq: None,
            rtt_us: 1_000,
        }
    }

    /// Update the latest measured peer RTT in microseconds (controls NACK vs IDR decision).
    pub fn set_rtt_us(&mut self, rtt_us: u64) {
        self.rtt_us = rtt_us;
    }

    /// Currently configured RTT estimate in microseconds.
    pub fn rtt_us(&self) -> u64 {
        self.rtt_us
    }

    /// Zero-copy view of a completed frame's reassembled payload bytes.
    pub fn frame_bytes(&self, slot_idx: usize) -> Option<&[u8]> {
        let slot = self.slots.get(slot_idx)?;
        if slot.active && slot.completed {
            Some(&slot.data_buf[..slot.total_frame_len])
        } else {
            None
        }
    }

    /// Metadata for a completed frame inside `slot_idx`.
    pub fn frame_meta(&self, slot_idx: usize) -> Option<CompletedFrameMeta> {
        let slot = self.slots.get(slot_idx)?;
        if slot.active && slot.completed {
            Some(CompletedFrameMeta {
                frame_seq: slot.frame_seq,
                codec: slot.codec,
                flags: slot.flags,
                width: slot.width,
                height: slot.height,
                timestamp_us: slot.timestamp_us,
                len: slot.total_frame_len,
            })
        } else {
            None
        }
    }

    /// Explicitly release a completed slot back to the ring (optional; slots are also recycled automatically).
    pub fn release_slot(&mut self, slot_idx: usize) {
        if let Some(slot) = self.slots.get_mut(slot_idx) {
            slot.active = false;
            slot.completed = false;
        }
    }

    /// Ingest one decrypted [`MediaDataHeader`] + shard payload bytes.
    pub fn push_data_shard(&mut self, hdr: &MediaDataHeader, payload: &[u8]) -> ReassemblyAction {
        let k = hdr.data_shards as usize;
        let idx = hdr.shard_idx as usize;
        if k == 0 || k > MAX_SHARDS_PER_FRAME || idx >= k || payload.len() < hdr.shard_len as usize
        {
            return ReassemblyAction::Pending;
        }
        if let Some(last_done) = self.last_completed_seq {
            if seq_le(hdr.frame_seq, last_done) {
                return ReassemblyAction::Pending;
            }
        }

        let (slot_idx, is_new_slot, evicted_incomplete) =
            self.find_or_allocate_slot(hdr.frame_seq, hdr.data_shards, hdr.parity_shards);

        let shard_bytes = &payload[..hdr.shard_len as usize];
        {
            let slot = &mut self.slots[slot_idx];
            if slot.completed {
                return ReassemblyAction::Pending;
            }
            slot.codec = hdr.codec;
            slot.flags = hdr.flags;
            slot.width = hdr.width;
            slot.height = hdr.height;
            slot.timestamp_us = hdr.timestamp_us;
            if slot.data_shards == 0 {
                slot.data_shards = hdr.data_shards;
            }
            if hdr.parity_shards > slot.parity_shards {
                slot.parity_shards = hdr.parity_shards;
            }

            if idx == k - 1 {
                slot.last_shard_len = Some(shard_bytes.len());
                if k == 1 {
                    slot.stride_len = shard_bytes.len();
                    slot.stride_confirmed = true;
                    slot.ensure_data_capacity(shard_bytes.len());
                    slot.data_buf[..shard_bytes.len()].copy_from_slice(shard_bytes);
                } else if slot.stride_confirmed {
                    let off = idx * slot.stride_len;
                    slot.ensure_data_capacity(off + shard_bytes.len());
                    slot.data_buf[off..off + shard_bytes.len()].copy_from_slice(shard_bytes);
                } else {
                    slot.last_shard_staging[..shard_bytes.len()].copy_from_slice(shard_bytes);
                    slot.last_shard_staged = true;
                }
            } else {
                if !slot.stride_confirmed {
                    slot.stride_len = shard_bytes.len();
                    slot.stride_confirmed = true;
                    slot.flush_staged_last_shard();
                }
                let off = idx * slot.stride_len;
                slot.ensure_data_capacity(off + shard_bytes.len());
                slot.data_buf[off..off + shard_bytes.len()].copy_from_slice(shard_bytes);
            }

            slot.mark_data(idx);
            if slot.rs_active {
                slot.try_recover_rs(&mut self.rs_decoder);
            } else {
                slot.try_recover_stripes();
            }

            if slot.try_finalize() {
                self.last_completed_seq = Some(slot.frame_seq);
                return ReassemblyAction::Completed(slot_idx);
            }
        }

        self.evaluate_loss_recovery(hdr.frame_seq, is_new_slot, evicted_incomplete)
    }

    /// Ingest one decrypted [`FecParityHeader`] + parity payload bytes.
    pub fn push_fec_parity(
        &mut self,
        hdr: &FecParityHeader,
        parity_payload: &[u8],
    ) -> ReassemblyAction {
        let k = hdr.data_shards as usize;
        let p_total = hdr.parity_shards as usize;
        let p_idx = hdr.parity_idx as usize;
        let p_len = hdr.parity_len as usize;
        if k == 0
            || k > MAX_SHARDS_PER_FRAME
            || p_total == 0
            || p_idx >= p_total
            || p_idx >= MAX_PARITY_SHARDS
            || p_len > UDP_MAX_SHARD_PAYLOAD
            || parity_payload.len() < p_len
        {
            return ReassemblyAction::Pending;
        }
        if let Some(last_done) = self.last_completed_seq {
            if seq_le(hdr.frame_seq, last_done) {
                return ReassemblyAction::Pending;
            }
        }

        let (slot_idx, _is_new, evicted_incomplete) =
            self.find_or_allocate_slot(hdr.frame_seq, hdr.data_shards, hdr.parity_shards);

        {
            let slot = &mut self.slots[slot_idx];
            if slot.completed {
                return ReassemblyAction::Pending;
            }
            if !slot.stride_confirmed {
                slot.stride_len = p_len;
                slot.stride_confirmed = true;
                slot.flush_staged_last_shard();
            }
            slot.last_shard_len = Some(hdr.last_shard_len as usize);
            if hdr.parity_shards > slot.parity_shards {
                slot.parity_shards = hdr.parity_shards;
            }

            let parity_off = p_idx * UDP_MAX_SHARD_PAYLOAD;
            slot.parity_buf[parity_off..parity_off + p_len]
                .copy_from_slice(&parity_payload[..p_len]);
            slot.mark_parity(p_idx);
            slot.try_recover_stripes();

            if slot.try_finalize() {
                self.last_completed_seq = Some(slot.frame_seq);
                return ReassemblyAction::Completed(slot_idx);
            }
        }

        if evicted_incomplete && self.rtt_us >= NACK_RTT_THRESHOLD_US {
            return ReassemblyAction::RequestIdr;
        }
        ReassemblyAction::Pending
    }

    /// Ingest one decrypted [`RsFecParityHeader`] + Cauchy RS-FEC parity payload bytes.
    pub fn push_rs_fec_parity(
        &mut self,
        hdr: &RsFecParityHeader,
        parity: &[u8],
    ) -> ReassemblyAction {
        if hdr.validate().is_err() {
            return ReassemblyAction::Pending;
        }
        let k = hdr.data_shards_total as usize;
        let total_groups = hdr.total_groups as usize;
        let group_idx = hdr.group_idx as usize;
        let p_group = hdr.p_group as usize;
        let parity_idx = hdr.parity_idx as usize;
        let parity_len = hdr.parity_len as usize;
        if k == 0
            || k > MAX_SHARDS_PER_FRAME
            || parity.len() < parity_len
            || hdr.k_group as usize != compute_k_group(k, total_groups, group_idx)
        {
            return ReassemblyAction::Pending;
        }
        if let Some(last_done) = self.last_completed_seq {
            if seq_le(hdr.frame_seq, last_done) {
                return ReassemblyAction::Pending;
            }
        }

        let total_parities = (total_groups * p_group).min(u16::MAX as usize) as u16;
        let (slot_idx, _is_new, evicted_incomplete) =
            self.find_or_allocate_slot(hdr.frame_seq, hdr.data_shards_total, total_parities);

        {
            let slot = &mut self.slots[slot_idx];
            if slot.completed {
                return ReassemblyAction::Pending;
            }
            if slot.rs_active
                && (slot.rs_total_groups != hdr.total_groups
                    || slot.rs_p_group != hdr.p_group
                    || slot.rs_parity_len != parity_len)
            {
                return ReassemblyAction::Pending;
            }
            if !slot.stride_confirmed {
                slot.stride_len = hdr.stride_len as usize;
                slot.stride_confirmed = true;
                slot.flush_staged_last_shard();
            }
            slot.last_shard_len = Some(hdr.last_shard_len as usize);
            slot.rs_active = true;
            slot.rs_total_groups = hdr.total_groups;
            slot.rs_p_group = hdr.p_group;
            slot.rs_parity_len = parity_len;
            if total_parities > slot.parity_shards {
                slot.parity_shards = total_parities;
            }

            let p_slot = group_idx * p_group + parity_idx;
            let p_off = p_slot * UDP_MAX_SHARD_PAYLOAD;
            slot.ensure_parity_capacity(p_off + parity_len);
            slot.parity_buf[p_off..p_off + parity_len].copy_from_slice(&parity[..parity_len]);
            slot.rs_group_parity_mask[group_idx] |= 1u16 << parity_idx;
            slot.try_recover_rs(&mut self.rs_decoder);

            if slot.try_finalize() {
                self.last_completed_seq = Some(slot.frame_seq);
                return ReassemblyAction::Completed(slot_idx);
            }
        }

        if evicted_incomplete && self.rtt_us >= NACK_RTT_THRESHOLD_US {
            return ReassemblyAction::RequestIdr;
        }
        ReassemblyAction::Pending
    }

    fn find_or_allocate_slot(
        &mut self,
        frame_seq: u32,
        data_shards: u16,
        parity_shards: u16,
    ) -> (usize, bool, bool) {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.active && slot.frame_seq == frame_seq {
                return (i, false, false);
            }
        }
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if !slot.active || slot.completed {
                slot.reset(frame_seq, data_shards, parity_shards, self.default_stride);
                return (i, true, false);
            }
        }
        // Evict the oldest incomplete slot.
        let mut oldest_idx = 0usize;
        for i in 1..REASSEMBLER_SLOTS {
            if seq_gt(self.slots[oldest_idx].frame_seq, self.slots[i].frame_seq) {
                oldest_idx = i;
            }
        }
        let evicted_incomplete = self.slots[oldest_idx].active && !self.slots[oldest_idx].completed;
        self.slots[oldest_idx].reset(frame_seq, data_shards, parity_shards, self.default_stride);
        (oldest_idx, true, evicted_incomplete)
    }

    fn evaluate_loss_recovery(
        &mut self,
        newer_frame_seq: u32,
        is_new_slot: bool,
        evicted_incomplete: bool,
    ) -> ReassemblyAction {
        if evicted_incomplete && self.rtt_us >= NACK_RTT_THRESHOLD_US {
            return ReassemblyAction::RequestIdr;
        }
        if !is_new_slot {
            return ReassemblyAction::Pending;
        }

        // A newer frame started arriving: check if any older active slot is still missing shards.
        if self.rtt_us < NACK_RTT_THRESHOLD_US {
            for slot in self.slots.iter_mut() {
                if slot.active
                    && !slot.completed
                    && !slot.nack_sent
                    && seq_gt(newer_frame_seq, slot.frame_seq)
                {
                    let nack = slot.build_nack();
                    if nack.count > 0 {
                        slot.nack_sent = true;
                        return ReassemblyAction::SendNack(nack);
                    }
                }
            }
        } else {
            for slot in self.slots.iter_mut() {
                if slot.active
                    && !slot.completed
                    && !slot.idr_requested
                    && seq_gt(newer_frame_seq, slot.frame_seq)
                {
                    slot.idr_requested = true;
                    return ReassemblyAction::RequestIdr;
                }
            }
        }
        ReassemblyAction::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gaming_udp::FecStripeBuilder;
    use w2w_proto::{VideoCodec, FRAME_FLAG_GAMING_MODE, FRAME_FLAG_KEYFRAME};

    #[test]
    fn striped_xor_fec_recovers_single_last_and_burst_loss() {
        // Non-multiple length: 12 shards with stride 100, last shard = 37 bytes -> total 1137 bytes
        let stride = 100usize;
        let frame_len = 11 * stride + 37;
        let frame: Vec<u8> = (0..frame_len)
            .map(|i| ((i * 73 + 19) % 251) as u8)
            .collect();
        let data_shards = 12u16;
        let parity_shards = 3u16; // Can recover up to 3 consecutive lost shards!

        let mut builder = FecStripeBuilder::new();
        let mut parities = Vec::new();
        for p in 0..parity_shards as usize {
            let (hdr, bytes) = builder
                .build_parity(10, &frame, stride, parity_shards as usize, p)
                .unwrap();
            parities.push((hdr, bytes.to_vec()));
        }

        let make_md_hdr = |frame_seq: u32, idx: u16| -> (MediaDataHeader, &[u8]) {
            let start = idx as usize * stride;
            let end = (start + stride).min(frame.len());
            let slice = &frame[start..end];
            (
                MediaDataHeader {
                    frame_seq,
                    shard_idx: idx,
                    data_shards,
                    parity_shards,
                    codec: VideoCodec::Hevc.as_u8(),
                    flags: FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
                    width: 1920,
                    height: 1080,
                    timestamp_us: 100_000,
                    shard_len: slice.len() as u16,
                },
                slice,
            )
        };

        // Case A: Single middle shard lost (shard 5)
        let mut r1 = UdpMediaReassembler::with_stride(stride);
        for idx in 0..data_shards {
            if idx == 5 {
                continue;
            }
            let (h, s) = make_md_hdr(10, idx);
            assert_eq!(r1.push_data_shard(&h, s), ReassemblyAction::Pending);
        }
        let mut completed = None;
        for (ph, pb) in &parities {
            if let ReassemblyAction::Completed(slot) = r1.push_fec_parity(ph, pb) {
                completed = Some(slot);
            }
        }
        assert_eq!(
            r1.frame_bytes(completed.unwrap()).unwrap(),
            frame.as_slice()
        );

        // Case B: Last shard lost (shard 11, non-multiple 37 bytes!)
        let mut r2 = UdpMediaReassembler::with_stride(stride);
        for idx in 0..(data_shards - 1) {
            let (h, s) = make_md_hdr(11, idx);
            assert_eq!(r2.push_data_shard(&h, s), ReassemblyAction::Pending);
        }
        let mut completed2 = None;
        for p in 0..parity_shards as usize {
            let (ph, pb) = builder
                .build_parity(11, &frame, stride, parity_shards as usize, p)
                .unwrap();
            if let ReassemblyAction::Completed(slot) = r2.push_fec_parity(&ph, pb) {
                completed2 = Some(slot);
            }
        }
        assert_eq!(
            r2.frame_bytes(completed2.unwrap()).unwrap(),
            frame.as_slice()
        );

        // Case C: Consecutive 3-packet burst loss (shards 4, 5, 6 dropped!)
        let mut r3 = UdpMediaReassembler::with_stride(stride);
        for idx in 0..data_shards {
            if (4..=6).contains(&idx) {
                continue;
            }
            let (h, s) = make_md_hdr(12, idx);
            assert_eq!(r3.push_data_shard(&h, s), ReassemblyAction::Pending);
        }
        let mut completed3 = None;
        for p in 0..parity_shards as usize {
            let (ph, pb) = builder
                .build_parity(12, &frame, stride, parity_shards as usize, p)
                .unwrap();
            if let ReassemblyAction::Completed(slot) = r3.push_fec_parity(&ph, pb) {
                completed3 = Some(slot);
            }
        }
        assert_eq!(
            r3.frame_bytes(completed3.unwrap()).unwrap(),
            frame.as_slice()
        );
    }

    #[test]
    fn reassembler_4slot_wraparound_out_of_order_nack_and_idr() {
        let stride = 64usize;
        let mut reasm = UdpMediaReassembler::with_stride(stride);
        reasm.set_rtt_us(1_500); // < 4ms -> NACK mode

        // Frame 1: deliver 3 shards completely out of order (last shard arrives FIRST!)
        let f1: Vec<u8> = (0..150).map(|i| i as u8).collect();
        fn make(
            stride: usize,
            seq: u32,
            data: &[u8],
            idx: u16,
            total: u16,
        ) -> (MediaDataHeader, &[u8]) {
            let s = idx as usize * stride;
            let e = (s + stride).min(data.len());
            (
                MediaDataHeader {
                    frame_seq: seq,
                    shard_idx: idx,
                    data_shards: total,
                    parity_shards: 0,
                    codec: VideoCodec::H264.as_u8(),
                    flags: FRAME_FLAG_GAMING_MODE,
                    width: 1280,
                    height: 720,
                    timestamp_us: seq as u64 * 4166,
                    shard_len: (e - s) as u16,
                },
                &data[s..e],
            )
        }

        let (h2, s2) = make(stride, 1, &f1, 2, 3);
        assert_eq!(reasm.push_data_shard(&h2, s2), ReassemblyAction::Pending);
        let (h0, s0) = make(stride, 1, &f1, 0, 3);
        assert_eq!(reasm.push_data_shard(&h0, s0), ReassemblyAction::Pending);
        let (h1, s1) = make(stride, 1, &f1, 1, 3);
        let act = reasm.push_data_shard(&h1, s1);
        let slot = match act {
            ReassemblyAction::Completed(idx) => idx,
            other => panic!("expected Completed, got {other:?}"),
        };
        assert_eq!(reasm.frame_bytes(slot).unwrap(), f1.as_slice());

        // Frame 2 loses shard 1; Frame 3 starts arriving -> low RTT triggers SendNack for frame 2!
        let (f2_h0, f2_s0) = make(stride, 2, &f1, 0, 3);
        let (f2_h2, f2_s2) = make(stride, 2, &f1, 2, 3);
        assert_eq!(
            reasm.push_data_shard(&f2_h0, f2_s0),
            ReassemblyAction::Pending
        );
        assert_eq!(
            reasm.push_data_shard(&f2_h2, f2_s2),
            ReassemblyAction::Pending
        );

        let (f3_h0, f3_s0) = make(stride, 3, &f1, 0, 3);
        match reasm.push_data_shard(&f3_h0, f3_s0) {
            ReassemblyAction::SendNack(nack) => {
                assert_eq!(nack.frame_seq, 2);
                assert_eq!(nack.missing_slice(), &[1]);
            }
            other => panic!("expected SendNack, got {other:?}"),
        }

        // Switch to high RTT (>= 4ms): Frame 4 arriving while Frame 3 is incomplete triggers RequestIdr!
        reasm.set_rtt_us(6_000);
        let (f4_h0, f4_s0) = make(stride, 4, &f1, 0, 3);
        assert_eq!(
            reasm.push_data_shard(&f4_h0, f4_s0),
            ReassemblyAction::RequestIdr
        );

        // Wraparound across > 4 consecutive frames completes cleanly without stalling
        for seq in 10u32..20 {
            for idx in 0..3u16 {
                let (h, s) = make(stride, seq, &f1, idx, 3);
                let a = reasm.push_data_shard(&h, s);
                if idx == 2 {
                    match a {
                        ReassemblyAction::Completed(sl) => {
                            assert_eq!(reasm.frame_meta(sl).unwrap().frame_seq, seq);
                            assert_eq!(reasm.frame_bytes(sl).unwrap(), f1.as_slice());
                        }
                        other => panic!("frame {seq} expected Completed, got {other:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn reassembler_rs_fec_recovers_6_burst_plus_1_random_and_parity_first_arrival() {
        use crate::gaming_udp::rs_fec::CauchyRsEncoder;

        // Multi-group interleaved frame: K=40 shards (G=2, k_group=20 each), stride=200, last=73 -> 7873 bytes
        let stride = 200usize;
        let data_shards = 40u16;
        let frame_len = (data_shards as usize - 1) * stride + 73;
        let frame: Vec<u8> = (0..frame_len)
            .map(|i| ((i * 97 + 29) % 251) as u8)
            .collect();

        let mut enc = CauchyRsEncoder::new();
        let mut rs_parities: Vec<(RsFecParityHeader, Vec<u8>)> = Vec::new();
        // p_group = 4 per group -> total 8 parity shards
        let emitted = enc
            .encode_frame_with_p_group(50, &frame, stride, 4, |hdr, p| {
                rs_parities.push((hdr, p.to_vec()));
            })
            .unwrap();
        assert_eq!(emitted, 8);

        // Drop 6 consecutive burst shards (12..=17 -> 3 in g0, 3 in g1) + 1 random (39, last short shard in g1 -> 4 in g1!)
        let dropped = [12u16, 13, 14, 15, 16, 17, 39];

        let mut reasm = UdpMediaReassembler::with_stride(stride);

        // Deliver half the RS parities BEFORE any data shards (tests parity-first out-of-order path!)
        for (ph, pb) in &rs_parities[..4] {
            assert_eq!(reasm.push_rs_fec_parity(ph, pb), ReassemblyAction::Pending);
        }

        let mut completed_slot = None;
        for idx in 0..data_shards {
            if dropped.contains(&idx) {
                continue;
            }
            let start = idx as usize * stride;
            let end = (start + stride).min(frame.len());
            let slice = &frame[start..end];
            let hdr = MediaDataHeader {
                frame_seq: 50,
                shard_idx: idx,
                data_shards,
                parity_shards: 8,
                codec: VideoCodec::Hevc.as_u8(),
                flags: FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
                width: 2560,
                height: 1440,
                timestamp_us: 250_000,
                shard_len: slice.len() as u16,
            };
            if let ReassemblyAction::Completed(slot) = reasm.push_data_shard(&hdr, slice) {
                completed_slot = Some(slot);
            }
        }

        // Deliver remaining RS parities -> completes recovery!
        for (ph, pb) in &rs_parities[4..] {
            if let ReassemblyAction::Completed(slot) = reasm.push_rs_fec_parity(ph, pb) {
                completed_slot = Some(slot);
            }
        }

        let slot = completed_slot.expect("RS-FEC reassembler must recover 6 burst + 1 random loss");
        assert_eq!(reasm.frame_bytes(slot).unwrap(), frame.as_slice());
        assert_eq!(reasm.frame_meta(slot).unwrap().frame_seq, 50);
        assert_eq!(reasm.frame_meta(slot).unwrap().len, frame.len());
    }
}

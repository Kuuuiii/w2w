//! Pure-Rust `#![forbid(unsafe_code)]` interleaved Cauchy Reed-Solomon forward error correction
//! over `GF(2^8)` (primitive polynomial `0x11D`).
//!
//! # Interleaving Layout
//! - Given `K` data shards (`1..=1024`), `G = ceil(K / 32)` groups (`1..=32`) are formed.
//! - Global shard `i` (`0..K`) belongs to group `g = i % G` at local column `c = i / G`
//!   (`0..k_group`, `k_group <= 32`).
//! - Parity row `r` (`0..p_group`, `p_group <= 16`) uses the systematic Cauchy matrix entry
//!   `M[r][c] = inv((32 + r) ^ c)` in `GF(2^8)`. Because `{32..48}` and `{0..32}` are disjoint,
//!   every square submatrix of `M` is guaranteed invertible, allowing exact recovery of any up to
//!   `p_group` arbitrary erasures per group (and `G * p_group` consecutive burst losses across a
//!   multi-group frame).

#![forbid(unsafe_code)]

use w2w_proto::{RsFecParityHeader, RS_FEC_PROFILE_CAUCHY_GF256, UDP_MAX_SHARD_PAYLOAD};

use crate::error::CoreError;
use crate::gaming_udp::MAX_SHARDS_PER_FRAME;

/// Maximum number of interleaved RS groups per video frame.
pub const RS_MAX_GROUPS: usize = 32;

/// Maximum data shards per RS group (`k_group <= 32`).
pub const RS_MAX_K: usize = 32;

/// Maximum parity shards per RS group (`p_group <= 16`).
pub const RS_MAX_P: usize = 16;

/// `GF(2^8)` primitive polynomial `x^8 + x^4 + x^3 + x^2 + 1` (`0x11D`).
pub const GF256_POLY: u16 = 0x11D;

const fn build_gf_exp_log_inv() -> ([u8; 512], [u8; 256], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut inv = [0u8; 256];

    let mut x: u16 = 1;
    let mut i = 0usize;
    while i < 255 {
        exp[i] = x as u8;
        exp[i + 255] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if (x & 0x100) != 0 {
            x ^= GF256_POLY;
        }
        i += 1;
    }
    exp[510] = exp[0];
    exp[511] = exp[1];

    let mut v = 1usize;
    while v < 256 {
        let l = log[v] as usize;
        inv[v] = exp[255 - l];
        v += 1;
    }

    (exp, log, inv)
}

const GF_TABLES: ([u8; 512], [u8; 256], [u8; 256]) = build_gf_exp_log_inv();
const GF_EXP: [u8; 512] = GF_TABLES.0;
const GF_LOG: [u8; 256] = GF_TABLES.1;
const GF_INV: [u8; 256] = GF_TABLES.2;

#[allow(long_running_const_eval)]
const fn build_gf_mul_table() -> [[u8; 256]; 256] {
    let mut tbl = [[0u8; 256]; 256];
    let mut a = 1usize;
    while a < 256 {
        let la = GF_LOG[a] as usize;
        let mut b = 1usize;
        while b < 256 {
            tbl[a][b] = GF_EXP[la + (GF_LOG[b] as usize)];
            b += 1;
        }
        a += 1;
    }
    tbl
}

/// Precomputed 64 KiB `GF(2^8)` multiplication table (`GF_MUL[a][b] = a * b`).
/// Each active scalar `a` occupies a single 256-byte (4 cache-line) L1-hot row.
static GF_MUL: [[u8; 256]; 256] = build_gf_mul_table();

/// Multiply two elements in `GF(2^8)` (`0x11D`).
#[inline]
pub fn gf_mul(a: u8, b: u8) -> u8 {
    GF_MUL[a as usize][b as usize]
}

/// Multiplicative inverse in `GF(2^8)` (`gf_inv(0) == 0`).
#[inline]
pub const fn gf_inv(a: u8) -> u8 {
    GF_INV[a as usize]
}

/// Cauchy encoding matrix entry `M[r][c] = inv((32 + r) ^ c)` over `GF(2^8)`.
#[inline]
pub const fn cauchy_coeff(parity_idx: usize, data_idx: usize) -> u8 {
    let x = (RS_MAX_K + parity_idx) as u8;
    let y = data_idx as u8;
    GF_INV[(x ^ y) as usize]
}

/// Compute `dst[i] ^= gf_mul(coeff, src[i])` across `0..min(dst.len(), src.len())`.
#[inline]
pub fn gf_mul_add_slice(dst: &mut [u8], src: &[u8], coeff: u8) {
    if coeff == 0 {
        return;
    }
    let n = dst.len().min(src.len());
    if coeff == 1 {
        let mut i = 0;
        while i + 4 <= n {
            dst[i] ^= src[i];
            dst[i + 1] ^= src[i + 1];
            dst[i + 2] ^= src[i + 2];
            dst[i + 3] ^= src[i + 3];
            i += 4;
        }
        while i < n {
            dst[i] ^= src[i];
            i += 1;
        }
        return;
    }
    let tbl = &GF_MUL[coeff as usize];
    let mut i = 0;
    while i + 4 <= n {
        dst[i] ^= tbl[src[i] as usize];
        dst[i + 1] ^= tbl[src[i + 1] as usize];
        dst[i + 2] ^= tbl[src[i + 2] as usize];
        dst[i + 3] ^= tbl[src[i + 3] as usize];
        i += 4;
    }
    while i < n {
        dst[i] ^= tbl[src[i] as usize];
        i += 1;
    }
}

/// Compute `dst[i] = gf_mul(coeff, src[i])` across `0..min(dst.len(), src.len())`.
#[inline]
fn gf_mul_set_slice(dst: &mut [u8], src: &[u8], coeff: u8) {
    let n = dst.len().min(src.len());
    if coeff == 0 {
        dst[..n].fill(0);
        return;
    }
    if coeff == 1 {
        dst[..n].copy_from_slice(&src[..n]);
        return;
    }
    let tbl = &GF_MUL[coeff as usize];
    let mut i = 0;
    while i + 4 <= n {
        dst[i] = tbl[src[i] as usize];
        dst[i + 1] = tbl[src[i + 1] as usize];
        dst[i + 2] = tbl[src[i + 2] as usize];
        dst[i + 3] = tbl[src[i + 3] as usize];
        i += 4;
    }
    while i < n {
        dst[i] = tbl[src[i] as usize];
        i += 1;
    }
}

/// Invert an `m × m` (`1..=16`) matrix over `GF(2^8)` via Gauss-Jordan elimination.
fn invert_gf256_matrix(
    m: usize,
    src: &[[u8; RS_MAX_P]; RS_MAX_P],
) -> Result<[[u8; RS_MAX_P]; RS_MAX_P], CoreError> {
    if m == 0 || m > RS_MAX_P {
        return Err(CoreError::Crypto(format!(
            "invalid RS matrix dimension {m}"
        )));
    }
    let mut a = *src;
    let mut inv = [[0u8; RS_MAX_P]; RS_MAX_P];
    for (i, row) in inv.iter_mut().enumerate().take(m) {
        row[i] = 1;
    }

    for col in 0..m {
        // Find non-zero pivot row
        let mut pivot_row = None;
        for (r, row) in a.iter().enumerate().take(m).skip(col) {
            if row[col] != 0 {
                pivot_row = Some(r);
                break;
            }
        }
        let pr = pivot_row
            .ok_or_else(|| CoreError::Crypto("singular matrix in RS-FEC decode".into()))?;
        if pr != col {
            a.swap(pr, col);
            inv.swap(pr, col);
        }

        // Normalize pivot row so a[col][col] == 1
        let pivot_val = a[col][col];
        if pivot_val != 1 {
            let scale = gf_inv(pivot_val);
            let tbl = &GF_MUL[scale as usize];
            for c in col..m {
                a[col][c] = tbl[a[col][c] as usize];
            }
            for c in 0..m {
                inv[col][c] = tbl[inv[col][c] as usize];
            }
        }

        // Eliminate all other rows in `col`
        for r in 0..m {
            if r == col {
                continue;
            }
            let factor = a[r][col];
            if factor == 0 {
                continue;
            }
            let tbl = &GF_MUL[factor as usize];
            for c in col..m {
                let p = a[col][c];
                a[r][c] ^= tbl[p as usize];
            }
            for c in 0..m {
                let p = inv[col][c];
                inv[r][c] ^= tbl[p as usize];
            }
        }
    }

    Ok(inv)
}

/// Number of interleaved RS groups `G = ceil(K / 32)` (`1..=32`) for `data_shards` (`1..=1024`).
#[inline]
pub fn compute_group_count(data_shards: usize) -> usize {
    if data_shards == 0 {
        return 0;
    }
    data_shards.div_ceil(RS_MAX_K).clamp(1, RS_MAX_GROUPS)
}

/// Number of data shards in interleaved group `group_idx` (`0..total_groups`).
#[inline]
pub fn compute_k_group(data_shards: usize, total_groups: usize, group_idx: usize) -> usize {
    if data_shards == 0
        || total_groups == 0
        || group_idx >= total_groups
        || group_idx >= data_shards
    {
        return 0;
    }
    (data_shards - group_idx).div_ceil(total_groups)
}

/// Compute per-group parity shard count `p_group` (`0` when `fec_ratio <= 0.0`, else `1..=16`).
#[inline]
pub fn compute_p_group(k_group: usize, fec_ratio: f32) -> usize {
    if k_group == 0 || !fec_ratio.is_finite() || fec_ratio <= 0.0 {
        return 0;
    }
    let raw = ((k_group as f32) * fec_ratio).ceil() as usize;
    raw.clamp(1, RS_MAX_P)
}

/// Zero-hot-path-allocation interleaved Cauchy RS-FEC encoder.
///
/// Preallocated scratch buffer size is `16 * 1146 = 18,336` bytes (`< 18 KiB`, strictly `<= 74 KiB`).
#[derive(Debug, Clone)]
pub struct CauchyRsEncoder {
    parity_scratch: Box<[[u8; UDP_MAX_SHARD_PAYLOAD]; RS_MAX_P]>,
}

impl Default for CauchyRsEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl CauchyRsEncoder {
    /// Allocate reusable RS-FEC encoder with preallocated 18 KiB scratch (`<= 74 KiB`).
    pub fn new() -> Self {
        Self {
            parity_scratch: Box::new([[0u8; UDP_MAX_SHARD_PAYLOAD]; RS_MAX_P]),
        }
    }

    /// Scratch memory footprint in bytes (guaranteed `<= 74 * 1024`).
    pub const fn scratch_bytes() -> usize {
        RS_MAX_P * UDP_MAX_SHARD_PAYLOAD
    }

    /// Encode RS-FEC parity shards for `frame_data` according to `fec_ratio`.
    ///
    /// - **0% loss bypass path**: when `fec_ratio <= 0.0` (or non-finite), immediately returns
    ///   `Ok(0)` with zero parity packets emitted and zero GF arithmetic executed.
    /// - Otherwise invokes `emit(header, parity_bytes)` for every generated parity shard across
    ///   all `G = ceil(K / 32)` interleaved groups and returns total parity shards emitted.
    pub fn encode_frame_with<F>(
        &mut self,
        frame_seq: u32,
        frame_data: &[u8],
        stride_len: usize,
        fec_ratio: f32,
        emit: F,
    ) -> Result<usize, CoreError>
    where
        F: FnMut(RsFecParityHeader, &[u8]),
    {
        if !fec_ratio.is_finite() || fec_ratio <= 0.0 {
            return Ok(0);
        }
        if frame_data.is_empty() {
            return Err(CoreError::Crypto(
                "cannot build RS-FEC for empty frame".into(),
            ));
        }
        if stride_len == 0 || stride_len > UDP_MAX_SHARD_PAYLOAD {
            return Err(CoreError::Crypto(format!(
                "invalid RS-FEC stride_len {stride_len}"
            )));
        }
        let data_shards = frame_data.len().div_ceil(stride_len);
        if data_shards > MAX_SHARDS_PER_FRAME {
            return Err(CoreError::Crypto(format!(
                "frame requires {data_shards} shards, exceeding MAX_SHARDS_PER_FRAME"
            )));
        }
        let total_groups = compute_group_count(data_shards);
        let max_k_group = compute_k_group(data_shards, total_groups, 0);
        let p_group = compute_p_group(max_k_group, fec_ratio);
        if p_group == 0 {
            return Ok(0);
        }
        self.encode_frame_with_p_group(frame_seq, frame_data, stride_len, p_group, emit)
    }

    /// Encode RS-FEC parity shards using an explicit per-group parity count `p_group` (`0..=16`).
    /// When `p_group == 0`, returns `Ok(0)` immediately (bypass path).
    pub fn encode_frame_with_p_group<F>(
        &mut self,
        frame_seq: u32,
        frame_data: &[u8],
        stride_len: usize,
        p_group: usize,
        mut emit: F,
    ) -> Result<usize, CoreError>
    where
        F: FnMut(RsFecParityHeader, &[u8]),
    {
        if p_group == 0 {
            return Ok(0);
        }
        if p_group > RS_MAX_P {
            return Err(CoreError::Crypto(format!(
                "RS-FEC p_group {p_group} exceeds max {RS_MAX_P}"
            )));
        }
        if frame_data.is_empty() {
            return Err(CoreError::Crypto(
                "cannot build RS-FEC for empty frame".into(),
            ));
        }
        if stride_len == 0 || stride_len > UDP_MAX_SHARD_PAYLOAD {
            return Err(CoreError::Crypto(format!(
                "invalid RS-FEC stride_len {stride_len}"
            )));
        }

        let data_shards = frame_data.len().div_ceil(stride_len);
        if data_shards > MAX_SHARDS_PER_FRAME {
            return Err(CoreError::Crypto(format!(
                "frame requires {data_shards} shards, exceeding MAX_SHARDS_PER_FRAME"
            )));
        }

        let total_groups = compute_group_count(data_shards);
        let parity_len = if data_shards == 1 {
            frame_data.len()
        } else {
            stride_len
        };
        let last_shard_len = frame_data.len() - (data_shards - 1) * stride_len;
        let mut emitted = 0usize;

        for g in 0..total_groups {
            let k_g = compute_k_group(data_shards, total_groups, g);
            if k_g == 0 {
                continue;
            }

            // Clear parity rows for this group
            for r in 0..p_group {
                self.parity_scratch[r][..parity_len].fill(0);
            }

            // Accumulate parity_scratch[r] ^= M[r][c] * shard[c * total_groups + g]
            for c in 0..k_g {
                let global_idx = c * total_groups + g;
                let start = global_idx * stride_len;
                let end = (start + stride_len).min(frame_data.len());
                let slice = &frame_data[start..end];
                for r in 0..p_group {
                    let coeff = cauchy_coeff(r, c);
                    gf_mul_add_slice(&mut self.parity_scratch[r][..slice.len()], slice, coeff);
                }
            }

            for r in 0..p_group {
                let hdr = RsFecParityHeader {
                    frame_seq,
                    group_idx: g as u8,
                    total_groups: total_groups as u8,
                    k_group: k_g as u8,
                    p_group: p_group as u8,
                    parity_idx: r as u8,
                    rs_profile: RS_FEC_PROFILE_CAUCHY_GF256,
                    data_shards_total: data_shards as u16,
                    parity_len: parity_len as u16,
                    last_shard_len: last_shard_len as u16,
                    stride_len: stride_len as u16,
                };
                emit(hdr, &self.parity_scratch[r][..parity_len]);
                emitted += 1;
            }
        }

        Ok(emitted)
    }
}

/// Zero-hot-path-allocation interleaved Cauchy RS-FEC decoder.
///
/// Solves the reduced `m × m` (`m <= 16`) erasure linear system via Gauss-Jordan elimination over
/// `GF(2^8)`, writing recovered shards into preallocated scratch (`36 KiB` total).
#[derive(Debug, Clone)]
pub struct CauchyRsDecoder {
    rhs_scratch: Box<[[u8; UDP_MAX_SHARD_PAYLOAD]; RS_MAX_P]>,
    recovered_scratch: Box<[[u8; UDP_MAX_SHARD_PAYLOAD]; RS_MAX_P]>,
}

impl Default for CauchyRsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl CauchyRsDecoder {
    /// Allocate reusable RS-FEC decoder with preallocated scratch buffers.
    pub fn new() -> Self {
        Self {
            rhs_scratch: Box::new([[0u8; UDP_MAX_SHARD_PAYLOAD]; RS_MAX_P]),
            recovered_scratch: Box::new([[0u8; UDP_MAX_SHARD_PAYLOAD]; RS_MAX_P]),
        }
    }

    /// Recover `m = missing_locals.len()` (`1..=16`) missing data shards within a single group.
    ///
    /// - `present_data`: `(local_c, shard_bytes)` for every received data shard in the group
    ///   (last global shard may be shorter than `parity_len`; implicit zero-padding is respected).
    /// - `missing_locals`: local column indices `c` (`0..k_group`) to recover (`1..=16`).
    /// - `available_parities`: at least `m` `(parity_idx, parity_bytes)` pairs (`parity_bytes.len() >= parity_len`).
    ///
    /// On success, recovered shard `b` (`0..m`, corresponding to `missing_locals[b]`) is available
    /// via [`CauchyRsDecoder::recovered_shard`].
    pub fn recover_group(
        &mut self,
        k_group: usize,
        parity_len: usize,
        present_data: &[(usize, &[u8])],
        missing_locals: &[usize],
        available_parities: &[(usize, &[u8])],
    ) -> Result<(), CoreError> {
        let m = missing_locals.len();
        if m == 0 {
            return Ok(());
        }
        if m > RS_MAX_P || k_group == 0 || k_group > RS_MAX_K {
            return Err(CoreError::Crypto(format!(
                "invalid RS decode params m={m}, k_group={k_group}"
            )));
        }
        if parity_len == 0 || parity_len > UDP_MAX_SHARD_PAYLOAD {
            return Err(CoreError::Crypto(format!(
                "invalid RS decode parity_len {parity_len}"
            )));
        }
        if available_parities.len() < m {
            return Err(CoreError::Crypto(format!(
                "insufficient RS parities: have {}, need {m}",
                available_parities.len()
            )));
        }

        // 1. Build RHS[a] = P[r_a] ^ sum_{c in present} M[r_a][c] * D[c]
        //    and m x m Cauchy submatrix A[a][b] = M[r_a][missing_locals[b]].
        let mut sub_mat = [[0u8; RS_MAX_P]; RS_MAX_P];
        for a in 0..m {
            let (r_a, p_bytes) = available_parities[a];
            if r_a >= RS_MAX_P || p_bytes.len() < parity_len {
                return Err(CoreError::Crypto(format!(
                    "invalid RS parity shard r={r_a}, len={}",
                    p_bytes.len()
                )));
            }
            self.rhs_scratch[a][..parity_len].copy_from_slice(&p_bytes[..parity_len]);
            for &(c, d_bytes) in present_data {
                if c >= k_group {
                    return Err(CoreError::Crypto(format!(
                        "invalid present local shard {c} >= k_group {k_group}"
                    )));
                }
                let coeff = cauchy_coeff(r_a, c);
                let len = d_bytes.len().min(parity_len);
                gf_mul_add_slice(&mut self.rhs_scratch[a][..len], &d_bytes[..len], coeff);
            }
            for b in 0..m {
                let miss_c = missing_locals[b];
                if miss_c >= k_group {
                    return Err(CoreError::Crypto(format!(
                        "invalid missing local shard {miss_c} >= k_group {k_group}"
                    )));
                }
                sub_mat[a][b] = cauchy_coeff(r_a, miss_c);
            }
        }

        // 2. Invert m x m Cauchy submatrix over GF(2^8)
        let inv = invert_gf256_matrix(m, &sub_mat)?;

        // 3. Reconstruct D[missing[b]] = sum_{a=0..m} inv[b][a] * RHS[a]
        for b in 0..m {
            let dst = &mut self.recovered_scratch[b][..parity_len];
            gf_mul_set_slice(dst, &self.rhs_scratch[0][..parity_len], inv[b][0]);
            for a in 1..m {
                gf_mul_add_slice(dst, &self.rhs_scratch[a][..parity_len], inv[b][a]);
            }
        }

        Ok(())
    }

    /// Borrow recovered shard `b` (`0..m`) truncated to `len` (`<= UDP_MAX_SHARD_PAYLOAD`).
    #[inline]
    pub fn recovered_shard(&self, b: usize, len: usize) -> &[u8] {
        &self.recovered_scratch[b][..len.min(UDP_MAX_SHARD_PAYLOAD)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn gf256_field_laws_and_cauchy_invertibility() {
        // Verify a * inv(a) == 1 for all nonzero elements of GF(2^8)
        for a in 1u8..=255 {
            assert_eq!(gf_mul(a, gf_inv(a)), 1, "failed inverse for {a}");
            assert_eq!(gf_mul(a, 0), 0);
            assert_eq!(gf_mul(0, a), 0);
            assert_eq!(gf_mul(a, 1), a);
        }
        // Scratch footprint must remain <= 74 KiB
        assert!(CauchyRsEncoder::scratch_bytes() <= 74 * 1024);

        // Full 16x16 Cauchy submatrix must invert cleanly to identity
        let mut mat = [[0u8; RS_MAX_P]; RS_MAX_P];
        for (r, row) in mat.iter_mut().enumerate() {
            for (c, cell) in row.iter_mut().enumerate() {
                *cell = cauchy_coeff(r, c * 2); // even columns 0,2,...,30
            }
        }
        let inv = invert_gf256_matrix(RS_MAX_P, &mat).unwrap();
        for (i, mat_row) in mat.iter().enumerate() {
            for j in 0..RS_MAX_P {
                let acc = mat_row
                    .iter()
                    .zip(inv.iter())
                    .fold(0u8, |acc, (&m_ik, inv_row)| acc ^ gf_mul(m_ik, inv_row[j]));
                assert_eq!(acc, if i == j { 1 } else { 0 });
            }
        }
    }

    #[test]
    fn rs_fec_zero_loss_bypass_emits_zero_parity() {
        let mut enc = CauchyRsEncoder::new();
        let frame = vec![0x5Au8; 16 * UDP_MAX_SHARD_PAYLOAD];
        let mut count = 0usize;
        let emitted = enc
            .encode_frame_with(1, &frame, UDP_MAX_SHARD_PAYLOAD, 0.0, |_hdr, _p| {
                count += 1;
            })
            .unwrap();
        assert_eq!(emitted, 0);
        assert_eq!(count, 0);
    }

    #[test]
    fn rs_fec_recovers_6_consecutive_burst_plus_1_random_loss_100_percent() {
        // Test BOTH single-group (K=20, G=1, p=8 -> 7 losses in one group)
        // AND multi-group interleaved (K=48, G=2, p=4 -> 6 consecutive burst + 1 random = 7 total losses!)
        let stride = UDP_MAX_SHARD_PAYLOAD;

        // Case 1: K=20 (G=1, non-multiple last shard = 333 bytes), p=8 -> drop 6 burst (4..=9) + random (19, last shard!)
        {
            let frame_len = 19 * stride + 333;
            let frame: Vec<u8> = (0..frame_len)
                .map(|i| ((i * 131 + 17) % 251) as u8)
                .collect();
            let mut enc = CauchyRsEncoder::new();
            let mut parities: Vec<(RsFecParityHeader, Vec<u8>)> = Vec::new();
            let n = enc
                .encode_frame_with_p_group(100, &frame, stride, 8, |hdr, p| {
                    parities.push((hdr, p.to_vec()));
                })
                .unwrap();
            assert_eq!(n, 8);
            assert_eq!(parities[0].0.total_groups, 1);
            assert_eq!(parities[0].0.k_group, 20);

            let dropped = [4usize, 5, 6, 7, 8, 9, 19]; // 6 consecutive + 1 random (the short last shard!)
            let mut present: Vec<(usize, &[u8])> = Vec::new();
            for c in 0..20usize {
                if dropped.contains(&c) {
                    continue;
                }
                let start = c * stride;
                let end = (start + stride).min(frame.len());
                present.push((c, &frame[start..end]));
            }
            // Also drop 1 parity shard (use parities 1..=7) to test arbitrary parity subset!
            let avail_p: Vec<(usize, &[u8])> = parities[1..8]
                .iter()
                .map(|(h, b)| (h.parity_idx as usize, b.as_slice()))
                .collect();

            let mut dec = CauchyRsDecoder::new();
            dec.recover_group(20, stride, &present, &dropped, &avail_p)
                .unwrap();

            for (b, &idx) in dropped.iter().enumerate() {
                let start = idx * stride;
                let end = (start + stride).min(frame.len());
                let expected = &frame[start..end];
                assert_eq!(
                    dec.recovered_shard(b, expected.len()),
                    expected,
                    "single-group RS recovery mismatch at shard {idx}"
                );
            }
        }

        // Case 2: Interleaved multi-group K=48 (G=2, k_group=24 each, p_group=4 -> total 8 parities):
        // 6 consecutive burst losses (10..=15 -> 3 in g0, 3 in g1) + 1 random loss (shard 47, last short shard in g1 -> 4 in g1!)
        {
            let frame_len = 47 * stride + 511;
            let frame: Vec<u8> = (0..frame_len).map(|i| ((i * 59 + 7) % 253) as u8).collect();
            let mut enc = CauchyRsEncoder::new();
            let mut parities: Vec<(RsFecParityHeader, Vec<u8>)> = Vec::new();
            let n = enc
                .encode_frame_with_p_group(101, &frame, stride, 4, |hdr, p| {
                    parities.push((hdr, p.to_vec()));
                })
                .unwrap();
            assert_eq!(n, 8);
            assert_eq!(parities[0].0.total_groups, 2);

            let dropped = [10usize, 11, 12, 13, 14, 15, 47];
            let mut dec = CauchyRsDecoder::new();
            for g in 0..2usize {
                let mut present = Vec::new();
                let mut missing = Vec::new();
                for c in 0..24usize {
                    let global = c * 2 + g;
                    if dropped.contains(&global) {
                        missing.push(c);
                    } else {
                        let start = global * stride;
                        let end = (start + stride).min(frame.len());
                        present.push((c, &frame[start..end]));
                    }
                }
                let avail_p: Vec<(usize, &[u8])> = parities
                    .iter()
                    .filter(|(h, _)| h.group_idx as usize == g)
                    .map(|(h, b)| (h.parity_idx as usize, b.as_slice()))
                    .collect();
                dec.recover_group(24, stride, &present, &missing, &avail_p)
                    .unwrap();
                for (b, &local_c) in missing.iter().enumerate() {
                    let global = local_c * 2 + g;
                    let start = global * stride;
                    let end = (start + stride).min(frame.len());
                    assert_eq!(dec.recovered_shard(b, end - start), &frame[start..end]);
                }
            }
        }
    }

    #[test]
    fn rs_fec_16_shard_4_parity_encode_performance() {
        let mut enc = CauchyRsEncoder::new();
        let frame: Vec<u8> = (0..(16 * UDP_MAX_SHARD_PAYLOAD))
            .map(|i| ((i * 37 + 11) & 0xFF) as u8)
            .collect();

        // Warmup
        let mut checksum = 0u64;
        for _ in 0..10 {
            enc.encode_frame_with_p_group(1, &frame, UDP_MAX_SHARD_PAYLOAD, 4, |_h, p| {
                checksum = checksum.wrapping_add(p[0] as u64);
            })
            .unwrap();
        }

        let iters = 200u32;
        let t0 = Instant::now();
        for seq in 0..iters {
            enc.encode_frame_with_p_group(seq, &frame, UDP_MAX_SHARD_PAYLOAD, 4, |_h, p| {
                checksum = checksum.wrapping_add(p[0] as u64 ^ p[p.len() - 1] as u64);
            })
            .unwrap();
        }
        let elapsed = t0.elapsed();
        let us_per_frame = elapsed.as_secs_f64() * 1_000_000.0 / f64::from(iters);
        // Prevent dead-code elimination
        assert!(checksum > 0);
        eprintln!(
            "[rs_fec_perf] 16-shard + 4-parity encode: {us_per_frame:.2} us/frame ({iters} iters, debug={})",
            cfg!(debug_assertions)
        );
        // Enforce strict < 200 us/frame budget in --release builds!
        if !cfg!(debug_assertions) {
            assert!(
                us_per_frame < 200.0,
                "RS-FEC encode too slow in release: {us_per_frame:.2} us/frame (budget < 200 us)"
            );
        }
    }
}

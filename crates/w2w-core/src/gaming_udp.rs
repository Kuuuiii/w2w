//! Direct encrypted UDP Gaming Mode transport engine (w2w v1.1.0).
//!
//! Provides:
//! - P-256 ECDH + RFC 5869 HKDF-SHA256 key derivation bound to the session 4-digit SAS code.
//! - Zero-allocation in-place AES-128-GCM (`GamingCipher`) with 64-packet sliding-window anti-replay.
//! - Burst-resilient striped XOR FEC (`FecStripeBuilder`) and zero-alloc 4-slot receiver ring (`UdpMediaReassembler`).
//! - Fixed 8-frame O(1) retransmit ring (`UdpRetransmitRing`) for low-RTT (<4ms) selective NACK recovery.
//! - 50Hz delay-gradient congestion controller (`DelayGradientCC`).
//! - 2 MiB tuned UDP socket wrapper (`GamingUdpSocket`), Windows high-resolution waitable timer pacer
//!   (`HighResPacer`, never calls `timeBeginPeriod`), and bidirectional encrypted reachability probe (`probe_udp_peer`).

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use base64::engine::general_purpose::{STANDARD as BASE64_STD, STANDARD_NO_PAD as BASE64_STD_NOPAD};
use base64::Engine;
use hkdf::Hkdf;
use p256::{PublicKey, SecretKey};
use rand::RngCore;
use sha2::Sha256;
use w2w_proto::{
    FecParityHeader, FeedbackPacket, MediaDataHeader, NackPacket, ProbePacket, UdpEnvelopeHeader,
    UdpPacketType, UDP_ENVELOPE_HEADER_LEN, UDP_GCM_TAG_LEN, UDP_MAX_DATAGRAM_LEN,
    UDP_MAX_PLAINTEXT_LEN, UDP_MAX_SHARD_PAYLOAD, UDP_MEDIA_MAGIC, UDP_PROBE_LEN,
};

use crate::error::CoreError;

/// Number of pre-allocated frame slots in [`UdpMediaReassembler`].
pub const REASSEMBLER_SLOTS: usize = 4;

/// Maximum data shards per frame supported by [`UdpMediaReassembler`] (`16 * 64 = 1024` shards ≈ 1.12 MiB).
pub const MAX_SHARDS_PER_FRAME: usize = 1024;

/// Maximum FEC parity shards tracked per frame slot (`2 * 64 = 128`).
pub const MAX_PARITY_SHARDS: usize = 128;

/// Pre-allocated frame byte buffer capacity per reassembler slot (512 KiB; 2 MiB across 4 slots).
pub const DEFAULT_SLOT_CAPACITY: usize = 512 * 1024;

/// Number of fixed O(1) frame slots in [`UdpRetransmitRing`].
pub const RETRANSMIT_RING_SLOTS: usize = 8;

/// Pre-allocated byte capacity per retransmit slot (256 KiB; 2 MiB across 8 slots).
pub const DEFAULT_RETRANSMIT_SLOT_CAPACITY: usize = 256 * 1024;

/// Best-effort UDP socket send/receive buffer target (2 MiB).
pub const GAMING_UDP_SOCKET_BUF_BYTES: i32 = 2 * 1024 * 1024;

/// RTT threshold in microseconds below which selective NACK is emitted instead of IDR recovery.
pub const NACK_RTT_THRESHOLD_US: u64 = 4_000;

/// HKDF salt prefix (`salt = "w2w-gaming-v1:" || sas_code`).
const HKDF_SALT_PREFIX: &[u8] = b"w2w-gaming-v1:";

/// HKDF info prefix (`info = "w2w-udp-keys-v1" || host_pub_sec1 || ctrl_pub_sec1`).
const HKDF_INFO_PREFIX: &[u8] = b"w2w-udp-keys-v1";

// ============================================================================
// 1. P-256 ECDH Keypair & RFC 5869 HKDF-SHA256 Key Derivation
// ============================================================================

/// Ephemeral P-256 ECDH keypair for Gaming Mode UDP key agreement.
pub struct GamingKeypair {
    secret: SecretKey,
    pub_sec1: [u8; 65],
}

impl std::fmt::Debug for GamingKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GamingKeypair")
            .field("pub_sec1_b64", &self.public_key_sec1_b64())
            .finish_non_exhaustive()
    }
}

impl GamingKeypair {
    /// Generate a fresh ephemeral P-256 keypair using OS cryptographic randomness.
    pub fn generate() -> Self {
        let mut secret_bytes = [0u8; 32];
        loop {
            rand::thread_rng().fill_bytes(&mut secret_bytes);
            if let Ok(kp) = Self::from_secret_bytes(&secret_bytes) {
                return kp;
            }
        }
    }

    /// Construct a keypair from an explicit 32-byte P-256 scalar (used for deterministic test vectors).
    pub fn from_secret_bytes(secret_32: &[u8; 32]) -> Result<Self, CoreError> {
        let secret = SecretKey::from_slice(secret_32)
            .map_err(|e| CoreError::Crypto(format!("invalid P-256 secret scalar: {e}")))?;
        let pub_key = secret.public_key();
        let sec1 = pub_key.to_sec1_bytes();
        let pub_sec1: [u8; 65] = sec1
            .as_ref()
            .try_into()
            .map_err(|_| CoreError::Crypto("unexpected P-256 SEC1 public key length".into()))?;
        Ok(Self { secret, pub_sec1 })
    }

    /// 65-byte uncompressed SEC1 public key (`0x04 || X(32) || Y(32)`).
    pub fn public_key_sec1(&self) -> [u8; 65] {
        self.pub_sec1
    }

    /// Standard Base64 encoding of the 65-byte uncompressed SEC1 public key.
    pub fn public_key_sec1_b64(&self) -> String {
        BASE64_STD.encode(self.pub_sec1)
    }

    /// Compute the 32-byte raw P-256 ECDH shared secret with a peer's 65-byte uncompressed SEC1 public key.
    pub fn diffie_hellman(&self, peer_pub_sec1: &[u8; 65]) -> Result<[u8; 32], CoreError> {
        if peer_pub_sec1[0] != 0x04 {
            return Err(CoreError::Crypto(
                "peer P-256 public key must be 65-byte uncompressed SEC1 (0x04 prefix)".into(),
            ));
        }
        let peer_pub = PublicKey::from_sec1_bytes(peer_pub_sec1)
            .map_err(|e| CoreError::Crypto(format!("invalid peer P-256 SEC1 public key: {e}")))?;
        let shared = p256::ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), peer_pub.as_affine());
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.raw_secret_bytes());
        Ok(out)
    }

    /// Decode a peer's Base64-encoded 65-byte SEC1 public key and compute the 32-byte ECDH shared secret.
    pub fn diffie_hellman_b64(&self, peer_pub_b64: &str) -> Result<([u8; 32], [u8; 65]), CoreError> {
        let peer_sec1 = decode_pubkey_sec1_b64(peer_pub_b64)?;
        let shared = self.diffie_hellman(&peer_sec1)?;
        Ok((shared, peer_sec1))
    }
}

/// Decode a Base64-encoded 65-byte uncompressed SEC1 P-256 public key.
pub fn decode_pubkey_sec1_b64(b64: &str) -> Result<[u8; 65], CoreError> {
    let trimmed = b64.trim();
    let raw = BASE64_STD
        .decode(trimmed)
        .or_else(|_| BASE64_STD_NOPAD.decode(trimmed))
        .map_err(|e| CoreError::Crypto(format!("invalid pubkey_sec1_b64: {e}")))?;
    if raw.len() != 65 || raw[0] != 0x04 {
        return Err(CoreError::Crypto(format!(
            "decoded SEC1 public key must be 65 bytes starting with 0x04, got len={}",
            raw.len()
        )));
    }
    let mut out = [0u8; 65];
    out.copy_from_slice(&raw);
    Ok(out)
}

/// Bidirectional AES-128-GCM session keys + 4-byte nonce salts derived via HKDF-SHA256.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamingSessionKeys {
    pub host_to_ctrl_key: [u8; 16],
    pub host_to_ctrl_salt: [u8; 4],
    pub ctrl_to_host_key: [u8; 16],
    pub ctrl_to_host_salt: [u8; 4],
}

impl GamingSessionKeys {
    /// Construct `(tx_cipher, rx_cipher)` for the Host role (`tx = host_to_ctrl`, `rx = ctrl_to_host`).
    pub fn host_ciphers(&self) -> (GamingCipher, GamingCipher) {
        (
            GamingCipher::new(self.host_to_ctrl_key, self.host_to_ctrl_salt),
            GamingCipher::new(self.ctrl_to_host_key, self.ctrl_to_host_salt),
        )
    }

    /// Construct `(tx_cipher, rx_cipher)` for the Controller role (`tx = ctrl_to_host`, `rx = host_to_ctrl`).
    pub fn controller_ciphers(&self) -> (GamingCipher, GamingCipher) {
        (
            GamingCipher::new(self.ctrl_to_host_key, self.ctrl_to_host_salt),
            GamingCipher::new(self.host_to_ctrl_key, self.host_to_ctrl_salt),
        )
    }
}

/// Derive directional AES-128-GCM keys and 4-byte nonce salts using RFC 5869 HKDF-SHA256.
///
/// Exact cross-platform contract (byte-identical with Android Kotlin):
/// - `salt = "w2w-gaming-v1:" || sas_code.as_bytes()`
/// - `info = "w2w-udp-keys-v1" || host_pub_sec1[65] || ctrl_pub_sec1[65]`
/// - `okm  = HKDF-SHA256(ikm = shared_secret_32, salt, info, len = 40)`
///   - `okm[0..16]`  -> `host_to_ctrl_key`
///   - `okm[16..20]` -> `host_to_ctrl_salt`
///   - `okm[20..36]` -> `ctrl_to_host_key`
///   - `okm[36..40]` -> `ctrl_to_host_salt`
pub fn derive_gaming_keys(
    shared_secret_32: &[u8; 32],
    sas_code: &str,
    host_pub_sec1: &[u8; 65],
    ctrl_pub_sec1: &[u8; 65],
) -> GamingSessionKeys {
    let mut salt = Vec::with_capacity(HKDF_SALT_PREFIX.len() + sas_code.len());
    salt.extend_from_slice(HKDF_SALT_PREFIX);
    salt.extend_from_slice(sas_code.as_bytes());

    let mut info = [0u8; 15 + 65 + 65];
    info[0..15].copy_from_slice(HKDF_INFO_PREFIX);
    info[15..80].copy_from_slice(host_pub_sec1);
    info[80..145].copy_from_slice(ctrl_pub_sec1);

    let hk = Hkdf::<Sha256>::new(Some(&salt), shared_secret_32);
    let mut okm = [0u8; 40];
    hk.expand(&info, &mut okm)
        .expect("40-byte HKDF-SHA256 output is always valid");

    let mut host_to_ctrl_key = [0u8; 16];
    let mut host_to_ctrl_salt = [0u8; 4];
    let mut ctrl_to_host_key = [0u8; 16];
    let mut ctrl_to_host_salt = [0u8; 4];

    host_to_ctrl_key.copy_from_slice(&okm[0..16]);
    host_to_ctrl_salt.copy_from_slice(&okm[16..20]);
    ctrl_to_host_key.copy_from_slice(&okm[20..36]);
    ctrl_to_host_salt.copy_from_slice(&okm[36..40]);

    GamingSessionKeys {
        host_to_ctrl_key,
        host_to_ctrl_salt,
        ctrl_to_host_key,
        ctrl_to_host_salt,
    }
}

// ============================================================================
// 2. Zero-Allocation AES-128-GCM Cipher + 64-Packet Anti-Replay Window
// ============================================================================

/// Zero-allocation in-place AES-128-GCM datagram cipher with 64-packet sliding-window anti-replay.
///
/// Nonce layout (12 bytes): `salt[0..4] || packet_seq.to_be_bytes()[0..8]`.
/// AAD: the 12-byte [`UdpEnvelopeHeader`] at `buf[0..12]`.
pub struct GamingCipher {
    cipher: Aes128Gcm,
    salt: [u8; 4],
    next_tx_seq: u64,
    rx_initialized: bool,
    highest_rx_seq: u64,
    rx_window_bitmap: u64,
}

impl std::fmt::Debug for GamingCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GamingCipher")
            .field("next_tx_seq", &self.next_tx_seq)
            .field("rx_initialized", &self.rx_initialized)
            .field("highest_rx_seq", &self.highest_rx_seq)
            .finish_non_exhaustive()
    }
}

impl GamingCipher {
    /// Create a new directional cipher from a 16-byte AES-128 key and 4-byte nonce salt.
    pub fn new(key: [u8; 16], salt: [u8; 4]) -> Self {
        Self {
            cipher: Aes128Gcm::new(&key.into()),
            salt,
            next_tx_seq: 1,
            rx_initialized: false,
            highest_rx_seq: 0,
            rx_window_bitmap: 0,
        }
    }

    /// Next sequence number that will be assigned by [`GamingCipher::seal_in_place`].
    pub fn next_tx_seq(&self) -> u64 {
        self.next_tx_seq
    }

    /// Highest authenticated packet sequence number observed by [`GamingCipher::open_in_place`].
    pub fn highest_rx_seq(&self) -> Option<u64> {
        self.rx_initialized.then_some(self.highest_rx_seq)
    }

    fn make_nonce(&self, seq: u64) -> Nonce<aes_gcm::aes::cipher::consts::U12> {
        let mut iv = [0u8; 12];
        iv[0..4].copy_from_slice(&self.salt);
        iv[4..12].copy_from_slice(&seq.to_be_bytes());
        Nonce::from(iv)
    }

    /// Encrypt plaintext residing at `buf[12..12 + plaintext_len]` in place with zero heap allocations.
    ///
    /// Writes the 12-byte [`UdpEnvelopeHeader`] at `buf[0..12]` (authenticated as AAD), replaces
    /// `buf[12..12 + plaintext_len]` with ciphertext, and writes the 16-byte GCM tag at
    /// `buf[12 + plaintext_len..28 + plaintext_len]`. Returns `28 + plaintext_len`.
    pub fn seal_in_place(
        &mut self,
        magic: [u8; 3],
        packet_type: u8,
        buf: &mut [u8],
        plaintext_len: usize,
    ) -> Result<usize, CoreError> {
        if plaintext_len > UDP_MAX_PLAINTEXT_LEN {
            return Err(CoreError::Crypto(format!(
                "plaintext_len {plaintext_len} exceeds UDP_MAX_PLAINTEXT_LEN ({UDP_MAX_PLAINTEXT_LEN})"
            )));
        }
        let total_len = UDP_ENVELOPE_HEADER_LEN + plaintext_len + UDP_GCM_TAG_LEN;
        if buf.len() < total_len {
            return Err(CoreError::Crypto(format!(
                "buffer too small for seal_in_place: need {total_len}, got {}",
                buf.len()
            )));
        }

        let seq = self.next_tx_seq;
        self.next_tx_seq = self
            .next_tx_seq
            .checked_add(1)
            .ok_or_else(|| CoreError::Crypto("UDP packet_seq exhausted".into()))?;

        let header = UdpEnvelopeHeader {
            magic,
            packet_type,
            packet_seq: seq,
        };
        header.encode_into(&mut buf[..UDP_ENVELOPE_HEADER_LEN])?;

        let (aad, rest) = buf[..total_len].split_at_mut(UDP_ENVELOPE_HEADER_LEN);
        let (payload, tag_out) = rest.split_at_mut(plaintext_len);
        let nonce = self.make_nonce(seq);
        let tag = self
            .cipher
            .encrypt_inout_detached(&nonce, aad, payload.into())
            .map_err(|_| CoreError::Crypto("AES-128-GCM encrypt_inout_detached failed".into()))?;
        tag_out.copy_from_slice(tag.as_slice());

        Ok(total_len)
    }

    /// Authenticate and decrypt an incoming UDP datagram at `buf[..total_len]` in place with zero
    /// heap allocations, enforcing the 64-packet sliding-window anti-replay check.
    ///
    /// On success, decrypted plaintext sits at `buf[12..12 + plaintext_len]` and
    /// `Ok((header, plaintext_len))` is returned. Replay state is NEVER mutated on authentication failure.
    pub fn open_in_place(
        &mut self,
        buf: &mut [u8],
        total_len: usize,
    ) -> Result<(UdpEnvelopeHeader, usize), CoreError> {
        let min_len = UDP_ENVELOPE_HEADER_LEN + UDP_GCM_TAG_LEN;
        if total_len < min_len || total_len > buf.len() || total_len > UDP_MAX_DATAGRAM_LEN {
            return Err(CoreError::Crypto(format!(
                "invalid UDP datagram length {total_len} (buf={})",
                buf.len()
            )));
        }

        let header = UdpEnvelopeHeader::decode(&buf[..UDP_ENVELOPE_HEADER_LEN])?;
        if !self.check_replay_allowed(header.packet_seq) {
            return Err(CoreError::Crypto(format!(
                "replayed or stale UDP packet_seq {}",
                header.packet_seq
            )));
        }

        let plaintext_len = total_len - min_len;
        let (aad, rest) = buf[..total_len].split_at_mut(UDP_ENVELOPE_HEADER_LEN);
        let (payload, tag_slice) = rest.split_at_mut(plaintext_len);
        let mut tag_arr = [0u8; UDP_GCM_TAG_LEN];
        tag_arr.copy_from_slice(tag_slice);
        let tag = Tag::from(tag_arr);
        let nonce = self.make_nonce(header.packet_seq);

        self.cipher
            .decrypt_inout_detached(&nonce, aad, payload.into(), &tag)
            .map_err(|_| CoreError::Crypto("AES-128-GCM authentication failed".into()))?;

        self.commit_replay_seq(header.packet_seq);
        Ok((header, plaintext_len))
    }

    fn check_replay_allowed(&self, seq: u64) -> bool {
        if !self.rx_initialized {
            return true;
        }
        if seq > self.highest_rx_seq {
            return true;
        }
        let diff = self.highest_rx_seq - seq;
        if diff >= 64 {
            return false;
        }
        (self.rx_window_bitmap & (1u64 << diff)) == 0
    }

    fn commit_replay_seq(&mut self, seq: u64) {
        if !self.rx_initialized {
            self.rx_initialized = true;
            self.highest_rx_seq = seq;
            self.rx_window_bitmap = 1;
            return;
        }
        if seq > self.highest_rx_seq {
            let diff = seq - self.highest_rx_seq;
            if diff >= 64 {
                self.rx_window_bitmap = 1;
            } else {
                self.rx_window_bitmap = (self.rx_window_bitmap << diff) | 1;
            }
            self.highest_rx_seq = seq;
        } else {
            let diff = self.highest_rx_seq - seq;
            if diff < 64 {
                self.rx_window_bitmap |= 1u64 << diff;
            }
        }
    }
}

// ============================================================================
// 3. Interleaved / Striped XOR Forward Error Correction (FEC)
// ============================================================================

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

// ============================================================================
// 4. Zero-Allocation 4-Slot UDP Media Reassembler Ring
// ============================================================================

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
            nack_sent: false,
            idr_requested: false,
            total_frame_len: 0,
        }
    }

    fn reset(&mut self, frame_seq: u32, data_shards: u16, parity_shards: u16, default_stride: usize) {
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

/// Zero-allocation 4-slot UDP video frame reassembler with automatic striped XOR FEC recovery
/// and RTT-adaptive NACK (`rtt < 4ms`) vs IDR (`rtt >= 4ms`) signaling.
pub struct UdpMediaReassembler {
    slots: [FrameSlot; REASSEMBLER_SLOTS],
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
            slot.try_recover_stripes();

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

// ============================================================================
// 5. Fixed 8-Frame O(1) Retransmit Ring (≤ 2 MiB pre-allocated)
// ============================================================================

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

// ============================================================================
// 6. 50Hz Delay-Gradient Congestion Controller
// ============================================================================

/// Control output produced by [`DelayGradientCC`] on each 50Hz [`FeedbackPacket`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CcDecision {
    pub target_bitrate_kbps: u32,
    pub fec_ratio: f32,
    pub pacing_us: u32,
}

/// 50Hz delay-gradient + loss congestion controller tuned for Gaming Mode (LAN 240Hz up to 80 Mbps
/// with 0% FEC overhead when clean, instant 15–25% striped FEC & 0.85x backoff under loss/queuing).
#[derive(Debug, Clone)]
pub struct DelayGradientCC {
    target_bitrate_kbps: u32,
    min_bitrate_kbps: u32,
    max_bitrate_kbps: u32,
    fec_ratio: f32,
    rtt_us: u64,
    loss_permille: u16,
    last_recv_delta_us: i32,
}

impl DelayGradientCC {
    /// Positive one-way delay gradient threshold (2 ms) indicating router queue build-up.
    pub const DELAY_GRADIENT_THRESHOLD_US: i32 = 2_000;
    /// Loss threshold (30‰ = 3%) triggering multiplicative bitrate decrease.
    pub const HIGH_LOSS_PERMILLE: u16 = 30;

    /// Create a controller bounded by `[min_kbps, max_kbps]` starting at `initial_kbps`.
    pub fn new(initial_kbps: u32, min_kbps: u32, max_kbps: u32) -> Self {
        let min_b = min_kbps.max(1_000);
        let max_b = max_kbps.max(min_b);
        let init_b = initial_kbps.clamp(min_b, max_b);
        Self {
            target_bitrate_kbps: init_b,
            min_bitrate_kbps: min_b,
            max_bitrate_kbps: max_b,
            fec_ratio: 0.0,
            rtt_us: 1_000,
            loss_permille: 0,
            last_recv_delta_us: 0,
        }
    }

    /// Process a 50Hz [`FeedbackPacket`] and freshly measured `rtt_us`, returning updated rate/FEC/pacing.
    pub fn on_feedback(&mut self, fb: &FeedbackPacket, rtt_us: u64) -> CcDecision {
        // EWMA RTT (7/8 old + 1/8 new) after initial sample.
        self.rtt_us = if self.rtt_us == 0 {
            rtt_us
        } else {
            (self.rtt_us * 7 + rtt_us) / 8
        };
        self.loss_permille = fb.loss_permille;
        self.last_recv_delta_us = fb.recv_delta_us;

        // 1. FEC ratio: 0.0 on lossless LAN; 0.15..=0.25 striped FEC on any loss.
        if fb.loss_permille == 0 {
            self.fec_ratio = 0.0;
        } else {
            // Smoothly scale from 0.15 (1..=10‰) up to 0.25 (>= 30‰).
            let extra = ((fb.loss_permille.saturating_sub(10)) as f32) * 0.005;
            self.fec_ratio = (0.15 + extra).clamp(0.15, 0.25);
        }

        // 2. Bitrate adaptation: multiplicative decrease on queue growth or heavy loss; gentle ramp when clean.
        if fb.recv_delta_us > Self::DELAY_GRADIENT_THRESHOLD_US
            || fb.loss_permille > Self::HIGH_LOSS_PERMILLE
        {
            let decreased = ((self.target_bitrate_kbps as f64) * 0.85).round() as u32;
            self.target_bitrate_kbps = decreased.clamp(self.min_bitrate_kbps, self.max_bitrate_kbps);
        } else if fb.loss_permille == 0 && fb.recv_delta_us <= Self::DELAY_GRADIENT_THRESHOLD_US {
            // Additive + gentle multiplicative ramp (+5% or +1000 kbps, whichever is larger).
            let step = (self.target_bitrate_kbps / 20).max(1_000);
            self.target_bitrate_kbps = self
                .target_bitrate_kbps
                .saturating_add(step)
                .clamp(self.min_bitrate_kbps, self.max_bitrate_kbps);
        }

        self.current_decision()
    }

    /// Current congestion control output without mutating state.
    pub fn current_decision(&self) -> CcDecision {
        CcDecision {
            target_bitrate_kbps: self.target_bitrate_kbps,
            fec_ratio: self.fec_ratio,
            pacing_us: Self::compute_pacing_us(self.target_bitrate_kbps),
        }
    }

    /// Smoothed RTT estimate in microseconds.
    pub fn rtt_us(&self) -> u64 {
        self.rtt_us
    }

    /// Latest reported loss in permille (`0..=1000`).
    pub fn loss_permille(&self) -> u16 {
        self.loss_permille
    }

    fn compute_pacing_us(bitrate_kbps: u32) -> u32 {
        // 1200-byte datagram = 9600 bits; time_us = 9600 * 1000 / bitrate_kbps.
        let us = (UDP_MAX_DATAGRAM_LEN as u64 * 8 * 1_000) / (bitrate_kbps.max(1) as u64);
        (us as u32).clamp(50, 5_000)
    }
}

// ============================================================================
// 7. Tuned UDP Socket, High-Resolution Pacer, and Encrypted Peer Probe
// ============================================================================

/// UDP socket tuned with best-effort 2 MiB `SO_SNDBUF` / `SO_RCVBUF` across Windows, Linux,
/// Android, and macOS without external C/FFI crates.
pub struct GamingUdpSocket {
    socket: UdpSocket,
}

impl GamingUdpSocket {
    /// Bind an IPv4 or IPv6 UDP socket and configure 2 MiB kernel send/receive buffers (best-effort).
    pub fn bind(addr: SocketAddr) -> Result<Self, CoreError> {
        let socket = UdpSocket::bind(addr)?;
        tune_udp_socket_buffers(&socket, GAMING_UDP_SOCKET_BUF_BYTES);
        Ok(Self { socket })
    }

    /// Borrow the underlying [`UdpSocket`].
    pub fn inner(&self) -> &UdpSocket {
        &self.socket
    }

    /// Consume the wrapper and return the underlying [`UdpSocket`].
    pub fn into_inner(self) -> UdpSocket {
        self.socket
    }

    pub fn local_addr(&self) -> Result<SocketAddr, CoreError> {
        Ok(self.socket.local_addr()?)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), CoreError> {
        Ok(self.socket.set_nonblocking(nonblocking)?)
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> Result<(), CoreError> {
        Ok(self.socket.set_read_timeout(dur)?)
    }

    pub fn send_to(&self, buf: &[u8], target: SocketAddr) -> Result<usize, CoreError> {
        Ok(self.socket.send_to(buf, target)?)
    }

    pub fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr), CoreError> {
        Ok(self.socket.recv_from(buf)?)
    }
}

#[cfg(target_os = "windows")]
fn tune_udp_socket_buffers(socket: &UdpSocket, size: i32) {
    use std::os::windows::io::AsRawSocket;

    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;

    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(
            s: usize,
            level: i32,
            optname: i32,
            optval: *const u8,
            optlen: i32,
        ) -> i32;
    }

    let raw = socket.as_raw_socket() as usize;
    let val_ptr = (&size as *const i32).cast::<u8>();
    let val_len = std::mem::size_of::<i32>() as i32;
    unsafe {
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, val_ptr, val_len);
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, val_ptr, val_len);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn tune_udp_socket_buffers(socket: &UdpSocket, size: i32) {
    use std::os::unix::io::AsRawFd;

    const SOL_SOCKET: i32 = 1;
    const SO_SNDBUF: i32 = 7;
    const SO_RCVBUF: i32 = 8;

    extern "C" {
        fn setsockopt(
            socket: i32,
            level: i32,
            name: i32,
            value: *const core::ffi::c_void,
            option_len: u32,
        ) -> i32;
    }

    let fd = socket.as_raw_fd();
    let val_ptr = (&size as *const i32).cast::<core::ffi::c_void>();
    let val_len = std::mem::size_of::<i32>() as u32;
    unsafe {
        let _ = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, val_ptr, val_len);
        let _ = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, val_ptr, val_len);
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
fn tune_udp_socket_buffers(socket: &UdpSocket, size: i32) {
    use std::os::unix::io::AsRawFd;

    const SOL_SOCKET: i32 = 0xFFFF;
    const SO_SNDBUF: i32 = 0x1001;
    const SO_RCVBUF: i32 = 0x1002;

    extern "C" {
        fn setsockopt(
            socket: i32,
            level: i32,
            name: i32,
            value: *const core::ffi::c_void,
            option_len: u32,
        ) -> i32;
    }

    let fd = socket.as_raw_fd();
    let val_ptr = (&size as *const i32).cast::<core::ffi::c_void>();
    let val_len = std::mem::size_of::<i32>() as u32;
    unsafe {
        let _ = setsockopt(fd, SOL_SOCKET, SO_SNDBUF, val_ptr, val_len);
        let _ = setsockopt(fd, SOL_SOCKET, SO_RCVBUF, val_ptr, val_len);
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
)))]
fn tune_udp_socket_buffers(_socket: &UdpSocket, _size: i32) {}

/// High-resolution packet & frame pacer.
///
/// On Windows 10 1803+, dynamically resolves `CreateWaitableTimerExW` with
/// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION (0x2)` from `kernel32.dll` (never mutates global timer
/// resolution via `timeBeginPeriod`). Cleanly falls back to `std::thread::sleep` elsewhere.
pub struct HighResPacer {
    #[cfg(target_os = "windows")]
    timer_handle: *mut core::ffi::c_void,
}

#[cfg(target_os = "windows")]
unsafe impl Send for HighResPacer {}

impl Default for HighResPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl HighResPacer {
    /// Construct a pacer (creates a reusable high-resolution waitable timer on Windows).
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self {
                timer_handle: create_windows_high_res_timer(),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {}
        }
    }

    /// Returns `true` if backed by the Windows high-resolution waitable timer.
    pub fn is_high_resolution(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            !self.timer_handle.is_null()
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    /// Sleep for approximately `us` microseconds with minimal CPU wakeup overhead.
    pub fn sleep_us(&self, us: u64) {
        if us == 0 {
            return;
        }
        #[cfg(target_os = "windows")]
        {
            if !self.timer_handle.is_null() && wait_windows_timer_us(self.timer_handle, us) {
                return;
            }
        }
        std::thread::sleep(Duration::from_micros(us));
    }

    /// Sleep until `deadline` if it is still in the future.
    pub fn sleep_until(&self, deadline: Instant) {
        let now = Instant::now();
        if deadline > now {
            self.sleep_us((deadline - now).as_micros() as u64);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for HighResPacer {
    fn drop(&mut self) {
        if !self.timer_handle.is_null() {
            #[link(name = "kernel32")]
            extern "system" {
                fn CloseHandle(hObject: *mut core::ffi::c_void) -> i32;
            }
            unsafe {
                let _ = CloseHandle(self.timer_handle);
            }
            self.timer_handle = core::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
fn create_windows_high_res_timer() -> *mut core::ffi::c_void {
    use core::ffi::c_void;

    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

    type CreateWaitableTimerExWFn = unsafe extern "system" fn(
        lp_timer_attributes: *const c_void,
        lp_timer_name: *const u16,
        dw_flags: u32,
        dw_desired_access: u32,
    ) -> *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleA(lpModuleName: *const u8) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *const c_void;
    }

    unsafe {
        let kernel32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        if kernel32.is_null() {
            return core::ptr::null_mut();
        }
        let proc = GetProcAddress(kernel32, b"CreateWaitableTimerExW\0".as_ptr());
        if proc.is_null() {
            return core::ptr::null_mut();
        }
        let create_fn: CreateWaitableTimerExWFn = core::mem::transmute(proc);
        create_fn(
            core::ptr::null(),
            core::ptr::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS,
        )
    }
}

#[cfg(target_os = "windows")]
fn wait_windows_timer_us(handle: *mut core::ffi::c_void, us: u64) -> bool {
    use core::ffi::c_void;

    const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetWaitableTimer(
            hTimer: *mut c_void,
            lpDueTime: *const i64,
            lPeriod: i32,
            pfnCompletionRoutine: *const c_void,
            lpArgToCompletionRoutine: *const c_void,
            fResume: i32,
        ) -> i32;
        fn WaitForSingleObject(hHandle: *mut c_void, dwMilliseconds: u32) -> u32;
    }

    // Negative value = relative interval in 100-nanosecond units (1 us = 10 × 100ns).
    let clamped_us = us.min((i64::MAX / 10) as u64) as i64;
    let due_time: i64 = -(clamped_us * 10);
    unsafe {
        if SetWaitableTimer(handle, &due_time, 0, core::ptr::null(), core::ptr::null(), 0) == 0 {
            return false;
        }
        WaitForSingleObject(handle, INFINITE) == 0
    }
}

/// Reply to an authenticated incoming [`UdpPacketType::ProbePing`] with an encrypted `ProbePong`.
pub fn handle_probe_ping(
    socket: &UdpSocket,
    from: SocketAddr,
    ping: ProbePacket,
    cipher_tx: &mut GamingCipher,
) -> Result<(), CoreError> {
    let mut tx_buf = [0u8; UDP_ENVELOPE_HEADER_LEN + UDP_PROBE_LEN + UDP_GCM_TAG_LEN];
    ping.encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])?;
    let n = cipher_tx.seal_in_place(
        UDP_MEDIA_MAGIC,
        UdpPacketType::ProbePong.as_u8(),
        &mut tx_buf,
        UDP_PROBE_LEN,
    )?;
    socket.send_to(&tx_buf[..n], from)?;
    Ok(())
}

/// Perform a bidirectional encrypted `ProbePing` / `ProbePong` reachability check against
/// `peer_addr` within `timeout_ms` (recommended `250ms`), returning measured RTT in microseconds.
///
/// While awaiting our own `ProbePong`, automatically replies to any incoming `ProbePing` from the
/// peer so both endpoints can call `probe_udp_peer` simultaneously.
pub fn probe_udp_peer(
    socket: &UdpSocket,
    peer_addr: SocketAddr,
    cipher_tx: &mut GamingCipher,
    cipher_rx: &mut GamingCipher,
    timeout_ms: u64,
) -> Result<u64, CoreError> {
    let orig_timeout = socket.read_timeout().ok().flatten();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));

    let nonce = rand::thread_rng().next_u64();
    let probe_start = Instant::now();
    let mut last_send = Instant::now() - Duration::from_secs(1);

    let mut tx_buf = [0u8; UDP_ENVELOPE_HEADER_LEN + UDP_PROBE_LEN + UDP_GCM_TAG_LEN];
    let mut rx_buf = [0u8; UDP_MAX_DATAGRAM_LEN];
    let mut result: Result<u64, CoreError> = Err(CoreError::Timeout(format!(
        "UDP peer probe to {peer_addr} timed out after {timeout_ms}ms"
    )));

    while Instant::now() < deadline {
        if last_send.elapsed() >= Duration::from_millis(30) {
            let ping = ProbePacket {
                nonce,
                sent_us: probe_start.elapsed().as_micros() as u64,
            };
            ping.encode_into(&mut tx_buf[UDP_ENVELOPE_HEADER_LEN..])?;
            let n = cipher_tx.seal_in_place(
                UDP_MEDIA_MAGIC,
                UdpPacketType::ProbePing.as_u8(),
                &mut tx_buf,
                UDP_PROBE_LEN,
            )?;
            let _ = socket.send_to(&tx_buf[..n], peer_addr);
            last_send = Instant::now();
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let slice_timeout = remaining.min(Duration::from_millis(25));
        let _ = socket.set_read_timeout(Some(slice_timeout));

        match socket.recv_from(&mut rx_buf) {
            Ok((n, from)) => {
                if let Ok((hdr, pt_len)) = cipher_rx.open_in_place(&mut rx_buf, n) {
                    if hdr.magic != UDP_MEDIA_MAGIC || pt_len < UDP_PROBE_LEN {
                        continue;
                    }
                    let pt = &rx_buf[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + pt_len];
                    if hdr.packet_type == UdpPacketType::ProbePing.as_u8() {
                        if let Ok(ping) = ProbePacket::decode(pt) {
                            let _ = handle_probe_ping(socket, from, ping, cipher_tx);
                        }
                    } else if hdr.packet_type == UdpPacketType::ProbePong.as_u8() {
                        if let Ok(pong) = ProbePacket::decode(pt) {
                            if pong.nonce == nonce {
                                let now_us = probe_start.elapsed().as_micros() as u64;
                                let rtt_us = now_us.saturating_sub(pong.sent_us);
                                // Best-effort non-blocking drain in case peer's ProbePing is queued right behind Pong.
                                let _ = socket.set_read_timeout(Some(Duration::from_millis(1)));
                                if let Ok((n2, from2)) = socket.recv_from(&mut rx_buf) {
                                    if let Ok((h2, pt2_len)) = cipher_rx.open_in_place(&mut rx_buf, n2)
                                    {
                                        if h2.magic == UDP_MEDIA_MAGIC
                                            && h2.packet_type == UdpPacketType::ProbePing.as_u8()
                                            && pt2_len >= UDP_PROBE_LEN
                                        {
                                            let p2 = &rx_buf[UDP_ENVELOPE_HEADER_LEN
                                                ..UDP_ENVELOPE_HEADER_LEN + pt2_len];
                                            if let Ok(ping2) = ProbePacket::decode(p2) {
                                                let _ = handle_probe_ping(
                                                    socket, from2, ping2, cipher_tx,
                                                );
                                            }
                                        }
                                    }
                                }
                                result = Ok(rtt_us);
                                break;
                            }
                        }
                    }
                }
            }
            Err(e)
                if e.kind() == ErrorKind::WouldBlock
                    || e.kind() == ErrorKind::TimedOut
                    || e.kind() == ErrorKind::Interrupted
                    || e.kind() == ErrorKind::ConnectionReset =>
            {
                continue;
            }
            Err(e) => {
                result = Err(CoreError::Io(e));
                break;
            }
        }
    }

    let _ = socket.set_read_timeout(orig_timeout);
    result
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use w2w_proto::{VideoCodec, FRAME_FLAG_GAMING_MODE, FRAME_FLAG_KEYFRAME};

    fn to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    #[test]
    fn deterministic_ecdh_and_hkdf_cross_platform_test_vector() {
        // Deterministic P-256 scalar test keys:
        // host_secret = 0x00..01, ctrl_secret = 0x00..02
        let mut host_scalar = [0u8; 32];
        host_scalar[31] = 1;
        let mut ctrl_scalar = [0u8; 32];
        ctrl_scalar[31] = 2;

        let host_kp = GamingKeypair::from_secret_bytes(&host_scalar).unwrap();
        let ctrl_kp = GamingKeypair::from_secret_bytes(&ctrl_scalar).unwrap();

        let host_pub = host_kp.public_key_sec1();
        let ctrl_pub = ctrl_kp.public_key_sec1();
        assert_eq!(host_pub[0], 0x04);
        assert_eq!(ctrl_pub[0], 0x04);

        // Verify base64 roundtrip
        assert_eq!(
            decode_pubkey_sec1_b64(&host_kp.public_key_sec1_b64()).unwrap(),
            host_pub
        );
        assert_eq!(
            decode_pubkey_sec1_b64(&ctrl_kp.public_key_sec1_b64()).unwrap(),
            ctrl_pub
        );

        // Both sides derive identical 32-byte ECDH shared secret
        let shared_host = host_kp.diffie_hellman(&ctrl_pub).unwrap();
        let shared_ctrl = ctrl_kp.diffie_hellman(&host_pub).unwrap();
        assert_eq!(shared_host, shared_ctrl);

        // Verify exact known P-256 ECDH(1, 2*G) = 2*G x-coordinate
        // (2*G).x = 7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978
        assert_eq!(
            to_hex(&shared_host),
            "7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978"
        );

        // Derive 40-byte HKDF-SHA256 key block with sas_code = "4829"
        let keys = derive_gaming_keys(&shared_host, "4829", &host_pub, &ctrl_pub);
        let mut okm = [0u8; 40];
        okm[0..16].copy_from_slice(&keys.host_to_ctrl_key);
        okm[16..20].copy_from_slice(&keys.host_to_ctrl_salt);
        okm[20..36].copy_from_slice(&keys.ctrl_to_host_key);
        okm[36..40].copy_from_slice(&keys.ctrl_to_host_salt);

        // Verify exact HKDF-SHA256 output against an independent RFC 5869 manual HMAC-SHA256 calculation!
        use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
        type HmacSha256 = Hmac<Sha256>;
        let salt = b"w2w-gaming-v1:4829";
        let mut info = Vec::new();
        info.extend_from_slice(b"w2w-udp-keys-v1");
        info.extend_from_slice(&host_pub);
        info.extend_from_slice(&ctrl_pub);

        let mut ext = <HmacSha256 as HmacKeyInit>::new_from_slice(salt).unwrap();
        ext.update(&shared_host);
        let prk = ext.finalize().into_bytes();

        let mut t1_mac = <HmacSha256 as HmacKeyInit>::new_from_slice(&prk).unwrap();
        t1_mac.update(&info);
        t1_mac.update(&[0x01]);
        let t1 = t1_mac.finalize().into_bytes();

        let mut t2_mac = <HmacSha256 as HmacKeyInit>::new_from_slice(&prk).unwrap();
        t2_mac.update(&t1);
        t2_mac.update(&info);
        t2_mac.update(&[0x02]);
        let t2 = t2_mac.finalize().into_bytes();

        let mut expected_okm = [0u8; 40];
        expected_okm[0..32].copy_from_slice(&t1);
        expected_okm[32..40].copy_from_slice(&t2[0..8]);
        assert_eq!(okm, expected_okm);

        // Lock exact cross-platform vector (shared with Android Kotlin unit tests):
        assert_eq!(
            to_hex(&host_pub),
            "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
        );
        assert_eq!(
            to_hex(&ctrl_pub),
            "047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc4766997807775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1"
        );
        assert_eq!(
            to_hex(&okm),
            "8d0484efe5112d66ac13ee30e207c8e6a933384a6dc659cc39c1eece43f0868095eaf4566fa796b7"
        );

        // Changing SAS code MUST produce completely different keys
        let keys_other_sas = derive_gaming_keys(&shared_host, "9999", &host_pub, &ctrl_pub);
        assert_ne!(keys.host_to_ctrl_key, keys_other_sas.host_to_ctrl_key);

        // Ephemeral random keypairs also agree cleanly
        let e1 = GamingKeypair::generate();
        let e2 = GamingKeypair::generate();
        let (s1, _) = e1.diffie_hellman_b64(&e2.public_key_sec1_b64()).unwrap();
        let (s2, _) = e2.diffie_hellman_b64(&e1.public_key_sec1_b64()).unwrap();
        assert_eq!(s1, s2);
    }

    #[test]
    fn gaming_cipher_seal_open_tamper_and_replay_rejection() {
        let key = [0x42u8; 16];
        let salt = [0x11, 0x22, 0x33, 0x44];
        let mut tx = GamingCipher::new(key, salt);
        let mut rx = GamingCipher::new(key, salt);

        let plaintext = b"hello 240hz gaming mode payload!";
        let mut buf = [0u8; 256];
        buf[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + plaintext.len()]
            .copy_from_slice(plaintext);

        let wire_len = tx
            .seal_in_place(
                UDP_MEDIA_MAGIC,
                UdpPacketType::MediaData.as_u8(),
                &mut buf,
                plaintext.len(),
            )
            .unwrap();
        assert_eq!(
            wire_len,
            UDP_ENVELOPE_HEADER_LEN + plaintext.len() + UDP_GCM_TAG_LEN
        );

        let mut wire_copy = [0u8; 256];
        wire_copy[..wire_len].copy_from_slice(&buf[..wire_len]);

        // 1. Tampering ciphertext must fail WITHOUT advancing replay state
        let mut tampered = wire_copy;
        tampered[UDP_ENVELOPE_HEADER_LEN] ^= 0x01;
        assert!(rx.open_in_place(&mut tampered, wire_len).is_err());
        assert_eq!(rx.highest_rx_seq(), None);

        // 2. Tampering AAD header must also fail
        let mut tampered_aad = wire_copy;
        tampered_aad[3] ^= 0x01;
        assert!(rx.open_in_place(&mut tampered_aad, wire_len).is_err());
        assert_eq!(rx.highest_rx_seq(), None);

        // 3. Valid open succeeds
        let mut valid = wire_copy;
        let (hdr, pt_len) = rx.open_in_place(&mut valid, wire_len).unwrap();
        assert_eq!(hdr.magic, UDP_MEDIA_MAGIC);
        assert_eq!(hdr.packet_seq, 1);
        assert_eq!(pt_len, plaintext.len());
        assert_eq!(
            &valid[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + pt_len],
            plaintext
        );

        // 4. Exact duplicate replay MUST be rejected
        let mut dup = wire_copy;
        assert!(rx.open_in_place(&mut dup, wire_len).is_err());

        // 5. Out-of-order within 64-packet window succeeds, older than 64 fails
        let mut pkts: Vec<([u8; 64], usize)> = Vec::new();
        for _ in 0..70 {
            let mut b = [0u8; 64];
            b[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + 4].copy_from_slice(b"ping");
            let len = tx
                .seal_in_place(UDP_MEDIA_MAGIC, UdpPacketType::Feedback.as_u8(), &mut b, 4)
                .unwrap();
            pkts.push((b, len));
        }
        // Deliver latest packet (seq 71) first
        let (mut last_b, last_len) = pkts[69];
        assert!(rx.open_in_place(&mut last_b, last_len).is_ok());
        assert_eq!(rx.highest_rx_seq(), Some(71));

        // Packet seq 10 (diff = 61 < 64) still accepted out-of-order
        let (mut in_win_b, in_win_len) = pkts[8]; // seq 10
        assert!(rx.open_in_place(&mut in_win_b, in_win_len).is_ok());
        // Replay of seq 10 rejected
        let (mut in_win_dup, _) = pkts[8];
        assert!(rx.open_in_place(&mut in_win_dup, in_win_len).is_err());

        // Packet seq 2 (diff = 69 >= 64) rejected as too old
        let (mut stale_b, stale_len) = pkts[0]; // seq 2
        assert!(rx.open_in_place(&mut stale_b, stale_len).is_err());
    }

    #[test]
    fn striped_xor_fec_recovers_single_last_and_burst_loss() {
        // Non-multiple length: 12 shards with stride 100, last shard = 37 bytes -> total 1137 bytes
        let stride = 100usize;
        let frame_len = 11 * stride + 37;
        let frame: Vec<u8> = (0..frame_len).map(|i| ((i * 73 + 19) % 251) as u8).collect();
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
        assert_eq!(r1.frame_bytes(completed.unwrap()).unwrap(), frame.as_slice());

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
        fn make<'a>(
            stride: usize,
            seq: u32,
            data: &'a [u8],
            idx: u16,
            total: u16,
        ) -> (MediaDataHeader, &'a [u8]) {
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
        assert_eq!(reasm.push_data_shard(&f2_h0, f2_s0), ReassemblyAction::Pending);
        assert_eq!(reasm.push_data_shard(&f2_h2, f2_s2), ReassemblyAction::Pending);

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
        assert_eq!(reasm.push_data_shard(&f4_h0, f4_s0), ReassemblyAction::RequestIdr);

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

    #[test]
    fn delay_gradient_cc_ramps_on_clean_lan_and_backs_off_on_congestion() {
        let mut cc = DelayGradientCC::new(20_000, 4_000, 80_000);

        // Clean LAN: 0% loss, low delay gradient -> fec_ratio = 0.0, bitrate ramps toward 80 Mbps
        let clean_fb = FeedbackPacket {
            last_frame_seq: 1,
            echoed_ts_us: 1000,
            recv_delta_us: 100,
            loss_permille: 0,
            recv_bitrate_kbps: 20_000,
            flags: 0,
        };
        let d1 = cc.on_feedback(&clean_fb, 800);
        assert_eq!(d1.fec_ratio, 0.0);
        assert!(d1.target_bitrate_kbps > 20_000);

        for _ in 0..40 {
            cc.on_feedback(&clean_fb, 800);
        }
        let d_max = cc.current_decision();
        assert_eq!(d_max.target_bitrate_kbps, 80_000);
        assert_eq!(d_max.fec_ratio, 0.0);

        // Congestion spike: positive delay gradient > 2000us + 15 permille loss -> FEC 0.15..=0.25 & 0.85x backoff
        let congested_fb = FeedbackPacket {
            last_frame_seq: 50,
            echoed_ts_us: 50_000,
            recv_delta_us: 3_500,
            loss_permille: 15,
            recv_bitrate_kbps: 50_000,
            flags: 0,
        };
        let d_cong = cc.on_feedback(&congested_fb, 5_000);
        assert!((0.15..=0.25).contains(&d_cong.fec_ratio));
        assert_eq!(d_cong.target_bitrate_kbps, 68_000); // 80_000 * 0.85

        // Sustained heavy loss clamps cleanly to min_bitrate_kbps (4000)
        let heavy_loss_fb = FeedbackPacket {
            loss_permille: 50,
            recv_delta_us: 500,
            ..congested_fb
        };
        for _ in 0..30 {
            cc.on_feedback(&heavy_loss_fb, 8_000);
        }
        let d_min = cc.current_decision();
        assert_eq!(d_min.target_bitrate_kbps, 4_000);
        assert!((0.15..=0.25).contains(&d_min.fec_ratio));
    }

    #[test]
    fn localhost_udp_probe_bidirectional_roundtrip_and_high_res_pacer() {
        let host_kp = GamingKeypair::generate();
        let ctrl_kp = GamingKeypair::generate();
        let shared = host_kp.diffie_hellman(&ctrl_kp.public_key_sec1()).unwrap();
        let keys = derive_gaming_keys(
            &shared,
            "1234",
            &host_kp.public_key_sec1(),
            &ctrl_kp.public_key_sec1(),
        );
        let (mut host_tx, mut host_rx) = keys.host_ciphers();
        let (mut ctrl_tx, mut ctrl_rx) = keys.controller_ciphers();

        let host_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let ctrl_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let host_addr = host_sock.local_addr().unwrap();
        let ctrl_addr = ctrl_sock.local_addr().unwrap();

        let host_thread = thread::spawn(move || {
            probe_udp_peer(
                host_sock.inner(),
                ctrl_addr,
                &mut host_tx,
                &mut host_rx,
                250,
            )
        });
        let ctrl_rtt = probe_udp_peer(
            ctrl_sock.inner(),
            host_addr,
            &mut ctrl_tx,
            &mut ctrl_rx,
            250,
        )
        .expect("controller probe_udp_peer should succeed");
        let host_rtt = host_thread
            .join()
            .unwrap()
            .expect("host probe_udp_peer should succeed");

        assert!(ctrl_rtt < 250_000);
        assert!(host_rtt < 250_000);

        // Smoke test HighResPacer (1ms sleep without panicking)
        let pacer = HighResPacer::new();
        pacer.sleep_us(1_000);
    }
}

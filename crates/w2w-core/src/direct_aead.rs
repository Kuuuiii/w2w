//! DirectStream TCP `"WE"` 1-RTT AEAD framing, P-256 ECDH + HKDF-SHA256 key schedule,
//! 32 KiB chunked record cipher with Control/Audio mid-frame preemption, and DoS rate limiting.
//!
//! # Wire Contract (Byte-Identical with Android Kotlin)
//! - **89-byte Hello (`WeHello`)**:
//!   `b"WE"(2) | ver=1(1) | flags(1: bit0=SENDER_IS_HOST) | caps_be(4) | pub_sec1(65) | nonce(16)`
//! - **Transcript (32B)**:
//!   `SHA256(b"w2w-tcp-we-v1:" || host_caps_be(4) || ctrl_caps_be(4) || host_pub(65) || ctrl_pub(65) || ctrl_nonce(16) || host_nonce(16))`
//! - **SAS-4**: `format!("{:04}", u32::from_be_bytes(transcript[0..4]) % 10_000)`
//! - **OKM (40B)**:
//!   `HKDF-SHA256(ikm=ecdh_x32, salt=b"w2w-tcp-aead-v1:" || transcript, info=b"w2w-tcp-keys-v1")`:
//!   `[0..16] host_to_ctrl_key | [16..20] host_to_ctrl_salt | [20..36] ctrl_to_host_key | [36..40] ctrl_to_host_salt`
//! - **Record Header (8B AAD)**:
//!   `b"WE"(2) | rec_type(1: 1=Control, 2=Media, 3=Audio) | rec_flags(1: bit0=MORE_FRAGMENTS) | pt_len_be(2, 1..=32768) | reserved(2=0)`
//! - **Nonce (12B)**: `salt4 || seq_u64_be` (strictly monotonic per direction starting at `0`, checked against `u64::MAX` overflow).
//! - **Record Wire**: `8B header || ciphertext(pt_len) || 16B AES-128-GCM tag`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use hkdf::Hkdf;
use p256::PublicKey;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::CoreError;
use crate::gaming_udp::GamingKeypair;

/// 2-byte wire magic for DirectStream TCP AEAD handshakes and records (`"WE"`).
pub const WE_MAGIC: [u8; 2] = *b"WE";

/// Current DirectStream TCP AEAD protocol version (`1`).
pub const WE_VERSION: u8 = 1;

/// Exact byte length of [`WeHello`] (`2 + 1 + 1 + 4 + 65 + 16 = 89`).
pub const WE_HELLO_LEN: usize = 89;

/// [`WeHello::flags`] bit 0: set when the sender is the Host, clear when Controller.
pub const WE_HELLO_FLAG_SENDER_IS_HOST: u8 = 0x01;

/// Exact byte length of [`WeRecordHeader`] (authenticated as AES-128-GCM AAD).
pub const WE_RECORD_HEADER_LEN: usize = 8;

/// AES-128-GCM authentication tag length in bytes.
pub const WE_GCM_TAG_LEN: usize = 16;

/// Maximum plaintext bytes carried in a single `"WE"` AEAD record (`32 KiB`).
pub const WE_MAX_RECORD_PLAINTEXT: usize = 32_768;

/// Maximum reassembled frame size permitted by [`WeReassembler`] (`32 MiB`).
pub const WE_MAX_REASSEMBLED_FRAME: usize = 32 * 1024 * 1024;

/// Maximum reassembled Control payload size (`1 MiB`).
pub const WE_MAX_REASSEMBLED_CONTROL: usize = 1024 * 1024;

/// Maximum reassembled Audio payload size (`64 KiB`).
pub const WE_MAX_REASSEMBLED_AUDIO: usize = 64 * 1024;

/// [`WeRecordHeader::rec_flags`] bit 0: additional fragment record(s) follow for this message.
pub const WE_REC_FLAG_MORE_FRAGMENTS: u8 = 0x01;

/// Maximum time allowed to complete the 1-RTT `"WE"` Hello exchange.
pub const WE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum simultaneous unauthenticated `"WE"` handshakes allowed on a Host listener.
pub const WE_MAX_UNAUTH_CONCURRENT: usize = 4;

/// Consecutive authentication failures from a single IP before activating cooldown.
pub const WE_MAX_CONSECUTIVE_FAILS: u32 = 3;

/// Per-IP cooldown duration after [`WE_MAX_CONSECUTIVE_FAILS`] consecutive auth failures.
pub const WE_FAIL_COOLDOWN: Duration = Duration::from_secs(30);

const WE_TRANSCRIPT_PREFIX: &[u8] = b"w2w-tcp-we-v1:";
const WE_HKDF_SALT_PREFIX: &[u8] = b"w2w-tcp-aead-v1:";
const WE_HKDF_INFO: &[u8] = b"w2w-tcp-keys-v1";

/// Endpoint role in a DirectStream `"WE"` 1-RTT AEAD handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeRole {
    Host,
    Controller,
}

/// Logical channel carried inside a `"WE"` AEAD record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WeRecordType {
    Control = 1,
    Media = 2,
    Audio = 3,
}

impl WeRecordType {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for WeRecordType {
    type Error = CoreError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Control),
            2 => Ok(Self::Media),
            3 => Ok(Self::Audio),
            other => Err(CoreError::Crypto(format!(
                "unknown WE record type: {other}"
            ))),
        }
    }
}

/// 89-byte 1-RTT handshake Hello exchanged symmetrically by Host and Controller over TCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeHello {
    pub version: u8,
    pub flags: u8,
    pub caps: u32,
    pub pub_sec1: [u8; 65],
    pub nonce: [u8; 16],
}

impl WeHello {
    /// Construct a [`WeHello`] with an explicit 16-byte nonce (useful for deterministic vectors).
    pub fn new(role: WeRole, caps: u32, pub_sec1: [u8; 65], nonce: [u8; 16]) -> Self {
        let flags = match role {
            WeRole::Host => WE_HELLO_FLAG_SENDER_IS_HOST,
            WeRole::Controller => 0,
        };
        Self {
            version: WE_VERSION,
            flags,
            caps,
            pub_sec1,
            nonce,
        }
    }

    /// Construct a [`WeHello`] using OS cryptographic randomness for the 16-byte nonce.
    pub fn generate(role: WeRole, caps: u32, keypair: &GamingKeypair) -> Self {
        let mut nonce = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce);
        Self::new(role, caps, keypair.public_key_sec1(), nonce)
    }

    /// Role declared in `flags` bit 0 (`WE_HELLO_FLAG_SENDER_IS_HOST`).
    pub const fn role(&self) -> WeRole {
        if (self.flags & WE_HELLO_FLAG_SENDER_IS_HOST) != 0 {
            WeRole::Host
        } else {
            WeRole::Controller
        }
    }

    /// Serialize into exact 89-byte big-endian wire representation.
    pub fn encode(&self) -> [u8; WE_HELLO_LEN] {
        let mut out = [0u8; WE_HELLO_LEN];
        out[0..2].copy_from_slice(&WE_MAGIC);
        out[2] = self.version;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.caps.to_be_bytes());
        out[8..73].copy_from_slice(&self.pub_sec1);
        out[73..89].copy_from_slice(&self.nonce);
        out
    }

    /// Parse and validate an 89-byte [`WeHello`], including P-256 curve point validation.
    pub fn decode(src: &[u8]) -> Result<Self, CoreError> {
        if src.len() < WE_HELLO_LEN {
            return Err(CoreError::Crypto(format!(
                "WE Hello too short: need {WE_HELLO_LEN}, got {}",
                src.len()
            )));
        }
        if src[0..2] != WE_MAGIC {
            return Err(CoreError::Crypto(format!(
                "invalid WE Hello magic: {:?}",
                &src[0..2]
            )));
        }
        let version = src[2];
        if version != WE_VERSION {
            return Err(CoreError::Crypto(format!(
                "unsupported WE Hello version: {version}"
            )));
        }
        let flags = src[3];
        let caps = u32::from_be_bytes([src[4], src[5], src[6], src[7]]);
        let mut pub_sec1 = [0u8; 65];
        pub_sec1.copy_from_slice(&src[8..73]);
        if pub_sec1[0] != 0x04 {
            return Err(CoreError::Crypto(
                "WE Hello public key must be 65-byte uncompressed SEC1 (0x04 prefix)".into(),
            ));
        }
        // Validate curve membership immediately to reject invalid-point attacks.
        PublicKey::from_sec1_bytes(&pub_sec1)
            .map_err(|e| CoreError::Crypto(format!("invalid P-256 public key in WE Hello: {e}")))?;
        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(&src[73..89]);

        Ok(Self {
            version,
            flags,
            caps,
            pub_sec1,
            nonce,
        })
    }
}

/// Compute the 32-byte SHA-256 handshake transcript binding both roles, capabilities, public keys,
/// and nonces:
/// `SHA256(b"w2w-tcp-we-v1:" || host_caps_be(4) || ctrl_caps_be(4) || host_pub(65) || ctrl_pub(65) || ctrl_nonce(16) || host_nonce(16))`.
pub fn compute_we_transcript(
    host_hello: &WeHello,
    ctrl_hello: &WeHello,
) -> Result<[u8; 32], CoreError> {
    if host_hello.role() != WeRole::Host || ctrl_hello.role() != WeRole::Controller {
        return Err(CoreError::Crypto(
            "WE role confusion: expected (Host, Controller) Hello pair".into(),
        ));
    }
    let mut hasher = Sha256::new();
    hasher.update(WE_TRANSCRIPT_PREFIX);
    hasher.update(host_hello.caps.to_be_bytes());
    hasher.update(ctrl_hello.caps.to_be_bytes());
    hasher.update(host_hello.pub_sec1);
    hasher.update(ctrl_hello.pub_sec1);
    hasher.update(ctrl_hello.nonce);
    hasher.update(host_hello.nonce);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

/// Derive the human-verifiable 4-digit SAS code from the 32-byte `"WE"` transcript.
pub fn compute_we_sas(transcript: &[u8; 32]) -> String {
    let n = u32::from_be_bytes([transcript[0], transcript[1], transcript[2], transcript[3]]);
    format!("{:04}", n % 10_000)
}

/// Bidirectional AES-128-GCM session keys, salts, transcript hash, and 4-digit SAS code derived
/// from a `"WE"` 1-RTT P-256 ECDH handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeSessionKeys {
    pub host_to_ctrl_key: [u8; 16],
    pub host_to_ctrl_salt: [u8; 4],
    pub ctrl_to_host_key: [u8; 16],
    pub ctrl_to_host_salt: [u8; 4],
    pub transcript: [u8; 32],
    pub sas_code: String,
}

impl WeSessionKeys {
    /// Derive session keys from raw 32-byte P-256 ECDH X-coordinate and both Hello messages.
    pub fn derive(
        ecdh_x32: &[u8; 32],
        host_hello: &WeHello,
        ctrl_hello: &WeHello,
    ) -> Result<Self, CoreError> {
        let transcript = compute_we_transcript(host_hello, ctrl_hello)?;
        let sas_code = compute_we_sas(&transcript);

        let mut salt = [0u8; 16 + 32];
        salt[0..16].copy_from_slice(WE_HKDF_SALT_PREFIX);
        salt[16..48].copy_from_slice(&transcript);

        let hk = Hkdf::<Sha256>::new(Some(&salt), ecdh_x32);
        let mut okm = [0u8; 40];
        hk.expand(WE_HKDF_INFO, &mut okm)
            .expect("40-byte HKDF-SHA256 output is always valid");

        let mut host_to_ctrl_key = [0u8; 16];
        let mut host_to_ctrl_salt = [0u8; 4];
        let mut ctrl_to_host_key = [0u8; 16];
        let mut ctrl_to_host_salt = [0u8; 4];

        host_to_ctrl_key.copy_from_slice(&okm[0..16]);
        host_to_ctrl_salt.copy_from_slice(&okm[16..20]);
        ctrl_to_host_key.copy_from_slice(&okm[20..36]);
        ctrl_to_host_salt.copy_from_slice(&okm[36..40]);

        Ok(Self {
            host_to_ctrl_key,
            host_to_ctrl_salt,
            ctrl_to_host_key,
            ctrl_to_host_salt,
            transcript,
            sas_code,
        })
    }

    /// Complete a 1-RTT `"WE"` handshake for `local_role`, rejecting role confusion
    /// (e.g. `Host` vs `Host` or `Controller` vs `Controller`).
    pub fn derive_from_handshake(
        local_role: WeRole,
        local_kp: &GamingKeypair,
        local_hello: &WeHello,
        peer_hello: &WeHello,
    ) -> Result<Self, CoreError> {
        if local_hello.role() != local_role {
            return Err(CoreError::Crypto(
                "WE local_hello role flag does not match local_role".into(),
            ));
        }
        if peer_hello.role() == local_role {
            return Err(CoreError::Crypto(format!(
                "WE role confusion rejected: both peers advertised {:?}",
                local_role
            )));
        }
        let shared = local_kp.diffie_hellman(&peer_hello.pub_sec1)?;
        match local_role {
            WeRole::Host => Self::derive(&shared, local_hello, peer_hello),
            WeRole::Controller => Self::derive(&shared, peer_hello, local_hello),
        }
    }

    /// Construct a directional [`WeCipher`] for `role`.
    pub fn to_cipher(&self, role: WeRole) -> WeCipher {
        match role {
            WeRole::Host => WeCipher::new(
                self.host_to_ctrl_key,
                self.host_to_ctrl_salt,
                self.ctrl_to_host_key,
                self.ctrl_to_host_salt,
            ),
            WeRole::Controller => WeCipher::new(
                self.ctrl_to_host_key,
                self.ctrl_to_host_salt,
                self.host_to_ctrl_key,
                self.host_to_ctrl_salt,
            ),
        }
    }
}

/// 8-byte `"WE"` AEAD record header (authenticated verbatim as AES-128-GCM AAD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeRecordHeader {
    pub rec_type: WeRecordType,
    pub rec_flags: u8,
    pub pt_len: u16,
    pub reserved: u16,
}

impl WeRecordHeader {
    /// True if `MORE_FRAGMENTS` (bit 0) is set.
    pub const fn more_fragments(&self) -> bool {
        (self.rec_flags & WE_REC_FLAG_MORE_FRAGMENTS) != 0
    }

    /// Validate record header bounds (`1 <= pt_len <= 32768`, `reserved == 0`).
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.pt_len == 0 || (self.pt_len as usize) > WE_MAX_RECORD_PLAINTEXT {
            return Err(CoreError::Crypto(format!(
                "WE record pt_len {} out of 1..={WE_MAX_RECORD_PLAINTEXT} range",
                self.pt_len
            )));
        }
        if self.reserved != 0 {
            return Err(CoreError::Crypto(format!(
                "WE record reserved field must be 0, got 0x{:04x}",
                self.reserved
            )));
        }
        Ok(())
    }

    /// Encode header into exact 8-byte big-endian AAD slice.
    pub fn encode(&self) -> Result<[u8; WE_RECORD_HEADER_LEN], CoreError> {
        self.validate()?;
        let mut out = [0u8; WE_RECORD_HEADER_LEN];
        out[0..2].copy_from_slice(&WE_MAGIC);
        out[2] = self.rec_type.as_u8();
        out[3] = self.rec_flags;
        out[4..6].copy_from_slice(&self.pt_len.to_be_bytes());
        out[6..8].copy_from_slice(&self.reserved.to_be_bytes());
        Ok(out)
    }

    /// Decode and validate an 8-byte big-endian record header.
    pub fn decode(src: &[u8]) -> Result<Self, CoreError> {
        if src.len() < WE_RECORD_HEADER_LEN {
            return Err(CoreError::Crypto(format!(
                "WE record header too short: need {WE_RECORD_HEADER_LEN}, got {}",
                src.len()
            )));
        }
        if src[0..2] != WE_MAGIC {
            return Err(CoreError::Crypto(format!(
                "invalid WE record magic: {:?}",
                &src[0..2]
            )));
        }
        let rec_type = WeRecordType::try_from(src[2])?;
        let rec_flags = src[3];
        let pt_len = u16::from_be_bytes([src[4], src[5]]);
        let reserved = u16::from_be_bytes([src[6], src[7]]);
        let hdr = Self {
            rec_type,
            rec_flags,
            pt_len,
            reserved,
        };
        hdr.validate()?;
        Ok(hdr)
    }
}

/// Bidirectional AES-128-GCM TCP record cipher with strictly monotonic 64-bit sequence numbers
/// (starting at `0`, checked against `u64::MAX` overflow).
pub struct WeCipher {
    tx_cipher: Aes128Gcm,
    tx_salt: [u8; 4],
    tx_seq: u64,
    rx_cipher: Aes128Gcm,
    rx_salt: [u8; 4],
    rx_seq: u64,
}

impl std::fmt::Debug for WeCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeCipher")
            .field("tx_seq", &self.tx_seq)
            .field("rx_seq", &self.rx_seq)
            .finish_non_exhaustive()
    }
}

impl WeCipher {
    /// Create a directional cipher pair from TX and RX AES-128 keys and 4-byte nonce salts.
    pub fn new(tx_key: [u8; 16], tx_salt: [u8; 4], rx_key: [u8; 16], rx_salt: [u8; 4]) -> Self {
        Self {
            tx_cipher: Aes128Gcm::new(&tx_key.into()),
            tx_salt,
            tx_seq: 0,
            rx_cipher: Aes128Gcm::new(&rx_key.into()),
            rx_salt,
            rx_seq: 0,
        }
    }

    /// Next transmit sequence number (`0, 1, 2, ...`).
    pub fn tx_seq(&self) -> u64 {
        self.tx_seq
    }

    /// Next expected receive sequence number (`0, 1, 2, ...`).
    pub fn rx_seq(&self) -> u64 {
        self.rx_seq
    }

    fn make_nonce(salt: &[u8; 4], seq: u64) -> Nonce<aes_gcm::aes::cipher::consts::U12> {
        let mut iv = [0u8; 12];
        iv[0..4].copy_from_slice(salt);
        iv[4..12].copy_from_slice(&seq.to_be_bytes());
        Nonce::from(iv)
    }

    /// Seal a single record (`1 <= plaintext.len() <= 32768`) into `dst`, returning wire length
    /// `8 + plaintext.len() + 16`.
    pub fn seal_record_into(
        &mut self,
        rec_type: WeRecordType,
        more_fragments: bool,
        plaintext: &[u8],
        dst: &mut [u8],
    ) -> Result<usize, CoreError> {
        if plaintext.is_empty() || plaintext.len() > WE_MAX_RECORD_PLAINTEXT {
            return Err(CoreError::Crypto(format!(
                "WE seal plaintext len {} out of 1..={WE_MAX_RECORD_PLAINTEXT} range",
                plaintext.len()
            )));
        }
        let wire_len = WE_RECORD_HEADER_LEN + plaintext.len() + WE_GCM_TAG_LEN;
        if dst.len() < wire_len {
            return Err(CoreError::Crypto(format!(
                "WE seal dst too small: need {wire_len}, got {}",
                dst.len()
            )));
        }
        let seq = self.tx_seq;
        let next_seq = seq
            .checked_add(1)
            .ok_or_else(|| CoreError::Crypto("WE tx_seq exhausted at u64::MAX".into()))?;

        let hdr = WeRecordHeader {
            rec_type,
            rec_flags: if more_fragments {
                WE_REC_FLAG_MORE_FRAGMENTS
            } else {
                0
            },
            pt_len: plaintext.len() as u16,
            reserved: 0,
        };
        let aad = hdr.encode()?;
        dst[..WE_RECORD_HEADER_LEN].copy_from_slice(&aad);
        dst[WE_RECORD_HEADER_LEN..WE_RECORD_HEADER_LEN + plaintext.len()]
            .copy_from_slice(plaintext);

        let nonce = Self::make_nonce(&self.tx_salt, seq);
        let payload_slice = &mut dst[WE_RECORD_HEADER_LEN..WE_RECORD_HEADER_LEN + plaintext.len()];
        let tag = self
            .tx_cipher
            .encrypt_inout_detached(&nonce, &aad, payload_slice.into())
            .map_err(|_| CoreError::Crypto("WE AES-128-GCM encrypt failed".into()))?;
        dst[WE_RECORD_HEADER_LEN + plaintext.len()..wire_len].copy_from_slice(tag.as_slice());

        self.tx_seq = next_seq;
        Ok(wire_len)
    }

    /// Seal a single record (`1 <= plaintext.len() <= 32768`), returning wire bytes
    /// `8B header + ciphertext + 16B tag`.
    pub fn seal_record(
        &mut self,
        rec_type: WeRecordType,
        more_fragments: bool,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CoreError> {
        let mut out = vec![0u8; WE_RECORD_HEADER_LEN + plaintext.len() + WE_GCM_TAG_LEN];
        let n = self.seal_record_into(rec_type, more_fragments, plaintext, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    /// Split an arbitrarily sized payload (`1..=32 MiB`) into `<= 32 KiB` encrypted `"WE"` records,
    /// setting `MORE_FRAGMENTS` on every record except the last.
    pub fn seal_message(
        &mut self,
        rec_type: WeRecordType,
        payload: &[u8],
    ) -> Result<Vec<Vec<u8>>, CoreError> {
        if payload.is_empty() || payload.len() > WE_MAX_REASSEMBLED_FRAME {
            return Err(CoreError::Crypto(format!(
                "WE message payload len {} out of 1..={WE_MAX_REASSEMBLED_FRAME} range",
                payload.len()
            )));
        }
        let total_chunks = payload.len().div_ceil(WE_MAX_RECORD_PLAINTEXT);
        let mut out = Vec::with_capacity(total_chunks);
        for (idx, chunk) in payload.chunks(WE_MAX_RECORD_PLAINTEXT).enumerate() {
            let more = idx + 1 < total_chunks;
            out.push(self.seal_record(rec_type, more, chunk)?);
        }
        Ok(out)
    }

    /// Authenticate and decrypt a complete `"WE"` record slice (`8B header + ct + 16B tag`).
    pub fn open_record(
        &mut self,
        record_bytes: &[u8],
    ) -> Result<(WeRecordHeader, Vec<u8>), CoreError> {
        let header = WeRecordHeader::decode(record_bytes)?;
        let expected_len = WE_RECORD_HEADER_LEN + (header.pt_len as usize) + WE_GCM_TAG_LEN;
        if record_bytes.len() != expected_len {
            return Err(CoreError::Crypto(format!(
                "WE record length mismatch: expected {expected_len}, got {}",
                record_bytes.len()
            )));
        }
        let plaintext = self.open_record_parts(&header, &record_bytes[WE_RECORD_HEADER_LEN..])?;
        Ok((header, plaintext))
    }

    /// Authenticate and decrypt `ciphertext_and_tag` (`pt_len + 16` bytes) for an already-parsed
    /// [`WeRecordHeader`]. Useful for streaming TCP `read_exact` loops.
    pub fn open_record_parts(
        &mut self,
        header: &WeRecordHeader,
        ciphertext_and_tag: &[u8],
    ) -> Result<Vec<u8>, CoreError> {
        let aad = header.encode()?;
        let pt_len = header.pt_len as usize;
        if ciphertext_and_tag.len() != pt_len + WE_GCM_TAG_LEN {
            return Err(CoreError::Crypto(format!(
                "WE body length mismatch: expected {}, got {}",
                pt_len + WE_GCM_TAG_LEN,
                ciphertext_and_tag.len()
            )));
        }
        let seq = self.rx_seq;
        let next_seq = seq
            .checked_add(1)
            .ok_or_else(|| CoreError::Crypto("WE rx_seq exhausted at u64::MAX".into()))?;

        let mut buf = ciphertext_and_tag[..pt_len].to_vec();
        let mut tag_arr = [0u8; WE_GCM_TAG_LEN];
        tag_arr.copy_from_slice(&ciphertext_and_tag[pt_len..pt_len + WE_GCM_TAG_LEN]);
        let tag = Tag::from(tag_arr);
        let nonce = Self::make_nonce(&self.rx_salt, seq);

        self.rx_cipher
            .decrypt_inout_detached(&nonce, &aad, buf.as_mut_slice().into(), &tag)
            .map_err(|_| CoreError::Crypto("WE AES-128-GCM authentication failed".into()))?;

        self.rx_seq = next_seq;
        Ok(buf)
    }

    /// Seal and write a single `"WE"` record directly to a stream `W`.
    pub fn write_record<W: Write>(
        &mut self,
        writer: &mut W,
        rec_type: WeRecordType,
        more_fragments: bool,
        plaintext: &[u8],
    ) -> Result<(), CoreError> {
        let wire = self.seal_record(rec_type, more_fragments, plaintext)?;
        writer.write_all(&wire)?;
        Ok(())
    }

    /// Read and authenticate one `"WE"` record directly from a stream `R`.
    pub fn read_record<R: Read>(
        &mut self,
        reader: &mut R,
    ) -> Result<(WeRecordHeader, Vec<u8>), CoreError> {
        let mut hdr_buf = [0u8; WE_RECORD_HEADER_LEN];
        reader.read_exact(&mut hdr_buf)?;
        let header = WeRecordHeader::decode(&hdr_buf)?;
        let mut body = vec![0u8; (header.pt_len as usize) + WE_GCM_TAG_LEN];
        reader.read_exact(&mut body)?;
        let plaintext = self.open_record_parts(&header, &body)?;
        Ok((header, plaintext))
    }
}

/// Reassembles fragmented `"WE"` records (1 active Media frame up to `32 MiB`) while allowing
/// urgent `Control` and `Audio` records to preempt and complete immediately between Media chunks!
#[derive(Debug, Default)]
pub struct WeReassembler {
    active_media: Vec<u8>,
    active_control: Vec<u8>,
    active_audio: Vec<u8>,
}

impl WeReassembler {
    /// Construct an empty reassembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// True if a multi-chunk `Media` frame is currently mid-reassembly.
    pub fn has_pending_media(&self) -> bool {
        !self.active_media.is_empty()
    }

    /// Clear all in-progress fragment buffers.
    pub fn reset(&mut self) {
        self.active_media.clear();
        self.active_control.clear();
        self.active_audio.clear();
    }

    /// Push one decrypted `(header, chunk)` pair.
    ///
    /// Returns:
    /// - `Ok(Some((rec_type, full_payload)))` when a complete message is ready.
    /// - `Ok(None)` when `header.more_fragments()` is true and more chunks are awaited.
    /// - `Err(_)` if reassembled length exceeds safety limits (`32 MiB` for Media, `1 MiB` for
    ///   Control, `64 KiB` for Audio).
    pub fn push(
        &mut self,
        header: &WeRecordHeader,
        chunk: Vec<u8>,
    ) -> Result<Option<(WeRecordType, Vec<u8>)>, CoreError> {
        let (buf, limit) = match header.rec_type {
            WeRecordType::Media => (&mut self.active_media, WE_MAX_REASSEMBLED_FRAME),
            WeRecordType::Control => (&mut self.active_control, WE_MAX_REASSEMBLED_CONTROL),
            WeRecordType::Audio => (&mut self.active_audio, WE_MAX_REASSEMBLED_AUDIO),
        };

        // Fast zero-copy path for unfragmented records (including Control/Audio preempting Media!)
        if !header.more_fragments() && buf.is_empty() {
            if chunk.len() > limit {
                return Err(CoreError::Crypto(format!(
                    "WE {:?} payload {} exceeds limit {limit}",
                    header.rec_type,
                    chunk.len()
                )));
            }
            return Ok(Some((header.rec_type, chunk)));
        }

        let new_len = buf.len().saturating_add(chunk.len());
        if new_len > limit {
            buf.clear();
            return Err(CoreError::Crypto(format!(
                "WE {:?} reassembled frame {new_len} exceeds limit {limit}",
                header.rec_type
            )));
        }
        buf.extend_from_slice(&chunk);

        if header.more_fragments() {
            Ok(None)
        } else {
            let full = std::mem::take(buf);
            Ok(Some((header.rec_type, full)))
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct IpFailureState {
    consecutive_fails: u32,
    cooldown_until: Option<Instant>,
}

/// Host-side DoS & brute-force rate limiter for incoming `"WE"` handshakes:
/// - Handshake timeout constant: [`WE_HANDSHAKE_TIMEOUT`] (`3 s`).
/// - Max concurrent unauthenticated handshakes: [`WE_MAX_UNAUTH_CONCURRENT`] (`4`).
/// - Per-IP failure lockout: [`WE_MAX_CONSECUTIVE_FAILS`] (`3`) consecutive failures trigger a
///   [`WE_FAIL_COOLDOWN`] (`30 s`) cooldown.
#[derive(Debug)]
pub struct WeRateLimiter {
    max_unauth_concurrent: usize,
    active_unauth: usize,
    max_consecutive_fails: u32,
    cooldown: Duration,
    per_ip: HashMap<IpAddr, IpFailureState>,
}

impl Default for WeRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl WeRateLimiter {
    /// Construct rate limiter with canonical defaults (`4` unauth concurrent, `3` fails -> `30 s`).
    pub fn new() -> Self {
        Self {
            max_unauth_concurrent: WE_MAX_UNAUTH_CONCURRENT,
            active_unauth: 0,
            max_consecutive_fails: WE_MAX_CONSECUTIVE_FAILS,
            cooldown: WE_FAIL_COOLDOWN,
            per_ip: HashMap::new(),
        }
    }

    /// Number of currently active unauthenticated handshakes.
    pub fn active_unauth(&self) -> usize {
        self.active_unauth
    }

    /// Remaining cooldown duration for `ip` at timestamp `now`, if currently locked out.
    pub fn cooldown_remaining(&self, ip: IpAddr, now: Instant) -> Option<Duration> {
        let st = self.per_ip.get(&ip)?;
        let until = st.cooldown_until?;
        if now < until {
            Some(until.duration_since(now))
        } else {
            None
        }
    }

    /// True if `ip` is currently in failure cooldown at `now`.
    pub fn is_ip_blocked(&self, ip: IpAddr, now: Instant) -> bool {
        self.cooldown_remaining(ip, now).is_some()
    }

    /// Attempt to admit a new unauthenticated connection from `ip` at `now`.
    /// Callers MUST pair every `Ok(())` with [`WeRateLimiter::end_handshake`].
    pub fn begin_handshake(&mut self, ip: IpAddr, now: Instant) -> Result<(), CoreError> {
        if let Some(rem) = self.cooldown_remaining(ip, now) {
            return Err(CoreError::Crypto(format!(
                "WE handshake rate-limited for {ip}: cooldown {:.1}s remaining",
                rem.as_secs_f32()
            )));
        }
        if self.active_unauth >= self.max_unauth_concurrent {
            return Err(CoreError::Crypto(format!(
                "WE handshake rejected: max {} concurrent unauthenticated sessions active",
                self.max_unauth_concurrent
            )));
        }
        self.active_unauth += 1;
        Ok(())
    }

    /// Release one unauthenticated handshake slot (on completion, timeout, or error).
    pub fn end_handshake(&mut self) {
        self.active_unauth = self.active_unauth.saturating_sub(1);
    }

    /// Record an authentication/handshake failure for `ip` at `now`.
    /// Returns `true` if this failure triggered the 30-second cooldown lockout.
    pub fn record_auth_failure(&mut self, ip: IpAddr, now: Instant) -> bool {
        let entry = self.per_ip.entry(ip).or_insert(IpFailureState {
            consecutive_fails: 0,
            cooldown_until: None,
        });
        if let Some(until) = entry.cooldown_until {
            if now >= until {
                entry.cooldown_until = None;
                entry.consecutive_fails = 0;
            }
        }
        entry.consecutive_fails = entry.consecutive_fails.saturating_add(1);
        if entry.consecutive_fails >= self.max_consecutive_fails {
            entry.cooldown_until = Some(now + self.cooldown);
            entry.consecutive_fails = 0;
            true
        } else {
            false
        }
    }

    /// Clear consecutive failure tracking for `ip` after a successful authenticated handshake.
    pub fn record_auth_success(&mut self, ip: IpAddr) {
        self.per_ip.remove(&ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    fn deterministic_pair() -> (GamingKeypair, GamingKeypair, WeHello, WeHello) {
        let mut host_scalar = [0u8; 32];
        host_scalar[31] = 1;
        let mut ctrl_scalar = [0u8; 32];
        ctrl_scalar[31] = 2;

        let host_kp = GamingKeypair::from_secret_bytes(&host_scalar).unwrap();
        let ctrl_kp = GamingKeypair::from_secret_bytes(&ctrl_scalar).unwrap();

        let host_nonce: [u8; 16] = [
            0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD,
            0xAE, 0xAF,
        ];
        let ctrl_nonce: [u8; 16] = [
            0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D,
            0x1E, 0x1F,
        ];

        let host_caps: u32 = 0x007F_FFFF;
        let ctrl_caps: u32 = 0x001A_247F;

        let host_hello = WeHello::new(
            WeRole::Host,
            host_caps,
            host_kp.public_key_sec1(),
            host_nonce,
        );
        let ctrl_hello = WeHello::new(
            WeRole::Controller,
            ctrl_caps,
            ctrl_kp.public_key_sec1(),
            ctrl_nonce,
        );
        (host_kp, ctrl_kp, host_hello, ctrl_hello)
    }

    #[test]
    fn we_roundtrip_sas_identity_and_golden_hex_vector() {
        let (host_kp, ctrl_kp, host_hello, ctrl_hello) = deterministic_pair();

        let host_wire = host_hello.encode();
        let ctrl_wire = ctrl_hello.encode();
        assert_eq!(host_wire.len(), WE_HELLO_LEN);
        assert_eq!(ctrl_wire.len(), WE_HELLO_LEN);
        assert_eq!(WeHello::decode(&host_wire).unwrap(), host_hello);
        assert_eq!(WeHello::decode(&ctrl_wire).unwrap(), ctrl_hello);

        let host_keys =
            WeSessionKeys::derive_from_handshake(WeRole::Host, &host_kp, &host_hello, &ctrl_hello)
                .unwrap();
        let ctrl_keys = WeSessionKeys::derive_from_handshake(
            WeRole::Controller,
            &ctrl_kp,
            &ctrl_hello,
            &host_hello,
        )
        .unwrap();

        assert_eq!(host_keys, ctrl_keys);
        assert_eq!(host_keys.sas_code.len(), 4);
        assert!(host_keys.sas_code.chars().all(|c| c.is_ascii_digit()));

        // Verify bidirectional record roundtrip
        let mut host_cipher = host_keys.to_cipher(WeRole::Host);
        let mut ctrl_cipher = ctrl_keys.to_cipher(WeRole::Controller);

        let msg_h2c = b"hello from host over WE AEAD";
        let rec_h2c = host_cipher
            .seal_record(WeRecordType::Control, false, msg_h2c)
            .unwrap();
        assert_eq!(
            rec_h2c.len(),
            WE_RECORD_HEADER_LEN + msg_h2c.len() + WE_GCM_TAG_LEN
        );
        let (hdr1, pt1) = ctrl_cipher.open_record(&rec_h2c).unwrap();
        assert_eq!(hdr1.rec_type, WeRecordType::Control);
        assert!(!hdr1.more_fragments());
        assert_eq!(pt1, msg_h2c);

        let msg_c2h = b"controller input ack";
        let rec_c2h = ctrl_cipher
            .seal_record(WeRecordType::Audio, false, msg_c2h)
            .unwrap();
        let (hdr2, pt2) = host_cipher.open_record(&rec_c2h).unwrap();
        assert_eq!(hdr2.rec_type, WeRecordType::Audio);
        assert_eq!(pt2, msg_c2h);

        // Independent manual SHA-256 + RFC 5869 HMAC-SHA256 cross-check of the WE key schedule!
        use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
        type HmacSha256 = Hmac<Sha256>;

        let mut preimage = Vec::new();
        preimage.extend_from_slice(b"w2w-tcp-we-v1:");
        preimage.extend_from_slice(&host_hello.caps.to_be_bytes());
        preimage.extend_from_slice(&ctrl_hello.caps.to_be_bytes());
        preimage.extend_from_slice(&host_hello.pub_sec1);
        preimage.extend_from_slice(&ctrl_hello.pub_sec1);
        preimage.extend_from_slice(&ctrl_hello.nonce);
        preimage.extend_from_slice(&host_hello.nonce);
        let manual_transcript = Sha256::digest(&preimage);
        assert_eq!(
            host_keys.transcript.as_slice(),
            manual_transcript.as_slice()
        );

        let manual_sas = format!(
            "{:04}",
            u32::from_be_bytes([
                manual_transcript[0],
                manual_transcript[1],
                manual_transcript[2],
                manual_transcript[3],
            ]) % 10_000
        );
        assert_eq!(host_keys.sas_code, manual_sas);

        let shared = host_kp.diffie_hellman(&ctrl_hello.pub_sec1).unwrap();
        let mut salt = Vec::new();
        salt.extend_from_slice(b"w2w-tcp-aead-v1:");
        salt.extend_from_slice(&manual_transcript);
        let mut ext = <HmacSha256 as HmacKeyInit>::new_from_slice(&salt).unwrap();
        ext.update(&shared);
        let prk = ext.finalize().into_bytes();

        let mut t1_mac = <HmacSha256 as HmacKeyInit>::new_from_slice(&prk).unwrap();
        t1_mac.update(b"w2w-tcp-keys-v1");
        t1_mac.update(&[0x01]);
        let t1 = t1_mac.finalize().into_bytes();

        let mut t2_mac = <HmacSha256 as HmacKeyInit>::new_from_slice(&prk).unwrap();
        t2_mac.update(&t1);
        t2_mac.update(b"w2w-tcp-keys-v1");
        t2_mac.update(&[0x02]);
        let t2 = t2_mac.finalize().into_bytes();

        let mut expected_okm = [0u8; 40];
        expected_okm[0..32].copy_from_slice(&t1);
        expected_okm[32..40].copy_from_slice(&t2[0..8]);

        let mut okm = [0u8; 40];
        okm[0..16].copy_from_slice(&host_keys.host_to_ctrl_key);
        okm[16..20].copy_from_slice(&host_keys.host_to_ctrl_salt);
        okm[20..36].copy_from_slice(&host_keys.ctrl_to_host_key);
        okm[36..40].copy_from_slice(&host_keys.ctrl_to_host_salt);
        assert_eq!(okm, expected_okm);

        // Lock deterministic Golden Hex vectors (cross-checked with Android Kotlin):
        assert_eq!(
            to_hex(&host_wire),
            "57450101007fffff046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5a0a1a2a3a4a5a6a7a8a9aaabacadaeaf"
        );
        assert_eq!(
            to_hex(&ctrl_wire),
            "57450100001a247f047cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc4766997807775510db8ed040293d9ac69f7430dbba7dade63ce982299e04b79d227873d1101112131415161718191a1b1c1d1e1f"
        );
        assert_eq!(
            to_hex(&host_keys.transcript),
            "f0a3b0af998058f9be1ba957c1f3d6847bd1aeb97a2334cbe76f3a9b653ac9ed"
        );
        assert_eq!(host_keys.sas_code, "9439");
        assert_eq!(
            to_hex(&okm),
            "4b220ab1b202533759da1e3885e4d9ae2bc6e5e1ebc4fbf1bedc2880dc1d42576668c9a1241ad59a"
        );
        assert_eq!(
            to_hex(&rec_h2c),
            "57450100001c00000caed939e33620113ba6e9b9f1fb75f67bf7d5f808ebd98c1e06dbc45dae43db92d9d7ed6981dff208d3fde5"
        );
    }

    #[test]
    fn we_mitm_caps_bit_flip_changes_sas_and_breaks_keys_and_gcm_tag() {
        let (host_kp, ctrl_kp, host_hello, ctrl_hello) = deterministic_pair();

        // MITM flips 1 bit in ctrl_hello.caps as seen by Host
        let mut tampered_ctrl_hello = ctrl_hello;
        tampered_ctrl_hello.caps ^= 0x0000_0001;

        let host_keys = WeSessionKeys::derive_from_handshake(
            WeRole::Host,
            &host_kp,
            &host_hello,
            &tampered_ctrl_hello,
        )
        .unwrap();
        let ctrl_keys = WeSessionKeys::derive_from_handshake(
            WeRole::Controller,
            &ctrl_kp,
            &ctrl_hello,
            &host_hello,
        )
        .unwrap();

        // Transcript, SAS-4, and derived keys MUST all diverge!
        assert_ne!(host_keys.transcript, ctrl_keys.transcript);
        assert_ne!(host_keys.sas_code, ctrl_keys.sas_code);
        assert_ne!(host_keys.host_to_ctrl_key, ctrl_keys.host_to_ctrl_key);

        // Any record sealed by Host MUST fail GCM tag authentication on Controller!
        let mut host_cipher = host_keys.to_cipher(WeRole::Host);
        let mut ctrl_cipher = ctrl_keys.to_cipher(WeRole::Controller);
        let rec = host_cipher
            .seal_record(WeRecordType::Control, false, b"auth_decision")
            .unwrap();
        assert!(ctrl_cipher.open_record(&rec).is_err());
    }

    #[test]
    fn we_role_confusion_rejected() {
        let (host_kp, ctrl_kp, host_hello, ctrl_hello) = deterministic_pair();

        // Host vs Host rejected
        assert!(WeSessionKeys::derive_from_handshake(
            WeRole::Host,
            &host_kp,
            &host_hello,
            &host_hello
        )
        .is_err());

        // Controller vs Controller rejected
        assert!(WeSessionKeys::derive_from_handshake(
            WeRole::Controller,
            &ctrl_kp,
            &ctrl_hello,
            &ctrl_hello
        )
        .is_err());
    }

    #[test]
    fn we_32kib_chunking_with_control_and_audio_mid_frame_preemption() {
        let (host_kp, ctrl_kp, host_hello, ctrl_hello) = deterministic_pair();
        let host_keys =
            WeSessionKeys::derive_from_handshake(WeRole::Host, &host_kp, &host_hello, &ctrl_hello)
                .unwrap();
        let ctrl_keys = WeSessionKeys::derive_from_handshake(
            WeRole::Controller,
            &ctrl_kp,
            &ctrl_hello,
            &host_hello,
        )
        .unwrap();
        let mut tx = host_keys.to_cipher(WeRole::Host);
        let mut rx = ctrl_keys.to_cipher(WeRole::Controller);
        let mut reasm = WeReassembler::new();

        // 100 KiB Media frame -> 4 records (32K + 32K + 32K + 4K)
        let big_frame: Vec<u8> = (0..102_400).map(|i| ((i * 29 + 7) % 251) as u8).collect();
        let chunks = big_frame
            .chunks(WE_MAX_RECORD_PLAINTEXT)
            .collect::<Vec<_>>();
        assert_eq!(chunks.len(), 4);

        // Send chunk 0 & chunk 1 of Media
        let r0 = tx
            .seal_record(WeRecordType::Media, true, chunks[0])
            .unwrap();
        let r1 = tx
            .seal_record(WeRecordType::Media, true, chunks[1])
            .unwrap();
        // Preempt mid-frame with urgent Control & Audio records!
        let r_ctrl = tx
            .seal_record(
                WeRecordType::Control,
                false,
                br#"{"type":"ping","seq":1,"sent_ms":9}"#,
            )
            .unwrap();
        let r_aud = tx
            .seal_record(WeRecordType::Audio, false, &[0x57, 0x41, 0x02, 0x02])
            .unwrap();
        // Finish Media chunk 2 & chunk 3
        let r2 = tx
            .seal_record(WeRecordType::Media, true, chunks[2])
            .unwrap();
        let r3 = tx
            .seal_record(WeRecordType::Media, false, chunks[3])
            .unwrap();

        // Receive in wire order
        let (h0, p0) = rx.open_record(&r0).unwrap();
        assert_eq!(reasm.push(&h0, p0).unwrap(), None);
        assert!(reasm.has_pending_media());

        let (h1, p1) = rx.open_record(&r1).unwrap();
        assert_eq!(reasm.push(&h1, p1).unwrap(), None);

        // Control arrives & completes IMMEDIATELY while Media is still mid-frame!
        let (hc, pc) = rx.open_record(&r_ctrl).unwrap();
        let (tc, out_c) = reasm.push(&hc, pc).unwrap().expect("control must preempt");
        assert_eq!(tc, WeRecordType::Control);
        assert_eq!(out_c, br#"{"type":"ping","seq":1,"sent_ms":9}"#);
        assert!(reasm.has_pending_media());

        // Audio also arrives & completes IMMEDIATELY mid-frame!
        let (ha, pa) = rx.open_record(&r_aud).unwrap();
        let (ta, out_a) = reasm.push(&ha, pa).unwrap().expect("audio must preempt");
        assert_eq!(ta, WeRecordType::Audio);
        assert_eq!(out_a, &[0x57, 0x41, 0x02, 0x02]);
        assert!(reasm.has_pending_media());

        // Remaining Media chunks finish cleanly
        let (h2, p2) = rx.open_record(&r2).unwrap();
        assert_eq!(reasm.push(&h2, p2).unwrap(), None);

        let (h3, p3) = rx.open_record(&r3).unwrap();
        let (tm, out_m) = reasm.push(&h3, p3).unwrap().expect("media must complete");
        assert_eq!(tm, WeRecordType::Media);
        assert_eq!(out_m, big_frame);
        assert!(!reasm.has_pending_media());
    }

    #[test]
    fn we_reassembler_rejects_over_32mib_frame() {
        let mut reasm = WeReassembler::new();
        let hdr = WeRecordHeader {
            rec_type: WeRecordType::Media,
            rec_flags: WE_REC_FLAG_MORE_FRAGMENTS,
            pt_len: WE_MAX_RECORD_PLAINTEXT as u16,
            reserved: 0,
        };
        // 1024 chunks of 32 KiB == exactly 32 MiB
        for _ in 0..1024 {
            assert_eq!(
                reasm
                    .push(&hdr, vec![0u8; WE_MAX_RECORD_PLAINTEXT])
                    .unwrap(),
                None
            );
        }
        // 1 more byte pushes it over 32 MiB -> rejected and buffer cleared!
        let final_hdr = WeRecordHeader {
            rec_type: WeRecordType::Media,
            rec_flags: 0,
            pt_len: 1,
            reserved: 0,
        };
        assert!(reasm.push(&final_hdr, vec![1u8]).is_err());
        assert!(!reasm.has_pending_media());
    }

    #[test]
    fn we_rate_limiter_enforces_concurrent_cap_and_3_fail_30s_cooldown() {
        let mut rl = WeRateLimiter::new();
        let t0 = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
        let ip2 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 88));

        assert_eq!(WE_HANDSHAKE_TIMEOUT, Duration::from_secs(3));

        // Up to 4 concurrent unauth sessions allowed; 5th rejected
        for _ in 0..4 {
            assert!(rl.begin_handshake(ip, t0).is_ok());
        }
        assert_eq!(rl.active_unauth(), 4);
        assert!(rl.begin_handshake(ip2, t0).is_err());

        for _ in 0..4 {
            rl.end_handshake();
        }
        assert_eq!(rl.active_unauth(), 0);

        // 3 consecutive auth failures trigger 30s per-IP cooldown
        assert!(!rl.record_auth_failure(ip, t0));
        assert!(!rl.is_ip_blocked(ip, t0));
        assert!(!rl.record_auth_failure(ip, t0 + Duration::from_secs(1)));
        assert!(!rl.is_ip_blocked(ip, t0 + Duration::from_secs(1)));
        assert!(rl.record_auth_failure(ip, t0 + Duration::from_secs(2)));
        assert!(rl.is_ip_blocked(ip, t0 + Duration::from_secs(2)));
        assert!(rl
            .begin_handshake(ip, t0 + Duration::from_secs(15))
            .is_err());

        // Different IP is unaffected
        assert!(rl
            .begin_handshake(ip2, t0 + Duration::from_secs(15))
            .is_ok());
        rl.end_handshake();

        // After 30s cooldown expires, ip is admitted again
        let after_cooldown = t0 + Duration::from_secs(32);
        assert!(!rl.is_ip_blocked(ip, after_cooldown));
        assert!(rl.begin_handshake(ip, after_cooldown).is_ok());
        rl.record_auth_success(ip);
        rl.end_handshake();
    }
}

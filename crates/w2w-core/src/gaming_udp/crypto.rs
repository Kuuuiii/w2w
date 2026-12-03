//! P-256 ECDH key agreement, RFC 5869 HKDF-SHA256 session key derivation, and zero-allocation
//! in-place AES-128-GCM datagram encryption with a 256-packet sliding-window anti-replay filter.

#![forbid(unsafe_code)]

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use base64::engine::general_purpose::{
    STANDARD as BASE64_STD, STANDARD_NO_PAD as BASE64_STD_NOPAD,
};
use base64::Engine;
use hkdf::Hkdf;
use p256::{PublicKey, SecretKey};
use rand::RngCore;
use sha2::Sha256;
use w2w_proto::{
    UdpEnvelopeHeader, UDP_ENVELOPE_HEADER_LEN, UDP_GCM_TAG_LEN, UDP_MAX_DATAGRAM_LEN,
    UDP_MAX_PLAINTEXT_LEN,
};

use crate::error::CoreError;

/// HKDF salt prefix (`salt = "w2w-gaming-v1:" || sas_code`).
const HKDF_SALT_PREFIX: &[u8] = b"w2w-gaming-v1:";

/// HKDF info prefix (`info = "w2w-udp-keys-v1" || host_pub_sec1 || ctrl_pub_sec1`).
const HKDF_INFO_PREFIX: &[u8] = b"w2w-udp-keys-v1";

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
        let shared =
            p256::ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), peer_pub.as_affine());
        let mut out = [0u8; 32];
        out.copy_from_slice(shared.raw_secret_bytes());
        Ok(out)
    }

    /// Decode a peer's Base64-encoded 65-byte SEC1 public key and compute the 32-byte ECDH shared secret.
    pub fn diffie_hellman_b64(
        &self,
        peer_pub_b64: &str,
    ) -> Result<([u8; 32], [u8; 65]), CoreError> {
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

/// Sliding-window anti-replay capacity in packets (`4 * 64 = 256` packets, tolerating up to 255
/// out-of-order Wi-Fi A-MPDU packets at 80 Mbps / 360 Hz without false drops).
pub const UDP_ANTI_REPLAY_WINDOW: u64 = 256;

/// Zero-allocation in-place AES-128-GCM datagram cipher with 256-packet sliding-window anti-replay.
///
/// Nonce layout (12 bytes): `salt[0..4] || packet_seq.to_be_bytes()[0..8]`.
/// AAD: the 12-byte [`UdpEnvelopeHeader`] at `buf[0..12]`.
pub struct GamingCipher {
    cipher: Aes128Gcm,
    salt: [u8; 4],
    next_tx_seq: u64,
    rx_initialized: bool,
    highest_rx_seq: u64,
    rx_window_bitmap: [u64; 4],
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
            rx_window_bitmap: [0u64; 4],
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
    /// heap allocations, enforcing the 256-packet sliding-window anti-replay check.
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
        if diff >= UDP_ANTI_REPLAY_WINDOW {
            return false;
        }
        let word = (diff / 64) as usize;
        let bit = diff % 64;
        (self.rx_window_bitmap[word] & (1u64 << bit)) == 0
    }

    fn commit_replay_seq(&mut self, seq: u64) {
        if !self.rx_initialized {
            self.rx_initialized = true;
            self.highest_rx_seq = seq;
            self.rx_window_bitmap = [1, 0, 0, 0];
            return;
        }
        if seq > self.highest_rx_seq {
            let diff = seq - self.highest_rx_seq;
            if diff >= UDP_ANTI_REPLAY_WINDOW {
                self.rx_window_bitmap = [1, 0, 0, 0];
            } else {
                let word_shift = (diff / 64) as usize;
                let bit_shift = (diff % 64) as u32;
                let mut next = [0u64; 4];
                for dst_w in (word_shift..4).rev() {
                    let src_w = dst_w - word_shift;
                    let mut val = self.rx_window_bitmap[src_w] << bit_shift;
                    if bit_shift > 0 && src_w > 0 {
                        val |= self.rx_window_bitmap[src_w - 1] >> (64 - bit_shift);
                    }
                    next[dst_w] = val;
                }
                next[0] |= 1;
                self.rx_window_bitmap = next;
            }
            self.highest_rx_seq = seq;
        } else {
            let diff = self.highest_rx_seq - seq;
            if diff < UDP_ANTI_REPLAY_WINDOW {
                let word = (diff / 64) as usize;
                let bit = diff % 64;
                self.rx_window_bitmap[word] |= 1u64 << bit;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2w_proto::{UdpPacketType, UDP_MEDIA_MAGIC};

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

        // 5. Out-of-order within 256-packet window succeeds, older than 255 (diff >= 256) fails
        let mut pkts: Vec<([u8; 64], usize)> = Vec::new();
        for _ in 0..270 {
            let mut b = [0u8; 64];
            b[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + 4].copy_from_slice(b"ping");
            let len = tx
                .seal_in_place(UDP_MEDIA_MAGIC, UdpPacketType::Feedback.as_u8(), &mut b, 4)
                .unwrap();
            pkts.push((b, len));
        }
        // pkts[i] has seq = i + 2. Deliver seq 271 (pkts[269]) first!
        let (mut last_b, last_len) = pkts[269];
        assert!(rx.open_in_place(&mut last_b, last_len).is_ok());
        assert_eq!(rx.highest_rx_seq(), Some(271));

        // Exact boundary: seq 16 -> diff = 271 - 16 = 255 -> ACCEPTED!
        let (mut edge_ok, edge_len) = pkts[14]; // seq 16
        assert!(rx.open_in_place(&mut edge_ok, edge_len).is_ok());
        // Duplicate of seq 16 MUST be rejected
        let (mut edge_dup, _) = pkts[14];
        assert!(rx.open_in_place(&mut edge_dup, edge_len).is_err());

        // Exact out-of-window boundary: seq 15 -> diff = 271 - 15 = 256 -> REJECTED!
        let (mut edge_stale, stale_len) = pkts[13]; // seq 15
        assert!(rx.open_in_place(&mut edge_stale, stale_len).is_err());
    }

    #[test]
    fn anti_replay_256_window_shifts_across_word_boundaries_63_64_128_255() {
        let key = [0x99u8; 16];
        let salt = [0xAA, 0xBB, 0xCC, 0xDD];
        let mut tx = GamingCipher::new(key, salt);
        let mut rx = GamingCipher::new(key, salt);

        // Pre-generate 400 sealed packets (seq 1..=400)
        let mut pkts: Vec<([u8; 64], usize)> = Vec::with_capacity(400);
        for i in 0u32..400 {
            let mut b = [0u8; 64];
            b[UDP_ENVELOPE_HEADER_LEN..UDP_ENVELOPE_HEADER_LEN + 4]
                .copy_from_slice(&i.to_be_bytes());
            let len = tx
                .seal_in_place(UDP_MEDIA_MAGIC, UdpPacketType::MediaData.as_u8(), &mut b, 4)
                .unwrap();
            pkts.push((b, len));
        }

        let open = |rx: &mut GamingCipher, seq: usize| -> bool {
            let (mut buf, len) = pkts[seq - 1];
            rx.open_in_place(&mut buf, len).is_ok()
        };

        // Ordered prefix 1..=10
        for s in 1..=10 {
            assert!(open(&mut rx, s), "ordered seq {s} must succeed");
        }
        // Jump across 63 -> 64 -> 128 -> 255 word boundaries in stages:
        assert!(open(&mut rx, 73)); // shift by 63 (seq 10 now at bit 63)
        assert!(!open(&mut rx, 10)); // duplicate at bit 63 rejected
        assert!(open(&mut rx, 74)); // shift by 1 (seq 10 now at bit 64, word 1 bit 0!)
        assert!(!open(&mut rx, 10)); // duplicate at word 1 bit 0 rejected
        assert!(open(&mut rx, 138)); // shift by 64 (seq 10 now at bit 128, word 2 bit 0!)
        assert!(!open(&mut rx, 10)); // duplicate at word 2 bit 0 rejected
        assert!(open(&mut rx, 265)); // shift by 127 (seq 10 now at bit 255, word 3 bit 63!)
        assert!(!open(&mut rx, 10)); // duplicate at word 3 bit 63 rejected

        // Seq 11 was never received and has diff = 265 - 11 = 254 -> ACCEPTED!
        assert!(open(&mut rx, 11));
        assert!(!open(&mut rx, 11)); // duplicate rejected

        // Seq 266 pushes seq 10 to diff = 256 (evicted) and seq 12 to diff = 254
        assert!(open(&mut rx, 266));
        assert!(!open(&mut rx, 10)); // stale (diff 256) rejected
        assert!(open(&mut rx, 12)); // still in window (diff 254) accepted

        // Large jump >= 256 resets window cleanly without losing replay protection of new highest
        assert!(open(&mut rx, 400)); // diff = 134 (< 256)
        assert!(open(&mut rx, 145)); // diff = 255 -> accepted!
        assert!(!open(&mut rx, 145)); // duplicate rejected
        assert!(!open(&mut rx, 144)); // diff = 256 -> rejected!
    }
}

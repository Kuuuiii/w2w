//! 100% pure-Rust `str0m::crypto::CryptoProvider` backed by RustCrypto + `dimpl` (`rust-crypto`).
//!
//! Eliminates all C/C++/CMake dependencies (`aws-lc-sys`, `openssl`) so `w2w-core` cross-compiles
//! cleanly out-of-the-box for Windows GNU, Linux musl, macOS, and Android aarch64.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use aes::cipher::{Array, BlockCipherEncrypt};
use aes::Aes128;
use aes_gcm::aead::{Aead, KeyInit as AeadKeyInit, Payload};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{DerSignature, SigningKey as P256SigningKey};
use p256::pkcs8::EncodePrivateKey;
use rand::RngCore;
use rcgen::{
    CertificateParams, DistinguishedName, DnType, IsCa, PublicKeyData, SignatureAlgorithm,
};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use str0m::crypto::dtls::DtlsVersion;
use str0m::crypto::dtls::{
    DtlsCert, DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, ProtocolVersion,
};
use str0m::crypto::{
    AeadAes128Gcm, AeadAes128GcmCipher, AeadAes256Gcm, AeadAes256GcmCipher, Aes128CmSha1_80Cipher,
    CryptoError, CryptoProvider, Sha1HmacProvider, Sha1Provider, Sha256Provider, SrtpProvider,
    SupportedAeadAes128Gcm, SupportedAeadAes256Gcm, SupportedAes128CmSha1_80,
};

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;
type HmacSha1 = Hmac<Sha1>;

/// Process-wide singleton pure-Rust [`CryptoProvider`] for `str0m`.
pub fn pure_rust_crypto_provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            static SRTP: PureSrtpProvider = PureSrtpProvider;
            static SHA1_HMAC: PureSha1HmacProvider = PureSha1HmacProvider;
            static SHA1: PureSha1Provider = PureSha1Provider;
            static SHA256: PureSha256Provider = PureSha256Provider;
            static DTLS: PureDtlsProvider = PureDtlsProvider;

            Arc::new(CryptoProvider {
                srtp_provider: &SRTP,
                sha1_hmac_provider: &SHA1_HMAC,
                sha1_provider: &SHA1,
                sha256_provider: &SHA256,
                dtls_provider: &DTLS,
            })
        })
        .clone()
}

// ---------------------------------------------------------------------------
// Pure-Rust self-signed ECDSA P-256 certificate generator via rcgen + p256
// ---------------------------------------------------------------------------

struct PureP256Key {
    signing_key: P256SigningKey,
    pub_sec1_uncompressed: Vec<u8>,
}

impl PureP256Key {
    fn generate() -> Result<(Self, Vec<u8>), CryptoError> {
        let mut secret_bytes = [0u8; 32];
        loop {
            rand::thread_rng().fill_bytes(&mut secret_bytes);
            if let Ok(signing_key) = P256SigningKey::from_slice(&secret_bytes) {
                let verifying = signing_key.verifying_key();
                let pub_sec1_uncompressed = verifying.to_sec1_point(false).as_bytes().to_vec();
                let pkcs8_der = signing_key
                    .to_pkcs8_der()
                    .map_err(|e| CryptoError::Other(format!("PKCS8 encode failed: {e}")))?
                    .as_bytes()
                    .to_vec();
                return Ok((
                    Self {
                        signing_key,
                        pub_sec1_uncompressed,
                    },
                    pkcs8_der,
                ));
            }
        }
    }
}

impl PublicKeyData for PureP256Key {
    fn der_bytes(&self) -> &[u8] {
        &self.pub_sec1_uncompressed
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for PureP256Key {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let sig: DerSignature = self.signing_key.sign(msg);
        Ok(sig.as_bytes().to_vec())
    }
}

fn generate_self_signed_dtls_cert() -> Option<DtlsCert> {
    let (key, private_key) = PureP256Key::generate().ok()?;
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::OrganizationName, "w2w".to_string());
    dn.push(DnType::CommonName, "w2w-p2p-peer".to_string());
    params.distinguished_name = dn;
    params.is_ca = IsCa::NoCa;

    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(365);

    let mut serial = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut serial);
    serial[0] &= 0x7f; // ensure positive ASN.1 INTEGER
    if serial[0] == 0 {
        serial[0] = 1;
    }
    params.serial_number = Some(serial.to_vec().into());

    let cert = params.self_signed(&key).ok()?;
    Some(DtlsCert {
        certificate: cert.der().to_vec(),
        private_key,
    })
}

// ---------------------------------------------------------------------------
// DTLS provider backed by dimpl + rust-crypto
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PureDtlsProvider;

impl DtlsProvider for PureDtlsProvider {
    fn generate_certificate(&self) -> Option<DtlsCert> {
        generate_self_signed_dtls_cert()
    }

    fn new_dtls(
        &self,
        cert: &DtlsCert,
        now: Instant,
        dtls_version: DtlsVersion,
        mtu: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        let dimpl_cert = dimpl::DtlsCertificate {
            certificate: cert.certificate.clone(),
            private_key: cert.private_key.clone(),
        };

        let mut builder = dimpl::Config::builder().use_server_cookie(false);
        if let Some(mtu) = mtu {
            builder = builder.mtu(mtu);
        }
        let config = Arc::new(
            builder
                .build()
                .map_err(|e| CryptoError::Other(format!("dimpl config error: {e}")))?,
        );

        let dtls = match dtls_version {
            DtlsVersion::Dtls12 => dimpl::Dtls::new_12(config, dimpl_cert, now),
            DtlsVersion::Dtls13 => dimpl::Dtls::new_13(config, dimpl_cert, now),
            DtlsVersion::Auto => dimpl::Dtls::new_auto(config, dimpl_cert, now),
            _ => {
                return Err(CryptoError::Other(format!(
                    "unsupported DTLS version: {dtls_version}"
                )));
            }
        };

        Ok(Box::new(PureDtlsInstance { dtls }))
    }
}

struct PureDtlsInstance {
    dtls: dimpl::Dtls,
}

impl std::fmt::Debug for PureDtlsInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PureDtlsInstance").finish()
    }
}

impl DtlsInstance for PureDtlsInstance {
    fn set_active(&mut self, active: bool) {
        self.dtls.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.dtls.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, buf: &'a mut [u8]) -> DtlsOutput<'a> {
        self.dtls.poll_output(buf)
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.dtls.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.dtls.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.dtls.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.dtls.protocol_version()
    }

    fn is_closing(&self) -> bool {
        self.dtls.is_closing()
    }

    fn is_closed(&self) -> bool {
        self.dtls.is_closed()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.dtls.close()
    }
}

// ---------------------------------------------------------------------------
// SHA-1 / SHA-1-HMAC / SHA-256 providers
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PureSha1Provider;

impl Sha1Provider for PureSha1Provider {
    fn sha1(&self, data: &[u8]) -> [u8; 20] {
        Sha1::digest(data).into()
    }
}

#[derive(Debug)]
struct PureSha1HmacProvider;

impl Sha1HmacProvider for PureSha1HmacProvider {
    fn sha1_hmac(&self, key: &[u8], payloads: &[&[u8]]) -> [u8; 20] {
        let mut mac = <HmacSha1 as HmacKeyInit>::new_from_slice(key)
            .expect("HMAC accepts arbitrary key length");
        for p in payloads {
            mac.update(p);
        }
        let bytes = mac.finalize().into_bytes();
        let mut out = [0u8; 20];
        out.copy_from_slice(&bytes);
        out
    }
}

#[derive(Debug)]
struct PureSha256Provider;

impl Sha256Provider for PureSha256Provider {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(data);
        hasher.finalize().into()
    }
}

// ---------------------------------------------------------------------------
// SRTP provider (AES-128-CM-SHA1-80, AEAD-AES-128-GCM, AEAD-AES-256-GCM)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PureAes128CmSha1Cipher {
    key: [u8; 16],
}

impl Aes128CmSha1_80Cipher for PureAes128CmSha1Cipher {
    fn encrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let mut cipher = Aes128Ctr::new(&self.key.into(), iv.into());
        output[..input.len()].copy_from_slice(input);
        cipher.apply_keystream(&mut output[..input.len()]);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.encrypt(iv, input, output)
    }
}

struct PureAeadAes128GcmCipher {
    cipher: Aes128Gcm,
}

impl std::fmt::Debug for PureAeadAes128GcmCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PureAeadAes128GcmCipher").finish()
    }
}

impl AeadAes128GcmCipher for PureAeadAes128GcmCipher {
    fn encrypt(
        &mut self,
        iv: &[u8; AeadAes128Gcm::IV_LEN],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let nonce = Nonce::from(*iv);
        let ct = self
            .cipher
            .encrypt(&nonce, Payload { msg: input, aad })
            .map_err(|e| CryptoError::Other(format!("AES-128-GCM encrypt error: {e:?}")))?;
        output[..ct.len()].copy_from_slice(&ct);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; AeadAes128Gcm::IV_LEN],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let nonce = Nonce::from(*iv);
        let aad_owned;
        let aad = if aads.len() == 1 {
            aads[0]
        } else {
            aad_owned = aads.concat();
            &aad_owned
        };
        let pt = self
            .cipher
            .decrypt(&nonce, Payload { msg: input, aad })
            .map_err(|e| CryptoError::Other(format!("AES-128-GCM decrypt error: {e:?}")))?;
        output[..pt.len()].copy_from_slice(&pt);
        Ok(pt.len())
    }
}

struct PureAeadAes256GcmCipher {
    cipher: Aes256Gcm,
}

impl std::fmt::Debug for PureAeadAes256GcmCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PureAeadAes256GcmCipher").finish()
    }
}

impl AeadAes256GcmCipher for PureAeadAes256GcmCipher {
    fn encrypt(
        &mut self,
        iv: &[u8; AeadAes256Gcm::IV_LEN],
        aad: &[u8],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let nonce = Nonce::from(*iv);
        let ct = self
            .cipher
            .encrypt(&nonce, Payload { msg: input, aad })
            .map_err(|e| CryptoError::Other(format!("AES-256-GCM encrypt error: {e:?}")))?;
        output[..ct.len()].copy_from_slice(&ct);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; AeadAes256Gcm::IV_LEN],
        aads: &[&[u8]],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let nonce = Nonce::from(*iv);
        let aad_owned;
        let aad = if aads.len() == 1 {
            aads[0]
        } else {
            aad_owned = aads.concat();
            &aad_owned
        };
        let pt = self
            .cipher
            .decrypt(&nonce, Payload { msg: input, aad })
            .map_err(|e| CryptoError::Other(format!("AES-256-GCM decrypt error: {e:?}")))?;
        output[..pt.len()].copy_from_slice(&pt);
        Ok(pt.len())
    }
}

#[derive(Debug)]
struct PureSupportedAes128CmSha1;
impl SupportedAes128CmSha1_80 for PureSupportedAes128CmSha1 {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn Aes128CmSha1_80Cipher> {
        Box::new(PureAes128CmSha1Cipher { key })
    }
}

#[derive(Debug)]
struct PureSupportedAeadAes128Gcm;
impl SupportedAeadAes128Gcm for PureSupportedAeadAes128Gcm {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn AeadAes128GcmCipher> {
        Box::new(PureAeadAes128GcmCipher {
            cipher: Aes128Gcm::new(&key.into()),
        })
    }
}

#[derive(Debug)]
struct PureSupportedAeadAes256Gcm;
impl SupportedAeadAes256Gcm for PureSupportedAeadAes256Gcm {
    fn create_cipher(&self, key: [u8; 32], _encrypt: bool) -> Box<dyn AeadAes256GcmCipher> {
        Box::new(PureAeadAes256GcmCipher {
            cipher: Aes256Gcm::new(&key.into()),
        })
    }
}

#[derive(Debug)]
struct PureSrtpProvider;

impl SrtpProvider for PureSrtpProvider {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        &PureSupportedAes128CmSha1
    }

    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        &PureSupportedAeadAes128Gcm
    }

    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &PureSupportedAeadAes256Gcm
    }

    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        let cipher = <Aes128 as aes::cipher::KeyInit>::new(key.try_into().expect("16B AES key"));
        let mut block1 = Array::try_from(&input[0..16]).expect("16B block");
        cipher.encrypt_block(&mut block1);
        output[0..16].copy_from_slice(&block1);

        let mut block2 = Array::from([0x10u8; 16]);
        cipher.encrypt_block(&mut block2);
        output[16..32].copy_from_slice(&block2);
    }

    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        let cipher =
            <aes::Aes256 as aes::cipher::KeyInit>::new(key.try_into().expect("32B AES key"));
        let mut block1 = Array::try_from(&input[0..16]).expect("16B block");
        cipher.encrypt_block(&mut block1);
        output[0..16].copy_from_slice(&block1);

        let mut block2 = Array::from([0x10u8; 16]);
        cipher.encrypt_block(&mut block2);
        output[16..32].copy_from_slice(&block2);
    }
}

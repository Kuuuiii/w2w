use std::io::{Read, Write};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

use crate::error::ProtoError;
use crate::types::{Platform, OFFLINE_SIGNAL_PREFIX, PROTOCOL_VERSION};

/// Upper bound on inflated offline signaling payload to guard against decompression bombs.
pub const MAX_INFLATED_SIGNAL_BYTES: usize = 256 * 1024;

/// Role of a compact offline or direct-inband signaling payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalRole {
    Offer,
    Answer,
}

/// Compact WebRTC signaling envelope used for both:
/// - L1/L1.5 in-band direct TCP exchange (LAN / Overlay one-click connect)
/// - L2 serverless offline connection codes (`w2w1:<base64url(deflate(json))>`)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactSignal {
    /// Wire protocol version (defaults to 1).
    #[serde(default = "default_version")]
    pub v: u8,
    /// `offer` or `answer`.
    pub role: SignalRole,
    /// Unique session identifier shared across offer/answer and consent guard.
    pub session_id: String,
    /// Sender device display name.
    pub device_name: String,
    /// Sender platform.
    pub platform: Platform,
    /// Random nonce contributed by this endpoint for 4-digit SAS verification.
    pub sas_nonce: String,
    /// WebRTC SDP offer/answer string (or compact SDP representation).
    pub sdp_or_offer: String,
}

fn default_version() -> u8 {
    PROTOCOL_VERSION
}

impl CompactSignal {
    /// Validate required fields and protocol version.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.v != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion(self.v));
        }
        if self.session_id.trim().is_empty() {
            return Err(ProtoError::InvalidField(
                "session_id must not be empty".into(),
            ));
        }
        if self.device_name.trim().is_empty() {
            return Err(ProtoError::InvalidField(
                "device_name must not be empty".into(),
            ));
        }
        if self.sas_nonce.trim().is_empty() {
            return Err(ProtoError::InvalidField(
                "sas_nonce must not be empty".into(),
            ));
        }
        if self.sdp_or_offer.trim().is_empty() {
            return Err(ProtoError::InvalidField(
                "sdp_or_offer must not be empty".into(),
            ));
        }
        Ok(())
    }
}

/// Encode a [`CompactSignal`] into a serverless offline connection code:
/// `w2w1:<base64url(deflate(json))>`.
pub fn encode_signal(signal: &CompactSignal) -> Result<String, ProtoError> {
    signal.validate()?;
    let json_bytes = serde_json::to_vec(signal)?;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&json_bytes)?;
    let compressed = encoder.finish()?;
    let b64 = URL_SAFE_NO_PAD.encode(compressed);
    Ok(format!("{OFFLINE_SIGNAL_PREFIX}{b64}"))
}

/// Decode a serverless offline connection code (`w2w1:<base64url(deflate(json))>`)
/// into a validated [`CompactSignal`].
pub fn decode_signal(code: &str) -> Result<CompactSignal, ProtoError> {
    let trimmed = code.trim();
    let payload_b64 =
        trimmed
            .strip_prefix(OFFLINE_SIGNAL_PREFIX)
            .ok_or(ProtoError::InvalidSignalPrefix {
                expected: OFFLINE_SIGNAL_PREFIX,
            })?;

    // Strip any accidental whitespace/linebreaks introduced by chat apps or QR scanners.
    let cleaned_b64: String = payload_b64.chars().filter(|c| !c.is_whitespace()).collect();
    let compressed = URL_SAFE_NO_PAD.decode(cleaned_b64.as_bytes())?;

    let mut decoder = DeflateDecoder::new(compressed.as_slice());
    let mut inflated = Vec::new();
    let mut limited = (&mut decoder).take((MAX_INFLATED_SIGNAL_BYTES + 1) as u64);
    limited.read_to_end(&mut inflated)?;
    if inflated.len() > MAX_INFLATED_SIGNAL_BYTES {
        return Err(ProtoError::PayloadTooLarge {
            limit: MAX_INFLATED_SIGNAL_BYTES,
        });
    }

    let signal: CompactSignal = serde_json::from_slice(&inflated)?;
    signal.validate()?;
    Ok(signal)
}

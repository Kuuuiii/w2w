use thiserror::Error;

/// Errors produced while encoding, decoding, or validating w2w wire protocol structures.
#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("invalid offline signal prefix; expected '{expected}'")]
    InvalidSignalPrefix { expected: &'static str },

    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),

    #[error("base64 decode failed: {0}")]
    Base64(#[from] base64::DecodeError),

    #[error("deflate/inflate failed: {0}")]
    Compression(#[from] std::io::Error),

    #[error("decompressed payload exceeds safety limit of {limit} bytes")]
    PayloadTooLarge { limit: usize },

    #[error("json serialization/deserialization failed: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid media frame magic bytes: expected 'W2', got {0:?}")]
    InvalidFrameMagic([u8; 2]),

    #[error("invalid media chunk magic bytes: expected 'WC', got {0:?}")]
    InvalidChunkMagic([u8; 2]),

    #[error("invalid audio frame magic bytes: expected 'WA', got {0:?}")]
    InvalidAudioFrameMagic([u8; 2]),

    #[error("unknown video codec id: {0}")]
    UnknownCodec(u8),

    #[error("unknown audio codec id: {0}")]
    UnknownAudioCodec(u8),

    #[error("buffer too short: need at least {needed} bytes, got {actual}")]
    BufferTooShort { needed: usize, actual: usize },

    #[error("frame payload length mismatch: header declares {declared} bytes, got {actual}")]
    PayloadLengthMismatch { declared: usize, actual: usize },

    #[error("invalid field value: {0}")]
    InvalidField(String),
}

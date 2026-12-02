use thiserror::Error;
use w2w_proto::ProtoError;

/// Errors returned by `w2w-core` subsystems.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("protocol error: {0}")]
    Proto(#[from] ProtoError),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("webrtc error: {0}")]
    Rtc(String),

    #[error("sdp error: {0}")]
    Sdp(String),

    #[error("stun error: {0}")]
    Stun(String),

    #[error("signaling error: {0}")]
    Signaling(String),

    #[error("consent guard violation: {0}")]
    ConsentViolation(String),

    #[error("channel not ready: {0}")]
    ChannelNotReady(&'static str),

    #[error("operation timed out: {0}")]
    Timeout(String),
}

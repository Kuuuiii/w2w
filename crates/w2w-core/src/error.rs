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

    #[error("signaling i/o error after tcp connect: {0}")]
    SignalRead(std::io::Error),

    #[error("consent guard violation: {0}")]
    ConsentViolation(String),

    #[error("channel not ready: {0}")]
    ChannelNotReady(&'static str),

    #[error("operation timed out: {0}")]
    Timeout(String),

    #[error("crypto error: {0}")]
    Crypto(String),
}

impl CoreError {
    /// Returns `true` when direct signaling failed *after* the TCP connection succeeded
    /// (for example, the peer accepted TCP but timed out, closed, or spoke a different protocol).
    pub fn is_post_connect_signal_error(&self) -> bool {
        matches!(
            self,
            CoreError::SignalRead(_) | CoreError::Signaling(_) | CoreError::Json(_)
        )
    }
}

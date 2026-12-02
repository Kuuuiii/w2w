//! Desktop session engine integrating `w2w-core` (`str0m` WebRTC, LAN discovery, Overlay
//! scanner, STUN, HostConsentGuard, Diagnostics), encrypted Gaming Mode UDP (`W2U`/`W2I`),
//! full-duplex Android-compatible direct TCP streams (`"W2"`/`"WA"`/`"WK"`), and real-time audio.

mod controller;
mod engine;
mod host;
mod network;
mod self_test;
mod state;

use w2w_proto::VideoCodec;

pub use engine::DesktopEngine;
pub use network::{build_host_direct_qr_code, extract_direct_candidates};
pub use self_test::{run_headless_self_test, SelfTestReport};
pub use state::{
    ControllerPhase, ControllerSnapshot, DecodedRemoteFrame, HostPhase, HostSnapshot,
    NetworkSnapshot, PendingHostApproval, RemoteDisplayInfo, RepaintNotifier, TransportMode,
};

/// Human-readable display label for a [`VideoCodec`].
pub fn codec_display_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::Hevc => "HEVC",
        VideoCodec::Av1 => "AV1",
        VideoCodec::Jpeg => "JPEG",
        VideoCodec::Rgba => "RGBA",
    }
}

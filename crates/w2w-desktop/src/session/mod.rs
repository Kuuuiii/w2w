//! Desktop session engine integrating `w2w-core` (`str0m` WebRTC, LAN discovery, Overlay
//! scanner, STUN, HostConsentGuard, Diagnostics), encrypted Gaming Mode UDP (`W2U`/`W2I`),
//! full-duplex Android-compatible direct TCP streams (`"W2"`/`"WA"`/`"WK"`), and real-time audio.

mod controller;
mod engine;
mod host;
mod network;
mod self_test;
mod state;

use w2w_proto::{compose_capabilities, CapabilityProbeInput, VideoCodec};

pub use engine::DesktopEngine;
pub use network::{build_host_direct_qr_code, extract_direct_candidates};
pub use self_test::{run_headless_self_test, SelfTestReport};
pub use state::{
    ControllerPhase, ControllerSnapshot, DecodedRemoteFrame, HostPhase, HostSnapshot,
    NetworkSnapshot, PendingHostApproval, RemoteDisplayInfo, RepaintNotifier, TransportMode,
};

/// Compute honest dynamic runtime capabilities (NEVER statically claims unsupported hardware
/// features such as HEVC, AV1, HDR10, or GDR, and guarantees bit 31 is always 0).
pub(crate) fn local_capabilities() -> u32 {
    let hw = crate::gpu::NativeHwPipeline::probe_capabilities();
    compose_capabilities(&CapabilityProbeInput {
        codec_hevc: hw.hevc_hw_enc || hw.hevc_hw_dec,
        intra_refresh: hw.supports_gdr_enc,
        hdr10: hw.hdr10_display,
        codec_av1: hw.av1_hw_enc || hw.av1_hw_dec,
        chroma_444: false,
        audio_opus: false,
        bidir_mic: false,
        gamepad: false,
        gamepad_rumble: false,
        multi_monitor: false,
        color_metadata: false,
        subframe_slice: false,
    })
}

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

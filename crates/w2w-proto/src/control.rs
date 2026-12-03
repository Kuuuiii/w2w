use serde::{Deserialize, Serialize};

use crate::audio::AudioCodec;
use crate::error::ProtoError;
use crate::media::VideoCodec;
use crate::types::Platform;

/// Capability flag: peer supports on-demand keyframe requests (`ControlMessage::RequestKeyframe`).
pub const CAP_KEYFRAME_REQUEST: u32 = 1 << 0;

/// Capability flag: peer supports display geometry & rotation updates (`ControlMessage::DisplayInfo`).
pub const CAP_DISPLAY_INFO: u32 = 1 << 1;

/// Capability flag: peer supports low-latency control prioritization and bounded media queuing.
pub const CAP_LOW_LATENCY: u32 = 1 << 2;

/// Capability flag: peer supports encrypted direct UDP media transport (`W2U`).
pub const CAP_UDP_MEDIA: u32 = 1 << 3;

/// Capability flag: peer supports encrypted binary UDP input transport (`W2I`).
pub const CAP_BINARY_INPUT: u32 = 1 << 4;

/// Capability flag: peer supports striped XOR forward error correction (FEC).
pub const CAP_FEC: u32 = 1 << 5;

/// Capability flag: peer supports up to 240Hz Gaming Mode pacing and presentation.
pub const CAP_GAMING_240HZ: u32 = 1 << 6;

/// Capability flag: peer supports H.265 / HEVC video coding.
pub const CAP_CODEC_HEVC: u32 = 1 << 7;

/// Capability flag: peer supports intra-refresh low-latency encoding.
pub const CAP_INTRA_REFRESH: u32 = 1 << 8;

/// Capability flag: peer supports HDR10 display/transport signaling.
pub const CAP_HDR10: u32 = 1 << 9;

/// Capability flag: peer supports real-time audio streaming (`AudioFrame` + `ControlMessage::AudioConfig`).
pub const CAP_AUDIO: u32 = 1 << 10;

/// Capability flag: peer supports AV1 video coding.
pub const CAP_CODEC_AV1: u32 = 1 << 11;

/// Capability flag: peer supports 4:4:4 chroma subsampling.
pub const CAP_CHROMA_444: u32 = 1 << 12;

/// Capability flag: peer supports interleaved Cauchy Reed-Solomon FEC (`UdpPacketType::RsFecParity`).
pub const CAP_FEC_RS: u32 = 1 << 13;

/// Capability flag: peer supports Opus audio bitstream negotiation.
pub const CAP_AUDIO_OPUS: u32 = 1 << 14;

/// Capability flag: peer supports bidirectional microphone uplink (`UdpPacketType::MicAudioData`).
pub const CAP_BIDIR_MIC: u32 = 1 << 15;

/// Capability flag: peer supports virtual gamepad input (`GamingInputOpcode::GamepadState`).
pub const CAP_GAMEPAD: u32 = 1 << 16;

/// Capability flag: peer supports gamepad rumble feedback (`UdpPacketType::GamepadRumble`).
pub const CAP_GAMEPAD_RUMBLE: u32 = 1 << 17;

/// Capability flag: peer supports multi-monitor enumeration & switching (`DisplayList`/`SelectDisplay`).
pub const CAP_MULTI_MONITOR: u32 = 1 << 18;

/// Capability flag: peer supports DirectStream TCP `"WE"` 1-RTT AEAD framing.
pub const CAP_TCP_AEAD: u32 = 1 << 19;

/// Capability flag: peer supports per-frame pipeline stage telemetry (`UdpPacketType::FrameTelemetry`).
pub const CAP_STAGE_TELEMETRY: u32 = 1 << 20;

/// Capability flag: peer supports explicit color metadata signaling (`ControlMessage::VideoColorMetadata`).
pub const CAP_COLOR_METADATA: u32 = 1 << 21;

/// Capability flag: peer supports subframe slice streaming (`UdpPacketType::MediaSliceData`).
pub const CAP_SUBFRAME_SLICE: u32 = 1 << 22;

/// Permanently forbidden capability sign bit (`1 << 31`).
///
/// Never set so that capability bitmasks remain non-negative when bridged across signed 32-bit
/// runtimes (e.g. JVM/Kotlin `Int`). Always strip with [`sanitize_capabilities`].
pub const CAP_FORBIDDEN_SIGN_BIT: u32 = 1 << 31;

/// Strip the permanently forbidden sign bit (`1 << 31`) from a capability bitmask.
#[inline]
pub const fn sanitize_capabilities(caps: u32) -> u32 {
    caps & !CAP_FORBIDDEN_SIGN_BIT
}

/// Conservative baseline capabilities guaranteed by the core wire implementation without
/// claiming hardware-dependent features (HEVC, AV1, HDR10, GDR, 4:4:4, gamepad, etc.).
pub const BASELINE_CAPABILITIES: u32 = CAP_KEYFRAME_REQUEST
    | CAP_DISPLAY_INFO
    | CAP_LOW_LATENCY
    | CAP_UDP_MEDIA
    | CAP_BINARY_INPUT
    | CAP_FEC
    | CAP_GAMING_240HZ
    | CAP_AUDIO
    | CAP_FEC_RS
    | CAP_TCP_AEAD
    | CAP_STAGE_TELEMETRY;

/// Default conservative capability bitmask advertised when dynamic probing is not composed.
pub const LOCAL_CAPABILITIES: u32 = BASELINE_CAPABILITIES;

/// Hardware/platform probe results used by [`compose_capabilities`] to construct an honest
/// runtime capability bitmask (never statically claiming unsupported hardware features).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CapabilityProbeInput {
    pub codec_hevc: bool,
    pub intra_refresh: bool,
    pub hdr10: bool,
    pub codec_av1: bool,
    pub chroma_444: bool,
    pub audio_opus: bool,
    pub bidir_mic: bool,
    pub gamepad: bool,
    pub gamepad_rumble: bool,
    pub multi_monitor: bool,
    pub color_metadata: bool,
    pub subframe_slice: bool,
}

/// Compose an honest runtime capability bitmask from [`BASELINE_CAPABILITIES`] and hardware
/// probe results, guaranteeing [`CAP_FORBIDDEN_SIGN_BIT`] (`1 << 31`) is cleared.
pub const fn compose_capabilities(probe: &CapabilityProbeInput) -> u32 {
    let mut caps = BASELINE_CAPABILITIES;
    if probe.codec_hevc {
        caps |= CAP_CODEC_HEVC;
    }
    if probe.intra_refresh {
        caps |= CAP_INTRA_REFRESH;
    }
    if probe.hdr10 {
        caps |= CAP_HDR10;
    }
    if probe.codec_av1 {
        caps |= CAP_CODEC_AV1;
    }
    if probe.chroma_444 {
        caps |= CAP_CHROMA_444;
    }
    if probe.audio_opus {
        caps |= CAP_AUDIO_OPUS;
    }
    if probe.bidir_mic {
        caps |= CAP_BIDIR_MIC;
    }
    if probe.gamepad {
        caps |= CAP_GAMEPAD;
    }
    if probe.gamepad_rumble {
        caps |= CAP_GAMEPAD_RUMBLE;
    }
    if probe.multi_monitor {
        caps |= CAP_MULTI_MONITOR;
    }
    if probe.color_metadata {
        caps |= CAP_COLOR_METADATA;
    }
    if probe.subframe_slice {
        caps |= CAP_SUBFRAME_SLICE;
    }
    sanitize_capabilities(caps)
}

/// Asymmetric codec capability bitmask (`u16`) used in [`ControlMessage::DisplayCapabilities`].
pub const CODEC_BIT_H264_8_420: u16 = 1 << 0;
pub const CODEC_BIT_HEVC_8_420: u16 = 1 << 1;
pub const CODEC_BIT_HEVC_10_420: u16 = 1 << 2;
pub const CODEC_BIT_AV1_8_420: u16 = 1 << 3;
pub const CODEC_BIT_AV1_10_420: u16 = 1 << 4;
pub const CODEC_BIT_H264_8_444: u16 = 1 << 5;
pub const CODEC_BIT_HEVC_8_444: u16 = 1 << 6;
pub const CODEC_BIT_HEVC_10_444: u16 = 1 << 7;
pub const CODEC_BIT_AV1_8_444: u16 = 1 << 8;
pub const CODEC_BIT_AV1_10_444: u16 = 1 << 9;

/// Single monitor entry advertised in [`ControlMessage::DisplayList`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayEntry {
    pub id: String,
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub primary: bool,
    pub hdr10: bool,
}

fn default_one_f32() -> f32 {
    1.0
}

/// Pointer / touch action kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    Move,
    Down,
    Up,
    Scroll,
}

/// System navigation buttons exposed when controlling an Android device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AndroidNavButton {
    Back,
    Home,
    Recents,
    PowerDialog,
    Notifications,
}

/// Reliable ordered control channel messages exchanged over the `w2w-ctrl` DataChannel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    /// Sent by controller immediately after DataChannel opens to request host user confirmation.
    AuthRequest {
        controller_name: String,
        controller_platform: Platform,
        sas_code: String,
        #[serde(default)]
        caps: u32,
    },
    /// Sent by host after local user explicitly accepts or rejects the session.
    AuthDecision {
        accepted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default)]
        caps: u32,
    },
    /// Normalized pointer/touch event (`x_norm`, `y_norm` in `0.0..=1.0`).
    PointerEvent {
        action: PointerAction,
        x_norm: f32,
        y_norm: f32,
        /// 0=primary/left, 1=secondary/right, 2=middle
        button: u8,
        /// Vertical scroll delta (positive = up, negative = down)
        delta_y: f32,
    },
    /// Keyboard event using cross-platform key code + modifier bitmask
    /// (bit0=Shift, bit1=Ctrl, bit2=Alt, bit3=Meta/Super).
    KeyEvent {
        key_code: u32,
        pressed: bool,
        modifiers: u8,
    },
    /// Android system navigation bar action.
    AndroidNavAction { action: AndroidNavButton },
    /// Latency & liveness probe.
    Ping { seq: u64, sent_ms: u64 },
    /// Reply to [`ControlMessage::Ping`].
    Pong { seq: u64, echoed_ms: u64 },
    /// Graceful session termination notification.
    Disconnect { reason: String },
    /// Media frame receipt acknowledgment for adaptive bitrate / health tracking.
    FrameAck { seq: u32, received_ms: u64 },
    /// Request the host video encoder to emit an immediate keyframe (IDR / full refresh).
    RequestKeyframe,
    /// Host display dimensions, clockwise rotation, and normalized active content rectangle.
    DisplayInfo {
        width: u16,
        height: u16,
        rotation_deg: u16,
        #[serde(default)]
        content_left: f32,
        #[serde(default)]
        content_top: f32,
        #[serde(default = "default_one_f32")]
        content_right: f32,
        #[serde(default = "default_one_f32")]
        content_bottom: f32,
    },
    /// Advertised display & decoder hardware capabilities for Gaming Mode negotiation.
    DisplayCapabilities {
        max_width: u16,
        max_height: u16,
        max_refresh_hz: u16,
        supports_hevc: bool,
        supports_hdr10: bool,
        #[serde(default)]
        enc_codecs: u16,
        #[serde(default)]
        dec_codecs: u16,
        #[serde(default)]
        hdr10_display: bool,
        #[serde(default)]
        supports_gdr_enc: bool,
        #[serde(default)]
        supports_gdr_dec: bool,
        #[serde(default)]
        gamepad_backend: String,
    },
    /// Offer to open a direct encrypted UDP Gaming Mode media/input channel.
    GamingChannelOffer {
        udp_port: u16,
        pubkey_sec1_b64: String,
        preferred_codec: VideoCodec,
        target_fps: u16,
        target_bitrate_kbps: u32,
        gaming_mode: bool,
    },
    /// Acceptance or rejection of a [`ControlMessage::GamingChannelOffer`].
    GamingChannelAccept {
        udp_port: u16,
        pubkey_sec1_b64: String,
        selected_codec: VideoCodec,
        accepted_fps: u16,
        accepted: bool,
    },
    /// Runtime Gaming Mode configuration update (toggle, FPS, bitrate, codec).
    GamingModeConfig {
        enabled: bool,
        target_fps: u16,
        target_bitrate_kbps: u32,
        preferred_codec: VideoCodec,
    },
    /// Real-time audio streaming negotiation and runtime enable/disable toggle.
    AudioConfig {
        enabled: bool,
        sample_rate_hz: u16,
        channels: u8,
        codec: AudioCodec,
        frame_duration_ms: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_duration_us: Option<u32>,
    },
    /// Host-advertised list of available monitors and active switching capability.
    DisplayList {
        active_id: String,
        /// `"direct_switch"` or `"portal_reprompt"`.
        switch_mode: String,
        displays: Vec<DisplayEntry>,
    },
    /// Controller request to switch the host capture source to a specific display.
    SelectDisplay { display_id: String },
    /// Host response indicating whether a [`ControlMessage::SelectDisplay`] succeeded.
    DisplaySwitchResult {
        display_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Explicit video colorimetry and HDR10 static metadata for the active stream.
    VideoColorMetadata {
        bit_depth: u8,
        chroma: String,
        primaries: u8,
        transfer: u8,
        matrix: u8,
        full_range: bool,
        max_cll: u16,
        max_fall: u16,
    },
}

impl ControlMessage {
    /// Validate invariants such as normalized pointer bounds (`0.0..=1.0`).
    pub fn validate(&self) -> Result<(), ProtoError> {
        match self {
            ControlMessage::PointerEvent {
                x_norm,
                y_norm,
                delta_y,
                ..
            } => {
                if !x_norm.is_finite() || !(*x_norm >= 0.0 && *x_norm <= 1.0) {
                    return Err(ProtoError::InvalidField(format!(
                        "x_norm out of 0.0..=1.0 range: {x_norm}"
                    )));
                }
                if !y_norm.is_finite() || !(*y_norm >= 0.0 && *y_norm <= 1.0) {
                    return Err(ProtoError::InvalidField(format!(
                        "y_norm out of 0.0..=1.0 range: {y_norm}"
                    )));
                }
                if !delta_y.is_finite() {
                    return Err(ProtoError::InvalidField(format!(
                        "delta_y must be finite: {delta_y}"
                    )));
                }
            }
            ControlMessage::AuthRequest {
                controller_name,
                sas_code,
                ..
            } => {
                if controller_name.trim().is_empty() {
                    return Err(ProtoError::InvalidField(
                        "controller_name must not be empty".into(),
                    ));
                }
                if sas_code.len() != 4 || !sas_code.chars().all(|c| c.is_ascii_digit()) {
                    return Err(ProtoError::InvalidField(format!(
                        "sas_code must be exactly 4 ASCII digits, got '{sas_code}'"
                    )));
                }
            }
            ControlMessage::DisplayInfo {
                content_left,
                content_top,
                content_right,
                content_bottom,
                ..
            } => {
                for (name, val) in [
                    ("content_left", *content_left),
                    ("content_top", *content_top),
                    ("content_right", *content_right),
                    ("content_bottom", *content_bottom),
                ] {
                    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
                        return Err(ProtoError::InvalidField(format!(
                            "{name} out of 0.0..=1.0 range: {val}"
                        )));
                    }
                }
                if content_left > content_right {
                    return Err(ProtoError::InvalidField(format!(
                        "content_left ({content_left}) > content_right ({content_right})"
                    )));
                }
                if content_top > content_bottom {
                    return Err(ProtoError::InvalidField(format!(
                        "content_top ({content_top}) > content_bottom ({content_bottom})"
                    )));
                }
            }
            ControlMessage::DisplayCapabilities {
                max_width,
                max_height,
                max_refresh_hz,
                ..
            } => {
                if *max_width == 0 || *max_height == 0 {
                    return Err(ProtoError::InvalidField(format!(
                        "display capabilities dimensions must be non-zero: {max_width}x{max_height}"
                    )));
                }
                if *max_refresh_hz == 0 {
                    return Err(ProtoError::InvalidField(
                        "max_refresh_hz must be non-zero".into(),
                    ));
                }
            }
            ControlMessage::GamingChannelOffer {
                udp_port,
                pubkey_sec1_b64,
                target_fps,
                target_bitrate_kbps,
                ..
            } => {
                if *udp_port == 0 {
                    return Err(ProtoError::InvalidField(
                        "gaming_channel_offer udp_port must be non-zero".into(),
                    ));
                }
                if pubkey_sec1_b64.trim().is_empty() {
                    return Err(ProtoError::InvalidField(
                        "gaming_channel_offer pubkey_sec1_b64 must not be empty".into(),
                    ));
                }
                if *target_fps == 0 {
                    return Err(ProtoError::InvalidField(
                        "gaming_channel_offer target_fps must be non-zero".into(),
                    ));
                }
                if *target_bitrate_kbps == 0 {
                    return Err(ProtoError::InvalidField(
                        "gaming_channel_offer target_bitrate_kbps must be non-zero".into(),
                    ));
                }
            }
            ControlMessage::GamingChannelAccept {
                udp_port,
                pubkey_sec1_b64,
                accepted_fps,
                accepted,
                ..
            } => {
                if *accepted {
                    if *udp_port == 0 {
                        return Err(ProtoError::InvalidField(
                            "accepted gaming_channel_accept udp_port must be non-zero".into(),
                        ));
                    }
                    if pubkey_sec1_b64.trim().is_empty() {
                        return Err(ProtoError::InvalidField(
                            "accepted gaming_channel_accept pubkey_sec1_b64 must not be empty"
                                .into(),
                        ));
                    }
                    if *accepted_fps == 0 {
                        return Err(ProtoError::InvalidField(
                            "accepted gaming_channel_accept accepted_fps must be non-zero".into(),
                        ));
                    }
                }
            }
            ControlMessage::GamingModeConfig {
                enabled,
                target_fps,
                target_bitrate_kbps,
                ..
            } => {
                if *enabled {
                    if *target_fps == 0 {
                        return Err(ProtoError::InvalidField(
                            "enabled gaming_mode_config target_fps must be non-zero".into(),
                        ));
                    }
                    if *target_bitrate_kbps == 0 {
                        return Err(ProtoError::InvalidField(
                            "enabled gaming_mode_config target_bitrate_kbps must be non-zero"
                                .into(),
                        ));
                    }
                }
            }
            ControlMessage::AudioConfig {
                enabled: true,
                sample_rate_hz,
                channels,
                frame_duration_ms,
                frame_duration_us,
                ..
            } => {
                if *sample_rate_hz == 0 {
                    return Err(ProtoError::InvalidField(
                        "enabled audio_config sample_rate_hz must be non-zero".into(),
                    ));
                }
                if *channels != 1 && *channels != 2 {
                    return Err(ProtoError::InvalidField(format!(
                        "enabled audio_config channels must be 1 or 2, got {channels}"
                    )));
                }
                if *frame_duration_ms == 0 || *frame_duration_ms > 100 {
                    return Err(ProtoError::InvalidField(format!(
                        "enabled audio_config frame_duration_ms must be 1..=100, got {frame_duration_ms}"
                    )));
                }
                if let Some(us) = frame_duration_us {
                    if !(1_000..=100_000).contains(us) {
                        return Err(ProtoError::InvalidField(format!(
                            "enabled audio_config frame_duration_us must be 1_000..=100_000, got {us}"
                        )));
                    }
                }
            }
            ControlMessage::DisplayList {
                switch_mode,
                displays,
                ..
            } => {
                if switch_mode != "direct_switch" && switch_mode != "portal_reprompt" {
                    return Err(ProtoError::InvalidField(format!(
                        "display_list switch_mode must be 'direct_switch' or 'portal_reprompt', got '{switch_mode}'"
                    )));
                }
                for d in displays {
                    if d.id.trim().is_empty() {
                        return Err(ProtoError::InvalidField(
                            "display_list entry id must not be empty".into(),
                        ));
                    }
                    if d.width == 0 || d.height == 0 || d.refresh_hz == 0 {
                        return Err(ProtoError::InvalidField(format!(
                            "display_list entry '{}' dimensions/refresh must be non-zero ({}x{}@{}Hz)",
                            d.id, d.width, d.height, d.refresh_hz
                        )));
                    }
                }
            }
            ControlMessage::SelectDisplay { display_id } => {
                if display_id.trim().is_empty() {
                    return Err(ProtoError::InvalidField(
                        "select_display display_id must not be empty".into(),
                    ));
                }
            }
            ControlMessage::DisplaySwitchResult { display_id, .. } => {
                if display_id.trim().is_empty() {
                    return Err(ProtoError::InvalidField(
                        "display_switch_result display_id must not be empty".into(),
                    ));
                }
            }
            ControlMessage::VideoColorMetadata {
                bit_depth, chroma, ..
            } => {
                if !matches!(*bit_depth, 8 | 10 | 12) {
                    return Err(ProtoError::InvalidField(format!(
                        "video_color_metadata bit_depth must be 8, 10, or 12, got {bit_depth}"
                    )));
                }
                if chroma.trim().is_empty() {
                    return Err(ProtoError::InvalidField(
                        "video_color_metadata chroma must not be empty".into(),
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// True if this message triggers remote input injection on the host.
    pub fn is_input_injection(&self) -> bool {
        matches!(
            self,
            ControlMessage::PointerEvent { .. }
                | ControlMessage::KeyEvent { .. }
                | ControlMessage::AndroidNavAction { .. }
        )
    }

    /// Encode message as UTF-8 JSON bytes after validation.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, ProtoError> {
        self.validate()?;
        Ok(serde_json::to_vec(self)?)
    }

    /// Decode message from UTF-8 JSON bytes and validate invariants.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, ProtoError> {
        let msg: Self = serde_json::from_slice(bytes)?;
        msg.validate()?;
        Ok(msg)
    }

    /// Decode message from UTF-8 JSON bytes while gracefully skipping unknown future `"type"` tags.
    ///
    /// Returns:
    /// - `Ok(Some(msg))` for any known, valid [`ControlMessage`] variant.
    /// - `Ok(None)` if the JSON object has an unrecognized string `"type"` from a newer peer.
    /// - `Err(_)` if the payload is malformed JSON, missing `"type"`, or fails field validation.
    pub fn from_json_tolerant(bytes: &[u8]) -> Result<Option<Self>, ProtoError> {
        let value: serde_json::Value = serde_json::from_slice(bytes)?;
        let Some(msg_type) = value.get("type").and_then(|v| v.as_str()) else {
            return Err(ProtoError::InvalidField(
                "control message missing string 'type' field".into(),
            ));
        };
        match msg_type {
            "auth_request"
            | "auth_decision"
            | "pointer_event"
            | "key_event"
            | "android_nav_action"
            | "ping"
            | "pong"
            | "disconnect"
            | "frame_ack"
            | "request_keyframe"
            | "display_info"
            | "display_capabilities"
            | "gaming_channel_offer"
            | "gaming_channel_accept"
            | "gaming_mode_config"
            | "audio_config"
            | "display_list"
            | "select_display"
            | "display_switch_result"
            | "video_color_metadata" => {
                let msg: Self = serde_json::from_value(value)?;
                msg.validate()?;
                Ok(Some(msg))
            }
            _ => Ok(None),
        }
    }
}

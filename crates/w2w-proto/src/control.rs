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

/// Combined capability bitmask advertised by this build.
pub const LOCAL_CAPABILITIES: u32 = CAP_KEYFRAME_REQUEST
    | CAP_DISPLAY_INFO
    | CAP_LOW_LATENCY
    | CAP_UDP_MEDIA
    | CAP_BINARY_INPUT
    | CAP_FEC
    | CAP_GAMING_240HZ
    | CAP_CODEC_HEVC
    | CAP_INTRA_REFRESH
    | CAP_HDR10
    | CAP_AUDIO;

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
            | "audio_config" => {
                let msg: Self = serde_json::from_value(value)?;
                msg.validate()?;
                Ok(Some(msg))
            }
            _ => Ok(None),
        }
    }
}

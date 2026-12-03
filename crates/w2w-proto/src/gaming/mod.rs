//! Zero-allocation binary wire protocol for w2w Gaming Mode
//! (direct encrypted UDP media/audio `W2U` + binary input `W2I` + USB HID 6-KRO reconciliation).
//!
//! All multi-byte integers are encoded in big-endian (network byte order) to match Android Kotlin
//! `ByteBuffer` byte-for-byte.

pub mod hid_kro;
pub mod input_wire;
pub mod media_wire;

/// 3-byte envelope magic for encrypted UDP Gaming Mode media/control/audio packets (`"W2U"`).
pub const UDP_MEDIA_MAGIC: [u8; 3] = *b"W2U";

/// 3-byte envelope magic for encrypted UDP Gaming Mode binary input packets (`"W2I"`).
pub const UDP_INPUT_MAGIC: [u8; 3] = *b"W2I";

/// Fixed unencrypted (AAD-authenticated) UDP envelope header length in bytes:
/// `[0..3] magic`, `[3] packet_type`, `[4..12] packet_seq (u64 BE)`.
pub const UDP_ENVELOPE_HEADER_LEN: usize = 12;

/// AES-128-GCM authentication tag length in bytes.
pub const UDP_GCM_TAG_LEN: usize = 16;

/// Path-MTU-safe maximum UDP datagram length in bytes (IPv4/IPv6/VPN safe).
pub const UDP_MAX_DATAGRAM_LEN: usize = 1200;

/// Maximum plaintext payload length inside one UDP datagram (`1200 - 12 - 16 = 1172`).
pub const UDP_MAX_PLAINTEXT_LEN: usize =
    UDP_MAX_DATAGRAM_LEN - UDP_ENVELOPE_HEADER_LEN - UDP_GCM_TAG_LEN;

/// Fixed binary header length of [`MediaDataHeader`] in bytes.
pub const UDP_MEDIA_DATA_HEADER_LEN: usize = 26;

/// Maximum encoded video shard bytes per [`UdpPacketType::MediaData`] datagram (`1172 - 26 = 1146`).
pub const UDP_MAX_SHARD_PAYLOAD: usize = UDP_MAX_PLAINTEXT_LEN - UDP_MEDIA_DATA_HEADER_LEN;

/// Fixed binary header length of [`FecParityHeader`] in bytes.
pub const UDP_FEC_HEADER_LEN: usize = 14;

/// Fixed binary header length of [`RsFecParityHeader`] in bytes.
pub const UDP_RS_FEC_HEADER_LEN: usize = 18;

/// RS-FEC profile 0: Interleaved Cauchy Reed-Solomon over `GF(2^8)` (primitive polynomial `0x11D`).
pub const RS_FEC_PROFILE_CAUCHY_GF256: u8 = 0;

/// Fixed binary length of [`GamepadRumblePacket`] in bytes.
pub const UDP_GAMEPAD_RUMBLE_LEN: usize = 12;

/// [`GamepadRumblePacket::flags`] bit 0: stop all rumble motors immediately.
pub const GAMEPAD_RUMBLE_FLAG_STOP_ALL: u8 = 0x01;

/// Maximum permitted gamepad rumble motor duration in milliseconds (motor safety clamp).
pub const GAMEPAD_RUMBLE_MAX_DURATION_MS: u16 = 2_000;

/// Fixed binary header length of [`MediaSliceHeader`] in bytes.
pub const UDP_MEDIA_SLICE_HEADER_LEN: usize = 30;

/// Maximum encoded slice shard payload bytes per [`UdpPacketType::MediaSliceData`] datagram
/// (`1172 - 30 = 1142`).
pub const UDP_MAX_SLICE_SHARD_PAYLOAD: usize = UDP_MAX_PLAINTEXT_LEN - UDP_MEDIA_SLICE_HEADER_LEN;

/// [`MediaSliceHeader::slice_flags`] bit 0: this slice terminates the current video frame.
pub const MEDIA_SLICE_FLAG_FRAME_END: u8 = 0x01;

/// [`MediaSliceHeader::slice_flags`] bit 1: this slice carries a GDR intra-refresh wave.
pub const MEDIA_SLICE_FLAG_GDR_WAVE: u8 = 0x02;

/// Fixed binary length of [`FrameTelemetryPacket`] in bytes.
pub const UDP_FRAME_TELEMETRY_LEN: usize = 14;

/// Fixed plaintext payload length of every [`GamingInputPacket`] in bytes.
pub const UDP_INPUT_PAYLOAD_LEN: usize = 24;

/// [`GamingInputPacket::GamepadState::flags`] bit 0: virtual controller slot is connected.
pub const GAMEPAD_FLAG_CONNECTED: u8 = 0x01;

/// Maximum gamepad slot index (`0..=3` -> 4 simultaneous virtual controllers).
pub const GAMEPAD_MAX_PAD_IDX: u8 = 3;

/// Maximum number of missing shard indices carried in a single [`NackPacket`].
pub const UDP_NACK_MAX_MISSING: usize = 32;

/// Fixed binary length of [`FeedbackPacket`] in bytes.
pub const UDP_FEEDBACK_LEN: usize = 24;

/// Fixed binary length of [`ProbePacket`] in bytes.
pub const UDP_PROBE_LEN: usize = 16;

/// [`FeedbackPacket::flags`] bit 0: receiver requests an immediate IDR keyframe.
pub const FEEDBACK_FLAG_REQUEST_IDR: u16 = 0x0001;

/// [`FeedbackPacket::flags`] bit 1: receiver requests a Gradual Decoding Refresh (GDR) wave.
pub const FEEDBACK_FLAG_REQUEST_GDR: u16 = 0x0002;

/// [`FeedbackPacket::flags`] bit 2: receiver observed consecutive burst packet loss.
pub const FEEDBACK_FLAG_BURST_LOSS: u16 = 0x0004;

pub use hid_kro::{
    hid_usage_to_win_scancode, hid_usage_to_win_vk, win_vk_to_hid_usage, KeyChange, KeyDelta6Kro,
    KeyState6Kro,
};
pub use input_wire::{GamingInputOpcode, GamingInputPacket};
pub use media_wire::{
    FecParityHeader, FeedbackPacket, FrameTelemetryPacket, GamepadRumblePacket, MediaDataHeader,
    MediaSliceHeader, NackPacket, ProbePacket, RsFecParityHeader, UdpEnvelopeHeader, UdpPacketType,
};

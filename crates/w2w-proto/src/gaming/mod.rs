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

/// Fixed plaintext payload length of every [`GamingInputPacket`] in bytes.
pub const UDP_INPUT_PAYLOAD_LEN: usize = 24;

/// Maximum number of missing shard indices carried in a single [`NackPacket`].
pub const UDP_NACK_MAX_MISSING: usize = 32;

/// Fixed binary length of [`FeedbackPacket`] in bytes.
pub const UDP_FEEDBACK_LEN: usize = 24;

/// Fixed binary length of [`ProbePacket`] in bytes.
pub const UDP_PROBE_LEN: usize = 16;

/// [`FeedbackPacket::flags`] bit 0: receiver requests an immediate IDR keyframe.
pub const FEEDBACK_FLAG_REQUEST_IDR: u16 = 0x0001;

pub use hid_kro::{
    hid_usage_to_win_scancode, hid_usage_to_win_vk, win_vk_to_hid_usage, KeyChange, KeyDelta6Kro,
    KeyState6Kro,
};
pub use input_wire::{GamingInputOpcode, GamingInputPacket};
pub use media_wire::{
    FecParityHeader, FeedbackPacket, MediaDataHeader, NackPacket, ProbePacket, UdpEnvelopeHeader,
    UdpPacketType,
};

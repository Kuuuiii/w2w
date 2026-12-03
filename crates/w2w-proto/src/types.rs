use serde::{Deserialize, Serialize};
use std::fmt;

/// Current w2w wire protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Default UDP port for LAN automatic discovery beacons.
pub const LAN_DISCOVERY_PORT: u16 = 47820;

/// Site-local IPv4 multicast group used alongside broadcast for LAN discovery.
pub const LAN_MULTICAST_ADDR_V4: &str = "239.255.47.82";

/// Prefix for serverless compact offline signaling codes.
pub const OFFLINE_SIGNAL_PREFIX: &str = "w2w1:";

/// Two-byte magic header for every unified cross-platform media frame.
pub const MEDIA_FRAME_MAGIC: [u8; 2] = *b"W2";

/// Two-byte magic header for chunked DataChannel media packets.
pub const MEDIA_CHUNK_MAGIC: [u8; 2] = *b"WC";

/// Fixed binary header size of [`crate::MediaFrameHeader`] in bytes.
pub const MEDIA_FRAME_HEADER_LEN: usize = 24;

/// Fixed binary header size of [`crate::MediaChunk`] in bytes.
pub const MEDIA_CHUNK_HEADER_LEN: usize = 12;

/// Target platform identifier shared across Windows, Linux, macOS, Android, and iOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
    #[serde(rename = "macos", alias = "darwin")]
    MacOS,
    Android,
    Ios,
}

impl Platform {
    /// Detect the compile-time target platform.
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Platform::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Platform::MacOS
        }
        #[cfg(target_os = "android")]
        {
            Platform::Android
        }
        #[cfg(target_os = "ios")]
        {
            Platform::Ios
        }
        #[cfg(all(
            not(target_os = "windows"),
            not(target_os = "macos"),
            not(target_os = "android"),
            not(target_os = "ios")
        ))]
        {
            Platform::Linux
        }
    }

    /// Human-friendly display name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Platform::Windows => "windows",
            Platform::Linux => "linux",
            Platform::MacOS => "macos",
            Platform::Android => "android",
            Platform::Ios => "ios",
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// UDP 47820 LAN discovery beacon broadcast every ~2 seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanBeacon {
    /// Wire protocol version (`PROTOCOL_VERSION = 1`).
    pub v: u8,
    /// Ephemeral or stable per-device UUID/ID used to deduplicate peers.
    pub device_id: String,
    /// Human-readable device hostname or alias.
    pub device_name: String,
    /// Operating system platform.
    pub platform: Platform,
    /// On-demand TCP signaling port (0 when not armed as host).
    #[serde(alias = "listen_port")]
    pub signal_port: u16,
    /// True only when the local user explicitly clicked "Allow Assistance / Host Ready".
    pub host_ready: bool,
    /// Local Overlay IP addresses (Tailscale / ZeroTier / WireGuard / EasyTier) if present.
    #[serde(default)]
    pub overlay_ips: Vec<String>,
    /// Optional DTLS/identity public key fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pubkey_fp: Option<String>,
}

impl LanBeacon {
    /// Construct a v1 LAN beacon.
    pub fn new(
        device_id: impl Into<String>,
        device_name: impl Into<String>,
        platform: Platform,
        signal_port: u16,
        host_ready: bool,
        overlay_ips: Vec<String>,
    ) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            device_id: device_id.into(),
            device_name: device_name.into(),
            platform,
            signal_port,
            host_ready,
            overlay_ips,
            pubkey_fp: None,
        }
    }
}

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::Platform;

/// Severity level for structured connection diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

/// Simplified NAT mapping classification returned by dual-STUN probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NatType {
    OpenInternet,
    FullCone,
    RestrictedCone,
    PortRestrictedCone,
    Symmetric,
    UdpBlocked,
    Unknown,
}

impl NatType {
    /// Human-readable short label.
    pub fn as_str(&self) -> &'static str {
        match self {
            NatType::OpenInternet => "open_internet",
            NatType::FullCone => "full_cone",
            NatType::RestrictedCone => "restricted_cone",
            NatType::PortRestrictedCone => "port_restricted_cone",
            NatType::Symmetric => "symmetric",
            NatType::UdpBlocked => "udp_blocked",
            NatType::Unknown => "unknown",
        }
    }
}

/// Summary of an endpoint's network capabilities used to generate actionable diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkProfile {
    pub platform: Platform,
    #[serde(default)]
    pub has_lan_ipv4: bool,
    #[serde(default)]
    pub has_global_ipv6: bool,
    #[serde(default)]
    pub overlay_ips: Vec<String>,
    #[serde(default = "default_nat_type")]
    pub nat_type: NatType,
    #[serde(default)]
    pub is_cellular: bool,
    #[serde(default)]
    pub public_endpoints: Vec<String>,
}

fn default_nat_type() -> NatType {
    NatType::Unknown
}

impl NetworkProfile {
    /// Format a compact human-readable network summary string.
    pub fn summary(&self) -> String {
        let mut parts = vec![self.platform.as_str().to_string()];
        if !self.overlay_ips.is_empty() {
            parts.push(format!("overlay({})", self.overlay_ips.len()));
        }
        if self.has_global_ipv6 {
            parts.push("ipv6".to_string());
        }
        if self.is_cellular {
            parts.push("cellular".to_string());
        } else if self.has_lan_ipv4 {
            parts.push("lan/wifi".to_string());
        }
        parts.push(format!("nat={}", self.nat_type.as_str()));
        parts.join(", ")
    }
}

/// First-class structured diagnostic output emitted on every connection attempt or failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticTriplet {
    pub local_net: String,
    pub remote_net: String,
    pub failure_reason: String,
    pub suggested_action: String,
    pub severity: DiagnosticSeverity,
}

/// Compute a deterministic, order-independent 4-digit SAS verification code (`"0000"`..=`"9999"`)
/// from the two session nonces exchanged in Offer and Answer.
///
/// Both Host and Controller obtain the exact same 4-digit code regardless of argument order.
pub fn compute_sas_code(nonce_a: &str, nonce_b: &str) -> String {
    let (first, second) = if nonce_a <= nonce_b {
        (nonce_a, nonce_b)
    } else {
        (nonce_b, nonce_a)
    };
    let mut hasher = Sha256::new();
    hasher.update(b"w2w-sas-v1:");
    hasher.update(first.as_bytes());
    hasher.update(b":");
    hasher.update(second.as_bytes());
    let digest = hasher.finalize();
    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 10_000;
    format!("{num:04}")
}

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

/// Classification of a locally discovered network interface address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressKind {
    /// Overlay mesh VPN interface (Tailscale, ZeroTier, WireGuard, EasyTier, etc.).
    Overlay,
    /// RFC 1918 private LAN address (10/8, 172.16/12, 192.168/16).
    LanPrivate,
    /// Globally routable IPv6 unicast address.
    GlobalIpv6,
    /// Globally routable IPv4 address.
    GlobalIpv4,
    /// Link-local address (169.254/16 or fe80::/10).
    LinkLocal,
    /// Loopback address (127.0.0.1 or ::1).
    Loopback,
}

/// Information about a single local interface IP discovered by [`OverlayScanner`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalInterfaceInfo {
    pub name: String,
    pub ip: IpAddr,
    pub kind: AddressKind,
}

/// Cross-platform network interface scanner that detects local Overlay tunnels (Tailscale,
/// ZeroTier, WireGuard, EasyTier, `tun`/`utun`) without ever creating or hijacking a VPN.
pub struct OverlayScanner;

impl OverlayScanner {
    /// Scan all local network interfaces and classify their IP addresses.
    pub fn scan() -> Vec<LocalInterfaceInfo> {
        let Ok(ifaces) = if_addrs::get_if_addrs() else {
            return Vec::new();
        };

        let mut results = Vec::new();
        for iface in ifaces {
            let ip = iface.ip();
            let kind = classify_interface_ip(&iface.name, ip);
            results.push(LocalInterfaceInfo {
                name: iface.name,
                ip,
                kind,
            });
        }
        results
    }

    /// Return all detected Overlay IP addresses (deduplicated).
    pub fn scan_overlay_ips() -> Vec<IpAddr> {
        dedup_ips(
            Self::scan()
                .into_iter()
                .filter(|info| info.kind == AddressKind::Overlay)
                .map(|info| info.ip),
        )
    }

    /// Return all RFC 1918 LAN private IP addresses (deduplicated).
    pub fn scan_lan_ips() -> Vec<IpAddr> {
        dedup_ips(
            Self::scan()
                .into_iter()
                .filter(|info| info.kind == AddressKind::LanPrivate)
                .map(|info| info.ip),
        )
    }

    /// Return all globally routable IPv6 unicast addresses (deduplicated).
    pub fn scan_global_ipv6() -> Vec<Ipv6Addr> {
        let mut seen = Vec::new();
        for info in Self::scan() {
            if info.kind == AddressKind::GlobalIpv6 {
                if let IpAddr::V6(v6) = info.ip {
                    if !seen.contains(&v6) {
                        seen.push(v6);
                    }
                }
            }
        }
        seen
    }

    /// Return candidate IPs ordered by w2w path preference:
    /// `Overlay` -> `LanPrivate` -> `GlobalIpv6` -> `GlobalIpv4`.
    pub fn prioritized_candidate_ips() -> Vec<(IpAddr, AddressKind)> {
        let mut items: Vec<(IpAddr, AddressKind)> = Self::scan()
            .into_iter()
            .filter(|info| {
                matches!(
                    info.kind,
                    AddressKind::Overlay
                        | AddressKind::LanPrivate
                        | AddressKind::GlobalIpv6
                        | AddressKind::GlobalIpv4
                )
            })
            .map(|info| (info.ip, info.kind))
            .collect();

        items.sort_by_key(|(_, kind)| *kind);
        let mut deduped = Vec::new();
        for item in items {
            if !deduped.iter().any(|(ip, _)| *ip == item.0) {
                deduped.push(item);
            }
        }
        deduped
    }
}

/// Classify a single `(interface_name, ip)` pair according to SPEC §2.1 L1.5 rules.
pub fn classify_interface_ip(iface_name: &str, ip: IpAddr) -> AddressKind {
    if ip.is_loopback() {
        return AddressKind::Loopback;
    }

    let overlay_name = is_overlay_interface_name(iface_name);

    match ip {
        IpAddr::V4(v4) => {
            if v4.is_link_local() {
                return AddressKind::LinkLocal;
            }
            if is_cgnat_overlay_v4(v4) || (overlay_name && !v4.is_unspecified()) {
                return AddressKind::Overlay;
            }
            if v4.is_private() {
                return AddressKind::LanPrivate;
            }
            AddressKind::GlobalIpv4
        }
        IpAddr::V6(v6) => {
            if is_ipv6_link_local(v6) {
                return AddressKind::LinkLocal;
            }
            if is_tailscale_ipv6(v6) || (overlay_name && is_ipv6_ula(v6)) {
                return AddressKind::Overlay;
            }
            if is_ipv6_ula(v6) {
                return AddressKind::LanPrivate;
            }
            if is_ipv6_global_unicast(v6) {
                return AddressKind::GlobalIpv6;
            }
            AddressKind::LinkLocal
        }
    }
}

/// Matches known Overlay interface name prefixes: `tailscale`, `zt`, `wg`, `et` (EasyTier,
/// excluding `eth*`/`ethernet`), `tun`, `utun`, `easytier`, `zerotier`.
pub fn is_overlay_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let is_easytier_short = lower == "et"
        || (lower.starts_with("et")
            && !lower.starts_with("eth")
            && lower
                .as_bytes()
                .get(2)
                .is_some_and(|b| b.is_ascii_digit() || *b == b'-' || *b == b'_'));

    lower.starts_with("tailscale")
        || lower.starts_with("zt")
        || lower.starts_with("zerotier")
        || lower.starts_with("wg")
        || is_easytier_short
        || lower.starts_with("easytier")
        || lower.starts_with("tun")
        || lower.starts_with("utun")
        || lower.contains("tailscale")
        || lower.contains("zerotier")
        || lower.contains("wireguard")
        || lower.contains("easytier")
}

/// Matches `100.64.0.0/10` (RFC 6598 CGNAT space used by Tailscale, EasyTier, Headscale, etc.).
pub fn is_cgnat_overlay_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xC0) == 64
}

/// Matches Tailscale's IPv6 ULA prefix `fd7a:115c:a1e0::/48`.
pub fn is_tailscale_ipv6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

fn is_ipv6_link_local(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xffc0) == 0xfe80
}

fn is_ipv6_ula(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00
}

fn is_ipv6_global_unicast(ip: Ipv6Addr) -> bool {
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_multicast()
        && !is_ipv6_link_local(ip)
        && !is_ipv6_ula(ip)
        && (ip.segments()[0] & 0xe000) == 0x2000
}

fn dedup_ips(iter: impl Iterator<Item = IpAddr>) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for ip in iter {
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

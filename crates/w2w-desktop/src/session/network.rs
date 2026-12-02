//! Network interface scanning, passive UDP 47820 LAN discovery, Host QR candidate encoding/parsing,
//! transport fallback heuristics, and lightweight utilities.

use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::RngCore;
use w2w_core::{
    diagnose_single_endpoint, AddressKind, CoreError, LanDiscoverer, LocalInterfaceInfo,
    OverlayScanner, DEFAULT_PEER_TTL,
};
use w2w_proto::{
    encode_signal, CompactSignal, LanBeacon, NatType, NetworkProfile, Platform, SignalRole,
    PROTOCOL_VERSION,
};

use super::state::{NetworkSnapshot, SessionStore};

/// Background UDP 47820 LAN beacon & local interface polling loop (paused during Gaming Mode).
pub(crate) fn run_discovery_loop(shared: Arc<SessionStore>) {
    let device_id = shared.network.lock().unwrap().device_id.clone();
    let mut discoverer = LanDiscoverer::bind_default(&device_id)
        .or_else(|_| LanDiscoverer::bind_port(0, &device_id))
        .ok()
        .map(|d| d.with_pause_flag(Arc::clone(&shared.lan_discovery_paused)));

    let mut last_broadcast = Instant::now() - Duration::from_secs(10);
    let mut last_iface_scan = Instant::now();

    while !shared.shutdown_flag.load(Ordering::Relaxed) {
        // Completely suspend LAN UDP discovery & interface scans during active Gaming Mode!
        if shared.lan_discovery_paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(250));
            continue;
        }
        if last_iface_scan.elapsed() >= Duration::from_secs(8) {
            last_iface_scan = Instant::now();
            let mut net = shared.network.lock().unwrap();
            let nat = net.profile.nat_type;
            let pub_ep = net.profile.public_endpoints.clone();
            let (ifaces, profile) = scan_local_network(net.platform, nat, pub_ep);
            net.interfaces = ifaces;
            net.preflight_diagnostic = diagnose_single_endpoint(&profile);
            net.profile = profile;
        }

        if let Some(disc) = discoverer.as_mut() {
            let _ = disc.poll_incoming();
            disc.prune_expired(DEFAULT_PEER_TTL);

            if last_broadcast.elapsed() >= Duration::from_secs(2) {
                last_broadcast = Instant::now();
                let host_port = *shared.host_beacon_port.lock().unwrap();
                let (dev_id, dev_name, platform, overlay_ips) = {
                    let net = shared.network.lock().unwrap();
                    (
                        net.device_id.clone(),
                        net.device_name.clone(),
                        net.platform,
                        net.profile.overlay_ips.clone(),
                    )
                };
                let beacon = LanBeacon::new(
                    dev_id,
                    dev_name,
                    platform,
                    host_port.unwrap_or(0),
                    host_port.is_some(),
                    overlay_ips,
                );
                let _ = disc.broadcast_beacon(&beacon);
            }

            let peers = disc.peers();
            shared.network.lock().unwrap().peers = peers;
        }

        thread::sleep(Duration::from_millis(120));
    }
}

/// Scan local network interfaces and build a [`NetworkProfile`] summary.
pub(crate) fn scan_local_network(
    platform: Platform,
    nat_type: NatType,
    public_endpoints: Vec<String>,
) -> (Vec<LocalInterfaceInfo>, NetworkProfile) {
    let interfaces = OverlayScanner::scan();
    let overlay_ips: Vec<String> = interfaces
        .iter()
        .filter(|i| i.kind == AddressKind::Overlay)
        .map(|i| i.ip.to_string())
        .collect();
    let has_lan_ipv4 = interfaces
        .iter()
        .any(|i| i.kind == AddressKind::LanPrivate && i.ip.is_ipv4());
    let has_global_ipv6 = interfaces.iter().any(|i| i.kind == AddressKind::GlobalIpv6);

    let profile = NetworkProfile {
        platform,
        has_lan_ipv4,
        has_global_ipv6,
        overlay_ips,
        nat_type,
        is_cellular: false,
        public_endpoints,
    };
    (interfaces, profile)
}

/// Detect a friendly default device name from OS environment variables.
pub(crate) fn detect_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("w2w-{}", Platform::current().as_str()))
}

/// Decide whether Auto mode should fall back from WebRTC signaling to DirectStream.
/// Falls back on post-connect signaling errors (e.g. Android DirectStream host accepting TCP
/// without speaking SDP) AND on `CoreError::Io(TimedOut)`.
pub(crate) fn should_fallback_to_direct_stream(err: &CoreError) -> bool {
    if err.is_post_connect_signal_error() {
        return true;
    }
    match err {
        CoreError::Io(io_err) => matches!(
            io_err.kind(),
            ErrorKind::TimedOut
                | ErrorKind::UnexpectedEof
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::InvalidData
        ),
        _ => true,
    }
}

fn is_local_virtual_bridge_adapter(iface_name: &str) -> bool {
    let lower = iface_name.to_ascii_lowercase();
    lower.contains("vethernet")
        || lower.contains("wsl")
        || lower.contains("hyper-v")
        || lower.contains("docker")
        || lower.contains("vmware")
        || lower.contains("virtualbox")
        || lower.contains("vbox")
        || lower.contains("loopback")
        || lower.contains("npcap")
        || lower.starts_with("virbr")
        || lower.starts_with("br-")
        || lower.starts_with("veth")
}

/// Build an Android-compatible `w2w1:...` direct-connect QR signal containing prioritized local
/// Overlay, physical LAN IPv4, and up to 2 Global IPv6 candidates for the currently bound host
/// port. Filtering host-only virtual bridges (WSL/Hyper-V/Docker) and capping redundant temporary
/// IPv6 addresses keeps the QR code compact (Version 6–8) for instant mobile scanning.
pub fn build_host_direct_qr_code(
    net: &NetworkSnapshot,
    listen_port: u16,
) -> Result<String, String> {
    if listen_port == 0 {
        return Err("Host listen port must be non-zero".into());
    }

    let has_physical_lan = net
        .interfaces
        .iter()
        .any(|i| i.kind == AddressKind::LanPrivate && !is_local_virtual_bridge_adapter(&i.name));

    let mut overlay_ips: Vec<IpAddr> = Vec::new();
    let mut lan_ips: Vec<IpAddr> = Vec::new();
    let mut ipv6_ips: Vec<IpAddr> = Vec::new();

    for iface in &net.interfaces {
        match iface.kind {
            AddressKind::Overlay if !overlay_ips.contains(&iface.ip) => {
                overlay_ips.push(iface.ip);
            }
            AddressKind::LanPrivate => {
                if has_physical_lan && is_local_virtual_bridge_adapter(&iface.name) {
                    continue;
                }
                if !lan_ips.contains(&iface.ip) {
                    lan_ips.push(iface.ip);
                }
            }
            AddressKind::GlobalIpv6 if !ipv6_ips.contains(&iface.ip) => {
                ipv6_ips.push(iface.ip);
            }
            _ => {}
        }
    }

    // Cap candidates so the QR remains low-density and scannable on any phone camera.
    overlay_ips.truncate(2);
    lan_ips.truncate(2);
    ipv6_ips.truncate(2);

    let mut candidates = Vec::new();
    for ip in overlay_ips {
        candidates.push(serde_json::json!({
            "ip": ip.to_string(),
            "port": listen_port,
            "kind": "overlay",
        }));
    }
    for ip in lan_ips {
        candidates.push(serde_json::json!({
            "ip": ip.to_string(),
            "port": listen_port,
            "kind": "lan",
        }));
    }
    for ip in ipv6_ips {
        candidates.push(serde_json::json!({
            "ip": ip.to_string(),
            "port": listen_port,
            "kind": "ipv6",
        }));
    }

    let sdp_min = serde_json::json!({
        "candidates": candidates,
    });

    let signal = CompactSignal {
        v: PROTOCOL_VERSION,
        role: SignalRole::Offer,
        session_id: format!("h{}", random_hex(3)),
        device_name: net.device_name.clone(),
        platform: net.platform,
        sas_nonce: random_hex(4),
        sdp_or_offer: sdp_min.to_string(),
    };

    encode_signal(&signal).map_err(|e| e.to_string())
}

/// Extract direct TCP candidate addresses from an Android/Desktop host QR `sdp_or_offer` JSON,
/// ordered by priority: `Overlay` > `LAN IPv4` > `Global IPv6` > other.
pub fn extract_direct_candidates(sdp_or_offer: &str) -> Vec<SocketAddr> {
    let trimmed = sdp_or_offer.trim();
    if !trimmed.starts_with('{') {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return Vec::new();
    };
    let Some(arr) = val.get("candidates").and_then(|c| c.as_array()) else {
        return Vec::new();
    };

    let mut scored: Vec<(u8, SocketAddr)> = Vec::new();
    for item in arr {
        let Some(ip_str) = item.get("ip").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(port_u64) = item.get("port").and_then(|v| v.as_u64()) else {
            continue;
        };
        if port_u64 == 0 || port_u64 > u16::MAX as u64 {
            continue;
        }
        let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
            continue;
        };
        let kind = item
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let prio = match kind.as_str() {
            "overlay" => 0,
            "lan" => 1,
            "ipv6" => 2,
            _ => {
                if ip.is_ipv6() {
                    2
                } else {
                    1
                }
            }
        };
        let addr = SocketAddr::new(ip, port_u64 as u16);
        if !scored.iter().any(|(_, existing)| *existing == addr) {
            scored.push((prio, addr));
        }
    }

    scored.sort_by_key(|(prio, _)| *prio);
    scored.into_iter().map(|(_, addr)| addr).collect()
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2w_proto::{decode_signal, DiagnosticSeverity, DiagnosticTriplet};

    #[test]
    fn host_direct_qr_code_roundtrip_and_candidate_priority_sorting() {
        let net = NetworkSnapshot {
            device_id: "w2w-test-01".into(),
            device_name: "DeskHost".into(),
            platform: Platform::Windows,
            interfaces: vec![
                LocalInterfaceInfo {
                    name: "eth0".into(),
                    ip: "240e:390::10".parse().unwrap(),
                    kind: AddressKind::GlobalIpv6,
                },
                LocalInterfaceInfo {
                    name: "wlan0".into(),
                    ip: "192.168.1.42".parse().unwrap(),
                    kind: AddressKind::LanPrivate,
                },
                LocalInterfaceInfo {
                    name: "tailscale0".into(),
                    ip: "100.64.0.9".parse().unwrap(),
                    kind: AddressKind::Overlay,
                },
            ],
            profile: NetworkProfile {
                platform: Platform::Windows,
                has_lan_ipv4: true,
                has_global_ipv6: true,
                overlay_ips: vec!["100.64.0.9".into()],
                nat_type: NatType::Unknown,
                is_cellular: false,
                public_endpoints: Vec::new(),
            },
            preflight_diagnostic: DiagnosticTriplet {
                local_net: String::new(),
                remote_net: String::new(),
                failure_reason: String::new(),
                suggested_action: String::new(),
                severity: DiagnosticSeverity::Info,
            },
            peers: Vec::new(),
            stun_probing: false,
        };

        let code = build_host_direct_qr_code(&net, 47821).expect("build QR code");
        assert!(code.starts_with("w2w1:"));

        let decoded = decode_signal(&code).expect("decode w2w1 host code");
        assert_eq!(decoded.device_name, "DeskHost");
        assert_eq!(decoded.platform, Platform::Windows);

        let candidates = extract_direct_candidates(&decoded.sdp_or_offer);
        assert_eq!(
            candidates,
            vec![
                "100.64.0.9:47821".parse::<SocketAddr>().unwrap(),
                "192.168.1.42:47821".parse::<SocketAddr>().unwrap(),
                "[240e:390::10]:47821".parse::<SocketAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn should_fallback_to_direct_stream_handles_post_connect_errors_and_timeouts() {
        let post_err = CoreError::SignalRead(std::io::Error::new(
            ErrorKind::TimedOut,
            "timed out reading signal",
        ));
        assert!(should_fallback_to_direct_stream(&post_err));

        let io_timeout = CoreError::Io(std::io::Error::new(ErrorKind::TimedOut, "timeout"));
        assert!(should_fallback_to_direct_stream(&io_timeout));

        let refused = CoreError::Io(std::io::Error::new(ErrorKind::ConnectionRefused, "refused"));
        assert!(!should_fallback_to_direct_stream(&refused));
    }
}

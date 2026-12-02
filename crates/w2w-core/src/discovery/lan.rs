use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use if_addrs::IfAddr;
use w2w_proto::{LanBeacon, LAN_DISCOVERY_PORT, LAN_MULTICAST_ADDR_V4, PROTOCOL_VERSION};

use crate::discovery::overlay::{is_cgnat_overlay_v4, is_overlay_interface_name};
use crate::error::CoreError;

/// Default peer expiration TTL when beacons stop arriving.
pub const DEFAULT_PEER_TTL: Duration = Duration::from_secs(6);

/// A discovered peer on the local area network.
#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    pub beacon: LanBeacon,
    pub source_addr: SocketAddr,
    pub last_seen: Instant,
}

/// Non-blocking UDP 47820 LAN discovery agent supporting both multicast (`239.255.47.82`)
/// and broadcast (`255.255.255.255`), with automatic TTL expiration.
pub struct LanDiscoverer {
    socket: UdpSocket,
    port: u16,
    local_device_id: String,
    peers: HashMap<String, DiscoveredPeer>,
    paused: Arc<AtomicBool>,
}

impl LanDiscoverer {
    /// Bind a LAN discoverer on the default UDP port `47820`.
    pub fn bind_default(local_device_id: impl Into<String>) -> Result<Self, CoreError> {
        Self::bind_port(LAN_DISCOVERY_PORT, local_device_id)
    }

    /// Bind a LAN discoverer on an explicit UDP port (pass `0` for an ephemeral test port).
    pub fn bind_port(port: u16, local_device_id: impl Into<String>) -> Result<Self, CoreError> {
        let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))?;
        let actual_port = socket.local_addr()?.port();
        socket.set_nonblocking(true)?;
        let _ = socket.set_broadcast(true);

        if let Ok(mcast_ip) = LAN_MULTICAST_ADDR_V4.parse::<Ipv4Addr>() {
            let _ = socket.join_multicast_v4(&mcast_ip, &Ipv4Addr::UNSPECIFIED);
            for iface_ip in collect_multicast_join_interfaces() {
                let _ = socket.join_multicast_v4(&mcast_ip, &iface_ip);
            }
            let _ = socket.set_multicast_loop_v4(true);
        }

        Ok(Self {
            socket,
            port: actual_port,
            local_device_id: local_device_id.into(),
            peers: HashMap::new(),
            paused: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Attach an external pause atomic flag (e.g., toggled on during Gaming Mode).
    pub fn with_pause_flag(mut self, paused: Arc<AtomicBool>) -> Self {
        self.paused = paused;
        self
    }

    /// Return a shared handle to this discoverer's pause flag.
    pub fn pause_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }

    /// Pause or resume LAN discovery UDP beacon/poll activity.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Returns `true` if LAN discovery activity is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Local UDP port actually bound by this discoverer.
    pub fn local_port(&self) -> u16 {
        self.port
    }

    /// Broadcast a [`LanBeacon`] via multicast, global broadcast, and directed subnet broadcasts
    /// across all eligible physical IPv4 LAN interfaces (critical on multi-homed Windows hosts
    /// with TUN/WSL/Hyper-V virtual adapters).
    pub fn broadcast_beacon(&self, beacon: &LanBeacon) -> Result<(), CoreError> {
        if self.is_paused() {
            return Ok(());
        }
        let payload = serde_json::to_vec(beacon)?;
        if let Ok(mcast_ip) = LAN_MULTICAST_ADDR_V4.parse::<Ipv4Addr>() {
            let _ = self
                .socket
                .send_to(&payload, SocketAddrV4::new(mcast_ip, self.port));
        }
        let _ = self
            .socket
            .send_to(&payload, SocketAddrV4::new(Ipv4Addr::BROADCAST, self.port));
        for bcast_ip in collect_lan_broadcast_targets() {
            let _ = self
                .socket
                .send_to(&payload, SocketAddrV4::new(bcast_ip, self.port));
        }
        Ok(())
    }

    /// Send a beacon directly to a specific target socket (useful for loopback tests or unicast hints).
    pub fn send_beacon_to(&self, beacon: &LanBeacon, target: SocketAddr) -> Result<(), CoreError> {
        if self.is_paused() {
            return Ok(());
        }
        let payload = serde_json::to_vec(beacon)?;
        self.socket.send_to(&payload, target)?;
        Ok(())
    }

    /// Non-blocking drain of all pending UDP beacons, updating the active peer table.
    /// Returns the number of valid remote beacons processed.
    pub fn poll_incoming(&mut self) -> Result<usize, CoreError> {
        if self.is_paused() {
            return Ok(0);
        }
        let mut buf = [0u8; 4096];
        let mut count = 0;

        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, source_addr)) => {
                    if let Ok(beacon) = serde_json::from_slice::<LanBeacon>(&buf[..n]) {
                        if beacon.v != PROTOCOL_VERSION {
                            continue;
                        }
                        if beacon.device_id == self.local_device_id || beacon.device_id.is_empty() {
                            continue;
                        }
                        self.peers.insert(
                            beacon.device_id.clone(),
                            DiscoveredPeer {
                                beacon,
                                source_addr,
                                last_seen: Instant::now(),
                            },
                        );
                        count += 1;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(CoreError::Io(e)),
            }
        }
        Ok(count)
    }

    /// Remove peers whose last beacon is older than `ttl`.
    pub fn prune_expired(&mut self, ttl: Duration) -> usize {
        let now = Instant::now();
        let before = self.peers.len();
        self.peers
            .retain(|_, peer| now.saturating_duration_since(peer.last_seen) <= ttl);
        before - self.peers.len()
    }

    /// Snapshot of currently active peers sorted by device name.
    pub fn peers(&self) -> Vec<DiscoveredPeer> {
        let mut list: Vec<DiscoveredPeer> = self.peers.values().cloned().collect();
        list.sort_by(|a, b| a.beacon.device_name.cmp(&b.beacon.device_name));
        list
    }
}

/// Spawn a background LAN discovery worker thread that polls UDP beacons and broadcasts every 2s.
///
/// Delegates to [`start_lan_discovery_with_pause`] with an always-false pause flag.
pub fn start_lan_discovery<F, G>(
    discoverer: LanDiscoverer,
    beacon_provider: F,
    on_peers: G,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()>
where
    F: FnMut() -> Option<LanBeacon> + Send + 'static,
    G: FnMut(Vec<DiscoveredPeer>) + Send + 'static,
{
    start_lan_discovery_with_pause(
        discoverer,
        beacon_provider,
        on_peers,
        stop,
        Arc::new(AtomicBool::new(false)),
    )
}

/// Spawn a background LAN discovery worker thread with a Gaming Mode pause flag.
///
/// When `paused.load(Ordering::Relaxed)` is `true`, all socket I/O, interface enumeration, and
/// UDP beacon broadcasts are completely suspended to eliminate background wakeups and jitter.
pub fn start_lan_discovery_with_pause<F, G>(
    discoverer: LanDiscoverer,
    mut beacon_provider: F,
    mut on_peers: G,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
) -> JoinHandle<()>
where
    F: FnMut() -> Option<LanBeacon> + Send + 'static,
    G: FnMut(Vec<DiscoveredPeer>) + Send + 'static,
{
    let mut discoverer = discoverer.with_pause_flag(Arc::clone(&paused));
    thread::spawn(move || {
        let mut last_broadcast = Instant::now() - Duration::from_secs(10);
        while !stop.load(Ordering::Relaxed) {
            if paused.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(250));
                continue;
            }
            let _ = discoverer.poll_incoming();
            discoverer.prune_expired(DEFAULT_PEER_TTL);
            if last_broadcast.elapsed() >= Duration::from_secs(2) {
                last_broadcast = Instant::now();
                if let Some(beacon) = beacon_provider() {
                    let _ = discoverer.broadcast_beacon(&beacon);
                }
            }
            on_peers(discoverer.peers());
            thread::sleep(Duration::from_millis(120));
        }
    })
}

/// Compute the directed IPv4 subnet broadcast address (`ip | !netmask`) if the netmask represents
/// a valid broadcast-capable subnet (excludes `/32`, `/0`, loopback, and `255.255.255.255`).
pub fn compute_directed_broadcast_v4(ip: Ipv4Addr, netmask: Ipv4Addr) -> Option<Ipv4Addr> {
    let ip_u32 = u32::from(ip);
    let mask_u32 = u32::from(netmask);
    if mask_u32 == 0 || mask_u32 == u32::MAX {
        return None;
    }
    let bcast = Ipv4Addr::from(ip_u32 | !mask_u32);
    if bcast == ip || bcast.is_loopback() || bcast.is_unspecified() || bcast == Ipv4Addr::BROADCAST
    {
        return None;
    }
    Some(bcast)
}

/// Returns `true` if the IPv4 interface is a real physical/LAN interface eligible for directed
/// UDP subnet broadcast announcements (skips loopback, link-local `169.254.*`, fake-IP proxy TUN
/// `198.18.0.0/15`, CGNAT overlay `100.64.0.0/10`, `/32` point-to-point masks, and recognizable
/// virtual/WSL/Docker/Hyper-V/Clash TUN interfaces).
pub fn is_lan_broadcast_candidate(iface_name: &str, ip: Ipv4Addr, netmask: Ipv4Addr) -> bool {
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || is_fake_proxy_tun_v4(ip)
        || is_cgnat_overlay_v4(ip)
    {
        return false;
    }
    if is_virtual_or_tun_interface_name(iface_name) {
        return false;
    }
    compute_directed_broadcast_v4(ip, netmask).is_some()
}

/// Matches RFC 2544 benchmark space (`198.18.0.0/15`), widely used by local proxy TUN adapters
/// (Clash / Mihomo / sing-box / Surge Fake-IP).
fn is_fake_proxy_tun_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 198 && (o[1] & 0xFE) == 18
}

/// Recognizes virtual switches, container bridges, and TUN/TAP/VPN adapters that should not
/// receive LAN UDP broadcast traffic.
fn is_virtual_or_tun_interface_name(name: &str) -> bool {
    if is_overlay_interface_name(name) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.contains("vethernet")
        || lower.contains("wsl")
        || lower.contains("hyper-v")
        || lower.contains("docker")
        || lower.contains("podman")
        || lower.starts_with("veth")
        || lower.starts_with("br-")
        || lower.starts_with("virbr")
        || lower.contains("vmware")
        || lower.starts_with("vmnet")
        || lower.contains("virtualbox")
        || lower.starts_with("vbox")
        || lower.contains("clash")
        || lower.contains("mihomo")
        || lower.contains("sing-box")
        || lower.contains("singbox")
        || lower.contains("wintun")
        || lower.contains("flclash")
        || lower.contains("nekobox")
        || lower.starts_with("tap")
        || lower.contains("tap-windows")
        || lower.contains("loopback")
}

fn collect_lan_broadcast_targets() -> Vec<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for iface in ifaces {
        if let IfAddr::V4(v4) = iface.addr {
            if is_lan_broadcast_candidate(&iface.name, v4.ip, v4.netmask) {
                if let Some(bcast) = compute_directed_broadcast_v4(v4.ip, v4.netmask) {
                    if !targets.contains(&bcast) {
                        targets.push(bcast);
                    }
                }
            }
        }
    }
    targets
}

fn collect_multicast_join_interfaces() -> Vec<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut ips = Vec::new();
    for iface in ifaces {
        if let IfAddr::V4(v4) = iface.addr {
            let ip = v4.ip;
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_link_local()
                || ip.is_multicast()
                || is_fake_proxy_tun_v4(ip)
            {
                continue;
            }
            if !ips.contains(&ip) {
                ips.push(ip);
            }
        }
    }
    ips
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directed_broadcast_computation_handles_standard_and_edge_masks() {
        assert_eq!(
            compute_directed_broadcast_v4(
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(255, 255, 255, 0)
            ),
            Some(Ipv4Addr::new(192, 168, 1, 255))
        );
        assert_eq!(
            compute_directed_broadcast_v4(
                Ipv4Addr::new(10, 20, 3, 5),
                Ipv4Addr::new(255, 255, 0, 0)
            ),
            Some(Ipv4Addr::new(10, 20, 255, 255))
        );
        assert_eq!(
            compute_directed_broadcast_v4(
                Ipv4Addr::new(172, 16, 5, 9),
                Ipv4Addr::new(255, 240, 0, 0)
            ),
            Some(Ipv4Addr::new(172, 31, 255, 255))
        );
        // /32 point-to-point and /0 masks have no directed subnet broadcast
        assert_eq!(
            compute_directed_broadcast_v4(
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(255, 255, 255, 255)
            ),
            None
        );
        assert_eq!(
            compute_directed_broadcast_v4(
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(0, 0, 0, 0)
            ),
            None
        );
    }

    #[test]
    fn lan_broadcast_filter_accepts_physical_rfc1918_and_skips_virtual_tun() {
        let mask24 = Ipv4Addr::new(255, 255, 255, 0);
        // Physical LAN interfaces accepted
        assert!(is_lan_broadcast_candidate(
            "Wi-Fi",
            Ipv4Addr::new(192, 168, 1, 100),
            mask24
        ));
        assert!(is_lan_broadcast_candidate(
            "Ethernet",
            Ipv4Addr::new(10, 0, 0, 15),
            mask24
        ));
        assert!(is_lan_broadcast_candidate(
            "wlan0",
            Ipv4Addr::new(172, 20, 10, 4),
            mask24
        ));

        // Loopback, link-local, fake proxy TUN, CGNAT overlay skipped
        assert!(!is_lan_broadcast_candidate(
            "lo",
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(255, 0, 0, 0)
        ));
        assert!(!is_lan_broadcast_candidate(
            "Ethernet",
            Ipv4Addr::new(169, 254, 12, 34),
            Ipv4Addr::new(255, 255, 0, 0)
        ));
        assert!(!is_lan_broadcast_candidate(
            "Meta",
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::new(255, 254, 0, 0)
        ));
        assert!(!is_lan_broadcast_candidate(
            "Ethernet",
            Ipv4Addr::new(100, 88, 1, 2),
            mask24
        ));

        // Virtual / WSL / Docker / Clash / Hyper-V interfaces skipped
        assert!(!is_lan_broadcast_candidate(
            "vEthernet (WSL (Hyper-V firewall))",
            Ipv4Addr::new(172, 24, 160, 1),
            Ipv4Addr::new(255, 255, 240, 0)
        ));
        assert!(!is_lan_broadcast_candidate(
            "docker0",
            Ipv4Addr::new(172, 17, 0, 1),
            Ipv4Addr::new(255, 255, 0, 0)
        ));
        assert!(!is_lan_broadcast_candidate(
            "Clash",
            Ipv4Addr::new(192, 168, 100, 1),
            mask24
        ));
        assert!(!is_lan_broadcast_candidate(
            "utun3",
            Ipv4Addr::new(10, 0, 8, 2),
            mask24
        ));
    }
}

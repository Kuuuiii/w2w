use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

use w2w_proto::{LanBeacon, LAN_DISCOVERY_PORT, LAN_MULTICAST_ADDR_V4, PROTOCOL_VERSION};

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
            let _ = socket.set_multicast_loop_v4(true);
        }

        Ok(Self {
            socket,
            port: actual_port,
            local_device_id: local_device_id.into(),
            peers: HashMap::new(),
        })
    }

    /// Local UDP port actually bound by this discoverer.
    pub fn local_port(&self) -> u16 {
        self.port
    }

    /// Broadcast a [`LanBeacon`] via multicast + subnet broadcast.
    pub fn broadcast_beacon(&self, beacon: &LanBeacon) -> Result<(), CoreError> {
        let payload = serde_json::to_vec(beacon)?;
        if let Ok(mcast_ip) = LAN_MULTICAST_ADDR_V4.parse::<Ipv4Addr>() {
            let _ = self
                .socket
                .send_to(&payload, SocketAddrV4::new(mcast_ip, self.port));
        }
        let _ = self
            .socket
            .send_to(&payload, SocketAddrV4::new(Ipv4Addr::BROADCAST, self.port));
        Ok(())
    }

    /// Send a beacon directly to a specific target socket (useful for loopback tests or unicast hints).
    pub fn send_beacon_to(&self, beacon: &LanBeacon, target: SocketAddr) -> Result<(), CoreError> {
        let payload = serde_json::to_vec(beacon)?;
        self.socket.send_to(&payload, target)?;
        Ok(())
    }

    /// Non-blocking drain of all pending UDP beacons, updating the active peer table.
    /// Returns the number of valid remote beacons processed.
    pub fn poll_incoming(&mut self) -> Result<usize, CoreError> {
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

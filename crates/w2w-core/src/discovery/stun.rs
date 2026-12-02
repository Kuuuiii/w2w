use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use rand::RngCore;
use serde::{Deserialize, Serialize};
use w2w_proto::NatType;

use crate::error::CoreError;

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// Default public STUN servers used only for endpoint discovery (zero media relay).
pub const DEFAULT_STUN_SERVER_A: &str = "stun.l.google.com:19302";
pub const DEFAULT_STUN_SERVER_B: &str = "stun.cloudflare.com:3478";

/// Result of probing local NAT mapping behavior against two independent STUN servers
/// (and optional IPv6 dual-stack check).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StunProbeReport {
    pub local_bind_v4: Option<SocketAddr>,
    pub mapped_a: Option<SocketAddr>,
    pub mapped_b: Option<SocketAddr>,
    pub mapped_v6: Option<SocketAddr>,
    pub nat_type: NatType,
}

/// Build a 20-byte RFC 5389 STUN Binding Request with the given 12-byte transaction ID.
pub fn build_binding_request(tx_id: [u8; 12]) -> [u8; 20] {
    let mut packet = [0u8; 20];
    packet[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    packet[2..4].copy_from_slice(&0u16.to_be_bytes()); // message length = 0
    packet[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    packet[8..20].copy_from_slice(&tx_id);
    packet
}

/// Build a minimal RFC 5389 STUN Binding Success Response containing an `XOR-MAPPED-ADDRESS`
/// attribute (useful for self-contained tests and local STUN reflectors).
pub fn build_binding_response(tx_id: [u8; 12], mapped: SocketAddr) -> Vec<u8> {
    let mut attr_val = Vec::new();
    attr_val.push(0u8); // reserved
    let xport = mapped.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);

    match mapped.ip() {
        IpAddr::V4(v4) => {
            attr_val.push(0x01); // IPv4 family
            attr_val.extend_from_slice(&xport.to_be_bytes());
            let cookie_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
            let ip_bytes = v4.octets();
            for i in 0..4 {
                attr_val.push(ip_bytes[i] ^ cookie_bytes[i]);
            }
        }
        IpAddr::V6(v6) => {
            attr_val.push(0x02); // IPv6 family
            attr_val.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(&tx_id);
            let ip_bytes = v6.octets();
            for i in 0..16 {
                attr_val.push(ip_bytes[i] ^ mask[i]);
            }
        }
    }

    let attr_total_len = 4 + attr_val.len();
    let mut packet = Vec::with_capacity(20 + attr_total_len);
    packet.extend_from_slice(&STUN_BINDING_SUCCESS.to_be_bytes());
    packet.extend_from_slice(&(attr_total_len as u16).to_be_bytes());
    packet.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    packet.extend_from_slice(&tx_id);
    packet.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    packet.extend_from_slice(&(attr_val.len() as u16).to_be_bytes());
    packet.extend_from_slice(&attr_val);
    packet
}

/// Parse an RFC 5389 STUN Binding Success Response and extract the mapped [`SocketAddr`]
/// (preferring `XOR-MAPPED-ADDRESS`, falling back to `MAPPED-ADDRESS`).
pub fn parse_binding_response(
    packet: &[u8],
    expected_tx_id: [u8; 12],
) -> Result<SocketAddr, CoreError> {
    if packet.len() < 20 {
        return Err(CoreError::Stun(
            "response shorter than 20-byte header".into(),
        ));
    }
    let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
    if msg_type != STUN_BINDING_SUCCESS {
        return Err(CoreError::Stun(format!(
            "unexpected STUN message type: 0x{msg_type:04x}"
        )));
    }
    let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if 20 + msg_len > packet.len() {
        return Err(CoreError::Stun("truncated STUN payload".into()));
    }
    let cookie = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    if cookie != STUN_MAGIC_COOKIE {
        return Err(CoreError::Stun("invalid STUN magic cookie".into()));
    }
    if packet[8..20] != expected_tx_id {
        return Err(CoreError::Stun("STUN transaction ID mismatch".into()));
    }

    let mut offset = 20;
    let end = 20 + msg_len;
    let mut mapped_fallback = None;

    while offset + 4 <= end {
        let attr_type = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let attr_len = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        let val_start = offset + 4;
        let val_end = val_start + attr_len;
        if val_end > end {
            return Err(CoreError::Stun("truncated STUN attribute".into()));
        }
        let val = &packet[val_start..val_end];

        match attr_type {
            ATTR_XOR_MAPPED_ADDRESS => {
                return decode_xor_mapped_address(val, expected_tx_id);
            }
            ATTR_MAPPED_ADDRESS if mapped_fallback.is_none() => {
                mapped_fallback = decode_mapped_address(val).ok();
            }
            _ => {}
        }

        // Attributes are padded to 4-byte boundaries in RFC 5389.
        let padded_len = (attr_len + 3) & !3;
        offset = val_start + padded_len;
    }

    mapped_fallback
        .ok_or_else(|| CoreError::Stun("no XOR-MAPPED-ADDRESS or MAPPED-ADDRESS found".into()))
}

fn decode_xor_mapped_address(val: &[u8], tx_id: [u8; 12]) -> Result<SocketAddr, CoreError> {
    if val.len() < 8 {
        return Err(CoreError::Stun("XOR-MAPPED-ADDRESS too short".into()));
    }
    let family = val[1];
    let xport = u16::from_be_bytes([val[2], val[3]]);
    let port = xport ^ ((STUN_MAGIC_COOKIE >> 16) as u16);

    match family {
        0x01 => {
            let cookie = STUN_MAGIC_COOKIE.to_be_bytes();
            let ip = Ipv4Addr::new(
                val[4] ^ cookie[0],
                val[5] ^ cookie[1],
                val[6] ^ cookie[2],
                val[7] ^ cookie[3],
            );
            Ok(SocketAddr::new(IpAddr::V4(ip), port))
        }
        0x02 => {
            if val.len() < 20 {
                return Err(CoreError::Stun("IPv6 XOR-MAPPED-ADDRESS too short".into()));
            }
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(&tx_id);
            let mut octets = [0u8; 16];
            for i in 0..16 {
                octets[i] = val[4 + i] ^ mask[i];
            }
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        other => Err(CoreError::Stun(format!("unknown STUN family: {other}"))),
    }
}

fn decode_mapped_address(val: &[u8]) -> Result<SocketAddr, CoreError> {
    if val.len() < 8 {
        return Err(CoreError::Stun("MAPPED-ADDRESS too short".into()));
    }
    let family = val[1];
    let port = u16::from_be_bytes([val[2], val[3]]);
    match family {
        0x01 => Ok(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(val[4], val[5], val[6], val[7])),
            port,
        )),
        0x02 => {
            if val.len() < 20 {
                return Err(CoreError::Stun("IPv6 MAPPED-ADDRESS too short".into()));
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&val[4..20]);
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        other => Err(CoreError::Stun(format!("unknown STUN family: {other}"))),
    }
}

/// Pure-Rust RFC 5389 STUN client for reflexive endpoint discovery and NAT classification.
pub struct StunClient;

impl StunClient {
    /// Query a single STUN server using an existing UDP socket.
    pub fn probe_server(
        socket: &UdpSocket,
        server: SocketAddr,
        timeout: Duration,
    ) -> Result<SocketAddr, CoreError> {
        let mut tx_id = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut tx_id);
        let req = build_binding_request(tx_id);

        socket.set_read_timeout(Some(timeout))?;
        socket.send_to(&req, server)?;

        let mut buf = [0u8; 1024];
        for _ in 0..3 {
            match socket.recv_from(&mut buf) {
                Ok((n, _)) => {
                    if let Ok(mapped) = parse_binding_response(&buf[..n], tx_id) {
                        return Ok(mapped);
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    return Err(CoreError::Timeout(format!(
                        "STUN probe to {server} timed out"
                    )));
                }
                Err(e) => return Err(CoreError::Io(e)),
            }
        }
        Err(CoreError::Stun(
            "failed to receive valid STUN response".into(),
        ))
    }

    /// Resolve a `host:port` string to the first matching IPv4 or IPv6 [`SocketAddr`].
    pub fn resolve_server(host_port: &str, want_v6: bool) -> Option<SocketAddr> {
        let addrs = host_port.to_socket_addrs().ok()?;
        addrs.into_iter().find(|a| a.is_ipv6() == want_v6)
    }

    /// Probe two independent IPv4 STUN servers from the *same* local UDP socket to classify NAT
    /// mapping behavior (Cone / OpenInternet vs Symmetric vs UdpBlocked).
    pub fn probe_dual_servers(
        server_a: SocketAddr,
        server_b: SocketAddr,
        timeout: Duration,
    ) -> StunProbeReport {
        let socket = match UdpSocket::bind("0.0.0.0:0") {
            Ok(s) => s,
            Err(_) => {
                return StunProbeReport {
                    local_bind_v4: None,
                    mapped_a: None,
                    mapped_b: None,
                    mapped_v6: None,
                    nat_type: NatType::Unknown,
                };
            }
        };

        let local_bind_v4 = socket.local_addr().ok();
        let mapped_a = Self::probe_server(&socket, server_a, timeout).ok();
        let mapped_b = Self::probe_server(&socket, server_b, timeout).ok();

        let nat_type = classify_nat(local_bind_v4, mapped_a, mapped_b);
        StunProbeReport {
            local_bind_v4,
            mapped_a,
            mapped_b,
            mapped_v6: None,
            nat_type,
        }
    }

    /// Dual-stack probe using host:port strings (resolving both IPv4 and optional IPv6).
    pub fn probe_dual_stack(
        server_a_host: &str,
        server_b_host: &str,
        timeout: Duration,
    ) -> StunProbeReport {
        let v4_a = Self::resolve_server(server_a_host, false);
        let v4_b = Self::resolve_server(server_b_host, false);

        let mut report = match (v4_a, v4_b) {
            (Some(a), Some(b)) => Self::probe_dual_servers(a, b, timeout),
            (Some(a), None) => {
                let mut r = Self::probe_dual_servers(a, a, timeout);
                r.mapped_b = None;
                r.nat_type = if r.mapped_a.is_some() {
                    NatType::PortRestrictedCone
                } else {
                    NatType::UdpBlocked
                };
                r
            }
            _ => StunProbeReport {
                local_bind_v4: None,
                mapped_a: None,
                mapped_b: None,
                mapped_v6: None,
                nat_type: NatType::Unknown,
            },
        };

        if let Some(v6_server) = Self::resolve_server(server_a_host, true)
            .or_else(|| Self::resolve_server(server_b_host, true))
        {
            if let Ok(sock6) = UdpSocket::bind("[::]:0") {
                report.mapped_v6 = Self::probe_server(&sock6, v6_server, timeout).ok();
            }
        }

        report
    }
}

/// Classify NAT mapping from two STUN replies received on the same local UDP socket.
pub fn classify_nat(
    local_bind: Option<SocketAddr>,
    mapped_a: Option<SocketAddr>,
    mapped_b: Option<SocketAddr>,
) -> NatType {
    match (mapped_a, mapped_b) {
        (None, None) => NatType::UdpBlocked,
        (Some(a), None) | (None, Some(a)) => {
            if let Some(local) = local_bind {
                if !local.ip().is_unspecified() && a == local {
                    return NatType::OpenInternet;
                }
            }
            NatType::PortRestrictedCone
        }
        (Some(a), Some(b)) => {
            if a.port() != b.port() || a.ip() != b.ip() {
                NatType::Symmetric
            } else if let Some(local) = local_bind {
                if !local.ip().is_unspecified() && a == local {
                    NatType::OpenInternet
                } else {
                    NatType::FullCone
                }
            } else {
                NatType::FullCone
            }
        }
    }
}

//! On-demand dual-stack (IPv4 + IPv6) TCP host listener serving both WebRTC direct signaling
//! and Android-compatible direct framed TCP streams.

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use w2w_core::{CoreError, W2wRtcSession};
use w2w_proto::{CompactSignal, SignalRole, AUDIO_FRAME_MAGIC, MEDIA_FRAME_MAGIC};

use super::framing::{split_direct_stream, DirectStreamReader, DirectStreamWriter};
use super::{StreamError, CONTROL_STREAM_MAGIC};
use crate::logger::{log_info, log_warn};

/// Maximum accepted signaling JSON length (256 KiB, matching `w2w-core::direct_signal`).
const MAX_SIGNAL_PACKET_BYTES: usize = 256 * 1024;

/// Result of accepting an incoming connection on [`DualProtocolHostListener`].
#[allow(clippy::large_enum_variant)]
pub enum AcceptedHostPeer {
    /// Mode 1: `DirectSignalClient` WebRTC SDP Offer exchanged; `str0m` UDP session ready.
    WebRtc {
        offer: CompactSignal,
        session: W2wRtcSession,
        host_nonce: String,
        peer_addr: SocketAddr,
    },
    /// Mode 2: Android `P2pTransport.kt` direct framed TCP stream (`"WK"` / `"W2"` / `"WA"`).
    DirectStream {
        writer: DirectStreamWriter,
        reader: DirectStreamReader,
        peer_addr: SocketAddr,
    },
}

/// On-demand dual-stack (IPv4 + IPv6) TCP listener for Desktop Host that transparently serves BOTH:
/// - `w2w-core` `DirectSignalClient` WebRTC signaling (`4B length + CompactSignal JSON`), and
/// - Android `P2pTransport.kt` direct framed streams (`"WK"` / `"W2"` / `"WA"` magic).
pub struct DualProtocolHostListener {
    listeners: Vec<TcpListener>,
    local_addr: SocketAddr,
    ipv6_enabled: bool,
}

impl DualProtocolHostListener {
    /// Bind on-demand to `preferred_port` (falling back to ephemeral port `0` if busy)
    /// across both IPv4 (`0.0.0.0`) and IPv6 (`[::]`) whenever the OS supports IPv6.
    pub fn bind(preferred_port: u16) -> Result<Self, StreamError> {
        let mut listeners = Vec::with_capacity(2);
        let local_addr: SocketAddr;
        let ipv6_enabled: bool;

        #[cfg(target_os = "windows")]
        {
            let v4 = TcpListener::bind(("0.0.0.0", preferred_port))
                .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))?;
            let bound_v4 = v4.local_addr()?;
            v4.set_nonblocking(true)?;
            let port = bound_v4.port();
            listeners.push(v4);
            local_addr = bound_v4;

            match TcpListener::bind(("::", port)) {
                Ok(v6) => {
                    v6.set_nonblocking(true)?;
                    listeners.push(v6);
                    ipv6_enabled = true;
                }
                Err(e) => {
                    log_warn(
                        "host",
                        format!(
                            "IPv6 host listener [::]:{port} unavailable (IPv4 still active): {e}"
                        ),
                    );
                    ipv6_enabled = false;
                }
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            match TcpListener::bind(("::", preferred_port))
                .or_else(|_| TcpListener::bind(("::", 0)))
            {
                Ok(v6) => {
                    let bound_v6 = v6.local_addr()?;
                    v6.set_nonblocking(true)?;
                    let port = bound_v6.port();
                    listeners.push(v6);
                    local_addr = bound_v6;
                    ipv6_enabled = true;

                    if let Ok(v4) = TcpListener::bind(("0.0.0.0", port)) {
                        let _ = v4.set_nonblocking(true);
                        listeners.push(v4);
                    }
                }
                Err(e) => {
                    log_warn(
                        "host",
                        format!("IPv6 host listener unavailable, falling back to IPv4-only: {e}"),
                    );
                    let v4 = TcpListener::bind(("0.0.0.0", preferred_port))
                        .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))?;
                    let bound_v4 = v4.local_addr()?;
                    v4.set_nonblocking(true)?;
                    listeners.push(v4);
                    local_addr = bound_v4;
                    ipv6_enabled = false;
                }
            }
        }

        log_info(
            "host",
            format!(
                "DualProtocolHostListener bound on port {} (ipv4=true, ipv6={}, sockets={})",
                local_addr.port(),
                ipv6_enabled,
                listeners.len()
            ),
        );

        Ok(Self {
            listeners,
            local_addr,
            ipv6_enabled,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns `true` if the host listener is actively accepting IPv6 connections.
    pub fn is_ipv6_enabled(&self) -> bool {
        self.ipv6_enabled
    }

    /// Non-blocking accept: returns `Ok(None)` if no peer is currently connecting.
    pub fn try_accept<F>(&self, on_webrtc_offer: F) -> Result<Option<AcceptedHostPeer>, StreamError>
    where
        F: FnOnce(&CompactSignal) -> Result<(W2wRtcSession, CompactSignal, String), CoreError>,
    {
        self.try_accept_with_peer(|offer, _peer_addr| on_webrtc_offer(offer))
    }

    /// Non-blocking accept passing the normalized remote `SocketAddr` into the WebRTC callback
    /// so the caller can choose IPv4 or IPv6 UDP binding to match the incoming peer.
    pub fn try_accept_with_peer<F>(
        &self,
        on_webrtc_offer: F,
    ) -> Result<Option<AcceptedHostPeer>, StreamError>
    where
        F: FnOnce(
            &CompactSignal,
            SocketAddr,
        ) -> Result<(W2wRtcSession, CompactSignal, String), CoreError>,
    {
        let mut accepted_conn: Option<(TcpStream, SocketAddr)> = None;
        for listener in &self.listeners {
            match listener.accept() {
                Ok((stream, raw_peer_addr)) => {
                    accepted_conn = Some((stream, normalize_peer_addr(raw_peer_addr)));
                    break;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
                Err(e) => return Err(StreamError::Io(e)),
            }
        }

        let Some((mut stream, peer_addr)) = accepted_conn else {
            return Ok(None);
        };

        stream.set_nonblocking(false)?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;

        let mut prefix = [0u8; 2];
        if let Err(e) = stream.read_exact(&mut prefix) {
            log_warn(
                "host",
                format!("Failed reading protocol header from {peer_addr}: {e}"),
            );
            return Err(StreamError::Io(e));
        }

        if prefix == CONTROL_STREAM_MAGIC
            || prefix == MEDIA_FRAME_MAGIC
            || prefix == AUDIO_FRAME_MAGIC
        {
            log_info(
                "host",
                format!("Accepted DirectStream connection from {peer_addr}"),
            );
            let (writer, reader) = split_direct_stream(stream, Some(prefix), None)?;
            return Ok(Some(AcceptedHostPeer::DirectStream {
                writer,
                reader,
                peer_addr,
            }));
        }

        // Otherwise treat as w2w-core DirectSignalClient 4-byte length-prefixed JSON Offer.
        let mut rest_len = [0u8; 2];
        stream.read_exact(&mut rest_len)?;
        let total_len =
            u32::from_be_bytes([prefix[0], prefix[1], rest_len[0], rest_len[1]]) as usize;
        if total_len == 0 || total_len > MAX_SIGNAL_PACKET_BYTES {
            log_warn(
                "host",
                format!("Rejected invalid signaling length ({total_len}) from {peer_addr}"),
            );
            return Err(StreamError::Protocol(format!(
                "invalid direct signaling frame length: {total_len}"
            )));
        }
        let mut json_buf = vec![0u8; total_len];
        stream.read_exact(&mut json_buf)?;

        let offer: CompactSignal = serde_json::from_slice(&json_buf)
            .map_err(|e| StreamError::Protocol(format!("invalid Offer JSON: {e}")))?;
        offer
            .validate()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        if offer.role != SignalRole::Offer {
            return Err(StreamError::Protocol(
                "expected SignalRole::Offer on direct signal port".into(),
            ));
        }

        log_info(
            "host",
            format!(
                "Accepted WebRTC direct signaling Offer from '{}' ({}) at {}",
                offer.device_name, offer.platform, peer_addr
            ),
        );

        let (session, answer, host_nonce) = on_webrtc_offer(&offer, peer_addr)?;
        let answer_bytes =
            serde_json::to_vec(&answer).map_err(|e| StreamError::Protocol(e.to_string()))?;
        stream.write_all(&(answer_bytes.len() as u32).to_be_bytes())?;
        stream.write_all(&answer_bytes)?;
        stream.flush()?;
        let _ = stream.shutdown(Shutdown::Both);

        Ok(Some(AcceptedHostPeer::WebRtc {
            offer,
            session,
            host_nonce,
            peer_addr,
        }))
    }
}

fn normalize_peer_addr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => {
            if let Some(v4) = v6.ip().to_ipv4_mapped() {
                SocketAddr::new(IpAddr::V4(v4), v6.port())
            } else {
                addr
            }
        }
        other => other,
    }
}

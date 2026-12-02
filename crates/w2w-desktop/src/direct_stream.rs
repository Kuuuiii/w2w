//! Android-compatible LAN/Overlay direct TCP framed stream (`"W2"` media + `"WK"` control)
//! and dual-protocol host listener that transparently handles both:
//! 1. `w2w-core` `DirectSignalClient` (`str0m` WebRTC SDP Offer/Answer exchange), and
//! 2. Android `P2pTransport.kt` direct framed TCP sessions.

use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use thiserror::Error;
use w2w_core::{CoreError, W2wRtcSession};
use w2w_proto::{
    CompactSignal, ControlMessage, MediaFrame, MediaFrameHeader, SignalRole, MEDIA_FRAME_HEADER_LEN,
    MEDIA_FRAME_MAGIC,
};

use crate::logger::{log_info, log_warn};

/// Two-byte magic prefix for JSON control frames on Android `P2pTransport.kt` TCP streams.
pub const CONTROL_STREAM_MAGIC: [u8; 2] = *b"WK";

/// Maximum accepted JSON control frame length (256 KiB, matching Android `W2wProtocol.kt`).
pub const MAX_CONTROL_FRAME_BYTES: usize = 256 * 1024;

/// Maximum accepted signaling JSON length (256 KiB, matching `w2w-core::direct_signal`).
const MAX_SIGNAL_PACKET_BYTES: usize = 256 * 1024;

/// Per-frame completion deadline once a 2-byte frame magic has been read, preventing framing
/// corruption under short probe timeouts or transient network jitter.
const MID_FRAME_READ_DEADLINE: Duration = Duration::from_secs(5);

/// Default signaling/direct-stream TCP port shared with Android `W2wProtocol.DEFAULT_SIGNAL_PORT`.
pub const DEFAULT_HOST_PORT: u16 = 47821;

#[derive(Debug, Error)]
pub enum StreamError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("core error: {0}")]
    Core(#[from] CoreError),
}

/// Incoming packet read from an Android-compatible direct TCP stream.
#[derive(Debug)]
pub enum DirectPacket {
    Control(ControlMessage),
    Media(MediaFrame),
}

/// Thread-safe writer half for an Android-compatible `"W2"` / `"WK"` direct TCP stream.
#[derive(Clone)]
pub struct DirectStreamWriter {
    inner: Arc<Mutex<BufWriter<TcpStream>>>,
    peer_addr: SocketAddr,
}

impl DirectStreamWriter {
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// Transmit a `"WK"` + 4B big-endian len + JSON [`ControlMessage`].
    pub fn send_control(&self, msg: &ControlMessage) -> Result<(), StreamError> {
        let json = msg
            .to_json_bytes()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        if json.len() > MAX_CONTROL_FRAME_BYTES {
            return Err(StreamError::Protocol("control frame exceeds 256 KiB".into()));
        }
        let mut header = [0u8; 6];
        header[0..2].copy_from_slice(&CONTROL_STREAM_MAGIC);
        header[2..6].copy_from_slice(&(json.len() as u32).to_be_bytes());

        let mut guard = self
            .inner
            .lock()
            .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
        guard.write_all(&header)?;
        guard.write_all(&json)?;
        guard.flush()?;
        Ok(())
    }

    /// Transmit a SPEC 24B `"W2"` [`MediaFrame`].
    pub fn send_media_frame(&self, frame: &MediaFrame) -> Result<(), StreamError> {
        let encoded = frame
            .encode()
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| StreamError::Protocol("writer lock poisoned".into()))?;
        guard.write_all(&encoded)?;
        guard.flush()?;
        Ok(())
    }

    /// Shut down the underlying TCP socket immediately (unblocks blocking reader threads in <1ms).
    pub fn close(&self) {
        if let Ok(guard) = self.inner.lock() {
            let _ = guard.get_ref().shutdown(Shutdown::Both);
        }
    }
}

/// Reader half for an Android-compatible `"W2"` / `"WK"` direct TCP stream.
pub struct DirectStreamReader {
    reader: BufReader<TcpStream>,
    prefetched_magic: Option<[u8; 2]>,
    pending_magic: Option<u8>,
}

impl DirectStreamReader {
    /// Update the underlying TCP socket read timeout (`None` for pure blocking `recv`).
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.reader.get_ref().set_read_timeout(timeout)
    }

    /// Read the next packet (blocking until data arrives, timeout, or EOF).
    /// Returns `Ok(None)` on non-fatal read timeout (`WouldBlock`/`TimedOut`) between packets
    /// while preserving any partially read first magic byte.
    pub fn read_packet(&mut self) -> Result<Option<DirectPacket>, StreamError> {
        loop {
            let magic = if let Some(m) = self.prefetched_magic.take() {
                m
            } else {
                let b0 = if let Some(first) = self.pending_magic {
                    first
                } else {
                    match read_single_byte(&mut self.reader)? {
                        Some(b) => {
                            self.pending_magic = Some(b);
                            b
                        }
                        None => return Ok(None),
                    }
                };

                let b1 = match read_single_byte(&mut self.reader)? {
                    Some(b) => b,
                    None => {
                        // Preserve `pending_magic` so the next call completes the 2-byte magic cleanly.
                        return Ok(None);
                    }
                };
                self.pending_magic = None;
                [b0, b1]
            };

            if magic == MEDIA_FRAME_MAGIC {
                let mut header_buf = [0u8; MEDIA_FRAME_HEADER_LEN];
                header_buf[0..2].copy_from_slice(&magic);
                read_exact_with_deadline(
                    &mut self.reader,
                    &mut header_buf[2..],
                    MID_FRAME_READ_DEADLINE,
                )?;
                let header = MediaFrameHeader::decode(&header_buf)
                    .map_err(|e| StreamError::Protocol(e.to_string()))?;
                let mut payload = vec![0u8; header.payload_len as usize];
                read_exact_with_deadline(
                    &mut self.reader,
                    &mut payload,
                    MID_FRAME_READ_DEADLINE,
                )?;
                return Ok(Some(DirectPacket::Media(MediaFrame { header, payload })));
            } else if magic == CONTROL_STREAM_MAGIC {
                let mut len_buf = [0u8; 4];
                read_exact_with_deadline(&mut self.reader, &mut len_buf, MID_FRAME_READ_DEADLINE)?;
                let len = u32::from_be_bytes(len_buf) as usize;
                if len == 0 || len > MAX_CONTROL_FRAME_BYTES {
                    return Err(StreamError::Protocol(format!(
                        "invalid control frame length: {len}"
                    )));
                }
                let mut payload = vec![0u8; len];
                read_exact_with_deadline(&mut self.reader, &mut payload, MID_FRAME_READ_DEADLINE)?;
                match ControlMessage::from_json_tolerant(&payload) {
                    Ok(Some(msg)) => return Ok(Some(DirectPacket::Control(msg))),
                    Ok(None) => {
                        log_warn(
                            "stream",
                            format!(
                                "Skipping unknown future control message ({len} bytes)"
                            ),
                        );
                        continue;
                    }
                    Err(e) => return Err(StreamError::Protocol(e.to_string())),
                }
            } else {
                return Err(StreamError::Protocol(format!(
                    "unknown stream frame magic: 0x{:02X} 0x{:02X}",
                    magic[0], magic[1]
                )));
            }
        }
    }
}

/// Read one byte from `reader`, returning `Ok(None)` on `WouldBlock`/`TimedOut` and
/// `Err(UnexpectedEof)` on EOF.
fn read_single_byte<R: Read>(reader: &mut R) -> Result<Option<u8>, std::io::Error> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(_) => return Ok(Some(byte[0])),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Fill `buf` completely once a frame magic has already been consumed, tolerating transient
/// `WouldBlock`/`TimedOut`/`Interrupted` up to `deadline_dur` so a frame is never split or lost.
fn read_exact_with_deadline<R: Read>(
    reader: &mut R,
    mut buf: &mut [u8],
    deadline_dur: Duration,
) -> Result<(), std::io::Error> {
    let deadline = Instant::now() + deadline_dur;
    while !buf.is_empty() {
        match reader.read(buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(n) => {
                let tmp = buf;
                buf = &mut tmp[n..];
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
                if e.kind() == ErrorKind::WouldBlock {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Split a connected `TcpStream` into `(DirectStreamWriter, DirectStreamReader)`.
pub fn split_direct_stream(
    stream: TcpStream,
    prefetched_magic: Option<[u8; 2]>,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    let _ = stream.set_nodelay(true);
    let peer_addr = stream.peer_addr()?;
    let write_clone = stream.try_clone()?;
    write_clone.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_read_timeout(read_timeout)?;

    let writer = DirectStreamWriter {
        inner: Arc::new(Mutex::new(BufWriter::with_capacity(64 * 1024, write_clone))),
        peer_addr,
    };
    let reader = DirectStreamReader {
        reader: BufReader::with_capacity(64 * 1024, stream),
        prefetched_magic,
        pending_magic: None,
    };
    Ok((writer, reader))
}

/// Connect as Controller to an Android or Desktop direct-stream host (supports IPv4 & IPv6).
pub fn connect_direct_stream(
    target: SocketAddr,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    log_info("stream", format!("Connecting direct TCP stream to {target}"));
    let stream = match TcpStream::connect_timeout(&target, connect_timeout) {
        Ok(s) => s,
        Err(e) => {
            log_warn("stream", format!("Direct TCP connect to {target} failed: {e}"));
            return Err(StreamError::Io(e));
        }
    };
    log_info("stream", format!("Direct TCP stream established with {target}"));
    split_direct_stream(stream, None, read_timeout)
}

/// Result of accepting an incoming connection on [`DualProtocolHostListener`].
pub enum AcceptedHostPeer {
    /// Mode 1: `DirectSignalClient` WebRTC SDP Offer exchanged; `str0m` UDP session ready.
    WebRtc {
        offer: CompactSignal,
        session: W2wRtcSession,
        host_nonce: String,
        peer_addr: SocketAddr,
    },
    /// Mode 2: Android `P2pTransport.kt` direct framed TCP stream (`"WK"` / `"W2"`).
    DirectStream {
        writer: DirectStreamWriter,
        reader: DirectStreamReader,
        peer_addr: SocketAddr,
    },
}

/// On-demand dual-stack (IPv4 + IPv6) TCP listener for Desktop Host that transparently serves BOTH:
/// - `w2w-core` `DirectSignalClient` WebRTC signaling (`4B length + CompactSignal JSON`), and
/// - Android `P2pTransport.kt` direct framed streams (`"WK"` / `"W2"` magic).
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
            // On Windows, IPv6 sockets default to IPV6_V6ONLY=1, so binding 0.0.0.0:<port>
            // and [::]:<port> side-by-side cleanly serves both IPv4 and IPv6 on the same port.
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
                        format!("IPv6 host listener [::]:{port} unavailable (IPv4 still active): {e}"),
                    );
                    ipv6_enabled = false;
                }
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            // On Linux and macOS, [::]:port typically defaults to IPV6_V6ONLY=0 (dual-stack).
            // Bind [::] first; if the kernel has bindv6only=1, also bind 0.0.0.0 on the same port.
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

        if prefix == CONTROL_STREAM_MAGIC || prefix == MEDIA_FRAME_MAGIC {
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
        let answer_bytes = serde_json::to_vec(&answer)
            .map_err(|e| StreamError::Protocol(e.to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use w2w_core::DirectSignalClient;
    use w2w_proto::{Platform, VideoCodec, LOCAL_CAPABILITIES};

    #[test]
    fn dual_protocol_listener_accepts_android_direct_stream() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), host.local_addr().port());

        let client_handle = thread::spawn(move || {
            let (writer, mut reader) =
                connect_direct_stream(addr, Duration::from_secs(3), Some(Duration::from_secs(3)))
                    .unwrap();
            writer
                .send_control(&ControlMessage::AuthRequest {
                    controller_name: "Pixel-Test".into(),
                    controller_platform: Platform::Android,
                    sas_code: "4829".into(),
                    caps: LOCAL_CAPABILITIES,
                })
                .unwrap();

            let pkt = reader.read_packet().unwrap().expect("expected AuthDecision");
            match pkt {
                DirectPacket::Control(ControlMessage::AuthDecision { accepted, .. }) => {
                    assert!(accepted);
                }
                other => panic!("unexpected packet: {other:?}"),
            }

            let media_pkt = reader.read_packet().unwrap().expect("expected MediaFrame");
            match media_pkt {
                DirectPacket::Media(frame) => {
                    assert_eq!(frame.header.codec, VideoCodec::Jpeg);
                    assert_eq!(frame.payload, vec![0xFF, 0xD8, 0xFF, 0xD9]);
                }
                other => panic!("unexpected packet: {other:?}"),
            }
        });

        let accepted = loop {
            if let Some(peer) = host
                .try_accept(|_| unreachable!("should take direct stream branch"))
                .unwrap()
            {
                break peer;
            }
            thread::sleep(Duration::from_millis(5));
        };

        match accepted {
            AcceptedHostPeer::DirectStream {
                writer, mut reader, ..
            } => {
                let first = reader.read_packet().unwrap().expect("AuthRequest expected");
                match first {
                    DirectPacket::Control(ControlMessage::AuthRequest {
                        controller_name,
                        controller_platform,
                        sas_code,
                        caps,
                    }) => {
                        assert_eq!(controller_name, "Pixel-Test");
                        assert_eq!(controller_platform, Platform::Android);
                        assert_eq!(sas_code, "4829");
                        assert_eq!(caps, LOCAL_CAPABILITIES);
                    }
                    other => panic!("unexpected first packet: {other:?}"),
                }

                writer
                    .send_control(&ControlMessage::AuthDecision {
                        accepted: true,
                        reason: None,
                        caps: LOCAL_CAPABILITIES,
                    })
                    .unwrap();
                let frame = MediaFrame::new(
                    VideoCodec::Jpeg,
                    true,
                    64,
                    64,
                    1,
                    1234,
                    vec![0xFF, 0xD8, 0xFF, 0xD9],
                )
                .unwrap();
                writer.send_media_frame(&frame).unwrap();
            }
            AcceptedHostPeer::WebRtc { .. } => panic!("expected DirectStream"),
        }

        client_handle.join().unwrap();
    }

    #[test]
    fn dual_protocol_listener_accepts_webrtc_direct_signal() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), host.local_addr().port());

        let (mut ctrl_rtc, offer_sdp) =
            W2wRtcSession::new_offerer("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let offer_sig = ctrl_rtc.build_compact_signal(
            "sess-dual-rtc",
            "Ctrl-Win",
            Platform::Windows,
            "nonce-a",
            offer_sdp,
        );

        let client_handle = thread::spawn(move || {
            let answer =
                DirectSignalClient::exchange(addr, &offer_sig, Duration::from_secs(5)).unwrap();
            ctrl_rtc.accept_answer(&answer.sdp_or_offer).unwrap();
            answer
        });

        let accepted = loop {
            if let Some(peer) = host
                .try_accept(|offer| {
                    let (host_rtc, answer_sdp) = W2wRtcSession::new_answerer(
                        "127.0.0.1:0".parse().unwrap(),
                        vec![],
                        &offer.sdp_or_offer,
                    )?;
                    let answer_sig = host_rtc.build_compact_signal(
                        &offer.session_id,
                        "Host-Linux",
                        Platform::Linux,
                        "nonce-b",
                        answer_sdp,
                    );
                    Ok((host_rtc, answer_sig, "nonce-b".to_string()))
                })
                .unwrap()
            {
                break peer;
            }
            thread::sleep(Duration::from_millis(5));
        };

        assert!(matches!(accepted, AcceptedHostPeer::WebRtc { .. }));
        let answer = client_handle.join().unwrap();
        assert_eq!(answer.device_name, "Host-Linux");
    }

    #[test]
    fn dual_protocol_listener_accepts_ipv6_and_ipv4_loopback() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        let port = host.local_addr().port();

        // 1. Verify IPv4 loopback works on the dual-stack listener.
        let v4_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let v4_client = thread::spawn(move || {
            let (writer, mut reader) =
                connect_direct_stream(v4_addr, Duration::from_secs(3), Some(Duration::from_secs(3)))
                    .unwrap();
            writer
                .send_control(&ControlMessage::AuthRequest {
                    controller_name: "IPv4-Peer".into(),
                    controller_platform: Platform::Windows,
                    sas_code: "1234".into(),
                    caps: LOCAL_CAPABILITIES,
                })
                .unwrap();
            let pkt = reader.read_packet().unwrap().expect("expected decision");
            assert!(matches!(
                pkt,
                DirectPacket::Control(ControlMessage::AuthDecision { accepted: true, .. })
            ));
        });

        let accepted_v4 = loop {
            if let Some(peer) = host
                .try_accept(|_| unreachable!("direct stream expected"))
                .unwrap()
            {
                break peer;
            }
            thread::sleep(Duration::from_millis(5));
        };
        match accepted_v4 {
            AcceptedHostPeer::DirectStream {
                writer,
                mut reader,
                peer_addr,
            } => {
                assert!(peer_addr.is_ipv4());
                let req = reader.read_packet().unwrap().expect("AuthRequest");
                assert!(matches!(
                    req,
                    DirectPacket::Control(ControlMessage::AuthRequest { .. })
                ));
                writer
                    .send_control(&ControlMessage::AuthDecision {
                        accepted: true,
                        reason: None,
                        caps: LOCAL_CAPABILITIES,
                    })
                    .unwrap();
            }
            AcceptedHostPeer::WebRtc { .. } => panic!("expected DirectStream for IPv4"),
        }
        v4_client.join().unwrap();

        // 2. Verify IPv6 loopback ([::1]:port) works on the exact same listener when IPv6 is available.
        if host.is_ipv6_enabled() {
            let v6_addr: SocketAddr = format!("[::1]:{port}").parse().unwrap();
            let v6_client = thread::spawn(move || {
                let (writer, mut reader) = connect_direct_stream(
                    v6_addr,
                    Duration::from_secs(3),
                    Some(Duration::from_secs(3)),
                )
                .unwrap();
                writer
                    .send_control(&ControlMessage::AuthRequest {
                        controller_name: "IPv6-Peer".into(),
                        controller_platform: Platform::Linux,
                        sas_code: "5678".into(),
                        caps: LOCAL_CAPABILITIES,
                    })
                    .unwrap();
                let pkt = reader.read_packet().unwrap().expect("expected decision");
                assert!(matches!(
                    pkt,
                    DirectPacket::Control(ControlMessage::AuthDecision { accepted: true, .. })
                ));
            });

            let accepted_v6 = loop {
                if let Some(peer) = host
                    .try_accept(|_| unreachable!("direct stream expected"))
                    .unwrap()
                {
                    break peer;
                }
                thread::sleep(Duration::from_millis(5));
            };
            match accepted_v6 {
                AcceptedHostPeer::DirectStream {
                    writer,
                    mut reader,
                    peer_addr,
                } => {
                    assert!(peer_addr.is_ipv6());
                    let req = reader.read_packet().unwrap().expect("AuthRequest");
                    assert!(matches!(
                        req,
                        DirectPacket::Control(ControlMessage::AuthRequest { .. })
                    ));
                    writer
                        .send_control(&ControlMessage::AuthDecision {
                            accepted: true,
                            reason: None,
                            caps: LOCAL_CAPABILITIES,
                        })
                        .unwrap();
                }
                AcceptedHostPeer::WebRtc { .. } => panic!("expected DirectStream for IPv6"),
            }
            v6_client.join().unwrap();
        }
    }

    #[test]
    fn direct_stream_reader_preserves_partial_magic_skips_unknown_control_and_hands_off_blocking() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let _ = sock.set_nodelay(true);

            // 1. Send only byte 0 of magic ("W"), then pause so reader hits a short read timeout.
            sock.write_all(b"W").unwrap();
            sock.flush().unwrap();
            thread::sleep(Duration::from_millis(120));

            // 2. Complete magic ("K") + an unknown future control message that must be skipped.
            let future_json = br#"{"type":"future_v9_telemetry","val":42}"#;
            sock.write_all(b"K").unwrap();
            sock.write_all(&(future_json.len() as u32).to_be_bytes())
                .unwrap();
            sock.write_all(future_json).unwrap();

            // 3. Immediately follow with a real Ping control packet.
            let ping = ControlMessage::Ping {
                seq: 7,
                sent_ms: 12345,
            };
            let ping_json = ping.to_json_bytes().unwrap();
            sock.write_all(&CONTROL_STREAM_MAGIC).unwrap();
            sock.write_all(&(ping_json.len() as u32).to_be_bytes())
                .unwrap();
            sock.write_all(&ping_json).unwrap();
            sock.flush().unwrap();

            // 4. Wait briefly, then send a Pong after client switches to blocking (timeout=None).
            thread::sleep(Duration::from_millis(80));
            let pong = ControlMessage::Pong {
                seq: 7,
                echoed_ms: 12345,
            };
            let pong_json = pong.to_json_bytes().unwrap();
            sock.write_all(&CONTROL_STREAM_MAGIC).unwrap();
            sock.write_all(&(pong_json.len() as u32).to_be_bytes())
                .unwrap();
            sock.write_all(&pong_json).unwrap();
            sock.flush().unwrap();
        });

        // Start with short 40ms timeout so reading after byte 0 times out cleanly.
        let (_writer, mut reader) =
            connect_direct_stream(addr, Duration::from_secs(2), Some(Duration::from_millis(40)))
                .unwrap();

        // First call should time out after buffering b'W' in `pending_magic`.
        assert!(reader.read_packet().unwrap().is_none());

        // Subsequent call(s) must complete "WK", skip unknown future control message, and return Ping(7).
        let first_pkt = loop {
            if let Some(pkt) = reader.read_packet().unwrap() {
                break pkt;
            }
        };
        assert!(matches!(
            first_pkt,
            DirectPacket::Control(ControlMessage::Ping { seq: 7, sent_ms: 12345 })
        ));

        // Switch to pure blocking mode (`None`) and read Pong(7).
        reader.set_read_timeout(None).unwrap();
        let second_pkt = reader.read_packet().unwrap().expect("blocking read should yield Pong");
        assert!(matches!(
            second_pkt,
            DirectPacket::Control(ControlMessage::Pong {
                seq: 7,
                echoed_ms: 12345
            })
        ));

        server.join().unwrap();
    }
}

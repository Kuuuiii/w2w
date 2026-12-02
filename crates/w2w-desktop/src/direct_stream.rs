//! Android-compatible LAN/Overlay direct TCP framed stream (`"W2"` media + `"WK"` control)
//! and dual-protocol host listener that transparently handles both:
//! 1. `w2w-core` `DirectSignalClient` (`str0m` WebRTC SDP Offer/Answer exchange), and
//! 2. Android `P2pTransport.kt` direct framed TCP sessions.

use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use thiserror::Error;
use w2w_core::{CoreError, W2wRtcSession};
use w2w_proto::{
    CompactSignal, ControlMessage, MediaFrame, MediaFrameHeader, SignalRole, MEDIA_FRAME_HEADER_LEN,
    MEDIA_FRAME_MAGIC,
};

/// Two-byte magic prefix for JSON control frames on Android `P2pTransport.kt` TCP streams.
pub const CONTROL_STREAM_MAGIC: [u8; 2] = *b"WK";

/// Maximum accepted JSON control frame length (256 KiB, matching Android `W2wProtocol.kt`).
pub const MAX_CONTROL_FRAME_BYTES: usize = 256 * 1024;

/// Maximum accepted signaling JSON length (256 KiB, matching `w2w-core::direct_signal`).
const MAX_SIGNAL_PACKET_BYTES: usize = 256 * 1024;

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

    /// Shut down the underlying TCP socket immediately.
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
}

impl DirectStreamReader {
    /// Read the next packet (blocking until data arrives, timeout, or EOF).
    /// Returns `Ok(None)` on non-fatal read timeout (`WouldBlock`/`TimedOut`).
    pub fn read_packet(&mut self) -> Result<Option<DirectPacket>, StreamError> {
        let magic = if let Some(m) = self.prefetched_magic.take() {
            m
        } else {
            let mut m = [0u8; 2];
            match self.reader.read_exact(&mut m) {
                Ok(()) => m,
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(StreamError::Io(e)),
            }
        };

        if magic == MEDIA_FRAME_MAGIC {
            let mut header_buf = [0u8; MEDIA_FRAME_HEADER_LEN];
            header_buf[0..2].copy_from_slice(&magic);
            self.reader.read_exact(&mut header_buf[2..])?;
            let header = MediaFrameHeader::decode(&header_buf)
                .map_err(|e| StreamError::Protocol(e.to_string()))?;
            let mut payload = vec![0u8; header.payload_len as usize];
            self.reader.read_exact(&mut payload)?;
            Ok(Some(DirectPacket::Media(MediaFrame { header, payload })))
        } else if magic == CONTROL_STREAM_MAGIC {
            let mut len_buf = [0u8; 4];
            self.reader.read_exact(&mut len_buf)?;
            let len = u32::from_be_bytes(len_buf) as usize;
            if len == 0 || len > MAX_CONTROL_FRAME_BYTES {
                return Err(StreamError::Protocol(format!(
                    "invalid control frame length: {len}"
                )));
            }
            let mut payload = vec![0u8; len];
            self.reader.read_exact(&mut payload)?;
            let msg = ControlMessage::from_json_bytes(&payload)
                .map_err(|e| StreamError::Protocol(e.to_string()))?;
            Ok(Some(DirectPacket::Control(msg)))
        } else {
            Err(StreamError::Protocol(format!(
                "unknown stream frame magic: 0x{:02X} 0x{:02X}",
                magic[0], magic[1]
            )))
        }
    }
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
    };
    Ok((writer, reader))
}

/// Connect as Controller to an Android or Desktop direct-stream host.
pub fn connect_direct_stream(
    target: SocketAddr,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
) -> Result<(DirectStreamWriter, DirectStreamReader), StreamError> {
    let stream = TcpStream::connect_timeout(&target, connect_timeout)?;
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

/// On-demand TCP listener for Desktop Host that transparently serves BOTH:
/// - `w2w-core` `DirectSignalClient` WebRTC signaling (`4B length + CompactSignal JSON`), and
/// - Android `P2pTransport.kt` direct framed streams (`"WK"` / `"W2"` magic).
pub struct DualProtocolHostListener {
    listener: TcpListener,
    local_addr: SocketAddr,
}

impl DualProtocolHostListener {
    /// Bind on-demand to `preferred_port` (falling back to ephemeral port `0` if busy).
    pub fn bind(preferred_port: u16) -> Result<Self, StreamError> {
        let listener = TcpListener::bind(("0.0.0.0", preferred_port))
            .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Non-blocking accept: returns `Ok(None)` if no peer is currently connecting.
    pub fn try_accept<F>(&self, on_webrtc_offer: F) -> Result<Option<AcceptedHostPeer>, StreamError>
    where
        F: FnOnce(&CompactSignal) -> Result<(W2wRtcSession, CompactSignal, String), CoreError>,
    {
        match self.listener.accept() {
            Ok((mut stream, peer_addr)) => {
                stream.set_nonblocking(false)?;
                let _ = stream.set_nodelay(true);
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;

                let mut prefix = [0u8; 2];
                stream.read_exact(&mut prefix)?;

                if prefix == CONTROL_STREAM_MAGIC || prefix == MEDIA_FRAME_MAGIC {
                    let (writer, reader) = split_direct_stream(
                        stream,
                        Some(prefix),
                        Some(Duration::from_millis(100)),
                    )?;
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

                let (session, answer, host_nonce) = on_webrtc_offer(&offer)?;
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
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(StreamError::Io(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use w2w_core::DirectSignalClient;
    use w2w_proto::{Platform, VideoCodec};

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
                    }) => {
                        assert_eq!(controller_name, "Pixel-Test");
                        assert_eq!(controller_platform, Platform::Android);
                        assert_eq!(sas_code, "4829");
                    }
                    other => panic!("unexpected first packet: {other:?}"),
                }

                writer
                    .send_control(&ControlMessage::AuthDecision {
                        accepted: true,
                        reason: None,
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
}

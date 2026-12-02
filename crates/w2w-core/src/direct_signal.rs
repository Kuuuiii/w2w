use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use w2w_proto::{decode_signal, encode_signal, CompactSignal, Platform, SignalRole, PROTOCOL_VERSION};

use crate::error::CoreError;

const MAX_SIGNAL_PACKET_BYTES: usize = 256 * 1024;

/// On-demand TCP signaling listener for one-click LAN / Overlay SDP exchange.
///
/// Only bind this listener when the local host user opens a session, and drop it immediately
/// once the WebRTC session is negotiated or cancelled.
pub struct DirectSignalHost {
    listener: TcpListener,
    local_addr: SocketAddr,
}

impl DirectSignalHost {
    /// Bind an on-demand TCP listener (use port `0` for an ephemeral port).
    pub fn bind(addr: SocketAddr) -> Result<Self, CoreError> {
        let listener = TcpListener::bind(addr)?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            local_addr,
        })
    }

    /// The bound TCP address advertised in [`w2w_proto::LanBeacon::signal_port`].
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Non-blocking single attempt to accept a controller's Offer and reply with an Answer.
    /// Returns `Ok(None)` if no peer has connected yet.
    pub fn try_accept_once<F>(
        &self,
        io_timeout: Duration,
        on_offer: F,
    ) -> Result<Option<CompactSignal>, CoreError>
    where
        F: FnOnce(&CompactSignal) -> Result<CompactSignal, CoreError>,
    {
        match self.listener.accept() {
            Ok((mut stream, _peer_addr)) => {
                stream.set_nonblocking(false)?;
                let _ = stream.set_nodelay(true);
                stream.set_read_timeout(Some(io_timeout))?;
                stream.set_write_timeout(Some(io_timeout))?;

                let offer = read_framed_signal(&mut stream)?;
                if offer.role != SignalRole::Offer {
                    return Err(CoreError::Signaling(
                        "expected SignalRole::Offer from controller".into(),
                    ));
                }
                let answer = on_offer(&offer)?;
                if answer.role != SignalRole::Answer {
                    return Err(CoreError::Signaling(
                        "host callback must produce SignalRole::Answer".into(),
                    ));
                }
                write_framed_signal(&mut stream, &answer)?;
                let _ = stream.shutdown(std::net::Shutdown::Both);
                Ok(Some(offer))
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(CoreError::Io(e)),
        }
    }

    /// Wait up to `timeout` for a single incoming controller Offer, invoke `on_offer` to build
    /// the Answer, transmit it back, and close the stream.
    pub fn accept_offer_and_reply<F>(
        &self,
        timeout: Duration,
        on_offer: F,
    ) -> Result<CompactSignal, CoreError>
    where
        F: FnOnce(&CompactSignal) -> Result<CompactSignal, CoreError>,
    {
        let deadline = Instant::now() + timeout;
        let mut callback = Some(on_offer);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CoreError::Timeout(
                    "timed out waiting for direct LAN/Overlay signaling offer".into(),
                ));
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false)?;
                    let _ = stream.set_nodelay(true);
                    let io_timeout = remaining.min(Duration::from_secs(10));
                    stream.set_read_timeout(Some(io_timeout))?;
                    stream.set_write_timeout(Some(io_timeout))?;

                    let offer = read_framed_signal(&mut stream)?;
                    if offer.role != SignalRole::Offer {
                        return Err(CoreError::Signaling(
                            "expected SignalRole::Offer from controller".into(),
                        ));
                    }
                    let cb = callback.take().expect("callback called once");
                    let answer = cb(&offer)?;
                    if answer.role != SignalRole::Answer {
                        return Err(CoreError::Signaling(
                            "host callback must produce SignalRole::Answer".into(),
                        ));
                    }
                    write_framed_signal(&mut stream, &answer)?;
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    return Ok(offer);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(CoreError::Io(e)),
            }
        }
    }
}

/// Client side of on-demand LAN / Overlay direct TCP signaling exchange.
pub struct DirectSignalClient;

impl DirectSignalClient {
    /// Connect to a ready host's `signal_port`, send Offer, receive Answer, and close TCP.
    ///
    /// Error classification:
    /// - TCP connect errors return [`CoreError::Io`] (e.g. `ConnectionRefused`, `TimedOut`).
    /// - Post-connect read/write failures or timeouts return [`CoreError::SignalRead`],
    ///   while framing/JSON mismatches return [`CoreError::Signaling`] / [`CoreError::Json`].
    ///   Callers can inspect [`CoreError::is_post_connect_signal_error`] to decide whether to
    ///   fall back to another protocol on the same reachable TCP port.
    pub fn exchange(
        host_addr: SocketAddr,
        offer: &CompactSignal,
        timeout: Duration,
    ) -> Result<CompactSignal, CoreError> {
        if offer.role != SignalRole::Offer {
            return Err(CoreError::Signaling(
                "DirectSignalClient::exchange requires SignalRole::Offer".into(),
            ));
        }
        let mut stream = TcpStream::connect_timeout(&host_addr, timeout)?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        write_framed_signal(&mut stream, offer).map_err(map_post_connect_io)?;
        let answer = read_framed_signal(&mut stream).map_err(map_post_connect_io)?;
        if answer.role != SignalRole::Answer {
            return Err(CoreError::Signaling(
                "expected SignalRole::Answer from host".into(),
            ));
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
        Ok(answer)
    }
}

fn map_post_connect_io(err: CoreError) -> CoreError {
    match err {
        CoreError::Io(io_err) => CoreError::SignalRead(io_err),
        other => other,
    }
}

/// Helper for serverless out-of-band offline connection codes (`w2w1:...`).
pub struct OfflineSignalExchange;

impl OfflineSignalExchange {
    /// Build and encode an offline Offer code (`w2w1:...`).
    pub fn encode_offer(
        session_id: impl Into<String>,
        device_name: impl Into<String>,
        platform: Platform,
        sas_nonce: impl Into<String>,
        offer_sdp: impl Into<String>,
    ) -> Result<String, CoreError> {
        let sig = CompactSignal {
            v: PROTOCOL_VERSION,
            role: SignalRole::Offer,
            session_id: session_id.into(),
            device_name: device_name.into(),
            platform,
            sas_nonce: sas_nonce.into(),
            sdp_or_offer: offer_sdp.into(),
        };
        Ok(encode_signal(&sig)?)
    }

    /// Decode an offline Offer code (`w2w1:...`) and verify its role.
    pub fn decode_offer(code: &str) -> Result<CompactSignal, CoreError> {
        let sig = decode_signal(code)?;
        if sig.role != SignalRole::Offer {
            return Err(CoreError::Signaling(
                "offline code is not an Offer".into(),
            ));
        }
        Ok(sig)
    }

    /// Build and encode an offline Answer code (`w2w1:...`).
    pub fn encode_answer(
        session_id: impl Into<String>,
        device_name: impl Into<String>,
        platform: Platform,
        sas_nonce: impl Into<String>,
        answer_sdp: impl Into<String>,
    ) -> Result<String, CoreError> {
        let sig = CompactSignal {
            v: PROTOCOL_VERSION,
            role: SignalRole::Answer,
            session_id: session_id.into(),
            device_name: device_name.into(),
            platform,
            sas_nonce: sas_nonce.into(),
            sdp_or_offer: answer_sdp.into(),
        };
        Ok(encode_signal(&sig)?)
    }

    /// Decode an offline Answer code (`w2w1:...`) and verify its role.
    pub fn decode_answer(code: &str) -> Result<CompactSignal, CoreError> {
        let sig = decode_signal(code)?;
        if sig.role != SignalRole::Answer {
            return Err(CoreError::Signaling(
                "offline code is not an Answer".into(),
            ));
        }
        Ok(sig)
    }
}

fn write_framed_signal(stream: &mut TcpStream, signal: &CompactSignal) -> Result<(), CoreError> {
    signal.validate()?;
    let payload = serde_json::to_vec(signal)?;
    if payload.len() > MAX_SIGNAL_PACKET_BYTES {
        return Err(CoreError::Signaling(format!(
            "signaling packet exceeds {MAX_SIGNAL_PACKET_BYTES} bytes"
        )));
    }
    let len_prefix = (payload.len() as u32).to_be_bytes();
    stream.write_all(&len_prefix)?;
    stream.write_all(&payload)?;
    stream.flush()?;
    Ok(())
}

fn read_framed_signal(stream: &mut TcpStream) -> Result<CompactSignal, CoreError> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_SIGNAL_PACKET_BYTES {
        return Err(CoreError::Signaling(format!(
            "invalid signaling frame length: {len}"
        )));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    let sig: CompactSignal = serde_json::from_slice(&buf)?;
    sig.validate()?;
    Ok(sig)
}

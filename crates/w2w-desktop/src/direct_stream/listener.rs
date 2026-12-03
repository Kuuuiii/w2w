//! On-demand dual-stack (IPv4 + IPv6) TCP host listener serving:
//! 1. DirectStream TCP `"WE"` 1-RTT AES-128-GCM encrypted streams (Default, Fail-Closed),
//!    guarded by `3s` unauth handshake timeout, `<= 4` concurrent unauth sessions, and `3-fail 30s`
//!    per-IP cooldown via `w2w_core::WeRateLimiter`.
//! 2. WebRTC direct signaling (`4B length + CompactSignal JSON`).
//! 3. Legacy cleartext DirectStream (`"WK"` / `"W2"` / `"WA"`) ONLY when explicitly opted in by the
//!    local user (`allow_legacy_plaintext == true`).

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use w2w_core::{
    CoreError, GamingKeypair, W2wRtcSession, WeHello, WeRateLimiter, WeRole, WeSessionKeys,
    WE_HANDSHAKE_TIMEOUT, WE_HELLO_LEN, WE_MAGIC,
};
use w2w_proto::{
    CompactSignal, SignalRole, AUDIO_FRAME_MAGIC, LOCAL_CAPABILITIES, MEDIA_FRAME_MAGIC,
};

use super::framing::{
    split_direct_stream, split_encrypted_direct_stream, DirectStreamReader, DirectStreamWriter,
};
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
    /// Mode 2: Direct framed TCP stream (`"WE"` 1-RTT AES-128-GCM encrypted or explicit legacy plaintext).
    DirectStream {
        writer: DirectStreamWriter,
        reader: DirectStreamReader,
        peer_addr: SocketAddr,
        is_encrypted: bool,
        we_sas_code: Option<String>,
        we_peer_caps: Option<u32>,
    },
}

/// RAII guard ensuring `WeRateLimiter::end_handshake()` is always invoked on every return path.
struct HandshakeSlotGuard<'a>(&'a Mutex<WeRateLimiter>);

impl Drop for HandshakeSlotGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut rl) = self.0.lock() {
            rl.end_handshake();
        }
    }
}

/// On-demand dual-stack (IPv4 + IPv6) TCP listener for Desktop Host.
pub struct DualProtocolHostListener {
    listeners: Vec<TcpListener>,
    local_addr: SocketAddr,
    ipv6_enabled: bool,
    local_caps: u32,
    allow_legacy_plaintext: Arc<AtomicBool>,
    rate_limiter: Mutex<WeRateLimiter>,
}

impl DualProtocolHostListener {
    /// Bind on-demand with Fail-Closed `"WE"` AEAD defaults (`allow_legacy_plaintext = false`).
    pub fn bind(preferred_port: u16) -> Result<Self, StreamError> {
        Self::bind_with_options(
            preferred_port,
            LOCAL_CAPABILITIES,
            Arc::new(AtomicBool::new(false)),
        )
    }

    /// Bind on-demand with explicit runtime capability bitmask and shared `allow_legacy_plaintext` toggle.
    pub fn bind_with_options(
        preferred_port: u16,
        local_caps: u32,
        allow_legacy_plaintext: Arc<AtomicBool>,
    ) -> Result<Self, StreamError> {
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
                "DualProtocolHostListener bound on port {} (ipv4=true, ipv6={}, sockets={}, caps=0x{:X}, legacy_plaintext={})",
                local_addr.port(),
                ipv6_enabled,
                listeners.len(),
                local_caps,
                allow_legacy_plaintext.load(Ordering::Acquire)
            ),
        );

        Ok(Self {
            listeners,
            local_addr,
            ipv6_enabled,
            local_caps,
            allow_legacy_plaintext,
            rate_limiter: Mutex::new(WeRateLimiter::new()),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns `true` if the host listener is actively accepting IPv6 connections.
    pub fn is_ipv6_enabled(&self) -> bool {
        self.ipv6_enabled
    }

    /// Update whether legacy unencrypted `"WK"`/`"W2"`/`"WA"` connections are permitted.
    pub fn set_allow_legacy_plaintext(&self, allow: bool) {
        self.allow_legacy_plaintext.store(allow, Ordering::Release);
    }

    /// Returns `true` if legacy unencrypted connections are currently permitted.
    pub fn allow_legacy_plaintext(&self) -> bool {
        self.allow_legacy_plaintext.load(Ordering::Acquire)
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

        let peer_ip = peer_addr.ip();
        {
            let mut rl = self
                .rate_limiter
                .lock()
                .map_err(|_| StreamError::Protocol("rate limiter lock poisoned".into()))?;
            if let Err(e) = rl.begin_handshake(peer_ip, Instant::now()) {
                let _ = stream.shutdown(Shutdown::Both);
                log_warn(
                    "host",
                    format!("Handshake rate-limited for {peer_addr}: {e}"),
                );
                return Err(StreamError::Core(e));
            }
        }
        let _slot_guard = HandshakeSlotGuard(&self.rate_limiter);

        stream.set_nonblocking(false)?;
        let _ = stream.set_nodelay(true);
        // Enforce strict 3-second unauthenticated handshake timeout!
        stream.set_read_timeout(Some(WE_HANDSHAKE_TIMEOUT))?;
        stream.set_write_timeout(Some(WE_HANDSHAKE_TIMEOUT))?;

        let mut prefix = [0u8; 2];
        if let Err(e) = stream.read_exact(&mut prefix) {
            self.record_failure(peer_ip);
            log_warn(
                "host",
                format!("Failed reading protocol header from {peer_addr}: {e}"),
            );
            return Err(StreamError::Io(e));
        }

        // Branch 1: v1.4 DirectStream TCP "WE" 1-RTT AES-128-GCM encrypted handshake (Default)
        if prefix == WE_MAGIC {
            let mut hello_buf = [0u8; WE_HELLO_LEN];
            hello_buf[0..2].copy_from_slice(&prefix);
            if let Err(e) = stream.read_exact(&mut hello_buf[2..]) {
                self.record_failure(peer_ip);
                log_warn("host", format!("Truncated WE Hello from {peer_addr}: {e}"));
                return Err(StreamError::Io(e));
            }
            let ctrl_hello = match WeHello::decode(&hello_buf) {
                Ok(h) => h,
                Err(e) => {
                    self.record_failure(peer_ip);
                    log_warn("host", format!("Invalid WE Hello from {peer_addr}: {e}"));
                    return Err(StreamError::Core(e));
                }
            };

            let host_kp = GamingKeypair::generate();
            let host_hello = WeHello::generate(WeRole::Host, self.local_caps, &host_kp);
            let keys = match WeSessionKeys::derive_from_handshake(
                WeRole::Host,
                &host_kp,
                &host_hello,
                &ctrl_hello,
            ) {
                Ok(k) => k,
                Err(e) => {
                    self.record_failure(peer_ip);
                    log_warn(
                        "host",
                        format!("WE handshake key derivation rejected for {peer_addr}: {e}"),
                    );
                    return Err(StreamError::Core(e));
                }
            };

            let host_wire = host_hello.encode();
            if let Err(e) = stream.write_all(&host_wire).and_then(|_| stream.flush()) {
                self.record_failure(peer_ip);
                return Err(StreamError::Io(e));
            }

            self.record_success(peer_ip);
            let tx_cipher = keys.to_cipher(WeRole::Host);
            let rx_cipher = keys.to_cipher(WeRole::Host);
            let (writer, reader) =
                split_encrypted_direct_stream(stream, tx_cipher, rx_cipher, None)?;
            log_info(
                "host",
                format!(
                    "Accepted encrypted WE DirectStream from {peer_addr} (SAS={}, peer_caps=0x{:X})",
                    keys.sas_code, ctrl_hello.caps
                ),
            );
            return Ok(Some(AcceptedHostPeer::DirectStream {
                writer,
                reader,
                peer_addr,
                is_encrypted: true,
                we_sas_code: Some(keys.sas_code),
                we_peer_caps: Some(ctrl_hello.caps),
            }));
        }

        // Branch 2: Legacy cleartext DirectStream ("WK" / "W2" / "WA") — Fail-Closed unless opted in!
        if prefix == CONTROL_STREAM_MAGIC
            || prefix == MEDIA_FRAME_MAGIC
            || prefix == AUDIO_FRAME_MAGIC
        {
            if !self.allow_legacy_plaintext.load(Ordering::Acquire) {
                self.record_failure(peer_ip);
                let _ = stream.shutdown(Shutdown::Both);
                let msg = format!(
                    "Rejected unencrypted legacy DirectStream from {peer_addr} (Fail-Closed: upgrade peer to v1.4+ or explicitly enable \"Allow legacy unencrypted TCP\")"
                );
                log_warn("host", &msg);
                return Err(StreamError::Protocol(msg));
            }

            self.record_success(peer_ip);
            log_warn(
                "host",
                format!(
                    "Accepted LEGACY UNENCRYPTED DirectStream from {peer_addr} (explicit user opt-in)"
                ),
            );
            let (writer, reader) = split_direct_stream(stream, Some(prefix), None)?;
            return Ok(Some(AcceptedHostPeer::DirectStream {
                writer,
                reader,
                peer_addr,
                is_encrypted: false,
                we_sas_code: None,
                we_peer_caps: None,
            }));
        }

        // Branch 3: w2w-core DirectSignalClient 4-byte length-prefixed JSON WebRTC Offer.
        let mut rest_len = [0u8; 2];
        if let Err(e) = stream.read_exact(&mut rest_len) {
            self.record_failure(peer_ip);
            return Err(StreamError::Io(e));
        }
        let total_len =
            u32::from_be_bytes([prefix[0], prefix[1], rest_len[0], rest_len[1]]) as usize;
        if total_len == 0 || total_len > MAX_SIGNAL_PACKET_BYTES {
            self.record_failure(peer_ip);
            log_warn(
                "host",
                format!("Rejected invalid signaling length ({total_len}) from {peer_addr}"),
            );
            return Err(StreamError::Protocol(format!(
                "invalid direct signaling frame length: {total_len}"
            )));
        }
        let mut json_buf = vec![0u8; total_len];
        if let Err(e) = stream.read_exact(&mut json_buf) {
            self.record_failure(peer_ip);
            return Err(StreamError::Io(e));
        }

        let offer: CompactSignal = match serde_json::from_slice(&json_buf) {
            Ok(o) => o,
            Err(e) => {
                self.record_failure(peer_ip);
                return Err(StreamError::Protocol(format!("invalid Offer JSON: {e}")));
            }
        };
        if let Err(e) = offer.validate() {
            self.record_failure(peer_ip);
            return Err(StreamError::Protocol(e.to_string()));
        }
        if offer.role != SignalRole::Offer {
            self.record_failure(peer_ip);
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
        self.record_success(peer_ip);

        Ok(Some(AcceptedHostPeer::WebRtc {
            offer,
            session,
            host_nonce,
            peer_addr,
        }))
    }

    fn record_failure(&self, ip: IpAddr) {
        if let Ok(mut rl) = self.rate_limiter.lock() {
            let locked = rl.record_auth_failure(ip, Instant::now());
            if locked {
                log_warn(
                    "host",
                    format!(
                        "Per-IP rate limiter triggered 30s cooldown for {ip} after 3 consecutive handshake failures"
                    ),
                );
            }
        }
    }

    fn record_success(&self, ip: IpAddr) {
        if let Ok(mut rl) = self.rate_limiter.lock() {
            rl.record_auth_success(ip);
        }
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

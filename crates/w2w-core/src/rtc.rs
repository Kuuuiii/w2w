use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use w2w_proto::{
    CompactSignal, ControlMessage, MediaFrame, MediaFrameReassembler, Platform, SignalRole,
    PROTOCOL_VERSION,
};

use crate::crypto_provider::pure_rust_crypto_provider;
use crate::error::CoreError;
use crate::security::HostConsentGuard;

/// DataChannel label for reliable ordered [`ControlMessage`] traffic.
pub const CONTROL_CHANNEL_LABEL: &str = "w2w-ctrl";

/// DataChannel label for binary framed [`MediaFrame`] traffic.
pub const MEDIA_CHANNEL_LABEL: &str = "w2w-media";

/// Conservative per-chunk payload cap for SCTP DataChannel framing (~14 KiB).
pub const MAX_DC_CHUNK_PAYLOAD: usize = 14_000;

/// Maximum number of outbound media chunks buffered before dropping stale queued chunks
/// (`32 * 14 KiB ≈ 448 KiB`), preventing unbounded latency buildup or control starvation.
pub const MAX_MEDIA_QUEUE_CHUNKS: usize = 32;

/// Session negotiation role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtcRole {
    Offerer,
    Answerer,
}

/// High-level events produced by [`W2wRtcSession::poll`].
#[derive(Debug)]
pub enum RtcSessionEvent {
    /// ICE + DTLS-SRTP end-to-end encryption established.
    Connected,
    /// ICE / DTLS disconnected.
    Disconnected,
    /// Both `w2w-ctrl` and `w2w-media` DataChannels are open and ready for exchange.
    ChannelsReady,
    /// Decoded reliable [`ControlMessage`] received over `w2w-ctrl`.
    ControlMessage(ControlMessage),
    /// Reassembled [`MediaFrame`] received over `w2w-media`.
    MediaFrame(MediaFrame),
}

/// Pure-Rust Sans-I/O WebRTC P2P session driven over a single UDP socket via `str0m` + `rust-crypto`.
///
/// Strictly maintains `str0m`'s single-mutation invariant: every mutation of the underlying `Rtc`
/// instance immediately drains `poll_output()` to `Output::Timeout`.
pub struct W2wRtcSession {
    role: RtcRole,
    socket: UdpSocket,
    local_addr: SocketAddr,
    registered_local_addrs: Vec<SocketAddr>,
    rtc: Rtc,
    pending_offer: Option<SdpPendingOffer>,
    next_timeout: Instant,
    connected: bool,
    ctrl_channel: Option<ChannelId>,
    ctrl_open: bool,
    media_channel: Option<ChannelId>,
    media_open: bool,
    channels_ready_emitted: bool,
    events: VecDeque<RtcSessionEvent>,
    ctrl_queue: VecDeque<Vec<u8>>,
    media_queue: VecDeque<Vec<u8>>,
    reassembler: MediaFrameReassembler,
}

impl W2wRtcSession {
    /// Create a new WebRTC session as Offerer (binds a single non-blocking UDP socket,
    /// registers local candidates, creates `w2w-ctrl` and `w2w-media` DataChannels, and returns
    /// `(session, offer_sdp)`).
    pub fn new_offerer(
        bind_addr: SocketAddr,
        extra_local_candidates: Vec<SocketAddr>,
    ) -> Result<(Self, String), CoreError> {
        let socket = UdpSocket::bind(bind_addr)?;
        socket.set_nonblocking(true)?;
        let local_addr = socket.local_addr()?;

        let mut rtc = Rtc::builder()
            .set_crypto_provider(pure_rust_crypto_provider())
            .build(Instant::now());
        let registered_local_addrs =
            register_local_candidates(&mut rtc, local_addr, &extra_local_candidates)?;

        let mut change = rtc.sdp_api();
        let ctrl_id = change.add_channel(CONTROL_CHANNEL_LABEL.to_string());
        let media_id = change.add_channel_with_config(ChannelConfig {
            label: MEDIA_CHANNEL_LABEL.to_string(),
            ordered: true,
            reliability: Reliability::Reliable,
            negotiated: None,
            protocol: String::new(),
        });
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| CoreError::Sdp("failed to produce SDP offer".into()))?;
        let offer_sdp = offer.to_sdp_string();

        let mut session = Self {
            role: RtcRole::Offerer,
            socket,
            local_addr,
            registered_local_addrs,
            rtc,
            pending_offer: Some(pending),
            next_timeout: Instant::now(),
            connected: false,
            ctrl_channel: Some(ctrl_id),
            ctrl_open: false,
            media_channel: Some(media_id),
            media_open: false,
            channels_ready_emitted: false,
            events: VecDeque::new(),
            ctrl_queue: VecDeque::new(),
            media_queue: VecDeque::new(),
            reassembler: MediaFrameReassembler::new(16),
        };
        session.drain_outputs()?;
        Ok((session, offer_sdp))
    }

    /// Create a new WebRTC session as Answerer from a remote Offer SDP string.
    /// Returns `(session, answer_sdp)`.
    pub fn new_answerer(
        bind_addr: SocketAddr,
        extra_local_candidates: Vec<SocketAddr>,
        remote_offer_sdp: &str,
    ) -> Result<(Self, String), CoreError> {
        let socket = UdpSocket::bind(bind_addr)?;
        socket.set_nonblocking(true)?;
        let local_addr = socket.local_addr()?;

        let mut rtc = Rtc::builder()
            .set_crypto_provider(pure_rust_crypto_provider())
            .build(Instant::now());
        let registered_local_addrs =
            register_local_candidates(&mut rtc, local_addr, &extra_local_candidates)?;

        let offer = SdpOffer::from_sdp_string(remote_offer_sdp)
            .map_err(|e| CoreError::Sdp(format!("invalid remote offer SDP: {e}")))?;
        let answer = rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| CoreError::Sdp(format!("failed to accept SDP offer: {e}")))?;
        let answer_sdp = answer.to_sdp_string();

        let mut session = Self {
            role: RtcRole::Answerer,
            socket,
            local_addr,
            registered_local_addrs,
            rtc,
            pending_offer: None,
            next_timeout: Instant::now(),
            connected: false,
            ctrl_channel: None,
            ctrl_open: false,
            media_channel: None,
            media_open: false,
            channels_ready_emitted: false,
            events: VecDeque::new(),
            ctrl_queue: VecDeque::new(),
            media_queue: VecDeque::new(),
            reassembler: MediaFrameReassembler::new(16),
        };
        session.drain_outputs()?;
        Ok((session, answer_sdp))
    }

    /// Apply the remote Answer SDP on the Offerer side to begin ICE connectivity checks and DTLS.
    pub fn accept_answer(&mut self, remote_answer_sdp: &str) -> Result<(), CoreError> {
        let pending = self
            .pending_offer
            .take()
            .ok_or_else(|| CoreError::Sdp("no pending offer to match answer".into()))?;
        let answer = SdpAnswer::from_sdp_string(remote_answer_sdp)
            .map_err(|e| CoreError::Sdp(format!("invalid remote answer SDP: {e}")))?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| CoreError::Sdp(format!("failed to accept SDP answer: {e}")))?;
        self.drain_outputs()?;
        Ok(())
    }

    /// Inject an additional local server-reflexive (STUN) candidate before or during ICE.
    pub fn add_local_srflx_candidate(&mut self, public_addr: SocketAddr) -> Result<(), CoreError> {
        let base = self.resolve_receive_destination(public_addr);
        let cand = Candidate::server_reflexive(public_addr, base, "udp")
            .map_err(|e| CoreError::Rtc(format!("invalid srflx candidate: {e}")))?;
        self.rtc.add_local_candidate(cand);
        self.drain_outputs()?;
        Ok(())
    }

    /// Inject a remote ICE host candidate directly (useful for trickle or overlay hints).
    pub fn add_remote_candidate(&mut self, addr: SocketAddr) -> Result<(), CoreError> {
        let cand = Candidate::host(addr, "udp")
            .map_err(|e| CoreError::Rtc(format!("invalid remote candidate: {e}")))?;
        self.rtc.add_remote_candidate(cand);
        self.drain_outputs()?;
        Ok(())
    }

    /// Bound local UDP socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Negotiation role (`Offerer` or `Answerer`).
    pub fn role(&self) -> RtcRole {
        self.role
    }

    /// True once ICE + DTLS-SRTP handshake has completed.
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// True once both `w2w-ctrl` and `w2w-media` DataChannels are open.
    pub fn channels_ready(&self) -> bool {
        self.ctrl_open && self.media_open
    }

    /// Suggested duration until the next `poll()` call is needed for timers.
    pub fn time_until_next_poll(&self) -> Duration {
        self.next_timeout
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50))
    }

    /// Convenience helper to wrap an SDP string into a [`CompactSignal`].
    pub fn build_compact_signal(
        &self,
        session_id: impl Into<String>,
        device_name: impl Into<String>,
        platform: Platform,
        sas_nonce: impl Into<String>,
        sdp: impl Into<String>,
    ) -> CompactSignal {
        CompactSignal {
            v: PROTOCOL_VERSION,
            role: match self.role {
                RtcRole::Offerer => SignalRole::Offer,
                RtcRole::Answerer => SignalRole::Answer,
            },
            session_id: session_id.into(),
            device_name: device_name.into(),
            platform,
            sas_nonce: sas_nonce.into(),
            sdp_or_offer: sdp.into(),
        }
    }

    /// Queue and send a validated [`ControlMessage`] over the encrypted `w2w-ctrl` DataChannel.
    pub fn send_control(&mut self, msg: &ControlMessage) -> Result<(), CoreError> {
        if !self.ctrl_open {
            return Err(CoreError::ChannelNotReady(CONTROL_CHANNEL_LABEL));
        }
        let payload = msg.to_json_bytes()?;
        self.ctrl_queue.push_back(payload);
        self.flush_outbound()?;
        Ok(())
    }

    /// Queue and send a [`MediaFrame`] (automatically chunked if needed) over the encrypted
    /// `w2w-media` DataChannel.
    pub fn send_media_frame(&mut self, frame: &MediaFrame) -> Result<(), CoreError> {
        if !self.media_open {
            return Err(CoreError::ChannelNotReady(MEDIA_CHANNEL_LABEL));
        }
        let encoded = frame.encode()?;
        if encoded.len() <= MAX_DC_CHUNK_PAYLOAD {
            if self.media_queue.len() >= MAX_MEDIA_QUEUE_CHUNKS {
                self.flush_outbound()?;
            }
            push_media_chunk_bounded(&mut self.media_queue, encoded);
        } else {
            for chunk in frame.to_chunks(MAX_DC_CHUNK_PAYLOAD)? {
                if self.media_queue.len() >= MAX_MEDIA_QUEUE_CHUNKS {
                    self.flush_outbound()?;
                }
                push_media_chunk_bounded(&mut self.media_queue, chunk);
            }
        }
        self.flush_outbound()?;
        Ok(())
    }

    /// Send a [`MediaFrame`] ONLY if the host's [`HostConsentGuard`] has explicit user approval.
    pub fn send_media_frame_guarded(
        &mut self,
        frame: &MediaFrame,
        guard: &HostConsentGuard,
    ) -> Result<(), CoreError> {
        guard.authorize_media_send()?;
        self.send_media_frame(frame)
    }

    /// Drive the Sans-I/O WebRTC loop once:
    /// 1. Drain all available UDP packets from the single socket into `str0m`.
    /// 2. Trigger timer tick if due.
    /// 3. Flush any pending outbound DataChannel packets.
    /// 4. Return all accumulated high-level [`RtcSessionEvent`]s.
    pub fn poll(&mut self) -> Result<Vec<RtcSessionEvent>, CoreError> {
        let mut buf = [0u8; 4096];

        // 1. Drain incoming UDP datagrams (strictly: one handle_input -> full drain_outputs)
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((n, source)) => {
                    let now = Instant::now();
                    let dest = self.resolve_receive_destination(source);
                    if let Ok(recv) = Receive::new(Protocol::Udp, source, dest, &buf[..n]) {
                        self.rtc
                            .handle_input(Input::Receive(now, recv))
                            .map_err(|e| CoreError::Rtc(format!("handle_input(Receive): {e}")))?;
                        self.drain_outputs()?;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                Err(e) => return Err(CoreError::Io(e)),
            }
        }

        // 2. Drive timers if due
        let now = Instant::now();
        if now >= self.next_timeout {
            self.rtc
                .handle_input(Input::Timeout(now))
                .map_err(|e| CoreError::Rtc(format!("handle_input(Timeout): {e}")))?;
            self.drain_outputs()?;
        }

        // 3. Flush buffered outbound DataChannel writes
        self.flush_outbound()?;

        Ok(self.events.drain(..).collect())
    }

    /// Gracefully disconnect the WebRTC session and flush final DTLS close alerts.
    pub fn disconnect(&mut self) {
        self.rtc.disconnect();
        let _ = self.drain_outputs();
        self.connected = false;
        self.ctrl_open = false;
        self.media_open = false;
    }

    fn flush_outbound(&mut self) -> Result<(), CoreError> {
        // 1. ALWAYS drain ctrl_queue completely before touching media_queue so input/auth/ping
        //    messages are never starved behind queued video chunks.
        if let Some(ctrl_cid) = self.ctrl_channel {
            while let Some(front) = self.ctrl_queue.front() {
                let wrote = match self.rtc.channel(ctrl_cid) {
                    Some(mut chan) => chan.write(false, front).map_err(|e| {
                        CoreError::Rtc(format!("control channel write failed: {e}"))
                    })?,
                    None => false,
                };
                // Every mutation of Rtc (via Channel::write) must drain poll_output!
                self.drain_outputs()?;
                if wrote {
                    self.ctrl_queue.pop_front();
                } else {
                    // SCTP send buffer temporarily full; do not let media overtake control.
                    return Ok(());
                }
            }
        }

        if !self.ctrl_queue.is_empty() {
            return Ok(());
        }

        // 2. Drain bounded media_queue only after ctrl_queue is empty.
        if let Some(media_cid) = self.media_channel {
            while let Some(front) = self.media_queue.front() {
                let wrote = match self.rtc.channel(media_cid) {
                    Some(mut chan) => chan
                        .write(true, front)
                        .map_err(|e| CoreError::Rtc(format!("media channel write failed: {e}")))?,
                    None => false,
                };
                // Every mutation of Rtc (via Channel::write) must drain poll_output!
                self.drain_outputs()?;
                if wrote {
                    self.media_queue.pop_front();
                } else {
                    // SCTP send buffer temporarily full; retry on next poll().
                    break;
                }
            }
        }
        Ok(())
    }

    fn drain_outputs(&mut self) -> Result<(), CoreError> {
        loop {
            match self
                .rtc
                .poll_output()
                .map_err(|e| CoreError::Rtc(format!("poll_output: {e}")))?
            {
                Output::Timeout(instant) => {
                    self.next_timeout = instant;
                    break;
                }
                Output::Transmit(tx) => {
                    // Best-effort UDP send (UDP may drop or return WouldBlock under congestion)
                    let _ = self.socket.send_to(&tx.contents, tx.destination);
                }
                Output::Event(event) => {
                    self.handle_event(event);
                }
            }
        }
        Ok(())
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                self.events.push_back(RtcSessionEvent::Connected);
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                if self.connected {
                    self.connected = false;
                    self.events.push_back(RtcSessionEvent::Disconnected);
                }
            }
            Event::ChannelOpen(cid, label) => {
                if label == CONTROL_CHANNEL_LABEL {
                    self.ctrl_channel = Some(cid);
                    self.ctrl_open = true;
                } else if label == MEDIA_CHANNEL_LABEL {
                    self.media_channel = Some(cid);
                    self.media_open = true;
                }
                if self.ctrl_open && self.media_open && !self.channels_ready_emitted {
                    self.channels_ready_emitted = true;
                    self.events.push_back(RtcSessionEvent::ChannelsReady);
                }
            }
            Event::ChannelClose(cid) => {
                if self.ctrl_channel == Some(cid) {
                    self.ctrl_open = false;
                }
                if self.media_channel == Some(cid) {
                    self.media_open = false;
                }
            }
            Event::ChannelData(data) => {
                if Some(data.id) == self.ctrl_channel {
                    if let Ok(Some(msg)) = ControlMessage::from_json_tolerant(&data.data) {
                        self.events.push_back(RtcSessionEvent::ControlMessage(msg));
                    }
                } else if Some(data.id) == self.media_channel {
                    if let Ok(Some(frame)) = self.reassembler.push_packet(&data.data) {
                        self.events.push_back(RtcSessionEvent::MediaFrame(frame));
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve_receive_destination(&self, source: SocketAddr) -> SocketAddr {
        if !self.local_addr.ip().is_unspecified() {
            return self.local_addr;
        }
        if source.ip().is_loopback() {
            let loopback_ip = match source.ip() {
                IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            };
            let loopback_sock = SocketAddr::new(loopback_ip, self.local_addr.port());
            if self.registered_local_addrs.contains(&loopback_sock) {
                return loopback_sock;
            }
        }
        if let Some(addr) = self
            .registered_local_addrs
            .iter()
            .find(|a| a.is_ipv4() == source.is_ipv4())
        {
            return *addr;
        }
        self.registered_local_addrs
            .first()
            .copied()
            .unwrap_or(self.local_addr)
    }
}

fn register_local_candidates(
    rtc: &mut Rtc,
    local_addr: SocketAddr,
    extra: &[SocketAddr],
) -> Result<Vec<SocketAddr>, CoreError> {
    let mut concrete_addrs: Vec<SocketAddr> = Vec::new();
    let port = local_addr.port();

    if !local_addr.ip().is_unspecified() {
        concrete_addrs.push(local_addr);
    } else {
        // Populate from extra candidates first, then auto-scanned LAN/Overlay IPs, then loopback fallback.
        for addr in extra {
            if !addr.ip().is_unspecified() && !concrete_addrs.contains(addr) {
                concrete_addrs.push(*addr);
            }
        }
        for (ip, _kind) in crate::discovery::OverlayScanner::prioritized_candidate_ips() {
            if ip.is_ipv4() == local_addr.is_ipv4() {
                let candidate_sock = SocketAddr::new(ip, port);
                if !concrete_addrs.contains(&candidate_sock) {
                    concrete_addrs.push(candidate_sock);
                }
            }
        }
        let loopback = match local_addr.ip() {
            IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        };
        if !concrete_addrs.contains(&loopback) {
            concrete_addrs.push(loopback);
        }
    }

    for addr in extra {
        if !addr.ip().is_unspecified() && !concrete_addrs.contains(addr) {
            concrete_addrs.push(*addr);
        }
    }

    let mut registered = Vec::new();
    for addr in concrete_addrs {
        if let Ok(cand) = Candidate::host(addr, "udp") {
            if rtc.add_local_candidate(cand).is_some() {
                registered.push(addr);
            }
        }
    }

    if registered.is_empty() {
        return Err(CoreError::Rtc(
            "failed to register any valid local ICE host candidate".into(),
        ));
    }
    Ok(registered)
}

fn push_media_chunk_bounded(queue: &mut VecDeque<Vec<u8>>, chunk: Vec<u8>) {
    while queue.len() >= MAX_MEDIA_QUEUE_CHUNKS {
        queue.pop_front();
    }
    queue.push_back(chunk);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn media_queue_is_bounded_and_drops_oldest_stale_chunks() {
        let mut queue = VecDeque::new();
        for seq in 0u32..(MAX_MEDIA_QUEUE_CHUNKS as u32 + 18) {
            push_media_chunk_bounded(&mut queue, seq.to_be_bytes().to_vec());
        }

        assert_eq!(queue.len(), MAX_MEDIA_QUEUE_CHUNKS);
        assert_eq!(
            queue.front().map(Vec::as_slice),
            Some(18u32.to_be_bytes().as_slice())
        );
        assert_eq!(
            queue.back().map(Vec::as_slice),
            Some(
                (MAX_MEDIA_QUEUE_CHUNKS as u32 + 17)
                    .to_be_bytes()
                    .as_slice()
            )
        );
    }

    #[test]
    fn flush_outbound_prioritizes_ctrl_queue_completely_before_media_queue() {
        let (mut offerer, offer_sdp) =
            W2wRtcSession::new_offerer("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let (mut answerer, answer_sdp) =
            W2wRtcSession::new_answerer("127.0.0.1:0".parse().unwrap(), vec![], &offer_sdp)
                .unwrap();
        offerer.accept_answer(&answer_sdp).unwrap();

        let deadline = Instant::now() + Duration::from_secs(10);
        while !(offerer.channels_ready() && answerer.channels_ready()) {
            assert!(Instant::now() < deadline, "timed out opening RTC channels");
            let _ = offerer.poll().unwrap();
            let _ = answerer.poll().unwrap();
            thread::sleep(Duration::from_millis(5));
        }

        // Queue media chunks first, then control messages.
        for i in 0..5u8 {
            push_media_chunk_bounded(&mut offerer.media_queue, vec![i; 64]);
        }
        let ping_a = ControlMessage::Ping {
            seq: 1,
            sent_ms: 10,
        }
        .to_json_bytes()
        .unwrap();
        let ping_b = ControlMessage::Ping {
            seq: 2,
            sent_ms: 20,
        }
        .to_json_bytes()
        .unwrap();
        offerer.ctrl_queue.push_back(ping_a);
        offerer.ctrl_queue.push_back(ping_b);

        // Temporarily detach ctrl_channel so ctrl_queue cannot drain yet:
        // flush_outbound MUST NOT drain media_queue while ctrl_queue is non-empty!
        let saved_ctrl = offerer.ctrl_channel.take();
        offerer.flush_outbound().unwrap();
        assert_eq!(offerer.ctrl_queue.len(), 2);
        assert_eq!(
            offerer.media_queue.len(),
            5,
            "media_queue must not drain while ctrl_queue still has pending messages"
        );

        // Restore ctrl_channel: now ctrl_queue drains completely, followed by media_queue.
        offerer.ctrl_channel = saved_ctrl;
        offerer.flush_outbound().unwrap();
        assert!(offerer.ctrl_queue.is_empty());
        assert!(offerer.media_queue.is_empty());

        // Verify both control messages arrive intact at the peer.
        let mut received_pings = Vec::new();
        let rx_deadline = Instant::now() + Duration::from_secs(5);
        while received_pings.len() < 2 {
            assert!(Instant::now() < rx_deadline, "timed out receiving pings");
            let _ = offerer.poll().unwrap();
            for ev in answerer.poll().unwrap() {
                if let RtcSessionEvent::ControlMessage(ControlMessage::Ping { seq, .. }) = ev {
                    received_pings.push(seq);
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(received_pings, vec![1, 2]);

        offerer.disconnect();
        answerer.disconnect();
    }
}

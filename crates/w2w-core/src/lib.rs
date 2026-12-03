//! `w2w-core`: Pure-Rust WebRTC P2P engine, LAN/Overlay/IPv6/STUN discovery,
//! direct & offline signaling, host consent guard, diagnostics, and Android JNI bridge.

pub mod crypto_provider;
pub mod diagnostics;
pub mod direct_aead;
pub mod direct_signal;
pub mod discovery;
pub mod error;
#[cfg(feature = "android-jni")]
pub mod ffi;
pub mod gaming_udp;
pub mod rtc;
pub mod security;

pub use diagnostics::{diagnose_connection, diagnose_single_endpoint};
pub use direct_aead::{
    compute_we_sas, compute_we_transcript, WeCipher, WeHello, WeRateLimiter, WeReassembler,
    WeRecordHeader, WeRecordType, WeRole, WeSessionKeys, WE_FAIL_COOLDOWN, WE_GCM_TAG_LEN,
    WE_HANDSHAKE_TIMEOUT, WE_HELLO_FLAG_SENDER_IS_HOST, WE_HELLO_LEN, WE_MAGIC,
    WE_MAX_CONSECUTIVE_FAILS, WE_MAX_REASSEMBLED_AUDIO, WE_MAX_REASSEMBLED_CONTROL,
    WE_MAX_REASSEMBLED_FRAME, WE_MAX_RECORD_PLAINTEXT, WE_MAX_UNAUTH_CONCURRENT,
    WE_RECORD_HEADER_LEN, WE_REC_FLAG_MORE_FRAGMENTS, WE_VERSION,
};
pub use direct_signal::{DirectSignalClient, DirectSignalHost, OfflineSignalExchange};
pub use discovery::{
    build_binding_request, build_binding_response, classify_interface_ip, classify_nat,
    compute_directed_broadcast_v4, is_cgnat_overlay_v4, is_lan_broadcast_candidate,
    is_overlay_interface_name, is_tailscale_ipv6, parse_binding_response, start_lan_discovery,
    start_lan_discovery_with_pause, AddressKind, DiscoveredPeer, LanDiscoverer, LocalInterfaceInfo,
    OverlayScanner, StunClient, StunProbeReport, DEFAULT_PEER_TTL, DEFAULT_STUN_SERVER_A,
    DEFAULT_STUN_SERVER_B,
};
pub use error::CoreError;
pub use gaming_udp::{
    cauchy_coeff, compute_group_count, compute_k_group, compute_p_group, decode_pubkey_sec1_b64,
    derive_gaming_keys, handle_probe_ping, probe_udp_peer, CauchyRsDecoder, CauchyRsEncoder,
    CcDecision, CompletedFrameMeta, DelayGradientCC, FecStripeBuilder, GamingCipher, GamingKeypair,
    GamingSessionKeys, GamingUdpSocket, HighResPacer, ReassemblyAction, RetransmitFrameMeta,
    UdpMediaReassembler, UdpRetransmitRing, DEFAULT_RETRANSMIT_SLOT_CAPACITY,
    DEFAULT_SLOT_CAPACITY, GAMING_UDP_SOCKET_BUF_BYTES, MAX_PARITY_SHARDS, MAX_SHARDS_PER_FRAME,
    NACK_RTT_THRESHOLD_US, REASSEMBLER_SLOTS, RETRANSMIT_RING_SLOTS, RS_MAX_GROUPS, RS_MAX_K,
    RS_MAX_P, UDP_ANTI_REPLAY_WINDOW,
};
pub use rtc::{
    RtcRole, RtcSessionEvent, W2wRtcSession, CONTROL_CHANNEL_LABEL, MAX_DC_CHUNK_PAYLOAD,
    MAX_MEDIA_QUEUE_CHUNKS, MEDIA_CHANNEL_LABEL,
};
pub use security::{ConsentState, HostConsentGuard, PendingConsentRequest};

/// Re-export shared wire protocol types for downstream desktop/CLI consumers.
pub use w2w_proto as proto;

/// Crate version string.
pub const CORE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
    use std::thread;
    use std::time::{Duration, Instant};
    use w2w_proto::{
        compute_sas_code, AndroidNavButton, CompactSignal, ControlMessage, DiagnosticSeverity,
        LanBeacon, MediaFrame, NatType, NetworkProfile, Platform, PointerAction, SignalRole,
        VideoCodec, LOCAL_CAPABILITIES, PROTOCOL_VERSION,
    };

    #[test]
    fn host_consent_guard_enforces_non_bypassable_approval() {
        let mut guard = HostConsentGuard::new();
        assert!(!guard.can_send_media());
        assert!(!guard.can_inject_input());
        assert!(guard.authorize_media_send().is_err());

        let click = ControlMessage::PointerEvent {
            action: PointerAction::Down,
            x_norm: 0.5,
            y_norm: 0.5,
            button: 0,
            delta_y: 0.0,
        };
        assert!(guard.authorize_input_event(&click).is_err());

        // Cannot confirm without listening & receiving a request
        assert!(guard.confirm_by_local_user("s1", "1234").is_err());

        guard.arm_listening().unwrap();
        let req = guard
            .submit_remote_request("s1", "Helper-PC", Platform::Linux, "4829")
            .unwrap();
        assert_eq!(req.sas_code, "4829");
        // Still blocked until local user clicks Allow!
        assert!(!guard.can_send_media());
        assert!(guard.authorize_input_event(&click).is_err());

        // Wrong SAS code must fail
        assert!(guard.confirm_by_local_user("s1", "9999").is_err());
        assert!(!guard.can_send_media());

        // Exact SAS code unlocks media + input
        let decision = guard.confirm_by_local_user("s1", "4829").unwrap();
        assert_eq!(
            decision,
            ControlMessage::AuthDecision {
                accepted: true,
                reason: None,
                caps: LOCAL_CAPABILITIES,
            }
        );
        assert!(guard.can_send_media());
        assert!(guard.authorize_media_send().is_ok());
        assert!(guard.authorize_input_event(&click).is_ok());

        // Disconnect immediately revokes both media & input
        guard.disconnect("user clicked stop");
        assert!(!guard.can_send_media());
        assert!(guard.authorize_input_event(&click).is_err());
    }

    #[test]
    fn host_consent_guard_lock_free_authorized_flag_tracks_all_transitions() {
        use std::sync::atomic::Ordering;

        let mut guard = HostConsentGuard::new();
        let fast_flag = guard.authorized_flag();
        assert!(!guard.is_authorized_fast());
        assert!(!fast_flag.load(Ordering::Acquire));

        guard.arm_listening().unwrap();
        assert!(!fast_flag.load(Ordering::Acquire));

        guard
            .submit_remote_request("s-fast", "Gamer", Platform::Windows, "1357")
            .unwrap();
        assert!(!fast_flag.load(Ordering::Acquire));

        guard.confirm_by_local_user("s-fast", "1357").unwrap();
        assert!(guard.is_authorized_fast());
        assert!(fast_flag.load(Ordering::Acquire));

        guard.disconnect("session ended");
        assert!(!guard.is_authorized_fast());
        assert!(!fast_flag.load(Ordering::Acquire));

        // Rejection path also stays false
        guard.arm_listening().unwrap();
        guard
            .submit_remote_request("s-fast-2", "Gamer", Platform::Android, "2468")
            .unwrap();
        let _ = guard.reject_by_local_user("declined");
        assert!(!guard.is_authorized_fast());
        assert!(!fast_flag.load(Ordering::Acquire));
    }

    #[test]
    fn lan_discoverer_pause_suspends_beacons_and_polling() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let paused = Arc::new(AtomicBool::new(true));
        let mut receiver = LanDiscoverer::bind_port(0, "dev-recv-pause")
            .unwrap()
            .with_pause_flag(Arc::clone(&paused));
        let sender = LanDiscoverer::bind_port(0, "dev-send-pause").unwrap();
        let target: SocketAddr = format!("127.0.0.1:{}", receiver.local_port())
            .parse()
            .unwrap();

        let beacon = LanBeacon::new(
            "dev-send-pause",
            "GamingHost",
            Platform::Windows,
            49111,
            true,
            vec![],
        );
        sender.send_beacon_to(&beacon, target).unwrap();
        thread::sleep(Duration::from_millis(20));

        // While paused, poll_incoming does zero socket work and returns 0
        assert!(receiver.is_paused());
        assert_eq!(receiver.poll_incoming().unwrap(), 0);
        assert!(receiver.peers().is_empty());

        // Resume -> pending beacon is drained immediately
        paused.store(false, Ordering::Relaxed);
        assert_eq!(receiver.poll_incoming().unwrap(), 1);
        assert_eq!(receiver.peers().len(), 1);

        // Background worker start_lan_discovery_with_pause stops cleanly
        let stop = Arc::new(AtomicBool::new(false));
        let bg_paused = Arc::new(AtomicBool::new(true));
        let worker = start_lan_discovery_with_pause(
            receiver,
            || None,
            |_peers| {},
            Arc::clone(&stop),
            Arc::clone(&bg_paused),
        );
        thread::sleep(Duration::from_millis(30));
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
    }

    #[test]
    fn overlay_classifier_detects_tailscale_zerotier_easytier_and_ipv6() {
        assert_eq!(
            classify_interface_ip("tailscale0", IpAddr::V4(Ipv4Addr::new(100, 101, 5, 2))),
            AddressKind::Overlay
        );
        assert_eq!(
            classify_interface_ip(
                "utun4",
                IpAddr::V6("fd7a:115c:a1e0::1234".parse::<Ipv6Addr>().unwrap())
            ),
            AddressKind::Overlay
        );
        assert_eq!(
            classify_interface_ip("zt0", IpAddr::V4(Ipv4Addr::new(10, 147, 17, 5))),
            AddressKind::Overlay
        );
        assert_eq!(
            classify_interface_ip("et0", IpAddr::V4(Ipv4Addr::new(10, 126, 126, 1))),
            AddressKind::Overlay
        );
        assert_eq!(
            classify_interface_ip("eth0", IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))),
            AddressKind::LanPrivate
        );
        assert_eq!(
            classify_interface_ip("Ethernet", IpAddr::V4(Ipv4Addr::new(192, 168, 1, 21))),
            AddressKind::LanPrivate
        );
        assert_eq!(
            classify_interface_ip(
                "eth0",
                IpAddr::V6("2409:8a00:1234::1".parse::<Ipv6Addr>().unwrap())
            ),
            AddressKind::GlobalIpv6
        );
    }

    #[test]
    fn stun_rfc5389_ipv4_and_ipv6_xor_mapped_roundtrip() {
        let tx_id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let req = build_binding_request(tx_id);
        assert_eq!(req.len(), 20);
        assert_eq!(&req[0..2], &[0x00, 0x01]);
        assert_eq!(&req[4..8], &0x2112_A442u32.to_be_bytes());

        let v4_addr: SocketAddr = "203.0.113.45:54321".parse().unwrap();
        let resp_v4 = build_binding_response(tx_id, v4_addr);
        assert_eq!(parse_binding_response(&resp_v4, tx_id).unwrap(), v4_addr);

        let v6_addr: SocketAddr = "[2001:db8:abcd::42]:49152".parse().unwrap();
        let resp_v6 = build_binding_response(tx_id, v6_addr);
        assert_eq!(parse_binding_response(&resp_v6, tx_id).unwrap(), v6_addr);

        // Wrong transaction ID must be rejected
        let bad_tx = [9u8; 12];
        assert!(parse_binding_response(&resp_v4, bad_tx).is_err());
    }

    #[test]
    fn stun_dual_server_local_mock_detects_symmetric_vs_cone() {
        // Spawn two lightweight loopback mock STUN servers
        let s1 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let s2 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let a1 = s1.local_addr().unwrap();
        let a2 = s2.local_addr().unwrap();

        let h1 = thread::spawn(move || {
            let mut buf = [0u8; 256];
            let (n, peer) = s1.recv_from(&mut buf).unwrap();
            assert!(n >= 20);
            let mut tx_id = [0u8; 12];
            tx_id.copy_from_slice(&buf[8..20]);
            let resp = build_binding_response(tx_id, "198.51.100.10:40001".parse().unwrap());
            s1.send_to(&resp, peer).unwrap();
        });
        let h2 = thread::spawn(move || {
            let mut buf = [0u8; 256];
            let (n, peer) = s2.recv_from(&mut buf).unwrap();
            assert!(n >= 20);
            let mut tx_id = [0u8; 12];
            tx_id.copy_from_slice(&buf[8..20]);
            // Different mapped port => Symmetric NAT
            let resp = build_binding_response(tx_id, "198.51.100.10:40002".parse().unwrap());
            s2.send_to(&resp, peer).unwrap();
        });

        let report = StunClient::probe_dual_servers(a1, a2, Duration::from_secs(2));
        h1.join().unwrap();
        h2.join().unwrap();

        assert_eq!(report.nat_type, NatType::Symmetric);
        assert_eq!(
            report.mapped_a,
            Some("198.51.100.10:40001".parse().unwrap())
        );
        assert_eq!(
            report.mapped_b,
            Some("198.51.100.10:40002".parse().unwrap())
        );
    }

    #[test]
    fn lan_discoverer_receives_peer_and_expires_on_ttl() {
        let mut receiver = LanDiscoverer::bind_port(0, "dev-receiver").unwrap();
        let sender = LanDiscoverer::bind_port(0, "dev-sender").unwrap();
        let target: SocketAddr = format!("127.0.0.1:{}", receiver.local_port())
            .parse()
            .unwrap();

        let beacon = LanBeacon::new(
            "dev-sender",
            "Host-Win11",
            Platform::Windows,
            49000,
            true,
            vec!["100.64.1.9".into()],
        );
        sender.send_beacon_to(&beacon, target).unwrap();

        thread::sleep(Duration::from_millis(20));
        let received = receiver.poll_incoming().unwrap();
        assert_eq!(received, 1);
        let peers = receiver.peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].beacon.device_name, "Host-Win11");
        assert!(peers[0].beacon.host_ready);

        thread::sleep(Duration::from_millis(40));
        let pruned = receiver.prune_expired(Duration::from_millis(10));
        assert_eq!(pruned, 1);
        assert!(receiver.peers().is_empty());
    }

    #[test]
    fn diagnostics_flags_android_cellular_without_overlay() {
        let local = NetworkProfile {
            platform: Platform::Windows,
            has_lan_ipv4: true,
            has_global_ipv6: false,
            overlay_ips: vec![],
            nat_type: NatType::FullCone,
            is_cellular: false,
            public_endpoints: vec![],
        };
        let remote_android = NetworkProfile {
            platform: Platform::Android,
            has_lan_ipv4: false,
            has_global_ipv6: false,
            overlay_ips: vec![],
            nat_type: NatType::Symmetric,
            is_cellular: true,
            public_endpoints: vec![],
        };

        let diag = diagnose_connection(&local, &remote_android, None);
        assert_eq!(diag.severity, DiagnosticSeverity::Warning);
        assert!(
            diag.suggested_action.contains("Wi-Fi") || diag.suggested_action.contains("Tailscale")
        );

        let remote_ios = NetworkProfile {
            platform: Platform::Ios,
            ..remote_android
        };
        let ios_diag = diagnose_connection(&local, &remote_ios, None);
        assert_eq!(ios_diag.severity, DiagnosticSeverity::Warning);
        assert!(
            ios_diag.suggested_action.contains("Wi-Fi")
                || ios_diag.suggested_action.contains("Tailscale")
        );
    }

    #[test]
    fn end_to_end_str0m_webrtc_loopback_direct_signal_control_and_media_frame() {
        // 1. Bind on-demand LAN/Overlay TCP signal host
        let signal_host = DirectSignalHost::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let signal_addr = signal_host.local_addr();

        // 2. Controller creates WebRTC Offerer over a real local UDP socket
        let (mut controller, offer_sdp) =
            W2wRtcSession::new_offerer("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let ctrl_nonce = "ctrl-nonce-8821";
        let offer_sig = controller.build_compact_signal(
            "sess-e2e-001",
            "Controller-Mac",
            Platform::MacOS,
            ctrl_nonce,
            offer_sdp,
        );

        // Also test offline code encode/decode roundtrip on real str0m SDP!
        let offline_offer_code = OfflineSignalExchange::encode_offer(
            &offer_sig.session_id,
            &offer_sig.device_name,
            offer_sig.platform,
            &offer_sig.sas_nonce,
            &offer_sig.sdp_or_offer,
        )
        .unwrap();
        let decoded_offer = OfflineSignalExchange::decode_offer(&offline_offer_code).unwrap();
        assert_eq!(decoded_offer.sdp_or_offer, offer_sig.sdp_or_offer);

        // 3. Host accepts Offer over TCP direct_signal and constructs Answerer over its own UDP socket
        let host_thread = thread::spawn(move || {
            let mut host_session_out = None;
            let host_nonce = "host-nonce-5519";
            let incoming_offer = signal_host
                .accept_offer_and_reply(Duration::from_secs(5), |offer| {
                    let (host_session, answer_sdp) = W2wRtcSession::new_answerer(
                        "127.0.0.1:0".parse().unwrap(),
                        vec![],
                        &offer.sdp_or_offer,
                    )?;
                    let answer_sig = host_session.build_compact_signal(
                        &offer.session_id,
                        "Host-Win",
                        Platform::Windows,
                        host_nonce,
                        answer_sdp,
                    );
                    host_session_out = Some(host_session);
                    Ok(answer_sig)
                })
                .unwrap();
            (
                host_session_out.unwrap(),
                incoming_offer,
                host_nonce.to_string(),
            )
        });

        let answer_sig =
            DirectSignalClient::exchange(signal_addr, &offer_sig, Duration::from_secs(5)).unwrap();
        controller.accept_answer(&answer_sig.sdp_or_offer).unwrap();

        let (mut host, _offer_seen, host_nonce) = host_thread.join().unwrap();

        // Both sides compute identical 4-digit SAS code
        let sas_ctrl = compute_sas_code(ctrl_nonce, &answer_sig.sas_nonce);
        let sas_host = compute_sas_code(&host_nonce, ctrl_nonce);
        assert_eq!(sas_ctrl, sas_host);
        assert_eq!(sas_ctrl.len(), 4);

        // 4. Drive both real UDP str0m endpoints until ICE + DTLS-SRTP + DataChannels open
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(controller.channels_ready() && host.channels_ready()) {
            assert!(
                Instant::now() < deadline,
                "timed out establishing str0m WebRTC DTLS + DataChannels (ctrl={}, host={})",
                controller.channels_ready(),
                host.channels_ready()
            );
            let _ = controller.poll().unwrap();
            let _ = host.poll().unwrap();
            thread::sleep(Duration::from_millis(5));
        }

        // 5. Controller sends AuthRequest -> Host approves via HostConsentGuard -> sends AuthDecision
        let mut host_guard = HostConsentGuard::new();
        host_guard.arm_listening().unwrap();

        controller
            .send_control(&ControlMessage::AuthRequest {
                controller_name: "Controller-Mac".into(),
                controller_platform: Platform::MacOS,
                sas_code: sas_ctrl.clone(),
                caps: LOCAL_CAPABILITIES,
            })
            .unwrap();

        let mut host_got_auth = false;
        let mut ctrl_got_decision = false;
        let mut ctrl_got_frame: Option<MediaFrame> = None;
        let mut host_got_nav = false;

        // Multi-chunk (~40 KiB) H.264 keyframe to verify encrypted chunked MediaFrame transport!
        let large_payload: Vec<u8> = (0..40_000).map(|i| ((i * 31) % 251) as u8).collect();
        let expected_frame = MediaFrame::new(
            VideoCodec::H264,
            true,
            1920,
            1080,
            7,
            123_456_789,
            large_payload,
        )
        .unwrap();

        // Before host user approves, guarded media send MUST be blocked!
        assert!(host
            .send_media_frame_guarded(&expected_frame, &host_guard)
            .is_err());

        let exchange_deadline = Instant::now() + Duration::from_secs(10);
        while !(ctrl_got_decision && ctrl_got_frame.is_some() && host_got_nav) {
            assert!(
                Instant::now() < exchange_deadline,
                "timed out exchanging encrypted ControlMessage & MediaFrame"
            );

            for ev in host.poll().unwrap() {
                if let RtcSessionEvent::ControlMessage(msg) = ev {
                    match msg {
                        ControlMessage::AuthRequest {
                            controller_name,
                            controller_platform,
                            sas_code,
                            caps,
                        } => {
                            assert_eq!(caps, LOCAL_CAPABILITIES);
                            host_got_auth = true;
                            host_guard
                                .submit_remote_request(
                                    "sess-e2e-001",
                                    controller_name,
                                    controller_platform,
                                    &sas_code,
                                )
                                .unwrap();
                            let decision = host_guard
                                .confirm_by_local_user("sess-e2e-001", &sas_code)
                                .unwrap();
                            host.send_control(&decision).unwrap();
                            host.send_media_frame_guarded(&expected_frame, &host_guard)
                                .unwrap();
                        }
                        ControlMessage::AndroidNavAction { action } => {
                            host_guard
                                .authorize_input_event(&ControlMessage::AndroidNavAction { action })
                                .unwrap();
                            assert_eq!(action, AndroidNavButton::Home);
                            host_got_nav = true;
                        }
                        _ => {}
                    }
                }
            }

            for ev in controller.poll().unwrap() {
                match ev {
                    RtcSessionEvent::ControlMessage(ControlMessage::AuthDecision {
                        accepted,
                        ..
                    }) => {
                        assert!(accepted);
                        ctrl_got_decision = true;
                        controller
                            .send_control(&ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Home,
                            })
                            .unwrap();
                    }
                    RtcSessionEvent::MediaFrame(frame) => {
                        ctrl_got_frame = Some(frame);
                    }
                    _ => {}
                }
            }

            thread::sleep(Duration::from_millis(5));
        }

        assert!(host_got_auth);
        assert!(ctrl_got_decision);
        assert!(host_got_nav);
        assert_eq!(ctrl_got_frame.unwrap(), expected_frame);

        controller.disconnect();
        host.disconnect();
    }

    #[test]
    fn direct_signal_client_distinguishes_connect_error_from_post_connect_timeout() {
        use std::net::TcpListener;

        let offer = CompactSignal {
            v: PROTOCOL_VERSION,
            role: SignalRole::Offer,
            session_id: "sess-classify".into(),
            device_name: "Ctrl".into(),
            platform: Platform::Windows,
            sas_nonce: "nonce-1".into(),
            sdp_or_offer: "v=0\r\n".into(),
        };

        // 1. Bind & immediately drop a listener to guarantee a closed port -> TCP connect error
        let closed_addr = {
            let tmp = TcpListener::bind("127.0.0.1:0").unwrap();
            tmp.local_addr().unwrap()
        };
        let connect_err =
            DirectSignalClient::exchange(closed_addr, &offer, Duration::from_millis(300))
                .unwrap_err();
        assert!(matches!(connect_err, CoreError::Io(_)));
        assert!(!connect_err.is_post_connect_signal_error());

        // 2. Listener accepts TCP but never sends an Answer (mimics DirectStream host) -> SignalRead
        let silent_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let silent_addr = silent_listener.local_addr().unwrap();
        let silent_thread = thread::spawn(move || {
            let (_stream, _) = silent_listener.accept().unwrap();
            thread::sleep(Duration::from_millis(500));
        });

        let post_err =
            DirectSignalClient::exchange(silent_addr, &offer, Duration::from_millis(150))
                .unwrap_err();
        silent_thread.join().unwrap();
        assert!(matches!(post_err, CoreError::SignalRead(_)));
        assert!(post_err.is_post_connect_signal_error());
    }
}

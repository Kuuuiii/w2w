//! Direct TCP framed stream (`"WE"` 1-RTT 32 KiB AES-128-GCM encrypted by default, with explicit
//! opt-in legacy `"W2"` / `"WA"` / `"WK"` cleartext fallback) and dual-protocol host listener.

pub mod framing;
pub mod listener;

pub use framing::{
    connect_direct_stream, connect_direct_stream_legacy, connect_direct_stream_with_options,
    split_direct_stream, split_encrypted_direct_stream, ConnectedDirectStream, DirectStreamReader,
    DirectStreamWriter,
};
pub use listener::{AcceptedHostPeer, DualProtocolHostListener};

use thiserror::Error;
use w2w_core::CoreError;
use w2w_proto::{AudioFrame, ControlMessage, MediaFrame};

/// Two-byte magic prefix for legacy JSON control frames on Android `P2pTransport.kt` TCP streams.
pub const CONTROL_STREAM_MAGIC: [u8; 2] = *b"WK";

/// Maximum accepted JSON control frame length (256 KiB, matching Android `W2wProtocol.kt`).
pub const MAX_CONTROL_FRAME_BYTES: usize = 256 * 1024;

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

/// Incoming packet read from a direct TCP stream.
#[derive(Debug)]
pub enum DirectPacket {
    Control(ControlMessage),
    Media(MediaFrame),
    Audio(AudioFrame),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;
    use w2w_core::{DirectSignalClient, W2wRtcSession};
    use w2w_proto::{
        AudioCodec, Platform, VideoCodec, DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_FRAME_SAMPLES,
        DEFAULT_AUDIO_FRAME_SAMPLES_5MS, DEFAULT_AUDIO_SAMPLE_RATE, LOCAL_CAPABILITIES,
    };

    #[test]
    fn dual_protocol_listener_encrypted_we_loopback_with_200kib_chunked_video_audio_and_sas() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        assert!(!host.allow_legacy_plaintext());
        let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), host.local_addr().port());

        // 200 KiB Media frame -> 7 encrypted 32 KiB WE chunks!
        let big_payload: Vec<u8> = (0..204_800).map(|i| ((i * 31 + 13) % 251) as u8).collect();
        let big_payload_expected = big_payload.clone();

        let expected_audio = AudioFrame::new(
            AudioCodec::Adpcm,
            DEFAULT_AUDIO_CHANNELS,
            DEFAULT_AUDIO_SAMPLE_RATE,
            DEFAULT_AUDIO_FRAME_SAMPLES_5MS,
            42,
            123_456,
            vec![0xAA; 247],
        )
        .unwrap();
        let expected_audio_clone = expected_audio.clone();

        let client_handle = thread::spawn(move || {
            let mut conn =
                connect_direct_stream(addr, Duration::from_secs(3), Some(Duration::from_secs(3)))
                    .unwrap();
            assert!(conn.is_encrypted);
            assert!(conn.writer.is_encrypted());
            assert!(conn.reader.is_encrypted());
            let ctrl_sas = conn.we_sas_code.clone().expect("WE SAS must be present");
            assert_eq!(ctrl_sas.len(), 4);
            assert_eq!(conn.we_peer_caps, Some(LOCAL_CAPABILITIES));

            conn.writer
                .send_control(&ControlMessage::AuthRequest {
                    controller_name: "Pixel-v14".into(),
                    controller_platform: Platform::Android,
                    sas_code: ctrl_sas.clone(),
                    caps: LOCAL_CAPABILITIES,
                })
                .unwrap();

            let pkt = conn
                .reader
                .read_packet()
                .unwrap()
                .expect("expected AuthDecision");
            match pkt {
                DirectPacket::Control(ControlMessage::AuthDecision { accepted, .. }) => {
                    assert!(accepted);
                }
                other => panic!("unexpected packet: {other:?}"),
            }

            // Collect 1 large 200 KiB video frame + 1 Audio frame + 1 Control Ping (may interleave!)
            let mut got_media = false;
            let mut got_audio = false;
            let mut got_ping = false;
            while !(got_media && got_audio && got_ping) {
                match conn.reader.read_packet().unwrap().expect("expected packet") {
                    DirectPacket::Media(frame) => {
                        assert_eq!(frame.header.codec, VideoCodec::Hevc);
                        assert_eq!(frame.payload, big_payload_expected);
                        got_media = true;
                    }
                    DirectPacket::Audio(audio) => {
                        assert_eq!(audio, expected_audio_clone);
                        got_audio = true;
                    }
                    DirectPacket::Control(ControlMessage::Ping { seq: 77, .. }) => {
                        got_ping = true;
                    }
                    other => panic!("unexpected packet: {other:?}"),
                }
            }
            ctrl_sas
        });

        let accepted = loop {
            if let Some(peer) = host
                .try_accept(|_| unreachable!("should take encrypted DirectStream branch"))
                .unwrap()
            {
                break peer;
            }
            thread::sleep(Duration::from_millis(5));
        };

        let host_sas = match accepted {
            AcceptedHostPeer::DirectStream {
                writer,
                mut reader,
                is_encrypted,
                we_sas_code,
                we_peer_caps,
                ..
            } => {
                assert!(is_encrypted);
                let hsas = we_sas_code.expect("Host WE SAS expected");
                assert_eq!(we_peer_caps, Some(LOCAL_CAPABILITIES));

                let first = reader.read_packet().unwrap().expect("AuthRequest expected");
                match first {
                    DirectPacket::Control(ControlMessage::AuthRequest {
                        controller_name,
                        controller_platform,
                        sas_code,
                        caps,
                    }) => {
                        assert_eq!(controller_name, "Pixel-v14");
                        assert_eq!(controller_platform, Platform::Android);
                        assert_eq!(sas_code, hsas);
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

                // Concurrently send 200 KiB Media frame while interleaving Audio + Control Ping!
                let frame =
                    MediaFrame::new(VideoCodec::Hevc, true, 1920, 1080, 1, 1234, big_payload)
                        .unwrap();
                let w_ctrl = writer.clone();
                let audio_copy = expected_audio.clone();
                let side_sender = thread::spawn(move || {
                    w_ctrl.send_audio_frame(&audio_copy).unwrap();
                    w_ctrl
                        .send_control(&ControlMessage::Ping {
                            seq: 77,
                            sent_ms: 9999,
                        })
                        .unwrap();
                });
                writer.send_media_frame(&frame).unwrap();
                side_sender.join().unwrap();
                hsas
            }
            AcceptedHostPeer::WebRtc { .. } => panic!("expected DirectStream"),
        };

        let ctrl_sas = client_handle.join().unwrap();
        assert_eq!(host_sas, ctrl_sas, "Transcript-bound WE SAS must match");
    }

    #[test]
    fn fail_closed_rejects_legacy_plaintext_by_default_and_allows_when_opted_in() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), host.local_addr().port());

        // 1. Default Fail-Closed: legacy plaintext "WK" client MUST be rejected!
        let legacy_client = thread::spawn(move || {
            let (writer, mut reader) = connect_direct_stream_legacy(
                addr,
                Duration::from_secs(2),
                Some(Duration::from_secs(2)),
            )
            .unwrap();
            let _ = writer.send_control(&ControlMessage::Ping { seq: 1, sent_ms: 1 });
            // Host closes socket immediately -> read returns Err
            assert!(reader.read_packet().is_err());
        });

        let rej = loop {
            match host.try_accept(|_| unreachable!()) {
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                res => break res,
            }
        };
        assert!(
            rej.is_err(),
            "Fail-Closed host must reject unencrypted legacy WK connection"
        );
        legacy_client.join().unwrap();

        // 2. Explicit user opt-in: legacy plaintext succeeds and marks is_encrypted = false
        host.set_allow_legacy_plaintext(true);
        assert!(host.allow_legacy_plaintext());

        let legacy_ok_client = thread::spawn(move || {
            let (writer, mut reader) = connect_direct_stream_legacy(
                addr,
                Duration::from_secs(2),
                Some(Duration::from_secs(2)),
            )
            .unwrap();
            writer
                .send_control(&ControlMessage::Ping {
                    seq: 2,
                    sent_ms: 42,
                })
                .unwrap();
            let pong = reader.read_packet().unwrap().expect("expected Pong");
            assert!(matches!(
                pong,
                DirectPacket::Control(ControlMessage::Pong { seq: 2, .. })
            ));
        });

        let accepted = loop {
            if let Some(peer) = host.try_accept(|_| unreachable!()).unwrap() {
                break peer;
            }
            thread::sleep(Duration::from_millis(5));
        };
        match accepted {
            AcceptedHostPeer::DirectStream {
                writer,
                mut reader,
                is_encrypted,
                we_sas_code,
                ..
            } => {
                assert!(!is_encrypted);
                assert!(we_sas_code.is_none());
                let ping = reader.read_packet().unwrap().expect("Ping expected");
                assert!(matches!(
                    ping,
                    DirectPacket::Control(ControlMessage::Ping { seq: 2, .. })
                ));
                writer
                    .send_control(&ControlMessage::Pong {
                        seq: 2,
                        echoed_ms: 42,
                    })
                    .unwrap();
            }
            AcceptedHostPeer::WebRtc { .. } => panic!("expected legacy DirectStream"),
        }
        legacy_ok_client.join().unwrap();
    }

    #[test]
    fn rate_limiter_triggers_30s_cooldown_after_3_bad_we_handshakes() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), host.local_addr().port());

        // Send 3 bogus WE Hellos (invalid version=99) -> triggers 30s cooldown!
        for _ in 0..3 {
            let t = thread::spawn(move || {
                let mut s = TcpStream::connect(addr).unwrap();
                let mut bogus = [0u8; 89];
                bogus[0] = b'W';
                bogus[1] = b'E';
                bogus[2] = 99; // invalid version
                let _ = s.write_all(&bogus);
                let _ = s.flush();
            });
            let res = loop {
                match host.try_accept(|_| unreachable!()) {
                    Ok(None) => thread::sleep(Duration::from_millis(5)),
                    r => break r,
                }
            };
            assert!(res.is_err());
            t.join().unwrap();
        }

        // 4th attempt from the same IP (even a valid client) MUST be rate-limited immediately!
        let blocked_client = thread::spawn(move || {
            let _ =
                connect_direct_stream(addr, Duration::from_secs(2), Some(Duration::from_secs(1)));
        });
        let blocked_res = loop {
            match host.try_accept(|_| unreachable!()) {
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                r => break r,
            }
        };
        let err_msg = blocked_res
            .err()
            .expect("4th attempt must be rate-limited")
            .to_string();
        assert!(
            err_msg.contains("cooldown") || err_msg.contains("rate-limited"),
            "unexpected rate-limiter error: {err_msg}"
        );
        blocked_client.join().unwrap();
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

        let v4_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let v4_client = thread::spawn(move || {
            let mut conn = connect_direct_stream(
                v4_addr,
                Duration::from_secs(3),
                Some(Duration::from_secs(3)),
            )
            .unwrap();
            assert!(conn.is_encrypted);
            conn.writer
                .send_control(&ControlMessage::AuthRequest {
                    controller_name: "IPv4-Peer".into(),
                    controller_platform: Platform::Windows,
                    sas_code: conn.we_sas_code.unwrap_or_else(|| "1234".into()),
                    caps: LOCAL_CAPABILITIES,
                })
                .unwrap();
            let pkt = conn
                .reader
                .read_packet()
                .unwrap()
                .expect("expected decision");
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
                is_encrypted,
                ..
            } => {
                assert!(is_encrypted);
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

        if host.is_ipv6_enabled() {
            let v6_addr: SocketAddr = format!("[::1]:{port}").parse().unwrap();
            let v6_client = thread::spawn(move || {
                let mut conn = connect_direct_stream(
                    v6_addr,
                    Duration::from_secs(3),
                    Some(Duration::from_secs(3)),
                )
                .unwrap();
                assert!(conn.is_encrypted);
                conn.writer
                    .send_control(&ControlMessage::AuthRequest {
                        controller_name: "IPv6-Peer".into(),
                        controller_platform: Platform::Linux,
                        sas_code: conn.we_sas_code.unwrap_or_else(|| "5678".into()),
                        caps: LOCAL_CAPABILITIES,
                    })
                    .unwrap();
                let pkt = conn
                    .reader
                    .read_packet()
                    .unwrap()
                    .expect("expected decision");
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
                    is_encrypted,
                    ..
                } => {
                    assert!(is_encrypted);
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

            sock.write_all(b"W").unwrap();
            sock.flush().unwrap();
            thread::sleep(Duration::from_millis(120));

            let future_json = br#"{"type":"future_v9_telemetry","val":42}"#;
            sock.write_all(b"K").unwrap();
            sock.write_all(&(future_json.len() as u32).to_be_bytes())
                .unwrap();
            sock.write_all(future_json).unwrap();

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

        let (_writer, mut reader) = connect_direct_stream_legacy(
            addr,
            Duration::from_secs(2),
            Some(Duration::from_millis(40)),
        )
        .unwrap();

        assert!(reader.read_packet().unwrap().is_none());

        let first_pkt = loop {
            if let Some(pkt) = reader.read_packet().unwrap() {
                break pkt;
            }
        };
        assert!(matches!(
            first_pkt,
            DirectPacket::Control(ControlMessage::Ping {
                seq: 7,
                sent_ms: 12345
            })
        ));

        reader.set_read_timeout(None).unwrap();
        let second_pkt = reader
            .read_packet()
            .unwrap()
            .expect("blocking read should yield Pong");
        assert!(matches!(
            second_pkt,
            DirectPacket::Control(ControlMessage::Pong {
                seq: 7,
                echoed_ms: 12345
            })
        ));

        server.join().unwrap();
    }

    #[test]
    fn controller_opt_in_legacy_plaintext_falls_back_against_legacy_host() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_audio = AudioFrame::new(
            AudioCodec::Adpcm,
            DEFAULT_AUDIO_CHANNELS,
            DEFAULT_AUDIO_SAMPLE_RATE,
            DEFAULT_AUDIO_FRAME_SAMPLES,
            1,
            100,
            vec![0x55; 487],
        )
        .unwrap();
        let expected_audio_clone = Arc::new(expected_audio.clone());

        let server = thread::spawn(move || {
            // Connection 1: controller probes WE -> legacy server drops it!
            let (sock1, _) = listener.accept().unwrap();
            drop(sock1);
            // Connection 2: controller reconnects legacy plaintext -> send audio frame!
            let (sock2, _) = listener.accept().unwrap();
            let (w, _r) = split_direct_stream(sock2, None, None).unwrap();
            w.send_audio_frame(&expected_audio_clone).unwrap();
        });

        // With allow_legacy_plaintext = true, controller reconnects cleanly and marks is_encrypted = false
        let mut conn = connect_direct_stream_with_options(
            addr,
            LOCAL_CAPABILITIES,
            true,
            Duration::from_secs(2),
            Some(Duration::from_secs(2)),
        )
        .unwrap();
        assert!(!conn.is_encrypted);
        assert!(conn.we_sas_code.is_none());
        let pkt = conn.reader.read_packet().unwrap().expect("expected audio");
        match pkt {
            DirectPacket::Audio(a) => assert_eq!(a, expected_audio),
            other => panic!("unexpected packet: {other:?}"),
        }
        server.join().unwrap();
    }
}

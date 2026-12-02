//! Android-compatible LAN/Overlay direct TCP framed stream (`"W2"` media + `"WA"` audio + `"WK"` control)
//! and dual-protocol host listener.

pub mod framing;
pub mod listener;

pub use framing::{
    connect_direct_stream, split_direct_stream, DirectStreamReader, DirectStreamWriter,
};
pub use listener::{AcceptedHostPeer, DualProtocolHostListener};

use thiserror::Error;
use w2w_core::CoreError;
use w2w_proto::{AudioFrame, ControlMessage, MediaFrame};

/// Two-byte magic prefix for JSON control frames on Android `P2pTransport.kt` TCP streams.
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

/// Incoming packet read from an Android-compatible direct TCP stream.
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
    use std::net::{SocketAddr, TcpListener};
    use std::thread;
    use std::time::Duration;
    use w2w_core::{DirectSignalClient, W2wRtcSession};
    use w2w_proto::{
        AudioCodec, Platform, VideoCodec, DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_FRAME_SAMPLES,
        DEFAULT_AUDIO_SAMPLE_RATE, LOCAL_CAPABILITIES,
    };

    #[test]
    fn dual_protocol_listener_accepts_android_direct_stream_with_video_and_audio() {
        let host = DualProtocolHostListener::bind(0).unwrap();
        let addr = SocketAddr::new("127.0.0.1".parse().unwrap(), host.local_addr().port());

        let expected_audio = AudioFrame::new(
            AudioCodec::Adpcm,
            DEFAULT_AUDIO_CHANNELS,
            DEFAULT_AUDIO_SAMPLE_RATE,
            DEFAULT_AUDIO_FRAME_SAMPLES,
            42,
            123_456,
            vec![0xAA; 487],
        )
        .unwrap();
        let expected_audio_clone = expected_audio.clone();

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

            let pkt = reader
                .read_packet()
                .unwrap()
                .expect("expected AuthDecision");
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

            let audio_pkt = reader.read_packet().unwrap().expect("expected AudioFrame");
            match audio_pkt {
                DirectPacket::Audio(audio) => {
                    assert_eq!(audio, expected_audio_clone);
                }
                other => panic!("unexpected audio packet: {other:?}"),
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
                writer.send_audio_frame(&expected_audio).unwrap();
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

        let v4_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let v4_client = thread::spawn(move || {
            let (writer, mut reader) = connect_direct_stream(
                v4_addr,
                Duration::from_secs(3),
                Some(Duration::from_secs(3)),
            )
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

        let (_writer, mut reader) = connect_direct_stream(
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
}

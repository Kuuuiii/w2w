//! `w2w-proto`: 100% pure-Rust shared protocol definitions for Windows, macOS, Linux, and Android.

pub mod audio;
pub mod control;
pub mod diagnostics;
pub mod error;
pub mod gaming;
pub mod media;
pub mod signal;
pub mod types;

pub use audio::{
    ima_adpcm_encoded_len, AudioCodec, AudioFrame, AudioFrameHeader, AudioPlc, ImaAdpcmDecoder,
    ImaAdpcmEncoder, AUDIO_FRAME_HEADER_LEN, AUDIO_FRAME_MAGIC, AUDIO_PLC_MAX_SAMPLES,
    DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_FRAME_SAMPLES, DEFAULT_AUDIO_FRAME_SAMPLES_5MS,
    DEFAULT_AUDIO_SAMPLE_RATE, IMA_INDEX_TABLE, IMA_STEP_TABLE, MAX_AUDIO_FRAME_PAYLOAD,
};
pub use control::{
    compose_capabilities, sanitize_capabilities, AndroidNavButton, CapabilityProbeInput,
    ControlMessage, DisplayEntry, PointerAction, BASELINE_CAPABILITIES, CAP_AUDIO, CAP_AUDIO_OPUS,
    CAP_BIDIR_MIC, CAP_BINARY_INPUT, CAP_CHROMA_444, CAP_CODEC_AV1, CAP_CODEC_HEVC,
    CAP_COLOR_METADATA, CAP_DISPLAY_INFO, CAP_FEC, CAP_FEC_RS, CAP_FORBIDDEN_SIGN_BIT, CAP_GAMEPAD,
    CAP_GAMEPAD_RUMBLE, CAP_GAMING_240HZ, CAP_HDR10, CAP_INTRA_REFRESH, CAP_KEYFRAME_REQUEST,
    CAP_LOW_LATENCY, CAP_MULTI_MONITOR, CAP_STAGE_TELEMETRY, CAP_SUBFRAME_SLICE, CAP_TCP_AEAD,
    CAP_UDP_MEDIA, CODEC_BIT_AV1_10_420, CODEC_BIT_AV1_10_444, CODEC_BIT_AV1_8_420,
    CODEC_BIT_AV1_8_444, CODEC_BIT_H264_8_420, CODEC_BIT_H264_8_444, CODEC_BIT_HEVC_10_420,
    CODEC_BIT_HEVC_10_444, CODEC_BIT_HEVC_8_420, CODEC_BIT_HEVC_8_444, LOCAL_CAPABILITIES,
};
pub use diagnostics::{
    compute_sas_code, DiagnosticSeverity, DiagnosticTriplet, NatType, NetworkProfile,
};
pub use error::ProtoError;
pub use gaming::{
    hid_usage_to_win_scancode, hid_usage_to_win_vk, win_vk_to_hid_usage, FecParityHeader,
    FeedbackPacket, FrameTelemetryPacket, GamepadRumblePacket, GamingInputOpcode,
    GamingInputPacket, KeyChange, KeyDelta6Kro, KeyState6Kro, MediaDataHeader, MediaSliceHeader,
    NackPacket, ProbePacket, RsFecParityHeader, UdpEnvelopeHeader, UdpPacketType,
    FEEDBACK_FLAG_BURST_LOSS, FEEDBACK_FLAG_REQUEST_GDR, FEEDBACK_FLAG_REQUEST_IDR,
    GAMEPAD_FLAG_CONNECTED, GAMEPAD_MAX_PAD_IDX, GAMEPAD_RUMBLE_FLAG_STOP_ALL,
    GAMEPAD_RUMBLE_MAX_DURATION_MS, MEDIA_SLICE_FLAG_FRAME_END, MEDIA_SLICE_FLAG_GDR_WAVE,
    RS_FEC_PROFILE_CAUCHY_GF256, UDP_ENVELOPE_HEADER_LEN, UDP_FEC_HEADER_LEN, UDP_FEEDBACK_LEN,
    UDP_FRAME_TELEMETRY_LEN, UDP_GAMEPAD_RUMBLE_LEN, UDP_GCM_TAG_LEN, UDP_INPUT_MAGIC,
    UDP_INPUT_PAYLOAD_LEN, UDP_MAX_DATAGRAM_LEN, UDP_MAX_PLAINTEXT_LEN, UDP_MAX_SHARD_PAYLOAD,
    UDP_MAX_SLICE_SHARD_PAYLOAD, UDP_MEDIA_DATA_HEADER_LEN, UDP_MEDIA_MAGIC,
    UDP_MEDIA_SLICE_HEADER_LEN, UDP_NACK_MAX_MISSING, UDP_PROBE_LEN, UDP_RS_FEC_HEADER_LEN,
};
pub use media::{
    MediaChunk, MediaFrame, MediaFrameHeader, MediaFrameReassembler, VideoCodec,
    FRAME_FLAG_CHROMA_444, FRAME_FLAG_GAMING_MODE, FRAME_FLAG_HDR10_PQ, FRAME_FLAG_INTRA_REFRESH,
    FRAME_FLAG_KEYFRAME, FRAME_FLAG_ROTATION_MASK, MAX_MEDIA_FRAME_PAYLOAD,
};
pub use signal::{decode_signal, encode_signal, CompactSignal, SignalRole};
pub use types::{
    LanBeacon, Platform, LAN_DISCOVERY_PORT, LAN_MULTICAST_ADDR_V4, MEDIA_CHUNK_HEADER_LEN,
    MEDIA_CHUNK_MAGIC, MEDIA_FRAME_HEADER_LEN, MEDIA_FRAME_MAGIC, OFFLINE_SIGNAL_PREFIX,
    PROTOCOL_VERSION,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_signal_roundtrip_and_whitespace_tolerance() {
        let sig = CompactSignal {
            v: PROTOCOL_VERSION,
            role: SignalRole::Offer,
            session_id: "sess-123456".into(),
            device_name: "Alice-Laptop".into(),
            platform: Platform::Windows,
            sas_nonce: "nonce-alpha-99".into(),
            sdp_or_offer: "v=0\r\no=- 123 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n".into(),
        };

        let code = encode_signal(&sig).expect("encode_signal should succeed");
        assert!(code.starts_with(OFFLINE_SIGNAL_PREFIX));

        // Simulate line wrapping from chat apps
        let wrapped = format!("  {}\n  ", code);
        let decoded = decode_signal(&wrapped).expect("decode_signal should succeed");
        assert_eq!(decoded, sig);
    }

    #[test]
    fn offline_signal_rejects_bad_prefix() {
        let err = decode_signal("badprefix:abc").unwrap_err();
        assert!(matches!(err, ProtoError::InvalidSignalPrefix { .. }));
    }

    #[test]
    fn media_frame_header_exact_big_endian_layout() {
        let payload = vec![0x00, 0x00, 0x00, 0x01, 0x67, 0x42];
        let frame = MediaFrame::new(
            VideoCodec::H264,
            true,
            1920,
            1080,
            0x0102_0304,
            0x0000_0001_0203_0405,
            payload.clone(),
        )
        .unwrap();

        let bytes = frame.encode().unwrap();
        assert_eq!(bytes.len(), 24 + payload.len());
        assert_eq!(&bytes[0..2], b"W2");
        assert_eq!(bytes[2], 1); // H264
        assert_eq!(bytes[3], 1); // keyframe bit0
        assert_eq!(&bytes[4..6], &1920u16.to_be_bytes());
        assert_eq!(&bytes[6..8], &1080u16.to_be_bytes());
        assert_eq!(&bytes[8..12], &0x0102_0304u32.to_be_bytes());
        assert_eq!(&bytes[12..20], &0x0000_0001_0203_0405u64.to_be_bytes());
        assert_eq!(&bytes[20..24], &(payload.len() as u32).to_be_bytes());
        assert_eq!(&bytes[24..], payload.as_slice());

        let decoded = MediaFrame::decode(&bytes).unwrap();
        assert_eq!(decoded, frame);
        assert!(decoded.header.is_keyframe());
    }

    #[test]
    fn media_frame_chunk_and_reassemble_out_of_order() {
        let payload: Vec<u8> = (0..50_000).map(|i| (i % 251) as u8).collect();
        let frame =
            MediaFrame::new(VideoCodec::Jpeg, false, 1280, 720, 42, 999_001, payload).unwrap();

        let mut chunks = frame.to_chunks(12_000).unwrap();
        assert!(chunks.len() > 3);
        chunks.reverse(); // deliver out of order

        let mut reassembler = MediaFrameReassembler::new(8);
        let mut recovered = None;
        for chunk in chunks {
            if let Some(f) = reassembler.push_packet(&chunk).unwrap() {
                recovered = Some(f);
            }
        }
        assert_eq!(recovered.expect("frame should reassemble"), frame);
    }

    #[test]
    fn control_message_pointer_bounds_validation() {
        let valid = ControlMessage::PointerEvent {
            action: PointerAction::Down,
            x_norm: 0.5,
            y_norm: 1.0,
            button: 0,
            delta_y: 0.0,
        };
        let bytes = valid.to_json_bytes().unwrap();
        let back = ControlMessage::from_json_bytes(&bytes).unwrap();
        assert_eq!(back, valid);
        assert!(back.is_input_injection());

        let invalid = ControlMessage::PointerEvent {
            action: PointerAction::Move,
            x_norm: 1.05,
            y_norm: 0.2,
            button: 0,
            delta_y: 0.0,
        };
        assert!(invalid.to_json_bytes().is_err());
    }

    #[test]
    fn sas_code_is_4_digits_and_order_independent() {
        let c1 = compute_sas_code("offer-nonce-1", "answer-nonce-2");
        let c2 = compute_sas_code("answer-nonce-2", "offer-nonce-1");
        assert_eq!(c1, c2);
        assert_eq!(c1.len(), 4);
        assert!(c1.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn lan_beacon_json_roundtrip() {
        let beacon = LanBeacon::new(
            "dev-01",
            "MyPhone",
            Platform::Android,
            47825,
            true,
            vec!["100.64.0.12".into()],
        );
        let json = serde_json::to_string(&beacon).unwrap();
        let parsed: LanBeacon = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, beacon);
    }

    #[test]
    fn platform_ios_json_and_auth_roundtrip() {
        assert_eq!(Platform::Ios.as_str(), "ios");
        assert_eq!(Platform::Ios.to_string(), "ios");
        let serialized = serde_json::to_string(&Platform::Ios).unwrap();
        assert_eq!(serialized, "\"ios\"");
        let parsed: Platform = serde_json::from_str("\"ios\"").unwrap();
        assert_eq!(parsed, Platform::Ios);

        let beacon = LanBeacon::new(
            "dev-ios-01",
            "iPhone-16",
            Platform::Ios,
            47821,
            true,
            vec!["100.64.0.55".into()],
        );
        let json = serde_json::to_string(&beacon).unwrap();
        assert!(json.contains("\"platform\":\"ios\""));
        let decoded_beacon: LanBeacon = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded_beacon, beacon);

        let auth = ControlMessage::AuthRequest {
            controller_name: "iPad-Pro".into(),
            controller_platform: Platform::Ios,
            sas_code: "7391".into(),
            caps: LOCAL_CAPABILITIES,
        };
        let auth_bytes = auth.to_json_bytes().unwrap();
        assert_eq!(ControlMessage::from_json_bytes(&auth_bytes).unwrap(), auth);
    }

    #[test]
    fn control_auth_v1_backward_compat_defaults_caps_to_zero() {
        let v1_req = br#"{"type":"auth_request","controller_name":"OldClient","controller_platform":"windows","sas_code":"4829"}"#;
        let decoded_req = ControlMessage::from_json_bytes(v1_req).unwrap();
        assert_eq!(
            decoded_req,
            ControlMessage::AuthRequest {
                controller_name: "OldClient".into(),
                controller_platform: Platform::Windows,
                sas_code: "4829".into(),
                caps: 0,
            }
        );

        let v1_dec = br#"{"type":"auth_decision","accepted":true}"#;
        let decoded_dec = ControlMessage::from_json_bytes(v1_dec).unwrap();
        assert_eq!(
            decoded_dec,
            ControlMessage::AuthDecision {
                accepted: true,
                reason: None,
                caps: 0,
            }
        );

        // Capability bitmask sanity check (conservative baseline; bit 31 never set)
        assert_eq!(
            LOCAL_CAPABILITIES,
            CAP_KEYFRAME_REQUEST
                | CAP_DISPLAY_INFO
                | CAP_LOW_LATENCY
                | CAP_UDP_MEDIA
                | CAP_BINARY_INPUT
                | CAP_FEC
                | CAP_GAMING_240HZ
                | CAP_AUDIO
                | CAP_FEC_RS
                | CAP_TCP_AEAD
                | CAP_STAGE_TELEMETRY
        );
        assert_eq!(LOCAL_CAPABILITIES & CAP_FORBIDDEN_SIGN_BIT, 0);
        assert_eq!(sanitize_capabilities(u32::MAX), !CAP_FORBIDDEN_SIGN_BIT);
    }

    #[test]
    fn control_request_keyframe_and_display_info_roundtrip() {
        let kf = ControlMessage::RequestKeyframe;
        let kf_bytes = kf.to_json_bytes().unwrap();
        assert_eq!(ControlMessage::from_json_bytes(&kf_bytes).unwrap(), kf);
        assert_eq!(
            ControlMessage::from_json_tolerant(&kf_bytes).unwrap(),
            Some(kf)
        );

        let info = ControlMessage::DisplayInfo {
            width: 1080,
            height: 2400,
            rotation_deg: 90,
            content_left: 0.05,
            content_top: 0.1,
            content_right: 0.95,
            content_bottom: 0.9,
        };
        let info_bytes = info.to_json_bytes().unwrap();
        assert_eq!(ControlMessage::from_json_bytes(&info_bytes).unwrap(), info);
        assert_eq!(
            ControlMessage::from_json_tolerant(&info_bytes).unwrap(),
            Some(info)
        );

        // Omitted optional content rect fields default to (0.0, 0.0, 1.0, 1.0)
        let minimal_info =
            br#"{"type":"display_info","width":1920,"height":1080,"rotation_deg":0}"#;
        assert_eq!(
            ControlMessage::from_json_tolerant(minimal_info).unwrap(),
            Some(ControlMessage::DisplayInfo {
                width: 1920,
                height: 1080,
                rotation_deg: 0,
                content_left: 0.0,
                content_top: 0.0,
                content_right: 1.0,
                content_bottom: 1.0,
            })
        );
    }

    #[test]
    fn control_from_json_tolerant_skips_unknown_future_type() {
        let future = br#"{"type":"future_msg_v9","payload":{"foo":123},"extra":true}"#;
        assert_eq!(ControlMessage::from_json_tolerant(future).unwrap(), None);

        // Missing "type" still errors
        let missing_type = br#"{"foo":123}"#;
        assert!(ControlMessage::from_json_tolerant(missing_type).is_err());

        // Malformed JSON still errors
        assert!(ControlMessage::from_json_tolerant(b"{not-json").is_err());
    }

    #[test]
    fn media_frame_header_rotation_bits_preserve_keyframe_flag() {
        let base_kf = MediaFrameHeader {
            codec: VideoCodec::H264,
            flags: FRAME_FLAG_KEYFRAME,
            width: 1080,
            height: 1920,
            seq: 10,
            timestamp_ms: 555,
            payload_len: 128,
        };
        let base_delta = MediaFrameHeader {
            flags: 0,
            ..base_kf
        };

        for deg in [0u16, 90, 180, 270] {
            let kf_rot = base_kf.with_rotation_deg(deg);
            assert!(kf_rot.is_keyframe());
            assert_eq!(kf_rot.rotation_deg(), deg);
            let encoded = kf_rot.encode();
            let decoded = MediaFrameHeader::decode(&encoded).unwrap();
            assert!(decoded.is_keyframe());
            assert_eq!(decoded.rotation_deg(), deg);

            let delta_rot = base_delta.with_rotation_deg(deg);
            assert!(!delta_rot.is_keyframe());
            assert_eq!(delta_rot.rotation_deg(), deg);
            let decoded_delta = MediaFrameHeader::decode(&delta_rot.encode()).unwrap();
            assert!(!decoded_delta.is_keyframe());
            assert_eq!(decoded_delta.rotation_deg(), deg);
        }

        // Preserve unrelated higher flag bits (bits 3..=7)
        let extra_flags = MediaFrameHeader {
            flags: 0xA0 | FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
            ..base_kf
        }
        .with_rotation_deg(270);
        assert!(extra_flags.is_keyframe());
        assert!(extra_flags.is_gaming_mode());
        assert_eq!(extra_flags.rotation_deg(), 270);
        assert_eq!(extra_flags.flags & 0xF8, 0xA0 | FRAME_FLAG_GAMING_MODE);
    }

    #[test]
    fn video_codec_hevc_and_av1_roundtrip() {
        assert_eq!(VideoCodec::Hevc.as_u8(), 4);
        assert_eq!(VideoCodec::Av1.as_u8(), 5);
        assert_eq!(VideoCodec::try_from(4).unwrap(), VideoCodec::Hevc);
        assert_eq!(VideoCodec::try_from(5).unwrap(), VideoCodec::Av1);
        assert!(VideoCodec::try_from(6).is_err());
    }

    #[test]
    fn gaming_control_messages_roundtrip_and_validate() {
        let msgs = [
            ControlMessage::DisplayCapabilities {
                max_width: 2560,
                max_height: 1440,
                max_refresh_hz: 240,
                supports_hevc: true,
                supports_hdr10: true,
                enc_codecs: CODEC_BIT_H264_8_420 | CODEC_BIT_HEVC_10_420 | CODEC_BIT_AV1_10_420,
                dec_codecs: CODEC_BIT_H264_8_420 | CODEC_BIT_HEVC_10_420,
                hdr10_display: true,
                supports_gdr_enc: true,
                supports_gdr_dec: true,
                gamepad_backend: "vigem".into(),
            },
            ControlMessage::GamingChannelOffer {
                udp_port: 47910,
                pubkey_sec1_b64: "BA==".into(),
                preferred_codec: VideoCodec::Hevc,
                target_fps: 240,
                target_bitrate_kbps: 45_000,
                gaming_mode: true,
            },
            ControlMessage::GamingChannelAccept {
                udp_port: 47911,
                pubkey_sec1_b64: "BA==".into(),
                selected_codec: VideoCodec::Hevc,
                accepted_fps: 240,
                accepted: true,
            },
            ControlMessage::GamingChannelAccept {
                udp_port: 0,
                pubkey_sec1_b64: String::new(),
                selected_codec: VideoCodec::H264,
                accepted_fps: 0,
                accepted: false,
            },
            ControlMessage::GamingModeConfig {
                enabled: true,
                target_fps: 240,
                target_bitrate_kbps: 50_000,
                preferred_codec: VideoCodec::Hevc,
            },
            ControlMessage::GamingModeConfig {
                enabled: false,
                target_fps: 0,
                target_bitrate_kbps: 0,
                preferred_codec: VideoCodec::H264,
            },
            ControlMessage::AudioConfig {
                enabled: true,
                sample_rate_hz: DEFAULT_AUDIO_SAMPLE_RATE,
                channels: DEFAULT_AUDIO_CHANNELS,
                codec: AudioCodec::Adpcm,
                frame_duration_ms: 5,
                frame_duration_us: Some(5_000),
            },
            ControlMessage::AudioConfig {
                enabled: false,
                sample_rate_hz: 0,
                channels: 0,
                codec: AudioCodec::Adpcm,
                frame_duration_ms: 0,
                frame_duration_us: None,
            },
            ControlMessage::DisplayList {
                active_id: "mon-0".into(),
                switch_mode: "direct_switch".into(),
                displays: vec![
                    DisplayEntry {
                        id: "mon-0".into(),
                        name: "Primary OLED".into(),
                        width: 2560,
                        height: 1440,
                        refresh_hz: 240,
                        primary: true,
                        hdr10: true,
                    },
                    DisplayEntry {
                        id: "mon-1".into(),
                        name: "Side IPS".into(),
                        width: 1920,
                        height: 1080,
                        refresh_hz: 144,
                        primary: false,
                        hdr10: false,
                    },
                ],
            },
            ControlMessage::SelectDisplay {
                display_id: "mon-1".into(),
            },
            ControlMessage::DisplaySwitchResult {
                display_id: "mon-1".into(),
                ok: true,
                reason: None,
            },
            ControlMessage::DisplaySwitchResult {
                display_id: "mon-9".into(),
                ok: false,
                reason: Some("not found".into()),
            },
            ControlMessage::VideoColorMetadata {
                bit_depth: 10,
                chroma: "420".into(),
                primaries: 9, // BT.2020
                transfer: 16, // ST.2084 PQ
                matrix: 9,    // BT.2020 NCL
                full_range: false,
                max_cll: 1000,
                max_fall: 400,
            },
        ];

        for msg in msgs {
            let bytes = msg.to_json_bytes().unwrap();
            assert_eq!(ControlMessage::from_json_bytes(&bytes).unwrap(), msg);
            assert_eq!(
                ControlMessage::from_json_tolerant(&bytes).unwrap(),
                Some(msg)
            );
        }

        // Backward compat: v1.3 DisplayCapabilities without v1.4 fields deserializes with defaults
        let v13_caps = br#"{"type":"display_capabilities","max_width":1920,"max_height":1080,"max_refresh_hz":120,"supports_hevc":true,"supports_hdr10":false}"#;
        assert_eq!(
            ControlMessage::from_json_bytes(v13_caps).unwrap(),
            ControlMessage::DisplayCapabilities {
                max_width: 1920,
                max_height: 1080,
                max_refresh_hz: 120,
                supports_hevc: true,
                supports_hdr10: false,
                enc_codecs: 0,
                dec_codecs: 0,
                hdr10_display: false,
                supports_gdr_enc: false,
                supports_gdr_dec: false,
                gamepad_backend: String::new(),
            }
        );

        // Reject invalid enabled AudioConfig (channels = 3)
        let bad_audio = ControlMessage::AudioConfig {
            enabled: true,
            sample_rate_hz: 48_000,
            channels: 3,
            codec: AudioCodec::Adpcm,
            frame_duration_ms: 10,
            frame_duration_us: None,
        };
        assert!(bad_audio.to_json_bytes().is_err());

        // Reject invalid AudioConfig frame_duration_us
        let bad_audio_us = ControlMessage::AudioConfig {
            enabled: true,
            sample_rate_hz: 48_000,
            channels: 2,
            codec: AudioCodec::Adpcm,
            frame_duration_ms: 5,
            frame_duration_us: Some(500),
        };
        assert!(bad_audio_us.to_json_bytes().is_err());

        // Reject invalid switch_mode in DisplayList
        let bad_list = ControlMessage::DisplayList {
            active_id: "m0".into(),
            switch_mode: "invalid_mode".into(),
            displays: vec![],
        };
        assert!(bad_list.to_json_bytes().is_err());

        // UdpPacketType v1.4 wire roundtrip (0x01..=0x0C)
        for (byte, expected) in [
            (0x07u8, UdpPacketType::AudioData),
            (0x08, UdpPacketType::RsFecParity),
            (0x09, UdpPacketType::GamepadRumble),
            (0x0A, UdpPacketType::MicAudioData),
            (0x0B, UdpPacketType::MediaSliceData),
            (0x0C, UdpPacketType::FrameTelemetry),
        ] {
            assert_eq!(expected.as_u8(), byte);
            assert_eq!(UdpPacketType::try_from(byte).unwrap(), expected);
        }
        assert!(UdpPacketType::try_from(0x0D).is_err());

        // Reject invalid zero port on offer
        let bad_offer = ControlMessage::GamingChannelOffer {
            udp_port: 0,
            pubkey_sec1_b64: "BA==".into(),
            preferred_codec: VideoCodec::Hevc,
            target_fps: 120,
            target_bitrate_kbps: 20_000,
            gaming_mode: true,
        };
        assert!(bad_offer.to_json_bytes().is_err());
    }

    #[test]
    fn gaming_udp_headers_and_packets_exact_be_layout() {
        let mut buf = [0u8; 128];

        let env = UdpEnvelopeHeader {
            magic: UDP_MEDIA_MAGIC,
            packet_type: UdpPacketType::MediaData.as_u8(),
            packet_seq: 0x0102_0304_0506_0708,
        };
        assert_eq!(env.encode_into(&mut buf).unwrap(), UDP_ENVELOPE_HEADER_LEN);
        assert_eq!(&buf[0..3], b"W2U");
        assert_eq!(buf[3], 0x01);
        assert_eq!(&buf[4..12], &0x0102_0304_0506_0708u64.to_be_bytes());
        assert_eq!(UdpEnvelopeHeader::decode(&buf).unwrap(), env);

        let md = MediaDataHeader {
            frame_seq: 99,
            shard_idx: 3,
            data_shards: 10,
            parity_shards: 2,
            codec: VideoCodec::Hevc.as_u8(),
            flags: FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
            width: 1920,
            height: 1080,
            timestamp_us: 12_345_678,
            shard_len: 1146,
        };
        assert_eq!(md.encode_into(&mut buf).unwrap(), UDP_MEDIA_DATA_HEADER_LEN);
        assert_eq!(MediaDataHeader::decode(&buf).unwrap(), md);

        let fec = FecParityHeader {
            frame_seq: 99,
            parity_idx: 1,
            data_shards: 10,
            parity_shards: 2,
            parity_len: 1146,
            last_shard_len: 321,
        };
        assert_eq!(fec.encode_into(&mut buf).unwrap(), UDP_FEC_HEADER_LEN);
        assert_eq!(FecParityHeader::decode(&buf).unwrap(), fec);

        let mut nack = NackPacket::new(99);
        assert!(nack.push(1));
        assert!(nack.push(4));
        assert!(nack.push(9));
        let nack_len = nack.encode_into(&mut buf).unwrap();
        assert_eq!(nack_len, 12);
        assert_eq!(NackPacket::decode(&buf[..nack_len]).unwrap(), nack);

        let fb = FeedbackPacket {
            last_frame_seq: 100,
            echoed_ts_us: 55_666_777,
            recv_delta_us: -420,
            loss_permille: 15,
            recv_bitrate_kbps: 42_000,
            flags: FEEDBACK_FLAG_REQUEST_IDR,
        };
        assert_eq!(fb.encode_into(&mut buf).unwrap(), UDP_FEEDBACK_LEN);
        let fb_back = FeedbackPacket::decode(&buf).unwrap();
        assert_eq!(fb_back, fb);
        assert!(fb_back.requests_idr());

        let probe = ProbePacket {
            nonce: 0xDEAD_BEEF_CAFE_BABE,
            sent_us: 88_999,
        };
        assert_eq!(probe.encode_into(&mut buf).unwrap(), UDP_PROBE_LEN);
        assert_eq!(ProbePacket::decode(&buf).unwrap(), probe);
    }

    #[test]
    fn gaming_input_packet_24byte_roundtrip_all_4_opcodes() {
        let packets = [
            GamingInputPacket::MouseRel {
                input_seq: 1,
                ts_us_low: 123_456,
                dx: -17,
                dy: 42,
                buttons_mask: 0x05,
                changed_mask: 0x01,
                wheel_v: 120,
                wheel_h: -60,
            },
            GamingInputPacket::MouseAbs {
                input_seq: 2,
                ts_us_low: 123_999,
                x_u16: 32768,
                y_u16: 65535,
                action: 1,
                button: 0,
                wheel_v: -120,
            },
            GamingInputPacket::KeyScan {
                input_seq: 3,
                ts_us_low: 124_500,
                hid_usage: 0x1A, // W
                pressed: true,
                modifiers: 0x02,
                active_count: 3,
                active_keys: [0x1A, 0x04, 0x2C, 0, 0, 0],
            },
            GamingInputPacket::GamepadState {
                input_seq: 4,
                ts_us_low: 125_000,
                buttons: 0xA55A,
                lt: 200,
                rt: 255,
                lx: -32000,
                ly: 16000,
                rx: 0,
                ry: -1234,
                pad_idx: 2,
                flags: GAMEPAD_FLAG_CONNECTED,
            },
        ];

        let mut buf = [0xAAu8; UDP_INPUT_PAYLOAD_LEN];
        for pkt in packets {
            let n = pkt.encode_into(&mut buf).unwrap();
            assert_eq!(n, UDP_INPUT_PAYLOAD_LEN);
            let decoded = GamingInputPacket::decode(pkt.opcode(), &buf).unwrap();
            assert_eq!(decoded, pkt);
        }
    }

    #[test]
    fn dynamic_capability_composition_and_forbidden_bit31_guard() {
        let none = CapabilityProbeInput::default();
        let base = compose_capabilities(&none);
        assert_eq!(base, BASELINE_CAPABILITIES);
        assert_eq!(base & CAP_CODEC_HEVC, 0);
        assert_eq!(base & CAP_HDR10, 0);
        assert_eq!(base & CAP_INTRA_REFRESH, 0);
        assert_eq!(base & CAP_FORBIDDEN_SIGN_BIT, 0);

        let full = CapabilityProbeInput {
            codec_hevc: true,
            intra_refresh: true,
            hdr10: true,
            codec_av1: true,
            chroma_444: true,
            audio_opus: true,
            bidir_mic: true,
            gamepad: true,
            gamepad_rumble: true,
            multi_monitor: true,
            color_metadata: true,
            subframe_slice: true,
        };
        let all = compose_capabilities(&full);
        assert_eq!(all, (1u32 << 23) - 1); // all bits 0..=22 set!
        assert_eq!(all & CAP_FORBIDDEN_SIGN_BIT, 0);
        assert_eq!(sanitize_capabilities(all | CAP_FORBIDDEN_SIGN_BIT), all);
    }

    #[test]
    fn v14_golden_hex_wire_vectors() {
        fn hex(bytes: &[u8]) -> String {
            let mut s = String::with_capacity(bytes.len() * 2);
            for &b in bytes {
                use std::fmt::Write;
                let _ = write!(&mut s, "{b:02x}");
            }
            s
        }

        // 1. RsFecParityHeader (18B BE)
        let rs_hdr = RsFecParityHeader {
            frame_seq: 0x0102_0304,
            group_idx: 1,
            total_groups: 2,
            k_group: 16,
            p_group: 4,
            parity_idx: 3,
            rs_profile: RS_FEC_PROFILE_CAUCHY_GF256,
            data_shards_total: 32,
            parity_len: 1146,
            last_shard_len: 512,
            stride_len: 1146,
        };
        let mut rs_buf = [0u8; UDP_RS_FEC_HEADER_LEN];
        assert_eq!(rs_hdr.encode_into(&mut rs_buf).unwrap(), 18);
        assert_eq!(RsFecParityHeader::decode(&rs_buf).unwrap(), rs_hdr);
        assert_eq!(hex(&rs_buf), "010203040102100403000020047a0200047a");

        // 2. GamepadRumblePacket (12B BE) + >2000ms clamp on decode & validate rejection
        let rumble = GamepadRumblePacket {
            pad_idx: 1,
            flags: 0,
            low_freq: 0x8000,
            high_freq: 0x4000,
            left_trigger: 0x1234,
            right_trigger: 0x5678,
            duration_ms: 1500,
        };
        let mut rumble_buf = [0u8; UDP_GAMEPAD_RUMBLE_LEN];
        assert_eq!(rumble.encode_into(&mut rumble_buf).unwrap(), 12);
        assert_eq!(GamepadRumblePacket::decode(&rumble_buf).unwrap(), rumble);
        assert_eq!(hex(&rumble_buf), "0100800040001234567805dc");

        // Duration > 2000 rejected by validate/encode, clamped to 2000 on decode
        let over_rumble = GamepadRumblePacket {
            duration_ms: 5000,
            ..rumble
        };
        assert!(over_rumble.validate().is_err());
        assert!(over_rumble.encode_into(&mut rumble_buf).is_err());
        assert_eq!(over_rumble.clamped().duration_ms, 2000);
        let mut raw_over = rumble_buf;
        raw_over[10..12].copy_from_slice(&5000u16.to_be_bytes());
        assert_eq!(
            GamepadRumblePacket::decode(&raw_over).unwrap().duration_ms,
            2000
        );

        // 3. FrameTelemetryPacket (14B BE)
        let telem = FrameTelemetryPacket {
            frame_seq: 0x0000_0100,
            capture_us: 450,
            encode_us: 1200,
            host_queue_us: 80,
            enc_bitrate_kbps: 45_000,
        };
        let mut telem_buf = [0u8; UDP_FRAME_TELEMETRY_LEN];
        assert_eq!(telem.encode_into(&mut telem_buf).unwrap(), 14);
        assert_eq!(FrameTelemetryPacket::decode(&telem_buf).unwrap(), telem);
        assert_eq!(hex(&telem_buf), "0000010001c204b000500000afc8");

        // 4. MediaSliceHeader (30B BE)
        let slice = MediaSliceHeader {
            media: MediaDataHeader {
                frame_seq: 0x0000_0007,
                shard_idx: 0,
                data_shards: 4,
                parity_shards: 0,
                codec: VideoCodec::Hevc.as_u8(),
                flags: FRAME_FLAG_GAMING_MODE | FRAME_FLAG_INTRA_REFRESH | FRAME_FLAG_HDR10_PQ,
                width: 2560,
                height: 1440,
                timestamp_us: 0x0000_0000_0010_0000,
                shard_len: 1024,
            },
            slice_idx: 3,
            total_slices: 4,
            slice_flags: MEDIA_SLICE_FLAG_FRAME_END | MEDIA_SLICE_FLAG_GDR_WAVE,
            reserved: 0,
        };
        let mut slice_buf = [0u8; UDP_MEDIA_SLICE_HEADER_LEN];
        assert_eq!(slice.encode_into(&mut slice_buf).unwrap(), 30);
        assert_eq!(MediaSliceHeader::decode(&slice_buf).unwrap(), slice);
        assert!(slice.is_frame_end());
        assert!(slice.is_gdr_wave());
        assert_eq!(
            hex(&slice_buf),
            "0000000700000004000004380a0005a00000000000100000040003040300"
        );

        // 5. GamepadState (24B BE, with pad_idx=1 & GAMEPAD_FLAG_CONNECTED=0x01, [22..24]=0000)
        let gp = GamingInputPacket::GamepadState {
            input_seq: 0x0000_000A,
            ts_us_low: 0x0001_E240,
            buttons: 0xA55A,
            lt: 0xC8,
            rt: 0xFF,
            lx: -32000,
            ly: 16000,
            rx: 0,
            ry: -1234,
            pad_idx: 1,
            flags: GAMEPAD_FLAG_CONNECTED,
        };
        let mut gp_buf = [0xFFu8; UDP_INPUT_PAYLOAD_LEN];
        assert_eq!(gp.encode_into(&mut gp_buf).unwrap(), 24);
        assert_eq!(
            GamingInputPacket::decode(GamingInputOpcode::GamepadState, &gp_buf).unwrap(),
            gp
        );
        assert_eq!(&gp_buf[22..24], &[0, 0]);
        assert_eq!(
            hex(&gp_buf),
            "0000000a0001e240a55ac8ff83003e800000fb2e01010000"
        );

        // 6. FeedbackPacket v1.4 flags
        let fb = FeedbackPacket {
            last_frame_seq: 100,
            echoed_ts_us: 123456,
            recv_delta_us: 0,
            loss_permille: 20,
            recv_bitrate_kbps: 50_000,
            flags: FEEDBACK_FLAG_REQUEST_GDR | FEEDBACK_FLAG_BURST_LOSS,
        };
        assert!(!fb.requests_idr());
        assert!(fb.requests_gdr());
        assert!(fb.has_burst_loss());
    }

    #[test]
    fn hid_usage_conversions_and_6kro_self_healing() {
        // WASD + Space + Shift + Arrows roundtrip
        assert_eq!(win_vk_to_hid_usage(0x57), 0x1A); // W
        assert_eq!(hid_usage_to_win_vk(0x1A), 0x57);
        assert_eq!(hid_usage_to_win_scancode(0x1A), (0x11, false));
        assert_eq!(hid_usage_to_win_scancode(0x52), (0x48, true)); // Up arrow extended
        assert_eq!(win_vk_to_hid_usage(0x20), 0x2C); // Space
        assert_eq!(hid_usage_to_win_vk(0x2C), 0x20);
        assert_eq!(win_vk_to_hid_usage(0xA0), 0xE1); // LShift
        assert_eq!(hid_usage_to_win_scancode(0xE1), (0x2A, false));

        // 6-KRO self-healing under dropped UDP packets
        let mut kro = KeyState6Kro::new();
        // Packet 1: W + A pressed
        let d1 = kro.reconcile(2, &[0x1A, 0x04, 0, 0, 0, 0]);
        assert_eq!(
            d1.as_slice(),
            &[
                KeyChange {
                    hid_usage: 0x1A,
                    pressed: true
                },
                KeyChange {
                    hid_usage: 0x04,
                    pressed: true
                },
            ]
        );
        // Suppose packet 2 (A up) was dropped, packet 3 arrives with W + D held:
        let d2 = kro.reconcile(2, &[0x1A, 0x07, 0, 0, 0, 0]);
        assert_eq!(
            d2.as_slice(),
            &[
                KeyChange {
                    hid_usage: 0x04,
                    pressed: false
                },
                KeyChange {
                    hid_usage: 0x07,
                    pressed: true
                },
            ]
        );
        assert!(kro.is_held(0x1A));
        assert!(kro.is_held(0x07));
        assert!(!kro.is_held(0x04));

        // Disconnect releases all held keys
        let d3 = kro.release_all();
        assert_eq!(d3.len(), 2);
        assert!(d3.as_slice().iter().all(|c| !c.pressed));
        assert!(kro.held_keys().is_empty());
    }
}

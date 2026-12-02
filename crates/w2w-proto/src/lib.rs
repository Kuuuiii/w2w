//! `w2w-proto`: 100% pure-Rust shared protocol definitions for Windows, macOS, Linux, and Android.

pub mod control;
pub mod diagnostics;
pub mod error;
pub mod media;
pub mod signal;
pub mod types;

pub use control::{AndroidNavButton, ControlMessage, PointerAction};
pub use diagnostics::{
    compute_sas_code, DiagnosticSeverity, DiagnosticTriplet, NatType, NetworkProfile,
};
pub use error::ProtoError;
pub use media::{
    MediaChunk, MediaFrame, MediaFrameHeader, MediaFrameReassembler, VideoCodec,
    FRAME_FLAG_KEYFRAME, MAX_MEDIA_FRAME_PAYLOAD,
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
        let frame = MediaFrame::new(
            VideoCodec::Jpeg,
            false,
            1280,
            720,
            42,
            999_001,
            payload,
        )
        .unwrap();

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
}

//! Automated headless end-to-end loopback self-test (`--headless-self-test`).

use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use w2w_core::{DirectSignalClient, HostConsentGuard, RtcSessionEvent, W2wRtcSession};
use w2w_proto::{compute_sas_code, ControlMessage, MediaFrame, Platform, VideoCodec};

use super::local_capabilities;
use super::network::{now_unix_ms, random_hex};
use crate::codec::{create_preferred_encoder, is_h264_compiled, AutoVideoDecoder, VideoDecoder};
use crate::direct_stream::{AcceptedHostPeer, DualProtocolHostListener};
use crate::platform::{create_native_capturer, ScreenCapturer, ScreenFrame, SyntheticCapturer};

/// Result summary from [`run_headless_self_test`].
#[derive(Debug, Clone)]
pub struct SelfTestReport {
    pub capture_backend: String,
    pub codec: VideoCodec,
    pub encoded_bytes: usize,
    pub original_resolution: (u32, u32),
    pub decoded_resolution: (u32, u32),
    pub sas_code: String,
    pub non_zero_pixels: usize,
}

/// Run a full end-to-end desktop self-test without opening a GUI window:
/// Capture 1 frame -> Encode -> `str0m` DTLS-SRTP WebRTC loopback + `HostConsentGuard` -> Decode -> Verify pixels.
pub fn run_headless_self_test() -> Result<SelfTestReport, String> {
    let mut capturer: Box<dyn ScreenCapturer> = match create_native_capturer() {
        Ok(c) => c,
        Err(_) => Box::new(SyntheticCapturer::new(640, 360)),
    };
    let mut capture_backend = capturer.backend_name().to_string();
    let captured: ScreenFrame = match capturer.capture_frame() {
        Ok(f) => f,
        Err(err) => {
            capture_backend = format!("{capture_backend} -> synthetic-rgba ({err})");
            let mut synth = SyntheticCapturer::new(640, 360);
            synth.capture_frame().map_err(|e| e.to_string())?
        }
    };
    let orig_res = (captured.width, captured.height);

    let mut encoder = create_preferred_encoder(is_h264_compiled(), 1280, 80)
        .map_err(|e| format!("encoder init failed: {e}"))?;
    let packet = encoder
        .encode(&captured, true)
        .map_err(|e| format!("encode failed: {e}"))?;
    let encoded_bytes = packet.data.len();
    let expected_w = packet.width as u32;
    let expected_h = packet.height as u32;
    let codec = packet.codec;

    let outbound_frame = MediaFrame::new(
        packet.codec,
        packet.keyframe,
        packet.width,
        packet.height,
        1,
        now_unix_ms(),
        packet.data,
    )
    .map_err(|e| format!("MediaFrame::new failed: {e}"))?;

    let host_listener =
        DualProtocolHostListener::bind(0).map_err(|e| format!("bind host listener failed: {e}"))?;
    let host_signal_addr = SocketAddr::new(
        "127.0.0.1".parse().unwrap(),
        host_listener.local_addr().port(),
    );

    let (mut ctrl_rtc, offer_sdp) =
        W2wRtcSession::new_offerer("127.0.0.1:0".parse().unwrap(), Vec::new())
            .map_err(|e| format!("offerer init failed: {e}"))?;
    let ctrl_nonce = random_hex(8);
    let offer_sig = ctrl_rtc.build_compact_signal(
        "sess-self-test",
        "SelfTest-Controller",
        Platform::current(),
        &ctrl_nonce,
        offer_sdp,
    );

    let host_accept_handle = thread::spawn(move || -> Result<(W2wRtcSession, String), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if Instant::now() > deadline {
                return Err("timed out waiting for direct signal offer".into());
            }
            if let Some(peer) = host_listener
                .try_accept(|offer| {
                    let host_nonce = random_hex(8);
                    let (host_rtc, answer_sdp) = W2wRtcSession::new_answerer(
                        "127.0.0.1:0".parse().unwrap(),
                        Vec::new(),
                        &offer.sdp_or_offer,
                    )?;
                    let answer_sig = host_rtc.build_compact_signal(
                        &offer.session_id,
                        "SelfTest-Host",
                        Platform::current(),
                        host_nonce.clone(),
                        answer_sdp,
                    );
                    Ok((host_rtc, answer_sig, host_nonce))
                })
                .map_err(|e| format!("host try_accept failed: {e}"))?
            {
                match peer {
                    AcceptedHostPeer::WebRtc {
                        session,
                        host_nonce,
                        ..
                    } => return Ok((session, host_nonce)),
                    AcceptedHostPeer::DirectStream { .. } => {
                        return Err("unexpected direct stream in WebRTC self-test".into());
                    }
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
    });

    let answer_sig =
        DirectSignalClient::exchange(host_signal_addr, &offer_sig, Duration::from_secs(5))
            .map_err(|e| format!("DirectSignalClient::exchange failed: {e}"))?;
    ctrl_rtc
        .accept_answer(&answer_sig.sdp_or_offer)
        .map_err(|e| format!("accept_answer failed: {e}"))?;
    let (mut host_rtc, host_nonce) = host_accept_handle
        .join()
        .map_err(|_| "host accept thread panicked".to_string())??;

    let sas_code = compute_sas_code(&ctrl_nonce, &host_nonce);
    let sas_check = compute_sas_code(&answer_sig.sas_nonce, &ctrl_nonce);
    if sas_code != sas_check || sas_code.len() != 4 {
        return Err("4-digit SAS verification mismatch".into());
    }

    let rtc_deadline = Instant::now() + Duration::from_secs(10);
    while !(ctrl_rtc.channels_ready() && host_rtc.channels_ready()) {
        if Instant::now() > rtc_deadline {
            return Err("timed out establishing str0m WebRTC DTLS-SRTP channels".into());
        }
        let _ = ctrl_rtc.poll().map_err(|e| e.to_string())?;
        let _ = host_rtc.poll().map_err(|e| e.to_string())?;
        thread::sleep(Duration::from_millis(5));
    }

    let mut guard = HostConsentGuard::new();
    guard.arm_listening().map_err(|e| e.to_string())?;
    if host_rtc
        .send_media_frame_guarded(&outbound_frame, &guard)
        .is_ok()
    {
        return Err("HostConsentGuard failed to block unapproved media transmission".into());
    }

    ctrl_rtc
        .send_control(&ControlMessage::AuthRequest {
            controller_name: "SelfTest-Controller".into(),
            controller_platform: Platform::current(),
            sas_code: sas_code.clone(),
            caps: local_capabilities(),
        })
        .map_err(|e| e.to_string())?;

    let mut received_media: Option<MediaFrame> = None;
    let mut ctrl_approved = false;
    let transfer_deadline = Instant::now() + Duration::from_secs(10);

    while received_media.is_none() || !ctrl_approved {
        if Instant::now() > transfer_deadline {
            return Err("timed out transferring encrypted media frame over str0m".into());
        }

        for ev in host_rtc.poll().map_err(|e| e.to_string())? {
            if let RtcSessionEvent::ControlMessage(ControlMessage::AuthRequest {
                controller_name,
                controller_platform,
                sas_code: req_sas,
                ..
            }) = ev
            {
                guard
                    .submit_remote_request(
                        "sess-self-test",
                        controller_name,
                        controller_platform,
                        &req_sas,
                    )
                    .map_err(|e| e.to_string())?;
                let decision = guard
                    .confirm_by_local_user("sess-self-test", &req_sas)
                    .map_err(|e| e.to_string())?;
                host_rtc
                    .send_control(&decision)
                    .map_err(|e| e.to_string())?;
                host_rtc
                    .send_media_frame_guarded(&outbound_frame, &guard)
                    .map_err(|e| e.to_string())?;
            }
        }

        for ev in ctrl_rtc.poll().map_err(|e| e.to_string())? {
            match ev {
                RtcSessionEvent::ControlMessage(ControlMessage::AuthDecision {
                    accepted, ..
                }) => {
                    if !accepted {
                        return Err("host rejected self-test auth".into());
                    }
                    ctrl_approved = true;
                }
                RtcSessionEvent::MediaFrame(f) => {
                    received_media = Some(f);
                }
                _ => {}
            }
        }

        thread::sleep(Duration::from_millis(5));
    }

    ctrl_rtc.disconnect();
    host_rtc.disconnect();

    let media = received_media.expect("media frame received");
    let mut decoder = AutoVideoDecoder::new();
    let decoded = decoder
        .decode(&media)
        .map_err(|e| format!("decode failed: {e}"))?
        .ok_or_else(|| "decoder produced no output frame".to_string())?;

    if decoded.width != expected_w || decoded.height != expected_h {
        return Err(format!(
            "decoded resolution mismatch: got {}x{}, expected {}x{}",
            decoded.width, decoded.height, expected_w, expected_h
        ));
    }

    let non_zero_pixels = decoded
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count();

    Ok(SelfTestReport {
        capture_backend,
        codec,
        encoded_bytes,
        original_resolution: orig_res,
        decoded_resolution: (decoded.width, decoded.height),
        sas_code,
        non_zero_pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{DesktopEngine, HostPhase};

    #[test]
    fn headless_self_test_end_to_end_passes() {
        let report = run_headless_self_test().expect("headless self-test must pass");
        assert!(report.encoded_bytes > 0);
        assert!(report.decoded_resolution.0 >= 16);
        assert!(report.decoded_resolution.1 >= 16);
        assert_eq!(report.sas_code.len(), 4);
    }

    #[test]
    fn desktop_engine_defaults_to_idle_with_no_listening_port() {
        let engine = DesktopEngine::new(Some("TestHost".into()), 0);
        let host = engine.host_snapshot();
        assert_eq!(host.phase, HostPhase::Idle);
        assert_eq!(host.listen_port, 0);
        assert!(host.pending_approval.is_none());
        assert!(host.host_direct_qr_code.is_empty());
        assert!(host.audio_enabled);
        assert!(!host.audio_active);
    }
}

//! Encrypted Direct UDP Gaming Mode transport channels (`W2U` media/audio + `W2I` binary input)
//! for both Host and Controller, built on `w2w-core::gaming_udp` and `w2w-proto::gaming`.

pub mod controller;
pub mod host;

pub use controller::{CtrlGamingInputTx, CtrlGamingUdpChannel};
pub use host::HostGamingUdpChannel;

use std::time::{SystemTime, UNIX_EPOCH};

/// Live congestion & link telemetry from the Host Gaming UDP channel.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostUdpTelemetry {
    pub target_bitrate_kbps: u32,
    pub loss_permille: u16,
    pub rtt_us: u64,
}

/// Live link & Host stage telemetry from the Controller Gaming UDP channel.
#[derive(Debug, Clone, Copy, Default)]
pub struct CtrlUdpTelemetry {
    pub rtt_ms: Option<u32>,
    pub bitrate_kbps: f32,
    pub loss_permille: u16,
    pub host_capture_us: u16,
    pub host_encode_us: u16,
    pub host_queue_us: u16,
    pub host_enc_bitrate_kbps: u32,
}

/// Current Unix wall-clock timestamp in microseconds (retained for compatibility with legacy callers;
/// internal UDP RTT and delay-gradient estimation uses a session-local monotonic `Instant` clock).
pub fn now_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};
    use w2w_core::{
        derive_gaming_keys, probe_udp_peer, CompletedFrameMeta, GamingKeypair, GamingUdpSocket,
        HostConsentGuard,
    };
    use w2w_proto::{
        AndroidNavButton, AudioCodec, AudioFrame, GamingInputPacket, ImaAdpcmDecoder,
        ImaAdpcmEncoder, Platform, PointerAction, VideoCodec, DEFAULT_AUDIO_CHANNELS,
        DEFAULT_AUDIO_FRAME_SAMPLES, DEFAULT_AUDIO_SAMPLE_RATE, FRAME_FLAG_GAMING_MODE,
        FRAME_FLAG_KEYFRAME,
    };

    use crate::platform::InputInjector;

    struct RecordingInjector {
        received: Arc<Mutex<Vec<GamingInputPacket>>>,
    }

    impl InputInjector for RecordingInjector {
        fn inject_pointer(
            &mut self,
            _: PointerAction,
            _: f32,
            _: f32,
            _: u8,
            _: f32,
        ) -> Result<(), crate::platform::PlatformError> {
            Ok(())
        }
        fn inject_key(
            &mut self,
            _: u32,
            _: bool,
            _: u8,
        ) -> Result<(), crate::platform::PlatformError> {
            Ok(())
        }
        fn inject_android_nav(
            &mut self,
            _: AndroidNavButton,
        ) -> Result<(), crate::platform::PlatformError> {
            Ok(())
        }
        fn inject_gaming_input(
            &mut self,
            pkt: &GamingInputPacket,
        ) -> Result<(), crate::platform::PlatformError> {
            self.received.lock().unwrap().push(*pkt);
            Ok(())
        }
        fn backend_name(&self) -> &'static str {
            "recording-test"
        }
    }

    #[test]
    fn gaming_udp_channels_full_loopback_video_audio_and_consent_guarded_input() {
        let host_kp = GamingKeypair::generate();
        let ctrl_kp = GamingKeypair::generate();
        let shared = host_kp.diffie_hellman(&ctrl_kp.public_key_sec1()).unwrap();
        let keys = derive_gaming_keys(
            &shared,
            "4829",
            &host_kp.public_key_sec1(),
            &ctrl_kp.public_key_sec1(),
        );
        let (mut host_tx, mut host_rx) = keys.host_ciphers();
        let (mut ctrl_tx, mut ctrl_rx) = keys.controller_ciphers();

        let host_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let ctrl_sock = GamingUdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let host_addr = host_sock.local_addr().unwrap();
        let ctrl_addr = ctrl_sock.local_addr().unwrap();

        let host_probe_sock = host_sock.inner().try_clone().unwrap();
        let h_probe = thread::spawn(move || {
            probe_udp_peer(&host_probe_sock, ctrl_addr, &mut host_tx, &mut host_rx, 250)
                .map(|rtt| (rtt, host_tx, host_rx))
        });
        let ctrl_rtt = probe_udp_peer(
            ctrl_sock.inner(),
            host_addr,
            &mut ctrl_tx,
            &mut ctrl_rx,
            250,
        )
        .unwrap();
        let (_host_rtt, host_tx, host_rx) = h_probe.join().unwrap().unwrap();

        let mut guard = HostConsentGuard::new();
        guard.arm_listening().unwrap();
        let auth_flag = guard.authorized_flag();
        let received_inputs = Arc::new(Mutex::new(Vec::new()));
        let inj: Arc<Mutex<Option<Box<dyn InputInjector>>>> =
            Arc::new(Mutex::new(Some(Box::new(RecordingInjector {
                received: Arc::clone(&received_inputs),
            }))));
        let kf_req = Arc::new(AtomicBool::new(false));

        let mut host_chan = HostGamingUdpChannel::start(
            host_sock,
            ctrl_addr,
            host_tx,
            host_rx,
            25_000,
            Arc::clone(&auth_flag),
            inj,
            Arc::clone(&kf_req),
        )
        .unwrap();

        let (frame_tx, frame_rx) = mpsc::channel::<(CompletedFrameMeta, Vec<u8>)>();
        let (audio_tx, audio_rx) = mpsc::channel::<AudioFrame>();
        let mut ctrl_chan = CtrlGamingUdpChannel::start(
            ctrl_sock,
            host_addr,
            ctrl_tx,
            ctrl_rx,
            ctrl_rtt,
            move |meta, bytes| {
                let _ = frame_tx.send((meta, bytes.to_vec()));
            },
            move |audio_frame| {
                let _ = audio_tx.send(audio_frame);
            },
        )
        .unwrap();

        // 1. Before local user approval: W2I input MUST be blocked by lock-free HostConsentGuard!
        let input_tx = ctrl_chan.input_tx();
        let rel_pkt = GamingInputPacket::MouseRel {
            input_seq: 1,
            ts_us_low: 100,
            dx: 42,
            dy: -17,
            buttons_mask: 1,
            changed_mask: 1,
            wheel_v: 0,
            wheel_h: 0,
        };
        input_tx.send_input(&rel_pkt).unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(
            received_inputs.lock().unwrap().is_empty(),
            "unauthorized W2I gaming input must be dropped"
        );

        // 2. Approve session via HostConsentGuard -> W2I input immediately delivered!
        guard
            .submit_remote_request("sess-1", "Ctrl", Platform::Windows, "4829")
            .unwrap();
        guard.confirm_by_local_user("sess-1", "4829").unwrap();
        assert!(guard.is_authorized_fast());

        let rel_pkt2 = GamingInputPacket::MouseRel {
            input_seq: 2,
            ts_us_low: 200,
            dx: 12,
            dy: 34,
            buttons_mask: 0,
            changed_mask: 1,
            wheel_v: 120,
            wheel_h: 0,
        };
        input_tx.send_input(&rel_pkt2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while received_inputs.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(received_inputs.lock().unwrap().as_slice(), &[rel_pkt2]);

        // 3. Multi-shard W2U encrypted video frame transfer & reassembly!
        let payload: Vec<u8> = (0..12_345).map(|i| (i % 251) as u8).collect();
        host_chan
            .send_encoded_frame(
                1,
                VideoCodec::H264.as_u8(),
                FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
                1920,
                1080,
                0,
                &payload,
            )
            .unwrap();

        let (meta, got_bytes) = frame_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected reassembled W2U frame");
        assert_eq!(meta.frame_seq, 1);
        assert_eq!(meta.width, 1920);
        assert_eq!(meta.height, 1080);
        assert_eq!(got_bytes, payload);

        // 4. Single-datagram encrypted W2U AudioData (IMA-ADPCM 48kHz stereo 10ms) roundtrip!
        let mut adpcm_enc = ImaAdpcmEncoder::new(DEFAULT_AUDIO_CHANNELS).unwrap();
        let pcm_in: Vec<i16> = (0..(DEFAULT_AUDIO_FRAME_SAMPLES as usize * 2))
            .map(|i| ((i as i32 * 37) % 16_000 - 8_000) as i16)
            .collect();
        let encoded_audio = adpcm_enc.encode_block(&pcm_in).unwrap();
        let audio_frame = AudioFrame::new(
            AudioCodec::Adpcm,
            DEFAULT_AUDIO_CHANNELS,
            DEFAULT_AUDIO_SAMPLE_RATE,
            DEFAULT_AUDIO_FRAME_SAMPLES,
            7,
            555,
            encoded_audio,
        )
        .unwrap();
        host_chan.send_audio_frame(&audio_frame).unwrap();

        let got_audio = audio_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected decrypted W2U AudioData frame");
        assert_eq!(got_audio, audio_frame);
        let decoded_pcm = ImaAdpcmDecoder::new()
            .decode_block(
                got_audio.header.channels,
                got_audio.header.samples_per_channel as usize,
                &got_audio.payload,
            )
            .unwrap();
        assert_eq!(decoded_pcm.len(), pcm_in.len());
        assert_eq!(decoded_pcm[0], pcm_in[0]);
        assert_eq!(decoded_pcm[1], pcm_in[1]);

        // 5. W2U 0x08 Cauchy RS-FEC + W2U 0x0C FrameTelemetry roundtrip!
        host_chan.set_use_rs_fec(true);
        host_chan.set_fec_ratio_x1000_for_test(200); // 20% Cauchy RS-FEC parity
        let payload2: Vec<u8> = (0..18_000).map(|i| ((i * 19 + 5) % 251) as u8).collect();
        host_chan
            .send_encoded_frame(
                2,
                VideoCodec::Hevc.as_u8(),
                FRAME_FLAG_KEYFRAME | FRAME_FLAG_GAMING_MODE,
                1920,
                1080,
                0,
                &payload2,
            )
            .unwrap();
        let (meta2, got_bytes2) = frame_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected reassembled W2U frame with Cauchy RS-FEC");
        assert_eq!(meta2.frame_seq, 2);
        assert_eq!(got_bytes2, payload2);

        host_chan
            .send_frame_telemetry(w2w_proto::FrameTelemetryPacket {
                frame_seq: 2,
                capture_us: 420,
                encode_us: 1_150,
                host_queue_us: 65,
                enc_bitrate_kbps: 38_500,
            })
            .unwrap();
        let tel_deadline = Instant::now() + Duration::from_secs(1);
        while ctrl_chan.telemetry().host_encode_us != 1_150 && Instant::now() < tel_deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let tel = ctrl_chan.telemetry();
        assert_eq!(tel.host_capture_us, 420);
        assert_eq!(tel.host_encode_us, 1_150);
        assert_eq!(tel.host_queue_us, 65);
        assert_eq!(tel.host_enc_bitrate_kbps, 38_500);

        // 6. Periodic 500ms ProbePing -> ProbePong RTT refresh updates controller telemetry.
        ctrl_chan.update_rtt_us(60_000);
        assert_eq!(ctrl_chan.telemetry().rtt_ms, Some(60));
        let rtt_deadline = Instant::now() + Duration::from_millis(1_500);
        while ctrl_chan.telemetry().rtt_ms.unwrap_or(60) >= 55 && Instant::now() < rtt_deadline {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            ctrl_chan.telemetry().rtt_ms.unwrap_or(60) < 55,
            "expected 500ms periodic ProbePing/ProbePong to refresh localhost RTT below 55ms, got {:?}",
            ctrl_chan.telemetry().rtt_ms
        );

        ctrl_chan.shutdown();
        host_chan.shutdown();
    }
}

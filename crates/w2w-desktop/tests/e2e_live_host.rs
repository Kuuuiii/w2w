//! Live real-device End-to-End smoke test for DirectStream `"WE"` (AES-128-GCM) video + audio.
//!
//! Run manually against a live Host (e.g. Android via `adb forward tcp:47821 tcp:47821` or LAN IP):
//! ```text
//! W2W_E2E_ADDR=127.0.0.1:47821 W2W_E2E_SECONDS=8 W2W_E2E_PLAY_AUDIO=1 \
//!   cargo test -p w2w-desktop --test e2e_live_host -- --ignored --nocapture
//! ```

use std::io::Write;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use w2w_desktop::audio::{windows::WasapiAudioPlayer, AudioPlaybackBackend};
use w2w_desktop::direct_stream::{connect_direct_stream, DirectPacket};
use w2w_proto::{
    AudioCodec, AudioFrame, ControlMessage, ImaAdpcmDecoder, Platform, CODEC_BIT_H264_8_420,
    DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE, LOCAL_CAPABILITIES,
};

const DEFAULT_E2E_ADDR: &str = "127.0.0.1:47821";
const DEFAULT_E2E_SECONDS: u64 = 8;
const AUTH_WAIT_TIMEOUT: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(250);

fn decode_audio_frame_pcm(
    adpcm_dec: &ImaAdpcmDecoder,
    frame: &AudioFrame,
    pcm_buf: &mut Vec<i16>,
) -> Result<usize, String> {
    let channels = frame.header.channels;
    let samples_per_ch = frame.header.samples_per_channel as usize;
    let total_samples = samples_per_ch.saturating_mul(channels as usize);
    if total_samples == 0 || total_samples > 32_768 {
        return Err(format!(
            "invalid audio frame sample count: ch={channels} samples_per_ch={samples_per_ch}"
        ));
    }

    match frame.header.codec {
        AudioCodec::Adpcm => {
            if pcm_buf.len() < total_samples {
                pcm_buf.resize(total_samples, 0);
            }
            adpcm_dec
                .decode_block_into(
                    channels,
                    samples_per_ch,
                    &frame.payload,
                    &mut pcm_buf[..total_samples],
                )
                .map_err(|e| e.to_string())
        }
        AudioCodec::Pcm16 => {
            let needed_bytes = total_samples * 2;
            if frame.payload.len() < needed_bytes {
                return Err(format!(
                    "PCM16 payload truncated: need {needed_bytes}B, got {}B",
                    frame.payload.len()
                ));
            }
            pcm_buf.clear();
            for pair in frame.payload[..needed_bytes].as_chunks::<2>().0 {
                pcm_buf.push(i16::from_le_bytes(*pair));
            }
            Ok(total_samples)
        }
        AudioCodec::Opus => Err("Opus codec is unsupported in live E2E smoke test".into()),
    }
}

#[test]
#[ignore = "requires a live w2w Host (set W2W_E2E_ADDR and approve the WE SAS on the Host)"]
fn live_direct_stream_we_audio_and_video_smoke() {
    let addr_str = std::env::var("W2W_E2E_ADDR").unwrap_or_else(|_| DEFAULT_E2E_ADDR.to_string());
    let addr: SocketAddr = addr_str
        .parse()
        .unwrap_or_else(|e| panic!("invalid W2W_E2E_ADDR '{addr_str}': {e}"));

    let duration_secs: u64 = std::env::var("W2W_E2E_SECONDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_E2E_SECONDS)
        .max(1);

    let play_audio = std::env::var("W2W_E2E_PLAY_AUDIO").as_deref() == Ok("1");
    let require_nonzero_audio =
        std::env::var("W2W_E2E_REQUIRE_NONZERO_AUDIO").as_deref() == Ok("1");

    let mut conn = connect_direct_stream(addr, CONNECT_TIMEOUT, Some(READ_POLL_TIMEOUT))
        .unwrap_or_else(|e| panic!("connect_direct_stream({addr}) failed: {e}"));
    assert!(
        conn.is_encrypted,
        "live E2E test requires strict WE AES-128-GCM encryption (no plaintext fallback)"
    );
    let sas = conn
        .we_sas_code
        .clone()
        .expect("WE handshake must derive a 4-digit SAS");

    eprintln!("[E2E] WE SAS={sas} — approve on Host device");
    let _ = std::io::stderr().flush();

    conn.writer
        .send_control(&ControlMessage::AuthRequest {
            controller_name: "w2w-e2e-live-smoke".into(),
            controller_platform: Platform::current(),
            sas_code: sas.clone(),
            caps: LOCAL_CAPABILITIES,
        })
        .expect("send AuthRequest");

    let auth_deadline = Instant::now() + AUTH_WAIT_TIMEOUT;
    let peer_caps = loop {
        assert!(
            Instant::now() < auth_deadline,
            "timed out after {}s waiting for Host AuthDecision (SAS={sas})",
            AUTH_WAIT_TIMEOUT.as_secs()
        );
        match conn
            .reader
            .read_packet()
            .unwrap_or_else(|e| panic!("read_packet during auth failed: {e}"))
        {
            None => continue,
            Some(DirectPacket::Control(ControlMessage::Ping { seq, sent_ms })) => {
                conn.writer
                    .send_control(&ControlMessage::Pong {
                        seq,
                        echoed_ms: sent_ms,
                    })
                    .expect("send Pong during auth");
            }
            Some(DirectPacket::Control(ControlMessage::AuthDecision {
                accepted,
                reason,
                caps,
            })) => {
                assert!(
                    accepted,
                    "Host rejected live E2E session: {}",
                    reason.unwrap_or_else(|| "no reason provided".into())
                );
                break caps;
            }
            Some(DirectPacket::Control(ControlMessage::Disconnect { reason })) => {
                panic!("Host disconnected before AuthDecision: {reason}");
            }
            Some(_) => {}
        }
    };

    eprintln!(
        "[E2E] Approved (peer_caps=0x{peer_caps:X}); negotiating DisplayCapabilities + AudioConfig + RequestKeyframe"
    );
    let _ = std::io::stderr().flush();

    conn.writer
        .send_control(&ControlMessage::DisplayCapabilities {
            max_width: 1920,
            max_height: 1080,
            max_refresh_hz: 60,
            supports_hevc: false,
            supports_hdr10: false,
            enc_codecs: CODEC_BIT_H264_8_420,
            dec_codecs: CODEC_BIT_H264_8_420,
            hdr10_display: false,
            supports_gdr_enc: false,
            supports_gdr_dec: false,
            gamepad_backend: String::new(),
        })
        .expect("send DisplayCapabilities");

    conn.writer
        .send_control(&ControlMessage::AudioConfig {
            enabled: true,
            sample_rate_hz: DEFAULT_AUDIO_SAMPLE_RATE,
            channels: DEFAULT_AUDIO_CHANNELS,
            codec: AudioCodec::Adpcm,
            frame_duration_ms: 10,
            frame_duration_us: Some(5_000),
        })
        .expect("send AudioConfig");

    conn.writer
        .send_control(&ControlMessage::RequestKeyframe)
        .expect("send RequestKeyframe");

    #[cfg(target_os = "windows")]
    let mut audio_player = if play_audio {
        match WasapiAudioPlayer::new() {
            Ok(player) => {
                eprintln!("[E2E] Windows WASAPI audio playback enabled");
                Some(player)
            }
            Err(err) => {
                eprintln!(
                    "[E2E] Windows WASAPI audio playback unavailable ({err}); continuing decode-only"
                );
                None
            }
        }
    } else {
        None
    };
    #[cfg(not(target_os = "windows"))]
    let _ = play_audio;

    let adpcm_dec = ImaAdpcmDecoder::new();
    let mut pcm_buf: Vec<i16> = Vec::with_capacity(2048);
    #[cfg(target_os = "windows")]
    let mut stereo_buf: Vec<i16> = Vec::with_capacity(2048);

    let mut video_frames: u64 = 0;
    let mut video_bytes: u64 = 0;
    let mut audio_frames: u64 = 0;
    let mut audio_bytes: u64 = 0;
    let mut audio_247b_5ms: u64 = 0;
    let mut audio_487b_10ms: u64 = 0;
    let mut nonzero_audio_frames: u64 = 0;
    let mut max_abs_pcm: u16 = 0;
    let mut audio_decode_errors: u64 = 0;

    let stream_deadline = Instant::now() + Duration::from_secs(duration_secs);
    while Instant::now() < stream_deadline {
        match conn
            .reader
            .read_packet()
            .unwrap_or_else(|e| panic!("read_packet during stream failed: {e}"))
        {
            None => continue,
            Some(DirectPacket::Media(frame)) => {
                video_frames += 1;
                video_bytes += frame.payload.len() as u64;
            }
            Some(DirectPacket::Audio(frame)) => {
                audio_frames += 1;
                let payload_len = frame.payload.len();
                audio_bytes += payload_len as u64;
                if payload_len == 247 {
                    audio_247b_5ms += 1;
                } else if payload_len == 487 {
                    audio_487b_10ms += 1;
                }

                match decode_audio_frame_pcm(&adpcm_dec, &frame, &mut pcm_buf) {
                    Ok(decoded_samples) => {
                        let pcm = &pcm_buf[..decoded_samples];
                        let peak = pcm.iter().fold(0u16, |acc, &s| acc.max(s.unsigned_abs()));
                        if peak > 0 {
                            nonzero_audio_frames += 1;
                        }
                        max_abs_pcm = max_abs_pcm.max(peak);

                        #[cfg(target_os = "windows")]
                        if let Some(player) = audio_player.as_mut() {
                            let play_slice: &[i16] = if frame.header.channels == 1 {
                                stereo_buf.clear();
                                stereo_buf.reserve(pcm.len().saturating_mul(2));
                                for &sample in pcm {
                                    stereo_buf.push(sample);
                                    stereo_buf.push(sample);
                                }
                                &stereo_buf
                            } else {
                                pcm
                            };
                            let _ = player.play_pcm(play_slice);
                        }
                    }
                    Err(err) => {
                        audio_decode_errors += 1;
                        if audio_decode_errors <= 5 {
                            eprintln!(
                                "[E2E] audio decode error #{audio_decode_errors} (seq={}): {err}",
                                frame.header.seq
                            );
                        }
                    }
                }
            }
            Some(DirectPacket::Control(ControlMessage::Ping { seq, sent_ms })) => {
                let _ = conn.writer.send_control(&ControlMessage::Pong {
                    seq,
                    echoed_ms: sent_ms,
                });
            }
            Some(DirectPacket::Control(ControlMessage::Disconnect { reason })) => {
                eprintln!("[E2E] Host ended session early: {reason}");
                break;
            }
            Some(DirectPacket::Control(_)) => {}
        }
    }

    let _ = conn.writer.send_control(&ControlMessage::Disconnect {
        reason: "e2e live smoke complete".into(),
    });
    conn.writer.close();

    let summary = serde_json::json!({
        "addr": addr.to_string(),
        "encrypted_we": conn.is_encrypted,
        "duration_secs": duration_secs,
        "video_frames": video_frames,
        "video_bytes": video_bytes,
        "audio_frames": audio_frames,
        "audio_bytes": audio_bytes,
        "audio_247b_5ms": audio_247b_5ms,
        "audio_487b_10ms": audio_487b_10ms,
        "nonzero_audio_frames": nonzero_audio_frames,
        "max_abs_pcm": max_abs_pcm,
        "audio_decode_errors": audio_decode_errors,
    });
    eprintln!("[E2E] SUMMARY {summary}");
    let _ = std::io::stderr().flush();

    assert!(
        video_frames > 0 && audio_frames > 0,
        "expected both video and audio frames from live Host, got video_frames={video_frames} audio_frames={audio_frames}"
    );
    if require_nonzero_audio {
        assert!(
            max_abs_pcm > 100,
            "W2W_E2E_REQUIRE_NONZERO_AUDIO=1 failed: max_abs_pcm={max_abs_pcm} (expected > 100)"
        );
    }
}

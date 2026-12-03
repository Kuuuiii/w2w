//! Host transport layer: DirectStream 2-thread reader/writer (`"WK"` control > `"WA"` audio > `"W2"` video),
//! WebRTC wrapper, and unified `HostConsentGuard`-checked input injection.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use w2w_core::{HostConsentGuard, W2wRtcSession};
use w2w_proto::{AudioCodec, AudioFrame, ControlMessage, MediaFrame, Platform, VideoCodec};

use crate::direct_stream::{DirectPacket, DirectStreamReader, DirectStreamWriter};
use crate::platform::InputInjector;
use crate::session::network::now_unix_ms;

/// Maximum buffered video frames in the host outbound writer queue (drops stale non-IDR frames).
pub(crate) const HOST_MEDIA_QUEUE_CAPACITY: usize = 2;

/// Maximum buffered audio frames in the host outbound writer queue (40ms @ 5ms/frame; drops oldest).
pub(crate) const HOST_AUDIO_QUEUE_CAPACITY: usize = 8;

/// Events forwarded from the blocking `w2w-host-reader` thread to the Host session worker.
pub(crate) enum HostReaderEvent {
    AuthRequest {
        controller_name: String,
        controller_platform: Platform,
        sas_code: String,
        caps: u32,
    },
    DisplayCapabilities {
        max_width: u16,
        max_height: u16,
        max_refresh_hz: u16,
        supports_hevc: bool,
        supports_hdr10: bool,
    },
    GamingChannelOffer {
        udp_port: u16,
        pubkey_sec1_b64: String,
        preferred_codec: VideoCodec,
        target_fps: u16,
        target_bitrate_kbps: u32,
        gaming_mode: bool,
    },
    GamingModeConfig {
        enabled: bool,
        target_fps: u16,
        target_bitrate_kbps: u32,
        preferred_codec: VideoCodec,
    },
    AudioConfig {
        enabled: bool,
        sample_rate_hz: u16,
        channels: u8,
        codec: AudioCodec,
        frame_duration_ms: u16,
        frame_duration_us: Option<u32>,
    },
    Disconnected(String),
}

struct HostOutboundState {
    controls: VecDeque<ControlMessage>,
    audio: VecDeque<AudioFrame>,
    media: VecDeque<MediaFrame>,
    closed: bool,
}

enum HostOutboundItem {
    Control(ControlMessage),
    Audio(AudioFrame),
    Media(MediaFrame),
}

/// Priority outbound queue for the Host DirectStream writer thread:
/// 1. Control messages (`Pong`, `AuthDecision`, `DisplayInfo`, `Disconnect`) always first.
/// 2. Real-time audio frames (`"WA"`, bounded cap 4, dropping oldest stale audio on backpressure).
/// 3. Video frames (`"W2"`, bounded cap 2, dropping oldest non-IDR delta frame & requesting IDR).
pub(crate) struct HostOutboundQueue {
    state: Mutex<HostOutboundState>,
    cv: Condvar,
    dropped_frames: AtomicU32,
}

impl HostOutboundQueue {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(HostOutboundState {
                controls: VecDeque::new(),
                audio: VecDeque::with_capacity(HOST_AUDIO_QUEUE_CAPACITY),
                media: VecDeque::with_capacity(HOST_MEDIA_QUEUE_CAPACITY),
                closed: false,
            }),
            cv: Condvar::new(),
            dropped_frames: AtomicU32::new(0),
        }
    }

    pub fn push_control(&self, msg: ControlMessage) {
        if let Ok(mut st) = self.state.lock() {
            if !st.closed {
                st.controls.push_back(msg);
                self.cv.notify_one();
            }
        }
    }

    pub fn push_audio(&self, frame: AudioFrame) {
        if let Ok(mut st) = self.state.lock() {
            if st.closed {
                return;
            }
            while st.audio.len() >= HOST_AUDIO_QUEUE_CAPACITY {
                st.audio.pop_front();
            }
            st.audio.push_back(frame);
            self.cv.notify_one();
        }
    }

    pub fn push_media(&self, frame: MediaFrame, keyframe_requested: &AtomicBool) {
        if let Ok(mut st) = self.state.lock() {
            if st.closed {
                return;
            }
            while st.media.len() >= HOST_MEDIA_QUEUE_CAPACITY {
                // Prefer dropping an older non-IDR delta frame over a keyframe.
                if let Some(pos) = st.media.iter().position(|f| !f.header.is_keyframe()) {
                    st.media.remove(pos);
                    keyframe_requested.store(true, Ordering::Release);
                    self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                } else {
                    st.media.pop_front();
                    self.dropped_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            st.media.push_back(frame);
            self.cv.notify_one();
        }
    }

    pub fn take_dropped_count(&self) -> u32 {
        self.dropped_frames.swap(0, Ordering::Relaxed)
    }

    fn pop_next(&self) -> Option<HostOutboundItem> {
        let mut st = self.state.lock().ok()?;
        loop {
            if let Some(ctrl) = st.controls.pop_front() {
                return Some(HostOutboundItem::Control(ctrl));
            }
            if st.closed {
                return None;
            }
            if let Some(audio) = st.audio.pop_front() {
                return Some(HostOutboundItem::Audio(audio));
            }
            if let Some(media) = st.media.pop_front() {
                return Some(HostOutboundItem::Media(media));
            }
            st = self.cv.wait(st).ok()?;
        }
    }

    pub fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            st.audio.clear();
            st.media.clear();
            self.cv.notify_all();
        }
    }
}

pub(crate) struct HostDirectHandle {
    writer: DirectStreamWriter,
    pub outbound: Arc<HostOutboundQueue>,
    pub reader_rx: Receiver<HostReaderEvent>,
    reader_handle: Option<JoinHandle<()>>,
    writer_handle: Option<JoinHandle<()>>,
}

impl HostDirectHandle {
    pub fn shutdown(mut self, disconnect_reason: Option<&str>) {
        if let Some(reason) = disconnect_reason {
            let _ = self.writer.send_control(&ControlMessage::Disconnect {
                reason: reason.to_string(),
            });
        }
        self.outbound.close();
        self.writer.close();
        if let Some(h) = self.reader_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.writer_handle.take() {
            let _ = h.join();
        }
    }
}

pub(crate) enum HostTransport {
    WebRtc(Box<W2wRtcSession>),
    Direct(HostDirectHandle),
}

/// Authorize a remote input control message against [`HostConsentGuard`] and inject it locally.
/// Shared by both DirectStream and WebRTC host paths to eliminate duplicated consent checks.
pub(crate) fn authorize_and_inject_input(
    guard: &Mutex<HostConsentGuard>,
    injector: &Mutex<Option<Box<dyn InputInjector>>>,
    msg: &ControlMessage,
) {
    let authorized = guard
        .lock()
        .map(|g| g.authorize_input_event(msg).is_ok())
        .unwrap_or(false);
    if !authorized {
        return;
    }
    let Ok(mut inj_guard) = injector.lock() else {
        return;
    };
    let Some(inj) = inj_guard.as_mut() else {
        return;
    };
    match *msg {
        ControlMessage::PointerEvent {
            action,
            x_norm,
            y_norm,
            button,
            delta_y,
        } => {
            let _ = inj.inject_pointer(action, x_norm, y_norm, button, delta_y);
        }
        ControlMessage::KeyEvent {
            key_code,
            pressed,
            modifiers,
        } => {
            let _ = inj.inject_key(key_code, pressed, modifiers);
        }
        ControlMessage::AndroidNavAction { action } => {
            let _ = inj.inject_android_nav(action);
        }
        _ => {}
    }
}

pub(crate) fn spawn_host_direct_threads(
    writer: DirectStreamWriter,
    mut reader: DirectStreamReader,
    guard: Arc<Mutex<HostConsentGuard>>,
    injector: Arc<Mutex<Option<Box<dyn InputInjector>>>>,
    keyframe_requested: Arc<AtomicBool>,
) -> HostDirectHandle {
    let outbound = Arc::new(HostOutboundQueue::new());
    let (reader_tx, reader_rx) = mpsc::channel();

    // Immediately send Ping(seq=0) so connecting controllers complete their liveness probe in <2ms!
    outbound.push_control(ControlMessage::Ping {
        seq: 0,
        sent_ms: now_unix_ms(),
    });

    // Dedicated Thread 1: blocking reader dispatching inputs & Pong in <1-2ms.
    let reader_outbound = Arc::clone(&outbound);
    let reader_tx_clone = reader_tx.clone();
    let reader_handle = thread::Builder::new()
        .name("w2w-host-reader".into())
        .spawn(move || {
            let _ = reader.set_read_timeout(None);
            loop {
                match reader.read_packet() {
                    Ok(Some(DirectPacket::Control(msg))) => match msg {
                        ControlMessage::AuthRequest {
                            controller_name,
                            controller_platform,
                            sas_code,
                            caps,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::AuthRequest {
                                controller_name,
                                controller_platform,
                                sas_code,
                                caps,
                            });
                        }
                        ControlMessage::Ping { seq, sent_ms } => {
                            reader_outbound.push_control(ControlMessage::Pong {
                                seq,
                                echoed_ms: sent_ms,
                            });
                        }
                        ControlMessage::RequestKeyframe => {
                            keyframe_requested.store(true, Ordering::Release);
                        }
                        ControlMessage::DisplayCapabilities {
                            max_width,
                            max_height,
                            max_refresh_hz,
                            supports_hevc,
                            supports_hdr10,
                            ..
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::DisplayCapabilities {
                                max_width,
                                max_height,
                                max_refresh_hz,
                                supports_hevc,
                                supports_hdr10,
                            });
                        }
                        ControlMessage::GamingChannelOffer {
                            udp_port,
                            pubkey_sec1_b64,
                            preferred_codec,
                            target_fps,
                            target_bitrate_kbps,
                            gaming_mode,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::GamingChannelOffer {
                                udp_port,
                                pubkey_sec1_b64,
                                preferred_codec,
                                target_fps,
                                target_bitrate_kbps,
                                gaming_mode,
                            });
                        }
                        ControlMessage::GamingModeConfig {
                            enabled,
                            target_fps,
                            target_bitrate_kbps,
                            preferred_codec,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::GamingModeConfig {
                                enabled,
                                target_fps,
                                target_bitrate_kbps,
                                preferred_codec,
                            });
                        }
                        ControlMessage::AudioConfig {
                            enabled,
                            sample_rate_hz,
                            channels,
                            codec,
                            frame_duration_ms,
                            frame_duration_us,
                        } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::AudioConfig {
                                enabled,
                                sample_rate_hz,
                                channels,
                                codec,
                                frame_duration_ms,
                                frame_duration_us,
                            });
                        }
                        ControlMessage::Disconnect { reason } => {
                            let _ = reader_tx_clone.send(HostReaderEvent::Disconnected(format!(
                                "Peer disconnected: {reason}"
                            )));
                            break;
                        }
                        ref input_msg if input_msg.is_input_injection() => {
                            authorize_and_inject_input(&guard, &injector, input_msg);
                        }
                        _ => {}
                    },
                    Ok(Some(DirectPacket::Media(_)))
                    | Ok(Some(DirectPacket::Audio(_)))
                    | Ok(None) => {}
                    Err(e) => {
                        let _ = reader_tx_clone.send(HostReaderEvent::Disconnected(format!(
                            "Direct stream closed: {e}"
                        )));
                        break;
                    }
                }
            }
        })
        .ok();

    // Dedicated Thread 2: strict control -> audio -> video writer thread.
    let writer_clone = writer.clone();
    let writer_outbound = Arc::clone(&outbound);
    let writer_handle = thread::Builder::new()
        .name("w2w-host-writer".into())
        .spawn(move || {
            while let Some(item) = writer_outbound.pop_next() {
                let res = match item {
                    HostOutboundItem::Control(msg) => writer_clone.send_control(&msg),
                    HostOutboundItem::Audio(frame) => writer_clone.send_audio_frame(&frame),
                    HostOutboundItem::Media(frame) => writer_clone.send_media_frame(&frame),
                };
                if let Err(err) = res {
                    let _ = reader_tx.send(HostReaderEvent::Disconnected(format!(
                        "Stream write closed: {err}"
                    )));
                    writer_outbound.close();
                    writer_clone.close();
                    break;
                }
            }
        })
        .ok();

    HostDirectHandle {
        writer,
        outbound,
        reader_rx,
        reader_handle,
        writer_handle,
    }
}

pub(crate) fn send_host_control_ref(
    transport: &mut HostTransport,
    msg: &ControlMessage,
) -> Result<(), String> {
    match transport {
        HostTransport::WebRtc(rtc) => rtc.send_control(msg).map_err(|e| e.to_string()),
        HostTransport::Direct(direct) => {
            direct.outbound.push_control(msg.clone());
            Ok(())
        }
    }
}

pub(crate) fn send_host_control(
    transport: &mut Option<HostTransport>,
    msg: &ControlMessage,
) -> Result<(), String> {
    match transport {
        Some(t) => send_host_control_ref(t, msg),
        None => Err("no active host transport".into()),
    }
}

pub(crate) fn send_host_disconnect(transport: &mut Option<HostTransport>, reason: &str) {
    if let Some(t) = transport.take() {
        match t {
            HostTransport::WebRtc(mut rtc) => {
                let _ = rtc.send_control(&ControlMessage::Disconnect {
                    reason: reason.to_string(),
                });
                rtc.disconnect();
            }
            HostTransport::Direct(direct) => direct.shutdown(Some(reason)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2w_proto::{
        AudioCodec, VideoCodec, DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_FRAME_SAMPLES,
        DEFAULT_AUDIO_SAMPLE_RATE,
    };

    #[test]
    fn host_outbound_queue_prioritizes_control_then_bounded_audio_then_video() {
        let q = HostOutboundQueue::new();
        let kf_req = AtomicBool::new(false);

        let video = MediaFrame::new(VideoCodec::Jpeg, true, 64, 64, 1, 100, vec![1, 2]).unwrap();
        q.push_media(video, &kf_req);

        // Push 10 audio frames -> bounded cap 8 drops oldest 2 (seq 1, 2), retains seq 3..=10.
        for seq in 1..=10u32 {
            let af = AudioFrame::new(
                AudioCodec::Adpcm,
                DEFAULT_AUDIO_CHANNELS,
                DEFAULT_AUDIO_SAMPLE_RATE,
                DEFAULT_AUDIO_FRAME_SAMPLES,
                seq,
                seq * 10,
                vec![0xAA; 8],
            )
            .unwrap();
            q.push_audio(af);
        }

        q.push_control(ControlMessage::Ping {
            seq: 99,
            sent_ms: 1234,
        });

        assert!(matches!(
            q.pop_next(),
            Some(HostOutboundItem::Control(ControlMessage::Ping {
                seq: 99,
                ..
            }))
        ));
        for expected_seq in 3..=10u32 {
            match q.pop_next() {
                Some(HostOutboundItem::Audio(af)) => assert_eq!(af.header.seq, expected_seq),
                _ => panic!("expected audio seq {expected_seq}"),
            }
        }
        assert!(matches!(q.pop_next(), Some(HostOutboundItem::Media(_))));
        q.close();
        assert!(q.pop_next().is_none());
    }
}

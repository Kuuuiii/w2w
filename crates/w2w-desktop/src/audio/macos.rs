//! macOS audio capture & playback adapter (compile-safe stub for `aarch64-apple-darwin`
//! cross-compilation; native ScreenCaptureKit / CoreAudio AudioQueue integration planned).

use w2w_proto::{DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE};

use super::{AudioCaptureBackend, AudioError, AudioPlaybackBackend};

/// macOS system audio loopback capturer adapter.
pub struct MacAudioCapturer;

impl MacAudioCapturer {
    pub fn new() -> Result<Self, AudioError> {
        Err(AudioError::Unavailable(
            "macOS system audio loopback capture requires ScreenCaptureKit audio tap (not yet enabled in this build)".into(),
        ))
    }
}

impl AudioCaptureBackend for MacAudioCapturer {
    fn capture_10ms_pcm(&mut self, _out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        Ok(false)
    }

    fn sample_rate(&self) -> u16 {
        DEFAULT_AUDIO_SAMPLE_RATE
    }

    fn channels(&self) -> u8 {
        DEFAULT_AUDIO_CHANNELS
    }

    fn backend_name(&self) -> &'static str {
        "macos-audio-stub"
    }
}

/// macOS audio playback adapter (safe silent fallback until CoreAudio AudioQueue is wired).
pub struct MacAudioPlayer {
    muted: bool,
}

impl MacAudioPlayer {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self { muted: false })
    }
}

impl AudioPlaybackBackend for MacAudioPlayer {
    fn play_pcm(&mut self, _pcm: &[i16]) -> Result<(), AudioError> {
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn backend_name(&self) -> &'static str {
        "macos-audio-stub"
    }
}

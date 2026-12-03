//! macOS native low-latency system audio capture (ScreenCaptureKit macOS 13+ audio tap)
//! and playback (CoreAudio `AudioUnit` `kAudioUnitSubType_DefaultOutput`, 5ms ring buffer).

use w2w_proto::{DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE};

use super::{
    AudioCaptureBackend, AudioError, AudioPlaybackBackend, AUDIO_10MS_STEREO_SAMPLES,
    AUDIO_5MS_STEREO_SAMPLES,
};

/// macOS system audio loopback capturer backed by ScreenCaptureKit (macOS 13.0+).
pub struct MacAudioCapturer {
    inner: crate::gpu_macos::MacSckAudioCapturer,
}

impl MacAudioCapturer {
    pub fn new() -> Result<Self, AudioError> {
        let inner =
            crate::gpu_macos::MacSckAudioCapturer::new().map_err(AudioError::Unavailable)?;
        Ok(Self { inner })
    }
}

impl AudioCaptureBackend for MacAudioCapturer {
    fn capture_10ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        if out_pcm.len() < AUDIO_10MS_STEREO_SAMPLES {
            return Err(AudioError::IoFailed("output PCM slice too small".into()));
        }
        self.inner
            .read_pcm(&mut out_pcm[..AUDIO_10MS_STEREO_SAMPLES])
            .map_err(AudioError::IoFailed)
    }

    fn capture_5ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        if out_pcm.len() < AUDIO_5MS_STEREO_SAMPLES {
            return Err(AudioError::IoFailed("output PCM slice too small".into()));
        }
        self.inner
            .read_pcm(&mut out_pcm[..AUDIO_5MS_STEREO_SAMPLES])
            .map_err(AudioError::IoFailed)
    }

    fn supports_5ms(&self) -> bool {
        true
    }

    fn sample_rate(&self) -> u16 {
        DEFAULT_AUDIO_SAMPLE_RATE
    }

    fn channels(&self) -> u8 {
        DEFAULT_AUDIO_CHANNELS
    }

    fn backend_name(&self) -> &'static str {
        "macos-screencapturekit-audio"
    }
}

/// macOS low-latency CoreAudio `AudioUnit` (`kAudioUnitSubType_DefaultOutput`) audio player.
pub struct MacAudioPlayer {
    inner: crate::gpu_macos::MacCoreAudioPlayer,
}

impl MacAudioPlayer {
    pub fn new() -> Result<Self, AudioError> {
        let inner = crate::gpu_macos::MacCoreAudioPlayer::new(
            DEFAULT_AUDIO_SAMPLE_RATE as u32,
            DEFAULT_AUDIO_CHANNELS as u32,
        )
        .map_err(AudioError::Unavailable)?;
        Ok(Self { inner })
    }
}

impl AudioPlaybackBackend for MacAudioPlayer {
    fn play_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError> {
        self.inner.write_pcm(pcm).map_err(AudioError::IoFailed)
    }

    fn set_muted(&mut self, muted: bool) {
        self.inner.set_muted(muted);
    }

    fn is_muted(&self) -> bool {
        self.inner.is_muted()
    }

    fn backend_name(&self) -> &'static str {
        "macos-coreaudio-audiounit"
    }
}

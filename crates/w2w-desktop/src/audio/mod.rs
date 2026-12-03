//! Cross-platform real-time low-latency system audio capture and playback subsystem.
//!
//! - **Windows**: Pure-COM WASAPI Loopback capture (`WasapiLoopbackCapturer`) and shared-mode
//!   low-latency playback (`WasapiAudioPlayer`) via `ole32.dll` `CoCreateInstance` (zero `.lib` linking).
//! - **Linux**: Static-musl-compatible PipeWire/PulseAudio `parec`/`pacat` pipe backend.
//! - **macOS**: Compile-safe stub adapter with `NullAudioPlayer` fallback.

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "windows")]
pub mod windows;

use thiserror::Error;
use w2w_proto::{
    DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_FRAME_SAMPLES, DEFAULT_AUDIO_FRAME_SAMPLES_5MS,
    DEFAULT_AUDIO_SAMPLE_RATE,
};

/// Default interleaved `i16` samples per 10ms stereo frame (`480 * 2 = 960`).
pub const AUDIO_10MS_STEREO_SAMPLES: usize =
    (DEFAULT_AUDIO_FRAME_SAMPLES as usize) * (DEFAULT_AUDIO_CHANNELS as usize);

/// Ultra-low-latency interleaved `i16` samples per 5ms stereo frame (`240 * 2 = 480`).
pub const AUDIO_5MS_STEREO_SAMPLES: usize =
    (DEFAULT_AUDIO_FRAME_SAMPLES_5MS as usize) * (DEFAULT_AUDIO_CHANNELS as usize);

/// Audio subsystem errors.
#[derive(Debug, Error)]
pub enum AudioError {
    #[error("audio device unavailable: {0}")]
    Unavailable(String),

    #[error("audio initialization failed: {0}")]
    InitFailed(String),

    #[error("audio stream I/O failed: {0}")]
    IoFailed(String),
}

/// Unified system audio loopback capture trait (48 kHz stereo 16-bit interleaved PCM, 5ms or 10ms frames).
pub trait AudioCaptureBackend: Send {
    /// Capture one 10ms PCM frame (`960` interleaved `i16` samples for 48kHz stereo) into `out_pcm`.
    /// Returns `Ok(true)` if a full frame was written, or `Ok(false)` if insufficient audio is queued yet.
    fn capture_10ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError>;

    /// Capture one 5ms PCM frame (`480` interleaved `i16` samples for 48kHz stereo) into `out_pcm`.
    /// Backends that only support 10ms frames return `Err(AudioError::Unavailable(...))`.
    fn capture_5ms_pcm(&mut self, _out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        Err(AudioError::Unavailable(
            "5ms audio capture not supported by this backend".into(),
        ))
    }

    /// True if this backend natively supports 5ms (`240` samples/ch) low-latency capture frames.
    fn supports_5ms(&self) -> bool {
        false
    }

    fn sample_rate(&self) -> u16;
    fn channels(&self) -> u8;
    fn backend_name(&self) -> &'static str;
}

/// Unified low-latency audio playback trait.
pub trait AudioPlaybackBackend: Send {
    /// Submit interleaved `i16` PCM samples (`48 kHz`, stereo) for immediate playback.
    fn play_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError>;

    fn set_muted(&mut self, muted: bool);
    fn is_muted(&self) -> bool;
    fn backend_name(&self) -> &'static str;
}

/// Safe no-op audio player fallback for headless/CI environments without an audio output endpoint.
#[derive(Debug, Default)]
pub struct NullAudioPlayer {
    muted: bool,
}

impl NullAudioPlayer {
    pub fn new() -> Self {
        Self { muted: false }
    }
}

impl AudioPlaybackBackend for NullAudioPlayer {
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
        "null-audio"
    }
}

/// Create the native system audio loopback capturer for the current desktop OS.
pub fn create_native_audio_capturer() -> Result<Box<dyn AudioCaptureBackend>, AudioError> {
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WasapiLoopbackCapturer::new()?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxPulseAudioCapturer::new()?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacAudioCapturer::new()?))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Err(AudioError::Unavailable(
            "audio capture unsupported on this platform".into(),
        ))
    }
}

/// Create the native low-latency audio playback backend for the current desktop OS.
pub fn create_native_audio_player() -> Result<Box<dyn AudioPlaybackBackend>, AudioError> {
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WasapiAudioPlayer::new()?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxPulseAudioPlayer::new()?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacAudioPlayer::new()?))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Ok(Box::new(NullAudioPlayer::new()))
    }
}

/// Convenience helper returning the default PCM stream format `(sample_rate_hz, channels)`.
pub const fn default_audio_format() -> (u16, u8) {
    (DEFAULT_AUDIO_SAMPLE_RATE, DEFAULT_AUDIO_CHANNELS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_audio_player_tracks_mute_and_accepts_pcm() {
        let mut player = NullAudioPlayer::new();
        assert!(!player.is_muted());
        assert_eq!(player.backend_name(), "null-audio");
        assert_eq!(default_audio_format(), (48_000, 2));
        player.play_pcm(&[0i16; AUDIO_10MS_STEREO_SAMPLES]).unwrap();
        player.set_muted(true);
        assert!(player.is_muted());
    }
}

//! Linux PipeWire / PulseAudio subprocess pipe audio backend (`parec` / `pacat`).
//!
//! Uses zero C library dependencies so `x86_64-unknown-linux-musl` static builds remain 100% pure Rust.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use w2w_proto::{DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE};

use super::{AudioCaptureBackend, AudioError, AudioPlaybackBackend, AUDIO_10MS_STEREO_SAMPLES};

/// Linux PulseAudio / PipeWire loopback capturer via `parec`.
pub struct LinuxPulseAudioCapturer {
    child: Child,
    stdout: ChildStdout,
    byte_buf: Vec<u8>,
}

impl LinuxPulseAudioCapturer {
    pub fn new() -> Result<Self, AudioError> {
        let mut child = Command::new("parec")
            .args([
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=15",
                "--device=@DEFAULT_MONITOR@",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                AudioError::Unavailable(format!(
                    "parec unavailable (install pipewire-pulse or pulseaudio-utils): {e}"
                ))
            })?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AudioError::InitFailed("parec stdout pipe missing".into()))?;

        Ok(Self {
            child,
            stdout,
            byte_buf: vec![0u8; AUDIO_10MS_STEREO_SAMPLES * 2],
        })
    }
}

impl Drop for LinuxPulseAudioCapturer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl AudioCaptureBackend for LinuxPulseAudioCapturer {
    fn capture_10ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        if out_pcm.len() < AUDIO_10MS_STEREO_SAMPLES {
            return Err(AudioError::IoFailed("output PCM slice too small".into()));
        }
        self.stdout
            .read_exact(&mut self.byte_buf)
            .map_err(|e| AudioError::IoFailed(format!("parec read failed: {e}")))?;
        let (pairs, _) = self.byte_buf.as_chunks::<2>();
        for (dst, pair) in out_pcm
            .iter_mut()
            .take(AUDIO_10MS_STEREO_SAMPLES)
            .zip(pairs.iter())
        {
            *dst = i16::from_le_bytes(*pair);
        }
        Ok(true)
    }

    fn sample_rate(&self) -> u16 {
        DEFAULT_AUDIO_SAMPLE_RATE
    }

    fn channels(&self) -> u8 {
        DEFAULT_AUDIO_CHANNELS
    }

    fn backend_name(&self) -> &'static str {
        "linux-parec"
    }
}

/// Linux PulseAudio / PipeWire low-latency playback backend via `pacat`.
pub struct LinuxPulseAudioPlayer {
    child: Child,
    stdin: ChildStdin,
    byte_buf: Vec<u8>,
    muted: bool,
}

impl LinuxPulseAudioPlayer {
    pub fn new() -> Result<Self, AudioError> {
        let mut child = Command::new("pacat")
            .args([
                "--playback",
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=15",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                AudioError::Unavailable(format!(
                    "pacat unavailable (install pipewire-pulse or pulseaudio-utils): {e}"
                ))
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AudioError::InitFailed("pacat stdin pipe missing".into()))?;

        Ok(Self {
            child,
            stdin,
            byte_buf: Vec::with_capacity(AUDIO_10MS_STEREO_SAMPLES * 2),
            muted: false,
        })
    }
}

impl Drop for LinuxPulseAudioPlayer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl AudioPlaybackBackend for LinuxPulseAudioPlayer {
    fn play_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError> {
        if pcm.is_empty() {
            return Ok(());
        }
        self.byte_buf.clear();
        if self.muted {
            self.byte_buf.resize(pcm.len() * 2, 0);
        } else {
            self.byte_buf.reserve(pcm.len() * 2);
            for &s in pcm {
                self.byte_buf.extend_from_slice(&s.to_le_bytes());
            }
        }
        self.stdin
            .write_all(&self.byte_buf)
            .map_err(|e| AudioError::IoFailed(format!("pacat write failed: {e}")))?;
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn backend_name(&self) -> &'static str {
        "linux-pacat"
    }
}

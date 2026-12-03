//! Linux low-latency system audio capture & playback:
//! - **Primary (glibc)**: Runtime `dlopen("libpipewire-0.3.so.0")` 5ms `pw_stream` (`node.latency=240/48000`).
//! - **Fallback (all Linux & musl)**: Low-latency `parec`/`pacat` subprocess pipe (`--latency-msec=8`)
//!   supporting both 5ms and 10ms stereo 48 kHz PCM frames with zero C library linkage.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use w2w_proto::{DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE};

use super::{
    AudioCaptureBackend, AudioError, AudioPlaybackBackend, AUDIO_10MS_STEREO_SAMPLES,
    AUDIO_5MS_STEREO_SAMPLES,
};

struct ParecCapturer {
    child: Child,
    stdout: ChildStdout,
    byte_buf: Vec<u8>,
}

impl ParecCapturer {
    fn new() -> Result<Self, AudioError> {
        let mut child = Command::new("parec")
            .args([
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=8",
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

    fn read_samples(&mut self, out_pcm: &mut [i16], samples: usize) -> Result<bool, AudioError> {
        if out_pcm.len() < samples {
            return Err(AudioError::IoFailed("output PCM slice too small".into()));
        }
        let byte_len = samples * 2;
        if self.byte_buf.len() < byte_len {
            self.byte_buf.resize(byte_len, 0);
        }
        self.stdout
            .read_exact(&mut self.byte_buf[..byte_len])
            .map_err(|e| AudioError::IoFailed(format!("parec read failed: {e}")))?;
        let (pairs, _) = self.byte_buf[..byte_len].as_chunks::<2>();
        for (dst, pair) in out_pcm.iter_mut().take(samples).zip(pairs.iter()) {
            *dst = i16::from_le_bytes(*pair);
        }
        Ok(true)
    }
}

impl Drop for ParecCapturer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum LinuxCaptureInner {
    #[cfg(not(target_env = "musl"))]
    PipeWire(Box<crate::gpu_linux::pipewire::PipeWireAudioCapture>),
    Parec(ParecCapturer),
}

/// Linux system-audio loopback capturer (PipeWire `dlopen` 5ms primary -> `parec` 8ms fallback).
pub struct LinuxPulseAudioCapturer {
    inner: LinuxCaptureInner,
}

impl LinuxPulseAudioCapturer {
    pub fn new() -> Result<Self, AudioError> {
        #[cfg(not(target_env = "musl"))]
        if let Ok(pw) = crate::gpu_linux::pipewire::PipeWireAudioCapture::new() {
            return Ok(Self {
                inner: LinuxCaptureInner::PipeWire(Box::new(pw)),
            });
        }
        Ok(Self {
            inner: LinuxCaptureInner::Parec(ParecCapturer::new()?),
        })
    }
}

impl AudioCaptureBackend for LinuxPulseAudioCapturer {
    fn capture_10ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        if out_pcm.len() < AUDIO_10MS_STEREO_SAMPLES {
            return Err(AudioError::IoFailed("output PCM slice too small".into()));
        }
        match &mut self.inner {
            #[cfg(not(target_env = "musl"))]
            LinuxCaptureInner::PipeWire(pw) => {
                Ok(pw.try_read_pcm(&mut out_pcm[..AUDIO_10MS_STEREO_SAMPLES]))
            }
            LinuxCaptureInner::Parec(parec) => {
                parec.read_samples(out_pcm, AUDIO_10MS_STEREO_SAMPLES)
            }
        }
    }

    fn capture_5ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        if out_pcm.len() < AUDIO_5MS_STEREO_SAMPLES {
            return Err(AudioError::IoFailed(
                "output 5ms PCM slice too small".into(),
            ));
        }
        match &mut self.inner {
            #[cfg(not(target_env = "musl"))]
            LinuxCaptureInner::PipeWire(pw) => {
                Ok(pw.try_read_pcm(&mut out_pcm[..AUDIO_5MS_STEREO_SAMPLES]))
            }
            LinuxCaptureInner::Parec(parec) => {
                parec.read_samples(out_pcm, AUDIO_5MS_STEREO_SAMPLES)
            }
        }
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
        match &self.inner {
            #[cfg(not(target_env = "musl"))]
            LinuxCaptureInner::PipeWire(_) => "linux-pipewire-dlopen",
            LinuxCaptureInner::Parec(_) => "linux-parec",
        }
    }
}

struct PacatPlayer {
    child: Child,
    stdin: ChildStdin,
    byte_buf: Vec<u8>,
}

impl PacatPlayer {
    fn new() -> Result<Self, AudioError> {
        let mut child = Command::new("pacat")
            .args([
                "--playback",
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=8",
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
        })
    }

    fn write_pcm(&mut self, pcm: &[i16], muted: bool) -> Result<(), AudioError> {
        self.byte_buf.clear();
        if muted {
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
}

impl Drop for PacatPlayer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum LinuxPlaybackInner {
    #[cfg(not(target_env = "musl"))]
    PipeWire(Box<crate::gpu_linux::pipewire::PipeWireAudioPlayback>),
    Pacat(PacatPlayer),
}

/// Linux low-latency audio playback backend (PipeWire `dlopen` 5ms primary -> `pacat` 8ms fallback).
pub struct LinuxPulseAudioPlayer {
    inner: LinuxPlaybackInner,
    muted: bool,
    #[cfg(not(target_env = "musl"))]
    silence_buf: Vec<i16>,
}

impl LinuxPulseAudioPlayer {
    pub fn new() -> Result<Self, AudioError> {
        #[cfg(not(target_env = "musl"))]
        if let Ok(pw) = crate::gpu_linux::pipewire::PipeWireAudioPlayback::new() {
            return Ok(Self {
                inner: LinuxPlaybackInner::PipeWire(Box::new(pw)),
                muted: false,
                silence_buf: Vec::new(),
            });
        }
        Ok(Self {
            inner: LinuxPlaybackInner::Pacat(PacatPlayer::new()?),
            muted: false,
            #[cfg(not(target_env = "musl"))]
            silence_buf: Vec::new(),
        })
    }
}

impl AudioPlaybackBackend for LinuxPulseAudioPlayer {
    fn play_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError> {
        if pcm.is_empty() {
            return Ok(());
        }
        match &mut self.inner {
            #[cfg(not(target_env = "musl"))]
            LinuxPlaybackInner::PipeWire(pw) => {
                if self.muted {
                    if self.silence_buf.len() != pcm.len() {
                        self.silence_buf.resize(pcm.len(), 0);
                    }
                    pw.push_pcm(&self.silence_buf);
                } else {
                    pw.push_pcm(pcm);
                }
                Ok(())
            }
            LinuxPlaybackInner::Pacat(pacat) => pacat.write_pcm(pcm, self.muted),
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn backend_name(&self) -> &'static str {
        match &self.inner {
            #[cfg(not(target_env = "musl"))]
            LinuxPlaybackInner::PipeWire(_) => "linux-pipewire-dlopen",
            LinuxPlaybackInner::Pacat(_) => "linux-pacat",
        }
    }
}

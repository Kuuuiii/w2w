//! macOS first-wave hardware acceleration & native audio subsystem
//! (ScreenCaptureKit + VideoToolbox capability probing + CoreAudio `AudioUnit`).
//!
//! Backed by the minimal Objective-C ARC bridge in `bridge.m`, compiled for `arm64`/`x86_64`
//! with `-mmacosx-version-min=12.3` and `-Wl,-weak_framework,ScreenCaptureKit`.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use w2w_proto::{CODEC_BIT_H264_8_420, CODEC_BIT_HEVC_8_420};

use crate::gpu::{HwPipelineCapabilities, HwPipelineProvider};

pub const MAC_CAP_SCK: u32 = 1 << 0;
pub const MAC_CAP_VT_H264_ENC: u32 = 1 << 1;
pub const MAC_CAP_VT_HEVC_ENC: u32 = 1 << 2;
pub const MAC_CAP_VT_H264_DEC: u32 = 1 << 3;
pub const MAC_CAP_VT_HEVC_DEC: u32 = 1 << 4;
pub const MAC_CAP_AUDIO_CAPTURE_13: u32 = 1 << 5;
pub const MAC_CAP_PROCESS_TAP_14_2: u32 = 1 << 6;
pub const MAC_CAP_AUDIO_OUTPUT: u32 = 1 << 7;

extern "C" {
    fn w2w_macos_probe_caps(out_flags: *mut u32);
    fn w2w_macos_display_metrics(out_w: *mut u32, out_h: *mut u32, out_hz: *mut u32);

    fn w2w_macos_sck_create(max_fps: u32, capture_audio: i32) -> *mut c_void;
    fn w2w_macos_sck_copy_latest_rgba(
        handle: *mut c_void,
        last_seq: u64,
        out_buf: *mut u8,
        out_cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
        out_seq: *mut u64,
    ) -> i32;
    fn w2w_macos_sck_destroy(handle: *mut c_void);

    fn w2w_macos_audio_capture_create() -> *mut c_void;
    fn w2w_macos_audio_capture_read(
        handle: *mut c_void,
        out_pcm: *mut i16,
        sample_count: usize,
    ) -> i32;
    fn w2w_macos_audio_capture_destroy(handle: *mut c_void);

    fn w2w_macos_audio_player_create(sample_rate: u32, channels: u32) -> *mut c_void;
    fn w2w_macos_audio_player_write(
        handle: *mut c_void,
        pcm: *const i16,
        sample_count: usize,
    ) -> i32;
    fn w2w_macos_audio_player_set_muted(handle: *mut c_void, muted: i32);
    fn w2w_macos_audio_player_destroy(handle: *mut c_void);
}

/// Probe raw macOS hardware/framework capability bitmask (`MAC_CAP_*`).
pub fn probe_cap_flags() -> u32 {
    let mut flags: u32 = 0;
    // SAFETY: `w2w_macos_probe_caps` writes a single `u32` bitmask into `flags`.
    unsafe { w2w_macos_probe_caps(&mut flags) };
    flags
}

/// Query primary display physical pixel dimensions and refresh rate (supports 120Hz ProMotion).
pub fn display_metrics() -> (u16, u16, u16) {
    let mut w: u32 = 1920;
    let mut h: u32 = 1080;
    let mut hz: u32 = 60;
    // SAFETY: `w2w_macos_display_metrics` writes three `u32` values into stack locals.
    unsafe { w2w_macos_display_metrics(&mut w, &mut h, &mut hz) };
    (
        w.clamp(320, u16::MAX as u32) as u16,
        h.clamp(240, u16::MAX as u32) as u16,
        hz.clamp(24, 480) as u16,
    )
}

/// Compile-time macOS hardware pipeline implementation (ScreenCaptureKit + VideoToolbox).
pub struct MacOsHwPipeline;

impl MacOsHwPipeline {
    /// Probe macOS hardware video & display capabilities (cached once per process, live display metrics).
    pub fn probe_capabilities() -> HwPipelineCapabilities {
        probe_macos_hw_capabilities()
    }
}

impl HwPipelineProvider for MacOsHwPipeline {
    #[inline(always)]
    fn probe_capabilities() -> HwPipelineCapabilities {
        probe_macos_hw_capabilities()
    }
}

/// Probe macOS VideoToolbox / ScreenCaptureKit capabilities + live physical display metrics.
pub fn probe_macos_hw_capabilities() -> HwPipelineCapabilities {
    static CACHED: OnceLock<HwPipelineCapabilities> = OnceLock::new();
    let mut caps = CACHED
        .get_or_init(probe_macos_hw_capabilities_uncached)
        .clone();
    let (w, h, hz) = display_metrics();
    caps.native_width = w;
    caps.native_height = h;
    caps.native_refresh_hz = hz;
    caps
}

fn probe_macos_hw_capabilities_uncached() -> HwPipelineCapabilities {
    let flags = probe_cap_flags();
    let (w, h, hz) = display_metrics();

    let has_sck = (flags & MAC_CAP_SCK) != 0;
    let h264_hw_enc = (flags & MAC_CAP_VT_H264_ENC) != 0;
    let hevc_hw_enc = (flags & MAC_CAP_VT_HEVC_ENC) != 0;
    let h264_hw_dec = (flags & MAC_CAP_VT_H264_DEC) != 0;
    let hevc_hw_dec = (flags & MAC_CAP_VT_HEVC_DEC) != 0;

    let mut enc_codecs = CODEC_BIT_H264_8_420;
    if hevc_hw_enc {
        enc_codecs |= CODEC_BIT_HEVC_8_420;
    }
    let mut dec_codecs = CODEC_BIT_H264_8_420;
    if hevc_hw_dec {
        dec_codecs |= CODEC_BIT_HEVC_8_420;
    }

    let has_vt = h264_hw_enc || hevc_hw_enc || h264_hw_dec || hevc_hw_dec;
    let backend_name = if has_sck && has_vt {
        "macos-sck-videotoolbox"
    } else if has_sck {
        "macos-screencapturekit"
    } else {
        "macos-software-fallback"
    };

    let adapter_name = if has_vt {
        if cfg!(target_arch = "aarch64") {
            "Apple VideoToolbox (Apple Silicon)".to_string()
        } else {
            "Apple VideoToolbox (x86_64)".to_string()
        }
    } else {
        "macOS Software CPU".to_string()
    };

    HwPipelineCapabilities {
        backend_name,
        adapter_name,
        h264_hw_enc,
        hevc_hw_enc,
        av1_hw_enc: false,
        h264_hw_dec,
        hevc_hw_dec,
        av1_hw_dec: false,
        enc_codecs,
        dec_codecs,
        supports_gdr_enc: false,
        supports_gdr_dec: h264_hw_dec || hevc_hw_dec,
        hdr10_display: false,
        zero_copy_capture: false,
        native_width: w,
        native_height: h,
        native_refresh_hz: hz,
    }
}

/// Safe RAII wrapper around a ScreenCaptureKit display stream (`W2wSckSession`).
pub struct MacSckCapturer {
    handle: *mut c_void,
    last_seq: u64,
    scratch: Vec<u8>,
}

// SAFETY: `W2wSckSession` protects all shared frame/audio buffers with `os_unfair_lock`
// and handles stream lifecycle through thread-safe GCD queues.
unsafe impl Send for MacSckCapturer {}

impl MacSckCapturer {
    /// Start a ScreenCaptureKit stream on the primary display at up to `max_fps`.
    pub fn new(max_fps: u32, capture_audio: bool) -> Result<Self, String> {
        let flags = probe_cap_flags();
        if (flags & MAC_CAP_SCK) == 0 {
            return Err("ScreenCaptureKit is unavailable on this macOS version".into());
        }
        // SAFETY: `w2w_macos_sck_create` returns an owned opaque handle or null.
        let handle = unsafe { w2w_macos_sck_create(max_fps, i32::from(capture_audio)) };
        if handle.is_null() {
            return Err(
                "failed to start ScreenCaptureKit stream (check Screen Recording permission)"
                    .into(),
            );
        }
        Ok(Self {
            handle,
            last_seq: 0,
            scratch: Vec::new(),
        })
    }

    /// Copy the latest RGBA8888 frame if newer than the previously returned sequence number.
    ///
    /// When `wait_ms > 0`, briefly polls until a new frame arrives or the timeout expires.
    pub fn copy_latest_rgba(
        &mut self,
        wait_ms: u32,
    ) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let deadline = if wait_ms > 0 {
            Some(Instant::now() + Duration::from_millis(wait_ms as u64))
        } else {
            None
        };

        loop {
            let mut w: u32 = 0;
            let mut h: u32 = 0;
            let mut seq: u64 = 0;

            // SAFETY: `self.handle` is a valid owned handle; `scratch` pointer/capacity are valid.
            let mut rc = unsafe {
                w2w_macos_sck_copy_latest_rgba(
                    self.handle,
                    self.last_seq,
                    self.scratch.as_mut_ptr(),
                    self.scratch.len(),
                    &mut w,
                    &mut h,
                    &mut seq,
                )
            };

            if rc == -2 {
                let need = (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|px| px.checked_mul(4))
                    .ok_or_else(|| "ScreenCaptureKit frame dimensions overflow".to_string())?;
                self.scratch.resize(need, 0);
                // SAFETY: `self.scratch` now has at least `need` writable bytes.
                rc = unsafe {
                    w2w_macos_sck_copy_latest_rgba(
                        self.handle,
                        self.last_seq,
                        self.scratch.as_mut_ptr(),
                        self.scratch.len(),
                        &mut w,
                        &mut h,
                        &mut seq,
                    )
                };
            }

            if rc == 1 {
                let need = (w as usize) * (h as usize) * 4;
                self.last_seq = seq;
                return Ok(Some((w, h, self.scratch[..need].to_vec())));
            }
            if rc < 0 {
                return Err("ScreenCaptureKit stream stopped or failed".into());
            }

            match deadline {
                Some(dl) if Instant::now() < dl => {
                    std::thread::sleep(Duration::from_millis(4));
                }
                _ => return Ok(None),
            }
        }
    }
}

impl Drop for MacSckCapturer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is uniquely owned by `MacSckCapturer`.
            unsafe { w2w_macos_sck_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Safe RAII wrapper around ScreenCaptureKit macOS 13+ system audio capture (48 kHz stereo `i16`).
pub struct MacSckAudioCapturer {
    handle: *mut c_void,
}

// SAFETY: `W2wSckSession` audio ring buffer is protected by `os_unfair_lock`.
unsafe impl Send for MacSckAudioCapturer {}

impl MacSckAudioCapturer {
    /// Start system audio loopback capture via ScreenCaptureKit (requires macOS 13.0+).
    pub fn new() -> Result<Self, String> {
        let flags = probe_cap_flags();
        if (flags & MAC_CAP_AUDIO_CAPTURE_13) == 0 {
            return Err(
                "ScreenCaptureKit system audio capture requires macOS 13.0 or newer".into(),
            );
        }
        // SAFETY: `w2w_macos_audio_capture_create` returns an owned handle or null.
        let handle = unsafe { w2w_macos_audio_capture_create() };
        if handle.is_null() {
            return Err(
                "failed to start ScreenCaptureKit audio capture (check Screen & System Audio Recording permission)"
                    .into(),
            );
        }
        Ok(Self { handle })
    }

    /// Pop exactly `out_pcm.len()` interleaved stereo `i16` samples if available.
    pub fn read_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, String> {
        if out_pcm.is_empty() {
            return Ok(false);
        }
        // SAFETY: `self.handle` is valid and `out_pcm` has `out_pcm.len()` writable `i16` slots.
        let rc = unsafe {
            w2w_macos_audio_capture_read(self.handle, out_pcm.as_mut_ptr(), out_pcm.len())
        };
        match rc {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err("ScreenCaptureKit audio stream stopped or failed".into()),
        }
    }
}

impl Drop for MacSckAudioCapturer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is uniquely owned by `MacSckAudioCapturer`.
            unsafe { w2w_macos_audio_capture_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Safe RAII wrapper around a CoreAudio `AudioUnit` (`kAudioUnitSubType_DefaultOutput`) player.
pub struct MacCoreAudioPlayer {
    handle: *mut c_void,
    muted: bool,
}

// SAFETY: `W2wAudioPlayer` protects its PCM ring buffer with `os_unfair_lock` and mute flag atomically.
unsafe impl Send for MacCoreAudioPlayer {}

impl MacCoreAudioPlayer {
    /// Initialize low-latency (5ms) CoreAudio `AudioUnit` playback at `(sample_rate, channels)`.
    pub fn new(sample_rate: u32, channels: u32) -> Result<Self, String> {
        // SAFETY: `w2w_macos_audio_player_create` returns an owned handle or null if no audio device exists.
        let handle = unsafe { w2w_macos_audio_player_create(sample_rate, channels) };
        if handle.is_null() {
            return Err("CoreAudio default output device unavailable".into());
        }
        Ok(Self {
            handle,
            muted: false,
        })
    }

    /// Enqueue interleaved 16-bit PCM samples into the CoreAudio output ring buffer.
    pub fn write_pcm(&mut self, pcm: &[i16]) -> Result<(), String> {
        if pcm.is_empty() {
            return Ok(());
        }
        // SAFETY: `self.handle` is valid and `pcm` slice pointer/length are valid for the call.
        let rc = unsafe { w2w_macos_audio_player_write(self.handle, pcm.as_ptr(), pcm.len()) };
        if rc == 0 {
            Ok(())
        } else {
            Err("CoreAudio player write failed".into())
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        // SAFETY: `self.handle` is a valid `W2wAudioPlayer` pointer.
        unsafe { w2w_macos_audio_player_set_muted(self.handle, i32::from(muted)) };
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }
}

impl Drop for MacCoreAudioPlayer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is uniquely owned by `MacCoreAudioPlayer`.
            unsafe { w2w_macos_audio_player_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_hw_capability_probe_is_crash_free_in_headless_ci() {
        let caps = probe_macos_hw_capabilities();
        assert!(!caps.backend_name.is_empty());
        assert!(!caps.adapter_name.is_empty());
        assert!(caps.native_width >= 320);
        assert!(caps.native_height >= 240);
        assert!(caps.native_refresh_hz >= 24);
        assert_ne!(caps.enc_codecs & CODEC_BIT_H264_8_420, 0);
        assert_ne!(caps.dec_codecs & CODEC_BIT_H264_8_420, 0);
    }

    #[test]
    fn macos_display_metrics_returns_sane_bounds() {
        let (w, h, hz) = display_metrics();
        assert!(w >= 320);
        assert!(h >= 240);
        assert!((24..=480).contains(&hz));
    }
}

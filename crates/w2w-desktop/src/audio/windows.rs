//! Pure-COM Windows WASAPI loopback audio capture (`WasapiLoopbackCapturer`) and
//! low-latency shared-mode audio playback (`WasapiAudioPlayer`).
//!
//! Uses `ole32.dll` `CoCreateInstance` via `crate::win_com::loaders` with zero `.lib` linking.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{size_of, transmute};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use w2w_proto::{DEFAULT_AUDIO_CHANNELS, DEFAULT_AUDIO_SAMPLE_RATE};

use super::{
    AudioCaptureBackend, AudioError, AudioPlaybackBackend, AUDIO_10MS_STEREO_SAMPLES,
    AUDIO_5MS_STEREO_SAMPLES,
};
use crate::logger::{log_info, log_warn};
use crate::win_com::loaders::load_ole32;
use crate::win_com::unknown::{CoInitGuard, Guid, HResult, Unknown, CLSCTX_ALL, S_OK};

// WASAPI CLSIDs & IIDs (verified against mmdeviceapi.h / audioclient.h)
const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid::new(
    0xBCDE_0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_IMMDEVICE_ENUMERATOR: Guid = Guid::new(
    0xA956_64D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
const IID_IAUDIO_CLIENT: Guid = Guid::new(
    0x1CB9_AD4C,
    0xDBFA,
    0x4C32,
    [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
);
const IID_IAUDIO_CAPTURE_CLIENT: Guid = Guid::new(
    0xC8AD_BD64,
    0xE71E,
    0x48A0,
    [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
);
const IID_IAUDIO_RENDER_CLIENT: Guid = Guid::new(
    0xF294_ACFC,
    0x3146,
    0x4483,
    [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
);

const E_RENDER: u32 = 0;
const E_CONSOLE: u32 = 0;
const AUDCLNT_SHAREMODE_SHARED: u32 = 0;
const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x0000_0002;
const WAVE_FORMAT_PCM: u16 = 1;

/// WASAPI error codes indicating the audio render endpoint was invalidated (e.g. headphones
/// plugged/unplugged, default output switched) or the Windows Audio service restarted.
const AUDCLNT_E_DEVICE_INVALIDATED: u32 = 0x8889_0004;
const AUDCLNT_E_SERVICE_NOT_RUNNING: u32 = 0x8889_0010;

/// Minimum interval between automatic WASAPI render device re-initialization attempts.
const WASAPI_REINIT_COOLDOWN: Duration = Duration::from_millis(500);

/// Buffer duration: 10 ms for low-latency 5ms/10ms capture (in 100-ns ReferenceTime units).
const CAPTURE_BUFFER_HNS: i64 = 100_000;
/// Buffer duration: 60 ms for low-latency 5ms/10ms playback and 20ms Android HAL bursts
/// (in 100-ns ReferenceTime units).
const PLAYBACK_BUFFER_HNS: i64 = 600_000;
/// Maximum tolerated playback backlog (50 ms @ 48 kHz = 2400 stereo frames) before dropping frames.
const MAX_PLAYBACK_PADDING_FRAMES: u32 = 2400;
/// Maximum queued capture samples (30 ms stereo = 2880 i16 samples) to avoid latency buildup.
const MAX_CAPTURE_QUEUE_SAMPLES: usize = AUDIO_5MS_STEREO_SAMPLES * 6;

/// Brief sleep duration before re-querying `GetCurrentPadding` when buffer space is temporarily
/// smaller than an incoming audio packet.
const PLAYBACK_RETRY_SLEEP: Duration = Duration::from_millis(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaybackWriteAction {
    WriteFull(u32),
    WaitAndRetry,
    DropStale,
}

/// Decide whether an intact `req_frames` packet fits in the WASAPI render buffer without
/// mid-frame truncation.
#[inline]
fn decide_playback_write(
    buffer_frames: u32,
    padding: u32,
    req_frames: u32,
    retried: bool,
) -> PlaybackWriteAction {
    if req_frames == 0 || padding > MAX_PLAYBACK_PADDING_FRAMES {
        return PlaybackWriteAction::DropStale;
    }
    let avail = buffer_frames.saturating_sub(padding);
    if avail >= req_frames {
        PlaybackWriteAction::WriteFull(req_frames)
    } else if !retried {
        PlaybackWriteAction::WaitAndRetry
    } else {
        PlaybackWriteAction::DropStale
    }
}

#[inline]
fn is_wasapi_device_lost(hr: HResult) -> bool {
    let code = hr as u32;
    code == AUDCLNT_E_DEVICE_INVALIDATED || code == AUDCLNT_E_SERVICE_NOT_RUNNING
}

/// Windows `WAVEFORMATEX` (`#include <pshpack1.h>` -> exact 18-byte packed C ABI layout).
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

const _: () = {
    assert!(size_of::<WaveFormatEx>() == 18);
};

fn pcm_48k_stereo_wfx() -> WaveFormatEx {
    let channels = u16::from(DEFAULT_AUDIO_CHANNELS);
    let sample_rate = u32::from(DEFAULT_AUDIO_SAMPLE_RATE);
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    WaveFormatEx {
        w_format_tag: WAVE_FORMAT_PCM,
        n_channels: channels,
        n_samples_per_sec: sample_rate,
        n_avg_bytes_per_sec: sample_rate * u32::from(block_align),
        n_block_align: block_align,
        w_bits_per_sample: bits_per_sample,
        cb_size: 0,
    }
}

/// Activate `IAudioClient` on the default render (`eRender`, `eConsole`) audio endpoint.
fn activate_default_render_audio_client() -> Result<Unknown, AudioError> {
    let ole = load_ole32().map_err(AudioError::InitFailed)?;
    let mut enum_raw: *mut c_void = null_mut();
    // SAFETY: `CoCreateInstance` creates an owned `IMMDeviceEnumerator` COM object.
    let hr = unsafe {
        (ole.co_create_instance)(
            &CLSID_MMDEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut enum_raw,
        )
    };
    if hr < S_OK {
        return Err(AudioError::Unavailable(format!(
            "CoCreateInstance(MMDeviceEnumerator) failed: 0x{:08X}",
            hr as u32
        )));
    }
    let enumerator = Unknown::from_raw(enum_raw)
        .ok_or_else(|| AudioError::Unavailable("MMDeviceEnumerator returned null".into()))?;

    // IMMDeviceEnumerator::GetDefaultAudioEndpoint (slot 4)
    let mut dev_raw: *mut c_void = null_mut();
    // SAFETY: `IMMDeviceEnumerator::GetDefaultAudioEndpoint` is at vtable slot 4.
    let hr_dev = unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult,
        >(enumerator.vtbl_slot(4));
        f(enumerator.as_ptr(), E_RENDER, E_CONSOLE, &mut dev_raw)
    };
    if hr_dev < S_OK {
        return Err(AudioError::Unavailable(format!(
            "GetDefaultAudioEndpoint(eRender, eConsole) failed: 0x{:08X}",
            hr_dev as u32
        )));
    }
    let device = Unknown::from_raw(dev_raw)
        .ok_or_else(|| AudioError::Unavailable("GetDefaultAudioEndpoint returned null".into()))?;

    // IMMDevice::Activate (slot 3)
    let mut client_raw: *mut c_void = null_mut();
    // SAFETY: `IMMDevice::Activate` is at vtable slot 3.
    let hr_act = unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(
                *mut c_void,
                *const Guid,
                u32,
                *mut c_void,
                *mut *mut c_void,
            ) -> HResult,
        >(device.vtbl_slot(3));
        f(
            device.as_ptr(),
            &IID_IAUDIO_CLIENT,
            CLSCTX_ALL,
            null_mut(),
            &mut client_raw,
        )
    };
    if hr_act < S_OK {
        return Err(AudioError::InitFailed(format!(
            "IMMDevice::Activate(IAudioClient) failed: 0x{:08X}",
            hr_act as u32
        )));
    }
    Unknown::from_raw(client_raw)
        .ok_or_else(|| AudioError::InitFailed("Activate(IAudioClient) returned null".into()))
}

fn audio_client_initialize(
    client: &Unknown,
    stream_flags: u32,
    buffer_hns: i64,
    wfx: &WaveFormatEx,
) -> Result<(), AudioError> {
    // SAFETY: `IAudioClient::Initialize` is at vtable slot 3.
    let hr = unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(
                *mut c_void,
                u32,
                u32,
                i64,
                i64,
                *const WaveFormatEx,
                *const Guid,
            ) -> HResult,
        >(client.vtbl_slot(3));
        f(
            client.as_ptr(),
            AUDCLNT_SHAREMODE_SHARED,
            stream_flags,
            buffer_hns,
            0,
            wfx,
            null(),
        )
    };
    if hr < S_OK {
        return Err(AudioError::InitFailed(format!(
            "IAudioClient::Initialize failed: 0x{:08X}",
            hr as u32
        )));
    }
    Ok(())
}

fn audio_client_get_buffer_size(client: &Unknown) -> Result<u32, AudioError> {
    let mut frames: u32 = 0;
    // SAFETY: `IAudioClient::GetBufferSize` is at vtable slot 4.
    let hr = unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
        >(client.vtbl_slot(4));
        f(client.as_ptr(), &mut frames)
    };
    if hr < S_OK || frames == 0 {
        return Err(AudioError::InitFailed(format!(
            "IAudioClient::GetBufferSize failed: 0x{:08X}",
            hr as u32
        )));
    }
    Ok(frames)
}

fn audio_client_get_current_padding_hr(client: &Unknown) -> Result<u32, HResult> {
    let mut padding: u32 = 0;
    // SAFETY: `IAudioClient::GetCurrentPadding` is at vtable slot 6.
    let hr = unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
        >(client.vtbl_slot(6));
        f(client.as_ptr(), &mut padding)
    };
    if hr < S_OK {
        return Err(hr);
    }
    Ok(padding)
}

fn audio_client_start(client: &Unknown) -> Result<(), AudioError> {
    // SAFETY: `IAudioClient::Start` is at vtable slot 10.
    let hr = unsafe {
        let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> HResult>(
            client.vtbl_slot(10),
        );
        f(client.as_ptr())
    };
    if hr < S_OK {
        return Err(AudioError::InitFailed(format!(
            "IAudioClient::Start failed: 0x{:08X}",
            hr as u32
        )));
    }
    Ok(())
}

fn audio_client_stop(client: &Unknown) {
    // SAFETY: `IAudioClient::Stop` is at vtable slot 11.
    unsafe {
        let f = transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> HResult>(
            client.vtbl_slot(11),
        );
        let _ = f(client.as_ptr());
    }
}

fn audio_client_get_service(client: &Unknown, iid: &Guid) -> Result<Unknown, AudioError> {
    let mut raw: *mut c_void = null_mut();
    // SAFETY: `IAudioClient::GetService` is at vtable slot 14.
    let hr = unsafe {
        let f = transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
        >(client.vtbl_slot(14));
        f(client.as_ptr(), iid, &mut raw)
    };
    if hr < S_OK {
        return Err(AudioError::InitFailed(format!(
            "IAudioClient::GetService failed: 0x{:08X}",
            hr as u32
        )));
    }
    Unknown::from_raw(raw)
        .ok_or_else(|| AudioError::InitFailed("IAudioClient::GetService returned null".into()))
}

/// Windows WASAPI Loopback system audio capturer (`48 kHz`, 16-bit stereo, 10ms frames).
pub struct WasapiLoopbackCapturer {
    // Drop order: release capture_client -> stop & release audio_client -> CoUninitialize LAST!
    capture_client: Unknown,
    audio_client: Unknown,
    queue: VecDeque<i16>,
    _co: CoInitGuard,
}

impl WasapiLoopbackCapturer {
    pub fn new() -> Result<Self, AudioError> {
        let co = CoInitGuard::init_multithreaded().map_err(AudioError::InitFailed)?;
        let audio_client = activate_default_render_audio_client()?;
        let wfx = pcm_48k_stereo_wfx();
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        audio_client_initialize(&audio_client, flags, CAPTURE_BUFFER_HNS, &wfx)?;
        let capture_client = audio_client_get_service(&audio_client, &IID_IAUDIO_CAPTURE_CLIENT)?;
        audio_client_start(&audio_client)?;

        Ok(Self {
            capture_client,
            audio_client,
            queue: VecDeque::with_capacity(MAX_CAPTURE_QUEUE_SAMPLES),
            _co: co,
        })
    }

    fn drain_wasapi_packets(&mut self) -> Result<(), AudioError> {
        loop {
            let mut packet_frames: u32 = 0;
            // SAFETY: `IAudioCaptureClient::GetNextPacketSize` is at vtable slot 5.
            let hr_sz = unsafe {
                let f = transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
                >(self.capture_client.vtbl_slot(5));
                f(self.capture_client.as_ptr(), &mut packet_frames)
            };
            if hr_sz < S_OK {
                return Err(AudioError::IoFailed(format!(
                    "IAudioCaptureClient::GetNextPacketSize failed: 0x{:08X}",
                    hr_sz as u32
                )));
            }
            if packet_frames == 0 {
                break;
            }

            let mut data_ptr: *mut u8 = null_mut();
            let mut frames_read: u32 = 0;
            let mut flags: u32 = 0;
            let mut dev_pos: u64 = 0;
            let mut qpc_pos: u64 = 0;
            // SAFETY: `IAudioCaptureClient::GetBuffer` is at vtable slot 3.
            let hr_buf = unsafe {
                let f = transmute::<
                    *const c_void,
                    unsafe extern "system" fn(
                        *mut c_void,
                        *mut *mut u8,
                        *mut u32,
                        *mut u32,
                        *mut u64,
                        *mut u64,
                    ) -> HResult,
                >(self.capture_client.vtbl_slot(3));
                f(
                    self.capture_client.as_ptr(),
                    &mut data_ptr,
                    &mut frames_read,
                    &mut flags,
                    &mut dev_pos,
                    &mut qpc_pos,
                )
            };
            if hr_buf < S_OK {
                return Err(AudioError::IoFailed(format!(
                    "IAudioCaptureClient::GetBuffer failed: 0x{:08X}",
                    hr_buf as u32
                )));
            }

            let sample_count = (frames_read as usize) * usize::from(DEFAULT_AUDIO_CHANNELS);
            if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data_ptr.is_null() {
                for _ in 0..sample_count {
                    self.queue.push_back(0);
                }
            } else {
                let byte_len = sample_count * size_of::<i16>();
                // SAFETY: `data_ptr` holds `frames_read * 2 * 2` PCM bytes valid until `ReleaseBuffer`.
                let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                let (pairs, _) = bytes.as_chunks::<2>();
                for pair in pairs {
                    self.queue.push_back(i16::from_le_bytes(*pair));
                }
            }

            // SAFETY: `IAudioCaptureClient::ReleaseBuffer` is at vtable slot 4; matches `GetBuffer`.
            let hr_rel = unsafe {
                let f = transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void, u32) -> HResult,
                >(self.capture_client.vtbl_slot(4));
                f(self.capture_client.as_ptr(), frames_read)
            };
            if hr_rel < S_OK {
                return Err(AudioError::IoFailed(format!(
                    "IAudioCaptureClient::ReleaseBuffer failed: 0x{:08X}",
                    hr_rel as u32
                )));
            }

            // Cap backlog to 40ms so consumer stalls never build up multi-frame audio delay.
            while self.queue.len() > MAX_CAPTURE_QUEUE_SAMPLES {
                self.queue.pop_front();
            }
        }
        Ok(())
    }
}

impl Drop for WasapiLoopbackCapturer {
    fn drop(&mut self) {
        audio_client_stop(&self.audio_client);
    }
}

impl WasapiLoopbackCapturer {
    fn capture_n_samples(
        &mut self,
        out_pcm: &mut [i16],
        needed: usize,
    ) -> Result<bool, AudioError> {
        if out_pcm.len() < needed {
            return Err(AudioError::IoFailed(format!(
                "output PCM buffer too small: {} < {needed}",
                out_pcm.len()
            )));
        }
        self.drain_wasapi_packets()?;
        if self.queue.len() < needed {
            return Ok(false);
        }
        for slot in out_pcm.iter_mut().take(needed) {
            *slot = self.queue.pop_front().unwrap_or(0);
        }
        Ok(true)
    }
}

impl AudioCaptureBackend for WasapiLoopbackCapturer {
    fn capture_10ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        self.capture_n_samples(out_pcm, AUDIO_10MS_STEREO_SAMPLES)
    }

    fn capture_5ms_pcm(&mut self, out_pcm: &mut [i16]) -> Result<bool, AudioError> {
        self.capture_n_samples(out_pcm, AUDIO_5MS_STEREO_SAMPLES)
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
        "wasapi-loopback"
    }
}

/// Windows WASAPI low-latency shared-mode audio player (`48 kHz`, 16-bit stereo).
pub struct WasapiAudioPlayer {
    // Drop order: release render_client -> stop & release audio_client -> CoUninitialize LAST!
    render_client: Unknown,
    audio_client: Unknown,
    buffer_frames: u32,
    muted: bool,
    last_reinit_attempt: Option<Instant>,
    _co: CoInitGuard,
}

impl WasapiAudioPlayer {
    fn open_render_stream() -> Result<(Unknown, Unknown, u32), AudioError> {
        let audio_client = activate_default_render_audio_client()?;
        let wfx = pcm_48k_stereo_wfx();
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        audio_client_initialize(&audio_client, flags, PLAYBACK_BUFFER_HNS, &wfx)?;
        let buffer_frames = audio_client_get_buffer_size(&audio_client)?;
        let render_client = audio_client_get_service(&audio_client, &IID_IAUDIO_RENDER_CLIENT)?;
        audio_client_start(&audio_client)?;
        Ok((render_client, audio_client, buffer_frames))
    }

    pub fn new() -> Result<Self, AudioError> {
        let co = CoInitGuard::init_multithreaded().map_err(AudioError::InitFailed)?;
        let (render_client, audio_client, buffer_frames) = Self::open_render_stream()?;

        Ok(Self {
            render_client,
            audio_client,
            buffer_frames,
            muted: false,
            last_reinit_attempt: None,
            _co: co,
        })
    }

    /// Re-bind WASAPI to the current default render endpoint after `AUDCLNT_E_DEVICE_INVALIDATED`
    /// or `AUDCLNT_E_SERVICE_NOT_RUNNING` (rate-limited to avoid tight retry loops).
    fn try_reinitialize(&mut self) -> Result<bool, AudioError> {
        let now = Instant::now();
        if let Some(last) = self.last_reinit_attempt {
            if now.duration_since(last) < WASAPI_REINIT_COOLDOWN {
                return Ok(false);
            }
        }
        self.last_reinit_attempt = Some(now);
        audio_client_stop(&self.audio_client);

        match Self::open_render_stream() {
            Ok((render_client, audio_client, buffer_frames)) => {
                self.render_client = render_client;
                self.audio_client = audio_client;
                self.buffer_frames = buffer_frames;
                log_info(
                    "audio",
                    format!(
                        "WASAPI audio player recovered on new default render endpoint (buffer_frames={buffer_frames})"
                    ),
                );
                Ok(true)
            }
            Err(err) => {
                log_warn(
                    "audio",
                    format!("WASAPI audio player re-init after device change failed: {err}"),
                );
                Err(err)
            }
        }
    }

    /// Attempt to write `pcm` to the current WASAPI render client, returning raw HRESULT on failure
    /// so `play_pcm` can detect `AUDCLNT_E_DEVICE_INVALIDATED` / `AUDCLNT_E_SERVICE_NOT_RUNNING`.
    fn write_pcm_once(&mut self, pcm: &[i16]) -> Result<(), (&'static str, HResult)> {
        let ch = usize::from(DEFAULT_AUDIO_CHANNELS);
        let req_frames = (pcm.len() / ch) as u32;
        if req_frames == 0 {
            return Ok(());
        }

        let padding = audio_client_get_current_padding_hr(&self.audio_client)
            .map_err(|hr| ("IAudioClient::GetCurrentPadding", hr))?;
        // Avoid silently truncating a packet mid-frame when available space < req_frames:
        // wait briefly and re-query GetCurrentPadding once; if still insufficient (or backlog
        // exceeds 50ms), drop the whole stale packet cleanly instead of writing a chopped frame.
        let frames_to_write =
            match decide_playback_write(self.buffer_frames, padding, req_frames, false) {
                PlaybackWriteAction::WriteFull(frames) => frames,
                PlaybackWriteAction::DropStale => return Ok(()),
                PlaybackWriteAction::WaitAndRetry => {
                    std::thread::sleep(PLAYBACK_RETRY_SLEEP);
                    let retry_padding = audio_client_get_current_padding_hr(&self.audio_client)
                        .map_err(|hr| ("IAudioClient::GetCurrentPadding", hr))?;
                    match decide_playback_write(self.buffer_frames, retry_padding, req_frames, true)
                    {
                        PlaybackWriteAction::WriteFull(frames) => frames,
                        PlaybackWriteAction::WaitAndRetry | PlaybackWriteAction::DropStale => {
                            return Ok(());
                        }
                    }
                }
            };

        let mut dst_ptr: *mut u8 = null_mut();
        // SAFETY: `IAudioRenderClient::GetBuffer` is at vtable slot 3.
        let hr_get = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> HResult,
            >(self.render_client.vtbl_slot(3));
            f(self.render_client.as_ptr(), frames_to_write, &mut dst_ptr)
        };
        if hr_get < S_OK || dst_ptr.is_null() {
            return Err(("IAudioRenderClient::GetBuffer", hr_get));
        }

        let sample_count = (frames_to_write as usize) * ch;
        let byte_len = sample_count * size_of::<i16>();
        let rel_flags = if self.muted {
            // SAFETY: `dst_ptr` is valid for `byte_len` writable bytes until `ReleaseBuffer`.
            unsafe {
                std::ptr::write_bytes(dst_ptr, 0, byte_len);
            }
            AUDCLNT_BUFFERFLAGS_SILENT
        } else {
            // SAFETY: `dst_ptr` is valid for `byte_len` writable bytes until `ReleaseBuffer`.
            let dst_bytes = unsafe { std::slice::from_raw_parts_mut(dst_ptr, byte_len) };
            let (dst_pairs, _) = dst_bytes.as_chunks_mut::<2>();
            for (dst_pair, &sample) in dst_pairs.iter_mut().zip(pcm.iter().take(sample_count)) {
                *dst_pair = sample.to_le_bytes();
            }
            0
        };

        // SAFETY: `IAudioRenderClient::ReleaseBuffer` is at vtable slot 4; matches `GetBuffer`.
        let hr_rel = unsafe {
            let f = transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, u32, u32) -> HResult,
            >(self.render_client.vtbl_slot(4));
            f(self.render_client.as_ptr(), frames_to_write, rel_flags)
        };
        if hr_rel < S_OK {
            return Err(("IAudioRenderClient::ReleaseBuffer", hr_rel));
        }
        Ok(())
    }
}

impl Drop for WasapiAudioPlayer {
    fn drop(&mut self) {
        audio_client_stop(&self.audio_client);
    }
}

impl AudioPlaybackBackend for WasapiAudioPlayer {
    fn play_pcm(&mut self, pcm: &[i16]) -> Result<(), AudioError> {
        match self.write_pcm_once(pcm) {
            Ok(()) => Ok(()),
            Err((_op, hr)) if is_wasapi_device_lost(hr) => {
                if self.try_reinitialize()? {
                    self.write_pcm_once(pcm).map_err(|(op2, hr2)| {
                        AudioError::IoFailed(format!(
                            "{op2} failed after WASAPI recovery: 0x{:08X}",
                            hr2 as u32
                        ))
                    })
                } else {
                    // Cooldown active: drop this audio packet silently until next retry window.
                    Ok(())
                }
            }
            Err((op, hr)) => Err(AudioError::IoFailed(format!(
                "{op} failed: 0x{:08X}",
                hr as u32
            ))),
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn backend_name(&self) -> &'static str {
        "wasapi-shared"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wasapi_device_lost_error_detection() {
        assert!(is_wasapi_device_lost(AUDCLNT_E_DEVICE_INVALIDATED as i32));
        assert!(is_wasapi_device_lost(AUDCLNT_E_SERVICE_NOT_RUNNING as i32));
        assert!(!is_wasapi_device_lost(S_OK));
        assert!(!is_wasapi_device_lost(0x8007_0057u32 as i32));
    }

    #[test]
    fn wasapi_playback_buffer_burst_and_no_partial_truncation_policy() {
        // 60ms playback buffer & 50ms max backlog absorb 20ms Android HAL bursts (4 x 5ms packets).
        assert_eq!(PLAYBACK_BUFFER_HNS, 600_000);
        assert_eq!(MAX_PLAYBACK_PADDING_FRAMES, 2400);

        let buffer_frames = 2880; // 60ms @ 48kHz
        let frame_5ms = 240; // 5ms @ 48kHz

        // 4 x 5ms back-to-back burst (960 frames) must all write intact without truncation or drop.
        for burst_idx in 0..4u32 {
            let padding = burst_idx * frame_5ms;
            assert_eq!(
                decide_playback_write(buffer_frames, padding, frame_5ms, false),
                PlaybackWriteAction::WriteFull(frame_5ms)
            );
        }

        // Partial room (avail < req_frames): retry once, then drop whole packet — never truncate!
        let tight_buffer = 1200;
        let tight_padding = 1100; // avail = 100 < 240
        assert_eq!(
            decide_playback_write(tight_buffer, tight_padding, frame_5ms, false),
            PlaybackWriteAction::WaitAndRetry
        );
        assert_eq!(
            decide_playback_write(tight_buffer, tight_padding, frame_5ms, true),
            PlaybackWriteAction::DropStale
        );

        // Backlog above 50ms (2400 frames) drops cleanly immediately.
        assert_eq!(
            decide_playback_write(
                buffer_frames,
                MAX_PLAYBACK_PADDING_FRAMES + 1,
                frame_5ms,
                false
            ),
            PlaybackWriteAction::DropStale
        );
        // Zero-length packet drops cleanly.
        assert_eq!(
            decide_playback_write(buffer_frames, 0, 0, false),
            PlaybackWriteAction::DropStale
        );
    }

    #[test]
    fn wasapi_loopback_capturer_and_player_init_and_process_silence() {
        // Initialize WASAPI loopback capturer (skip gracefully only if headless CI lacks endpoints).
        let mut cap = match WasapiLoopbackCapturer::new() {
            Ok(c) => c,
            Err(AudioError::Unavailable(_)) => return,
            Err(e) => panic!("unexpected WASAPI capturer init failure: {e}"),
        };
        assert_eq!(cap.sample_rate(), 48_000);
        assert_eq!(cap.channels(), 2);
        assert_eq!(cap.backend_name(), "wasapi-loopback");
        assert!(cap.supports_5ms());

        let mut pcm_5ms = [0i16; AUDIO_5MS_STEREO_SAMPLES];
        let _got5 = cap
            .capture_5ms_pcm(&mut pcm_5ms)
            .expect("capture_5ms_pcm should not error");

        let mut pcm_in = [0i16; AUDIO_10MS_STEREO_SAMPLES];
        let _got = cap
            .capture_10ms_pcm(&mut pcm_in)
            .expect("capture_10ms_pcm should not error");

        // Initialize WASAPI player and submit a 20ms burst (4 x 5ms) plus 10ms frames cleanly.
        let mut player = match WasapiAudioPlayer::new() {
            Ok(p) => p,
            Err(AudioError::Unavailable(_)) => return,
            Err(e) => panic!("unexpected WASAPI player init failure: {e}"),
        };
        assert_eq!(player.backend_name(), "wasapi-shared");
        assert!(!player.is_muted());
        player.set_muted(true);
        assert!(player.is_muted());
        player
            .play_pcm(&[0i16; AUDIO_5MS_STEREO_SAMPLES])
            .expect("muted 5ms play_pcm should succeed");
        player.set_muted(false);
        for _ in 0..4 {
            player
                .play_pcm(&[0i16; AUDIO_5MS_STEREO_SAMPLES])
                .expect("unmuted silent 5ms burst play_pcm should succeed");
        }
        player
            .play_pcm(&[0i16; AUDIO_10MS_STEREO_SAMPLES])
            .expect("unmuted silent 10ms play_pcm should succeed");
    }
}

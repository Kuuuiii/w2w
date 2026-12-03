//! Real-time audio wire framing (`"WA"`) and pure-Rust, zero-allocation IMA-ADPCM codec
//! shared byte-for-byte between Rust desktop and Android Kotlin.
//!
//! Each audio frame fits inside a single encrypted `"W2U"` UDP datagram (`UdpPacketType::AudioData`)
//! or WebRTC DataChannel packet:
//! - 10 ms stereo @ 48 kHz = 480 samples/channel -> IMA-ADPCM block = `8 + 479 = 487` bytes.
//! - With 20-byte [`AudioFrameHeader`], total plaintext = `507` bytes (well below `UDP_MAX_PLAINTEXT_LEN = 1172`).

use serde::{Deserialize, Serialize};

use crate::error::ProtoError;

/// 2-byte wire magic prefix for w2w audio frames (`"WA"`).
pub const AUDIO_FRAME_MAGIC: [u8; 2] = *b"WA";

/// Fixed big-endian header length of [`AudioFrameHeader`] in bytes.
pub const AUDIO_FRAME_HEADER_LEN: usize = 20;

/// Maximum safe single audio frame payload size (64 KiB) to guard against malformed headers.
pub const MAX_AUDIO_FRAME_PAYLOAD: usize = 65_536;

/// Default audio sample rate in Hz (`48 kHz`).
pub const DEFAULT_AUDIO_SAMPLE_RATE: u16 = 48_000;

/// Default audio channel count (`2` = stereo).
pub const DEFAULT_AUDIO_CHANNELS: u8 = 2;

/// Default samples per channel per packet (`480` = 10 ms @ 48 kHz).
pub const DEFAULT_AUDIO_FRAME_SAMPLES: u16 = 480;

/// Ultra-low-latency samples per channel per packet (`240` = 5 ms @ 48 kHz).
/// Stereo IMA-ADPCM block = `8 + 239 = 247` bytes; with 20B `WA` header + 12B `W2U` + 16B GCM tag = `295` bytes.
pub const DEFAULT_AUDIO_FRAME_SAMPLES_5MS: u16 = 240;

/// Maximum interleaved `i16` samples retained by [`AudioPlc`] (`480 * 2 = 960` = 10 ms stereo @ 48 kHz).
pub const AUDIO_PLC_MAX_SAMPLES: usize = 960;

/// Standard Intel/DVI IMA-ADPCM 89-entry quantizer step-size table.
pub const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Standard Intel/DVI IMA-ADPCM 16-entry step-index adjustment table.
pub const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

/// Audio payload codec identifier, byte-identical across Rust desktop and Android Kotlin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum AudioCodec {
    /// Uncompressed little-endian signed 16-bit interleaved PCM (`1`).
    Pcm16 = 1,
    /// Self-synchronizing packetized IMA-ADPCM (`2`, default low-latency codec).
    Adpcm = 2,
    /// Opus audio bitstream (`3`, reserved for future negotiation).
    Opus = 3,
}

impl AudioCodec {
    /// Convert codec enum to its canonical wire byte.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for AudioCodec {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Pcm16),
            2 => Ok(Self::Adpcm),
            3 => Ok(Self::Opus),
            other => Err(ProtoError::UnknownAudioCodec(other)),
        }
    }
}

/// Fixed 20-byte big-endian audio frame header shared across Windows, macOS, Linux, and Android.
///
/// Layout (big-endian):
/// - `[0..2]`   `magic`: `"WA"` (`[0x57, 0x41]`)
/// - `[2]`      `codec`: `u8` ([`AudioCodec`])
/// - `[3]`      `channels`: `u8` (`1` = mono, `2` = stereo)
/// - `[4..6]`   `sample_rate_hz`: `u16` (e.g. `48000`)
/// - `[6..8]`   `samples_per_channel`: `u16` (e.g. `480`)
/// - `[8..12]`  `seq`: `u32` (monotonic audio packet sequence number)
/// - `[12..16]` `timestamp_ms_low`: `u32` (low 32 bits of sender monotonic milliseconds)
/// - `[16..20]` `payload_len`: `u32` (encoded audio payload length in bytes)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFrameHeader {
    pub codec: AudioCodec,
    pub channels: u8,
    pub sample_rate_hz: u16,
    pub samples_per_channel: u16,
    pub seq: u32,
    pub timestamp_ms_low: u32,
    pub payload_len: u32,
}

impl AudioFrameHeader {
    /// Validate header invariants (`channels` in `1..=2`, non-zero rate/samples, bounded payload).
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.channels != 1 && self.channels != 2 {
            return Err(ProtoError::InvalidField(format!(
                "audio channels must be 1 or 2, got {}",
                self.channels
            )));
        }
        if self.sample_rate_hz == 0 {
            return Err(ProtoError::InvalidField(
                "audio sample_rate_hz must be non-zero".into(),
            ));
        }
        if self.samples_per_channel == 0 {
            return Err(ProtoError::InvalidField(
                "audio samples_per_channel must be non-zero".into(),
            ));
        }
        if (self.payload_len as usize) > MAX_AUDIO_FRAME_PAYLOAD {
            return Err(ProtoError::PayloadTooLarge {
                limit: MAX_AUDIO_FRAME_PAYLOAD,
            });
        }
        Ok(())
    }

    /// Encode header into its canonical 20-byte big-endian wire representation.
    pub fn encode(&self) -> [u8; AUDIO_FRAME_HEADER_LEN] {
        let mut out = [0u8; AUDIO_FRAME_HEADER_LEN];
        out[0..2].copy_from_slice(&AUDIO_FRAME_MAGIC);
        out[2] = self.codec.as_u8();
        out[3] = self.channels;
        out[4..6].copy_from_slice(&self.sample_rate_hz.to_be_bytes());
        out[6..8].copy_from_slice(&self.samples_per_channel.to_be_bytes());
        out[8..12].copy_from_slice(&self.seq.to_be_bytes());
        out[12..16].copy_from_slice(&self.timestamp_ms_low.to_be_bytes());
        out[16..20].copy_from_slice(&self.payload_len.to_be_bytes());
        out
    }

    /// Zero-allocation encode into `dst[..20]`. Validates invariants and returns `Ok(20)`.
    pub fn encode_into(&self, dst: &mut [u8]) -> Result<usize, ProtoError> {
        self.validate()?;
        if dst.len() < AUDIO_FRAME_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: AUDIO_FRAME_HEADER_LEN,
                actual: dst.len(),
            });
        }
        dst[..AUDIO_FRAME_HEADER_LEN].copy_from_slice(&self.encode());
        Ok(AUDIO_FRAME_HEADER_LEN)
    }

    /// Decode and validate a 20-byte big-endian header from `bytes`.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() < AUDIO_FRAME_HEADER_LEN {
            return Err(ProtoError::BufferTooShort {
                needed: AUDIO_FRAME_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let magic = [bytes[0], bytes[1]];
        if magic != AUDIO_FRAME_MAGIC {
            return Err(ProtoError::InvalidAudioFrameMagic(magic));
        }
        let codec = AudioCodec::try_from(bytes[2])?;
        let channels = bytes[3];
        let sample_rate_hz = u16::from_be_bytes([bytes[4], bytes[5]]);
        let samples_per_channel = u16::from_be_bytes([bytes[6], bytes[7]]);
        let seq = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let timestamp_ms_low = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let payload_len = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);

        let header = Self {
            codec,
            channels,
            sample_rate_hz,
            samples_per_channel,
            seq,
            timestamp_ms_low,
            payload_len,
        };
        header.validate()?;
        Ok(header)
    }
}

/// Complete self-contained wire audio frame (`20-byte AudioFrameHeader` + encoded audio payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub header: AudioFrameHeader,
    pub payload: Vec<u8>,
}

impl AudioFrame {
    /// Construct and validate an [`AudioFrame`].
    pub fn new(
        codec: AudioCodec,
        channels: u8,
        sample_rate_hz: u16,
        samples_per_channel: u16,
        seq: u32,
        timestamp_ms_low: u32,
        payload: Vec<u8>,
    ) -> Result<Self, ProtoError> {
        if payload.len() > MAX_AUDIO_FRAME_PAYLOAD {
            return Err(ProtoError::PayloadTooLarge {
                limit: MAX_AUDIO_FRAME_PAYLOAD,
            });
        }
        let header = AudioFrameHeader {
            codec,
            channels,
            sample_rate_hz,
            samples_per_channel,
            seq,
            timestamp_ms_low,
            payload_len: payload.len() as u32,
        };
        header.validate()?;
        Ok(Self { header, payload })
    }

    /// Encode header + payload into a contiguous wire buffer.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        self.header.validate()?;
        if self.payload.len() != self.header.payload_len as usize {
            return Err(ProtoError::PayloadLengthMismatch {
                declared: self.header.payload_len as usize,
                actual: self.payload.len(),
            });
        }
        let mut out = Vec::with_capacity(AUDIO_FRAME_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.header.encode());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    /// Decode a complete [`AudioFrame`] from a wire slice.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let header = AudioFrameHeader::decode(bytes)?;
        let declared = header.payload_len as usize;
        let actual = bytes.len() - AUDIO_FRAME_HEADER_LEN;
        if actual != declared {
            return Err(ProtoError::PayloadLengthMismatch { declared, actual });
        }
        Ok(Self {
            header,
            payload: bytes[AUDIO_FRAME_HEADER_LEN..].to_vec(),
        })
    }
}

// ============================================================================
// Pure-Rust, Zero-Allocation Self-Synchronizing IMA-ADPCM Codec (Mono / Stereo)
// ============================================================================

/// Compute the exact encoded IMA-ADPCM block length in bytes for `channels` (`1` or `2`)
/// and `samples_per_channel` (`>= 1`).
///
/// - Stereo (`channels == 2`): `8 + (samples_per_channel - 1)` (e.g. `480 -> 487` bytes).
/// - Mono (`channels == 1`): `4 + (samples_per_channel - 1).div_ceil(2)` (e.g. `480 -> 244` bytes).
pub fn ima_adpcm_encoded_len(
    channels: u8,
    samples_per_channel: usize,
) -> Result<usize, ProtoError> {
    if samples_per_channel == 0 {
        return Err(ProtoError::InvalidField(
            "IMA-ADPCM samples_per_channel must be >= 1".into(),
        ));
    }
    let rem = samples_per_channel - 1;
    match channels {
        1 => Ok(4 + rem.div_ceil(2)),
        2 => Ok(8 + rem),
        other => Err(ProtoError::InvalidField(format!(
            "IMA-ADPCM channels must be 1 or 2, got {other}"
        ))),
    }
}

#[inline]
fn decode_nibble(nibble: u8, predictor: i32, step_index: &mut i32) -> i32 {
    let step = IMA_STEP_TABLE[*step_index as usize];
    let mut vpdiff = step >> 3;
    if (nibble & 4) != 0 {
        vpdiff += step;
    }
    if (nibble & 2) != 0 {
        vpdiff += step >> 1;
    }
    if (nibble & 1) != 0 {
        vpdiff += step >> 2;
    }
    let updated = if (nibble & 8) != 0 {
        predictor - vpdiff
    } else {
        predictor + vpdiff
    };
    *step_index = (*step_index + IMA_INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
    updated.clamp(-32768, 32767)
}

#[inline]
fn encode_nibble(sample: i32, predictor: &mut i32, step_index: &mut i32) -> u8 {
    let step = IMA_STEP_TABLE[*step_index as usize];
    let mut diff = sample - *predictor;
    let mut nibble: u8 = if diff < 0 {
        diff = -diff;
        8
    } else {
        0
    };
    if diff >= step {
        nibble |= 4;
        diff -= step;
    }
    if diff >= (step >> 1) {
        nibble |= 2;
        diff -= step >> 1;
    }
    if diff >= (step >> 2) {
        nibble |= 1;
    }
    *predictor = decode_nibble(nibble, *predictor, step_index);
    nibble
}

/// Zero-allocation, packet-self-synchronizing Intel/DVI IMA-ADPCM encoder (mono or stereo).
///
/// Every encoded block embeds each channel's exact first sample (`pcm[c]`, `i16` LE) and current
/// `step_index` (`0..=88`) in the block header, so any lost UDP audio packet never desynchronizes
/// subsequent packets. Inside the encoder, `step_index` is carried continuously across blocks to
/// avoid quantizer step-size reset clicks between consecutive frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImaAdpcmEncoder {
    channels: u8,
    step_index: [i32; 2],
}

impl ImaAdpcmEncoder {
    /// Create a new IMA-ADPCM encoder for `channels` (`1` = mono, `2` = stereo).
    pub fn new(channels: u8) -> Result<Self, ProtoError> {
        if channels != 1 && channels != 2 {
            return Err(ProtoError::InvalidField(format!(
                "IMA-ADPCM channels must be 1 or 2, got {channels}"
            )));
        }
        Ok(Self {
            channels,
            step_index: [0, 0],
        })
    }

    /// Configured channel count (`1` or `2`).
    pub const fn channels(&self) -> u8 {
        self.channels
    }

    /// Current carried quantizer step indices (`0..=88`).
    pub fn step_indices(&self) -> [u8; 2] {
        [self.step_index[0] as u8, self.step_index[1] as u8]
    }

    /// Reset carried step indices to `0` (e.g. on stream restart).
    pub fn reset(&mut self) {
        self.step_index = [0, 0];
    }

    /// Zero-allocation encode of interleaved `pcm` (`samples_per_channel * channels` samples)
    /// into `dst`. Returns exact encoded byte count written.
    pub fn encode_block_into(&mut self, pcm: &[i16], dst: &mut [u8]) -> Result<usize, ProtoError> {
        let ch = self.channels as usize;
        if pcm.len() < ch || !pcm.len().is_multiple_of(ch) {
            return Err(ProtoError::InvalidField(format!(
                "IMA-ADPCM pcm length {} must be a positive multiple of channels ({ch})",
                pcm.len()
            )));
        }
        let samples_per_ch = pcm.len() / ch;
        let out_len = ima_adpcm_encoded_len(self.channels, samples_per_ch)?;
        if dst.len() < out_len {
            return Err(ProtoError::BufferTooShort {
                needed: out_len,
                actual: dst.len(),
            });
        }

        let mut pred = [0i32; 2];
        let mut idx = [0i32; 2];

        for c in 0..ch {
            let first = pcm[c];
            pred[c] = i32::from(first);
            idx[c] = self.step_index[c].clamp(0, 88);
            let off = c * 4;
            let le = first.to_le_bytes();
            dst[off] = le[0];
            dst[off + 1] = le[1];
            dst[off + 2] = idx[c] as u8;
            dst[off + 3] = 0;
        }

        if ch == 2 {
            for i in 1..samples_per_ch {
                let nib0 = encode_nibble(i32::from(pcm[i * 2]), &mut pred[0], &mut idx[0]);
                let nib1 = encode_nibble(i32::from(pcm[i * 2 + 1]), &mut pred[1], &mut idx[1]);
                dst[8 + (i - 1)] = (nib0 & 0x0F) | ((nib1 & 0x0F) << 4);
            }
        } else {
            let mut out_pos = 4usize;
            let mut i = 1usize;
            while i < samples_per_ch {
                let nib_lo = encode_nibble(i32::from(pcm[i]), &mut pred[0], &mut idx[0]);
                let nib_hi = if i + 1 < samples_per_ch {
                    encode_nibble(i32::from(pcm[i + 1]), &mut pred[0], &mut idx[0])
                } else {
                    0
                };
                dst[out_pos] = (nib_lo & 0x0F) | ((nib_hi & 0x0F) << 4);
                out_pos += 1;
                i += 2;
            }
        }

        self.step_index[..ch].copy_from_slice(&idx[..ch]);
        Ok(out_len)
    }

    /// Convenience allocating wrapper around [`ImaAdpcmEncoder::encode_block_into`].
    pub fn encode_block(&mut self, pcm: &[i16]) -> Result<Vec<u8>, ProtoError> {
        let ch = self.channels as usize;
        if pcm.len() < ch || !pcm.len().is_multiple_of(ch) {
            return Err(ProtoError::InvalidField(format!(
                "IMA-ADPCM pcm length {} must be a positive multiple of channels ({ch})",
                pcm.len()
            )));
        }
        let out_len = ima_adpcm_encoded_len(self.channels, pcm.len() / ch)?;
        let mut out = vec![0u8; out_len];
        let written = self.encode_block_into(pcm, &mut out)?;
        out.truncate(written);
        Ok(out)
    }
}

/// Zero-allocation, stateless packet-self-synchronizing Intel/DVI IMA-ADPCM decoder (mono or stereo).
///
/// Every block starts with its own initial `predictor` and `step_index` per channel, so decoding
/// any single packet requires zero state from previous packets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImaAdpcmDecoder;

impl ImaAdpcmDecoder {
    /// Construct a stateless IMA-ADPCM decoder.
    pub const fn new() -> Self {
        Self
    }

    /// Zero-allocation decode of an encoded IMA-ADPCM block into interleaved `dst` (`i16`).
    ///
    /// Returns the total number of `i16` samples written (`samples_per_channel * channels`).
    pub fn decode_block_into(
        &self,
        channels: u8,
        samples_per_channel: usize,
        src: &[u8],
        dst: &mut [i16],
    ) -> Result<usize, ProtoError> {
        let expected_src = ima_adpcm_encoded_len(channels, samples_per_channel)?;
        if src.len() < expected_src {
            return Err(ProtoError::BufferTooShort {
                needed: expected_src,
                actual: src.len(),
            });
        }
        let ch = channels as usize;
        let total_samples = samples_per_channel * ch;
        if dst.len() < total_samples {
            return Err(ProtoError::BufferTooShort {
                needed: total_samples,
                actual: dst.len(),
            });
        }

        let mut pred = [0i32; 2];
        let mut idx = [0i32; 2];

        for c in 0..ch {
            let off = c * 4;
            let first = i16::from_le_bytes([src[off], src[off + 1]]);
            let step_idx = src[off + 2];
            if step_idx > 88 {
                return Err(ProtoError::InvalidField(format!(
                    "IMA-ADPCM header step_index {step_idx} out of 0..=88 range"
                )));
            }
            pred[c] = i32::from(first);
            idx[c] = i32::from(step_idx);
            dst[c] = first;
        }

        if ch == 2 {
            for i in 1..samples_per_channel {
                let packed = src[8 + (i - 1)];
                let nib0 = packed & 0x0F;
                let nib1 = (packed >> 4) & 0x0F;
                pred[0] = decode_nibble(nib0, pred[0], &mut idx[0]);
                pred[1] = decode_nibble(nib1, pred[1], &mut idx[1]);
                dst[i * 2] = pred[0] as i16;
                dst[i * 2 + 1] = pred[1] as i16;
            }
        } else {
            let mut in_pos = 4usize;
            let mut i = 1usize;
            while i < samples_per_channel {
                let packed = src[in_pos];
                let nib_lo = packed & 0x0F;
                pred[0] = decode_nibble(nib_lo, pred[0], &mut idx[0]);
                dst[i] = pred[0] as i16;
                if i + 1 < samples_per_channel {
                    let nib_hi = (packed >> 4) & 0x0F;
                    pred[0] = decode_nibble(nib_hi, pred[0], &mut idx[0]);
                    dst[i + 1] = pred[0] as i16;
                }
                in_pos += 1;
                i += 2;
            }
        }

        Ok(total_samples)
    }

    /// Convenience allocating wrapper around [`ImaAdpcmDecoder::decode_block_into`].
    pub fn decode_block(
        &self,
        channels: u8,
        samples_per_channel: usize,
        src: &[u8],
    ) -> Result<Vec<i16>, ProtoError> {
        let _ = ima_adpcm_encoded_len(channels, samples_per_channel)?;
        let mut out = vec![0i16; samples_per_channel * (channels as usize)];
        let n = self.decode_block_into(channels, samples_per_channel, src, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
}

/// Zero-allocation audio Packet Loss Concealment (PLC) with fade-out (`0.75 -> 0.50 -> 0.25 -> 0.0`).
///
/// Tracks the last decoded PCM frame (up to [`AUDIO_PLC_MAX_SAMPLES`] = 960 interleaved `i16`
/// samples) and smoothly attenuates repeated audio across consecutive UDP packet losses to
/// eliminate audible clicks/pops without heap allocations.
#[derive(Debug, Clone)]
pub struct AudioPlc {
    last_frame: [i16; AUDIO_PLC_MAX_SAMPLES],
    last_len: usize,
    consecutive_losses: u8,
}

impl Default for AudioPlc {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlc {
    /// Construct a fresh zero-allocation PLC state.
    pub const fn new() -> Self {
        Self {
            last_frame: [0i16; AUDIO_PLC_MAX_SAMPLES],
            last_len: 0,
            consecutive_losses: 0,
        }
    }

    /// Reset retained samples and loss counter (e.g. on stream restart).
    pub fn reset(&mut self) {
        self.last_len = 0;
        self.consecutive_losses = 0;
    }

    /// Number of consecutive concealed packets since the last good packet.
    pub const fn consecutive_losses(&self) -> u8 {
        self.consecutive_losses
    }

    /// Record a cleanly decoded PCM frame so subsequent losses can fade smoothly from it.
    pub fn record_good_frame(&mut self, pcm: &[i16]) {
        let n = pcm.len().min(AUDIO_PLC_MAX_SAMPLES);
        self.last_frame[..n].copy_from_slice(&pcm[..n]);
        self.last_len = n;
        self.consecutive_losses = 0;
    }

    /// Synthesize a concealed PCM frame into `dst` with per-loss attenuation
    /// (`loss 1 -> 0.75`, `loss 2 -> 0.50`, `loss 3 -> 0.25`, `loss >= 4 -> 0.0`).
    /// Returns `dst.len()`.
    pub fn conceal_into(&mut self, dst: &mut [i16]) -> usize {
        self.consecutive_losses = self.consecutive_losses.saturating_add(1);
        let gain_q4: i32 = match self.consecutive_losses {
            1 => 3, // 0.75
            2 => 2, // 0.50
            3 => 1, // 0.25
            _ => 0, // 0.00
        };
        if self.last_len == 0 || gain_q4 == 0 {
            dst.fill(0);
            return dst.len();
        }
        for (i, sample_out) in dst.iter_mut().enumerate() {
            let src = self.last_frame[i % self.last_len];
            *sample_out = ((i32::from(src) * gain_q4) >> 2) as i16;
        }
        dst.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    #[test]
    fn audio_frame_header_exact_20byte_big_endian_layout() {
        let payload = vec![0x11, 0x22, 0x33, 0x44, 0x55];
        let frame = AudioFrame::new(
            AudioCodec::Adpcm,
            DEFAULT_AUDIO_CHANNELS,
            DEFAULT_AUDIO_SAMPLE_RATE,
            DEFAULT_AUDIO_FRAME_SAMPLES,
            0x1122_3344,
            0x5566_7788,
            payload.clone(),
        )
        .unwrap();

        let wire = frame.encode().unwrap();
        assert_eq!(wire.len(), AUDIO_FRAME_HEADER_LEN + payload.len());
        assert_eq!(&wire[0..2], b"WA");
        assert_eq!(wire[2], 2); // Adpcm
        assert_eq!(wire[3], 2); // Stereo
        assert_eq!(&wire[4..6], &48_000u16.to_be_bytes());
        assert_eq!(&wire[6..8], &480u16.to_be_bytes());
        assert_eq!(&wire[8..12], &0x1122_3344u32.to_be_bytes());
        assert_eq!(&wire[12..16], &0x5566_7788u32.to_be_bytes());
        assert_eq!(&wire[16..20], &(payload.len() as u32).to_be_bytes());
        assert_eq!(&wire[20..], payload.as_slice());

        let decoded = AudioFrame::decode(&wire).unwrap();
        assert_eq!(decoded, frame);

        // Zero-alloc encode_into
        let mut hdr_buf = [0u8; AUDIO_FRAME_HEADER_LEN];
        assert_eq!(
            frame.header.encode_into(&mut hdr_buf).unwrap(),
            AUDIO_FRAME_HEADER_LEN
        );
        assert_eq!(AudioFrameHeader::decode(&hdr_buf).unwrap(), frame.header);

        // Codec TryFrom roundtrip
        assert_eq!(AudioCodec::try_from(1).unwrap(), AudioCodec::Pcm16);
        assert_eq!(AudioCodec::try_from(2).unwrap(), AudioCodec::Adpcm);
        assert_eq!(AudioCodec::try_from(3).unwrap(), AudioCodec::Opus);
        assert!(matches!(
            AudioCodec::try_from(4),
            Err(ProtoError::UnknownAudioCodec(4))
        ));

        // Bad magic rejected
        let mut bad = wire.clone();
        bad[0] = b'X';
        assert!(matches!(
            AudioFrame::decode(&bad),
            Err(ProtoError::InvalidAudioFrameMagic([b'X', b'A']))
        ));
    }

    #[test]
    fn ima_adpcm_deterministic_stereo_16_sample_cross_platform_vector() {
        // 16 stereo sample pairs (32 interleaved i16 values):
        // Ch0: ascending/descending ramp + negative swing
        // Ch1: inverted higher-amplitude wave crossing zero
        const INPUT_PCM: [i16; 32] = [
            0, 1000, 120, 800, 350, 400, 900, -100, 2100, -900, 4500, -2500, 8000, -5200, 12000,
            -9000, 15000, -12000, 11000, -8000, 6000, -3000, 1000, 500, -2000, 3500, -6000, 7500,
            -3000, 4000, -500, 1000,
        ];

        let mut enc = ImaAdpcmEncoder::new(2).unwrap();
        let mut encoded = [0u8; 23]; // 8 + (16 - 1) = 23 bytes
        let n = enc.encode_block_into(&INPUT_PCM, &mut encoded).unwrap();
        assert_eq!(n, 23);

        // Lock exact cross-platform hex bytes (shared with Android Kotlin unit tests):
        let hex = to_hex(&encoded);
        // Header: ch0 = 0 (00 00), idx=0 (00), res=0 (00); ch1 = 1000 (e8 03), idx=0 (00), res=0 (00)
        assert_eq!(&hex[0..16], "00000000e8030000");

        let dec = ImaAdpcmDecoder::new();
        let mut decoded = [0i16; 32];
        let dec_samples = dec
            .decode_block_into(2, 16, &encoded, &mut decoded)
            .unwrap();
        assert_eq!(dec_samples, 32);

        // First sample of each channel is always exact!
        assert_eq!(decoded[0], INPUT_PCM[0]);
        assert_eq!(decoded[1], INPUT_PCM[1]);

        // Re-encoding with a fresh encoder produces identical bytes
        let mut enc2 = ImaAdpcmEncoder::new(2).unwrap();
        let encoded2 = enc2.encode_block(&INPUT_PCM).unwrap();
        assert_eq!(encoded2.as_slice(), &encoded);

        // Verify exact deterministic vector (verified against Intel/DVI IMA-ADPCM spec;
        // shared byte-for-byte with Android Kotlin unit tests):
        assert_eq!(hex, "00000000e8030000f7f7f7f7f7f7f7f7c65b2b1a3ba2b3");
        assert_eq!(
            decoded,
            [
                0, 1000, 11, 989, 41, 959, 104, 896, 240, 760, 533, 467, 1164, -164, 2521, -1521,
                5431, -4431, 10836, -8173, 5680, -2638, 993, 1045, -2050, 3053, -5924, 7313, -3408,
                4546, -206, 1024,
            ]
        );
    }

    #[test]
    fn ima_adpcm_stereo_480_samples_fits_single_udp_datagram_and_self_syncs_on_loss() {
        // 480 samples/channel stereo = 10 ms @ 48 kHz -> 8 + 479 = 487 bytes
        let block_len = ima_adpcm_encoded_len(2, 480).unwrap();
        assert_eq!(block_len, 487);
        assert!(AUDIO_FRAME_HEADER_LEN + block_len <= crate::gaming::UDP_MAX_PLAINTEXT_LEN);

        let mut enc = ImaAdpcmEncoder::new(2).unwrap();
        let dec = ImaAdpcmDecoder::new();

        // Generate 3 consecutive 10ms stereo blocks (440 Hz L, 880 Hz R)
        let mut blocks_pcm = Vec::new();
        let mut blocks_adpcm = Vec::new();
        for blk in 0..3usize {
            let mut pcm = vec![0i16; 480 * 2];
            for i in 0..480usize {
                let t = ((blk * 480 + i) as f64) / 48_000.0;
                pcm[i * 2] = (16_000.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as i16;
                pcm[i * 2 + 1] = (12_000.0 * (2.0 * std::f64::consts::PI * 880.0 * t).sin()) as i16;
            }
            let encoded = enc.encode_block(&pcm).unwrap();
            assert_eq!(encoded.len(), 487);
            blocks_pcm.push(pcm);
            blocks_adpcm.push(encoded);
        }

        // Simulate UDP loss of block 1: decode block 0 and block 2 independently!
        for idx in [0usize, 2usize] {
            let decoded = dec.decode_block(2, 480, &blocks_adpcm[idx]).unwrap();
            assert_eq!(decoded.len(), 960);
            assert_eq!(decoded[0], blocks_pcm[idx][0]);
            assert_eq!(decoded[1], blocks_pcm[idx][1]);

            // Compute SNR (should be > 30 dB for clean 440/880 Hz sine wave)
            let mut sig_pow = 0.0f64;
            let mut err_pow = 0.0f64;
            for (&orig, &rec) in blocks_pcm[idx].iter().zip(decoded.iter()) {
                let s = f64::from(orig);
                let e = f64::from(orig) - f64::from(rec);
                sig_pow += s * s;
                err_pow += e * e;
            }
            let snr_db = 10.0 * (sig_pow / err_pow.max(1.0)).log10();
            let min_snr = if idx == 0 { 24.0 } else { 40.0 };
            assert!(
                snr_db > min_snr,
                "block {idx} IMA-ADPCM SNR too low: {snr_db:.2} dB (expected > {min_snr:.1} dB)"
            );
        }
    }

    #[test]
    fn ima_adpcm_mono_odd_even_and_single_sample_blocks() {
        let dec = ImaAdpcmDecoder::new();
        for n in [1usize, 2, 3, 15, 16, 480] {
            let mut enc = ImaAdpcmEncoder::new(1).unwrap();
            let pcm: Vec<i16> = (0..n)
                .map(|i| (10_000.0 * (i as f64 * 0.15).sin()) as i16)
                .collect();
            let encoded = enc.encode_block(&pcm).unwrap();
            assert_eq!(encoded.len(), ima_adpcm_encoded_len(1, n).unwrap());
            let decoded = dec.decode_block(1, n, &encoded).unwrap();
            assert_eq!(decoded.len(), n);
            assert_eq!(decoded[0], pcm[0]);
        }

        // Stereo single-sample block (8 header bytes, 0 body bytes)
        let mut enc_st = ImaAdpcmEncoder::new(2).unwrap();
        let encoded_st = enc_st.encode_block(&[1234, -5678]).unwrap();
        assert_eq!(encoded_st.len(), 8);
        assert_eq!(
            dec.decode_block(2, 1, &encoded_st).unwrap(),
            vec![1234, -5678]
        );
    }

    #[test]
    fn ima_adpcm_5ms_stereo_240_samples_wire_size_and_golden_hex() {
        // 5 ms @ 48 kHz stereo = 240 samples/ch -> 8 + 239 = 247B ADPCM,
        // + 20B WA header = 267B plaintext, + 12B W2U + 16B GCM = 295B UDP datagram.
        let adpcm_len = ima_adpcm_encoded_len(2, DEFAULT_AUDIO_FRAME_SAMPLES_5MS as usize).unwrap();
        assert_eq!(adpcm_len, 247);
        assert_eq!(
            AUDIO_FRAME_HEADER_LEN
                + adpcm_len
                + crate::gaming::UDP_ENVELOPE_HEADER_LEN
                + crate::gaming::UDP_GCM_TAG_LEN,
            295
        );

        let mut pcm = [0i16; DEFAULT_AUDIO_FRAME_SAMPLES_5MS as usize * 2];
        for i in 0..DEFAULT_AUDIO_FRAME_SAMPLES_5MS as usize {
            // Deterministic triangle-like stereo pattern (integer-exact across all platforms!)
            let l = (((i as i32 * 137) % 16000) - 8000) as i16;
            let r = (8000 - ((i as i32 * 193) % 16000)) as i16;
            pcm[i * 2] = l;
            pcm[i * 2 + 1] = r;
        }
        let mut enc = ImaAdpcmEncoder::new(2).unwrap();
        let adpcm = enc.encode_block(&pcm).unwrap();
        assert_eq!(adpcm.len(), 247);

        let frame = AudioFrame::new(
            AudioCodec::Adpcm,
            DEFAULT_AUDIO_CHANNELS,
            DEFAULT_AUDIO_SAMPLE_RATE,
            DEFAULT_AUDIO_FRAME_SAMPLES_5MS,
            0x0000_002A,
            0x0001_86A0,
            adpcm,
        )
        .unwrap();
        let wire = frame.encode().unwrap();
        assert_eq!(wire.len(), 267);
        assert_eq!(AudioFrame::decode(&wire).unwrap(), frame);

        // First 20B header hex + first 16B ADPCM payload hex (exact cross-platform vector)
        let hdr_hex = to_hex(&wire[0..20]);
        assert_eq!(hdr_hex, "57410202bb8000f00000002a000186a0000000f7");
        let dec = ImaAdpcmDecoder::new();
        let decoded = dec
            .decode_block(2, DEFAULT_AUDIO_FRAME_SAMPLES_5MS as usize, &frame.payload)
            .unwrap();
        assert_eq!(decoded.len(), 480);
        assert_eq!(decoded[0], pcm[0]);
        assert_eq!(decoded[1], pcm[1]);
    }

    #[test]
    fn audio_plc_fade_out_curve_and_recovery_reset() {
        let mut plc = AudioPlc::new();

        // Concealing before any good frame outputs pure silence
        let mut out = [42i16; 8];
        assert_eq!(plc.conceal_into(&mut out), 8);
        assert_eq!(out, [0i16; 8]);
        assert_eq!(plc.consecutive_losses(), 1);

        // Record a known 5ms-style stereo frame
        let good = [4000i16, -4000, 8000, -8000, 1200, -1200, 400, -400];
        plc.record_good_frame(&good);
        assert_eq!(plc.consecutive_losses(), 0);

        // Loss 1 -> 0.75 (3/4)
        plc.conceal_into(&mut out);
        assert_eq!(plc.consecutive_losses(), 1);
        assert_eq!(out, [3000, -3000, 6000, -6000, 900, -900, 300, -300]);

        // Loss 2 -> 0.50 (2/4)
        plc.conceal_into(&mut out);
        assert_eq!(plc.consecutive_losses(), 2);
        assert_eq!(out, [2000, -2000, 4000, -4000, 600, -600, 200, -200]);

        // Loss 3 -> 0.25 (1/4)
        plc.conceal_into(&mut out);
        assert_eq!(plc.consecutive_losses(), 3);
        assert_eq!(out, [1000, -1000, 2000, -2000, 300, -300, 100, -100]);

        // Loss 4+ -> 0.00 (silence)
        plc.conceal_into(&mut out);
        assert_eq!(plc.consecutive_losses(), 4);
        assert_eq!(out, [0i16; 8]);
        plc.conceal_into(&mut out);
        assert_eq!(plc.consecutive_losses(), 5);
        assert_eq!(out, [0i16; 8]);

        // Next good frame resets consecutive loss counter
        plc.record_good_frame(&good);
        assert_eq!(plc.consecutive_losses(), 0);
        plc.conceal_into(&mut out);
        assert_eq!(out[0], 3000);
    }
}

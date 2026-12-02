# ADR-0003: Packet-Self-Synchronizing IMA-ADPCM Real-Time Audio & Streamer Privacy Mask Mode

- **Status**: Accepted
- **Date**: 2026-12-02

## Context

Users adopting w2w for Gaming Mode and everyday remote sessions needed two high-impact capabilities without bloating dependencies, breaking static Linux musl builds, or compromising latency and privacy:

1. **Real-Time System Audio**:
   - Linking `libopus` across Windows MSVC, Linux static musl, macOS universal, and Android NDK (`arm64-v8a` + `armeabi-v7a`) reintroduces cross-platform C/CMake toolchain fragility.
   - Uncompressed 48 kHz stereo PCM16 at 10 ms (`1920 B`) exceeds w2w's `1172 B` single-datagram UDP plaintext budget and would require fragmentation, increasing packet-loss amplification and jitter.
2. **On-Screen Endpoint Privacy**:
   - Streamers, content creators, and users screen-sharing w2w in meetings risk accidentally exposing local LAN/IPv6/Overlay IP addresses, offline connection codes (`w2w1:...`), and scannable host QR codes on camera.

## Decision

1. **Self-Synchronizing 48 kHz Stereo 10 ms IMA-ADPCM (`"WA"` / `W2U 0x07`)**:
   - Implement a clean-room, zero-allocation Intel/DVI **IMA-ADPCM** encoder and stateless decoder shared byte-for-byte between Rust (`crates/w2w-proto/src/audio.rs`) and Android Kotlin (`AudioCodecAdpcm.kt`), verified with locked deterministic cross-platform hex vectors.
   - A 10 ms stereo frame (`480` samples/ch @ 48 kHz) encodes to **`487 B`** (`8 B` header + `479 B` nibbles); with the 20-byte `"WA"` header (`507 B` total), every audio frame fits cleanly inside a single `W2U` UDP datagram (`0x07`) or DirectStream TCP `"WA"` frame (~4:1 compression vs PCM16, ~43 dB steady-state SNR).
   - Every block embeds per-channel initial `predictor (i16 LE)` and `step_index (0..=88)`, making the decoder **100% stateless across packets**—any dropped UDP audio packet never desynchronizes subsequent frames. (The encoder carries `step_index` smoothly across frames to avoid block-boundary clicks.)
   - Keep `AudioCodec::Pcm16` (`1`) as an uncompressed option and reserve `AudioCodec::Opus` (`3`) for future negotiation.
2. **Zero-C-Dependency Platform Audio Backends**:
   - **Windows**: Pure-COM WASAPI Loopback capture and shared-mode low-latency render via dynamic `ole32.dll` loading (`crates/w2w-desktop/src/audio/windows.rs`).
   - **Android**: Android 10+ `AudioPlaybackCapture` (`USAGE_MEDIA | USAGE_GAME | USAGE_UNKNOWN`, gracefully optional when `RECORD_AUDIO` is denied) + low-latency `AudioTrack`.
   - **Linux**: PipeWire / PulseAudio subprocess pipes (`parec` / `pacat`), keeping musl static builds 100% pure Rust.
   - **macOS**: Compile-safe stub adapter (`MacAudioCapturer` / `MacAudioPlayer`) with `NullAudioPlayer` fallback until ScreenCaptureKit audio tap / CoreAudio integration lands.
3. **Streamer / Privacy Mask Mode**:
   - Add a persistent one-click eye toggle in Desktop and Android UIs that masks IPv4/IPv6/Overlay endpoints, obscures offline connection codes, and draws an opaque shield over QR codes, while clipboard Copy actions continue copying the real values off-screen.

## Consequences

- **Positive**: Sub-10 ms packetization with zero fragmentation, zero native C audio dependencies across all four platforms, instant packet-loss recovery, and safe one-click livestreaming privacy.
- **Trade-offs**: IMA-ADPCM consumes ~390 kbps for 48 kHz stereo (higher than Opus 64–128 kbps), which is negligible on LAN/Overlay/broadband Gaming Mode links; `AudioCodec::Opus = 3` remains reserved for future ultra-low-bandwidth links.

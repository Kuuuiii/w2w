# Changelog

All notable changes to **w2w** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [1.2.1] - 2026-12-02

### Added
- **Unified One-Step Connect Code (`w2w1:...`) on Desktop & Android**: Added a dedicated "Connect Code Direct" sub-card inside Desktop's Quick Direct Connect panel and unified PC/Android labels around **"Host Connect Code" / "本机连接码"** (clarifying two-way Offer/Answer as Desktop-to-Desktop WAN WebRTC only).
- **Windows Application Manifest, `VERSIONINFO` & Optional CI Authenticode Signing**: Embedded `RT_MANIFEST` (`asInvoker`, Windows 10/11 compatibility, `PerMonitorV2`, `longPathAware`) and full `VERSIONINFO` metadata into `w2w-desktop.exe` via `build.rs`, plus optional `signtool.exe` SHA-256 Authenticode signing in `.github/workflows/release.yml`.
- **Expanded Bilingual README**: Added verified hardware/software test matrix, tiered system & network requirements (Office / 120–165 Hz Cross-Device / 240 FPS Gaming Mode), Windows SmartScreen guidance, and a step-by-step usage guide.

### Fixed
- **Windows Black Console Window Eliminated**: Switched `w2w-desktop.exe` to `#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]` with on-demand `AttachConsole(ATTACH_PARENT_PROCESS)` for CLI flags (`--headless-self-test`, `--help`, `--version`).
- **Desktop→Phone QR Scanning Reliability**: Filtered host-only virtual bridges (WSL / Hyper-V / Docker), capped redundant temporary IPv6 addresses, trimmed unused fields in direct QR payloads, enlarged the Desktop QR box to `240×240 px` with a 4-module quiet zone, and upgraded Android's CameraX QR scanner to `1280×720` with central viewfinder cropping and auto/tap-to-focus.
- **Android Proxy Interface Filtering & Subnet Diagnostics**: Excluded `vgate*`/`ovnet*`/`ifb*` virtual proxy interfaces from Android's LAN candidates and added explicit cross-subnet / secondary-router NAT diagnostics on Desktop.
- **Mid-Session Gaming Mode DXGI Handoff (`0x80070057`)**: Released the standard DXGI Desktop Duplication handle before initializing `ZeroCopyDxgiCapturer` when switching into Gaming Mode mid-session, and recreated it lazily upon returning to Standard Mode.

---

## [1.2.0] - 2026-12-02

### Added
- **Real-Time Low-Latency System Audio (`CAP_AUDIO`, `"WA"` framing & `W2U` type `0x07`)**:
  - Zero-allocation, packet-self-synchronizing Intel/DVI **IMA-ADPCM** codec (48 kHz stereo 10 ms = `487 B/pkt`, fits in a single encrypted UDP datagram, ~43 dB steady-state SNR) + PCM16 shared byte-for-byte between Rust (`w2w-proto::audio`) and Android Kotlin (`AudioCodecAdpcm`).
  - Native audio backends: Windows pure-COM **WASAPI Loopback & Render** (`ole32.dll` dynamic loader), **Android 10+ `AudioPlaybackCapture`** + low-latency `AudioTrack`, Linux PipeWire/PulseAudio (`parec` / `pacat`, musl-safe), and compile-safe macOS adapter stub.
  - Runtime audio mute/enable controls via `ControlMessage::AudioConfig`.
- **Streamer / Privacy Mask Mode**:
  - One-click eye toggle on both Desktop and Android masking IPv4/IPv6/Overlay addresses, offline connection codes, and covering QR codes with an opaque privacy shield while preserving off-screen clipboard Copy functionality.
- **Open-Source Architecture & Governance Suite**:
  - Added bilingual English/Chinese root documentation (`README.md` / `README.zh-CN.md`), `ARCHITECTURE.md` with Mermaid DAGs & `unsafe` boundary map, `SECURITY.md` with honest Transport Encryption Matrix, `CONTRIBUTING.md`, numbered ADRs under `docs/adr/`, and GitHub Issue/PR templates.
- **CI & Release Quality Gate Hardening**:
  - Enforced `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo check -p w2w-core --features android-jni`, Android `lintDebug`, and `llvm-nm`/`nm` verification of all 4 exported `W2wNative` JNI symbols in `libw2w_core.so`.

### Changed
- Consolidated Windows COM/D3D11/DXGI/MF/DLL loader abstractions into a single leaf module `crates/w2w-desktop/src/win_com/`.
- Refactored Android media, viewer, home, and host packages into strict unidirectional DAG modules.

### Fixed
- **P0 Android JNI Build Feature Flag**: Fixed CI and Release workflows to explicitly pass `--features android-jni` to `cargo ndk` instead of the non-existent `--features jni` feature name.
- **Release APK Signing Safety**: Tagged releases now fail fast if `W2W_KEYSTORE_BASE64` is missing instead of silently publishing an unsigned/debug-signed APK under a signed filename; manual unsigned runs explicitly append `-unsigned.apk`.
- **Transparent Transport Encryption Documentation**: Accurately distinguished WebRTC DTLS-SRTP (E2EE), Gaming Mode `W2U`/`W2I` AES-128-GCM (E2EE), and Legacy DirectStream TCP (cleartext LAN/Overlay fallback).

---

## [1.1.0] - 2026-11-28

### Added
- **Gaming Mode (1080p→1080p @ 240 FPS Zero-Copy Pipeline)**:
  - Single-adapter Windows GPU pipeline: `IDXGIOutput5::DuplicateOutput1` (SDR + HDR10/FP16) → `ID3D11VideoProcessorBlt` (NV12) → universal Windows Media Foundation Hardware Async MFT (NVIDIA NVENC / AMD AMF / Intel QSV, H.264 & HEVC, zero B-frames).
  - Dedicated pure-D3D11 Flip-Model 240 Hz fullscreen viewer (`IDXGISwapChain3` with `FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`, HLSL NV12→RGB, pauses `egui` repaints, `WM_INPUT` raw input, `Ctrl+Alt+Shift+G` cursor lock, `Ctrl+Alt+Shift+Q` safe exit).
  - Direct encrypted UDP transport (`W2U` media + `W2I` 24-byte binary input): P-256 ECDH + RFC 5869 HKDF-SHA256 (bound to 4-digit SAS) + zero-alloc in-place AES-128-GCM, striped XOR FEC, 4-slot reassembler ring, 8-frame selective NACK ring, 50 Hz delay-gradient congestion control, USB HID 6-KRO key state reconciliation, and automatic 250 ms fallback to TCP DirectStream.
  - Lock-free `AtomicBool` authorization fast path on `HostConsentGuard` for 1000 Hz `W2I` input.
  - Android 144 Hz / 165 Hz display unlock, hardware `video/hevc` encode/decode, and Android 8+ `requestPointerCapture()` relative mouse support.
- Switched repository license to **GNU AGPL-3.0-only**.

---

## [1.0.4] - 2026-11-20

### Added
- 120 Hz low-latency streaming pipeline with aspect-ratio-preserving viewport transforms and continuous touch gestures.
- Direct IPv6 / LAN / QR connection entries, host QR code generation, and rotating diagnostic logs.
- Full `zh` / `en` / `ja` localization across all four platforms and embedded application icons.

### Fixed
- TUN/Overlay-proof direct connection handling and QR scanner lifecycle crash fixes.
- Android 16 main-thread network I/O crash, H.264 Baseline profile compatibility, left-button default mapping, and key tap ordering.

---

## [1.0.0] - 2026-11-10

### Added
- Initial 4×4 cross-platform P2P remote desktop baseline across Windows, macOS, Linux, and Android.
- Pure-Rust shared core (`w2w-proto`, `w2w-core` with `str0m` Sans-I/O WebRTC, LAN UDP `47820` discovery, Overlay NIC auto-detection, `w2w1:...` offline compact signaling codes, 4-digit SAS confirmation guard, diagnostic triplets).
- `w2w-netcheck` network reachability and 10-minute 2 Mbps conntrack-aging probe CLI.
- Unified desktop app (`w2w-desktop`: Win32/DXGI, macOS CoreGraphics/ScreenCaptureKit, Linux X11/Wayland, OpenH264 + JPEG) and native Android Kotlin/Compose app (`MediaProjection`, `MediaCodec`, `AccessibilityService`).
- Four-platform packaging scripts (`packaging/`) and GitHub Actions CI/Release pipelines.

# Changelog

All notable changes to **w2w** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [1.3.2] - 2026-12-03

### Fixed
- **Windows D3D11 Flip-Model Gaming Viewer Re-Open Self-Close**: Fixed a lifecycle race where reopening `⚡ D3D11` after closing an earlier window via `Ctrl+Alt+Shift+Q` caused dropping the stale viewer handle to clear the shared `d3d11_viewer_active` flag, immediately closing the newly opened window within ~6–8 ms. Isolated each `D3d11GamingViewer` with a per-instance `instance_active` flag and joined stale handles before spawning a replacement.

---

## [1.3.1] - 2026-12-03

### Fixed
- **Android Controller Top HUD Status-Bar & Cutout Occlusion**: Fixed the viewer's top floating control bar (`ViewerTopHud`) being covered by the phone's system status bar and front camera cutout when controlling a remote device. `ViewerTopHud` now always applies `statusBarsIgnoringVisibility ∪ displayCutout` top/horizontal safe insets with a floating capsule layout (without shrinking the underlying edge-to-edge video canvas).
- **Android Immersive Bar Resilience & Floating Pill Safe Bounds**: Re-enforced immersive system-bar hiding across `ON_RESUME`, window focus regain, and soft-keyboard dismissal; forced light-on-dark status/navigation icons while in the black viewer stage; constrained `ViewerFloatingPill` drag bounds and `ViewerConnectHintPill` inside status-bar/cutout/navigation-bar safe insets.
- **iOS Landscape Top HUD Safe Area**: Aligned `ViewerView`'s top HUD padding to respect `max(safeAreaInsets.top, 6)` in landscape as well as portrait.

---

## [1.3.0] - 2026-12-03

### Added
- **5-Platform Interoperability — Native iOS & iPadOS Client (`ios/`, iOS 16.0+)**:
  - **`W2wCoreKit` (Pure SwiftPM Library, Zero External Dependencies)**: Byte-for-byte wire parity with Rust (`w2w-proto`) and Android Kotlin across big-endian `"W2"` (24 B), `"WK"` (6 B), `"WA"` (20 B), `"W2U"` / `"W2I"` encrypted Gaming UDP (`CryptoKit` P-256 ECDH 65 B SEC1 `x963Representation` + RFC 5869 HKDF-SHA256 + AES-128-GCM with 64-packet anti-replay), 4-slot XOR FEC reassembler, self-synchronizing 48 kHz stereo IMA-ADPCM (`487 B`), `w2w1:` raw deflate (`Compression`) + base64url + 4-digit SAS, UDP `47820` LAN discovery, and `ViewportTransform`.
  - **`W2wApp` (Full 5-Platform Controller)**: Hardware `VideoToolbox` H.264/HEVC decoding (`AVSampleBufferDisplayLayer`), `AVAudioEngine` low-latency audio playback, pure-black Canvas-First immersive viewer (Direct Touch, Virtual Trackpad, Pinch-to-Zoom, 12pt Edge Snap, `GCKeyboard` & `GCMouse`, draggable floating pill), `AVFoundation` QR scanner, manual IP/IPv6/`w2w1:` connect, Privacy Mask, and EN/ZH/JA localization.
  - **`W2wBroadcastExtension` (ReplayKit View-Only Host)**: Real-time screen (`VTCompressionSession` H.264/HEVC) and audio (`IMA-ADPCM`) broadcast over App Group Unix domain socket (`group.com.w2w.app.shared`) with mandatory 4-digit SAS approval. Operates in safe **view-only** mode per Apple iOS OS sandbox rules (non-jailbroken iOS prohibits third-party system-wide touch injection).
  - **iOS CI & Hygiene Validation**: Added `ios-ci` job on `macos-15` running `swift test` in `ios/W2wCoreKit`, `xcodegen generate`, and unsigned iOS Simulator `xcodebuild`; extended `packaging/check-hygiene.py` to validate `ios/W2wApp/Info.plist` and `ios/W2wBroadcastExtension/Info.plist`.
- **Cross-Platform Canvas-First Immersive Viewport (P0 / P1 / P2)**:
  - **Android**: True edge-to-edge fullscreen immersive mode (hidden status/navigation bars, eliminated `Scaffold` gray border and duplicate `statusBarsPadding`), landscape `FIT` horizontal notch/cutout avoidance with zero vertical margins, draggable edge-snapping auto-fading floating pill, 12dp Edge Snap tolerance, `systemGestureExclusionRects` accidental-back guard, and zero-copy GLES `SurfaceTexture` pinch-to-zoom & `FILL` panning.
  - **Desktop (`egui` on Windows / macOS / Linux)**: Zero-border single-row compact toolbar in connected state, cross-platform one-key immersive fullscreen (`Ctrl+Alt+Shift+F`), draggable top micro-handle HUD, cursor-anchored zoom, and `DisplayInfo.content_*` active-rect integration.
  - **Windows D3D11 Fullscreen Viewer**: Multi-monitor positioning & DPI responsiveness, unlocked-cursor absolute click mapping (`MouseAbs`), HLSL UV rotation & cropping support, and a 3-second hotkey hint banner.
  - **Host Multi-Display Alignment**: Windows DXGI primary `(0,0)` monitor selection + runtime `PerMonitorV2` DPI fallback, Linux X11 `x11rb/randr` primary monitor capture, Android Host `rotationDeg=0` deduplication (eliminating double rotation), and `RequestKeyframe` re-emitting `DisplayInfo`.
- **240 FPS / <20 ms & Cross-Device Low-Latency A/V Optimizations**:
  - **Desktop**: Decoupled PC Controller network-receive and video-decode threads; auto-enabled Windows DXGI Zero-Copy + NVENC/AMF/QSV HW MFT encoding and H.264 `MfHwDecoder` by default; added EWMA delay-gradient tracking and periodic RTT probing in `CtrlGamingUdpChannel`.
  - **Android Host Peer-Refresh-Rate Frame Pacing**: Enforced peer refresh rate via `KEY_MAX_FPS_TO_ENCODER` + `Surface.setFrameRate`, eliminating 144 Hz phone → 60 Hz tablet frame oversending and bitrate doubling.
  - **Android Controller Low-Latency A/V & Transport**: Added HiSilicon Kirin (`OMX.hisi`) low-latency decoder keys, DPB-safe recovery queue (eliminating P-frame corruption & IDR storms), `ControllerAudioPlayer` buffer-watermark auto-recovery (keeping audio latency low), TCP `Control > Audio > Video` priority queueing (eliminating A/V head-of-line blocking), and UDP 1000 ms send-first handshake + shard pacing + sliding-window packet-loss estimation with zero-loss FEC bypass.

### Fixed
- **Windows D3D11 240 Hz Pacing & DPB Stability**: Eliminated the 15.6 ms Windows `thread::sleep` timing trap and single-slot DPB frame overwrite in the D3D11 fullscreen viewer.
- **Desktop Viewport Interaction Fixes**: Fixed inability to pan in `Fill` mode and prevented `Ctrl` key combinations from misfiring the Windows key on the remote host.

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

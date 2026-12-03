<p align="right">
  <strong>English</strong> | <a href="README.zh-CN.md">简体中文</a>
</p>

<div align="center">
  <img src="assets/icons/w2w-icon-256.png" width="112" height="112" alt="w2w Logo" />
  <h1>w2w — Cross-Platform Peer-to-Peer Remote Desktop</h1>
  <p><strong>Open-source (GNU AGPL-3.0) · Free · Zero-login · Zero official relay · Zero official public signaling<br/>5-Platform Interoperability across Windows, macOS, Linux, Android, and iOS</strong></p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-blue.svg" alt="License: AGPL-3.0" /></a>
    <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/version-v1.3.2-teal.svg" alt="Version v1.3.2" /></a>
    <a href="#download--usage"><img src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-brightgreen.svg" alt="Platforms" /></a>
    <a href="#connectivity-tiers"><img src="https://img.shields.io/badge/architecture-Zero%20Official%20Relay-orange.svg" alt="Zero Official Relay" /></a>
  </p>
</div>

**w2w** is a free, open-source, pure peer-to-peer remote desktop application built for users who want direct control over their own devices and links—with no account registration, no official relay servers, and no official public signaling infrastructure. It automatically discovers peers via **LAN broadcast → existing Overlay networks (Tailscale / ZeroTier / EasyTier / WireGuard) → offline compact connection codes (`w2w1:...`)**, delivering **5-platform interoperability across Windows, macOS, Linux, Android, and iOS** (full Controller across all 5 platforms, full interactive Host on Windows/macOS/Linux/Android, and ReplayKit screen & audio broadcast Host on iOS).

---

## Highlights (v1.2.x – Unreleased)

- **5-Platform Interoperability — Native iOS & iPadOS Client (`ios/`)**:
  - **Full Controller (`W2wApp` + `W2wCoreKit`)**: Native Swift 5.9+ / SwiftUI / UIKit client (iOS 16+) connecting seamlessly to Windows, macOS, Linux, Android, and iOS peers with hardware **VideoToolbox** H.264/HEVC decoding (`AVSampleBufferDisplayLayer`), **AVAudioEngine** low-latency IMA-ADPCM playback, Canvas-First immersive viewer (Direct Touch, Virtual Trackpad, Pinch-Zoom, 12pt Edge Snap, `GCKeyboard` & `GCMouse`), encrypted `W2U`/`W2I` Gaming UDP, LAN discovery, QR scanner, and Privacy Mask.
  - **iOS Host via ReplayKit (`W2wBroadcastExtension`)**: Broadcasts real-time screen (`VTCompressionSession` H.264/HEVC) and audio (`IMA-ADPCM`) over an App Group Unix domain socket with mandatory 4-digit SAS approval. **Honest OS Boundary**: Because Apple's iOS sandbox prohibits third-party apps from injecting global system-wide touches on non-jailbroken devices, iOS Host operates in safe **view-only screen & audio broadcast** mode.
- **Cross-Platform Canvas-First Immersive Viewport (P0 / P1 / P2)**:
  - **Android**: True edge-to-edge immersive fullscreen (hidden status/navigation bars, eliminated `Scaffold` gray border and duplicate `statusBarsPadding`), landscape `FIT` horizontal cutout avoidance with zero vertical margins, draggable edge-snapping auto-fading floating pill, 12dp Edge Snap tolerance, `systemGestureExclusionRects` accidental-back prevention, and zero-copy GLES `SurfaceTexture` pinch-to-zoom & `FILL` panning.
  - **Desktop (`egui` on Windows / macOS / Linux)**: Zero-border single-row compact toolbar while connected, cross-platform one-key immersive fullscreen (`Ctrl+Alt+Shift+F`), draggable top micro-handle HUD, cursor-anchored zoom, `DisplayInfo.content_*` active-rect alignment, and fixes for `Fill` panning and `Ctrl` misfiring the Windows key.
  - **Windows D3D11 240 Hz Fullscreen Viewer**: Multi-monitor positioning & DPI responsiveness, unlocked-cursor absolute click mapping (`MouseAbs`), HLSL UV rotation & cropping, and a 3-second hotkey hint overlay.
  - **Host Multi-Display Alignment**: Windows DXGI primary `(0,0)` monitor selection + runtime `PerMonitorV2` DPI fallback, Linux X11 `x11rb/randr` primary display capture, Android Host `rotationDeg=0` deduplication (no double rotation), and `RequestKeyframe` re-emitting `DisplayInfo`.
- **Gaming Mode (1080p→1080p @ 240 FPS Zero-Copy) & Low-Latency A/V Optimizations**:
  - **Single-Adapter Windows GPU Pipeline (Auto-Enabled)**: Automatically enables DXGI Zero-Copy (`IDXGIOutput5::DuplicateOutput1` SDR/HDR10 → `ID3D11VideoProcessorBlt` in-VRAM NV12 → Media Foundation Hardware Async MFT for NVIDIA NVENC / AMD AMF / Intel QSV, 0 B-frames, 0 MB/s PCIe CPU readback) and H.264 `MfHwDecoder`.
  - **Dedicated Pure-D3D11 Flip-Model 240 Hz Viewer & Decoupled RX/Decode**: `IDXGISwapChain3` (`FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`) + HLSL NV12→RGB shader; decoupled PC Controller network-receive and decode threads; eliminated the 15.6 ms Windows `thread::sleep` pacing trap and single-slot DPB overwrite; `WM_INPUT` raw mouse/keyboard capture, `Ctrl+Alt+Shift+G` `ClipCursor` lock, and `Ctrl+Alt+Shift+Q` safe exit.
  - **Head-of-Line-Free Encrypted UDP (`W2U` / `W2I`) & Prioritized TCP**: P-256 ECDH + RFC 5869 HKDF-SHA256 (bound to 4-digit SAS) + zero-allocation **AES-128-GCM**, `CtrlGamingUdpChannel` EWMA delay-gradient tracking & periodic RTT probing, UDP 1000 ms send-first handshake + shard pacing + sliding-window packet-loss rate with zero-loss FEC bypass, 8-frame selective NACK (`RTT < 4 ms` NACK / `≥ 4 ms` immediate IDR), 24-byte `W2I` binary input with USB HID 6-KRO reconciliation, and TCP `Control > Audio > Video` priority queueing eliminating A/V head-of-line blocking.
  - **Android High-Refresh & Low-Latency A/V**: Unlocked 144 Hz / 165 Hz panels, hardware `video/hevc` encode/decode, true peer-refresh-rate frame pacing on Android Host (`KEY_MAX_FPS_TO_ENCODER` + `Surface.setFrameRate`, preventing 144 Hz phone → 60 Hz tablet frame oversending and bitrate doubling), HiSilicon Kirin (`OMX.hisi`) low-latency decoder keys, DPB-safe recovery queue (preventing P-frame corruption & IDR storms), `ControllerAudioPlayer` playback buffer-watermark auto-recovery, and Android 8+ `requestPointerCapture()`.
- **Real-Time Low-Latency System Audio**:
  - **48 kHz Stereo 10 ms IMA-ADPCM (`487 B/pkt`) + PCM16**: Self-synchronizing packet blocks fit inside a single encrypted `W2U` UDP datagram (`0x07`) or DirectStream TCP `"WA"` frame—single-packet loss never desynchronizes subsequent audio (~43 dB steady-state SNR).
  - **Native Platform Backends**: Windows pure-COM **WASAPI Loopback & Render** (zero `.lib` linking), **Android 10+ `AudioPlaybackCapture`** + low-latency `AudioTrack`, **iOS `AVAudioEngine`** playback & ReplayKit audio broadcast, and **Linux PipeWire / PulseAudio** (`parec` / `pacat`, musl-safe; macOS compile-safe adapter stub).
- **Streamer / Privacy Mask Mode**:
  - One-click eye toggle masks local IPv4/IPv6/Overlay addresses, offline connection codes, and renders an opaque privacy shield over QR codes across Desktop, Android, and iOS—while Copy buttons still copy real endpoints off-screen.

### Verified Test Environment & Benchmarks

Builds, protocols, and GPU/audio pipelines were verified on the following software & hardware matrix:

| Test Node / Target | OS & Toolchain | Hardware & Media Capabilities | Verified Scope |
|---|---|---|---|
| **Windows Desktop (Live Host & Controller)** | Windows 10/11 x86_64 · Rust 1.78+ (`x86_64-pc-windows-gnu` & CI `msvc`) | **NVIDIA GeForce RTX 5060 Ti** · `1920×1080 @ 144 Hz` · DXGI 1.5 · HW H.264/HEVC MFT encoder & DXVA H.264 decoder · WASAPI Loopback & Render | Zero-copy 240 FPS GPU MFT benchmark, live WASAPI loopback/render test, headless `str0m` DTLS-SRTP self-test, workspace Rust test suite |
| **Android Device (Live USB QA)** | **Android 16** (`API 36`) · JDK 17+ / Gradle · `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` | **realme RMX3888** · `1264×2780 @ 144 Hz` OLED · Qualcomm `c2.qti.hevc.decoder.low_latency` · `AudioPlaybackCapture` + Low-Latency `AudioTrack` | Release APK cold-boot & runtime stability, Kotlin unit tests (incl. bit-exact Rust↔Kotlin HKDF-SHA256 & IMA-ADPCM vectors), `lintDebug` + `lintVitalRelease` |
| **iOS & iPadOS (`ios/`)** | **iOS 16.0+** · Swift 5.9+ / Xcode 15+ · CI `macos-15` | `VideoToolbox` H.264/HEVC · `AVAudioEngine` · `GCKeyboard` / `GCMouse` · ReplayKit `RPBroadcastSampleHandler` | `W2wCoreKit` SwiftPM unit tests (`swift test`: bit-exact `W2`/`WK`/`WA`/`W2U`/`W2I`, HKDF-SHA256, IMA-ADPCM, `ViewportTransform`), `xcodegen generate` + unsigned Simulator build in CI, `Info.plist` hygiene check |
| **Linux (x86_64)** | Static `x86_64-unknown-linux-musl` + CI `ubuntu-latest` (`gnu`) | X11 (`XShm`/`XTest`/`x11rb/randr`), Wayland (`xdg-desktop-portal` + PipeWire), `parec`/`pacat` audio | Full Release binary build + `clippy -D warnings` |
| **macOS (Apple Silicon / Intel)** | `aarch64-apple-darwin` cross-check + CI `macos-15` | CoreGraphics / ScreenCaptureKit / `w2w.app` bundle (`Info.plist`) | Zero-warning compile check + `Info.plist` hygiene verification |

**Measured Gaming Mode Pipeline (`1920×1080 → 1920×1080`, Windows x86_64 Release, RTX 5060 Ti)**:

| Codec / Subsystem | Encode / Process Latency | `W2U` AES-128-GCM + Reassembly | Hardware Decode | End-to-End Pipeline (Sustained) | Process RSS / Bandwidth |
|---|---|---|---|---|---|
| **H.264 (`NVIDIA H.264 Encoder MFT`)** | **1.405 ms** (711.7 FPS ceiling) | **0.009 ms** | **0.145 ms** (6,890.6 FPS) | **1.561 ms/frame (640.8 FPS)** | **75.9 MiB RSS** |
| **HEVC (`NVIDIA HEVC Encoder MFT`)** | **1.949 ms** (513.1 FPS ceiling) | **0.009 ms** | — *(auto-negotiated per peer)* | **1.965 ms/frame (508.8 FPS)** | **78.9 MiB RSS** |
| **System Audio (48 kHz Stereo IMA-ADPCM)** | **10 ms** self-sync block | Fits in 1 `W2U 0x07` UDP packet | Zero-alloc decode (**43.01 dB SNR**) | **<15 ms** audio pipeline | **487 B/pkt (~390 kbps)** |

> **Note on Windows HEVC Decode**: On Windows PCs without the Microsoft Store *HEVC Video Extensions*, w2w automatically probes `DisplayCapabilities.supports_hevc` and negotiates H.264 for PC↔PC decode while still using hardware HEVC when streaming to capable Android or iOS decoders (such as Qualcomm `c2.qti.hevc.decoder.low_latency` or Apple `VideoToolbox`).

---

## System Requirements & Performance Tiers

### Software & OS Requirements

| Platform | Minimum OS | Video Capture / Decode | System Audio Streaming | Remote Input |
|---|---|---|---|---|
| **Windows** | Windows 10 (1903+) / Windows 11 (x86_64) | DXGI 1.5 (`DuplicateOutput1`, primary `(0,0)` + `PerMonitorV2`) + Media Foundation HW MFT (auto-enabled; fallback: GDI + OpenH264/JPEG) | Native WASAPI Loopback & Render (built-in, zero extra drivers) | `SendInput` + `WM_INPUT` Raw Input, `ClipCursor` & D3D11 `MouseAbs` |
| **Linux** | Modern x86_64 distro (X11 or Wayland) | X11 `XShm` (`x11rb/randr` primary display) / Wayland `xdg-desktop-portal` + PipeWire | `pipewire-pulse` or `pulseaudio-utils` (`parec` / `pacat`) | X11 `XTest` / Wayland portal |
| **macOS** | macOS 12.3+ (Apple Silicon or Intel) | Screen Recording API | Compile-safe stub (native CoreAudio tap planned) | Accessibility API (`CGEvent`) |
| **Android** | Android 8.0+ (API 26); **Android 10+ (API 29)** for host audio | `MediaProjection` + hardware `MediaCodec` (`video/avc` & `video/hevc`, Kirin `OMX.hisi` low-latency keys, GLES `SurfaceTexture`) | Host: Android 10+ `AudioPlaybackCapture` (`RECORD_AUDIO`) · Controller: Low-Latency `AudioTrack` (watermark auto-recovery) | Accessibility Service (host) · Direct Touch / Trackpad / Pinch-Zoom / `requestPointerCapture()` (controller) |
| **iOS & iPadOS** | iOS 16.0+ / iPadOS 16.0+ (arm64) | Controller: `VideoToolbox` H.264/HEVC (`AVSampleBufferDisplayLayer`) · Host: ReplayKit `VTCompressionSession` | Controller: `AVAudioEngine` low-latency IMA-ADPCM · Host: ReplayKit audio over App Group Unix socket | Controller: Direct Touch / Trackpad / Pinch-Zoom / `GCKeyboard` & `GCMouse` · **Host: View-only broadcast** (iOS sandbox prohibits 3rd-party global touch injection) |

### Hardware & Network Performance Profiles

| Usage Tier | Target Resolution & FPS | Target End-to-End Latency | Recommended Hardware | Recommended Network |
|---|---|---|---|---|
| **Standard Office / Remote Support** | 720p–1080p @ 30–60 FPS | 25–60 ms | Any dual-core x86_64/ARM64 CPU, 256 MiB free RAM | Wi-Fi 5 (5 GHz) or broadband, ≥ 5–10 Mbps, RTT < 35 ms |
| **High-Refresh Cross-Device (Phone / Tablet ↔ PC)** | 1080p @ 120–165 FPS | 12–25 ms | Desktop GPU with HW H.264/HEVC MFT + 120–165 Hz Android (`MediaCodec`) or ProMotion iPhone/iPad (`VideoToolbox`) | Wi-Fi 6 / 6E (5 GHz / 6 GHz) or wired LAN, 15–25 Mbps, RTT < 10 ms |
| **Gaming Mode (PC ↔ PC / High-End Mobile)** | **1080p → 1080p @ 240 FPS** | **< 20 ms** (local LAN < 8 ms) | **Host**: DXGI 1.5 GPU with HW Media Foundation Async MFT (NVIDIA GTX 10-series+/RTX, AMD RX 500+/6000+/7000+, Intel UHD/Arc) · **Controller**: D3D11 GPU + 144–240 Hz display | **Wired Gigabit Ethernet** or congestion-free Wi-Fi 6E, **20–40 Mbps**, **RTT < 5 ms**, UDP unblocked (for `W2U`/`W2I`) |

---

## Transport Encryption Matrix

w2w supports three transport paths across different network and latency tiers. Their exact cryptographic properties are documented transparently below:

| Transport Path | Wire Magic / Protocol | Confidentiality & Integrity | When Used |
|---|---|---|---|
| **Desktop WebRTC (`str0m`)** | ICE / DTLS-SRTP + SCTP DataChannel | **E2EE: DTLS-SRTP** (ephemeral certs + DTLS fingerprint bound in signaling) | Offline compact code (`w2w1:...`) cross-Internet & WebRTC sessions |
| **Gaming Mode UDP** | `"W2U"` (media/FEC/NACK/audio) & `"W2I"` (24B binary input) | **E2EE: P-256 ECDH + RFC 5869 HKDF-SHA256 (bound to 4-digit SAS) + AES-128-GCM** + 64-packet anti-replay window | Gaming Mode 240 Hz direct UDP channel negotiated over control link |
| **Legacy DirectStream TCP** | `"WK"` (JSON control), `"W2"` (video), `"WA"` (audio) | **Cleartext TCP** — relies on trusted LAN or Overlay VPN encryption (Tailscale / WireGuard / EasyTier / ZeroTier) | LAN / Overlay direct TCP fallback & Mobile↔Desktop direct connect (with `Control > Audio > Video` priority queue) |

> **Security Note**: DirectStream TCP (`WK`/`W2`/`WA`) is intentionally unencrypted at the application layer and should only be used on trusted LANs or encrypted Overlay networks (WireGuard / Tailscale / EasyTier). Application-layer TLS/AEAD encapsulation for DirectStream TCP is tracked on the roadmap—see [SECURITY.md](SECURITY.md).

---

## Connectivity Tiers

Pure serverless P2P reachability is bounded by real-world network physics (CGNAT, carrier IPv6 firewalls, router conntrack timeouts, and strict UDP-blocking enterprise firewalls):

| Network Scenario | Platform Matrix | Expected Reachability | Guarantee Tier |
|---|---|---|---|
| **Same LAN** | Any 5-platform pair (Windows/macOS/Linux/Android/iOS; iOS Host view-only) | **~100%** | **Core guarantee** (UDP `47820` auto-discovery, zero copy-paste) |
| **Existing Overlay (Tailscale / ZeroTier / EasyTier / WireGuard)** | Any 5-platform pair (including cellular Android/iOS) | **~95%+** | **Core guarantee** (auto-detects virtual NICs; never hijacks Android `VpnService`) |
| **Home Broadband ↔ Home Broadband / Wi-Fi Mobile (same ISP)** | 5-platform | ~65%–80% (verify with `w2w-netcheck`) | Best-effort direct P2P + structured diagnostics |
| **Home Broadband ↔ Home Broadband (cross-ISP)** | 5-platform | ~55%–70% (verify with `w2w-netcheck`) | Best-effort direct P2P + structured diagnostics |
| **Cellular Controller → Home Broadband Host** | Android / iOS / Laptop → Desktop | ~45%–60% (verify with `w2w-netcheck`) | Best-effort direct P2P + structured diagnostics |
| **Any Peer → 4G/5G Cellular Mobile Host** | Any → Cellular Android / iOS | **<20%–40%** (depends on mobile IPv6 inbound & background survival) | **Not guaranteed** — switch to Wi-Fi or use an Overlay VPN |
| **Strict Firewall (Enterprise / Campus / Hotel)** | Any | **0%–15%** | **Not guaranteed** when non-DNS UDP is blocked |

Whenever any path fails, w2w emits a structured **`DiagnosticTriplet`** (`local_net`, `remote_net`, `failure_reason`, `suggested_action`) explaining the root cause and recommended recovery action.

---

## Security Architecture

w2w is designed for global transparency, user consent, and minimal OS attack surface:

1. **On-Demand Listening**: Hosts do not bind open network ports while idle. Listening sockets are created only when the user explicitly starts hosting and closed immediately on disconnect.
2. **Mandatory Local Confirmation + 4-Digit SAS**: Incoming sessions require manual host approval after verifying the peer name and 4-digit Short Authentication String (SAS). No silent unattended control is provided.
3. **Lock-Free Consent Enforcement**: `HostConsentGuard` maintains an `AtomicBool` fast path enforced on every `W2I` 1000 Hz gaming input packet as well as standard control messages.
4. **Always-Visible Sharing Indicator**: Active host sessions display a persistent desktop status banner, an Android `foregroundServiceType="mediaProjection"` notification with one-click disconnect, or the iOS system red ReplayKit screen-broadcast status indicator.
5. **Streamer / Privacy Mask Mode**: Masks IPv4/IPv6/Overlay endpoints, offline codes, and QR codes on screen across Desktop, Android, and iOS without breaking clipboard copy workflows.
6. **Zero Kernel Drivers & OS Respect**: No kernel-mode drivers, no black-screen curtain mode, no Android `VpnService` hijacking, and no bypass of OS security boundaries (Windows UAC / lock screen, Android `FLAG_SECURE`, Apple iOS sandbox—non-jailbroken iOS hosts remain strictly view-only).

Full details and vulnerability reporting procedures are in [SECURITY.md](SECURITY.md).

---

## Documentation Map

- [ARCHITECTURE.md](ARCHITECTURE.md) — Rust, Android, and iOS (`W2wCoreKit` / `W2wApp` / `W2wBroadcastExtension`) Mermaid DAGs, Gaming Mode & Audio pipeline, complete wire protocol reference, and `unsafe` boundary map.
- [SPEC.md](SPEC.md) — Concise 5-platform technical specification and platform capability matrix.
- [SECURITY.md](SECURITY.md) — Transport encryption matrix, session security invariants, and disclosure policy.
- [CONTRIBUTING.md](CONTRIBUTING.md) — Development setup (Rust, Android, iOS), quality gates, module boundaries, and PR checklist.
- [CHANGELOG.md](CHANGELOG.md) — Version history (`v1.3.2`, `v1.3.1`, `v1.3.0`, `v1.2.1`, `v1.2.0`, `v1.1.0`, `v1.0.4`, `v1.0.0`).
- [docs/adr/README.md](docs/adr/README.md) — Architecture Decision Records (ADRs).

---

## Download & Usage

### 1. Release Artifacts

Download platform packages and `SHA256SUMS.txt` from **GitHub Releases**:

| Platform | Artifact | Contents |
|---|---|---|
| **Windows (x86_64)** | `w2w-v1.3.2-windows-x86_64.zip` | `w2w-desktop.exe`, `w2w-netcheck.exe`, `README.md`, `LICENSE` |
| **Linux (x86_64)** | `w2w-v1.3.2-linux-x86_64.tar.gz` | `w2w-desktop`, `w2w-netcheck`, `w2w.desktop`, `install.sh`, icons, `README.md`, `LICENSE` |
| **macOS (Apple Silicon / Intel)** | `w2w-v1.3.2-macos-{arm64,x86_64}.{dmg,tar.gz}` | `w2w.app` (`w2w-desktop`, `w2w-netcheck`, complete `Info.plist`) |
| **Android (Universal)** | `w2w-v1.3.2-android-universal.apk` | Universal APK bundling `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` |
| **iOS & iPadOS (arm64)** | Source build via `ios/project.yml` (Xcode 15+ & XcodeGen) | `W2wApp` + embedded `W2wBroadcastExtension` + `W2wCoreKit` (CI verifies `swift test` + unsigned Simulator build on `macos-15`; sign with your Apple Developer Team for device install) |

Verify checksums before running:

```powershell
# Windows (PowerShell)
Get-FileHash .\w2w-v1.3.2-windows-x86_64.zip -Algorithm SHA256
```

```bash
# Linux
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS
shasum -a 256 -c SHA256SUMS.txt
```

### 2. Linux Desktop Entry Installation

```bash
tar -xzf w2w-v1.3.2-linux-x86_64.tar.gz
cd w2w-v1.3.2-linux-x86_64
./install.sh                  # Installs into $HOME/.local/bin and desktop menu (no root needed)
# Uninstall: ./install.sh --uninstall
```

### 3. Step-by-Step Usage Guide

#### First Launch on Windows (SmartScreen Notice)

`w2w-desktop.exe` launches cleanly as a native Windows GUI app (no black console window). Because community open-source builds are not signed with a paid EV Authenticode certificate by default, Windows SmartScreen may show *"Windows protected your PC"* on the first run of a downloaded `.zip`:

1. Verify the archive checksum against `SHA256SUMS.txt` (or build from source).
2. Either click **More info → Run anyway**, or **unblock the file once** so Windows never prompts again:
   - **GUI**: Right-click `w2w-desktop.exe` → **Properties** → check **Unblock** → **Apply**.
   - **PowerShell**: `Unblock-File .\w2w-desktop.exe` (or unblock the `.zip` before extracting).
3. *(Maintainers)*: Configure `WINDOWS_CERT_BASE64` and `WINDOWS_CERT_PASSWORD` secrets in GitHub Actions to enable automatic SHA-256 Authenticode signing in `.github/workflows/release.yml`.

#### Step A — Start Hosting (Target Device)

1. Open **w2w** and switch to the **Host (被控端)** tab.
2. *(Optional)* Toggle **System Audio** (`🔊`) on if you want to stream game/movie sound alongside video.
3. Click **Start Hosting**:
   - **Desktop**: Binds the on-demand port (default TCP `47821`, LAN discovery UDP `47820`) and displays your local LAN/Overlay addresses and scannable QR code.
   - **Android**: Approves the system `MediaProjection` prompt; enable the **w2w Accessibility Service** if you want the controller to inject touches/clicks, and grant `RECORD_AUDIO` (Android 10+) for internal audio streaming.
   - **iOS / iPadOS**: Tap **Start Hosting** and launch the **ReplayKit Broadcast Picker** (`W2wBroadcastExtension`) to stream screen video & audio. Because Apple's iOS sandbox does not permit third-party apps to inject global touch events on non-jailbroken devices, iOS Host operates in safe **view-only broadcast** mode.
4. When a controller dials in, **verify the peer name and 4-digit SAS code** in the incoming confirmation dialog, then click **Allow**. An always-visible sharing banner/notification (or iOS red broadcast status indicator) remains active with a one-click **Disconnect** button.

#### Step B — Connect from Controller (3 Ways)

1. **LAN Auto-Discovery (Zero Copy-Paste)**: Put both devices on the same Wi-Fi/Ethernet → open the **Connect** tab → click the peer discovered via UDP `47820`.
2. **Direct IP / Overlay Network**: Enter the host's LAN IPv4/IPv6 or Overlay IP (Tailscale / ZeroTier / EasyTier / WireGuard are auto-detected and prioritized) and click **Connect**.
3. **QR Code or Offline Compact Code (`w2w1:...`)**:
   - **Android & iOS Controllers**: Tap **Scan QR** to scan the host's QR code directly, or paste a `w2w1:...` Host Connect Code.
   - **Desktop Controller**: Drag-and-drop a QR screenshot onto the window, paste a QR image from clipboard, paste a `w2w1:...` Host Connect Code directly, or exchange two-way Offer/Answer codes via any chat app for cross-Internet `str0m` WebRTC DTLS-SRTP sessions.

#### Step C — Canvas-First Remote Viewer, Gaming Mode & Hotkeys

- **Canvas-First Adaptive Viewport**:
  - **Desktop Viewer (`egui`)**: Zero-border single-row compact toolbar in connected state, switch **Fit** / **Fill** / **Rotate (0°/90°/180°/270°)** / cursor-anchored **Zoom** (with panning in `Fill` & zoomed modes); press **`Ctrl + Alt + Shift + F`** for cross-platform one-key immersive fullscreen with a draggable top micro-handle HUD.
  - **Android Viewer**: True edge-to-edge immersive fullscreen (hidden system bars, landscape `FIT` horizontal cutout avoidance with zero vertical margins), draggable edge-snapping auto-fading floating pill, 12dp Edge Snap, `systemGestureExclusionRects` accidental-back prevention, zero-copy GLES `SurfaceTexture` pinch-to-zoom & `FILL` panning, orientation lock (**Auto / Landscape / Portrait**), and **Direct Touch / Virtual Trackpad** toggle.
  - **iOS & iPadOS Viewer**: Pure-black Canvas-First `VideoToolbox` immersive viewer with draggable floating pill, **Direct Touch**, **Virtual Trackpad**, **Pinch-to-Zoom**, **12pt Edge Snap**, and hardware **`GCKeyboard` / `GCMouse`** support.
- **Gaming Mode (1080p @ 240 FPS Zero-Copy)**:
  - Toggle **Gaming Mode** ON in the Viewer HUD to negotiate the encrypted `W2U`/`W2I` UDP channel and hardware zero-copy pipeline.
  - On **Windows**, click **Fullscreen D3D11 240Hz** to open the dedicated Flip-Model Direct3D 11 viewer (multi-monitor & DPI-aware, HLSL UV rotation/cropping, unlocked-cursor `MouseAbs` click mapping, 3-second hotkey hint banner, pauses `egui` at 0 Hz):
    - **`Ctrl + Alt + Shift + G`**: Toggle **Pointer Lock** (`ClipCursor` + `WM_INPUT` relative mouse for FPS/3D games).
    - **`Ctrl + Alt + Shift + Q`**: Safe exit from fullscreen and release cursor lock immediately.
  - On **Android 8+**, connect a Bluetooth/USB mouse and tap the mouse-capture icon to enable `requestPointerCapture()` relative input.

#### Step D — Real-Time Audio & Streamer Privacy Mask Mode

- **Real-Time Audio (`🔊` / `🔇`)**: Click the audio button in the Viewer HUD (or Host panel) at any time to mute/unmute 48 kHz stereo low-latency audio streaming without interrupting video.
- **Streamer / Privacy Mask Mode (👁️)**:
  - Click the **Privacy Mask** toggle in the top bar (Desktop, Android, and iOS; automatically remembered across restarts).
  - Instantly masks all visible IPv4/IPv6/Overlay addresses, direct-connect IP inputs, `w2w1:...` offline codes, viewer HUD peer IPs, and places an opaque privacy shield over QR codes (with a temporary **Reveal** button when needed).
  - **Copy buttons still copy the real address/code off-screen**, so streamers and presenters can connect safely during live broadcasts or screen recordings.

---

## Platform Permissions Guide

- **Windows**: Allow `w2w-desktop` through Windows Firewall (UDP `47820` discovery + ephemeral media ports). Unsigned open-source binaries may trigger SmartScreen; verify `SHA256SUMS.txt` or build from source. No kernel driver is installed (lock screen and UAC prompts are not remotely interactive).
- **macOS (12.3+)**: Grant **Screen Recording**, **Accessibility**, and **Local Network** in *System Settings → Privacy & Security*. macOS 15+ periodically re-prompts Screen Recording permission by OS design. For unnotarized builds, right-click `w2w.app` → *Open* or run `xattr -dr com.apple.quarantine w2w.app`.
- **Linux**: X11 uses `XShm` / `XTest` (`x11rb/randr` primary monitor) out of the box; Wayland uses `xdg-desktop-portal` + PipeWire (interactive screen-share consent per session). For real-time audio, install `pipewire-pulse` or `pulseaudio-utils` (`parec` / `pacat`). Allow `47820/udp` in `ufw` / `firewalld` for LAN discovery.
- **Android (API 26+ / Android 13–14+)**:
  - Android 14+ requires an interactive `MediaProjection` prompt for every hosting session.
  - Android 13+ sideloaded APKs require unlocking **Restricted Settings** (*Settings → Apps → w2w → `⋮` → Allow restricted settings*) before enabling the **w2w Accessibility Service** for remote input injection.
  - Set battery usage to **Unrestricted** and keep foreground notifications enabled while hosting.
  - Grant `RECORD_AUDIO` on Android 10+ to enable internal `AudioPlaybackCapture` streaming (optional; video-only works without it).
  - Apps using `FLAG_SECURE` are blanked by Android itself and are never bypassed.
- **iOS & iPadOS (16.0+)**:
  - Grant **Local Network** permission for LAN UDP `47820` discovery and direct LAN/Overlay connections.
  - Grant **Camera** permission only when using the QR code scanner.
  - Hosting uses Apple's **ReplayKit Broadcast Upload Extension** (`W2wBroadcastExtension`) with App Group IPC (`group.com.w2w.app.shared`). Due to Apple iOS OS sandboxing, third-party apps cannot inject global touch events on non-jailbroken devices—iOS Host is view-only screen & audio sharing by design.

---

## Network Reachability Probe (`w2w-netcheck`)

Before relying on cross-Internet P2P, run `w2w-netcheck` to measure your real IPv6 inbound reachability, NAT type, detected Overlay NICs, and 10-minute 2 Mbps steady-state stability with 2×20 s silent conntrack-aging windows:

```bash
cargo run --release -p w2w-netcheck -- --help
```

> Exported `netcheck-results*.json` / `.csv` files are gitignored by default. Redact public IPs before sharing logs publicly.

---

## Quick-Start Build Guide

All build and packaging commands use relative paths from the repository root.

### Prerequisites

- **Rust**: 1.78+ via [rustup](https://rustup.rs)
- **Linux desktop dependencies (Ubuntu / Debian)**:
  ```bash
  sudo apt-get update
  sudo apt-get install -y pkg-config cmake nasm \
    libx11-dev libxext-dev libxrandr-dev libxtst-dev libxi-dev \
    libgl1-mesa-dev libxkbcommon-dev libwayland-dev \
    libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgtk-3-dev
  ```
- **Android build dependencies**: JDK 17+, Android SDK & NDK, `cargo-ndk`, and targets `aarch64-linux-android` + `armv7-linux-androideabi`.
- **iOS build dependencies (macOS)**: Xcode 15+ (Swift 5.9+, iOS 16+ SDK) and [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`).

### Build & Test Desktop (Windows / macOS / Linux)

```bash
# Formatting, strict Clippy, tests, and Android JNI feature check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p w2w-core --features android-jni

# Build Release binaries
cargo build --release -p w2w-desktop -p w2w-netcheck
```

### Build Android Native Core & APK

> **Important**: Always pass `--features android-jni` to `cargo ndk` so `libw2w_core.so` exports the JNI bridge symbols required by `W2wNative.kt`.

```bash
# 1. Build libw2w_core.so for arm64-v8a & armeabi-v7a with JNI exports enabled
cargo ndk -t arm64-v8a -t armeabi-v7a \
  -o android/app/src/main/jniLibs \
  build --release -p w2w-core --features android-jni

# 2. Run unit tests, lint, and assemble APK
cd android
./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug
# Release APK (configure W2W_KEYSTORE_* env vars locally or via CI secrets; never commit keystores!)
./gradlew :app:assembleRelease
```

### Build & Test iOS (`ios/`, macOS / CI `macos-15`)

```bash
# 1. Run pure-Swift W2wCoreKit protocol, crypto, FEC, ADPCM & viewport unit tests
cd ios/W2wCoreKit
swift test

# 2. Generate W2wIOS.xcodeproj and verify unsigned iOS Simulator build (matches CI macos-15 ios-ci job)
cd ..
xcodegen generate
xcodebuild \
  -project W2wIOS.xcodeproj \
  -scheme W2wApp \
  -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO \
  build
```

> To deploy to a physical iPhone/iPad, open `ios/W2wIOS.xcodeproj` in Xcode, select your Apple Developer Team for both `W2wApp` and `W2wBroadcastExtension`, and ensure both targets share the same App Group identifier (`group.com.w2w.app.shared`). See [ios/README.md](ios/README.md).

### Repository Hygiene & Release Packaging

```bash
# Check for hardcoded absolute paths, private files, and valid macOS & iOS Info.plist files
python3 packaging/check-hygiene.py --repo-root .

# macOS bundle (.app, .tar.gz, .dmg)
bash packaging/macos/package-macos.sh --version v1.3.2
```

```powershell
# Windows local release bundle (dist/v1.3.2/)
powershell -ExecutionPolicy Bypass -File packaging/package-release.ps1 -Version v1.3.2
```

---

## License

Licensed under the **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)**. See [LICENSE](LICENSE) for full terms.

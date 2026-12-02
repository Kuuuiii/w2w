<p align="right">
  <strong>English</strong> | <a href="README.zh-CN.md">简体中文</a>
</p>

<div align="center">
  <img src="assets/icons/w2w-icon-256.png" width="112" height="112" alt="w2w Logo" />
  <h1>w2w — Cross-Platform Peer-to-Peer Remote Desktop</h1>
  <p><strong>Open-source (GNU AGPL-3.0) · Free · Zero-login · Zero official relay · Zero official public signaling<br/>Full 4×4 Host &amp; Controller across Windows, macOS, Linux, and Android</strong></p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-blue.svg" alt="License: AGPL-3.0" /></a>
    <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/version-v1.2.1-teal.svg" alt="Version v1.2.1" /></a>
    <a href="#download--usage"><img src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-brightgreen.svg" alt="Platforms" /></a>
    <a href="#connectivity-tiers"><img src="https://img.shields.io/badge/architecture-Zero%20Official%20Relay-orange.svg" alt="Zero Official Relay" /></a>
  </p>
</div>

**w2w** is a free, open-source, pure peer-to-peer remote desktop application built for users who want direct control over their own devices and links—with no account registration, no official relay servers, and no official public signaling infrastructure. It automatically discovers peers via **LAN broadcast → existing Overlay networks (Tailscale / ZeroTier / EasyTier / WireGuard) → offline compact connection codes (`w2w1:...`)**, supporting full **4×4 host & controller** interoperability across Windows, macOS, Linux, and Android.

---

## Highlights (v1.2.x)

- **Gaming Mode (1080p→1080p @ 240 FPS Zero-Copy Pipeline)**:
  - **Single-Adapter Windows GPU Pipeline**: `IDXGIOutput5::DuplicateOutput1` (SDR + HDR10/FP16 aware) → `ID3D11VideoProcessorBlt` in-VRAM NV12 conversion → universal **Windows Media Foundation Hardware Async MFT** (NVIDIA NVENC / AMD AMF / Intel QSV, H.264 & HEVC, zero B-frames, real-time bitrate control, 0 MB/s PCIe CPU readback).
  - **Dedicated Pure-D3D11 Flip-Model 240 Hz Viewer**: `IDXGISwapChain3` (`FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`) + HLSL NV12→RGB shader; pauses `egui` repaints (0 Hz) in fullscreen; native `WM_INPUT` raw mouse/keyboard capture, `Ctrl+Alt+Shift+G` `ClipCursor` lock, and `Ctrl+Alt+Shift+Q` safe exit.
  - **Head-of-Line-Free Encrypted UDP (`W2U` / `W2I`)**: P-256 ECDH + RFC 5869 HKDF-SHA256 (bound to the 4-digit SAS) + zero-allocation in-place **AES-128-GCM**, striped XOR FEC, 4-slot zero-alloc reassembler ring, 8-frame selective NACK ring (`RTT < 4 ms` NACK / `≥ 4 ms` immediate IDR), 50 Hz delay-gradient congestion control, `CreateWaitableTimerExW(HIGH_RESOLUTION)` pacing, 24-byte `W2I` binary input with USB HID 6-KRO reconciliation, and automatic 250 ms fallback to TCP DirectStream.
  - **Android High-Refresh & HW HEVC**: Unlocked 144 Hz / 165 Hz panels, hardware `video/hevc` encode/decode, and Android 8+ `requestPointerCapture()` relative mouse capture.
- **Real-Time Low-Latency System Audio**:
  - **48 kHz Stereo 10 ms IMA-ADPCM (`487 B/pkt`) + PCM16**: Self-synchronizing packet blocks fit inside a single encrypted `W2U` UDP datagram (`0x07`) or DirectStream TCP `"WA"` frame—single-packet loss never desynchronizes subsequent audio (~43 dB steady-state SNR).
  - **Native Platform Backends**: Windows pure-COM **WASAPI Loopback & Render** (zero `.lib` linking), **Android 10+ `AudioPlaybackCapture`** + low-latency `AudioTrack`, and **Linux PipeWire / PulseAudio** (`parec` / `pacat`, musl-safe; macOS compile-safe adapter stub).
- **Streamer / Privacy Mask Mode**:
  - One-click eye toggle masks local IPv4/IPv6/Overlay addresses, offline connection codes, and renders an opaque privacy shield over QR codes—while Copy buttons still copy real endpoints off-screen so you can share safely during livestreams or screen recordings.

### Verified Test Environment & Benchmarks

All `v1.2.0` builds, protocols, and GPU/audio pipelines were verified on the following software & hardware matrix:

| Test Node / Target | OS & Toolchain | Hardware & Media Capabilities | Verified Scope |
|---|---|---|---|
| **Windows Desktop (Live Host & Controller)** | Windows 10/11 x86_64 · Rust 1.78+ (`x86_64-pc-windows-gnu` & CI `msvc`) | **NVIDIA GeForce RTX 5060 Ti** · `1920×1080 @ 144 Hz` · DXGI 1.5 · HW H.264/HEVC MFT encoder & DXVA H.264 decoder · WASAPI Loopback & Render | Zero-copy 240 FPS GPU MFT benchmark, live WASAPI loopback/render test, headless `str0m` DTLS-SRTP self-test, 80 workspace Rust tests |
| **Android Device (Live USB QA)** | **Android 16** (`API 36`) · JDK 17+ / Gradle · `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` | **realme RMX3888** · `1264×2780 @ 144 Hz` OLED · Qualcomm `c2.qti.hevc.decoder.low_latency` · `AudioPlaybackCapture` + Low-Latency `AudioTrack` | Release APK (`versionCode=7`, `1.2.0`) cold-boot & runtime stability, 40 unit tests (incl. bit-exact Rust↔Kotlin HKDF-SHA256 & IMA-ADPCM vectors), `lintDebug` + `lintVitalRelease` |
| **Linux (x86_64)** | Static `x86_64-unknown-linux-musl` + CI `ubuntu-latest` (`gnu`) | X11 (`XShm`/`XTest`), Wayland (`xdg-desktop-portal` + PipeWire), `parec`/`pacat` audio | Full Release binary build + `clippy -D warnings` |
| **macOS (Apple Silicon / Intel)** | `aarch64-apple-darwin` cross-check + CI `macos-15` | CoreGraphics / ScreenCaptureKit / `w2w.app` bundle (`Info.plist`) | Zero-warning compile check + `Info.plist` hygiene verification |

**Measured Gaming Mode Pipeline (`1920×1080 → 1920×1080`, Windows x86_64 Release, RTX 5060 Ti)**:

| Codec / Subsystem | Encode / Process Latency | `W2U` AES-128-GCM + Reassembly | Hardware Decode | End-to-End Pipeline (Sustained) | Process RSS / Bandwidth |
|---|---|---|---|---|---|
| **H.264 (`NVIDIA H.264 Encoder MFT`)** | **1.405 ms** (711.7 FPS ceiling) | **0.009 ms** | **0.145 ms** (6,890.6 FPS) | **1.561 ms/frame (640.8 FPS)** | **75.9 MiB RSS** |
| **HEVC (`NVIDIA HEVC Encoder MFT`)** | **1.949 ms** (513.1 FPS ceiling) | **0.009 ms** | — *(auto-negotiated per peer)* | **1.965 ms/frame (508.8 FPS)** | **78.9 MiB RSS** |
| **System Audio (48 kHz Stereo IMA-ADPCM)** | **10 ms** self-sync block | Fits in 1 `W2U 0x07` UDP packet | Zero-alloc decode (**43.01 dB SNR**) | **<15 ms** audio pipeline | **487 B/pkt (~390 kbps)** |

> **Note on Windows HEVC Decode**: On Windows PCs without the Microsoft Store *HEVC Video Extensions*, w2w automatically probes `DisplayCapabilities.supports_hevc` and negotiates H.264 for PC↔PC decode while still using hardware HEVC when streaming to capable Android decoders (such as Qualcomm `c2.qti.hevc.decoder.low_latency`).

---

## System Requirements & Performance Tiers

### Software & OS Requirements

| Platform | Minimum OS | Video Capture / Decode | System Audio Streaming | Remote Input |
|---|---|---|---|---|
| **Windows** | Windows 10 (1903+) / Windows 11 (x86_64) | DXGI 1.5 (`DuplicateOutput1`) + Media Foundation HW MFT (fallback: GDI + OpenH264/JPEG) | Native WASAPI Loopback & Render (built-in, zero extra drivers) | `SendInput` + `WM_INPUT` Raw Input & `ClipCursor` |
| **Linux** | Modern x86_64 distro (X11 or Wayland) | X11 `XShm` / Wayland `xdg-desktop-portal` + PipeWire | `pipewire-pulse` or `pulseaudio-utils` (`parec` / `pacat`) | X11 `XTest` / Wayland portal |
| **macOS** | macOS 12.3+ (Apple Silicon or Intel) | Screen Recording API | Compile-safe stub in `v1.2.0` (native CoreAudio tap planned) | Accessibility API (`CGEvent`) |
| **Android** | Android 8.0+ (API 26); **Android 10+ (API 29)** for host audio | `MediaProjection` + hardware `MediaCodec` (`video/avc` & `video/hevc`) | Host: Android 10+ `AudioPlaybackCapture` (`RECORD_AUDIO`) · Controller: Low-Latency `AudioTrack` | Accessibility Service (host) · Touch/Trackpad/`requestPointerCapture()` (controller) |

### Hardware & Network Performance Profiles

| Usage Tier | Target Resolution & FPS | Target End-to-End Latency | Recommended Hardware | Recommended Network |
|---|---|---|---|---|
| **Standard Office / Remote Support** | 720p–1080p @ 30–60 FPS | 25–60 ms | Any dual-core x86_64/ARM64 CPU, 256 MiB free RAM | Wi-Fi 5 (5 GHz) or broadband, ≥ 5–10 Mbps, RTT < 35 ms |
| **High-Refresh Cross-Device (Phone / Tablet ↔ PC)** | 1080p @ 120–165 FPS | 12–25 ms | Desktop GPU with HW H.264/HEVC MFT + 120–165 Hz Android device with HW `MediaCodec` | Wi-Fi 6 / 6E (5 GHz / 6 GHz) or wired LAN, 15–25 Mbps, RTT < 10 ms |
| **Gaming Mode (PC ↔ PC / High-End Mobile)** | **1080p → 1080p @ 240 FPS** | **< 20 ms** (local LAN < 8 ms) | **Host**: DXGI 1.5 GPU with HW Media Foundation Async MFT (NVIDIA GTX 10-series+/RTX, AMD RX 500+/6000+/7000+, Intel UHD/Arc) · **Controller**: D3D11 GPU + 144–240 Hz display | **Wired Gigabit Ethernet** or congestion-free Wi-Fi 6E, **20–40 Mbps**, **RTT < 5 ms**, UDP unblocked (for `W2U`/`W2I`) |

---

## Transport Encryption Matrix

w2w supports three transport paths across different network and latency tiers. Their exact cryptographic properties are documented transparently below:

| Transport Path | Wire Magic / Protocol | Confidentiality & Integrity | When Used |
|---|---|---|---|
| **Desktop WebRTC (`str0m`)** | ICE / DTLS-SRTP + SCTP DataChannel | **E2EE: DTLS-SRTP** (ephemeral certs + DTLS fingerprint bound in signaling) | Offline compact code (`w2w1:...`) cross-Internet & WebRTC sessions |
| **Gaming Mode UDP** | `"W2U"` (media/FEC/NACK/audio) & `"W2I"` (24B binary input) | **E2EE: P-256 ECDH + RFC 5869 HKDF-SHA256 (bound to 4-digit SAS) + AES-128-GCM** + 64-packet anti-replay window | Gaming Mode 240 Hz direct UDP channel negotiated over control link |
| **Legacy DirectStream TCP** | `"WK"` (JSON control), `"W2"` (video), `"WA"` (audio) | **Cleartext TCP** — relies on trusted LAN or Overlay VPN encryption (Tailscale / WireGuard / EasyTier / ZeroTier) | LAN / Overlay direct TCP fallback & Android↔Desktop direct connect |

> **Security Note**: DirectStream TCP (`WK`/`W2`/`WA`) is intentionally unencrypted at the application layer in `v1.2.0` and should only be used on trusted LANs or encrypted Overlay networks (WireGuard / Tailscale / EasyTier). Application-layer TLS/AEAD encapsulation for DirectStream TCP is tracked on the roadmap—see [SECURITY.md](SECURITY.md).

---

## Connectivity Tiers

Pure serverless P2P reachability is bounded by real-world network physics (CGNAT, carrier IPv6 firewalls, router conntrack timeouts, and strict UDP-blocking enterprise firewalls):

| Network Scenario | Platform Matrix | Expected Reachability | Guarantee Tier |
|---|---|---|---|
| **Same LAN** | Any 4×4 (including Android host) | **~100%** | **Core guarantee** (UDP `47820` auto-discovery, zero copy-paste) |
| **Existing Overlay (Tailscale / ZeroTier / EasyTier / WireGuard)** | Any 4×4 (including cellular Android) | **~95%+** | **Core guarantee** (auto-detects virtual NICs; never hijacks Android `VpnService`) |
| **Home Broadband ↔ Home Broadband / Wi-Fi Android (same ISP)** | 4×4 | ~65%–80% (verify with `w2w-netcheck`) | Best-effort direct P2P + structured diagnostics |
| **Home Broadband ↔ Home Broadband (cross-ISP)** | 4×4 | ~55%–70% (verify with `w2w-netcheck`) | Best-effort direct P2P + structured diagnostics |
| **Cellular Controller → Home Broadband Host** | Android / Laptop → Desktop | ~45%–60% (verify with `w2w-netcheck`) | Best-effort direct P2P + structured diagnostics |
| **Any Peer → 4G/5G Cellular Android Host** | Any → Cellular Android | **<20%–40%** (depends on mobile IPv6 inbound & background survival) | **Not guaranteed** — switch to Wi-Fi or use an Overlay VPN |
| **Strict Firewall (Enterprise / Campus / Hotel)** | Any | **0%–15%** | **Not guaranteed** when non-DNS UDP is blocked |

Whenever any path fails, w2w emits a structured **`DiagnosticTriplet`** (`local_net`, `remote_net`, `failure_reason`, `suggested_action`) explaining the root cause and recommended recovery action.

---

## Security Architecture

w2w is designed for global transparency, user consent, and minimal OS attack surface:

1. **On-Demand Listening**: Hosts do not bind open network ports while idle. Listening sockets are created only when the user explicitly starts hosting and closed immediately on disconnect.
2. **Mandatory Local Confirmation + 4-Digit SAS**: Incoming sessions require manual host approval after verifying the peer name and 4-digit Short Authentication String (SAS). No silent unattended control is provided.
3. **Lock-Free Consent Enforcement**: `HostConsentGuard` maintains an `AtomicBool` fast path enforced on every `W2I` 1000 Hz gaming input packet as well as standard control messages.
4. **Always-Visible Sharing Indicator**: Active host sessions display a persistent desktop status banner or an Android `foregroundServiceType="mediaProjection"` notification with one-click disconnect.
5. **Streamer / Privacy Mask Mode**: Masks IPv4/IPv6/Overlay endpoints, offline codes, and QR codes on screen without breaking clipboard copy workflows.
6. **Zero Kernel Drivers & OS Respect**: No kernel-mode drivers, no black-screen curtain mode, no Android `VpnService` hijacking, and no bypass of OS security boundaries (Windows UAC / lock screen, Android `FLAG_SECURE`).

Full details and vulnerability reporting procedures are in [SECURITY.md](SECURITY.md).

---

## Documentation Map

- [ARCHITECTURE.md](ARCHITECTURE.md) — Crate/package Mermaid DAGs, Gaming Mode & Audio pipeline, complete wire protocol reference, and `unsafe` boundary map.
- [SPEC.md](SPEC.md) — Concise `v1.2.0` technical specification and platform capability matrix.
- [SECURITY.md](SECURITY.md) — Transport encryption matrix, session security invariants, and disclosure policy.
- [CONTRIBUTING.md](CONTRIBUTING.md) — Development setup, quality gates, module boundaries, and PR checklist.
- [CHANGELOG.md](CHANGELOG.md) — Version history (`v1.2.0`, `v1.1.0`, `v1.0.4`, `v1.0.0`).
- [docs/adr/README.md](docs/adr/README.md) — Architecture Decision Records (ADRs).

---

## Download & Usage

### 1. Release Artifacts

Download platform packages and `SHA256SUMS.txt` from **GitHub Releases**:

| Platform | Artifact | Contents |
|---|---|---|
| **Windows (x86_64)** | `w2w-v1.2.0-windows-x86_64.zip` | `w2w-desktop.exe`, `w2w-netcheck.exe`, `README.md`, `LICENSE` |
| **Linux (x86_64)** | `w2w-v1.2.0-linux-x86_64.tar.gz` | `w2w-desktop`, `w2w-netcheck`, `w2w.desktop`, `install.sh`, icons, `README.md`, `LICENSE` |
| **macOS (Apple Silicon / Intel)** | `w2w-v1.2.0-macos-{arm64,x86_64}.{dmg,tar.gz}` | `w2w.app` (`w2w-desktop`, `w2w-netcheck`, complete `Info.plist`) |
| **Android (Universal)** | `w2w-v1.2.0-android-universal.apk` | Universal APK bundling `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` |

Verify checksums before running:

```powershell
# Windows (PowerShell)
Get-FileHash .\w2w-v1.2.0-windows-x86_64.zip -Algorithm SHA256
```

```bash
# Linux
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS
shasum -a 256 -c SHA256SUMS.txt
```

### 2. Linux Desktop Entry Installation

```bash
tar -xzf w2w-v1.2.0-linux-x86_64.tar.gz
cd w2w-v1.2.0-linux-x86_64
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
4. When a controller dials in, **verify the peer name and 4-digit SAS code** in the incoming confirmation dialog, then click **Allow**. An always-visible sharing banner/notification remains active with a one-click **Disconnect** button.

#### Step B — Connect from Controller (3 Ways)

1. **LAN Auto-Discovery (Zero Copy-Paste)**: Put both devices on the same Wi-Fi/Ethernet → open the **Connect** tab → click the peer discovered via UDP `47820`.
2. **Direct IP / Overlay Network**: Enter the host's LAN IPv4/IPv6 or Overlay IP (Tailscale / ZeroTier / EasyTier / WireGuard are auto-detected and prioritized) and click **Connect**.
3. **QR Code or Offline Compact Code (`w2w1:...`)**:
   - **Android Controller**: Tap **Scan QR** to scan the host's QR code directly.
   - **Desktop Controller**: Drag-and-drop a QR screenshot onto the window, paste a QR image from clipboard, or exchange `w2w1:...` Offer/Answer codes via any chat app for cross-Internet `str0m` WebRTC DTLS-SRTP sessions.

#### Step C — Remote Viewer, Gaming Mode & Hotkeys

- **Adaptive Aspect Ratio & Viewport**:
  - **Desktop Viewer**: Switch between **Fit** (letterboxed, zero distortion), **Fill**, **Rotate (0°/90°/180°/270°)**, and **Zoom** right from the top HUD toolbar.
  - **Android Viewer**: Switch **Fit / Fill**, lock orientation (**Auto / Landscape / Portrait**), and toggle between **Direct Touch** and **Virtual Trackpad** mode (ideal when controlling a PC from a phone).
- **Gaming Mode (1080p @ 240 FPS Zero-Copy)**:
  - Toggle **Gaming Mode** ON in the Viewer HUD to negotiate the encrypted `W2U`/`W2I` UDP channel and hardware zero-copy pipeline.
  - On **Windows**, click **Fullscreen D3D11 240Hz** to open the dedicated Flip-Model Direct3D 11 viewer (pauses `egui` at 0 Hz for minimal CPU/GPU overhead):
    - **`Ctrl + Alt + Shift + G`**: Toggle **Pointer Lock** (`ClipCursor` + `WM_INPUT` relative mouse for FPS/3D games).
    - **`Ctrl + Alt + Shift + Q`**: Safe exit from fullscreen and release cursor lock immediately.
  - On **Android 8+**, connect a Bluetooth/USB mouse and tap the mouse-capture icon to enable `requestPointerCapture()` relative input.

#### Step D — Real-Time Audio & Streamer Privacy Mask Mode

- **Real-Time Audio (`🔊` / `🔇`)**: Click the audio button in the Viewer HUD (or Host panel) at any time to mute/unmute 48 kHz stereo low-latency audio streaming without interrupting video.
- **Streamer / Privacy Mask Mode (👁️)**:
  - Click the **Privacy Mask** toggle in the top bar (Desktop & Android, automatically remembered across restarts).
  - Instantly masks all visible IPv4/IPv6/Overlay addresses, direct-connect IP inputs, `w2w1:...` offline codes, viewer HUD peer IPs, and places an opaque privacy shield over QR codes (with a temporary **Reveal** button when needed).
  - **Copy buttons still copy the real address/code off-screen**, so streamers and presenters can connect safely during live broadcasts or screen recordings.

---

## Platform Permissions Guide

- **Windows**: Allow `w2w-desktop` through Windows Firewall (UDP `47820` discovery + ephemeral media ports). Unsigned open-source binaries may trigger SmartScreen; verify `SHA256SUMS.txt` or build from source. No kernel driver is installed (lock screen and UAC prompts are not remotely interactive).
- **macOS (12.3+)**: Grant **Screen Recording**, **Accessibility**, and **Local Network** in *System Settings → Privacy & Security*. macOS 15+ periodically re-prompts Screen Recording permission by OS design. For unnotarized builds, right-click `w2w.app` → *Open* or run `xattr -dr com.apple.quarantine w2w.app`.
- **Linux**: X11 uses `XShm` / `XTest` out of the box; Wayland uses `xdg-desktop-portal` + PipeWire (interactive screen-share consent per session). For real-time audio, install `pipewire-pulse` or `pulseaudio-utils` (`parec` / `pacat`). Allow `47820/udp` in `ufw` / `firewalld` for LAN discovery.
- **Android (API 26+ / Android 13–14+)**:
  - Android 14+ requires an interactive `MediaProjection` prompt for every hosting session.
  - Android 13+ sideloaded APKs require unlocking **Restricted Settings** (*Settings → Apps → w2w → `⋮` → Allow restricted settings*) before enabling the **w2w Accessibility Service** for remote input injection.
  - Set battery usage to **Unrestricted** and keep foreground notifications enabled while hosting.
  - Grant `RECORD_AUDIO` on Android 10+ to enable internal `AudioPlaybackCapture` streaming (optional; video-only works without it).
  - Apps using `FLAG_SECURE` are blanked by Android itself and are never bypassed.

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
- **Android build dependencies**: JDK 17, Android SDK & NDK, `cargo-ndk`, and targets `aarch64-linux-android` + `armv7-linux-androideabi`.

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

### Repository Hygiene & Release Packaging

```bash
# Check for hardcoded absolute paths, private files, and valid macOS Info.plist
python3 packaging/check-hygiene.py --repo-root .

# macOS bundle (.app, .tar.gz, .dmg)
bash packaging/macos/package-macos.sh --version v1.2.0
```

```powershell
# Windows local release bundle (dist/v1.2.0/)
powershell -ExecutionPolicy Bypass -File packaging/package-release.ps1 -Version v1.2.0
```

---

## License

Licensed under the **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)**. See [LICENSE](LICENSE) for full terms.

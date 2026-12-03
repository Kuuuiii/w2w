# w2w Technical Specification (`SPEC.md`)

> **Version**: `v1.3.0` (5-Platform Interoperability + Canvas-First Immersive Viewport + Gaming Mode 240 Hz + Low-Latency A/V + Streamer Privacy Mask)
> **License**: `AGPL-3.0-only`
> **Core Principles**: Open-source · Free · Zero-login · Zero official relay · Zero official public signaling · **5-Platform Interoperability across Windows, macOS, Linux, Android, and iOS** (full Controller on all 5 platforms; interactive Host on Windows/macOS/Linux/Android; view-only ReplayKit screen & audio broadcast Host on iOS)

For module dependency graphs, dataflow diagrams, and `unsafe` boundary audits, see [ARCHITECTURE.md](ARCHITECTURE.md). For threat model and transport encryption guarantees, see [SECURITY.md](SECURITY.md).

---

## 1. System Architecture Summary

w2w follows a clean multi-layer architecture sharing a single wire protocol specification across five platforms (byte-for-byte identical in Rust, Android Kotlin, and iOS Swift):

- **`crates/w2w-proto`**: Cross-platform wire headers (`W2`, `WA`, `W2U`, `W2I`), capability flags (`CAP_*`), offline compact signaling (`w2w1:...`), 6-KRO USB HID reconciliation, zero-allocation IMA-ADPCM codec, and diagnostic triplets.
- **`crates/w2w-core`**: Multi-path discovery (LAN UDP `47820` / Overlay NIC detection / STUN / IPv6), pure-Rust Sans-I/O WebRTC (`str0m`), Gaming Mode UDP transport (`W2U`/`W2I` crypto, striped XOR FEC, 4-slot reassembler, delay-gradient CC), lock-free `HostConsentGuard`, and Android JNI exports (`--features android-jni`).
- **`crates/w2w-desktop`**: Windows, macOS, and Linux unified host + controller application (`eframe`/`egui` Canvas-First UI + decoupled controller RX/decode threads + auto-enabled pure-COM Windows DXGI/MF/D3D11/WASAPI + Linux X11 `x11rb/randr` / Wayland / PipeWire + macOS CoreGraphics/ScreenCaptureKit).
- **`crates/w2w-netcheck`**: Network reachability probe measuring IPv6 inbound reachability, NAT type, Overlay NICs, and 10-minute 2 Mbps steady-state stability with 2×20 s silent conntrack-aging windows.
- **`android/`**: Native Kotlin + Jetpack Compose app (`MediaProjection` with peer-FPS cap, `MediaCodec` H.264/HEVC incl. Kirin `OMX.hisi` keys, GLES `SurfaceTexture` zero-copy zoom/pan, DPB-safe queue, `AccessibilityService`, `AudioPlaybackCapture` + watermark-monitored `AudioTrack`, `W2wNative` JNI bridge).
- **`ios/`**: Native Swift 5.9+ / SwiftUI / UIKit app (`iOS 16.0+`, zero external dependencies) organized into `W2wCoreKit` (pure SwiftPM protocol, `CryptoKit` P-256/HKDF/AES-GCM, FEC, ADPCM, `ViewportTransform`), `W2wApp` (Canvas-First `VideoToolbox` H.264/HEVC + `AVAudioEngine` + Direct Touch/Trackpad/Pinch-Zoom/`GCKeyboard`/`GCMouse`), and `W2wBroadcastExtension` (ReplayKit view-only screen & audio Host over App Group Unix socket).

---

## 2. Discovery & Signaling Contract

1. **L1 — LAN Auto-Discovery (`47820/UDP`)**: Periodic lightweight beacon advertising `device_id`, `device_name`, `platform`, `listen_port`, `pubkey_fp`, and `overlay_ips`. Automatically paused during active Gaming Mode sessions to prevent micro-stutter.
2. **L1.5 — Existing Overlay Auto-Routing**: Scans local virtual NICs (`tailscale*`, `utun*`, `zt*`, `wg*`, `et*`, `tun*` and `100.64.0.0/10`, `fd7a:115c:a1e0::/48`) and prioritizes Overlay candidates without ever invoking or hijacking Android `VpnService`.
3. **L2 — Offline Compact Connection Code (`w2w1:...`)**:
   - Format: `w2w1:<base64url(deflate(CompactSignal))>` (~120–240 bytes, copy/paste or QR code).
   - Fields: `role` (`offer`/`answer`), `session_id`, `device_name`, `platform`, `sas_nonce`, `sdp_min` (`ice_ufrag`, `ice_pwd`, `dtls_fingerprint`, `candidates[]`).
4. **L3 — Structured Failure Diagnostics**: Every failed connection produces `DiagnosticTriplet { local_net, remote_net, failure_reason, suggested_action }`.

---

## 3. Wire Protocols & Transport Matrix

### 3.1 Transport Encryption Matrix

| Transport | Framing | Cryptographic Protection |
|---|---|---|
| WebRTC (`str0m`) | ICE / DTLS-SRTP + `w2w-ctrl` / media channels | **E2EE: DTLS-SRTP** |
| Gaming Mode UDP | `W2U` (media/FEC/NACK/audio) + `W2I` (24B binary input) | **E2EE: P-256 ECDH + RFC 5869 HKDF-SHA256 (bound to 4-digit SAS) + AES-128-GCM** + 64-packet anti-replay |
| DirectStream TCP | `WK` (control) + `W2` (video) + `WA` (audio) | **Cleartext TCP** with `Control > Audio > Video` priority queueing (intended for trusted LAN or encrypted Overlay VPN; TLS/AEAD planned) |

### 3.2 Framing Formats (Big-Endian Across All 5 Platforms)

- **Control (`WK` over DirectStream TCP / JSON over WebRTC `w2w-ctrl`)**:
  `[magic:2B="WK"][len:4B BE][JSON ControlMessage]` (max 256 KiB). Includes `AuthRequest`/`AuthDecision` (carrying `CAP_*` bitmask bits `0..10` and `platform` in `{"windows","linux","macos","android","ios"}`), `PointerEvent` (normalized `0.0..=1.0`), `KeyEvent`, `AndroidNavAction`, `DisplayInfo` (including `content_*` active rect, re-emitted on `RequestKeyframe`), `DisplayCapabilities`, `GamingChannelOffer`/`Accept`, `GamingModeConfig`, `AudioConfig`, `RequestKeyframe`, `FrameAck`, `Ping`/`Pong`, `Disconnect`.
- **Video (`W2`)**:
  24-byte header: `[magic:2B="W2"][codec:1B (1=H264, 2=JPEG, 3=RGBA, 4=HEVC, 5=AV1)][flags:1B (bit0=keyframe, bits1..2=rotation, bit3=gaming)][width:2B][height:2B][seq:4B][timestamp_ms:8B][payload_len:4B][payload...]`.
- **Real-Time Audio (`WA` over DirectStream TCP or inside `W2U` type `0x07`)**:
  20-byte header: `[magic:2B="WA"][codec:1B (1=PCM16, 2=IMA-ADPCM, 3=Opus reserved)][channels:1B (1..=2)][sample_rate_hz:2B (48000)][samples_per_channel:2B (480 = 10ms)][seq:4B][timestamp_ms_low:4B][payload_len:4B][payload...]`.
  - Default **IMA-ADPCM** 48 kHz stereo 10 ms block = `8 + 479 = 487` bytes (`20 + 487 = 507 B <= 1172 B` max single UDP plaintext), embedding per-channel initial `predictor (i16 LE)` and `step_index (0..=88)` in every block so packet loss never desynchronizes subsequent frames.
- **Gaming Mode UDP (`W2U` & `W2I`)**:
  - Path-MTU-safe max datagram `1200 B`: `12B` AAD envelope `[magic:3B][packet_type:1B][packet_seq:8B BE]` + `<= 1172B` ciphertext + `16B` AES-128-GCM tag.
  - `W2U` packet types: `0x01` MediaData (`26B` header + `<= 1146B` shard), `0x02` FecParity (`14B` header + striped XOR parity; bypassed automatically at 0% sliding-window loss), `0x03` Nack (up to 32 missing shards), `0x04` Feedback (`24B` 50 Hz EWMA delay-gradient + loss + IDR bit), `0x05`/`0x06` ProbePing/Pong (`16B` periodic RTT probe), `0x07` AudioData (`WA` frame).
  - **Handshake & Pacing**: 1000 ms send-first UDP handshake + shard pacing + sliding-window packet-loss estimation with zero-loss FEC bypass; automatic TCP DirectStream fallback when UDP is blocked.
  - `W2I` opcodes (`24B` fixed plaintext): `0x01` `MouseRel`, `0x02` `MouseAbs`, `0x03` `KeyScan` (USB HID Usage Page `0x07` + 6-KRO active key snapshot), `0x04` `GamepadState`.
  - **Monotonic Microsecond Clock Contract**: Sender stamps `timestamp_us` from its local monotonic clock; receiver echoes `timestamp_us` verbatim into `FeedbackPacket::echoed_ts_us`; sender computes RTT exclusively on its own clock.

---

## 4. Canvas-First Viewport, Gaming Mode 240 Hz, Low-Latency A/V & Privacy Mask

- **Cross-Platform Canvas-First Immersive Viewport (P0 / P1 / P2)**:
  - **Android**: True fullscreen immersive (hidden system bars, eliminated `Scaffold` gray border / duplicate `statusBarsPadding`), landscape `FIT` horizontal cutout avoidance with zero vertical margins, draggable edge-snapping auto-fading floating pill, 12dp Edge Snap, `systemGestureExclusionRects` accidental-back prevention, and zero-copy GLES `SurfaceTexture` pinch-to-zoom & `FILL` panning.
  - **Desktop (`egui`)**: Zero-border single-row compact toolbar when connected, cross-platform one-key immersive fullscreen (`Ctrl+Alt+Shift+F`), draggable top micro-handle HUD, cursor-anchored zoom, `Fill` mode panning, `Ctrl` Win-key misfire fix, and `DisplayInfo.content_*` rect integration.
  - **Windows D3D11 Fullscreen Viewer**: Multi-monitor positioning & DPI response, unlocked-cursor `MouseAbs` click mapping, HLSL UV rotation & cropping, and a 3-second hotkey hint banner.
  - **iOS (`W2wApp`)**: Pure-black Canvas-First `VideoToolbox` immersive viewer with draggable floating pill, Direct Touch / Trackpad / Pinch-Zoom / 12pt Edge Snap / `GCKeyboard` & `GCMouse`.
  - **Host Multi-Display Alignment**: Windows DXGI primary `(0,0)` monitor selection + runtime `PerMonitorV2` DPI fallback, Linux X11 `x11rb/randr` primary monitor capture, Android Host `rotationDeg=0` deduplication, and `RequestKeyframe` re-emitting `DisplayInfo`.
- **240 FPS / <20 ms & Cross-Device Low-Latency A/V Optimizations**:
  - **Windows Auto Zero-Copy GPU & Decoupled Controller**: Auto-enabled DXGI Zero-Copy + NVENC/AMF/QSV HW MFT encoding and H.264 `MfHwDecoder`; decoupled PC Controller receive & decode threads; eliminated Windows D3D11 15.6 ms `thread::sleep` trap and single-slot DPB overwrite; `CtrlGamingUdpChannel` EWMA delay-gradient tracking & periodic RTT probing.
  - **Android Peer-FPS Cap & A/V Stability**: Android Host enforces peer refresh rate via `KEY_MAX_FPS_TO_ENCODER` + `Surface.setFrameRate` (eliminating 144 Hz → 60 Hz frame oversending and bitrate doubling); Controller adds HiSilicon Kirin (`OMX.hisi`) low-latency keys, DPB-safe recovery queue (eliminating P-frame corruption & IDR storms), `ControllerAudioPlayer` buffer-watermark auto-recovery, and TCP `Control > Audio > Video` priority queue.
- **Audio Backends**:
  - Windows: Pure-COM WASAPI Loopback capture + shared-mode low-latency render (`ole32.dll` dynamic loader).
  - Android: Android 10+ `AudioPlaybackCapture` (`USAGE_MEDIA | USAGE_GAME | USAGE_UNKNOWN`, requires `RECORD_AUDIO`) + low-latency `AudioTrack` with watermark recovery.
  - iOS: `AVAudioEngine` low-latency IMA-ADPCM render + ReplayKit audio broadcast over App Group Unix socket.
  - Linux: PipeWire / PulseAudio subprocess pipes (`parec` / `pacat`, zero C audio library dependencies).
  - macOS: Compile-safe stub adapter (native ScreenCaptureKit / CoreAudio planned).
- **Streamer / Privacy Mask Mode**: One-click UI toggle masking IPv4/IPv6/Overlay addresses, offline codes, and QR codes (opaque shield) across Desktop, Android, and iOS while keeping clipboard copy functional.

---

## 5. Platform Implementation Boundaries

| Platform | Controller (View + Input) | Host (Capture + Inject + Audio) | Release / Build Artifact |
|---|---|---|---|
| **Windows (x86_64)** | `egui` Canvas-First + D3D11 Flip-Model 240 Hz viewer (HLSL UV rot/crop, `WM_INPUT`, `MouseAbs`) + `MfHwDecoder` + WASAPI Render | Auto DXGI Primary `(0,0)` / `PerMonitorV2` + MF Async MFT / OpenH264 + `SendInput` + WASAPI Loopback | `w2w-vX.Y.Z-windows-x86_64.zip` |
| **Linux (x86_64)** | `egui` Canvas-First + PipeWire/PulseAudio `pacat` | X11 (`XShm` via `x11rb/randr` primary / `XTest`) + Wayland (`xdg-desktop-portal` / PipeWire) + OpenH264 + `parec` | `w2w-vX.Y.Z-linux-x86_64.tar.gz` |
| **macOS (arm64 / x86_64)** | `egui` Canvas-First | CoreGraphics / ScreenCaptureKit + `CGEvent` + OpenH264 | `w2w-vX.Y.Z-macos-{arm64,x86_64}.{dmg,tar.gz}` |
| **Android (arm64-v8a / armeabi-v7a)** | Kotlin/Compose Canvas-First + `MediaCodec` H.264/HEVC (incl. `OMX.hisi`) → GLES `SurfaceTexture` (up to 165 Hz) + `requestPointerCapture()` + `AudioTrack` | `MediaProjection` + `ForegroundService` + `MediaCodec` (peer-FPS cap) + `AccessibilityService` + `AudioPlaybackCapture` | `w2w-vX.Y.Z-android-universal.apk` |
| **iOS & iPadOS (16.0+, arm64)** | SwiftUI/UIKit Canvas-First + `VideoToolbox` H.264/HEVC (`AVSampleBufferDisplayLayer`) + `AVAudioEngine` + Direct Touch / Trackpad / Pinch-Zoom / `GCKeyboard` & `GCMouse` | ReplayKit `W2wBroadcastExtension` (`VTCompressionSession` + IMA-ADPCM over App Group Unix socket); **View-only screen & audio broadcast** (no remote touch injection per iOS OS sandbox) | Source build via `ios/project.yml` (Xcode 15+ & XcodeGen; verified on `macos-15` CI) |

---

## 6. Explicit Non-Goals

- No official relay servers or official public signaling infrastructure.
- No Windows kernel-mode drivers (no lock-screen or UAC prompt remote interaction).
- No silent unattended host control or black-screen curtain mode.
- No region-specific compliance popups or anti-fraud messaging (neutral global design).
- No bypass of OS security boundaries (Android `FLAG_SECURE`, Android 14+ per-session `MediaProjection` consent, macOS TCC, or Apple iOS OS sandbox—non-jailbroken iOS hosts provide view-only ReplayKit broadcast without global touch injection).
- No guarantee of pure serverless P2P reachability to 4G/5G cellular Android/iOS hosts (recommend Wi-Fi or Overlay VPN).

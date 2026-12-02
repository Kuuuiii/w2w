# w2w Technical Specification (`SPEC.md`)

> **Version**: `v1.2.0` (4×4 Cross-Platform Baseline + Gaming Mode 240 Hz + Real-Time Audio + Streamer Privacy Mask)
> **License**: `AGPL-3.0-only`
> **Core Principles**: Open-source · Free · Zero-login · Zero official relay · Zero official public signaling · **Full 4×4 Host & Controller interoperability across Windows, macOS, Linux, and Android**

For module dependency graphs, dataflow diagrams, and `unsafe` boundary audits, see [ARCHITECTURE.md](ARCHITECTURE.md). For threat model and transport encryption guarantees, see [SECURITY.md](SECURITY.md).

---

## 1. System Architecture Summary

w2w follows a three-layer architecture sharing a single pure-Rust protocol and P2P core across four platforms:

- **`crates/w2w-proto`**: Cross-platform wire headers (`W2`, `WA`, `W2U`, `W2I`), capability flags (`CAP_*`), offline compact signaling (`w2w1:...`), 6-KRO USB HID reconciliation, zero-allocation IMA-ADPCM codec, and diagnostic triplets.
- **`crates/w2w-core`**: Multi-path discovery (LAN UDP `47820` / Overlay NIC detection / STUN / IPv6), pure-Rust Sans-I/O WebRTC (`str0m`), Gaming Mode UDP transport (`W2U`/`W2I` crypto, striped XOR FEC, 4-slot reassembler, delay-gradient CC), lock-free `HostConsentGuard`, and Android JNI exports (`--features android-jni`).
- **`crates/w2w-desktop`**: Windows, macOS, and Linux unified host + controller application (`eframe`/`egui` + platform capture/injection + pure-COM Windows DXGI/MF/D3D11/WASAPI + Linux X11/Wayland/PipeWire + macOS CoreGraphics/ScreenCaptureKit).
- **`crates/w2w-netcheck`**: Network reachability probe measuring IPv6 inbound reachability, NAT type, Overlay NICs, and 10-minute 2 Mbps steady-state stability with 2×20 s silent conntrack-aging windows.
- **`android/`**: Native Kotlin + Jetpack Compose 4×4 app (`MediaProjection`, `MediaCodec` H.264/HEVC, `SurfaceView` 144/165 Hz, `AccessibilityService`, `AudioPlaybackCapture` + low-latency `AudioTrack`, `W2wNative` JNI bridge).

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
| DirectStream TCP | `WK` (control) + `W2` (video) + `WA` (audio) | **Cleartext TCP** (intended for trusted LAN or encrypted Overlay VPN; TLS/AEAD planned) |

### 3.2 Framing Formats (Big-Endian Across All 4 Platforms)

- **Control (`WK` over DirectStream TCP / JSON over WebRTC `w2w-ctrl`)**:
  `[magic:2B="WK"][len:4B BE][JSON ControlMessage]` (max 256 KiB). Includes `AuthRequest`/`AuthDecision` (carrying `CAP_*` bitmask bits `0..10`), `PointerEvent` (normalized `0.0..=1.0`), `KeyEvent`, `AndroidNavAction`, `DisplayInfo`, `DisplayCapabilities`, `GamingChannelOffer`/`Accept`, `GamingModeConfig`, `AudioConfig`, `RequestKeyframe`, `FrameAck`, `Ping`/`Pong`, `Disconnect`.
- **Video (`W2`)**:
  24-byte header: `[magic:2B="W2"][codec:1B (1=H264, 2=JPEG, 3=RGBA, 4=HEVC, 5=AV1)][flags:1B (bit0=keyframe, bits1..2=rotation, bit3=gaming)][width:2B][height:2B][seq:4B][timestamp_ms:8B][payload_len:4B][payload...]`.
- **Real-Time Audio (`WA` over DirectStream TCP or inside `W2U` type `0x07`)**:
  20-byte header: `[magic:2B="WA"][codec:1B (1=PCM16, 2=IMA-ADPCM, 3=Opus reserved)][channels:1B (1..=2)][sample_rate_hz:2B (48000)][samples_per_channel:2B (480 = 10ms)][seq:4B][timestamp_ms_low:4B][payload_len:4B][payload...]`.
  - Default **IMA-ADPCM** 48 kHz stereo 10 ms block = `8 + 479 = 487` bytes (`20 + 487 = 507 B <= 1172 B` max single UDP plaintext), embedding per-channel initial `predictor (i16 LE)` and `step_index (0..=88)` in every block so packet loss never desynchronizes subsequent frames.
- **Gaming Mode UDP (`W2U` & `W2I`)**:
  - Path-MTU-safe max datagram `1200 B`: `12B` AAD envelope `[magic:3B][packet_type:1B][packet_seq:8B BE]` + `<= 1172B` ciphertext + `16B` AES-128-GCM tag.
  - `W2U` packet types: `0x01` MediaData (`26B` header + `<= 1146B` shard), `0x02` FecParity (`14B` header + striped XOR parity), `0x03` Nack (up to 32 missing shards), `0x04` Feedback (`24B` 50 Hz delay-gradient + loss + IDR bit), `0x05`/`0x06` ProbePing/Pong (`16B`), `0x07` AudioData (`WA` frame).
  - `W2I` opcodes (`24B` fixed plaintext): `0x01` `MouseRel`, `0x02` `MouseAbs`, `0x03` `KeyScan` (USB HID Usage Page `0x07` + 6-KRO active key snapshot), `0x04` `GamepadState`.
  - **Monotonic Microsecond Clock Contract**: Sender stamps `timestamp_us` from its local monotonic clock; receiver echoes `timestamp_us` verbatim into `FeedbackPacket::echoed_ts_us`; sender computes RTT exclusively on its own clock.

---

## 4. Gaming Mode, Audio & Privacy Mask Features

- **Windows Zero-Copy GPU Pipeline**: Single-adapter `IDXGIOutput5::DuplicateOutput1` → `ID3D11VideoProcessorBlt` (NV12) → Media Foundation Async Hardware MFT (NVENC/AMF/QSV, H.264/HEVC, 0 B-frames) → `W2U` UDP → DXVA/MFT hardware decode → dedicated pure-D3D11 Flip-Model 240 Hz viewer (`ALLOW_TEARING`, `WAITABLE_OBJECT`, HLSL NV12→RGB, `WM_INPUT` raw input, `Ctrl+Alt+Shift+G` cursor lock, `Ctrl+Alt+Shift+Q` safe exit).
- **Audio Backends**:
  - Windows: Pure-COM WASAPI Loopback capture + shared-mode low-latency render (`ole32.dll` dynamic loader).
  - Android: Android 10+ `AudioPlaybackCapture` (`USAGE_MEDIA | USAGE_GAME | USAGE_UNKNOWN`, requires `RECORD_AUDIO`) + low-latency `AudioTrack`.
  - Linux: PipeWire / PulseAudio subprocess pipes (`parec` / `pacat`, zero C audio library dependencies).
  - macOS: Compile-safe stub adapter (native ScreenCaptureKit / CoreAudio planned).
- **Streamer / Privacy Mask Mode**: One-click UI toggle masking IPv4/IPv6/Overlay addresses, offline codes, and QR codes (opaque shield) across desktop and Android while keeping clipboard copy functional.

---

## 5. Platform Implementation Boundaries

| Platform | Controller (View + Input) | Host (Capture + Inject + Audio) | Release Artifact |
|---|---|---|---|
| **Windows (x86_64)** | `egui` + D3D11 Flip-Model 240 Hz viewer + `WM_INPUT` + WASAPI Render | DXGI Duplication + MF Async MFT / OpenH264 + `SendInput` + WASAPI Loopback | `w2w-vX.Y.Z-windows-x86_64.zip` |
| **Linux (x86_64)** | `egui` + PipeWire/PulseAudio `pacat` | X11 (`XShm`/`XTest`) + Wayland (`xdg-desktop-portal` / PipeWire) + OpenH264 + `parec` | `w2w-vX.Y.Z-linux-x86_64.tar.gz` |
| **macOS (arm64 / x86_64)** | `egui` | CoreGraphics / ScreenCaptureKit + `CGEvent` + OpenH264 | `w2w-vX.Y.Z-macos-{arm64,x86_64}.{dmg,tar.gz}` |
| **Android (arm64-v8a / armeabi-v7a)** | Kotlin/Compose + `MediaCodec` H.264/HEVC → `SurfaceView` (up to 165 Hz) + `requestPointerCapture()` + `AudioTrack` | `MediaProjection` + `ForegroundService` + `MediaCodec` + `AccessibilityService` + `AudioPlaybackCapture` | `w2w-vX.Y.Z-android-universal.apk` |

---

## 6. Explicit Non-Goals

- No official relay servers or official public signaling infrastructure.
- No Windows kernel-mode drivers (no lock-screen or UAC prompt remote interaction).
- No silent unattended host control or black-screen curtain mode.
- No region-specific compliance popups or anti-fraud messaging (neutral global design).
- No bypass of OS security boundaries (Android `FLAG_SECURE`, Android 14+ per-session `MediaProjection` consent, macOS TCC).
- No guarantee of pure serverless P2P reachability to 4G/5G cellular Android hosts (recommend Wi-Fi or Overlay VPN).

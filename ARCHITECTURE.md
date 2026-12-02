# w2w Architecture Guide

This document describes the module boundaries, dependency graphs, Gaming Mode + Real-Time Audio dataflow, wire protocol contracts, and `unsafe` isolation invariants of **w2w (`v1.2.0`)**.

---

## 1. Rust Workspace Acyclic DAG (`crates/`)

The Rust workspace is organized as a strict 4-crate acyclic dependency graph. Leaf crates never import UI, platform OS handles, or networking runtimes.

```mermaid
flowchart TD
    proto["w2w-proto (Wire Framing, Control, Audio IMA-ADPCM, W2U/W2I, 6-KRO, Signal, Diagnostics)"]
    core["w2w-core (str0m WebRTC, LAN/Overlay/STUN Discovery, gaming_udp, HostConsentGuard, android-jni FFI)"]
    netcheck["w2w-netcheck (Network Reachability & 10-Min Conntrack Probe CLI)"]

    subgraph desktop["w2w-desktop (Windows / macOS / Linux Host & Controller)"]
        win_com["win_com (Pure-Rust COM, D3D11, DXGI, MF, Dynamic DLL Loaders)"]
        platform["platform (Win/Linux/macOS Capture & Input Injection + Synthetic)"]
        gpu_win["gpu_win (DXGI DuplicateOutput1, MF Async MFT Enc/Dec, D3D11 Flip-Model Viewer)"]
        audio["audio (Windows WASAPI, Linux parec/pacat, macOS stub, NullAudioPlayer)"]
        codec["codec (OpenH264, JPEG, YUV)"]
        direct_stream["direct_stream (Framed TCP W2/WA/WK Listener & Framing)"]
        gaming_transport["gaming_transport (Host & Controller W2U/W2I Session Drivers)"]
        session["session (Host/Controller Orchestration, WebRTC/Direct/Gaming Switching)"]
        i18n["i18n (zh / en / ja Localization)"]
        ui["ui (eframe/egui Views, QR, Privacy Mask, HUD)"]

        platform --> win_com
        gpu_win --> win_com
        audio --> win_com
        gaming_transport --> gpu_win
        gaming_transport --> audio
        gaming_transport --> platform
        session --> platform
        session --> gpu_win
        session --> audio
        session --> codec
        session --> direct_stream
        session --> gaming_transport
        ui --> session
        ui --> i18n
    end

    core --> proto
    netcheck --> core
    netcheck --> proto
    desktop --> core
    desktop --> proto
```

### Key Crate Invariants
- **`w2w-proto`** has zero OS or socket dependencies; all multi-byte wire headers use big-endian (network byte order) to guarantee byte-for-byte parity with Android Kotlin `ByteBuffer`.
- **`w2w-core`** exposes both an `rlib` (for desktop and `w2w-netcheck`) and a `cdylib` (`libw2w_core.so`, gated behind `--features android-jni`).
- **`win_com/`** inside `w2w-desktop` is a strict leaf module depending only on `std` and `windows-sys`, shared by `platform::windows`, `gpu_win`, and `audio::windows` without any circular imports or external `.lib` linking.

---

## 2. Android Unidirectional Package DAG (`android/app/src/main/java/com/w2w/app/`)

Android enforces a strict top-down unidirectional dependency graph so Compose UI layers never invoke sockets, `MediaCodec`, or JNI directly.

```mermaid
flowchart TD
    ui["ui (HomeScreen, HostScreen, ViewerScreen, LogsScreen, QrScannerOverlay, components, theme)"]
    state["state (W2wViewModel, Privacy Mask, Audio/Gaming StateFlows)"]
    controller["controller (ControllerSessionManager, VideoDecoderRenderer, ControllerInputDispatcher, AnnexBNalAndJpegHelper)"]
    host["host (HostSessionController, HostTcpAcceptor, HostVideoEncoder, ScreenCaptureService, RemoteInputAccessibilityService)"]
    network["network (P2pTransport, GamingUdpTransport, GamingCrypto, GamingFecAndReassembly, GamingCongestionController, LanDiscoveryManager, OverlayScanner, HidInputMapper)"]
    media["media (AudioEngine, AudioCodecAdpcm, DisplayCapabilitiesProvider, HardwareCodecCatalog, ViewportTransform)"]
    protocol["protocol (W2wProtocol, ControlMessages, MediaFraming, OfflineSignalCodec, W2wNative JNI)"]

    ui --> state
    state --> controller
    state --> host
    controller --> network
    controller --> media
    controller --> protocol
    host --> network
    host --> media
    host --> protocol
    network --> protocol
    media --> protocol
```

---

## 3. Gaming Mode Zero-Copy GPU + `W2U`/`W2I` + Real-Time Audio Pipeline

```mermaid
flowchart TD
    subgraph HostNode["Host Side (Windows 240Hz / Android 144-165Hz / Linux)"]
        dxgi["IDXGIOutput5::DuplicateOutput1 (SDR / HDR10 Texture in VRAM)"]
        vp["ID3D11VideoProcessorBlt (In-VRAM BGRA/FP16 to NV12)"]
        mft_enc["MF Hardware Async MFT (NVENC / AMF / QSV, H.264 / HEVC, 0 B-Frames)"]
        wasapi_cap["WASAPI Loopback / Android AudioPlaybackCapture / Linux parec (48kHz Stereo 10ms)"]
        adpcm_enc["Zero-Alloc IMA-ADPCM Encoder (487 B Self-Sync Block)"]
        fec_tx["W2U Shard + Striped XOR FEC + 8-Frame NACK Ring + Delay-Gradient CC"]
        gcm_tx["AES-128-GCM In-Place Encrypt (P-256 ECDH + HKDF-SHA256 bound to 4-Digit SAS)"]
        consent["HostConsentGuard (Lock-Free AtomicBool Gate)"]
        inject["SendInput / AccessibilityService / XTest (6-KRO Key Reconciler)"]

        dxgi --> vp --> mft_enc --> fec_tx --> gcm_tx
        wasapi_cap --> adpcm_enc --> gcm_tx
        consent --> inject
    end

    subgraph Wire["Encrypted Direct UDP (MTU <= 1200 B)"]
        w2u["W2U Media / FEC / Feedback / Audio (0x01..0x07)"]
        w2i["W2I 24B Binary Input (MouseRel / MouseAbs / KeyScan / Gamepad)"]
    end

    subgraph ControllerNode["Controller Side (Windows D3D11 Viewer / Android SurfaceView)"]
        gcm_rx["AES-128-GCM In-Place Decrypt + 64-Packet Anti-Replay Window"]
        reasm["4-Slot Zero-Alloc Reassembler + XOR FEC Recovery + NACK / IDR Signaling"]
        mft_dec["DXVA / MF HW Decoder or Android MediaCodec HW Decoder"]
        swapchain["Pure-D3D11 Flip-Model 240Hz Viewer (HLSL NV12->RGB, ALLOW_TEARING) / Android 165Hz SurfaceView"]
        adpcm_dec["Stateless IMA-ADPCM Decoder -> WASAPI Render / Low-Latency AudioTrack / pacat"]
        raw_in["WM_INPUT Raw Mouse & Key / Android requestPointerCapture -> W2I Encoder"]

        gcm_rx --> reasm --> mft_dec --> swapchain
        gcm_rx --> adpcm_dec
    end

    gcm_tx --> w2u --> gcm_rx
    raw_in --> w2i --> consent
```

---

## 4. Complete Wire Protocol Reference

All multi-byte integers are encoded in **big-endian** across Rust and Kotlin.

### 4.1 Framing Magic Table

| Magic | Layer | Header Size | Payload & Purpose |
|---|---|---|---|
| `"W2"` | DirectStream TCP / WebRTC media | `24 B` | `[magic:2B][codec:1B][flags:1B][width:2B][height:2B][seq:4B][timestamp_ms:8B][payload_len:4B]` (`codec`: `1=H264`, `2=JPEG`, `3=RGBA`, `4=HEVC`, `5=AV1`; `flags`: bit 0 = keyframe, bits 1..2 = clockwise rotation, bit 3 = gaming mode). |
| `"WK"` | DirectStream TCP control | `6 B` | `[magic:2B="WK"][len:4B BE][JSON ControlMessage]` (max `256 KiB`). |
| `"WA"` | DirectStream TCP or `W2U` type `0x07` | `20 B` | `[magic:2B="WA"][codec:1B (1=PCM16, 2=IMA-ADPCM, 3=Opus)][channels:1B][sample_rate_hz:2B][samples_per_ch:2B][seq:4B][timestamp_ms_low:4B][payload_len:4B]`. 48 kHz stereo 10 ms IMA-ADPCM payload = `487 B` (`507 B` total plaintext). |
| `"W2U"` | Gaming Mode encrypted UDP | `12 B` AAD + `16 B` GCM tag | Max datagram `1200 B` (`<= 1172 B` plaintext). `packet_type`: `0x01` MediaData (`26 B` header + `<= 1146 B` shard), `0x02` FecParity (`14 B` header), `0x03` Nack (up to `32` missing shard indices), `0x04` Feedback (`24 B`), `0x05` ProbePing (`16 B`), `0x06` ProbePong (`16 B`), `0x07` AudioData (`WA` frame). |
| `"W2I"` | Gaming Mode encrypted binary input | `12 B` AAD + `16 B` GCM tag | Fixed `24 B` plaintext (`input_seq:u32` + `ts_us_low:u32` + `16 B` variant): `0x01` `MouseRel`, `0x02` `MouseAbs`, `0x03` `KeyScan` (USB HID Usage Page `0x07` + 6-KRO active key snapshot), `0x04` `GamepadState`. |
| `"w2w1:"` | Offline out-of-band signaling | Text / QR | `w2w1:<base64url(deflate(CompactSignal))>` (~120–240 B carrying role, session ID, SAS nonce, ICE credentials, DTLS fingerprint, and candidate list). |

### 4.2 Capability Negotiation Bitmask (`CAP_*`)

Exchanged in `ControlMessage::AuthRequest` and `ControlMessage::AuthDecision` (`caps: u32`):

| Bit | Constant | Meaning |
|---|---|---|
| `0` | `CAP_KEYFRAME_REQUEST` | Supports `ControlMessage::RequestKeyframe` |
| `1` | `CAP_DISPLAY_INFO` | Supports display geometry, rotation, and active content rect |
| `2` | `CAP_LOW_LATENCY` | Supports low-latency control prioritization and bounded media queues |
| `3` | `CAP_UDP_MEDIA` | Supports encrypted `"W2U"` direct UDP media channel |
| `4` | `CAP_BINARY_INPUT` | Supports encrypted `"W2I"` 24-byte binary input |
| `5` | `CAP_FEC` | Supports striped XOR forward error correction |
| `6` | `CAP_GAMING_240HZ` | Supports up to 240 Hz Gaming Mode pacing and presentation |
| `7` | `CAP_CODEC_HEVC` | Supports H.265 / HEVC coding |
| `8` | `CAP_INTRA_REFRESH` | Supports low-latency intra-refresh encoding |
| `9` | `CAP_HDR10` | Supports HDR10 display/transport signaling |
| `10` | `CAP_AUDIO` | Supports real-time `"WA"` audio streaming & `ControlMessage::AudioConfig` |

### 4.3 Sender-Local Monotonic Microsecond Clock Invariant

All microsecond timestamps in `MediaDataHeader::timestamp_us`, `FeedbackPacket::echoed_ts_us`, and `ProbePacket::sent_us` strictly use the **sender's own monotonic clock** (`Instant::now() - session_epoch`, never wall-clock Unix time):
1. Sender stamps `MediaDataHeader::timestamp_us` with its local monotonic microseconds.
2. Receiver echoes `timestamp_us` **verbatim** into `FeedbackPacket::echoed_ts_us` without clock conversion or offset adjustment.
3. Sender computes true RTT exclusively on its own clock: `sender_now_us.saturating_sub(fb.echoed_ts_us)`, remaining 100% immune to cross-host clock skew or NTP jumps.

### 4.4 Android JNI ABI Contract (`crates/w2w-core/src/ffi.rs` ↔ `W2wNative.kt`)

When compiled with `--features android-jni`, `libw2w_core.so` (`arm64-v8a` and `armeabi-v7a`) exports the exact 4 `@JvmStatic` symbols bound by `com.w2w.app.protocol.W2wNative` (verified in CI via `llvm-nm -D` / `nm -D`):

1. `Java_com_w2w_app_protocol_W2wNative_nativeCoreVersion`
2. `Java_com_w2w_app_protocol_W2wNative_nativeComputeSas`
3. `Java_com_w2w_app_protocol_W2wNative_nativeEncodeOfflineCode`
4. `Java_com_w2w_app_protocol_W2wNative_nativeDecodeOfflineCode`

*(Note: `ffi.rs` also exports `Java_com_w2w_app_protocol_W2wNative_nativeDiagnoseNetwork` as an auxiliary JSON diagnostics entry point.)*

---

## 5. `unsafe` Code Boundary Map

w2w minimizes and audits `unsafe` code using strict compile-time enforcement and leaf-module encapsulation:

| Scope | `unsafe` Policy & Guarantees |
|---|---|
| `crates/w2w-core/src/gaming_udp/{crypto,fec,reassembler,congestion}.rs` | **`#![forbid(unsafe_code)]`** — all P-256 ECDH, HKDF-SHA256, AES-128-GCM, striped XOR FEC, 4-slot reassembly, and 50 Hz delay-gradient CC run in 100% safe Rust. |
| `crates/w2w-proto/**` | Pure safe Rust wire encoding/decoding, IMA-ADPCM codec, and 6-KRO HID mapping. |
| `crates/w2w-desktop/src/win_com/**` | **Sole COM/Win32 ABI encapsulation layer**: raw COM vtable calls, `CoInitializeEx`, and dynamic `LoadLibraryW`/`GetProcAddress` loaders live here behind typed RAII wrappers (`Unknown`, `CoInitGuard`, `MfGuard`, `D3d11Device`, `DuplicationFrameGuard`, `LockedMediaBuffer`), backed by compile-time ABI layout assertions (`size_of::<Guid>() == 16`, `size_of::<PropVariant>() == 24`) and mandatory `// SAFETY:` comments documenting pointer validity, lifetime, and thread-safety invariants. |
| `crates/w2w-desktop/src/{gpu_win,audio/windows,platform/windows}/**` | Calls into `win_com` typed wrappers; any remaining Win32 FFI (`SendInput`, `WM_INPUT`, `CreateWaitableTimerExW`, WASAPI vtables) carries explicit `// SAFETY:` invariants and deterministic cleanup on `Drop`. |
| `crates/w2w-core/src/ffi.rs` | JNI string conversions guarded by null checks and `Result`-based JSON error returns; never panics across FFI boundaries. |

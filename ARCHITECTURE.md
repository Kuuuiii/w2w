# w2w Architecture Guide

This document describes the module boundaries, 4-platform core dependency graphs (**Windows, macOS, Linux, and Android**; plus the paused experimental **iOS Beta** prototype in `ios/`), Canvas-First viewport & low-latency A/V pipelines, complete wire protocol contracts, and `unsafe` isolation invariants of **w2w**.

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
        platform["platform (Win Primary (0,0)/PerMonitorV2, Linux x11rb/randr & Wayland, macOS Capture & Input)"]
        gpu_win["gpu_win (Auto DXGI Zero-Copy, MF Async MFT Enc/Dec, D3D11 Flip-Model 240Hz Viewer)"]
        audio["audio (Windows WASAPI, Linux parec/pacat, macOS stub, NullAudioPlayer)"]
        codec["codec (OpenH264, JPEG, YUV)"]
        direct_stream["direct_stream (Framed TCP W2/WA/WK Listener & Framing)"]
        gaming_transport["gaming_transport (Host & Controller W2U/W2I Drivers, EWMA Delay-Gradient & RTT Probe)"]
        session["session (Host/Controller Orchestration, Decoupled RX/Decode Threads, WebRTC/Direct/Gaming Switching)"]
        i18n["i18n (zh / en / ja Localization)"]
        ui["ui (Canvas-First eframe/egui Views, Ctrl+Alt+Shift+F Fullscreen, Micro-Handle HUD, QR, Privacy Mask)"]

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

### Key Crate & Runtime Invariants
- **`w2w-proto`** has zero OS or socket dependencies; all multi-byte wire headers use big-endian (network byte order) to guarantee byte-for-byte parity with Android Kotlin (`ByteBuffer`) and iOS Swift (`W2wCoreKit`).
- **`w2w-core`** exposes both an `rlib` (for desktop and `w2w-netcheck`) and a `cdylib` (`libw2w_core.so`, gated behind `--features android-jni`).
- **`win_com/`** inside `w2w-desktop` is a strict leaf module depending only on `std` and `windows-sys`, shared by `platform::windows`, `gpu_win`, and `audio::windows` without any circular imports or external `.lib` linking.
- **Decoupled PC Controller Pipeline & Auto Zero-Copy**: `w2w-desktop` decouples network receive from video decode on dedicated threads, automatically enables Windows DXGI Zero-Copy + NVENC/AMF/QSV hardware MFT encoding and H.264 `MfHwDecoder`, and eliminates the 15.6 ms Windows `thread::sleep` stall and single-slot DPB overwrite in the D3D11 fullscreen viewer.

---

## 2. Android Unidirectional Package DAG (`android/app/src/main/java/com/w2w/app/`)

Android enforces a strict top-down unidirectional dependency graph so Compose UI layers never invoke sockets, `MediaCodec`, or JNI directly.

```mermaid
flowchart TD
    ui["ui (HomeScreen, HostScreen, Canvas-First ViewerScreen, Edge-Snapping Pill, LogsScreen, QrScannerOverlay, theme)"]
    state["state (W2wViewModel, Privacy Mask, Audio/Gaming StateFlows)"]
    controller["controller (ControllerSessionManager, VideoDecoderRenderer, GLES SurfaceTexture Zoom/Pan, DPB-Safe Queue, ControllerInputDispatcher)"]
    host["host (HostSessionController, HostTcpAcceptor, HostVideoEncoder, Peer-FPS Cap, ScreenCaptureService, RemoteInputAccessibilityService)"]
    network["network (P2pTransport w/ Control>Audio>Video Priority Queue, GamingUdpTransport, GamingCrypto, GamingFecAndReassembly, GamingCongestionController, LanDiscoveryManager, OverlayScanner, HidInputMapper)"]
    media["media (AudioEngine & Watermark Recovery, AudioCodecAdpcm, DisplayCapabilitiesProvider, HardwareCodecCatalog w/ OMX.hisi Keys, ViewportTransform)"]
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

### Key Android Low-Latency & Viewport Invariants
- **Canvas-First Viewport**: True edge-to-edge fullscreen (hidden system bars, zero `Scaffold` gray border / duplicate `statusBarsPadding`), landscape `FIT` horizontal cutout avoidance with zero vertical margins, 12dp Edge Snap, `systemGestureExclusionRects` accidental-back guard, and zero-copy GLES `SurfaceTexture` pinch-to-zoom & `FILL` panning.
- **Cross-Device A/V Stability**: Android Host caps capture/encode rate to the peer's refresh rate via `KEY_MAX_FPS_TO_ENCODER` + `Surface.setFrameRate` (preventing 144 Hz phone → 60 Hz tablet oversending & bitrate doubling) and emits `rotationDeg=0` to avoid double rotation; Controller adds HiSilicon Kirin (`OMX.hisi`) low-latency keys, a DPB-safe recovery queue (eliminating P-frame corruption and IDR storms), `ControllerAudioPlayer` buffer-watermark auto-recovery, TCP `Control > Audio > Video` priority queueing, and UDP 1000 ms send-first handshake + shard pacing + sliding-window loss rate with zero-loss FEC bypass.

---

## 3. iOS & iPadOS Layered Architecture (`ios/`)

The native iOS/iPadOS client (`iOS 16.0+`, Swift 5.9+, zero third-party dependencies) separates pure-Swift protocol/transport logic into a standalone SwiftPM package (`W2wCoreKit`) shared by both the main application (`W2wApp`) and the ReplayKit broadcast extension (`W2wBroadcastExtension`):

```mermaid
flowchart TD
    subgraph app["W2wApp (iOS / iPadOS Main Application)"]
        views["Views (HomeView, HostView, Canvas-First ViewerView, QrScannerView, LogsView)"]
        appstate["AppState & L10n (EN / ZH / JA, Privacy Mask, 4-Digit SAS Approval)"]
        appmedia["Media (VideoToolboxDecoder, LowLatencyAudioPlayer, HardwareInputController, BroadcastIpcServer)"]
        views --> appstate
        appstate --> appmedia
    end

    subgraph ext["W2wBroadcastExtension (ReplayKit Broadcast Upload Extension)"]
        sample["SampleHandler (RPBroadcastSampleHandler, VTCompressionSession H.264/HEVC, IMA-ADPCM, App Group Unix Socket IPC)"]
    end

    subgraph corekit["W2wCoreKit (Pure SwiftPM Package, Zero External Dependencies)"]
        ck_net["Network (DirectStreamClient, GamingUdpClient, GamingCrypto, GamingFecReassembler, LanDiscoveryManager)"]
        ck_media["Media (ViewportTransform: Fit/Fill/Zoom/Pan/12pt Edge Snap)"]
        ck_proto["Protocol (W2wProtocol, MediaFraming, GamingWire, AudioCodecAdpcm, OfflineSignalCodec)"]
        ck_net --> ck_proto
        ck_media --> ck_proto
    end

    appmedia --> ck_net
    appmedia --> ck_media
    appstate --> ck_net
    appstate --> ck_proto
    sample --> ck_proto
    sample -. "App Group Unix Socket (group.com.w2w.app.shared)" .-> appmedia
```

### Byte-for-Byte Wire Parity & Honest iOS Sandbox Boundaries
- **Tri-Language Wire Parity (Rust ↔ Kotlin ↔ Swift)**: `W2wCoreKit` (`swift test` verified on `macos-15` CI) implements identical big-endian wire headers (`W2` 24 B, `WK` 6 B, `WA` 20 B, `W2U` / `W2I`), Apple `CryptoKit` P-256 ECDH (`65 B` uncompressed SEC1 `x963Representation`) + RFC 5869 HKDF-SHA256 + AES-128-GCM with 64-packet anti-replay, striped XOR FEC + 4-slot reassembly, self-synchronizing 48 kHz stereo IMA-ADPCM (`487 B`), and `w2w1:` raw deflate (Apple `Compression`) + base64url + 4-digit SAS.
- **Full Controller + View-Only ReplayKit Host**: `W2wApp` is a full 5-platform Controller (`VideoToolbox` H.264/HEVC + `AVSampleBufferDisplayLayer`, `AVAudioEngine` low-latency audio, Direct Touch / Trackpad / Pinch-Zoom / 12pt Edge Snap / `GCKeyboard` & `GCMouse`). Hosting uses `W2wBroadcastExtension` (`RPBroadcastSampleHandler`) streaming encoded frames & audio across an App Group Unix domain socket to `BroadcastIpcServer`. Because Apple's iOS sandbox prohibits third-party apps from injecting system-wide touch events on non-jailbroken devices, iOS Host operates strictly in **view-only screen & audio broadcast** mode.

---

## 4. Gaming Mode Zero-Copy GPU + `W2U`/`W2I` + Low-Latency A/V Pipeline

```mermaid
flowchart TD
    subgraph HostNode["Host Side (Windows 240Hz / Android 144-165Hz / Linux / macOS / iOS ReplayKit)"]
        dxgi["Windows DXGI Primary (0,0) + ID3D11VideoProcessorBlt / Android Peer-FPS Cap / Linux x11rb-randr / iOS ReplayKit"]
        mft_enc["MF HW Async MFT (NVENC/AMF/QSV) / Android MediaCodec / iOS VTCompressionSession (0 B-Frames)"]
        wasapi_cap["WASAPI Loopback / Android AudioPlaybackCapture / iOS ReplayKit Audio / Linux parec (48kHz Stereo 10ms)"]
        adpcm_enc["Zero-Alloc IMA-ADPCM Encoder (487 B Self-Sync Block)"]
        fec_tx["W2U Shard Pacing + Adaptive XOR FEC (Zero-Loss Bypass) + 8-Frame NACK Ring + EWMA Delay-Gradient CC"]
        gcm_tx["AES-128-GCM In-Place Encrypt (P-256 ECDH + HKDF-SHA256 bound to 4-Digit SAS)"]
        consent["HostConsentGuard (Lock-Free AtomicBool Gate; iOS Host View-Only)"]
        inject["SendInput / AccessibilityService / XTest / CGEvent (6-KRO Key Reconciler)"]

        dxgi --> mft_enc --> fec_tx --> gcm_tx
        wasapi_cap --> adpcm_enc --> gcm_tx
        consent --> inject
    end

    subgraph Wire["Encrypted Direct UDP (MTU <= 1200 B) / Prioritized TCP Fallback (Control > Audio > Video)"]
        w2u["W2U Media / FEC / Feedback / Audio (0x01..0x07) & 1000ms Send-First Handshake"]
        w2i["W2I 24B Binary Input (MouseRel / MouseAbs / KeyScan / Gamepad)"]
    end

    subgraph ControllerNode["Controller Side (Decoupled RX/Decode: Win D3D11 / egui / Android GLES / iOS VideoToolbox)"]
        gcm_rx["AES-128-GCM In-Place Decrypt + 64-Packet Anti-Replay + Periodic RTT Probe"]
        reasm["4-Slot Zero-Alloc Reassembler + XOR FEC Recovery + DPB-Safe Recovery Queue"]
        mft_dec["DXVA / MfHwDecoder / Android MediaCodec (incl. OMX.hisi) / iOS VideoToolbox"]
        swapchain["D3D11 Flip-Model 240Hz (HLSL UV Rot/Crop) / egui Immersive / Android GLES SurfaceTexture / iOS AVSampleBufferDisplayLayer"]
        adpcm_dec["Stateless IMA-ADPCM Decoder -> WASAPI / AudioTrack (Watermark Recovery) / AVAudioEngine / pacat"]
        raw_in["WM_INPUT & MouseAbs / Android Touch & PointerCapture / iOS Touch, GCKeyboard & GCMouse -> W2I"]

        gcm_rx --> reasm --> mft_dec --> swapchain
        gcm_rx --> adpcm_dec
    end

    gcm_tx --> w2u --> gcm_rx
    raw_in --> w2i --> consent
```

---

## 5. Complete Wire Protocol Reference

All multi-byte integers are encoded in **big-endian** across Rust (`w2w-proto`), Android Kotlin, and iOS Swift (`W2wCoreKit`).

### 5.1 Framing Magic Table

| Magic | Layer | Header Size | Payload & Purpose |
|---|---|---|---|
| `"W2"` | DirectStream TCP / WebRTC media | `24 B` | `[magic:2B][codec:1B][flags:1B][width:2B][height:2B][seq:4B][timestamp_ms:8B][payload_len:4B]` (`codec`: `1=H264`, `2=JPEG`, `3=RGBA`, `4=HEVC`, `5=AV1`; `flags`: bit 0 = keyframe, bits 1..2 = clockwise rotation, bit 3 = gaming mode). |
| `"WK"` | DirectStream TCP control | `6 B` | `[magic:2B="WK"][len:4B BE][JSON ControlMessage]` (max `256 KiB`). Sent at highest priority (`Control > Audio > Video`) on DirectStream TCP. `platform` identifies `"windows"`, `"linux"`, `"macos"`, `"android"`, or `"ios"`. `RequestKeyframe` also triggers fresh `DisplayInfo` (including `content_*` active rect) emission so viewports stay aligned. |
| `"WA"` | DirectStream TCP or `W2U` type `0x07` | `20 B` | `[magic:2B="WA"][codec:1B (1=PCM16, 2=IMA-ADPCM, 3=Opus)][channels:1B][sample_rate_hz:2B][samples_per_ch:2B][seq:4B][timestamp_ms_low:4B][payload_len:4B]`. 48 kHz stereo 10 ms IMA-ADPCM payload = `487 B` (`507 B` total plaintext). |
| `"W2U"` | Gaming Mode encrypted UDP | `12 B` AAD + `16 B` GCM tag | Max datagram `1200 B` (`<= 1172 B` plaintext). `packet_type`: `0x01` MediaData (`26 B` header + `<= 1146 B` shard), `0x02` FecParity (`14 B` header; bypassed automatically at 0% sliding-window loss), `0x03` Nack (up to `32` missing shard indices), `0x04` Feedback (`24 B` with EWMA delay-gradient), `0x05` ProbePing (`16 B`), `0x06` ProbePong (`16 B`), `0x07` AudioData (`WA` frame). |
| `"W2I"` | Gaming Mode encrypted binary input | `12 B` AAD + `16 B` GCM tag | Fixed `24 B` plaintext (`input_seq:u32` + `ts_us_low:u32` + `16 B` variant): `0x01` `MouseRel`, `0x02` `MouseAbs` (also used for unlocked-cursor clicks in Windows D3D11 fullscreen), `0x03` `KeyScan` (USB HID Usage Page `0x07` + 6-KRO active key snapshot), `0x04` `GamepadState`. |
| `"w2w1:"` | Offline out-of-band signaling | Text / QR | `w2w1:<base64url(deflate(CompactSignal))>` (~120–240 B carrying role, session ID, SAS nonce, ICE credentials, DTLS fingerprint, and candidate list). |

### 5.2 Capability Negotiation Bitmask (`CAP_*`)

Exchanged in `ControlMessage::AuthRequest` and `ControlMessage::AuthDecision` (`caps: u32`):

| Bit | Constant | Meaning |
|---|---|---|
| `0` | `CAP_KEYFRAME_REQUEST` | Supports `ControlMessage::RequestKeyframe` |
| `1` | `CAP_DISPLAY_INFO` | Supports display geometry, rotation, and `content_*` active content rect |
| `2` | `CAP_LOW_LATENCY` | Supports low-latency control prioritization and bounded media queues |
| `3` | `CAP_UDP_MEDIA` | Supports encrypted `"W2U"` direct UDP media channel |
| `4` | `CAP_BINARY_INPUT` | Supports encrypted `"W2I"` 24-byte binary input |
| `5` | `CAP_FEC` | Supports striped XOR forward error correction |
| `6` | `CAP_GAMING_240HZ` | Supports up to 240 Hz Gaming Mode pacing and presentation |
| `7` | `CAP_CODEC_HEVC` | Supports H.265 / HEVC coding |
| `8` | `CAP_INTRA_REFRESH` | Supports low-latency intra-refresh encoding |
| `9` | `CAP_HDR10` | Supports HDR10 display/transport signaling |
| `10` | `CAP_AUDIO` | Supports real-time `"WA"` audio streaming & `ControlMessage::AudioConfig` |

### 5.3 Sender-Local Monotonic Microsecond Clock Invariant

All microsecond timestamps in `MediaDataHeader::timestamp_us`, `FeedbackPacket::echoed_ts_us`, and `ProbePacket::sent_us` strictly use the **sender's own monotonic clock** (`Instant::now() - session_epoch`, never wall-clock Unix time):
1. Sender stamps `MediaDataHeader::timestamp_us` with its local monotonic microseconds.
2. Receiver echoes `timestamp_us` **verbatim** into `FeedbackPacket::echoed_ts_us` without clock conversion or offset adjustment.
3. Sender computes true RTT exclusively on its own clock: `sender_now_us.saturating_sub(fb.echoed_ts_us)`, remaining 100% immune to cross-host clock skew or NTP jumps.

### 5.4 Android JNI ABI Contract (`crates/w2w-core/src/ffi.rs` ↔ `W2wNative.kt`)

When compiled with `--features android-jni`, `libw2w_core.so` (`arm64-v8a` and `armeabi-v7a`) exports the exact 4 `@JvmStatic` symbols bound by `com.w2w.app.protocol.W2wNative` (verified in CI via `llvm-nm -D` / `nm -D`):

1. `Java_com_w2w_app_protocol_W2wNative_nativeCoreVersion`
2. `Java_com_w2w_app_protocol_W2wNative_nativeComputeSas`
3. `Java_com_w2w_app_protocol_W2wNative_nativeEncodeOfflineCode`
4. `Java_com_w2w_app_protocol_W2wNative_nativeDecodeOfflineCode`

*(Note: `ffi.rs` also exports `Java_com_w2w_app_protocol_W2wNative_nativeDiagnoseNetwork` as an auxiliary JSON diagnostics entry point.)*

---

## 6. `unsafe` Code Boundary Map

w2w minimizes and audits `unsafe` code using strict compile-time enforcement and leaf-module encapsulation:

| Scope | `unsafe` Policy & Guarantees |
|---|---|
| `crates/w2w-core/src/gaming_udp/{crypto,fec,reassembler,congestion}.rs` | **`#![forbid(unsafe_code)]`** — all P-256 ECDH, HKDF-SHA256, AES-128-GCM, striped XOR FEC, 4-slot reassembly, and 50 Hz delay-gradient CC run in 100% safe Rust. |
| `crates/w2w-proto/**` | Pure safe Rust wire encoding/decoding, IMA-ADPCM codec, and 6-KRO HID mapping. |
| `crates/w2w-desktop/src/win_com/**` | **Sole COM/Win32 ABI encapsulation layer**: raw COM vtable calls, `CoInitializeEx`, and dynamic `LoadLibraryW`/`GetProcAddress` loaders live here behind typed RAII wrappers (`Unknown`, `CoInitGuard`, `MfGuard`, `D3d11Device`, `DuplicationFrameGuard`, `LockedMediaBuffer`), backed by compile-time ABI layout assertions (`size_of::<Guid>() == 16`, `size_of::<PropVariant>() == 24`) and mandatory `// SAFETY:` comments documenting pointer validity, lifetime, and thread-safety invariants. |
| `crates/w2w-desktop/src/{gpu_win,audio/windows,platform/windows}/**` | Calls into `win_com` typed wrappers; any remaining Win32 FFI (`SendInput`, `WM_INPUT`, `CreateWaitableTimerExW`, WASAPI vtables) carries explicit `// SAFETY:` invariants and deterministic cleanup on `Drop`. |
| `crates/w2w-core/src/ffi.rs` | JNI string conversions guarded by null checks and `Result`-based JSON error returns; never panics across FFI boundaries. |
| `ios/W2wCoreKit/**` & `ios/{W2wApp,W2wBroadcastExtension}/**` | `W2wCoreKit` uses safe Swift value types (`Data`, `CryptoKit`, `Compression`); CoreMedia / VideoToolbox / Darwin socket C-pointer bridging is strictly isolated inside `W2wApp/Media/` and `W2wBroadcastExtension/SampleHandler.swift`. |

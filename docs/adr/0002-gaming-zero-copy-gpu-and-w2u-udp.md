# ADR-0002: Single-Adapter Zero-Copy GPU Pipeline, Pure-D3D11 Flip-Model Viewer & `W2U`/`W2I` Encrypted UDP

- **Status**: Accepted
- **Date**: 2026-11-28 (updated 2026-12-02)

## Context

The v1.0.0 baseline (`OpenH264` CPU encoding + `egui` software texture upload + TCP/SCTP framing) comfortably serves office remote desktop at 30–60 FPS, but hits fundamental bottlenecks for competitive 1080p @ 240 Hz gaming:
- CPU readback of 1080p BGRA frames at 240 FPS requires ~2 GB/s PCIe bandwidth and saturates CPU cores.
- TCP and reliable SCTP streams suffer head-of-line (HoL) blocking under transient wireless/LAN jitter.
- `egui` immediate-mode UI redraws and GDI/VSync presentation add multi-millisecond frame pacing jitter.
- Vendor-specific encoder SDKs (NVENC SDK / AMF SDK / oneVPL) introduce proprietary C/C++ build dependencies and vendor fragmentation.

## Decision

1. **Single-Adapter Zero-Copy Windows GPU Pipeline**:
   - Capture directly in VRAM using `IDXGIOutput5::DuplicateOutput1` (supporting both SDR `B8G8R8A8_UNORM` and HDR10/FP16 surfaces).
   - Convert in-VRAM to NV12 via `ID3D11VideoProcessorBlt` on the same D3D11 device/adapter (0 MB/s PCIe readback).
   - Encode via the universal **Windows Media Foundation Hardware Async MFT** interface (`CODECAPI_AVLowLatencyMode`, 0 B-frames, real-time CBR/bitrate adjustment), automatically selecting NVIDIA NVENC, AMD AMF, or Intel QSV with zero proprietary SDK linking.
   - Encapsulate all COM/D3D11/DXGI/MF/DLL loader code inside a single pure-Rust leaf module (`crates/w2w-desktop/src/win_com/`).
2. **Dedicated Pure-D3D11 Flip-Model 240 Hz Viewer**:
   - Present hardware-decoded NV12 textures directly via `IDXGISwapChain3` (`FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`) + an HLSL NV12→RGB pixel shader.
   - Suspend `egui` repaints (0 Hz) during fullscreen Gaming Mode, capture raw hardware mouse/keyboard via `WM_INPUT`, support `Ctrl+Alt+Shift+G` `ClipCursor` lock, and reserve `Ctrl+Alt+Shift+Q` for deterministic exit.
3. **Head-of-Line-Free Encrypted UDP (`W2U` / `W2I`)**:
   - Negotiate an ephemeral P-256 ECDH key exchange over the control channel, derive bidirectional keys via RFC 5869 HKDF-SHA256 bound to the 4-digit SAS, and encrypt/authenticate every datagram (<= `1200 B` MTU-safe) in-place with **AES-128-GCM** + 64-packet anti-replay window.
   - Keep `w2w-core/src/gaming_udp/{crypto,fec,reassembler,congestion}.rs` strictly `#![forbid(unsafe_code)]` and zero-allocation on hot paths.
   - Combine striped XOR FEC, a 4-slot reassembler ring, an 8-frame NACK ring (`RTT < 4 ms` selective NACK; `RTT >= 4 ms` immediate IDR), 50 Hz delay-gradient congestion control using **sender-local monotonic microsecond timestamps**, and automatic 250 ms fallback to TCP DirectStream.
   - Transmit input via fixed 24-byte `W2I` packets with USB HID 6-KRO active-key snapshots for packet-loss self-healing, gated by `HostConsentGuard`'s lock-free `AtomicBool`.
   - Use Windows `CreateWaitableTimerExW(HIGH_RESOLUTION)` for precise frame pacing without mutating system-wide `timeBeginPeriod`.
4. **Android High-Refresh & Hardware HEVC Parity**:
   - Unlock 144 Hz / 165 Hz display presentation, add hardware `video/hevc` encode/decode, and support Android 8+ `requestPointerCapture()` relative mouse events.

## Consequences

- **Positive**: Verified **1.55–1.59 ms** end-to-end H.264 pipeline latency (**628–645 FPS** sustained throughput ceiling, **~76 MiB** RSS) and **1.92–1.96 ms** HEVC on an NVIDIA GeForce RTX 5060 Ti with zero external C SDK dependencies.
- **Trade-offs**: Higher implementation complexity in the pure-COM `win_com` layer, mitigated by RAII guards, compile-time ABI size assertions, and isolated unit tests.

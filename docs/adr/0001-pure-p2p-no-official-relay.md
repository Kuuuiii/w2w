# ADR-0001: Pure Serverless P2P Architecture with Multi-Path Discovery (No Official Relay)

- **Status**: Accepted
- **Date**: 2026-11-10 (updated 2026-12-02)

## Context

Most commercial remote desktop tools rely on centrally hosted signaling servers and TURN/relay clusters to achieve high connection rates behind CGNAT and restrictive firewalls. Operating an official relay or public signaling infrastructure introduces ongoing bandwidth/infrastructure costs, central points of failure, operational liability, and account/login friction—conflicting with w2w's goal of being a permanently free, zero-login, open-source remote desktop layer across **Windows, macOS, Linux, and Android (4×4 host & controller)**.

At the same time, real-world peer-to-peer networks exhibit diverse reachability tiers: LAN and existing Overlay VPNs (Tailscale, ZeroTier, EasyTier, WireGuard) work almost deterministically, whereas cellular CGNAT and UDP-blocking enterprise networks cannot be guaranteed without a relay.

## Decision

1. **Zero Official Relay & Zero Official Public Signaling**:
   - w2w does not operate any official relay cluster or hosted public signaling service.
   - Instead, w2w enumerates reachable paths in strict priority order:
     1. **L1 — LAN Auto-Discovery (`47820/UDP`)**: Zero copy-paste direct connection on the same local network.
     2. **L1.5 — Existing Overlay Auto-Routing**: Automatically detects local virtual interfaces (`tailscale*`, `utun*`, `zt*`, `wg*`, `et*`, `tun*`, `100.64.0.0/10`, `fd7a:115c:a1e0::/48`) and prioritizes them without ever invoking or hijacking Android `VpnService`.
     3. **L2 — Offline Compact Connection Codes (`w2w1:...`)**: ~120–240 byte deflate + base64url signaling payloads exchanged via any out-of-band channel or QR code, feeding pure-Rust Sans-I/O WebRTC (`str0m`) over a single UDP socket (ICE + DTLS-SRTP + GCC).
     4. **L3 — First-Class Failure Diagnostics**: Every connection failure produces a structured `DiagnosticTriplet { local_net, remote_net, failure_reason, suggested_action }`.
2. **Reject QUIC `DATAGRAM` for Real-Time Video**:
   - Under 150 ms RTT / 5% packet loss, QUIC's loss-based congestion control caps throughput severely and misinterprets FEC-recovered loss as persistent congestion. Single-socket UDP multiplexing (`str0m` WebRTC + custom Gaming Mode UDP) was chosen instead.
3. **Single Shared Rust Core + Native Platform Shells**:
   - Share wire protocol (`w2w-proto`) and P2P/security state machines (`w2w-core`) across all four platforms, paired with a pure-Rust desktop app (`w2w-desktop` with `eframe`/`egui`) and a native Android Kotlin/Compose app (`android/` using `MediaProjection`, `MediaCodec`, `AccessibilityService`, and JNI).
4. **Honest Reachability Tiers & Mandatory Local Consent**:
   - Document realistic reachability per network tier (including non-guarantee for cellular Android hosts without an Overlay VPN) and enforce on-demand listening + mandatory local 4-digit SAS confirmation across all platforms.

## Consequences

- **Positive**: Zero server hosting cost, zero account tracking, zero vendor lock-in, full offline LAN/Overlay operation, and transparent failure diagnostics via `w2w-netcheck`.
- **Trade-offs**: Users behind symmetric CGNAT or UDP-blocking corporate firewalls must rely on their own existing Overlay VPN (Tailscale / WireGuard / EasyTier / ZeroTier) rather than an official fallback relay.

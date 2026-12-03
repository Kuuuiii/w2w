# Security Policy

## 1. Honest Transport Encryption Matrix (`v1.4.0`)

w2w supports four transport paths across different network environments. Each path's cryptographic protection and default policy is explicitly documented below:

| Transport Path | Wire Protocol | Encryption & Authentication | Recommended Network Scope |
|---|---|---|---|
| **DirectStream TCP AEAD (`"WE"`, Default)** | `"WE"` 1-RTT 89B Hello + 32 KiB chunked AEAD records (`Control`, `Media`, `Audio`) | **End-to-End Encrypted (Fail-Closed Default): P-256 ECDH + RFC 5869 HKDF-SHA256** (transcript hash binds both 89B Hellos including protocol version, role flags, 65B uncompressed SEC1 pubkeys, 16B random nonces, and 4B capability masks) + **AES-128-GCM** (`<= 32 KiB` chunks with per-chunk 12B nonce & 10B AAD) + **Transcript-Hash-bound 4-digit SAS** (prevents MITM capability stripping) | LAN, IPv6, Overlay VPN, direct routed TCP |
| **Desktop WebRTC (`str0m`)** | ICE + DTLS-SRTP + SCTP DataChannel | **End-to-End Encrypted (DTLS-SRTP)** with ephemeral certificates and DTLS fingerprint verification via signaling | Public Internet (offline code `w2w1:...`), untrusted Wi-Fi, LAN, Overlay |
| **Gaming Mode Direct UDP** | `"W2U"` (media / Cauchy RS-FEC `0x08` / XOR FEC / NACK / 5ms audio / `0x0C` telemetry) & `"W2I"` (24B binary input) | **End-to-End Encrypted: P-256 ECDH + RFC 5869 HKDF-SHA256** (salt bound to `"w2w-gaming-v1:" \|\| sas_code`, info bound to both SEC1 public keys) + **AES-128-GCM** (12B envelope header authenticated as AAD) + **64-packet sliding-window anti-replay filter** | LAN, Overlay, direct routed UDP |
| **Legacy DirectStream TCP (Opt-In Only)** | `"WK"` (control), `"W2"` (video), `"WA"` (audio) | **Cleartext TCP — Disabled by Default (Fail-Closed)**. Only permitted when the user explicitly toggles *Allow legacy unencrypted TCP (v1.3.2)*; both Host and Controller display a prominent amber **⚠ UNENCRYPTED** warning badge | **Trusted private LAN or encrypted Overlay VPN only** (Tailscale / WireGuard / EasyTier / ZeroTier) when interoperating with v1.3.x peers |

> **Fail-Closed & Anti-DoS Policy (`v1.4.0`)**: By default, `w2w` rejects raw unencrypted `"WK"`/`"W2"`/`"WA"` connections without silent downgrade. Unauthenticated DirectStream handshakes enforce a strict **3-second** read/write timeout, a cap of **4 concurrent unauthenticated handshakes**, and a **3-failure → 30-second per-IP cooldown** via `WeRateLimiter`.

---

## 2. Session Security Invariants

1. **Default Idle = Zero Open Ports**:
   - Hosts start in `ConsentState::Idle` and bind no listening sockets until the local user explicitly enables hosting.
   - All temporary listening sockets and media/input channels are closed immediately when the session terminates.
2. **Mandatory Local Physical Confirmation + 4-Digit SAS**:
   - Every incoming control session requires the local host user to verify the controller's device name and 4-digit Short Authentication String (SAS) and click **Allow** before any frame capture, audio streaming, or input injection begins.
   - w2w intentionally does **not** implement silent unattended access.
3. **Lock-Free `HostConsentGuard` Enforcement on High-Frequency Input**:
   - `HostConsentGuard` (`crates/w2w-core/src/security.rs`) maintains an `Arc<AtomicBool>` fast path updated atomically on every state transition.
   - Both standard `ControlMessage` input handlers and the 1000 Hz `W2I` Gaming Mode input receiver check this authorization flag before injecting any mouse, keyboard, or gamepad event.
4. **Always-Visible Active Sharing Indicator**:
   - Desktop hosts display a non-hideable active sharing status bar with a one-click **Disconnect** button.
   - Android hosts run a system-enforced `foregroundServiceType="mediaProjection"` service with a persistent notification and instant stop action.
5. **Streamer / Privacy Mask Mode**:
   - One-click eye toggle masks local IPv4, IPv6, and Overlay addresses, offline connection codes, and covers QR codes with an opaque privacy shield to prevent accidental endpoint leaks during screen shares or livestreams.
6. **Zero Kernel Drivers & OS Security Boundary Respect**:
   - w2w installs **no kernel-mode drivers** on Windows, macOS, or Linux, and never invokes or hijacks Android `VpnService`.
   - w2w never provides a black-screen curtain mode and never bypasses OS security boundaries (Windows UAC / Secure Desktop / lock screen, macOS TCC permissions, Wayland Portal consent, Android 14+ per-session `MediaProjection` prompts, Android `FLAG_SECURE`).
7. **Memory-Safe Cryptography & Replay Protection**:
   - All Gaming Mode UDP crypto, FEC, reassembly, and congestion control modules enforce `#![forbid(unsafe_code)]`.

---

## 3. Supported Versions

| Version | Security Support Status |
|---|---|
| `1.4.x` | Supported (active) |
| `1.3.x` | Upgrade to `1.4.x` recommended (`"WE"` TCP AEAD default) |
| `< 1.3.0` | End of life |

---

## 4. Reporting a Vulnerability

If you discover a security vulnerability in w2w (e.g., consent bypass, cryptographic flaw, memory safety bug in FFI/COM wrappers, or parser crash on untrusted wire frames):

1. **Please do not open a public GitHub issue** with exploit details before maintainers have had a chance to investigate and patch it.
2. Use **GitHub Security Advisories** (*Security → Advisories → Report a vulnerability*) on this repository to submit a private report.
3. Include:
   - Affected version/commit and platform(s).
   - Clear reproduction steps or a minimal proof-of-concept packet/test.
   - Assessed impact (confidentiality, integrity, consent bypass, or denial of service).
4. Maintainers aim to acknowledge reports within **72 hours** and coordinate a fix and public advisory once verified.

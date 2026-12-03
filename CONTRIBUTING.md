# Contributing to w2w

Thank you for your interest in contributing to **w2w**! Because w2w prioritizes four core operating systems (**Windows, macOS, Linux, and Android**; plus a paused experimental **iOS Beta** prototype in `ios/`) with real-time GPU/audio pipelines and strict security invariants, please review these guidelines before opening a pull request.

---

## 1. Local Development Setup

All commands assume you are in the repository root and use **relative paths only**.

### Rust Workspace (Windows / macOS / Linux)

Install Rust `1.78+` via [rustup](https://rustup.rs). On Ubuntu/Debian Linux, install the desktop development libraries listed in [README.md](README.md#prerequisites).

Run the exact local quality gates enforced by CI:

```bash
# 1. Code formatting
cargo fmt --all -- --check

# 2. Strict Clippy across all workspace targets
cargo clippy --workspace --all-targets -- -D warnings

# 3. Full unit and integration test suite
cargo test --workspace

# 4. Verify Android JNI feature compiles cleanly on host
cargo check -p w2w-core --features android-jni

# 5. Repository hygiene check (zero hardcoded absolute paths, no private files, valid macOS & iOS Info.plist)
python3 packaging/check-hygiene.py --repo-root .
```

### Android (`android/`)

Install JDK 17+, Android SDK/NDK, `cargo-ndk`, and Rust Android targets:

```bash
rustup target add aarch64-linux-android armv7-linux-androideabi

# Build libw2w_core.so with JNI symbols explicitly enabled
cargo ndk -t arm64-v8a -t armeabi-v7a \
  -o android/app/src/main/jniLibs \
  build --release -p w2w-core --features android-jni

# Run unit tests, Android Lint, and build APK
cd android
./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug
# Release build (uses W2W_KEYSTORE_* env vars when present; never commit keystores!)
./gradlew :app:assembleRelease
```

### iOS & iPadOS (`ios/`, Experimental Beta · Paused)

> **Status**: iOS development is currently paused (no physical test hardware; `ios-ci` is opt-in via manual `workflow_dispatch` with `run_ios_experimental=true` and does not block 4-platform PRs). Contributors with macOS + Xcode 15+ and [XcodeGen](https://github.com/yonaskolb/XcodeGen) (`brew install xcodegen`) can still run local verification:

```bash
# 1. Run pure-Swift W2wCoreKit unit tests (protocol, crypto, FEC, ADPCM, viewport)
cd ios/W2wCoreKit
swift test

# 2. Generate W2wIOS.xcodeproj and verify unsigned iOS Simulator build
cd ..
xcodegen generate
xcodebuild \
  -project W2wIOS.xcodeproj \
  -scheme W2wApp \
  -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO \
  build
```

---

## 2. Engineering Rules & Module Boundaries

### Acyclic Module Architecture
- Preserve the strict Rust 4-crate DAG (`w2w-desktop` / `w2w-netcheck` → `w2w-core` → `w2w-proto`), Android unidirectional DAG (`ui → state → controller/host → network/media → protocol`), and iOS layered DAG (`W2wApp` / `W2wBroadcastExtension` → `W2wCoreKit`). See [ARCHITECTURE.md](ARCHITECTURE.md).
- Keep `crates/w2w-desktop/src/win_com/` as a pure leaf module (`std` + `windows-sys` only). Do not duplicate raw COM definitions in `gpu_win/`, `platform/`, or `audio/`.
- Keep `ios/W2wCoreKit/` pure Swift with zero external dependencies and no UIKit/SwiftUI imports so `swift test` runs fast and headlessly on macOS CI.

### `unsafe` Code & `// SAFETY:` Discipline
- **Never remove `#![forbid(unsafe_code)]`** from `crates/w2w-core/src/gaming_udp/{crypto,fec,reassembler,congestion}.rs`.
- Every new `unsafe` block (COM/Win32/JNI/OS FFI) **must** be preceded by a concise `// SAFETY:` comment explaining why pointers, lifetimes, alignments, and thread-affinity invariants hold.
- Always wrap OS resources (`IUnknown`, handles, mapped textures, waitable timers) in RAII `Drop` guards.

### Zero-Allocation Hot-Path Discipline
- Gaming Mode media (`W2U`), input (`W2I`), and 10 ms audio (`WA` / IMA-ADPCM) hot paths run at 100–1000 Hz. Avoid per-packet heap allocations (`Vec`, `String`, `Box`) inside packet encode/decode, AES-GCM encryption, FEC generation, and frame reassembly loops—use caller-supplied slices and fixed-size rings (`encode_into`, `decode_block_into`).

### Tri-Language Wire Parity & Monotonic Clocks
- Any wire protocol change (`W2`, `WK`, `WA`, `W2U`, `W2I`, `CAP_*`, `w2w1:`) must update **all three implementations**—Rust (`crates/w2w-proto`), Android Kotlin (`android/.../protocol/`), and iOS Swift (`ios/W2wCoreKit/Sources/W2wCoreKit/Protocol/`)—with deterministic byte-level cross-platform unit test vectors.
- Never replace sender-local monotonic microsecond timestamps with wall-clock Unix timestamps in Gaming Mode RTT/feedback packets.

### Portability & Hygiene
- **Zero hardcoded absolute paths** anywhere in code, scripts, docs, or CI workflows.
- **Never commit secrets, keystores, `.mobileprovision`, `.p8`, `.env`, `.cache`, or raw `netcheck-results*` logs.**
- Local scratchpads and design notes belong in gitignored folders (`docs/internal/`, `docs/drafts/`, `*.draft.md`).

---

## 3. Pull Request Checklist

Before requesting review, verify:

- [ ] `cargo fmt --all -- --check` passes.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
- [ ] `cargo test --workspace` and `cargo check -p w2w-core --features android-jni` pass.
- [ ] If Android code changed: `./gradlew :app:testDebugUnitTest :app:lintDebug` passes and `libw2w_core.so` JNI symbols remain intact.
- [ ] If iOS code changed: `swift test` in `ios/W2wCoreKit` passes, `xcodegen generate` + unsigned iOS Simulator build succeed on macOS (`macos-15` CI), and iOS Host strictly respects Apple's view-only ReplayKit sandbox boundary.
- [ ] `python3 packaging/check-hygiene.py --repo-root .` passes.
- [ ] Any new `unsafe` block includes a clear `// SAFETY:` justification.
- [ ] Security invariants (on-demand listening, mandatory local SAS confirmation, non-hideable active sharing indicator) remain intact.
- [ ] Documentation (`README.md`, `README.zh-CN.md`, `ARCHITECTURE.md`, `SPEC.md`, `CHANGELOG.md`) is updated if user-facing behavior or wire formats changed.

---

## 4. License Notice

By contributing to **w2w**, you agree that your contributions will be licensed under the project's **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)** license. See [LICENSE](LICENSE).

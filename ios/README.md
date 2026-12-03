# w2w for iOS & iPadOS (Experimental Beta · Paused / 测试版 · 暂停开发)

> **Status: Experimental Beta — Development Paused**
> iOS / iPadOS development is currently **paused** so maintainers can prioritize the 4 core platforms (**Windows, macOS, Linux, Android**). No physical iOS test hardware is currently available and GitHub `ios-ci` is switched to manual-only (`workflow_dispatch` with `run_ios_experimental=true`). Prototype source code is preserved here for community contributors with macOS + Xcode + iOS devices.

Native Swift 5.9+ / SwiftUI / UIKit / VideoToolbox / CryptoKit / ReplayKit prototype client for **w2w** targeting wire interoperability with **Windows, Linux, macOS, and Android**.

## Architecture

- **`W2wCoreKit/`**: Pure SwiftPM library (`iOS 16+` / `macOS 13+`, zero external dependencies) implementing:
  - Wire framing (`"W2"` 24B video, `"WK"` 6B control, `"WA"` 20B audio, `"W2U"`/`"W2I"` encrypted Gaming UDP)
  - Tolerant JSON `ControlMessage` codec (`platform = "ios"`, `CAP_*` bit 0..10)
  - Offline connection codes (`w2w1:` raw deflate via Apple `Compression` + base64url) & 4-digit SAS
  - Self-synchronizing 48 kHz stereo IMA-ADPCM codec
  - P-256 ECDH (65B SEC1 `x963Representation`) + RFC 5869 HKDF-SHA256 + AES-128-GCM with 64-packet anti-replay window
  - 4-slot UDP frame reassembler with striped XOR FEC & NACK/IDR recovery
  - UDP `47820` LAN discovery & `ViewportTransform` (Fit/Fill/Zoom/Pan/12pt Edge Snap)
- **`W2wApp/`**: Native iOS & iPadOS application:
  - Canvas-First pure-black immersive viewer (`AVSampleBufferDisplayLayer` + `VideoToolbox`, `AVAudioEngine` low-latency playback, Direct Touch / Trackpad / Pinch-Zoom / 12pt Edge Snap / `GCKeyboard` & `GCMouse`, draggable floating pill)
  - LAN discovery, QR scanner (`AVFoundation`), manual IP/IPv6/`w2w1:` connect, Privacy Mask, EN/ZH/JA localization
  - Host mode with 4-digit SAS approval and ReplayKit broadcast picker (view-only screen & audio sharing per Apple iOS sandbox policy)
- **`W2wBroadcastExtension/`**: ReplayKit Broadcast Upload Extension using `VTCompressionSession` (real-time H.264/HEVC) + IMA-ADPCM streaming over App Group Unix domain socket.

## Running Unit Tests (macOS / CI)

```bash
cd ios/W2wCoreKit
swift test
```

## Generating the Xcode Project & Building (macOS + Xcode 15+)

```bash
cd ios
brew install xcodegen   # if not installed
xcodegen generate

# Simulator unsigned build verification (CI)
xcodebuild -project W2wIOS.xcodeproj -scheme W2wApp -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build
```

## Deploying to a Physical iPhone / iPad

1. Open `ios/W2wIOS.xcodeproj` in Xcode.
2. Select your Apple Developer Team under **Signing & Capabilities** for both **`W2wApp`** and **`W2wBroadcastExtension`**.
3. Ensure both targets share the same App Group identifier (`group.com.w2w.app.shared`, or update both entitlements files & `BroadcastIpcConstants.appGroupIdentifier` / `SampleHandler.appGroupIdentifier` together if customizing the bundle prefix).
4. Build and run on your iPhone/iPad (iOS 16.0+).

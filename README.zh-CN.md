<p align="right">
  <a href="README.md">English</a> | <strong>简体中文</strong>
</p>

<div align="center">
  <img src="assets/icons/w2w-icon-256.png" width="112" height="112" alt="w2w Logo" />
  <h1>w2w — 跨平台纯 P2P 远程桌面</h1>
  <p><strong>开源（GNU AGPL-3.0）· 免费 · 免登录 · 零官方中转 · 零官方公共信令<br/>Windows / macOS / Linux / Android / iOS 五端互通</strong></p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-blue.svg" alt="License: AGPL-3.0" /></a>
    <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/version-v1.3.2-teal.svg" alt="Version v1.3.2" /></a>
    <a href="#下载与使用指南"><img src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-brightgreen.svg" alt="Platforms" /></a>
    <a href="#五端分级连通率说明"><img src="https://img.shields.io/badge/architecture-Zero%20Official%20Relay-orange.svg" alt="Zero Official Relay" /></a>
  </p>
</div>

**w2w** 是一款面向全球用户的开源免费纯 P2P 跨平台远程桌面工具：无需注册账号、不经过任何官方中转服务器、不依赖官方公共信令服务。通过**局域网自动发现 → 本机已有 Overlay 组网自动借道 → 跨公网离线紧凑连接码（`w2w1:...`）**三级通道，在 **Windows、macOS、Linux、Android 与 iOS** 之间建立直接连接，实现**五端互通**（五端完整主控，Windows/macOS/Linux/Android 完整交互式被控，iOS 通过 ReplayKit 提供屏幕与音频只读投屏被控）。

---

## 核心亮点（v1.2.x – Unreleased）

- **五端互通 — 原生 iOS & iPadOS 客户端（`ios/`）**：
  - **完整主控端（`W2wApp` + `W2wCoreKit`）**：原生 Swift 5.9+ / SwiftUI / UIKit 客户端（iOS 16+），无缝连接 Windows / macOS / Linux / Android / iOS 被控端；内置 **VideoToolbox** 硬件 H.264/HEVC 解码（`AVSampleBufferDisplayLayer`）、**AVAudioEngine** 低延迟 IMA-ADPCM 音频播放、Canvas-First 沉浸式视口（直触 / 虚拟触控板 / 双指缩放 / 12pt 边缘磁吸 / 外接 `GCKeyboard` & `GCMouse`）、`W2U`/`W2I` 加密游戏 UDP、局域网发现、二维码扫描与主播隐私遮罩。
  - **iOS 被控端 ReplayKit 投屏（`W2wBroadcastExtension`）**：通过 `RPBroadcastSampleHandler` + `VTCompressionSession`（实时 H.264/HEVC）与 IMA-ADPCM 经 App Group Unix 域套接字实时广播屏幕与音频，同样强制执行 4 位 SAS 授权确认。**诚实边界说明**：受 Apple iOS 系统沙盒限制（非越狱设备不允许第三方应用注入全局系统触控），iOS 被控端为安全**只读投屏模式**。
- **跨端 Canvas-First 沉浸式视口全面升级（P0 / P1 / P2）**：
  - **Android**：真全屏沉浸式（隐藏状态栏/导航栏、消除 `Scaffold` 灰边与重复 `statusBarsPadding`）、横屏 `FIT` 水平避让挖孔且垂直 0 边距、可拖拽贴边自动淡隐悬浮胶囊、12dp 边缘磁吸容错（Edge Snap）、`systemGestureExclusionRects` 防边缘误触返回、基于 GLES `SurfaceTexture` 的零拷贝双指捏合缩放与 `FILL` 平移。
  - **桌面端（Win/macOS/Linux `egui`）**：连接态 0 灰边单行紧凑工具栏、跨平台一键沉浸全屏（`Ctrl+Alt+Shift+F`）、顶部可拖拽微拉手 HUD、光标锚点缩放、接入 `DisplayInfo.content_*` 有效画面区域，并修复 `Fill` 模式无法平移与 `Ctrl` 误发 Win 键问题。
  - **Windows D3D11 全屏 Viewer**：多显示器定位与 DPI 响应、未锁鼠标绝对点击映射（`MouseAbs`）、HLSL UV 旋转与裁切支持、进入全屏 3 秒快捷键提示。
  - **Host 多屏对齐**：Windows DXGI 主屏 `(0,0)` 选择 + 运行时 `PerMonitorV2` DPI 兜底、Linux X11 `x11rb/randr` 主屏采集、Android Host `rotationDeg=0` 去重避免二次旋转、`RequestKeyframe` 重发 `DisplayInfo`。
- **游戏模式（240 FPS / <20 ms 零拷贝）与跨设备低延迟音视频优化**：
  - **Windows 单卡零拷贝 GPU 管线（默认自动启用）**：默认自动启用 DXGI Zero-Copy（`IDXGIOutput5::DuplicateOutput1` SDR/HDR10 → `ID3D11VideoProcessorBlt` 显存内直转 NV12 → 通用 Media Foundation 硬件异步 MFT：NVENC / AMF / QSV，0 B 帧，0 MB/s PCIe 回读）与 H.264 `MfHwDecoder`。
  - **纯 D3D11 Flip-Model 240 Hz 渲染器与收包/解码解耦**：`IDXGISwapChain3`（`FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`）+ HLSL NV12→RGB 直出；PC Controller 解耦收包与解码线程，彻底消除 Windows D3D11 15.6 ms `thread::sleep` 节拍陷阱与单槽 DPB 覆盖；原生 `WM_INPUT` 捕获 + `Ctrl+Alt+Shift+G` 鼠标锁定 + `Ctrl+Alt+Shift+Q` 一键安全退出。
  - **零队头阻塞加密 UDP（`W2U` / `W2I`）与优先级 TCP**：P-256 ECDH + RFC 5869 HKDF-SHA256（绑定 4 位 SAS）+ 零分配 **AES-128-GCM**；`CtrlGamingUdpChannel` 接入 EWMA 延迟梯度追踪与周期 RTT 探测；UDP 1000 ms 先发后测握手 + 分片 Pacing + 滑动窗口丢包率与零丢包免 FEC；8 帧选择性 NACK（`RTT < 4 ms` 重传 / `≥ 4 ms` 即时 IDR）；24 字节 `W2I` 二进制输入（6-KRO 自愈）；TCP 链路启用 `Control > Audio > Video` 优先级队列，彻底消除音视频队头阻塞。
  - **Android 高刷与跨端音视频稳态优化**：解锁 144/165 Hz 高刷与硬件 HEVC；Android Host 通过 `KEY_MAX_FPS_TO_ENCODER` + `Surface.setFrameRate` 实现真实按对端刷新率限帧（彻底解决 144 Hz 手机向 60 Hz 平板超发与码率翻倍）；补齐海思麒麟（`OMX.hisi`）低延迟解码键；引入 DPB 安全恢复队列杜绝错删 P 帧花屏与 IDR 风暴；`ControllerAudioPlayer` 播放水位监控自动回弹压低音频延迟；支持 Android 8+ 外接键鼠 `requestPointerCapture()`。
- **实时低延迟系统音频流**：
  - **48 kHz 立体声 10 ms IMA-ADPCM（`487 B/包`）+ PCM16**：每帧音频完整装入单个加密 `W2U` UDP 数据报（`0x07`）或 DirectStream TCP `"WA"` 帧，单包自同步（丢包不失步，稳态信噪比约 ~43 dB）。
  - **五端原生音频后端**：Windows 纯 COM **WASAPI Loopback 采集与共享模式低延迟播放**（零 `.lib` 链接）、**Android 10+ `AudioPlaybackCapture`** + 低延迟 `AudioTrack`、**iOS `AVAudioEngine`** 低延迟播放与 ReplayKit 音频广播、**Linux PipeWire / PulseAudio**（`parec` / `pacat`，兼容 musl 静态构建；macOS 为编译安全占位适配层）。
- **直播 / 隐私遮罩模式（Streamer / Privacy Mask Mode）**：
  - 桌面端、Android 与 iOS 顶部一键眼睛开关即时遮罩 IPv4 / IPv6 / Overlay 地址、离线连接码与二维码；同时「复制」按钮仍在后台复制真实地址/连接码，防止直播或录屏泄露端点。

### 已验证的软硬件测试条件与实测基准

全部协议、零拷贝 GPU 渲染、音频流与五端互通已在以下真实软硬件环境中完成构建、测试与基准验证：

| 测试节点 / 目标平台 | 系统与构建工具链 | 硬件与媒体能力 | 已完成的验证内容 |
|---|---|---|---|
| **Windows 桌面端（实机主控 & 被控）** | Windows 10/11 x86_64 · Rust 1.78+（`x86_64-pc-windows-gnu` 与 CI `msvc`） | **NVIDIA GeForce RTX 5060 Ti** · `1920×1080 @ 144 Hz` · DXGI 1.5 · 硬件 H.264/HEVC MFT 编码 & DXVA H.264 解码 · WASAPI Loopback/Render | 1080p@240fps 零拷贝 GPU MFT 实测基准、本机 WASAPI 环回/播放实时音频测试、无头 `str0m` DTLS-SRTP 自测、全工作区 Rust 单元测试全通过 |
| **Android 真机（USB 实机验证）** | **Android 16**（`API 36`）· JDK 17+ / Gradle · `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` | **realme RMX3888** · `1264×2780 @ 144 Hz` 高刷屏 · 高通 `c2.qti.hevc.decoder.low_latency` 硬解 · `AudioPlaybackCapture` + 低延迟 `AudioTrack` | Release APK 真机冷启动零崩溃、Kotlin 单元测试（含 Rust↔Kotlin 逐字节一致的 HKDF-SHA256 与 IMA-ADPCM 向量）、`lintDebug` + `lintVitalRelease` 零错误 |
| **iOS & iPadOS（`ios/`）** | **iOS 16.0+** · Swift 5.9+ / Xcode 15+ · CI `macos-15` | `VideoToolbox` H.264/HEVC · `AVAudioEngine` · `GCKeyboard` / `GCMouse` · ReplayKit `RPBroadcastSampleHandler` | `W2wCoreKit` SwiftPM 单元测试（`swift test`：逐字节对齐 `W2`/`WK`/`WA`/`W2U`/`W2I`、HKDF-SHA256、IMA-ADPCM、`ViewportTransform`）、`xcodegen generate` + CI 无签名模拟器编译、`Info.plist` 合规校验 |
| **Linux（x86_64）** | 静态 `x86_64-unknown-linux-musl` + CI `ubuntu-latest`（`gnu`） | X11（`XShm`/`XTest`/`x11rb/randr`）、Wayland（`xdg-desktop-portal` + PipeWire）、`parec`/`pacat` 音频 | 完整 Release 二进制交叉编译通过 + `clippy -D warnings` 零警告 |
| **macOS（Apple Silicon / Intel）** | `aarch64-apple-darwin` 交叉检查 + CI `macos-15` | CoreGraphics / ScreenCaptureKit / `w2w.app`（完整 `Info.plist`） | 零警告编译检查 + `Info.plist` 合规校验 |

**Gaming Mode 全链路实测基准（`1920×1080 → 1920×1080`，Windows x86_64 Release，RTX 5060 Ti）**：

| 编码格式 / 子系统 | 编码 / 处理耗时（理论上限） | `W2U` AES-128-GCM + 重组 | 硬件解码耗时 | 端到端管线（持续吞吐） | 进程内存（RSS）/ 带宽 |
|---|---|---|---|---|---|
| **H.264（`NVIDIA H.264 Encoder MFT`）** | **1.405 ms**（711.7 FPS 上限） | **0.009 ms** | **0.145 ms**（6,890.6 FPS） | **1.561 ms/帧（640.8 FPS）** | **75.9 MiB RSS** |
| **HEVC（`NVIDIA HEVC Encoder MFT`）** | **1.949 ms**（513.1 FPS 上限） | **0.009 ms** | — *（按对端能力自动协商）* | **1.965 ms/帧（508.8 FPS）** | **78.9 MiB RSS** |
| **实时音频（48 kHz 立体声 IMA-ADPCM）** | **10 ms** 自同步音频块 | 单包直入 `W2U 0x07` UDP | 零分配解码（**43.01 dB SNR**） | **< 15 ms** 音频链路 | **487 B/包（约 390 kbps）** |

> **Windows HEVC 硬件解码说明**：如果 Windows 主控端未安装 Microsoft Store 的 *HEVC 视频扩展*，w2w 会通过 `DisplayCapabilities.supports_hevc` 自动检测并在 PC↔PC 时协商使用 H.264 硬解；当主控端为支持低延迟 HEVC 硬解的 Android 或 iOS 设备（如高通 `c2.qti.hevc.decoder.low_latency`、Apple `VideoToolbox`）时仍自动启用 HEVC。

---

## 软硬件需求与性能要求

### 各平台系统与软件需求

| 平台 | 最低系统版本 | 采集 / 编解码后端 | 实时声音传输支持 | 远程输入注入 |
|---|---|---|---|---|
| **Windows** | Windows 10（1903+）/ Windows 11（x86_64） | DXGI 1.5（主屏 `(0,0)` + `PerMonitorV2`）+ Media Foundation 硬件 MFT（默认自动启用，回落 GDI + OpenH264/JPEG） | 内置纯 COM **WASAPI Loopback 采集与共享模式低延迟播放**（免装虚拟声卡） | `SendInput` + `WM_INPUT` 原始键鼠、`ClipCursor` 与 D3D11 `MouseAbs` |
| **Linux** | 主流 x86_64 发行版（X11 或 Wayland） | X11 `XShm`（`x11rb/randr` 主屏）/ Wayland `xdg-desktop-portal` + PipeWire | 需安装 `pipewire-pulse` 或 `pulseaudio-utils`（`parec` / `pacat`） | X11 `XTest` / Wayland portal |
| **macOS** | macOS 12.3+（Apple Silicon 或 Intel） | 屏幕录制 API | 编译安全占位层（原生 CoreAudio Tap 已列入后续版本） | 辅助功能 API（`CGEvent`） |
| **Android** | Android 8.0+（API 26）；被控采集声音需 **Android 10+（API 29）** | `MediaProjection` + 硬件 `MediaCodec`（`video/avc` & `video/hevc`、麒麟 `OMX.hisi` 低延迟键、GLES `SurfaceTexture`） | 被控：Android 10+ `AudioPlaybackCapture`（`RECORD_AUDIO`）· 主控：低延迟 `AudioTrack`（水位自动回弹） | 无障碍服务（被控）· 直触 / 触控板 / 捏合缩放 / `requestPointerCapture()`（主控） |
| **iOS & iPadOS** | iOS 16.0+ / iPadOS 16.0+（arm64） | 主控：`VideoToolbox` H.264/HEVC（`AVSampleBufferDisplayLayer`）· 被控：ReplayKit `VTCompressionSession` | 主控：`AVAudioEngine` 低延迟 IMA-ADPCM · 被控：ReplayKit 音频经 App Group Unix 套接字广播 | 主控：直触 / 触控板 / 捏合缩放 / `GCKeyboard` & `GCMouse` · **被控：只读投屏**（Apple iOS 沙盒禁止第三方注入全局触控） |

### 分档硬件与网络性能要求

| 使用场景档位 | 目标分辨率与帧率 | 目标端到端延迟 | 推荐硬件配置 | 推荐网络条件 |
|---|---|---|---|---|
| **日常办公 / 远程协助** | 720p–1080p @ 30–60 FPS | 25–60 ms | 任意双核及以上 x86_64 / ARM64 CPU，256 MiB 可用内存 | Wi-Fi 5（5 GHz）或普通宽带，带宽 ≥ 5–10 Mbps，RTT < 35 ms |
| **高刷跨端互联（手机/平板 ↔ 电脑）** | 1080p @ 120–165 FPS | 12–25 ms | 桌面端具备硬件 H.264/HEVC 编码 GPU + Android 120–165 Hz 高刷屏（`MediaCodec`）或 ProMotion iPhone/iPad（`VideoToolbox`） | Wi-Fi 6 / 6E（5 GHz / 6 GHz）或有线局域网，带宽 15–25 Mbps，RTT < 10 ms |
| **游戏模式（Gaming Mode：PC ↔ PC / 高性能移动设备）** | **1080p → 1080p @ 240 FPS** | **< 20 ms**（同局域网实测 < 8 ms） | **被控端**：支持 DXGI 1.5 与 Windows Media Foundation 硬件异步 MFT 的独显/核显（NVIDIA GTX 10 系+/RTX、AMD RX 500+/6000+/7000+、Intel UHD/Arc）· **主控端**：支持 D3D11 硬解显卡 + 144–240 Hz 显示器 | **千兆有线以太网**或无干扰 Wi-Fi 6E，可用带宽 **20–40 Mbps**，**RTT < 5 ms**，且未封锁 UDP（确保走 `W2U`/`W2I` 加密 UDP 通道） |

---

## 传输加密矩阵（诚实透明说明）

w2w 在不同网络与延迟档位下使用三条传输路径，各路径真实加密状态如下：

| 传输路径 | 线协议标识 | 机密性与完整性保护 | 适用场景 |
|---|---|---|---|
| **桌面 WebRTC（`str0m`）** | ICE / DTLS-SRTP + SCTP DataChannel | **端到端加密：DTLS-SRTP**（临时证书 + 信令绑定 DTLS 指纹） | 跨公网离线码（`w2w1:...`）与标准 WebRTC 会话 |
| **Gaming Mode 加密 UDP** | `"W2U"`（视频/FEC/NACK/音频）与 `"W2I"`（24B 输入） | **端到端加密：P-256 ECDH + RFC 5869 HKDF-SHA256（绑定 4 位 SAS）+ AES-128-GCM** + 64 包防重放窗口 | Gaming Mode 240 Hz 直连 UDP 通道 |
| **DirectStream TCP 回落** | `"WK"`（JSON 控制）、`"W2"`（视频）、`"WA"`（音频） | **明文 TCP** — 依赖可信局域网或已有 Overlay（WireGuard / Tailscale / EasyTier / ZeroTier）加密隧道 | 局域网 / Overlay 直连回落及移动端↔桌面直连（内置 `Control > Audio > Video` 优先级队列） |

> **安全说明**：DirectStream TCP（`WK`/`W2`/`WA`）在应用层为明文，请仅在可信局域网或已加密的 Overlay 组网（WireGuard / Tailscale / EasyTier）上使用。为 DirectStream TCP 增加应用层 TLS/AEAD 加密已在后续路线图中规划，详见 [SECURITY.md](SECURITY.md)。

---

## 五端分级连通率说明

纯无中转 P2P 连通率受物理网络环境（CGNAT、运营商 IPv6 防火墙、路由器 conntrack 老化、企业/校园网 UDP 封锁）制约：

| 链路场景 | 覆盖的五端组合 | 预期连通率 | 保证级别 |
|---|---|---|---|
| **同局域网（LAN）** | 任意五端组合（Windows/macOS/Linux/Android/iOS；iOS 被控为只读投屏） | **~100%** | **核心保证**（UDP `47820` 自动发现，免复制直连） |
| **已有 Overlay（Tailscale / ZeroTier / EasyTier / WireGuard）** | 任意五端组合（含蜂窝网 Android / iOS） | **~95%+** | **核心保证**（自动识别虚拟网卡，绝不抢占 Android `VpnService`） |
| **家庭宽带 ↔ 家庭宽带 / Wi-Fi 移动端（同运营商）** | 五端互通 | ~65%–80%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **家庭宽带 ↔ 家庭宽带（跨运营商）** | 五端互通 | ~55%–70%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **移动蜂窝网主控 → 家庭宽带被控** | Android / iOS / 笔记本 → 桌面端 | ~45%–60%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **任意端 → 4G/5G 蜂窝网移动端被控** | 任意端 → 蜂窝网 Android / iOS | **<20%–40%**（强依赖移动 IPv6 入站与前台保活） | **不保证高可用** — 建议切 Wi-Fi 或启用 Overlay |
| **严格防火墙网（企业 / 校园 / 酒店）** | 任意组合 | **0%–15%** | **不承诺**（若封禁非 DNS UDP，需走已有 VPN/Overlay） |

任何链路建连失败时，w2w 均会输出结构化 **`DiagnosticTriplet`**（`local_net`、`remote_net`、`failure_reason`、`suggested_action`），明确给出原因与建议切换方案。

---

## 安全架构设计

w2w 面向全球用户采用中立、透明、最小暴露面的安全原则：

1. **按需开启监听**：被控端空闲时默认不监听任何网络端口；仅在用户主动启动「开启被控」时才临时绑定端口，断开后立即释放。
2. **显式本机确认 + 4 位 SAS 核对**：所有入站连接均需被控端核对对端名称与 4 位短认证码（SAS）并手动点击「允许」后才会启动推流与输入注入，不提供静默无人值守控机。
3. **无锁授权快路径**：`HostConsentGuard` 通过 `AtomicBool` 在 1000 Hz `W2I` 游戏输入与标准控制事件上实时强制执行授权门禁。
4. **不可隐藏的活跃共享指示**：桌面端被控期间常驻状态条与一键「断开」按钮；Android 端使用系统标准 `foregroundServiceType="mediaProjection"` 前台通知栏；iOS 端由系统展示不可隐藏的红色 ReplayKit 屏幕广播指示条。
5. **直播 / 隐私遮罩模式**：桌面端、Android 与 iOS 均支持一键隐藏界面中的 IP、离线码与二维码，防止录屏/直播期间泄露网络端点。
6. **零内核驱动与系统安全边界尊重**：不安装内核驱动、不提供黑屏遮蔽功能、不抢占 Android `VpnService`，不绕过 Windows UAC / 锁屏界面、Android `FLAG_SECURE` 或 Apple iOS 系统沙盒（非越狱 iOS 被控端仅做只读投屏）。

完整安全模型与漏洞披露流程见 [SECURITY.md](SECURITY.md)。

---

## 文档索引

- [ARCHITECTURE.md](ARCHITECTURE.md) — Rust 4-crate、Android 与 iOS（`W2wCoreKit` / `W2wApp` / `W2wBroadcastExtension`）分层 Mermaid 架构图、Gaming Mode 与音频数据流、完整线协议契约与 `unsafe` 边界清单。
- [SPEC.md](SPEC.md) — 五端精简技术规格说明书与各平台能力边界表。
- [SECURITY.md](SECURITY.md) — 传输加密矩阵、会话安全不变量与漏洞披露方式。
- [CONTRIBUTING.md](CONTRIBUTING.md) — 本地开发配置（Rust / Android / iOS）、CI 质量门禁、模块边界纪律与 PR 检查清单。
- [CHANGELOG.md](CHANGELOG.md) — 版本变更记录（`v1.3.2`、`v1.3.1`、`v1.3.0`、`v1.2.1`、`v1.2.0`、`v1.1.0`、`v1.0.4`、`v1.0.0`）。
- [docs/adr/README.md](docs/adr/README.md) — 核心架构决策记录（ADR）。

---

## 下载与使用指南

### 1. Release 产物清单

前往 **GitHub Releases** 下载对应平台安装包与 `SHA256SUMS.txt`：

| 平台 | Release 产物文件名 | 包含内容 |
|---|---|---|
| **Windows (x86_64)** | `w2w-v1.3.2-windows-x86_64.zip` | `w2w-desktop.exe`、`w2w-netcheck.exe`、`README.md`、`LICENSE` |
| **Linux (x86_64)** | `w2w-v1.3.2-linux-x86_64.tar.gz` | `w2w-desktop`、`w2w-netcheck`、`w2w.desktop`、`install.sh`、图标、`README.md`、`LICENSE` |
| **macOS (Apple Silicon / Intel)** | `w2w-v1.3.2-macos-{arm64,x86_64}.{dmg,tar.gz}` | `w2w.app`（含 `w2w-desktop`、`w2w-netcheck` 与完整 `Info.plist`） |
| **Android (Universal)** | `w2w-v1.3.2-android-universal.apk` | 含 `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` 的通用安装包 |
| **iOS & iPadOS (arm64)** | 通过 `ios/project.yml` 源码构建（Xcode 15+ 与 XcodeGen） | `W2wApp` + 内嵌 `W2wBroadcastExtension` + `W2wCoreKit`（`macos-15` CI 自动验证 `swift test` 与无签名模拟器编译；真机部署请使用个人/团队 Apple Developer 签名） |

下载后校验 SHA-256：

```powershell
# Windows (PowerShell)
Get-FileHash .\w2w-v1.3.2-windows-x86_64.zip -Algorithm SHA256
```

```bash
# Linux
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS
shasum -a 256 -c SHA256SUMS.txt
```

### 2. Linux 快速安装桌面入口

```bash
tar -xzf w2w-v1.3.2-linux-x86_64.tar.gz
cd w2w-v1.3.2-linux-x86_64
./install.sh                  # 安装到 $HOME/.local/bin 与桌面应用菜单（无需 root）
# 卸载: ./install.sh --uninstall
```

### 3. 详细使用方法

#### 首次在 Windows 运行（关于 SmartScreen 提示）

`w2w-desktop.exe` 采用原生 Windows GUI 子系统启动，运行期间**不会弹出多余的黑色控制台窗口**。由于开源免费发布版默认未使用昂贵的付费 EV 代码签名证书，从浏览器下载并解压后的 `.exe` 首次打开可能会触发「Windows 已保护你的电脑」提示：

1. 请先对照 `SHA256SUMS.txt` 校验压缩包哈希（或自行拉取源码编译）。
2. 点击 **更多信息 → 仍要运行**；若希望以后每次打开不再重复弹窗，只需**解除一次文件锁定**：
   - **图形界面**：右键 `w2w-desktop.exe` → **属性** → 勾选底部的 **解除锁定** → 点击 **确定**。
   - **PowerShell**：在解压目录执行 `Unblock-File .\w2w-desktop.exe`（或在解压前先对 `.zip` 执行 `Unblock-File`）。
3. *（项目维护者）*：若持有代码签名证书，在 GitHub Actions 仓库 Secrets 中配置 `WINDOWS_CERT_BASE64` 与 `WINDOWS_CERT_PASSWORD`，`.github/workflows/release.yml` 会在发版时自动完成 SHA-256 Authenticode 签名与时间戳认证。

#### 第一步：在被控端开启共享（Host）

1. 打开 **w2w**，切换到 **被控（Host）** 标签页。
2. *（可选）* 开启 **声音传输（`🔊`）** 开关，看电影或远程游玩时可将系统音频同步传输至主控端。
3. 点击 **开启被控**：
   - **桌面端**：按需临时绑定监听端口（默认 TCP `47821`，局域网发现 UDP `47820`），界面展示本机局域网 / Overlay 地址与可扫描二维码。
   - **Android 端**：确认系统 `MediaProjection` 录屏弹窗；如需远程点击与滑动操作，请开启 **w2w 无障碍服务**；Android 10+ 授予 `RECORD_AUDIO` 后可同步传输内部声音。
   - **iOS / iPadOS 端**：点击 **开启被控** 并通过 **ReplayKit 屏幕广播选择器**启动 `W2wBroadcastExtension` 广播画面与音频。受 Apple iOS 系统沙盒限制（非越狱设备不允许第三方应用注入全局系统触控），iOS 被控端以安全**只读投屏模式**运行。
4. 主控端发起连接后，被控端会弹出授权确认框——**核对对端设备名与 4 位 SAS 码一致后点击「允许」**，随即开始共享画面与声音。共享期间常驻状态栏/通知栏（或 iOS 系统红色广播条）支持随时一键断开。

#### 第二步：在主控端发起连接（三种方式）

1. **同局域网自动发现（免复制粘贴）**：两端接入同一 Wi-Fi / 有线局域网 → 主控端打开 **连接（Connect）** 标签页 → 直接点击 UDP `47820` 自动发现列表中出现的设备。
2. **直连 IP / Overlay 组网地址**：在直连输入框填入被控端的局域网 IPv4/IPv6 或 Overlay 虚拟网卡 IP（Tailscale / ZeroTier / EasyTier / WireGuard 会被自动识别并优先推荐），点击连接。
3. **扫码或离线紧凑连接码（`w2w1:...`）**：
   - **Android 与 iOS 主控端**：点击 **扫码连接** 直接扫描被控端屏幕上的二维码，或直接粘贴 `w2w1:...` 本机连接码。
   - **桌面主控端**：支持将二维码截图**拖入窗口**、**从剪贴板识别二维码**或直接粘贴 `w2w1:...` 本机连接码；跨公网无 Overlay 时，可通过任意聊天软件交换双向 Offer/Answer 离线码，建立 `str0m` WebRTC DTLS-SRTP 端到端加密直连。

#### 第三步：Canvas-First 沉浸式画面、游戏模式与快捷键

- **跨端 Canvas-First 沉浸式视口**：
  - **桌面主控端（`egui`）**：连接态采用 0 灰边单行紧凑工具栏，支持 **等比适应（Fit）**、**铺满（Fill，支持拖拽平移）**、**旋转（0°/90°/180°/270°）** 与光标锚点 **缩放（Zoom）**；按 **`Ctrl + Alt + Shift + F`** 跨平台一键切换沉浸全屏，顶部提供可拖拽微拉手 HUD。
  - **Android 主控端**：真全屏沉浸式（隐藏状态栏/导航栏，横屏 `FIT` 水平避让挖孔且垂直 0 边距），支持可拖拽贴边自动淡隐悬浮胶囊、12dp 边缘磁吸容错、`systemGestureExclusionRects` 防误触返回、基于 GLES `SurfaceTexture` 的零拷贝双指捏合缩放与 `FILL` 平移、屏幕方向锁定（**自动 / 横屏 / 竖屏**），以及 **直触 / 虚拟触控板**一键切换。
  - **iOS & iPadOS 主控端**：纯黑 Canvas-First `VideoToolbox` 沉浸式视口，支持可拖拽悬浮胶囊、**直触模式**、**虚拟触控板**、**双指缩放**、**12pt 边缘磁吸**以及外接 **`GCKeyboard` / `GCMouse`** 键鼠输入。
- **游戏模式（1080p @ 240 FPS 零拷贝）**：
  - 连接成功后，在远程画面 HUD 中开启 **游戏模式（Gaming Mode）**，自动协商加密 `W2U`/`W2I` UDP 通道与零拷贝硬编硬解管线。
  - 在 **Windows 主控端**，点击 **全屏 D3D11 240Hz** 启动独立纯 Direct3D 11 Flip-Model 全屏窗口（支持多显示器定位与 DPI 响应、HLSL UV 旋转裁切、未锁鼠标绝对点击映射 `MouseAbs`、3 秒快捷键提示，全屏期间暂停 `egui` 重绘）：
    - **`Ctrl + Alt + Shift + G`**：开启 / 解除 **鼠标锁定（Pointer Lock）**（启用 `ClipCursor` 与 `WM_INPUT` 原始相对鼠标输入，适配 FPS/3D 游戏视角）。
    - **`Ctrl + Alt + Shift + Q`**：一键安全退出全屏并立即释放鼠标锁定。
  - 在 **Android 8+ 主控端**，外接蓝牙/USB 鼠标后点击鼠标捕获图标即可启用 `requestPointerCapture()` 相对位移输入。

#### 第四步：实时声音传输与主播防窥打码模式

- **实时声音开关（`🔊` / `🔇`）**：随时在主控端 HUD 或被控端面板一键开启或静音 48 kHz 立体声低延迟音频，无需断开视频会话。
- **主播防窥 / 隐私遮罩模式（👁️）**：
  - 点击主界面顶栏右侧的 **隐私打码** 眼睛开关（桌面端、Android 与 iOS 均支持，并自动持久化保存，重启软件仍保持生效）。
  - 开启后，自动打码界面中的所有 IPv4/IPv6/Overlay 地址、直连 IP 输入框、`w2w1:...` 离线连接码、HUD 远程 IP 与日志地址，并在二维码上方覆盖不透明隐私遮罩（需要时可点击局部「临时显示」查看）。
  - **点击「复制」按钮依然会在后台复制真实地址或连接码**，确保直播、录屏或公开演示期间既能顺畅分享给信任好友，又不会在画面中暴露网络端点。

---

## 各平台系统权限说明

- **Windows**：首次运行时在防火墙中放行 `w2w-desktop`（UDP `47820` 发现 + 临时媒体端口）。未签名的开源发布包可能触发 SmartScreen 提示，可校验 `SHA256SUMS.txt` 或自行源码构建。不安装内核驱动，不支持锁屏/UAC 提权窗口远程操作。
- **macOS（12.3+）**：在 *系统设置 → 隐私与安全性* 中授予 **屏幕录制**、**辅助功能** 与 **本地网络** 权限。macOS 15+ 会按系统策略定期重新确认录屏授权。未公证构建首次打开可右键 `w2w.app` →「打开」或运行 `xattr -dr com.apple.quarantine w2w.app`。
- **Linux**：X11 使用 `XShm` / `XTest`（`x11rb/randr` 主屏采集）开箱即用；Wayland 使用 `xdg-desktop-portal` + PipeWire（每次共享需系统弹窗确认）。实时音频需安装 `pipewire-pulse` 或 `pulseaudio-utils`（`parec` / `pacat`）。局域网发现需放行 `47820/udp`。
- **Android（API 26+ / Android 13–14+）**：
  - Android 14+ 每次启动 `MediaProjection` 共享均需弹窗授权。
  - Android 13+ 侧载 APK 需先在 *设置 → 应用 → w2w → 右上角 `⋮` → 允许受限设置* 解锁，再开启 **w2w 无障碍服务** 进行远程输入注入。
  - 建议将电池优化设为**无限制**并保持前台通知权限开启。
  - Android 10+ 授予 `RECORD_AUDIO` 后可采集设备内部媒体/游戏音频（`AudioPlaybackCapture`）；拒绝时自动降级为纯画面共享。
  - 系统级 `FLAG_SECURE` 受保护界面由系统自动渲染为黑屏，w2w 不绕过此保护。
- **iOS & iPadOS（16.0+）**：
  - 授予 **本地网络（Local Network）** 权限用于局域网 UDP `47820` 发现与局域网/Overlay 直连。
  - 仅在使用扫码连接时需要 **相机（Camera）** 权限。
  - 被控端通过 Apple **ReplayKit Broadcast Upload Extension**（`W2wBroadcastExtension`）与 App Group IPC（`group.com.w2w.app.shared`）广播画面与音频；受 Apple iOS 系统沙盒限制，非越狱设备禁止第三方应用注入全局系统触控，因此 iOS 被控端默认且始终为只读投屏模式。

---

## 网络可达性实测工具（`w2w-netcheck`）

跨公网使用前，可运行内置探针实测本机 IPv6 入站可达性、NAT 类型、Overlay 网卡识别以及 10 分钟 2 Mbps 稳态流（含 2×20 s 静默 conntrack 老化窗口）：

```bash
cargo run --release -p w2w-netcheck -- --help
```

> 导出的 `netcheck-results*.json` / `.csv` 已默认写入 `.gitignore`，对外分享日志前请脱敏公网 IP。

---

## 本地开发与五端构建指南

所有构建与打包命令均基于仓库根目录相对路径，严禁硬编码绝对路径。

### 基础依赖

- **Rust**：1.78+（[rustup](https://rustup.rs)）
- **Linux 桌面开发依赖（Ubuntu / Debian）**：
  ```bash
  sudo apt-get update
  sudo apt-get install -y pkg-config cmake nasm \
    libx11-dev libxext-dev libxrandr-dev libxtst-dev libxi-dev \
    libgl1-mesa-dev libxkbcommon-dev libwayland-dev \
    libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgtk-3-dev
  ```
- **Android 开发依赖**：JDK 17+、Android SDK & NDK、`cargo-ndk`、`rustup target add aarch64-linux-android armv7-linux-androideabi`。
- **iOS 开发依赖（macOS）**：Xcode 15+（Swift 5.9+、iOS 16+ SDK）与 [XcodeGen](https://github.com/yonaskolb/XcodeGen)（`brew install xcodegen`）。

### 桌面端质量检查与编译（Windows / macOS / Linux）

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p w2w-core --features android-jni

cargo build --release -p w2w-desktop -p w2w-netcheck
```

### 编译 Android 原生内核与 APK

> **重要**：调用 `cargo ndk` 编译 `w2w-core` 时必须显式传入 `--features android-jni`，以导出 `W2wNative.kt` 所需的全部 JNI 桥接符号。

```bash
# 1. 编译 arm64-v8a 与 armeabi-v7a 的 libw2w_core.so（必须启用 android-jni 特性）
cargo ndk -t arm64-v8a -t armeabi-v7a \
  -o android/app/src/main/jniLibs \
  build --release -p w2w-core --features android-jni

# 2. 运行 Android 单元测试、Lint 与构建 APK
cd android
./gradlew :app:testDebugUnitTest :app:lintDebug :app:assembleDebug
# Release APK（通过环境变量 W2W_KEYSTORE_* 或 CI Secrets 提供签名，切勿提交 keystore！）
./gradlew :app:assembleRelease
```

### 编译与测试 iOS（`ios/`，macOS / CI `macos-15`）

```bash
# 1. 运行纯 Swift W2wCoreKit 协议、加密、FEC、ADPCM 与视口单元测试
cd ios/W2wCoreKit
swift test

# 2. 生成 W2wIOS.xcodeproj 并验证无签名 iOS 模拟器构建（与 CI macos-15 ios-ci 任务一致）
cd ..
xcodegen generate
xcodebuild \
  -project W2wIOS.xcodeproj \
  -scheme W2wApp \
  -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO \
  build
```

> 如需部署到实体 iPhone/iPad，请在 Xcode 中打开 `ios/W2wIOS.xcodeproj`，同时为 `W2wApp` 与 `W2wBroadcastExtension` 选择您的 Apple Developer Team 签名，并保持两者共用同一 App Group 标识（`group.com.w2w.app.shared`）。详见 [ios/README.md](ios/README.md)。

### 发布前规范检查与打包

```bash
# 检查零硬编码绝对路径、无敏感隐私文件入库、macOS 与 iOS Info.plist 合法性
python3 packaging/check-hygiene.py --repo-root .

# macOS 组装 w2w.app / .tar.gz / .dmg
bash packaging/macos/package-macos.sh --version v1.3.2
```

```powershell
# Windows 本地打包（输出至 dist/v1.3.2/）
powershell -ExecutionPolicy Bypass -File packaging/package-release.ps1 -Version v1.3.2
```

---

## 许可证

本项目采用 **GNU Affero General Public License v3.0（`AGPL-3.0-only`）** 开源许可证，全文见 [LICENSE](LICENSE)。

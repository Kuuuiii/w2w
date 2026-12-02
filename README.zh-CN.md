<p align="right">
  <a href="README.md">English</a> | <strong>简体中文</strong>
</p>

# w2w — 跨平台纯 P2P 远程桌面

> **开源（GNU AGPL-3.0）· 免费 · 免登录 · 零官方中转 · 零官方公共信令 · Windows / macOS / Linux / Android 四端 4×4 互通（全端均支持主控与被控）**

[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![Version](https://img.shields.io/badge/version-v1.2.0-teal.svg)](CHANGELOG.md)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-brightgreen.svg)](#下载与使用指南)
[![Zero Relay](https://img.shields.io/badge/architecture-Zero%20Official%20Relay-orange.svg)](#四端分级连通率说明)

**w2w** 是一款面向全球用户的开源免费纯 P2P 跨平台远程桌面工具：无需注册账号、不经过任何官方中转服务器、不依赖官方公共信令服务。通过**局域网自动发现 → 本机已有 Overlay 组网自动借道 → 跨公网离线紧凑连接码（`w2w1:...`）**三级通道，在 Windows、macOS、Linux 与 Android 任意两端之间建立直接连接，实现完整 **4×4 主控与被控互通**。

---

## v1.2.0 核心亮点

- **游戏模式（Gaming Mode：1080p→1080p @ 240 FPS 零拷贝硬件管线）**：
  - **Windows 单卡零拷贝 GPU 管线**：`IDXGIOutput5::DuplicateOutput1`（兼容 SDR 与 HDR10/FP16 游戏）→ `ID3D11VideoProcessorBlt` 显存内直转 NV12 → 通用 **Windows Media Foundation 硬件异步 MFT**（自动适配 NVIDIA NVENC / AMD AMF / Intel QSV，支持 H.264 与 HEVC 实时码率调节，0 B 帧，0 MB/s PCIe CPU 回读）。
  - **独立纯 D3D11 Flip-Model 240 Hz 全屏渲染器**：`IDXGISwapChain3`（`FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`）+ HLSL NV12→RGB 直出，全屏期间暂停 `egui` 重绘（0 Hz），原生 `WM_INPUT` 原始键鼠捕获 + `Ctrl+Alt+Shift+G` `ClipCursor` 鼠标锁定，按 `Ctrl+Alt+Shift+Q` 一键安全退出。
  - **零队头阻塞加密 UDP（`W2U` / `W2I`）**：P-256 ECDH + RFC 5869 HKDF-SHA256（绑定 4 位 SAS 码）派生双向 **AES-128-GCM** 密钥（零堆分配原地加解密 + 64 包防重放窗口），内置条纹交错 XOR FEC、4 槽零分配重组环、8 帧 NACK 重传环（`RTT < 4 ms` 选择性重传 / `≥ 4 ms` 即时 IDR）、50 Hz 延迟梯度拥塞控制、`CreateWaitableTimerExW(HIGH_RESOLUTION)` 精准节拍、24 字节 `W2I` 二进制输入（附 USB HID 6-KRO 丢包自愈），以及 250 ms UDP 探测失败自动无缝回落 TCP DirectStream。
  - **Android 144 Hz / 165 Hz 与硬件 HEVC**：解除 120 Hz 刷新率锁、支持 `video/hevc` 低延迟硬编硬解，并支持 Android 8+ 外接键鼠 `requestPointerCapture()` 相对输入。
- **实时低延迟系统音频流**：
  - **48 kHz 立体声 10 ms IMA-ADPCM（`487 B/包`）+ PCM16**：每帧音频完整装入单个加密 `W2U` UDP 数据报（`0x07`）或 DirectStream TCP `"WA"` 帧，单包自同步（丢包不失步，稳态信噪比约 ~43 dB）。
  - **四端原生音频后端**：Windows 纯 COM **WASAPI Loopback 采集与共享模式低延迟播放**（零 `.lib` 链接）、**Android 10+ `AudioPlaybackCapture`** + 低延迟 `AudioTrack`、**Linux PipeWire / PulseAudio**（`parec` / `pacat`，兼容 musl 静态构建；macOS 为编译安全占位适配层）。
- **直播 / 隐私遮罩模式（Streamer / Privacy Mask Mode）**：
  - 顶部一键眼睛开关即时遮罩 IPv4 / IPv6 / Overlay 地址、离线连接码，并在二维码上叠加不透明隐私遮罩；同时「复制」按钮仍在幕后复制真实地址/连接码，确保直播、录屏或远程演示期间不泄露本机网络端点。

### Gaming Mode 实测基准（`NVIDIA GeForce RTX 5060 Ti`）

Windows x86_64 Release 实测（`1920×1080 → 1920×1080` 全链路零拷贝）：

| 编码格式 | 编码耗时（理论上限） | `W2U` AES-128-GCM + 重组 | 硬件解码 | 端到端管线（持续吞吐） | 进程内存（RSS） |
|---|---|---|---|---|---|
| **H.264（NVENC MFT）** | ~1.40 ms（716 FPS 上限） | ~0.009 ms | ~0.14 ms | **1.55–1.59 ms（628–645 FPS）** | **~76 MiB** |
| **HEVC（NVENC MFT）** | ~1.91 ms（524 FPS 上限） | ~0.009 ms | — | **1.92–1.96 ms** | **~78–80 MiB** |

---

## 传输加密矩阵（诚实透明说明）

w2w 在不同网络与延迟档位下使用三条传输路径，各路径真实加密状态如下：

| 传输路径 | 线协议标识 | 机密性与完整性保护 | 适用场景 |
|---|---|---|---|
| **桌面 WebRTC（`str0m`）** | ICE / DTLS-SRTP + SCTP DataChannel | **端到端加密：DTLS-SRTP**（临时证书 + 信令绑定 DTLS 指纹） | 跨公网离线码（`w2w1:...`）与标准 WebRTC 会话 |
| **Gaming Mode 加密 UDP** | `"W2U"`（视频/FEC/NACK/音频）与 `"W2I"`（24B 输入） | **端到端加密：P-256 ECDH + RFC 5869 HKDF-SHA256（绑定 4 位 SAS）+ AES-128-GCM** + 64 包防重放窗口 | Gaming Mode 240 Hz 直连 UDP 通道 |
| **DirectStream TCP 回落** | `"WK"`（JSON 控制）、`"W2"`（视频）、`"WA"`（音频） | **明文 TCP** — 依赖可信局域网或已有 Overlay（WireGuard / Tailscale / EasyTier / ZeroTier）加密隧道 | 局域网 / Overlay 直连回落及 Android↔桌面直连 |

> **安全说明**：`v1.2.0` 中 DirectStream TCP（`WK`/`W2`/`WA`）在应用层为明文，请仅在可信局域网或已加密的 Overlay 组网（WireGuard / Tailscale / EasyTier）上使用。为 DirectStream TCP 增加应用层 TLS/AEAD 加密已在后续路线图中规划，详见 [SECURITY.md](SECURITY.md)。

---

## 四端分级连通率说明

纯无中转 P2P 连通率受物理网络环境（CGNAT、运营商 IPv6 防火墙、路由器 conntrack 老化、企业/校园网 UDP 封锁）制约：

| 链路场景 | 覆盖的四端组合 | 预期连通率 | 保证级别 |
|---|---|---|---|
| **同局域网（LAN）** | 任意四端 4×4 互控（含 Android 被控） | **~100%** | **核心保证**（UDP `47820` 自动发现，免复制直连） |
| **已有 Overlay（Tailscale / ZeroTier / EasyTier / WireGuard）** | 任意四端 4×4 互控（含蜂窝网 Android） | **~95%+** | **核心保证**（自动识别虚拟网卡，绝不抢占 Android `VpnService`） |
| **家庭宽带 ↔ 家庭宽带 / Wi-Fi Android（同运营商）** | 四端互控 | ~65%–80%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **家庭宽带 ↔ 家庭宽带（跨运营商）** | 四端互控 | ~55%–70%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **移动蜂窝网主控 → 家庭宽带被控** | Android / 笔记本 → 桌面端 | ~45%–60%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **任意端 → 4G/5G 蜂窝网 Android 被控** | 任意端 → 蜂窝网 Android | **<20%–40%**（强依赖移动 IPv6 入站与前台保活） | **不保证高可用** — 建议切 Wi-Fi 或启用 Overlay |
| **严格防火墙网（企业 / 校园 / 酒店）** | 任意组合 | **0%–15%** | **不承诺**（若封禁非 DNS UDP，需走已有 VPN/Overlay） |

任何链路建连失败时，w2w 均会输出结构化 **`DiagnosticTriplet`**（`local_net`、`remote_net`、`failure_reason`、`suggested_action`），明确给出原因与建议切换方案。

---

## 安全架构设计

w2w 面向全球用户采用中立、透明、最小暴露面的安全原则：

1. **按需开启监听**：被控端空闲时默认不监听任何网络端口；仅在用户主动启动「开启被控」时才临时绑定端口，断开后立即释放。
2. **显式本机确认 + 4 位 SAS 核对**：所有入站连接均需被控端核对对端名称与 4 位短认证码（SAS）并手动点击「允许」后才会启动推流与输入注入，不提供静默无人值守控机。
3. **无锁授权快路径**：`HostConsentGuard` 通过 `AtomicBool` 在 1000 Hz `W2I` 游戏输入与标准控制事件上实时强制执行授权门禁。
4. **不可隐藏的活跃共享指示**：桌面端被控期间常驻状态条与一键「断开」按钮；Android 端使用系统标准 `foregroundServiceType="mediaProjection"` 前台通知栏并提供快捷断开入口。
5. **直播 / 隐私遮罩模式**：一键隐藏界面中的 IP、离线码与二维码，防止录屏/直播期间泄露网络端点。
6. **零内核驱动与系统安全边界尊重**：不安装内核驱动、不提供黑屏遮蔽功能、不抢占 Android `VpnService`，不绕过 Windows UAC / 锁屏界面与 Android `FLAG_SECURE`。

完整安全模型与漏洞披露流程见 [SECURITY.md](SECURITY.md)。

---

## 文档索引

- [ARCHITECTURE.md](ARCHITECTURE.md) — Rust 4-crate 与 Android 分层 Mermaid 架构图、Gaming Mode 与音频数据流、完整线协议契约与 `unsafe` 边界清单。
- [SPEC.md](SPEC.md) — `v1.2.0` 精简技术规格说明书与四端能力边界表。
- [SECURITY.md](SECURITY.md) — 传输加密矩阵、会话安全不变量与漏洞披露方式。
- [CONTRIBUTING.md](CONTRIBUTING.md) — 本地开发配置、CI 质量门禁、模块边界纪律与 PR 检查清单。
- [CHANGELOG.md](CHANGELOG.md) — 版本变更记录（`v1.2.0`、`v1.1.0`、`v1.0.4`、`v1.0.0`）。
- [docs/adr/README.md](docs/adr/README.md) — 核心架构决策记录（ADR）。

---

## 下载与使用指南

### 1. Release 产物清单

前往 **GitHub Releases** 下载对应平台安装包与 `SHA256SUMS.txt`：

| 平台 | Release 产物文件名 | 包含内容 |
|---|---|---|
| **Windows (x86_64)** | `w2w-v1.2.0-windows-x86_64.zip` | `w2w-desktop.exe`、`w2w-netcheck.exe`、`README.md`、`LICENSE` |
| **Linux (x86_64)** | `w2w-v1.2.0-linux-x86_64.tar.gz` | `w2w-desktop`、`w2w-netcheck`、`w2w.desktop`、`install.sh`、图标、`README.md`、`LICENSE` |
| **macOS (Apple Silicon / Intel)** | `w2w-v1.2.0-macos-{arm64,x86_64}.{dmg,tar.gz}` | `w2w.app`（含 `w2w-desktop`、`w2w-netcheck` 与完整 `Info.plist`） |
| **Android (Universal)** | `w2w-v1.2.0-android-universal.apk` | 含 `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` 的通用安装包 |

下载后校验 SHA-256：

```powershell
# Windows (PowerShell)
Get-FileHash .\w2w-v1.2.0-windows-x86_64.zip -Algorithm SHA256
```

```bash
# Linux
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS
shasum -a 256 -c SHA256SUMS.txt
```

### 2. Linux 快速安装桌面入口

```bash
tar -xzf w2w-v1.2.0-linux-x86_64.tar.gz
cd w2w-v1.2.0-linux-x86_64
./install.sh                  # 安装到 $HOME/.local/bin 与桌面应用菜单（无需 root）
# 卸载: ./install.sh --uninstall
```

### 3. 三种连接方式

1. **同局域网自动发现（免复制粘贴）**：两端接入同一 Wi-Fi / 局域网 → 被控端点击「开启被控」→ 主控端点击局域网列表（UDP `47820`）中的目标设备 → 被控端核对 4 位 SAS 码并确认「允许」。
2. **已有 Overlay 自动借道**：若两端已运行 Tailscale / ZeroTier / EasyTier / WireGuard，w2w 会自动识别虚拟网卡（`tailscale*`、`utun*`、`zt*`、`wg*`、`et*`、`tun*` 及 `100.64.0.0/10`、`fd7a:115c:a1e0::/48`）并优先使用。
3. **跨公网离线紧凑连接码（`w2w1:...`）**：主控端生成约 120–240 字节的 Offer 码（文本或二维码），通过任意消息工具发给被控端，粘贴回传的 Answer 码即可通过 `str0m` WebRTC DTLS-SRTP 直连。

---

## 各平台系统权限说明

- **Windows**：首次运行时在防火墙中放行 `w2w-desktop`（UDP `47820` 发现 + 临时媒体端口）。未签名的开源发布包可能触发 SmartScreen 提示，可校验 `SHA256SUMS.txt` 或自行源码构建。不安装内核驱动，不支持锁屏/UAC 提权窗口远程操作。
- **macOS（12.3+）**：在 *系统设置 → 隐私与安全性* 中授予 **屏幕录制**、**辅助功能** 与 **本地网络** 权限。macOS 15+ 会按系统策略定期重新确认录屏授权。未公证构建首次打开可右键 `w2w.app` →「打开」或运行 `xattr -dr com.apple.quarantine w2w.app`。
- **Linux**：X11 使用 `XShm` / `XTest` 开箱即用；Wayland 使用 `xdg-desktop-portal` + PipeWire（每次共享需系统弹窗确认）。实时音频需安装 `pipewire-pulse` 或 `pulseaudio-utils`（`parec` / `pacat`）。局域网发现需放行 `47820/udp`。
- **Android（API 26+ / Android 13–14+）**：
  - Android 14+ 每次启动 `MediaProjection` 共享均需弹窗授权。
  - Android 13+ 侧载 APK 需先在 *设置 → 应用 → w2w → 右上角 `⋮` → 允许受限设置* 解锁，再开启 **w2w 无障碍服务** 进行远程输入注入。
  - 建议将电池优化设为**无限制**并保持前台通知权限开启。
  - Android 10+ 授予 `RECORD_AUDIO` 后可采集设备内部媒体/游戏音频（`AudioPlaybackCapture`）；拒绝时自动降级为纯画面共享。
  - 系统级 `FLAG_SECURE` 受保护界面由系统自动渲染为黑屏，w2w 不绕过此保护。

---

## 网络可达性实测工具（`w2w-netcheck`）

跨公网使用前，可运行内置探针实测本机 IPv6 入站可达性、NAT 类型、Overlay 网卡识别以及 10 分钟 2 Mbps 稳态流（含 2×20 s 静默 conntrack 老化窗口）：

```bash
cargo run --release -p w2w-netcheck -- --help
```

> 导出的 `netcheck-results*.json` / `.csv` 已默认写入 `.gitignore`，对外分享日志前请脱敏公网 IP。

---

## 本地开发与四端构建指南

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
- **Android 开发依赖**：JDK 17、Android SDK & NDK、`cargo-ndk`、`rustup target add aarch64-linux-android armv7-linux-androideabi`。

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

### 卫生检查与发版打包

```bash
# 检查零硬编码绝对路径、无敏感隐私文件入库、macOS Info.plist 合法性
python3 packaging/check-hygiene.py --repo-root .

# macOS 组装 w2w.app / .tar.gz / .dmg
bash packaging/macos/package-macos.sh --version v1.2.0
```

```powershell
# Windows 本地打包（输出至 dist/v1.2.0/）
powershell -ExecutionPolicy Bypass -File packaging/package-release.ps1 -Version v1.2.0
```

---

## 许可证

本项目采用 **GNU Affero General Public License v3.0（`AGPL-3.0-only`）** 开源许可证，全文见 [LICENSE](LICENSE)。

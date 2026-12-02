# w2w — Cross-Platform Peer-to-Peer Remote Desktop

> **开源 · 免费 · 免登录 · 零官方中转 · 零托管公共信令 · Windows / macOS / Linux / Android 四端 4×4 互通（全端均支持主控与被控）**

[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](#许可证)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-brightgreen.svg)](#下载与使用指南)
[![Zero Relay](https://img.shields.io/badge/architecture-Zero%20Official%20Relay-orange.svg)](#四端分级连通率说明)

**w2w** 是一款面向全球用户的开源免费纯 P2P 跨平台远程桌面工具：无需注册账号、不经过任何官方中转服务器、不依赖官方公共信令服务。通过**局域网自动发现 → 本机已有 Overlay 网络自动借道 → 跨公网离线紧凑连接码**三级通道，直接建立端到端加密连接，实现 Windows、macOS、Linux 与 Android 任意两端之间的 4×4 互控；并在 **v1.1.0** 中新增 **游戏模式（Gaming Mode：1080p→1080p @ 240 FPS 零拷贝硬件管线 + `W2U`/`W2I` 加密 UDP 零队头阻塞通道）**。

### v1.1.0 Gaming Mode 性能亮点

- **Windows 零拷贝单卡 GPU 管线**：`IDXGIOutput5::DuplicateOutput1`（兼容 SDR 与 HDR10/FP16 游戏）→ `ID3D11VideoProcessorBlt` 显存内直转 NV12 → 通用 **Windows Media Foundation 硬件异步 MFT**（自动适配 NVIDIA NVENC / AMD AMF / Intel QSV，支持 H.264 与 HEVC 实时码率调节，0 B 帧，0 MB/s PCIe CPU 回读）。
- **独立纯 D3D11 Flip-Model 240Hz 全屏渲染器**：`IDXGISwapChain3`（`FLIP_DISCARD | ALLOW_TEARING | WAITABLE_OBJECT`）+ HLSL NV12→RGB 直出，全屏期间 `egui` 暂停重绘（0 Hz），原生 `WM_INPUT` 原始键鼠捕获 + `Ctrl+Alt+Shift+G` `ClipCursor` 鼠标锁定，按 `Ctrl+Alt+Shift+Q` 一键安全退出。
- **零队头阻塞加密 UDP（`W2U` / `W2I`）**：基于 P-256 ECDH + RFC 5869 HKDF-SHA256 绑定 4 位 SAS 码派生双向 `AES-128-GCM` 密钥（零堆分配原地加解密），内置条纹交错 XOR FEC、4 槽零分配重组环、8 帧 NACK 重传环（RTT < 4ms 选择性重传 / ≥ 4ms 即时 IDR）、50Hz 延迟梯度拥塞控制、Windows `CreateWaitableTimerExW(HIGH_RESOLUTION)` 精准节拍（不修改全局 `timeBeginPeriod`）以及 250ms UDP 探测失败自动无缝回落 TCP DirectStream。
- **24 字节固定 `W2I` 二进制游戏输入**：原生相对鼠标增量（`MouseRel`）+ USB HID Usage Page `0x07` 扫描码（附 6-KRO 当前按住键快照丢包自愈）+ 锁自由 `AtomicBool` 授权快路径，并同步暂停后台 LAN 广播以消除抖动。
- **Android 144Hz/165Hz & 硬件 HEVC**：解除 120Hz 刷新率锁（原生适配 144Hz/165Hz 面板）、支持 `video/hevc` 低延迟硬编硬解、修复逐帧 `containsSpsNal` 扫描与高刷 Touchpad Compose 重组开销，并支持 Android 8+ 外接键鼠 `requestPointerCapture()` 相对输入。
- **实测基准（NVIDIA GeForce RTX 5060 Ti，1920×1080 → 1920×1080 Release）**：
  - H.264 全链路零拷贝（NVENC MFT 编码 + `W2U` AES-128-GCM 重组 + DXVA 硬解）：**编码 1.40 ms（716 FPS 上限）· 加密重组 0.009 ms · 解码 0.14 ms · 端到端管线 1.55 ms（645 FPS 持续吞吐）· 进程 RSS 75.6 MiB**。
  - HEVC 硬件编码 + `W2U` 通道：**编码 1.91 ms（524 FPS 上限）· 管线 1.92 ms · 进程 RSS 78.5 MiB**。

完整技术规格见 [SPEC.md](SPEC.md)。

---

## 目录

- [四端分级连通率说明](#四端分级连通率说明)
- [安全架构特性](#安全架构特性)
- [四端架构总览](#四端架构总览)
- [下载与使用指南](#下载与使用指南)
- [各平台系统权限说明](#各平台系统权限说明)
- [阶段 0：w2w-netcheck 网络实测工具](#阶段-0w2w-netcheck-网络实测工具)
- [本地开发与四端构建指南](#本地开发与四端构建指南)
- [v1.0.0 明确不做的范围](#v100-明确不做的范围)
- [许可证](#许可证)

---

## 四端分级连通率说明

纯 P2P 无中转连接受物理网络环境（CGNAT、运营商 IPv6 防火墙、路由器 conntrack 老化、企业/校园网 UDP 封锁）制约。w2w 按真实网络场景诚实分级标注预期连通率：

| 链路场景 | 覆盖的四端组合 | 预期连通率（视实际网络而定） | 说明 |
|---|---|---|---|
| **同局域网（LAN）** | 任意四端 4×4 互控（含 Android 被控） | **~100%** | **核心保证**（UDP 47820 自动发现，免复制直连） |
| **已有 Overlay（Tailscale / ZeroTier / EasyTier / WireGuard 等）** | 任意四端 4×4 互控（含蜂窝网 Android） | **~95%+** | **核心保证**（自动识别虚拟网卡并优先借道） |
| **家庭宽带 ↔ 家庭宽带 / WiFi 下 Android（同 ISP）** | 四端互控 | ~65%–80%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **家庭宽带 ↔ 家庭宽带（跨 ISP）** | 四端互控 | ~55%–70%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **移动蜂窝网主控 → 家庭宽带被控** | Android / 笔电 → Win / macOS / Linux | ~45%–60%（可用 `w2w-netcheck` 实测） | 尽力直连 + 诊断三元组 |
| **任意端 → 4G/5G 蜂窝网 Android 被控** | 任意端 → 4G/5G Android | **<20%–40%**（强依赖移动 IPv6 入站与前台保活） | **不保证高可用**，建议切换 WiFi 或启用本机 Overlay |
| **严格防火墙网（企业 / 校园 / 酒店）** | 任意组合 | **0%–15%** | **不承诺**（若封禁非 DNS UDP，需走已有 VPN/Overlay） |

> 无论哪条链路建连失败，w2w 均会输出结构化**诊断三元组** `DiagnosticTriplet { local_net, remote_net, failure_reason, suggested_action }`，清晰指出失败原因与建议切换路径（例如切 WiFi 或启用 Tailscale / ZeroTier / WireGuard）。

---

## 安全架构特性

w2w 采用零信任、端到端加密与最小暴露面设计：

1. **端到端加密传输（DTLS-SRTP）**：全部视频流与输入控制通道运行在 WebRTC DTLS-SRTP 加密链路之上，无任何第三方中转节点可解密画面或键鼠输入。
2. **按需开启监听**：被控端默认不监听网络端口；仅在用户主动启动「开启被控」时才临时分配 UDP socket，会话结束立即关闭释放。
3. **显式会话确认 + 4 位 SAS 指纹核对**：任何入站连接均需被控端核对 4 位短认证码（SAS）并手动确认「允许」后才会启动推流与输入注入，不提供静默无人值守直连。
4. **活跃共享状态指示与一键断开**：
   - 桌面端被控期间常驻醒目的会话状态条与一键「立即断开」按钮；
   - Android 端使用系统标准的 `foregroundServiceType="mediaProjection"` 前台服务通知栏并提供快捷断开入口。
5. **透明与最小权限原则**：不提供黑屏遮蔽功能，不安装内核级驱动，不绕过操作系统原生安全机制（如 Windows UAC 与 Android `FLAG_SECURE`）。

---

## 四端架构总览

w2w 采用 **单一共享 Rust 核心（`w2w-proto` + `w2w-core`）+ 桌面纯 Rust 应用（`w2w-desktop`）+ Android 原生 Kotlin/Compose 应用（`android/`）** 三层架构：

```text
┌────────────────────────────────────────────────────────────────────────────┐
│                           UI 与平台交互壳层                                  │
├───────────────────┬───────────────────┬───────────────────┬────────────────┤
│   Windows 桌面    │    macOS 桌面     │    Linux 桌面     │  Android 原生  │
│  eframe / egui    │  eframe / egui    │  eframe / egui    │ Kotlin+Compose │
│  GDI / DXGI 采集  │ ScreenCaptureKit  │ X11 XShm /        │ MediaProjection│
│  SendInput 注入   │ CGEvent 注入      │ Wayland Portal    │ Accessibility  │
│  OpenH264 编解码  │ OpenH264 编解码   │ XTest / OpenH264  │ MediaCodec硬编 │
├───────────────────┴───────────────────┴───────────────────┴────────────────┤
│                 共享 Rust 内核（crates/w2w-core + w2w-proto）               │
│  • 3 级通道枚举：L1 局域网 UDP 47820 → L1.5 Overlay 网卡借道 → L2 离线码     │
│  • 传输引擎：str0m (纯 Rust Sans-I/O WebRTC · 单 UDP · DTLS-SRTP · GCC)    │
│  • 会话安全：按需监听 · 4 位 SAS 指纹核对 · 显式确认 · 诊断三元组            │
│  • 统一帧封装头("W2") + 归一化坐标(0.0..=1.0) + Android 导航键消息           │
│  • C ABI / JNI 导出（供 Android arm64-v8a / armeabi-v7a 加载 libw2w_core.so）│
└────────────────────────────────────────────────────────────────────────────┘
```

### 仓库目录结构

```text
w2w/
├── Cargo.toml                   # Rust Workspace 根配置（纯相对路径）
├── SPEC.md                      # 架构与协议唯一事实源
├── README.md                    # 本文档
├── LICENSE                      # GNU AGPL-3.0 许可证全文
├── crates/
│   ├── w2w-proto/               # 跨四端数据协议、帧头、w2w1 离线码、诊断三元组
│   ├── w2w-core/                # P2P 引擎、通道枚举、str0m 会话、安全状态机、JNI/C ABI
│   ├── w2w-netcheck/            # 阶段 0 网络实测探针（稳态流 + NAT/conntrack 老化测试）
│   └── w2w-desktop/             # Windows / macOS / Linux 主控 + 被控一体应用
├── android/                     # Android 原生工程（Kotlin / Compose / MediaCodec / JNI）
├── packaging/                   # 四端标准化打包脚本、.desktop、Info.plist、卫生检查
└── .github/workflows/           # GitHub Actions 四端自动化测试（CI）与发版（Release）
```

---

## 下载与使用指南

### 1. 下载对应平台 Release 产物

前往本仓库的 **GitHub Releases** 页面，按平台下载对应文件与 `SHA256SUMS.txt`：

| 平台 | Release 产物文件名 | 包含内容 |
|---|---|---|
| **Windows (x86_64)** | `w2w-v1.0.4-windows-x86_64.zip` | `w2w-desktop.exe`、`w2w-netcheck.exe`、`README.md`、`LICENSE` |
| **Linux (x86_64)** | `w2w-v1.0.4-linux-x86_64.tar.gz` | `w2w-desktop`、`w2w-netcheck`、`w2w.desktop`、`install.sh`、`README.md`、`LICENSE` |
| **macOS (Apple Silicon)** | `w2w-v1.0.0-macos-arm64.dmg` / `.tar.gz` | `w2w.app`（含 `w2w-desktop`、`w2w-netcheck` 与完整 `Info.plist` 权限说明） |
| **macOS (Intel)** | `w2w-v1.0.0-macos-x86_64.dmg` / `.tar.gz` | 同上（`x86_64-apple-darwin` 构建） |
| **Android (Universal)** | `w2w-v1.0.0-android-universal.apk` | 含 `arm64-v8a` + `armeabi-v7a` `libw2w_core.so` 的统一安装包 |

### 2. 校验文件完整性（SHA-256）

下载后建议对照 `SHA256SUMS.txt` 校验：

```powershell
# Windows (PowerShell)
Get-FileHash .\w2w-v1.0.0-windows-x86_64.zip -Algorithm SHA256
```

```bash
# Linux
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS
shasum -a 256 -c SHA256SUMS.txt
```

### 3. Linux 快速安装桌面入口

```bash
tar -xzf w2w-v1.0.0-linux-x86_64.tar.gz
cd w2w-v1.0.0-linux-x86_64
./install.sh                  # 安装到 $HOME/.local/bin 与桌面应用菜单（无需 root）
# 如需卸载: ./install.sh --uninstall
```

### 4. 三种连接方式

1. **同局域网自动发现（免复制粘贴）**：
   - 两端连接同一 WiFi / 局域网；
   - 被控端点击「开启被控」；
   - 主控端在局域网设备列表（UDP `47820` 自动发现）中直接点击目标设备，被控端核对 4 位 SAS 码并确认「允许」即可连通。
2. **已安装 Overlay 组网自动借道（跨网推荐）**：
   - 若两端已运行 Tailscale / ZeroTier / EasyTier / WireGuard，w2w 会自动扫描系统虚拟网卡（如 `tailscale*`、`utun*`、`zt*`、`wg*`、`et*`、`tun*` 及 `100.64.0.0/10`、`fd7a:115c:a1e0::/48`）并优先使用 Overlay 候选地址，**不会抢占 Android `VpnService`**。
3. **跨公网离线紧凑连接码（零服务器）**：
   - 主控端生成紧凑连接码 `w2w1:<base64url>`（约 120–240 字节，支持文本复制或二维码）；
   - 通过任意聊天工具、邮件或备忘录发给被控端粘贴，被控端回传 Answer 码；
   - 双端通过 `str0m` 在单 UDP socket 上并发 ICE 打洞与 DTLS-SRTP 握手，被控端核对 4 位 SAS 码确认「允许」后开始控制。

---

## 各平台系统权限说明

四端操作系统对屏幕采集与输入注入均有严格的权限边界，请按以下指引完成首次授权：

### Windows
- **SmartScreen 提示**：未签名的开源发布包首次运行可能触发 Windows SmartScreen 未知发布者提示；可核对 `SHA256SUMS.txt` 或自行从源码复现构建。
- **防火墙**：首次启动时允许 `w2w-desktop` 通过网络（UDP `47820` 局域网发现 + 临时 UDP 媒体端口）。
- **系统边界**：不安装内核驱动，因此**不支持锁屏/登录界面与 UAC 管理员提权弹窗的远端操作**。

### macOS（TCC 权限）
- **必需权限**（系统设置 → 隐私与安全性）：
  1. **屏幕录制（Screen Recording）**：`NSScreenCaptureUsageDescription` — 用于被控端采集屏幕画面（最低要求 macOS 12.3+）。
  2. **辅助功能（Accessibility）**：`NSAccessibilityUsageDescription` — 用于被控端通过 `CGEvent` 注入远端键鼠事件。
  3. **本地网络（Local Network）**：`NSLocalNetworkUsageDescription` — 用于局域网 UDP 47820 自动发现。
- **macOS 15+ 定期重弹提示**：macOS 15 及以上系统会定期要求重新确认屏幕录制授权，属系统默认安全策略。
- **未公证开源构建首次打开**：若系统提示「无法验证开发者」，请右键点击 `w2w.app` 选择「打开」，或在终端运行：
  ```bash
  xattr -dr com.apple.quarantine w2w.app
  ```

### Linux（X11 与 Wayland）
- **X11 会话**：通过 `XShm`（采集）与 `XTest`（输入注入）开箱即用。
- **Wayland 会话**：通过 `xdg-desktop-portal` + PipeWire 与 `RemoteDesktop` Portal 交互授权（GNOME / KDE 主流桌面环境支持良好；Wayland 安全模型要求每次会话启动时由用户在系统弹窗中确认共享屏幕）。
- **防火墙（ufw / firewalld）**：如需局域网发现，放行 `47820/udp`。

### Android（13 / 14+ 权限指引）
1. **Android 14+ 录屏权限**：系统要求每次启动 `MediaProjection` 屏幕共享都必须弹出确认框，无法静默复用历史 Token。
2. **Android 13+「受限设置（Restricted Settings）」解锁无障碍权限**（仅当手机作为**被控端**需要远端操控时）：
   - 侧载安装的 APK 默认被 Android 13+ 限制开启无障碍服务；
   - 解锁步骤：**设置 → 应用 → w2w → 右上角 `⋮` 菜单 → 允许受限设置（Allow restricted settings）** → 返回「无障碍（Accessibility）」开启 **w2w 远程控制服务**。
3. **后台保活与电池优化**：
   - 被控期间 w2w 会展示系统前台服务通知栏，请保持通知权限开启；
   - 在系统电池设置中将 w2w 设为**无限制（Unrestricted）**，防止系统省电策略在切换应用时终止共享进程。
4. **`FLAG_SECURE` 限制**：银行、密码管理器等声明了 `FLAG_SECURE` 的窗口会由 Android 系统强制渲染为黑屏，w2w 不会绕过此系统级保护。

---

## 阶段 0：`w2w-netcheck` 网络实测工具

在跨公网使用前，建议使用内置探针 `w2w-netcheck` 实测所在网络环境的真实 P2P 可达性（IPv6 可打洞率、IPv4 NAT 类型、Overlay 虚拟网卡探测、路由器 conntrack 老化与稳态吞吐）。

### 实测项说明
- **本地网络画像**：枚举本机 LAN、Overlay（Tailscale/ZeroTier/EasyTier/WireGuard）、IPv6 全局地址与 STUN 映射 NAT 类型；
- **双端打洞与 10 分钟稳态流压测**：支持单 UDP socket 持续 10 分钟 2 Mbps 稳态流测试，并在中间插入 **2 × 20s 静默老化窗口**，专门检测路由器的短老化与 NAT 会话表限制；
- **诊断三元组输出**：出现建连失败或丢包时直接输出结构化原因与网络建议。

### 运行方式

```bash
# 查看完整命令行参数与子命令帮助
cargo run --release -p w2w-netcheck -- --help

# 或直接使用 Release 包中的可执行文件
./w2w-netcheck --help
```

常见实测流程：
1. **单机本地环境自检**：运行 `w2w-netcheck` 检查本机 IPv6 全局地址、NAT 类型与已识别的 Overlay 虚拟网卡；
2. **跨网双端对测**：在两端分别按 `--help` 提示启动探针，记录首次联通耗时、10 分钟 2 Mbps 稳态丢包率以及 2×20s 静默后会话是否存活；
3. **隐私提醒**：导出的 `netcheck-results*.json` / `.csv` 已默认加入 `.gitignore`，**对外分享前请先脱敏公网 IP，切勿提交到仓库**。

---

## 本地开发与四端构建指南

> 所有构建与打包命令均基于项目根目录的**相对路径**，无任何硬编码绝对路径。

### 1. 基础环境要求
- **Rust**：1.78+（通过 [rustup](https://rustup.rs) 安装）
- **Linux 桌面开发依赖（Ubuntu / Debian）**：
  ```bash
  sudo apt-get update
  sudo apt-get install -y pkg-config cmake nasm \
    libx11-dev libxext-dev libxrandr-dev libxtst-dev libxi-dev \
    libgl1-mesa-dev libxkbcommon-dev libwayland-dev \
    libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libgtk-3-dev
  ```
- **Android 开发依赖**（如需编译 APK）：JDK 17、Android SDK & NDK、`cargo-ndk`、`rustup target add aarch64-linux-android armv7-linux-androideabi`。

### 2. 运行测试与编译桌面端（Windows / macOS / Linux）

```bash
# 运行全部 Rust workspace 单元测试与集成测试
cargo test --workspace

# 编译桌面应用与网络实测探针（Release）
cargo build --release -p w2w-desktop -p w2w-netcheck
```

### 3. 编译 Android 原生内核与 APK

```bash
# 1. 编译 arm64-v8a 与 armeabi-v7a 原生动态库 libw2w_core.so
cargo ndk -t arm64-v8a -t armeabi-v7a \
  -o android/app/src/main/jniLibs \
  build --release -p w2w-core

# 2. 运行 Android 单元测试并构建 APK
cd android
./gradlew testDebugUnitTest assembleDebug
# 构建 Release APK（请在本地配置签名属性或使用 CI Secrets，切勿提交 keystore！）
./gradlew assembleRelease
```

### 4. 标准化打包与发版流水线

- **仓库卫生与隐私自检**（检查零硬编码绝对路径、无私钥/缓存入库、`Info.plist` 合法性）：
  ```bash
  python3 packaging/check-hygiene.py --repo-root .
  ```
- **macOS 本地组装 `w2w.app`、`.tar.gz` 与 `.dmg`**：
  ```bash
  bash packaging/macos/package-macos.sh --version v1.0.0
  ```
- **Windows 本地一键汇总打包**（输出到 `dist/v1.0.0/`，自动生成 `SHA256SUMS.txt` 与 `RELEASE_NOTES.md`，打包前自动拦截任何 `.key`/`.jks`/`.env`/`.cache` 隐私文件）：
  ```powershell
  powershell -ExecutionPolicy Bypass -File packaging/package-release.ps1 -Version v1.0.0
  ```
- **GitHub Actions 四端自动发版**：
  - 每次 Push / PR 自动触发 `.github/workflows/ci.yml`（绝对路径与隐私扫描 + Win/Linux/macOS `cargo test --workspace` + Android NDK/Gradle 单测与构建）；
  - 推送版本标签（如 `git tag v1.0.0 && git push origin v1.0.0`）自动触发 `.github/workflows/release.yml`，并行构建 Windows / Linux / macOS (`arm64` + `x86_64`) / Android 四端标准包、生成 `SHA256SUMS.txt` 并发布 GitHub Release。

---

## v1.0.0 明确不做的范围

- 不托管任何官方中转或公网公共信令服务器；
- 不写 Windows 内核驱动（不支持锁屏/登录界面与 UAC 提权窗口控制）；
- 不提供永久静默无人值守控机或黑屏隐私遮蔽模式；
- 不承诺 4G/5G 蜂窝网 Android 被控纯 P2P 必通（明确引导优先 WiFi 或已有 Overlay）；
- 不绕过 Android `FLAG_SECURE` 系统级保护。

---

## 许可证

本项目采用 **GNU Affero General Public License v3.0 (AGPL-3.0)** 开源许可证：

- [LICENSE](LICENSE)（GNU Affero General Public License, Version 3）

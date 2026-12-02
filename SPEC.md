# w2w 技术规格说明书（SPEC.md）

> **版本**：`v1.0.0`（四端 4×4 互通架构与工程交付基线）
> **许可证**：MIT OR Apache-2.0（独立纯净代码库）
> **核心铁律**：开源 · 免费 · 免登录 · 官方零中转 · 官方零托管公共信令 · **Windows / macOS / Linux / Android 四端 4×4 互通（均支持主控与被控）**

---

## 1. 架构总览

采用 **单共享 Rust 内核（`w2w-core`）+ 桌面纯 Rust 应用（`w2w-desktop`）+ Android 原生 Kotlin/Compose 应用（`android/`）** 三层结构：

```text
w2w/
├── Cargo.toml                   # Rust Workspace 根配置（纯相对路径）
├── SPEC.md                      # 本文档：架构与协议唯一事实源
├── README.md                    # 项目说明、分级承诺、构建与发版指南
├── crates/
│   ├── w2w-proto/               # 共享数据协议：控制/输入事件、媒体帧头、离线连接码、诊断三元组、安全握手消息
│   ├── w2w-core/                # 共享 P2P 引擎：多通道枚举(LAN/Overlay/IPv6/STUN)、str0m WebRTC 引擎、离线码带外交换、会话与反诈状态机、C ABI / JNI 导出
│   ├── w2w-netcheck/            # 阶段 0 网络实测探针（含 10 分钟 2Mbps 稳态流 + 2×20s 静默老化测试）
│   └── w2w-desktop/             # 桌面三端（Win/macOS/Linux）主控+被控一体应用（wgpu/egui UI + 平台采集/注入/编解码 Trait + 局域网自动发现 + 强制确认弹窗）
├── android/                     # Android 原生工程（Kotlin + Jetpack Compose + MediaProjection + MediaCodec + SurfaceView + AccessibilityService + JNI/Core 桥接）
├── packaging/                   # 四端 Release 打包脚本（Windows .zip / Linux .tar.gz + AppDir / macOS .app + .dmg / Android .apk + SHA256SUMS）
└── .github/workflows/           # GitHub Actions 四端（Win/Linux/macOS/Android）自动化测试与发版流水线
```

---

## 2. 协议与数据契约（跨四端严格一致）

### 2.1 零官方服务器发现与连接（3 级通道枚举）
1. **L1 局域网自动发现（UDP 组播/广播）**：默认端口 `47820/UDP`，每 2 秒广播轻量 JSON/CBOR 信标（含 `device_id`、`device_name`、`platform`、`listen_port`、`pubkey_fp`、`overlay_ips`）。发现后点击设备即可在局域网直接带内完成 WebRTC SDP Offer/Answer 交换，**无需复制粘贴**。
2. **L1.5 本机 Overlay 自动借道**：自动扫描系统网卡（`tailscale*`、`utun*`、`zt*`、`wg*`、`et*`、`tun*` 及 `100.64.0.0/10`、`fd7a:115c:a1e0::/48` 等常见 Overlay 网段），在候选地址中自动优先标注 `Overlay` 通道，**绝不内嵌抢占 Android `VpnService`**。
3. **L2 离线紧凑连接码（无服务器跨公网）**：
   * 格式：`w2w1:<base64url(deflate(CompactSignal))>`（约 120–240 字节，支持复制粘贴与二维码）。
   * 包含：`role`（`offer` / `answer`）、`session_id`、`device_name`、`platform`、`sas_nonce`、`sdp_min`（`ice_ufrag`、`ice_pwd`、`dtls_fingerprint`、`candidates[]`）。
   * 双端交换 Offer → Answer 后，由 `str0m` 在单 UDP socket 上同时发起 ICE 连通性检查与 DTLS-SRTP 加密握手。
4. **L3 诊断三元组（失败一等公民）**：
   * 无论哪条链路失败，必须输出结构化 `DiagnosticTriplet { local_net, remote_net, failure_reason, suggested_action }`，例如检测到 Android 蜂窝网且无 Overlay 时直接给出黄牌警告并建议切 WiFi 或开启 Tailscale/EasyTier。

### 2.2 传输层与媒体/控制双通道
* **传输底座**：`str0m`（纯 Rust Sans-I/O WebRTC，MIT/Apache-2.0），全权接管单 UDP socket，自带 ICE 打洞、DTLS-SRTP 端到端加密、TWCC/GCC 拥塞控制与 NACK/PLI 丢包恢复；**支持同局域网/Overlay 下直接 UDP/TCP 轻量信令交换 + 跨公网离线码交换**。
* **媒体流**：
  * 帧封装协议（跨四端统一）：`[magic:2B="W2"][codec:1B (1=H264, 2=RAW_JPEG/RGBA)][flags:1B (bit0=keyframe)][width:2B][height:2B][seq:4B][timestamp_ms:8B][payload_len:4B][payload...]`。
  * 编码抽象 `VideoEncoder` / `VideoDecoder` Trait：
    * **桌面端默认**：H.264（静态 `openh264` 零外部工具链依赖，兼容 Win/Linux/macOS 全架构，零 `vcpkg`/FFmpeg 地狱），预留硬编/JPEG 快速帧模式热切换接口。
    * **Android 端**：原生 `MediaCodec`（H.264 `video/avc` 硬编/硬解，零拷贝直连 `SurfaceView` / `VirtualDisplay`）。
* **控制通道（DataChannel / 可靠有序消息）**：
  * JSON / 二进制编码的 `ControlMessage`：
    * `AuthRequest { controller_name, controller_platform, sas_code }`
    * `AuthDecision { accepted: bool, reason: Option<String> }`
    * `PointerEvent { action: Move|Down|Up|Scroll, x_norm: f32, y_norm: f32, button: u8, delta_y: f32 }`（使用 `0.0..=1.0` 归一化坐标，天然适配不同分辨率与竖屏 Android！）
    * `KeyEvent { key_code: u32, pressed: bool, modifiers: u8 }`
    * `AndroidNavAction { action: Back|Home|Recents|PowerDialog|Notifications }`（供桌面/手机控制 Android 时一键触发系统导航键）
    * `Ping / Pong`（实时测 RTT 与连接健康状态）
    * `Disconnect { reason }`

### 2.3 安全与反诈不可妥协红线（代码强制执行）
1. **按需开启监听**：被控端默认不监听公网端口；仅当用户主动点击「开启被控 / 允许本次协助」时才分配临时端口，断开后立即关闭 socket。
2. **强制本机物理确认 + 4 位 SAS 核对码**：任何远端连接请求必须经被控端用户本机点击「允许」才开始推流与放行输入注入；绝不提供静默无人值守密码直连。
3. **不可隐藏的共享状态提示**：被控期间桌面端常驻醒目顶部状态栏（含一键红色「立即断开」按钮），Android 端强制前台服务通知栏（`foregroundServiceType="mediaProjection"`）+ 常驻悬浮断开入口。
4. **严禁黑屏隐私遮蔽**。

---

## 3. 四端平台实现边界

| 平台 | 主控（观看 + 控制） | 被控（采集 + 注入） | 本地/CI 产物 |
|---|---|---|---|
| **Windows (x86_64)** | `eframe/egui` 画面渲染 + 键鼠/Android 导航栏 | Win32 GDI/DXGI 采集 + `SendInput` 注入 + `openh264` 编码 | `w2w-vX.Y.Z-windows-x86_64.zip`（含 `w2w-desktop.exe` + `w2w-netcheck.exe`） |
| **Linux (x86_64)** | `eframe/egui` 画面渲染 + 键鼠/Android 导航栏 | X11 (`XShm`/`XTest`) + Wayland (`xdg-desktop-portal` / PipeWire 适配入口) + `openh264` | `w2w-vX.Y.Z-linux-x86_64.tar.gz`（静态/musl 可执行 + `.desktop` 启动器） |
| **macOS (arm64/x86_64)** | `eframe/egui` 画面渲染 + 键鼠/Android 导航栏 | CoreGraphics / ScreenCaptureKit 采集 + `CGEvent` 注入 + `openh264` | `w2w-vX.Y.Z-macos-universal.tar.gz` / `.app` + `.dmg` 打包脚本与 CI 流水线 |
| **Android (arm64-v8a / armeabi-v7a)** | Kotlin/Compose + `MediaCodec` 硬解直出 `SurfaceView` + 触控板/直触模式 + 虚拟键鼠 | `MediaProjection` + `ForegroundService` + `MediaCodec` 硬编 + `AccessibilityService` 注入 | `w2w-vX.Y.Z-android-universal.apk`（含 `libw2w_core.so`） |

---

## 4. 明确不做的范围（v1.0.0）
* 不托管任何官方中转或公网公共信令服务器；
* 不写 Windows 内核驱动（不支持锁屏/UAC 提权窗口控制）；
* 不做永久静默无人值守控机、不做黑屏隐私模式；
* 不承诺 4G/5G 蜂窝网 Android 被控纯 P2P 必通（明确提示优先 WiFi / Overlay）；
* 不上架国内商业应用商店（仅 GitHub Release 开源分发）。

---

## 5. 路径与版本控制纪律
* 所有源码、配置、脚本中**严禁出现任何硬编码绝对路径**；
* 隐私文件、签名证书、密钥、`netcheck` 原始测速日志与大型模型权重全部写入 `.gitignore`；
* 按里程碑小步 `git commit`，完成端到端验收与四端打包后打 `v1.0.0` 标签。

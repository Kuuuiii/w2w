//! Multi-language support (English, Simplified Chinese, Japanese) and CJK font loader for `w2w-desktop`.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use w2w_proto::DiagnosticSeverity;

use crate::session::{ControllerPhase, HostPhase, TransportMode};

/// Supported UI languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    En,
    Zh,
    Ja,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::En, Language::Zh, Language::Ja];

    pub fn code(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::Zh => "zh",
            Language::Ja => "ja",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Language::En => "English",
            Language::Zh => "简体中文",
            Language::Ja => "日本語",
        }
    }

    pub fn from_code(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if lower.starts_with("zh") {
            Some(Language::Zh)
        } else if lower.starts_with("ja") || lower.starts_with("jp") {
            Some(Language::Ja)
        } else if lower.starts_with("en") {
            Some(Language::En)
        } else {
            None
        }
    }

    /// Detect preferred language from `W2W_LANG`, OS user locale, or standard POSIX env vars.
    pub fn detect_system() -> Self {
        if let Ok(override_lang) = std::env::var("W2W_LANG") {
            if let Some(lang) = Self::from_code(&override_lang) {
                return lang;
            }
        }

        #[cfg(target_os = "windows")]
        {
            if let Some(locale) = detect_windows_locale() {
                if let Some(lang) = Self::from_code(&locale) {
                    return lang;
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            if let Some(locale) = detect_macos_locale() {
                if let Some(lang) = Self::from_code(&locale) {
                    return lang;
                }
            }
        }

        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(key) {
                if let Some(lang) = Self::from_code(&val) {
                    return lang;
                }
            }
        }

        Language::En
    }

    /// Load user-saved language preference, falling back to OS locale detection.
    pub fn load_or_detect() -> Self {
        if let Some(path) = language_pref_path() {
            if let Ok(content) = fs::read_to_string(path) {
                if let Some(lang) = Self::from_code(&content) {
                    return lang;
                }
            }
        }
        Self::detect_system()
    }

    /// Persist user-selected language preference in the OS config directory.
    pub fn save(self) {
        if let Some(path) = language_pref_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(path, self.code());
        }
    }

    // -------------------------------------------------------------------------
    // Window / Navigation
    // -------------------------------------------------------------------------

    pub fn window_title(self) -> &'static str {
        match self {
            Language::En => "w2w — P2P Remote Desktop",
            Language::Zh => "w2w — P2P 远程桌面",
            Language::Ja => "w2w — P2P リモートデスクトップ",
        }
    }

    pub fn app_subtitle(self) -> &'static str {
        match self {
            Language::En => "P2P Remote Desktop",
            Language::Zh => "P2P 远程桌面",
            Language::Ja => "P2P リモートデスクトップ",
        }
    }

    pub fn tab_connect(self) -> &'static str {
        match self {
            Language::En => "Connect / Discover",
            Language::Zh => "连接 / 发现",
            Language::Ja => "接続 / 検出",
        }
    }

    pub fn tab_host(self) -> &'static str {
        match self {
            Language::En => "Host / Share Screen",
            Language::Zh => "被控 / 共享屏幕",
            Language::Ja => "ホスト / 画面共有",
        }
    }

    pub fn tab_viewer(self) -> &'static str {
        match self {
            Language::En => "Remote Viewer",
            Language::Zh => "远程观看",
            Language::Ja => "リモート画面",
        }
    }

    pub fn tab_viewer_with_name(self, remote_name: &str) -> String {
        format!("{} ({remote_name})", self.tab_viewer())
    }

    pub fn tab_logs(self) -> &'static str {
        match self {
            Language::En => "Logs",
            Language::Zh => "诊断日志",
            Language::Ja => "ログ",
        }
    }

    // -------------------------------------------------------------------------
    // Active Sharing Banner
    // -------------------------------------------------------------------------

    pub fn banner_sharing_active(self) -> &'static str {
        match self {
            Language::En => "● SCREEN SHARING ACTIVE",
            Language::Zh => "● 正在共享屏幕",
            Language::Ja => "● 画面共有中",
        }
    }

    pub fn remote_controller_fallback(self) -> &'static str {
        match self {
            Language::En => "Remote Controller",
            Language::Zh => "远端主控",
            Language::Ja => "リモート操作側",
        }
    }

    pub fn banner_peer_label(self) -> &'static str {
        match self {
            Language::En => "Peer",
            Language::Zh => "主控方",
            Language::Ja => "接続元",
        }
    }

    pub fn sas_label(self) -> &'static str {
        match self {
            Language::En => "SAS",
            Language::Zh => "安全码",
            Language::Ja => "確認コード",
        }
    }

    pub fn btn_disconnect(self) -> &'static str {
        match self {
            Language::En => "Disconnect",
            Language::Zh => "断开连接",
            Language::Ja => "切断",
        }
    }

    // -------------------------------------------------------------------------
    // Incoming Confirmation Modal
    // -------------------------------------------------------------------------

    pub fn modal_incoming_title(self) -> &'static str {
        match self {
            Language::En => "Incoming Remote Assistance Request",
            Language::Zh => "收到远程协助请求",
            Language::Ja => "リモート接続リクエスト",
        }
    }

    pub fn modal_incoming_desc(self) -> &'static str {
        match self {
            Language::En => "A remote device is requesting screen access and control.",
            Language::Zh => "有一台远端设备正在请求查看并控制您的屏幕。",
            Language::Ja => "リモートデバイスが画面の閲覧と操作を要求しています。",
        }
    }

    pub fn label_device(self) -> &'static str {
        match self {
            Language::En => "Device",
            Language::Zh => "设备",
            Language::Ja => "デバイス",
        }
    }

    pub fn label_platform(self) -> &'static str {
        match self {
            Language::En => "Platform",
            Language::Zh => "平台",
            Language::Ja => "プラットフォーム",
        }
    }

    pub fn label_address(self) -> &'static str {
        match self {
            Language::En => "Address",
            Language::Zh => "地址",
            Language::Ja => "アドレス",
        }
    }

    pub fn label_channel(self) -> &'static str {
        match self {
            Language::En => "Channel",
            Language::Zh => "通道",
            Language::Ja => "チャネル",
        }
    }

    pub fn sas_code_title(self) -> &'static str {
        match self {
            Language::En => "4-Digit SAS Verification Code",
            Language::Zh => "4 位 SAS 安全校验码",
            Language::Ja => "4 桁の確認コード (SAS)",
        }
    }

    pub fn sas_code_hint(self) -> &'static str {
        match self {
            Language::En => {
                "Verify this 4-digit code matches the remote controller before accepting."
            }
            Language::Zh => "允许前请与远端主控核对这 4 位数字是否完全一致。",
            Language::Ja => "承認する前に、操作側とこの 4 桁のコードが一致することを確認してください。",
        }
    }

    pub fn btn_reject(self) -> &'static str {
        match self {
            Language::En => "Reject",
            Language::Zh => "拒绝",
            Language::Ja => "拒否",
        }
    }

    pub fn btn_accept_share(self) -> &'static str {
        match self {
            Language::En => "Accept & Share",
            Language::Zh => "允许并共享",
            Language::Ja => "承認して共有",
        }
    }

    // -------------------------------------------------------------------------
    // Connect / Discover Tab
    // -------------------------------------------------------------------------

    pub fn btn_cancel_disconnect(self) -> &'static str {
        match self {
            Language::En => "Cancel / Disconnect",
            Language::Zh => "取消 / 断开",
            Language::Ja => "キャンセル / 切断",
        }
    }

    pub fn btn_open_viewer(self) -> &'static str {
        match self {
            Language::En => "Open Viewer",
            Language::Zh => "打开远程画面",
            Language::Ja => "ビューアを開く",
        }
    }

    pub fn section_nearby_devices(self) -> &'static str {
        match self {
            Language::En => "Nearby Devices (LAN / Overlay Auto-Discovery)",
            Language::Zh => "附近设备（局域网 / Overlay 自动发现）",
            Language::Ja => "近くのデバイス（LAN / Overlay 自動検出）",
        }
    }

    pub fn transport_selected(self, mode: TransportMode) -> &'static str {
        match (self, mode) {
            (Language::En, TransportMode::Auto) => "Transport: Auto",
            (Language::En, TransportMode::WebRtc) => "Transport: WebRTC (E2EE)",
            (Language::En, TransportMode::DirectStream) => "Transport: Direct Stream (Android)",
            (Language::Zh, TransportMode::Auto) => "传输通道：自动",
            (Language::Zh, TransportMode::WebRtc) => "传输通道：WebRTC (E2EE)",
            (Language::Zh, TransportMode::DirectStream) => "传输通道：直连流 (Android)",
            (Language::Ja, TransportMode::Auto) => "通信方式：自動",
            (Language::Ja, TransportMode::WebRtc) => "通信方式：WebRTC (E2EE)",
            (Language::Ja, TransportMode::DirectStream) => "通信方式：ダイレクト (Android)",
        }
    }

    pub fn transport_option(self, mode: TransportMode) -> &'static str {
        match (self, mode) {
            (Language::En, TransportMode::Auto) => "Auto (WebRTC Desktop / Direct Android)",
            (Language::En, TransportMode::WebRtc) => "WebRTC (DTLS-SRTP)",
            (Language::En, TransportMode::DirectStream) => "Direct Stream (Android P2P)",
            (Language::Zh, TransportMode::Auto) => "自动（桌面端 WebRTC / Android 直连）",
            (Language::Zh, TransportMode::WebRtc) => "WebRTC (DTLS-SRTP 端到端加密)",
            (Language::Zh, TransportMode::DirectStream) => "直连流（Android P2P 协议）",
            (Language::Ja, TransportMode::Auto) => "自動（デスクトップ WebRTC / Android 直接）",
            (Language::Ja, TransportMode::WebRtc) => "WebRTC (DTLS-SRTP 暗号化)",
            (Language::Ja, TransportMode::DirectStream) => "ダイレクトストリーム (Android P2P)",
        }
    }

    pub fn nearby_empty_hint(self) -> &'static str {
        match self {
            Language::En => {
                "Listening on UDP 47820 for nearby w2w devices. Enable Hosting on the target device to connect with one click."
            }
            Language::Zh => {
                "正在监听 UDP 47820 以自动发现附近 w2w 设备。在目标设备开启「被控共享」后即可一键直连。"
            }
            Language::Ja => {
                "UDP 47820 で近くの w2w デバイスを検出中です。相手側で画面共有を有効にするとワンクリックで接続できます。"
            }
        }
    }

    pub fn btn_connect(self) -> &'static str {
        match self {
            Language::En => "Connect",
            Language::Zh => "连接",
            Language::Ja => "接続",
        }
    }

    pub fn btn_host_off(self) -> &'static str {
        match self {
            Language::En => "Host Off",
            Language::Zh => "未开启被控",
            Language::Ja => "共有オフ",
        }
    }

    pub fn section_quick_direct(self) -> &'static str {
        match self {
            Language::En => "Quick Direct Connect",
            Language::Zh => "快捷直连",
            Language::Ja => "クイック直接接続",
        }
    }

    pub fn subcard_lan_ip(self) -> &'static str {
        match self {
            Language::En => "LAN / Overlay IPv4 Direct Connect",
            Language::Zh => "局域网 / Overlay IPv4 直连",
            Language::Ja => "LAN / Overlay IPv4 直接接続",
        }
    }

    pub fn hint_lan_ip(self) -> &'static str {
        match self {
            Language::En => "192.168.1.25:47821 or 192.168.1.25 (default port 47821)",
            Language::Zh => "192.168.1.25:47821 或 192.168.1.25（默认端口 47821）",
            Language::Ja => "192.168.1.25:47821 または 192.168.1.25（既定ポート 47821）",
        }
    }

    pub fn btn_connect_lan(self) -> &'static str {
        match self {
            Language::En => "Connect LAN",
            Language::Zh => "局域网直连",
            Language::Ja => "LAN 接続",
        }
    }

    pub fn subcard_ipv6(self) -> &'static str {
        match self {
            Language::En => "IPv6 Direct Connect",
            Language::Zh => "IPv6 直连",
            Language::Ja => "IPv6 直接接続",
        }
    }

    pub fn hint_ipv6(self) -> &'static str {
        match self {
            Language::En => "[240e:...]:47821 or 240e:... (default port 47821)",
            Language::Zh => "[240e:...]:47821 或 240e:...（默认端口 47821）",
            Language::Ja => "[240e:...]:47821 または 240e:...（既定ポート 47821）",
        }
    }

    pub fn badge_ipv6_ready(self) -> &'static str {
        match self {
            Language::En => "IPv6 Ready",
            Language::Zh => "IPv6 就绪",
            Language::Ja => "IPv6 利用可能",
        }
    }

    pub fn badge_no_global_ipv6(self) -> &'static str {
        match self {
            Language::En => "No Global IPv6",
            Language::Zh => "无公网 IPv6",
            Language::Ja => "グローバル IPv6 なし",
        }
    }

    pub fn btn_connect_ipv6(self) -> &'static str {
        match self {
            Language::En => "Connect IPv6",
            Language::Zh => "IPv6 直连",
            Language::Ja => "IPv6 接続",
        }
    }

    pub fn subcard_qr_connect(self) -> &'static str {
        match self {
            Language::En => "QR Code Direct Connect",
            Language::Zh => "二维码直连",
            Language::Ja => "QR コード直接接続",
        }
    }

    pub fn hint_qr_file(self) -> &'static str {
        match self {
            Language::En => "Path to QR image (.png / .jpg / .webp) or drop image onto window",
            Language::Zh => "输入二维码图片路径（.png / .jpg / .webp）或拖放图片到窗口",
            Language::Ja => "QR 画像パス (.png / .jpg / .webp) を入力、またはウィンドウへドロップ",
        }
    }

    pub fn btn_decode_qr_file(self) -> &'static str {
        match self {
            Language::En => "Decode QR Image",
            Language::Zh => "识别图片二维码",
            Language::Ja => "画像 QR 読取",
        }
    }

    pub fn btn_read_qr_clipboard(self) -> &'static str {
        match self {
            Language::En => "Read QR from Clipboard",
            Language::Zh => "从剪贴板识别二维码",
            Language::Ja => "クリップボードから QR 読取",
        }
    }

    pub fn qr_status_decoded(self, summary: &str) -> String {
        match self {
            Language::En => format!("QR decoded: {summary}"),
            Language::Zh => format!("二维码识别成功：{summary}"),
            Language::Ja => format!("QR コード読取成功：{summary}"),
        }
    }

    pub fn qr_status_error(self, err: &str) -> String {
        match self {
            Language::En => format!("QR scan error: {err}"),
            Language::Zh => format!("二维码识别失败：{err}"),
            Language::Ja => format!("QR コード読取エラー：{err}"),
        }
    }

    pub fn btn_show_offer_qr(self) -> &'static str {
        match self {
            Language::En => "Show Offer QR",
            Language::Zh => "显示 Offer 二维码",
            Language::Ja => "Offer QR を表示",
        }
    }

    pub fn btn_hide_offer_qr(self) -> &'static str {
        match self {
            Language::En => "Hide Offer QR",
            Language::Zh => "隐藏 Offer 二维码",
            Language::Ja => "Offer QR を隠す",
        }
    }

    pub fn section_direct_ip(self) -> &'static str {
        match self {
            Language::En => "Direct IP:Port Connection (LAN / Overlay / IPv6)",
            Language::Zh => "直连 IP:端口（局域网 / Overlay / IPv6）",
            Language::Ja => "IP:ポート直接接続（LAN / Overlay / IPv6）",
        }
    }

    pub fn direct_ip_hint(self) -> &'static str {
        match self {
            Language::En => "e.g. 192.168.1.25:47821 or 100.64.0.10:47821",
            Language::Zh => "例如 192.168.1.25:47821 或 100.64.0.10:47821",
            Language::Ja => "例：192.168.1.25:47821 または 100.64.0.10:47821",
        }
    }

    pub fn section_offline_exchange(self) -> &'static str {
        match self {
            Language::En => "Serverless Offline Code Exchange (WAN / Cross-Network)",
            Language::Zh => "无服务器离线码交换（跨网 / 公网直连）",
            Language::Ja => "サーバーレス オフラインコード交換（WAN / ネットワーク越え）",
        }
    }

    pub fn offline_exchange_desc(self) -> &'static str {
        match self {
            Language::En => {
                "Exchange compact w2w1: Offer/Answer codes out-of-band to establish direct DTLS-SRTP encrypted WebRTC without any relay server."
            }
            Language::Zh => {
                "通过聊天工具交换简短的 w2w1: Offer/Answer 连接码，无需任何中转服务器即可建立 DTLS-SRTP 端到端加密直连。"
            }
            Language::Ja => {
                "短い w2w1: Offer/Answer コードを交換するだけで、中継サーバーなしに DTLS-SRTP 暗号化 P2P 接続を確立できます。"
            }
        }
    }

    pub fn btn_generate_offer(self) -> &'static str {
        match self {
            Language::En => "1. Generate Offer Code",
            Language::Zh => "1. 生成 Offer 连接码",
            Language::Ja => "1. Offer コードを生成",
        }
    }

    pub fn btn_copy_offer(self) -> &'static str {
        match self {
            Language::En => "Copy Offer Code",
            Language::Zh => "复制 Offer 码",
            Language::Ja => "Offer をコピー",
        }
    }

    pub fn label_paste_answer(self) -> &'static str {
        match self {
            Language::En => "2. Paste Host Answer Code (w2w1:...):",
            Language::Zh => "2. 粘贴被控端返回的 Answer 码 (w2w1:...)：",
            Language::Ja => "2. ホストの Answer コードを貼り付け (w2w1:...)：",
        }
    }

    pub fn btn_apply_answer(self) -> &'static str {
        match self {
            Language::En => "Apply Answer & Connect",
            Language::Zh => "应用 Answer 并连接",
            Language::Ja => "Answer を適用して接続",
        }
    }

    pub fn section_network_diag(self) -> &'static str {
        match self {
            Language::En => "Network Profile & Diagnostics",
            Language::Zh => "本机网络概况与连接诊断",
            Language::Ja => "ネットワーク構成と接続診断",
        }
    }

    pub fn btn_probing_nat(self) -> &'static str {
        match self {
            Language::En => "Probing NAT…",
            Language::Zh => "正在探测 NAT…",
            Language::Ja => "NAT を検出中…",
        }
    }

    pub fn btn_probe_nat(self) -> &'static str {
        match self {
            Language::En => "Probe NAT (STUN)",
            Language::Zh => "探测 NAT (STUN)",
            Language::Ja => "NAT 診断 (STUN)",
        }
    }

    pub fn btn_refresh_interfaces(self) -> &'static str {
        match self {
            Language::En => "Refresh Interfaces",
            Language::Zh => "刷新网卡",
            Language::Ja => "ネットワーク更新",
        }
    }

    pub fn label_local_profile(self) -> &'static str {
        match self {
            Language::En => "Local Profile",
            Language::Zh => "本机网络",
            Language::Ja => "ローカル環境",
        }
    }

    // -------------------------------------------------------------------------
    // Host Tab
    // -------------------------------------------------------------------------

    pub fn section_host_title(self) -> &'static str {
        match self {
            Language::En => "Host / Share This Screen",
            Language::Zh => "被控端 / 共享本机屏幕",
            Language::Ja => "ホスト / この画面を共有",
        }
    }

    pub fn btn_start_hosting(self) -> &'static str {
        match self {
            Language::En => "Start Hosting",
            Language::Zh => "开启被控共享",
            Language::Ja => "共有を開始",
        }
    }

    pub fn btn_stop_hosting(self) -> &'static str {
        match self {
            Language::En => "Stop Hosting",
            Language::Zh => "停止共享",
            Language::Ja => "共有を停止",
        }
    }

    pub fn label_video_codec(self) -> &'static str {
        match self {
            Language::En => "Video Codec:",
            Language::Zh => "视频编码：",
            Language::Ja => "映像コーデック：",
        }
    }

    pub fn codec_jpeg_fast(self) -> &'static str {
        match self {
            Language::En => "JPEG Fast Frame",
            Language::Zh => "JPEG 快速帧",
            Language::Ja => "JPEG 高速フレーム",
        }
    }

    pub fn section_local_addresses(self) -> &'static str {
        match self {
            Language::En => "Local Reachable Addresses",
            Language::Zh => "本机可达直连地址",
            Language::Ja => "接続可能なローカルアドレス",
        }
    }

    pub fn section_host_qr_and_addrs(self) -> &'static str {
        match self {
            Language::En => "Direct Connect QR Code & Local Addresses",
            Language::Zh => "直连二维码与本机可达地址",
            Language::Ja => "直接接続 QR コード・ローカルアドレス",
        }
    }

    pub fn host_qr_title(self) -> &'static str {
        match self {
            Language::En => "Host Direct Connect QR Code",
            Language::Zh => "被控端直连二维码",
            Language::Ja => "ホスト直接接続 QR コード",
        }
    }

    pub fn host_qr_idle_hint(self) -> &'static str {
        match self {
            Language::En => {
                "Click \"Start Hosting\" above to open the on-demand listener and generate a scannable QR code."
            }
            Language::Zh => {
                "点击上方「开启被控共享」以按需开启监听，并生成可供主控端扫描的直连二维码。"
            }
            Language::Ja => {
                "上の「共有を開始」をクリックすると、オンデマンド待受とスキャン用 QR コードが生成されます。"
            }
        }
    }

    pub fn host_qr_scan_hint(self) -> &'static str {
        match self {
            Language::En => {
                "Scan with w2w Android or Desktop to connect directly via Overlay, LAN, or IPv6."
            }
            Language::Zh => {
                "使用 w2w Android 或桌面端扫码，即可通过 Overlay、局域网或 IPv6 直连本机。"
            }
            Language::Ja => {
                "w2w Android / デスクトップで読み取ると、Overlay・LAN・IPv6 で直接接続できます。"
            }
        }
    }

    pub fn btn_copy_qr_code(self) -> &'static str {
        match self {
            Language::En => "Copy QR Code (w2w1:)",
            Language::Zh => "复制二维码内容 (w2w1:)",
            Language::Ja => "QR コード文字列をコピー (w2w1:)",
        }
    }

    pub fn addr_group_lan(self) -> &'static str {
        match self {
            Language::En => "LAN IPv4",
            Language::Zh => "局域网 IPv4",
            Language::Ja => "LAN IPv4",
        }
    }

    pub fn addr_group_ipv6(self) -> &'static str {
        match self {
            Language::En => "IPv6",
            Language::Zh => "IPv6",
            Language::Ja => "IPv6",
        }
    }

    pub fn addr_group_overlay(self) -> &'static str {
        match self {
            Language::En => "Overlay",
            Language::Zh => "Overlay 虚拟网",
            Language::Ja => "Overlay",
        }
    }

    pub fn btn_copy(self) -> &'static str {
        match self {
            Language::En => "Copy",
            Language::Zh => "复制",
            Language::Ja => "コピー",
        }
    }

    pub fn no_active_interface(self) -> &'static str {
        match self {
            Language::En => "No active LAN, Overlay, or Global IPv6 interface detected.",
            Language::Zh => "暂未检测到可用的局域网、Overlay 或公网 IPv6 接口。",
            Language::Ja => "有効な LAN / Overlay / グローバル IPv6 インターフェースが見つかりません。",
        }
    }

    pub fn section_host_offline_offer(self) -> &'static str {
        match self {
            Language::En => "Accept Offline Offer Code (Serverless WAN)",
            Language::Zh => "接受离线 Offer 码（无服务器跨网直连）",
            Language::Ja => "オフライン Offer コードを受信（サーバーレス WAN）",
        }
    }

    pub fn label_paste_offer(self) -> &'static str {
        match self {
            Language::En => "Paste Controller Offer Code (w2w1:...):",
            Language::Zh => "粘贴主控端的 Offer 连接码 (w2w1:...)：",
            Language::Ja => "操作側の Offer コードを貼り付け (w2w1:...)：",
        }
    }

    pub fn btn_generate_answer(self) -> &'static str {
        match self {
            Language::En => "Generate Answer Code",
            Language::Zh => "生成 Answer 码",
            Language::Ja => "Answer コードを生成",
        }
    }

    pub fn label_send_answer_back(self) -> &'static str {
        match self {
            Language::En => "Send this Answer Code back to Controller:",
            Language::Zh => "将此 Answer 连接码发回给主控端：",
            Language::Ja => "この Answer コードを操作側へ送信してください：",
        }
    }

    pub fn btn_copy_answer(self) -> &'static str {
        match self {
            Language::En => "Copy Answer Code",
            Language::Zh => "复制 Answer 码",
            Language::Ja => "Answer をコピー",
        }
    }

    // -------------------------------------------------------------------------
    // Viewer Tab
    // -------------------------------------------------------------------------

    pub fn viewer_no_session(self) -> &'static str {
        match self {
            Language::En => "No active remote session",
            Language::Zh => "当前没有活动中的远程会话",
            Language::Ja => "アクティブなリモートセッションはありません",
        }
    }

    pub fn btn_go_to_connect(self) -> &'static str {
        match self {
            Language::En => "Go to Connect / Discover",
            Language::Zh => "前往连接与发现",
            Language::Ja => "接続 / 検出へ移動",
        }
    }

    pub fn nav_back(self) -> &'static str {
        match self {
            Language::En => "◀ Back",
            Language::Zh => "◀ 返回",
            Language::Ja => "◀ 戻る",
        }
    }

    pub fn nav_home(self) -> &'static str {
        match self {
            Language::En => "● Home",
            Language::Zh => "● 主页",
            Language::Ja => "● ホーム",
        }
    }

    pub fn nav_recents(self) -> &'static str {
        match self {
            Language::En => "■ Recents",
            Language::Zh => "■ 多任务",
            Language::Ja => "■ 履歴",
        }
    }

    pub fn nav_notifications(self) -> &'static str {
        match self {
            Language::En => "Notifications",
            Language::Zh => "通知栏",
            Language::Ja => "通知",
        }
    }

    pub fn btn_android_nav(self) -> &'static str {
        match self {
            Language::En => "Android Nav",
            Language::Zh => "Android 导航栏",
            Language::Ja => "Android ナビ",
        }
    }

    pub fn viewer_waiting_keyframe(self) -> &'static str {
        match self {
            Language::En => "Waiting for first video keyframe…",
            Language::Zh => "正在等待首个视频关键帧…",
            Language::Ja => "最初の映像キーフレームを待機中…",
        }
    }

    pub fn viewer_mode_fit(self) -> &'static str {
        match self {
            Language::En => "Fit",
            Language::Zh => "适应",
            Language::Ja => "全体表示",
        }
    }

    pub fn viewer_mode_fill(self) -> &'static str {
        match self {
            Language::En => "Fill",
            Language::Zh => "填充",
            Language::Ja => "画面いっぱい",
        }
    }

    pub fn viewer_rotate_90(self) -> &'static str {
        match self {
            Language::En => "Rotate 90°",
            Language::Zh => "旋转 90°",
            Language::Ja => "90° 回転",
        }
    }

    pub fn viewer_zoom_reset(self) -> &'static str {
        match self {
            Language::En => "Reset",
            Language::Zh => "重置",
            Language::Ja => "リセット",
        }
    }

    pub fn gaming_mode_toggle(self) -> &'static str {
        match self {
            Language::En => "Gaming Mode (1080p 240Hz)",
            Language::Zh => "游戏模式 (1080p 240Hz)",
            Language::Ja => "ゲームモード (1080p 240Hz)",
        }
    }

    pub fn gaming_mode_badge(self, enabled: bool) -> &'static str {
        match (self, enabled) {
            (Language::En, true) => "Gaming",
            (Language::En, false) => "Std",
            (Language::Zh, true) => "游戏",
            (Language::Zh, false) => "标准",
            (Language::Ja, true) => "ゲーム",
            (Language::Ja, false) => "標準",
        }
    }

    pub fn btn_fullscreen_d3d11(self) -> &'static str {
        match self {
            Language::En => "Fullscreen D3D11 240Hz",
            Language::Zh => "全屏 D3D11 240Hz",
            Language::Ja => "フルスクリーン D3D11 240Hz",
        }
    }

    pub fn btn_close_d3d11(self) -> &'static str {
        match self {
            Language::En => "Close D3D11 Fullscreen",
            Language::Zh => "退出 D3D11 全屏",
            Language::Ja => "D3D11 フルスクリーン終了",
        }
    }

    pub fn pointer_lock_hint(self) -> &'static str {
        match self {
            Language::En => "Pointer Lock: Ctrl+Alt+Shift+G · Exit Fullscreen: Ctrl+Alt+Shift+Q",
            Language::Zh => "鼠标锁定：Ctrl+Alt+Shift+G · 退出全屏：Ctrl+Alt+Shift+Q",
            Language::Ja => "ポインターロック: Ctrl+Alt+Shift+G ・ 終了: Ctrl+Alt+Shift+Q",
        }
    }

    // -------------------------------------------------------------------------
    // Logs Tab
    // -------------------------------------------------------------------------

    pub fn section_logs_title(self) -> &'static str {
        match self {
            Language::En => "Diagnostic Logs",
            Language::Zh => "诊断日志",
            Language::Ja => "診断ログ",
        }
    }

    pub fn log_filter_all(self) -> &'static str {
        match self {
            Language::En => "ALL",
            Language::Zh => "全部",
            Language::Ja => "すべて",
        }
    }

    pub fn log_search_hint(self) -> &'static str {
        match self {
            Language::En => "Filter by tag or message…",
            Language::Zh => "按模块标签或关键字搜索…",
            Language::Ja => "タグやメッセージで検索…",
        }
    }

    pub fn log_auto_scroll(self) -> &'static str {
        match self {
            Language::En => "Auto-scroll",
            Language::Zh => "自动滚动",
            Language::Ja => "自動スクロール",
        }
    }

    pub fn btn_copy_logs(self) -> &'static str {
        match self {
            Language::En => "Copy Logs",
            Language::Zh => "复制日志",
            Language::Ja => "ログをコピー",
        }
    }

    pub fn btn_open_log_folder(self) -> &'static str {
        match self {
            Language::En => "Open Log Folder",
            Language::Zh => "打开日志目录",
            Language::Ja => "ログフォルダを開く",
        }
    }

    pub fn btn_clear_logs(self) -> &'static str {
        match self {
            Language::En => "Clear",
            Language::Zh => "清空",
            Language::Ja => "クリア",
        }
    }

    pub fn logs_count_summary(self, shown: usize, total: usize) -> String {
        match self {
            Language::En => format!("Showing {shown} / {total} entries"),
            Language::Zh => format!("显示 {shown} / {total} 条日志"),
            Language::Ja => format!("{shown} / {total} 件を表示中"),
        }
    }

    pub fn logs_file_label(self) -> &'static str {
        match self {
            Language::En => "Log file",
            Language::Zh => "日志文件",
            Language::Ja => "ログファイル",
        }
    }

    pub fn logs_empty_hint(self) -> &'static str {
        match self {
            Language::En => "No log entries match the current filter.",
            Language::Zh => "当前筛选条件下暂无日志记录。",
            Language::Ja => "条件に一致するログはありません。",
        }
    }

    pub fn logs_copied_notice(self) -> &'static str {
        match self {
            Language::En => "Logs copied to clipboard",
            Language::Zh => "日志已复制到剪贴板",
            Language::Ja => "ログをクリップボードにコピーしました",
        }
    }

    // -------------------------------------------------------------------------
    // Diagnostics & Status Helpers
    // -------------------------------------------------------------------------

    pub fn diag_severity(self, sev: DiagnosticSeverity) -> &'static str {
        match (self, sev) {
            (Language::En, DiagnosticSeverity::Info) => "INFO",
            (Language::En, DiagnosticSeverity::Warning) => "WARNING",
            (Language::En, DiagnosticSeverity::Error) => "ERROR",
            (Language::Zh, DiagnosticSeverity::Info) => "提示",
            (Language::Zh, DiagnosticSeverity::Warning) => "注意",
            (Language::Zh, DiagnosticSeverity::Error) => "错误",
            (Language::Ja, DiagnosticSeverity::Info) => "情報",
            (Language::Ja, DiagnosticSeverity::Warning) => "注意",
            (Language::Ja, DiagnosticSeverity::Error) => "エラー",
        }
    }

    pub fn diag_local(self) -> &'static str {
        match self {
            Language::En => "Local",
            Language::Zh => "本机",
            Language::Ja => "ローカル",
        }
    }

    pub fn diag_remote(self) -> &'static str {
        match self {
            Language::En => "Remote",
            Language::Zh => "对端",
            Language::Ja => "相手側",
        }
    }

    pub fn diag_action(self) -> &'static str {
        match self {
            Language::En => "Action",
            Language::Zh => "建议",
            Language::Ja => "対処",
        }
    }

    pub fn localized_host_status(
        self,
        phase: &HostPhase,
        listen_port: u16,
        peer_name: Option<&str>,
        raw: &str,
    ) -> String {
        if self == Language::En {
            return raw.to_string();
        }
        match phase {
            HostPhase::Idle => match self {
                Language::Zh => "未开启被控（默认关闭监听端口，保护设备安全）".into(),
                Language::Ja => "共有停止中（デフォルトではポートを開放しません）".into(),
                Language::En => raw.to_string(),
            },
            HostPhase::Listening { .. } => match self {
                Language::Zh => format!("正在按需监听端口 {listen_port}，等待远端连接请求…"),
                Language::Ja => format!("ポート {listen_port} で待機中。接続リクエストを待っています…"),
                Language::En => raw.to_string(),
            },
            HostPhase::AwaitingConfirm => match self {
                Language::Zh => "收到远端连接请求，请核对 4 位安全码后确认。".into(),
                Language::Ja => "接続リクエストを受信しました。4 桁の確認コードを確認してください。".into(),
                Language::En => raw.to_string(),
            },
            HostPhase::Sharing => {
                let name = peer_name.unwrap_or_else(|| self.remote_controller_fallback());
                match self {
                    Language::Zh => format!("正在与 {name} 共享本机屏幕"),
                    Language::Ja => format!("{name} と画面を共有中"),
                    Language::En => raw.to_string(),
                }
            }
        }
    }

    pub fn localized_controller_status(
        self,
        phase: &ControllerPhase,
        remote_name: &str,
        raw: &str,
    ) -> String {
        if self == Language::En {
            return raw.to_string();
        }
        match phase {
            ControllerPhase::Disconnected => {
                if raw == "Disconnected" || raw.is_empty() {
                    match self {
                        Language::Zh => "未连接".into(),
                        Language::Ja => "未接続".into(),
                        Language::En => raw.to_string(),
                    }
                } else {
                    raw.to_string()
                }
            }
            ControllerPhase::WaitingOfflineAnswer => match self {
                Language::Zh => "已生成 Offer 码，等待粘贴被控端返回的 Answer 码…".into(),
                Language::Ja => "Offer コードを生成しました。ホストの Answer コードを待っています…".into(),
                Language::En => raw.to_string(),
            },
            ControllerPhase::Connecting => match self {
                Language::Zh => format!("正在连接 {}…", if remote_name.is_empty() { "远端设备" } else { remote_name }),
                Language::Ja => format!("{} に接続中…", if remote_name.is_empty() { "リモート" } else { remote_name }),
                Language::En => raw.to_string(),
            },
            ControllerPhase::AwaitingHostApproval => match self {
                Language::Zh => "已连通对端，等待对方核对 4 位安全码并点击允许…".into(),
                Language::Ja => "接続済み。相手側で 4 桁の確認コードを承認するのを待っています…".into(),
                Language::En => raw.to_string(),
            },
            ControllerPhase::Connected => match self {
                Language::Zh => format!("已连接到 {}", if remote_name.is_empty() { "远端设备" } else { remote_name }),
                Language::Ja => format!("{} に接続中", if remote_name.is_empty() { "リモート" } else { remote_name }),
                Language::En => raw.to_string(),
            },
        }
    }

    pub fn macos_host_notice(self) -> &'static str {
        match self {
            Language::En => {
                "macOS requires Screen Recording and Accessibility permissions in System Settings > Privacy & Security."
            }
            Language::Zh => {
                "macOS 被控共享需要在「系统设置 → 隐私与安全性」中授予「录屏」与「辅助功能」权限。"
            }
            Language::Ja => {
                "macOS で画面共有を行うには、「システム設定 → プライバシーとセキュリティ」で画面収録とアクセシビリティの許可が必要です。"
            }
        }
    }
}

/// Register system CJK fonts as fallback in `egui` so Simplified Chinese and Japanese glyphs
/// render crisply without tofu boxes on Windows, macOS, and Linux.
pub fn install_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut added_names: Vec<String> = Vec::new();

    for (slot_name, candidates) in cjk_font_candidates() {
        for path in candidates {
            if let Ok(bytes) = fs::read(&path) {
                if bytes.len() > 16 * 1024 {
                    fonts
                        .font_data
                        .insert(slot_name.clone(), FontData::from_owned(bytes));
                    added_names.push(slot_name);
                    break;
                }
            }
        }
    }

    if !added_names.is_empty() {
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            if let Some(list) = fonts.families.get_mut(&family) {
                for name in &added_names {
                    list.push(name.clone());
                }
            }
        }
        ctx.set_fonts(fonts);
    }
}

/// Decode the embedded 256x256 PNG application icon into `egui::IconData` for the native window.
pub fn load_embedded_window_icon() -> Option<Arc<egui::IconData>> {
    const ICON_PNG: &[u8] = include_bytes!("../../../assets/icons/w2w-icon-256.png");
    let mut decoder = png::Decoder::new(ICON_PNG);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };

    Some(Arc::new(egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    }))
}

fn cjk_font_candidates() -> Vec<(String, Vec<PathBuf>)> {
    let mut groups: Vec<(String, Vec<PathBuf>)> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        if let Some(windir) = std::env::var_os("WINDIR") {
            let fonts_dir = PathBuf::from(windir).join("Fonts");
            groups.push((
                "w2w_cjk_zh".to_string(),
                vec![
                    fonts_dir.join("msyh.ttc"),
                    fonts_dir.join("msyh.ttf"),
                    fonts_dir.join("simhei.ttf"),
                    fonts_dir.join("simsun.ttc"),
                ],
            ));
            groups.push((
                "w2w_cjk_ja".to_string(),
                vec![
                    fonts_dir.join("YuGothM.ttc"),
                    fonts_dir.join("meiryo.ttc"),
                    fonts_dir.join("msgothic.ttc"),
                ],
            ));
        }
    }

    #[cfg(target_os = "macos")]
    {
        groups.push((
            "w2w_cjk_zh".to_string(),
            vec![
                PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
                PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
                PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"),
            ],
        ));
        groups.push((
            "w2w_cjk_ja".to_string(),
            vec![
                PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
                PathBuf::from("/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc"),
            ],
        ));
    }

    #[cfg(target_os = "linux")]
    {
        groups.push((
            "w2w_cjk_unified".to_string(),
            vec![
                PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc"),
                PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
                PathBuf::from("/usr/share/fonts/wqy-zenhei/wqy-zenhei.ttc"),
            ],
        ));
        groups.push((
            "w2w_cjk_ja".to_string(),
            vec![
                PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansJP-Regular.otf"),
                PathBuf::from("/usr/share/fonts/truetype/fonts-japanese-gothic.ttf"),
            ],
        ));
    }

    groups
}

fn language_pref_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("w2w").join("language.txt"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|p| {
            PathBuf::from(p)
                .join("Library")
                .join("Application Support")
                .join("w2w")
                .join("language.txt")
        })
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            return Some(PathBuf::from(xdg).join("w2w").join("language.txt"));
        }
        std::env::var_os("HOME").map(|p| {
            PathBuf::from(p)
                .join(".config")
                .join("w2w")
                .join("language.txt")
        })
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len > 1 {
        let slice = &buf[..(len as usize - 1)];
        return Some(String::from_utf16_lossy(slice));
    }
    None
}

#[cfg(target_os = "macos")]
fn detect_macos_locale() -> Option<String> {
    let out = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLanguages"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim().trim_matches(|c| c == '"' || c == ',' || c == '(' || c == ')');
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_parsing_supports_zh_en_ja() {
        assert_eq!(Language::from_code("zh-CN"), Some(Language::Zh));
        assert_eq!(Language::from_code("zh_Hans_CN.UTF-8"), Some(Language::Zh));
        assert_eq!(Language::from_code("ja-JP"), Some(Language::Ja));
        assert_eq!(Language::from_code("en_US.UTF-8"), Some(Language::En));
        assert_eq!(Language::from_code("fr_FR"), None);
    }

    #[test]
    fn all_languages_provide_non_empty_core_labels() {
        for lang in Language::ALL {
            assert!(!lang.window_title().is_empty());
            assert!(!lang.tab_connect().is_empty());
            assert!(!lang.tab_host().is_empty());
            assert!(!lang.tab_viewer().is_empty());
            assert!(!lang.tab_logs().is_empty());
            assert!(!lang.section_quick_direct().is_empty());
            assert!(!lang.subcard_lan_ip().is_empty());
            assert!(!lang.subcard_ipv6().is_empty());
            assert!(!lang.subcard_qr_connect().is_empty());
            assert!(!lang.section_host_qr_and_addrs().is_empty());
            assert!(!lang.section_logs_title().is_empty());
            assert!(!lang.modal_incoming_title().is_empty());
            assert!(!lang.btn_accept_share().is_empty());
            assert!(!lang.btn_start_hosting().is_empty());
            assert!(!lang.viewer_mode_fit().is_empty());
            assert!(!lang.viewer_mode_fill().is_empty());
            assert!(!lang.viewer_rotate_90().is_empty());
            assert!(!lang.viewer_zoom_reset().is_empty());
            assert!(!lang.gaming_mode_toggle().is_empty());
            assert!(!lang.gaming_mode_badge(true).is_empty());
            assert!(!lang.gaming_mode_badge(false).is_empty());
            assert!(!lang.btn_fullscreen_d3d11().is_empty());
            assert!(!lang.pointer_lock_hint().is_empty());
        }
    }

    #[test]
    fn embedded_window_icon_decodes_to_256x256_rgba() {
        let icon = load_embedded_window_icon().expect("embedded icon should decode");
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}

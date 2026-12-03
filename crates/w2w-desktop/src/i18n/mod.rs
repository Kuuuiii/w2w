//! Multi-language support (English, Simplified Chinese, Japanese) and persisted user
//! preferences (`lang` + `privacy_mask`) for `w2w-desktop`.
//!
//! Zero `unsafe` and zero OS-specific FFI here: locale detection and config directory lookup
//! delegate cleanly to [`crate::platform`].

mod en;
mod ja;
mod zh;

use std::fs;
use std::path::PathBuf;

use w2w_proto::DiagnosticSeverity;

use crate::platform::{config_dir, detect_os_locale, PlatformHostNotice};
use crate::session::{ControllerPhase, HostPhase, TransportMode};

/// Supported UI languages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    En,
    Zh,
    Ja,
}

/// Persisted lightweight user preferences (`config.txt` in OS config directory).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserPreferences {
    pub language: Language,
    pub privacy_mask: bool,
}

/// Compile-time-checked static translation table shared across `en`, `zh`, and `ja`.
#[derive(Debug, Clone, Copy)]
pub struct Strings {
    // Window / Navigation
    pub window_title: &'static str,
    pub app_subtitle: &'static str,
    pub tab_connect: &'static str,
    pub tab_host: &'static str,
    pub tab_viewer: &'static str,
    pub tab_logs: &'static str,

    // Streamer Privacy Mask Mode
    pub privacy_mode_on: &'static str,
    pub privacy_mode_off: &'static str,
    pub privacy_mode_tooltip: &'static str,
    pub btn_show: &'static str,
    pub btn_hide: &'static str,
    pub qr_hidden_title: &'static str,
    pub qr_hidden_hint: &'static str,
    pub btn_reveal_qr: &'static str,
    pub btn_hide_qr: &'static str,
    pub copied_hidden_notice: &'static str,

    // Real-Time Audio
    pub audio_share_toggle: &'static str,
    pub audio_on: &'static str,
    pub audio_muted: &'static str,
    pub audio_badge: &'static str,

    // Transport Encryption & Legacy Interop
    pub allow_legacy_plaintext_toggle: &'static str,
    pub allow_legacy_plaintext_hint: &'static str,
    pub badge_unencrypted: &'static str,

    // Active Sharing Banner
    pub banner_sharing_active: &'static str,
    pub remote_controller_fallback: &'static str,
    pub banner_peer_label: &'static str,
    pub sas_label: &'static str,
    pub btn_disconnect: &'static str,

    // Incoming Confirmation Modal
    pub modal_incoming_title: &'static str,
    pub modal_incoming_desc: &'static str,
    pub label_device: &'static str,
    pub label_platform: &'static str,
    pub label_address: &'static str,
    pub label_channel: &'static str,
    pub sas_code_title: &'static str,
    pub sas_code_hint: &'static str,
    pub btn_reject: &'static str,
    pub btn_accept_share: &'static str,

    // Connect / Discover Tab
    pub btn_cancel_disconnect: &'static str,
    pub btn_open_viewer: &'static str,
    pub section_nearby_devices: &'static str,
    pub nearby_empty_hint: &'static str,
    pub btn_connect: &'static str,
    pub btn_host_off: &'static str,
    pub section_quick_direct: &'static str,
    pub subcard_lan_ip: &'static str,
    pub hint_lan_ip: &'static str,
    pub btn_connect_lan: &'static str,
    pub subcard_ipv6: &'static str,
    pub hint_ipv6: &'static str,
    pub badge_ipv6_ready: &'static str,
    pub badge_no_global_ipv6: &'static str,
    pub btn_connect_ipv6: &'static str,
    pub subcard_connect_code: &'static str,
    pub hint_connect_code: &'static str,
    pub btn_connect_code: &'static str,
    pub subcard_qr_connect: &'static str,
    pub hint_qr_file: &'static str,
    pub btn_decode_qr_file: &'static str,
    pub btn_read_qr_clipboard: &'static str,
    pub btn_show_offer_qr: &'static str,
    pub btn_hide_offer_qr: &'static str,
    pub section_offline_exchange: &'static str,
    pub offline_exchange_desc: &'static str,
    pub btn_generate_offer: &'static str,
    pub btn_copy_offer: &'static str,
    pub label_paste_answer: &'static str,
    pub btn_apply_answer: &'static str,
    pub section_network_diag: &'static str,
    pub btn_probing_nat: &'static str,
    pub btn_probe_nat: &'static str,
    pub btn_refresh_interfaces: &'static str,
    pub label_local_profile: &'static str,

    // Host Tab
    pub section_host_title: &'static str,
    pub btn_start_hosting: &'static str,
    pub btn_stop_hosting: &'static str,
    pub label_video_codec: &'static str,
    pub codec_jpeg_fast: &'static str,
    pub section_local_addresses: &'static str,
    pub section_host_qr_and_addrs: &'static str,
    pub host_qr_title: &'static str,
    pub host_qr_idle_hint: &'static str,
    pub host_qr_scan_hint: &'static str,
    pub btn_copy_qr_code: &'static str,
    pub addr_group_lan: &'static str,
    pub addr_group_ipv6: &'static str,
    pub addr_group_overlay: &'static str,
    pub btn_copy: &'static str,
    pub no_active_interface: &'static str,
    pub section_host_offline_offer: &'static str,
    pub label_paste_offer: &'static str,
    pub btn_generate_answer: &'static str,
    pub label_send_answer_back: &'static str,
    pub btn_copy_answer: &'static str,
    pub notice_wayland_portal: &'static str,
    pub notice_macos_permissions: &'static str,

    // Viewer Tab
    pub viewer_no_session: &'static str,
    pub btn_go_to_connect: &'static str,
    pub nav_back: &'static str,
    pub nav_home: &'static str,
    pub nav_recents: &'static str,
    pub nav_notifications: &'static str,
    pub btn_android_nav: &'static str,
    pub viewer_waiting_keyframe: &'static str,
    pub viewer_mode_fit: &'static str,
    pub viewer_mode_fill: &'static str,
    pub viewer_rotate_90: &'static str,
    pub viewer_zoom_reset: &'static str,
    pub gaming_mode_toggle: &'static str,
    pub btn_fullscreen_d3d11: &'static str,
    pub btn_close_d3d11: &'static str,
    pub pointer_lock_hint: &'static str,
    pub viewer_more: &'static str,
    pub viewer_pan_hint: &'static str,
    pub btn_viewer_fullscreen: &'static str,
    pub btn_viewer_exit_fullscreen: &'static str,
    pub viewer_fullscreen_hint: &'static str,
    pub viewer_hud_pin: &'static str,
    pub viewer_hud_pinned: &'static str,
    pub viewer_hud_handle_hint: &'static str,

    // Logs Tab
    pub section_logs_title: &'static str,
    pub log_filter_all: &'static str,
    pub log_search_hint: &'static str,
    pub log_auto_scroll: &'static str,
    pub btn_copy_logs: &'static str,
    pub btn_open_log_folder: &'static str,
    pub btn_clear_logs: &'static str,
    pub logs_file_label: &'static str,
    pub logs_empty_hint: &'static str,
    pub logs_copied_notice: &'static str,

    // Diagnostics
    pub diag_local: &'static str,
    pub diag_remote: &'static str,
    pub diag_action: &'static str,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::En, Language::Zh, Language::Ja];

    pub const fn code(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::Zh => "zh",
            Language::Ja => "ja",
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Language::En => "English",
            Language::Zh => "简体中文",
            Language::Ja => "日本語",
        }
    }

    pub const fn strings(self) -> &'static Strings {
        match self {
            Language::En => &en::EN,
            Language::Zh => &zh::ZH,
            Language::Ja => &ja::JA,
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

    /// Detect preferred language from `W2W_LANG`, OS locale (`crate::platform`), or POSIX env vars.
    pub fn detect_system() -> Self {
        if let Ok(override_lang) = std::env::var("W2W_LANG") {
            if let Some(lang) = Self::from_code(&override_lang) {
                return lang;
            }
        }
        if let Some(locale) = detect_os_locale() {
            if let Some(lang) = Self::from_code(&locale) {
                return lang;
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
        UserPreferences::load().language
    }

    /// Persist user-selected language preference while preserving `privacy_mask`.
    pub fn save(self) {
        let mut prefs = UserPreferences::load();
        prefs.language = self;
        prefs.save();
    }

    pub fn window_title(self) -> &'static str {
        self.strings().window_title
    }

    pub fn tab_viewer_with_name(self, remote_name: &str) -> String {
        format!("{} ({remote_name})", self.strings().tab_viewer)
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

    pub fn logs_count_summary(self, shown: usize, total: usize) -> String {
        match self {
            Language::En => format!("Showing {shown} / {total} entries"),
            Language::Zh => format!("显示 {shown} / {total} 条日志"),
            Language::Ja => format!("{shown} / {total} 件を表示中"),
        }
    }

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

    pub fn localized_host_notice(self, notice: PlatformHostNotice) -> &'static str {
        let s = self.strings();
        match notice {
            PlatformHostNotice::WaylandPortal => s.notice_wayland_portal,
            PlatformHostNotice::MacosPermissions => s.notice_macos_permissions,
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
                Language::Ja => {
                    format!("ポート {listen_port} で待機中。接続リクエストを待っています…")
                }
                Language::En => raw.to_string(),
            },
            HostPhase::AwaitingConfirm => match self {
                Language::Zh => "收到远端连接请求，请核对 4 位安全码后确认。".into(),
                Language::Ja => {
                    "接続リクエストを受信しました。4 桁の確認コードを確認してください。".into()
                }
                Language::En => raw.to_string(),
            },
            HostPhase::Sharing => {
                let name = peer_name.unwrap_or(self.strings().remote_controller_fallback);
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
                Language::Ja => {
                    "Offer コードを生成しました。ホストの Answer コードを待っています…".into()
                }
                Language::En => raw.to_string(),
            },
            ControllerPhase::Connecting => match self {
                Language::Zh => format!(
                    "正在连接 {}…",
                    if remote_name.is_empty() {
                        "远端设备"
                    } else {
                        remote_name
                    }
                ),
                Language::Ja => format!(
                    "{} に接続中…",
                    if remote_name.is_empty() {
                        "リモート"
                    } else {
                        remote_name
                    }
                ),
                Language::En => raw.to_string(),
            },
            ControllerPhase::AwaitingHostApproval => match self {
                Language::Zh => "已连通对端，等待对方核对 4 位安全码并点击允许…".into(),
                Language::Ja => {
                    "接続済み。相手側で 4 桁の確認コードを承認するのを待っています…".into()
                }
                Language::En => raw.to_string(),
            },
            ControllerPhase::Connected => match self {
                Language::Zh => format!(
                    "已连接到 {}",
                    if remote_name.is_empty() {
                        "远端设备"
                    } else {
                        remote_name
                    }
                ),
                Language::Ja => format!(
                    "{} に接続中",
                    if remote_name.is_empty() {
                        "リモート"
                    } else {
                        remote_name
                    }
                ),
                Language::En => raw.to_string(),
            },
        }
    }
}

impl UserPreferences {
    /// Load persisted `lang` and `privacy_mask` from `config.txt` (falling back to legacy
    /// `language.txt` and OS locale detection).
    pub fn load() -> Self {
        let mut language = None;
        let mut privacy_mask = false;

        if let Some(cfg_path) = prefs_file_path() {
            if let Ok(content) = fs::read_to_string(&cfg_path) {
                let (parsed_lang, parsed_mask) = parse_prefs_text(&content);
                language = parsed_lang;
                if let Some(mask) = parsed_mask {
                    privacy_mask = mask;
                }
            }
        }

        if language.is_none() {
            if let Some(legacy_path) = legacy_language_pref_path() {
                if let Ok(content) = fs::read_to_string(legacy_path) {
                    language = Language::from_code(&content);
                }
            }
        }

        Self {
            language: language.unwrap_or_else(Language::detect_system),
            privacy_mask,
        }
    }

    /// Persist `lang=...` and `privacy_mask=...` to the OS per-user config directory.
    pub fn save(self) {
        if let Some(path) = prefs_file_path() {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let body = format_prefs_text(self);
            let _ = fs::write(path, body);
        }
    }
}

fn prefs_file_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("config.txt"))
}

fn legacy_language_pref_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("language.txt"))
}

fn parse_prefs_text(content: &str) -> (Option<Language>, Option<bool>) {
    let mut lang = None;
    let mut privacy_mask = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "lang" | "language" => {
                    lang = Language::from_code(val);
                }
                "privacy_mask" => {
                    privacy_mask = match val.to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" | "on" => Some(true),
                        "false" | "0" | "no" | "off" => Some(false),
                        _ => None,
                    };
                }
                _ => {}
            }
        } else if lang.is_none() {
            lang = Language::from_code(trimmed);
        }
    }
    (lang, privacy_mask)
}

fn format_prefs_text(prefs: UserPreferences) -> String {
    format!(
        "lang={}\nprivacy_mask={}\n",
        prefs.language.code(),
        prefs.privacy_mask
    )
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
    fn user_preferences_format_and_parse_roundtrip() {
        let prefs = UserPreferences {
            language: Language::Ja,
            privacy_mask: true,
        };
        let serialized = format_prefs_text(prefs);
        assert_eq!(serialized, "lang=ja\nprivacy_mask=true\n");
        let (lang, mask) = parse_prefs_text(&serialized);
        assert_eq!(lang, Some(Language::Ja));
        assert_eq!(mask, Some(true));

        let (legacy_lang, legacy_mask) = parse_prefs_text("zh\n");
        assert_eq!(legacy_lang, Some(Language::Zh));
        assert_eq!(legacy_mask, None);
    }

    #[test]
    fn all_languages_provide_non_empty_core_labels_and_privacy_audio_strings() {
        for lang in Language::ALL {
            let s = lang.strings();
            assert!(!s.window_title.is_empty());
            assert!(!s.tab_connect.is_empty());
            assert!(!s.tab_host.is_empty());
            assert!(!s.tab_viewer.is_empty());
            assert!(!s.tab_logs.is_empty());
            assert!(!s.privacy_mode_on.is_empty());
            assert!(!s.privacy_mode_off.is_empty());
            assert!(!s.qr_hidden_title.is_empty());
            assert!(!s.btn_reveal_qr.is_empty());
            assert!(!s.audio_share_toggle.is_empty());
            assert!(!s.audio_on.is_empty());
            assert!(!s.audio_muted.is_empty());
            assert!(!s.section_quick_direct.is_empty());
            assert!(!s.subcard_lan_ip.is_empty());
            assert!(!s.subcard_ipv6.is_empty());
            assert!(!s.subcard_qr_connect.is_empty());
            assert!(!s.section_host_qr_and_addrs.is_empty());
            assert!(!s.section_logs_title.is_empty());
            assert!(!s.modal_incoming_title.is_empty());
            assert!(!s.btn_accept_share.is_empty());
            assert!(!s.btn_start_hosting.is_empty());
            assert!(!s.viewer_mode_fit.is_empty());
            assert!(!s.viewer_mode_fill.is_empty());
            assert!(!s.viewer_rotate_90.is_empty());
            assert!(!s.viewer_zoom_reset.is_empty());
            assert!(!s.gaming_mode_toggle.is_empty());
            assert!(!lang.gaming_mode_badge(true).is_empty());
            assert!(!lang.gaming_mode_badge(false).is_empty());
            assert!(!s.btn_fullscreen_d3d11.is_empty());
            assert!(!s.pointer_lock_hint.is_empty());
            assert!(!s.btn_viewer_fullscreen.is_empty());
            assert!(!s.btn_viewer_exit_fullscreen.is_empty());
            assert!(!s.viewer_fullscreen_hint.is_empty());
            assert!(!s.viewer_hud_pin.is_empty());
            assert!(!s.viewer_hud_pinned.is_empty());
            assert!(!s.viewer_hud_handle_hint.is_empty());
            assert!(!lang
                .localized_host_notice(PlatformHostNotice::WaylandPortal)
                .is_empty());
            assert!(!lang
                .localized_host_notice(PlatformHostNotice::MacosPermissions)
                .is_empty());
        }
    }
}

//! Top-level `W2wDesktopApp` state, `eframe::App::update` orchestrator, persisted Privacy Mode
//! preference wiring, QR file drop handling, and adaptive repaint cadence.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin, TextureHandle, Vec2};

use super::theme::{apply_dark_theme, install_cjk_fonts};
use super::viewport::ViewportScaleMode;
use crate::i18n::{Language, UserPreferences};
use crate::logger::{log_error, log_info, LogLevel};
use crate::qr::{decode_qr_from_clipboard, decode_qr_from_image_file};
use crate::session::{ControllerPhase, DesktopEngine, HostPhase, TransportMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActiveTab {
    Connect,
    Host,
    Viewer,
    Logs,
}

/// Top-level `eframe::App` state.
pub struct W2wDesktopApp {
    pub(crate) engine: DesktopEngine,
    pub(crate) lang: Language,
    pub(crate) privacy_mask: bool,
    pub(crate) active_tab: ActiveTab,
    pub(crate) lan_ip_input: String,
    pub(crate) ipv6_input: String,
    pub(crate) connect_code_input: String,
    pub(crate) reveal_lan_input: bool,
    pub(crate) reveal_ipv6_input: bool,
    pub(crate) reveal_connect_code_input: bool,
    pub(crate) qr_file_path_input: String,
    pub(crate) qr_scan_status: Option<(bool, String)>,
    pub(crate) transport_mode: TransportMode,
    pub(crate) controller_answer_input: String,
    pub(crate) host_offer_input: String,
    pub(crate) prefer_h264: bool,
    pub(crate) audio_enabled: bool,
    pub(crate) show_offer_qr: bool,
    pub(crate) reveal_host_qr: bool,
    pub(crate) reveal_offer_code: bool,
    pub(crate) reveal_answer_code: bool,
    pub(crate) offer_qr_cache: Option<(String, TextureHandle)>,
    pub(crate) host_qr_cache: Option<(String, TextureHandle)>,
    pub(crate) show_android_nav_override: bool,
    pub(crate) remote_texture: Option<TextureHandle>,
    pub(crate) last_uploaded_seq: u64,
    pub(crate) last_frame_rotation_deg: u16,
    pub(crate) viewport_scale_mode: ViewportScaleMode,
    pub(crate) viewport_user_rotation_deg: u16,
    pub(crate) viewport_zoom: f32,
    pub(crate) viewport_pan: Vec2,
    pub(crate) viewer_fullscreen: bool,
    pub(crate) viewer_hud_pinned: bool,
    pub(crate) viewer_hud_open: bool,
    pub(crate) viewer_handle_x_ratio: f32,
    pub(crate) viewer_handle_hover_since: Option<Instant>,
    pub(crate) viewer_hud_leave_since: Option<Instant>,
    pub(crate) active_drag_buttons: u8,
    pub(crate) last_pointer_norm: Option<(f32, f32)>,
    pub(crate) was_connected: bool,
    pub(crate) was_hosting: bool,
    pub(crate) log_level_filter: Option<LogLevel>,
    pub(crate) log_search_query: String,
    pub(crate) log_auto_scroll: bool,
    pub(crate) log_notice: Option<String>,
    pub(crate) copied_notice: Option<String>,
}

impl W2wDesktopApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        device_name: Option<String>,
        preferred_port: u16,
    ) -> Self {
        apply_dark_theme(&cc.egui_ctx);
        install_cjk_fonts(&cc.egui_ctx);
        let prefs = UserPreferences::load();
        cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Title(
            prefs.language.window_title().to_string(),
        ));
        let engine = DesktopEngine::new(device_name, preferred_port);
        let repaint_ctx = cc.egui_ctx.clone();
        engine.set_repaint_notifier(Arc::new(move || repaint_ctx.request_repaint()));
        let prefer_h264 = engine.prefer_h264();
        let audio_enabled = engine.audio_enabled();
        Self {
            engine,
            lang: prefs.language,
            privacy_mask: prefs.privacy_mask,
            active_tab: ActiveTab::Connect,
            lan_ip_input: String::new(),
            ipv6_input: String::new(),
            connect_code_input: String::new(),
            reveal_lan_input: false,
            reveal_ipv6_input: false,
            reveal_connect_code_input: false,
            qr_file_path_input: String::new(),
            qr_scan_status: None,
            transport_mode: TransportMode::Auto,
            controller_answer_input: String::new(),
            host_offer_input: String::new(),
            prefer_h264,
            audio_enabled,
            show_offer_qr: false,
            reveal_host_qr: false,
            reveal_offer_code: false,
            reveal_answer_code: false,
            offer_qr_cache: None,
            host_qr_cache: None,
            show_android_nav_override: false,
            remote_texture: None,
            last_uploaded_seq: 0,
            last_frame_rotation_deg: 0,
            viewport_scale_mode: ViewportScaleMode::Fit,
            viewport_user_rotation_deg: 0,
            viewport_zoom: 1.0,
            viewport_pan: Vec2::ZERO,
            viewer_fullscreen: false,
            viewer_hud_pinned: false,
            viewer_hud_open: false,
            viewer_handle_x_ratio: 0.5,
            viewer_handle_hover_since: None,
            viewer_hud_leave_since: None,
            active_drag_buttons: 0,
            last_pointer_norm: None,
            was_connected: false,
            was_hosting: false,
            log_level_filter: None,
            log_search_query: String::new(),
            log_auto_scroll: true,
            log_notice: None,
            copied_notice: None,
        }
    }

    pub(crate) fn set_viewer_fullscreen(&mut self, ctx: &egui::Context, fullscreen: bool) {
        if self.viewer_fullscreen == fullscreen {
            return;
        }
        self.viewer_fullscreen = fullscreen;
        self.viewer_handle_hover_since = None;
        self.viewer_hud_leave_since = None;
        self.viewer_hud_open = fullscreen && self.viewer_hud_pinned;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fullscreen));
    }

    pub(crate) fn save_preferences(&self) {
        UserPreferences {
            language: self.lang,
            privacy_mask: self.privacy_mask,
        }
        .save();
    }

    pub(crate) fn toggle_privacy_mask(&mut self) {
        self.privacy_mask = !self.privacy_mask;
        // Re-arm all temporary reveal overrides whenever Privacy Mode is switched ON!
        if self.privacy_mask {
            self.reveal_host_qr = false;
            self.reveal_offer_code = false;
            self.reveal_answer_code = false;
            self.reveal_lan_input = false;
            self.reveal_ipv6_input = false;
            self.reveal_connect_code_input = false;
        }
        self.save_preferences();
    }

    pub(crate) fn handle_qr_payload(&mut self, payload: &str) {
        let lang = self.lang;
        match self.engine.connect_qr_payload(payload, self.transport_mode) {
            Ok(summary) => {
                let display = if self.privacy_mask {
                    super::theme::mask_network_summary(&summary)
                } else {
                    summary
                };
                self.qr_scan_status = Some((true, lang.qr_status_decoded(&display)));
            }
            Err(err) => {
                self.qr_scan_status = Some((false, lang.qr_status_error(&err)));
            }
        }
    }

    pub(crate) fn decode_qr_file_and_connect(&mut self, path_str: &str) {
        let lang = self.lang;
        let trimmed = path_str
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
        if trimmed.is_empty() {
            self.qr_scan_status = Some((false, lang.qr_status_error("Empty image path")));
            return;
        }
        let path = PathBuf::from(trimmed);
        log_info(
            "qr",
            format!("Decoding QR code from image file '{}'", path.display()),
        );
        match decode_qr_from_image_file(&path) {
            Ok(payload) => self.handle_qr_payload(&payload),
            Err(err) => {
                log_error("qr", format!("QR image decode failed: {err}"));
                self.qr_scan_status = Some((false, lang.qr_status_error(&err)));
            }
        }
    }

    pub(crate) fn decode_qr_clipboard_and_connect(&mut self) {
        let lang = self.lang;
        log_info("qr", "Reading QR code image from OS clipboard");
        match decode_qr_from_clipboard() {
            Ok(payload) => self.handle_qr_payload(&payload),
            Err(err) => {
                log_error("qr", format!("Clipboard QR decode failed: {err}"));
                self.qr_scan_status = Some((false, lang.qr_status_error(&err)));
            }
        }
    }
}

impl eframe::App for W2wDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let host = self.engine.host_snapshot();
        let ctrl = self.engine.controller_snapshot();
        let net = self.engine.network_snapshot();
        self.audio_enabled = self.engine.audio_enabled();

        // Auto-switch to Viewer tab when controller transitions to Connected.
        let is_connected = ctrl.phase == ControllerPhase::Connected;
        if is_connected && !self.was_connected {
            self.active_tab = ActiveTab::Viewer;
            self.active_drag_buttons = 0;
            self.viewport_zoom = 1.0;
            self.viewport_pan = Vec2::ZERO;
        }
        if !is_connected && self.was_connected {
            self.active_drag_buttons = 0;
        }
        self.was_connected = is_connected;

        // Auto-exit viewer fullscreen when disconnected or switched away from Viewer tab.
        if self.viewer_fullscreen && (!is_connected || self.active_tab != ActiveTab::Viewer) {
            self.set_viewer_fullscreen(ctx, false);
        }

        // Auto-hide temporary Host QR reveal when hosting stops.
        let is_hosting = host.phase != HostPhase::Idle;
        if !is_hosting && self.was_hosting {
            self.reveal_host_qr = false;
        }
        self.was_hosting = is_hosting;

        // Handle dropped QR image files onto the window.
        let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if let Some(first_path) = dropped_paths.first() {
            let path_str = first_path.display().to_string();
            self.qr_file_path_input = path_str.clone();
            self.active_tab = ActiveTab::Connect;
            self.decode_qr_file_and_connect(&path_str);
        }

        // Decoded video frames and session transitions immediately wake `request_repaint()`
        // from background threads. Suspend egui repainting to 0Hz/1s safety tick when the
        // dedicated Windows D3D11 Flip-Model 240Hz fullscreen viewer is active.
        if !ctrl.d3d11_viewer_active {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // 1. NON-HIDEABLE PERSISTENT RED STATUS BAR WHILE HOSTING/SHARING SCREEN
        self.render_active_sharing_banner(ctx, &host);

        // 2. TOP NAVIGATION BAR (hidden in immersive viewer fullscreen; red sharing banner above stays visible)
        let in_viewer_fullscreen =
            self.viewer_fullscreen && self.active_tab == ActiveTab::Viewer && is_connected;
        if !in_viewer_fullscreen {
            self.render_top_nav_bar(ctx, &net, &ctrl, is_connected);
        }

        // 3. MAIN WORKSPACE CONTENT
        let viewer_canvas_mode = self.active_tab == ActiveTab::Viewer && is_connected;
        let central_frame = if viewer_canvas_mode {
            egui::Frame::none()
                .fill(Color32::BLACK)
                .inner_margin(Margin::same(0.0))
        } else {
            egui::Frame::none()
                .fill(Color32::from_rgb(15, 18, 25))
                .inner_margin(Margin::same(14.0))
        };
        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Connect => self.render_connect_tab(ctx, ui, &net, &ctrl),
                ActiveTab::Host => self.render_host_tab(ctx, ui, &net, &host),
                ActiveTab::Viewer => self.render_viewer_tab(ctx, ui, &ctrl),
                ActiveTab::Logs => self.render_logs_tab(ctx, ui),
            });

        // 4. MANDATORY HOST LOCAL CONFIRMATION MODAL (4-DIGIT SAS VERIFICATION)
        self.render_incoming_approval_modal(ctx, &host);
    }
}

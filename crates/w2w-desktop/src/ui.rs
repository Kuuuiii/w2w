//! Cross-platform `eframe` / `egui` desktop GUI for Windows, Linux, and macOS.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, FontId, Key, Margin, PointerButton, Pos2, Rect, RichText, Rounding,
    Sense, Stroke, TextureHandle, TextureOptions, Vec2,
};
use eframe::epaint::{Mesh, Vertex};
use w2w_core::AddressKind;
use w2w_proto::{
    AndroidNavButton, ControlMessage, DiagnosticSeverity, DiagnosticTriplet, Platform,
    PointerAction,
};

use crate::codec::is_h264_compiled;
use crate::i18n::{install_cjk_fonts, load_embedded_window_icon, Language};
use crate::logger::{
    clear_logs, export_logs_text, log_error, log_file_path, log_info, open_log_directory,
    snapshot_logs, LogEntry, LogLevel,
};
#[cfg(not(target_os = "macos"))]
use crate::platform::platform_host_notice;
use crate::platform::{MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
use crate::qr::{decode_qr_from_clipboard, decode_qr_from_image_file, generate_qr_rgba};
use crate::session::{
    ControllerPhase, DesktopEngine, HostPhase, TransportMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Connect,
    Host,
    Viewer,
    Logs,
}

/// Remote viewer scaling behavior inside the viewer canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportScaleMode {
    /// Preserve exact aspect ratio centered on black letterbox/pillarbox bars.
    Fit,
    /// Fill the entire canvas while preserving aspect ratio (center-cropped).
    Fill,
}

/// Shared geometry and coordinate transform for the remote viewer surface:
/// handles Fit/Fill, clockwise 0°/90°/180°/270° display rotation via GPU UV quad,
/// 1.0x–4.0x zoom, pan clamping, and pixel-exact inverse pointer mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportTransform {
    pub canvas_rect: Rect,
    pub video_size: Vec2,
    pub rotation_deg: u16,
    pub scale_mode: ViewportScaleMode,
    pub zoom: f32,
    pub pan: Vec2,
}

impl ViewportTransform {
    pub fn normalized_rotation(&self) -> u16 {
        (((self.rotation_deg % 360) + 45) / 90 % 4) * 90
    }

    pub fn oriented_size(&self) -> Vec2 {
        let rot = self.normalized_rotation();
        if rot == 90 || rot == 270 {
            Vec2::new(self.video_size.y, self.video_size.x)
        } else {
            self.video_size
        }
    }

    pub fn rendered_size(&self) -> Vec2 {
        let oriented = self.oriented_size();
        if oriented.x <= 0.0
            || oriented.y <= 0.0
            || self.canvas_rect.width() <= 0.0
            || self.canvas_rect.height() <= 0.0
        {
            return self.canvas_rect.size();
        }
        let sx = self.canvas_rect.width() / oriented.x;
        let sy = self.canvas_rect.height() / oriented.y;
        let base_scale = match self.scale_mode {
            ViewportScaleMode::Fit => sx.min(sy),
            ViewportScaleMode::Fill => sx.max(sy),
        };
        oriented * base_scale * self.zoom.clamp(1.0, 4.0)
    }

    pub fn clamped_pan(&self) -> Vec2 {
        let rsize = self.rendered_size();
        let max_x = ((rsize.x - self.canvas_rect.width()) * 0.5).max(0.0);
        let max_y = ((rsize.y - self.canvas_rect.height()) * 0.5).max(0.0);
        Vec2::new(
            self.pan.x.clamp(-max_x, max_x),
            self.pan.y.clamp(-max_y, max_y),
        )
    }

    pub fn rendered_rect(&self) -> Rect {
        let rsize = self.rendered_size();
        let center = self.canvas_rect.center() + self.clamped_pan();
        Rect::from_center_size(center, rsize)
    }

    /// Portion of the rendered video quad currently visible inside `canvas_rect`.
    pub fn visible_video_rect(&self) -> Rect {
        self.rendered_rect().intersect(self.canvas_rect)
    }

    /// Build a zero-copy GPU textured quad (`egui::Mesh`) rotated by `rotation_deg` clockwise.
    pub fn build_mesh(&self, texture_id: egui::TextureId) -> Mesh {
        let rect = self.rendered_rect();
        let (uv_tl, uv_tr, uv_br, uv_bl) = match self.normalized_rotation() {
            90 => (
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
            ),
            180 => (
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
            ),
            270 => (
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
                Pos2::new(0.0, 0.0),
            ),
            _ => (
                Pos2::new(0.0, 0.0),
                Pos2::new(1.0, 0.0),
                Pos2::new(1.0, 1.0),
                Pos2::new(0.0, 1.0),
            ),
        };

        let mut mesh = Mesh::with_texture(texture_id);
        mesh.vertices = vec![
            Vertex {
                pos: rect.left_top(),
                uv: uv_tl,
                color: Color32::WHITE,
            },
            Vertex {
                pos: rect.right_top(),
                uv: uv_tr,
                color: Color32::WHITE,
            },
            Vertex {
                pos: rect.right_bottom(),
                uv: uv_br,
                color: Color32::WHITE,
            },
            Vertex {
                pos: rect.left_bottom(),
                uv: uv_bl,
                color: Color32::WHITE,
            },
        ];
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        mesh
    }

    /// Pixel-exact inverse mapping from screen coordinates `pos` to normalized remote video
    /// coordinates `(u, v)` in `[0.0, 1.0]`.
    ///
    /// - When `clamp_outside` is `false` (hover / button press), points outside the visible video
    ///   rectangle (e.g. black letterbox/pillarbox bars) return `None`.
    /// - When `clamp_outside` is `true` (active drag move / button release), points over black
    ///   bars or outside the canvas clamp cleanly into `[0.0, 1.0]` so drags & `Up` events never drop.
    pub fn screen_to_video_norm(&self, pos: Pos2, clamp_outside: bool) -> Option<(f32, f32)> {
        let rendered = self.rendered_rect();
        if rendered.width() <= 1.0 || rendered.height() <= 1.0 {
            return None;
        }
        let visible = self.visible_video_rect();
        if !clamp_outside && !visible.contains(pos) {
            return None;
        }

        let rx = ((pos.x - rendered.min.x) / rendered.width()).clamp(0.0, 1.0);
        let ry = ((pos.y - rendered.min.y) / rendered.height()).clamp(0.0, 1.0);

        let (u, v) = match self.normalized_rotation() {
            90 => (ry, 1.0 - rx),
            180 => (1.0 - rx, 1.0 - ry),
            270 => (1.0 - ry, rx),
            _ => (rx, ry),
        };
        Some((u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)))
    }
}

/// Top-level `eframe::App` state.
pub struct W2wDesktopApp {
    engine: DesktopEngine,
    lang: Language,
    active_tab: ActiveTab,
    lan_ip_input: String,
    ipv6_input: String,
    qr_file_path_input: String,
    qr_scan_status: Option<(bool, String)>,
    transport_mode: TransportMode,
    controller_answer_input: String,
    host_offer_input: String,
    prefer_h264: bool,
    show_offer_qr: bool,
    offer_qr_cache: Option<(String, TextureHandle)>,
    host_qr_cache: Option<(String, TextureHandle)>,
    show_android_nav_override: bool,
    remote_texture: Option<TextureHandle>,
    last_uploaded_seq: u64,
    last_frame_rotation_deg: u16,
    viewport_scale_mode: ViewportScaleMode,
    viewport_user_rotation_deg: u16,
    viewport_zoom: f32,
    viewport_pan: Vec2,
    active_drag_buttons: u8,
    last_pointer_norm: Option<(f32, f32)>,
    was_connected: bool,
    log_level_filter: Option<LogLevel>,
    log_search_query: String,
    log_auto_scroll: bool,
    log_notice: Option<String>,
}

impl W2wDesktopApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        device_name: Option<String>,
        preferred_port: u16,
    ) -> Self {
        apply_dark_theme(&cc.egui_ctx);
        install_cjk_fonts(&cc.egui_ctx);
        let lang = Language::load_or_detect();
        cc.egui_ctx
            .send_viewport_cmd(egui::ViewportCommand::Title(lang.window_title().to_string()));
        let engine = DesktopEngine::new(device_name, preferred_port);
        engine.set_egui_context(cc.egui_ctx.clone());
        let prefer_h264 = engine.prefer_h264();
        Self {
            engine,
            lang,
            active_tab: ActiveTab::Connect,
            lan_ip_input: String::new(),
            ipv6_input: String::new(),
            qr_file_path_input: String::new(),
            qr_scan_status: None,
            transport_mode: TransportMode::Auto,
            controller_answer_input: String::new(),
            host_offer_input: String::new(),
            prefer_h264,
            show_offer_qr: false,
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
            active_drag_buttons: 0,
            last_pointer_norm: None,
            was_connected: false,
            log_level_filter: None,
            log_search_query: String::new(),
            log_auto_scroll: true,
            log_notice: None,
        }
    }

    fn handle_qr_payload(&mut self, payload: &str) {
        let lang = self.lang;
        match self.engine.connect_qr_payload(payload, self.transport_mode) {
            Ok(summary) => {
                self.qr_scan_status = Some((true, lang.qr_status_decoded(&summary)));
            }
            Err(err) => {
                self.qr_scan_status = Some((false, lang.qr_status_error(&err)));
            }
        }
    }

    fn decode_qr_file_and_connect(&mut self, path_str: &str) {
        let lang = self.lang;
        let trimmed = path_str.trim().trim_matches(|c| c == '"' || c == '\'').trim();
        if trimmed.is_empty() {
            self.qr_scan_status = Some((false, lang.qr_status_error("Empty image path")));
            return;
        }
        let path = PathBuf::from(trimmed);
        log_info("qr", format!("Decoding QR code from image file '{}'", path.display()));
        match decode_qr_from_image_file(&path) {
            Ok(payload) => self.handle_qr_payload(&payload),
            Err(err) => {
                log_error("qr", format!("QR image decode failed: {err}"));
                self.qr_scan_status = Some((false, lang.qr_status_error(&err)));
            }
        }
    }

    fn decode_qr_clipboard_and_connect(&mut self) {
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
        let lang = self.lang;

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

        // Decoded video frames and session transitions immediately invoke `ctx.request_repaint()`
        // from background threads (zero 16ms polling lag). When the dedicated Windows D3D11 240Hz
        // fullscreen viewer is active, suspend egui repainting to preserve 100% GPU/CPU headroom.
        if !ctrl.d3d11_viewer_active {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else {
            ctx.request_repaint_after(Duration::from_secs(1));
        }

        // 1. NON-HIDEABLE PERSISTENT RED STATUS BAR WHILE HOSTING/SHARING SCREEN
        if host.phase == HostPhase::Sharing {
            egui::TopBottomPanel::top("w2w_active_sharing_banner")
                .frame(
                    egui::Frame::none()
                        .fill(Color32::from_rgb(185, 28, 28))
                        .inner_margin(Margin::symmetric(14.0, 8.0)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(lang.banner_sharing_active())
                                .strong()
                                .color(Color32::WHITE)
                                .size(14.0),
                        );
                        ui.separator();
                        let peer_name = host
                            .active_peer_name
                            .as_deref()
                            .unwrap_or_else(|| lang.remote_controller_fallback());
                        let sas = host.active_sas_code.as_deref().unwrap_or("----");
                        let mode_tag = lang.gaming_mode_badge(host.gaming_mode);
                        let link_tag = if host.udp_active { "UDP" } else { "TCP" };
                        let mbps = host.bitrate_kbps / 1000.0;
                        let loss_pct = host.loss_permille as f32 / 10.0;
                        ui.label(
                            RichText::new(format!(
                                "{}: {peer_name}  |  {}: {sas}  |  {mode_tag} · {link_tag} · {}  |  {}x{} @ {:.1} fps  |  {:.1} Mbps  |  Loss {:.1}% ({})",
                                lang.banner_peer_label(),
                                lang.sas_label(),
                                host.codec_label,
                                host.resolution.0,
                                host.resolution.1,
                                host.fps,
                                mbps,
                                loss_pct,
                                host.capture_backend
                            ))
                            .color(Color32::from_rgb(254, 226, 226)),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let disconnect_btn = egui::Button::new(
                                RichText::new(lang.btn_disconnect())
                                    .strong()
                                    .color(Color32::from_rgb(153, 27, 27)),
                            )
                            .fill(Color32::WHITE)
                            .rounding(Rounding::same(4.0));
                            if ui.add(disconnect_btn).clicked() {
                                self.engine.stop_hosting();
                            }
                        });
                    });
                });
        }

        // 2. TOP NAVIGATION BAR
        egui::TopBottomPanel::top("w2w_nav_bar")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(20, 24, 32))
                    .inner_margin(Margin::symmetric(14.0, 10.0))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 45, 58))),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("w2w")
                            .strong()
                            .size(18.0)
                            .color(Color32::from_rgb(96, 165, 250)),
                    );
                    ui.label(
                        RichText::new(lang.app_subtitle())
                            .size(13.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add_space(16.0);

                    tab_button(ui, &mut self.active_tab, ActiveTab::Connect, lang.tab_connect());
                    tab_button(ui, &mut self.active_tab, ActiveTab::Host, lang.tab_host());
                    let viewer_label = if is_connected {
                        lang.tab_viewer_with_name(&ctrl.remote_name)
                    } else {
                        lang.tab_viewer().into()
                    };
                    tab_button(ui, &mut self.active_tab, ActiveTab::Viewer, &viewer_label);
                    tab_button(ui, &mut self.active_tab, ActiveTab::Logs, lang.tab_logs());

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let prev_lang = self.lang;
                        egui::ComboBox::from_id_salt("w2w_lang_combo")
                            .width(94.0)
                            .selected_text(self.lang.native_name())
                            .show_ui(ui, |ui| {
                                for candidate in Language::ALL {
                                    ui.selectable_value(
                                        &mut self.lang,
                                        candidate,
                                        candidate.native_name(),
                                    );
                                }
                            });
                        if self.lang != prev_lang {
                            self.lang.save();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                                self.lang.window_title().to_string(),
                            ));
                        }
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(format!(
                                "{} ({}) · DTLS-SRTP E2EE",
                                net.device_name,
                                net.platform.as_str()
                            ))
                            .size(12.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                        );
                    });
                });
            });

        // 3. MAIN WORKSPACE CONTENT
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(15, 18, 25))
                    .inner_margin(Margin::same(14.0)),
            )
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Connect => self.render_connect_tab(ctx, ui, &net, &ctrl),
                ActiveTab::Host => self.render_host_tab(ctx, ui, &net, &host),
                ActiveTab::Viewer => self.render_viewer_tab(ctx, ui, &ctrl),
                ActiveTab::Logs => self.render_logs_tab(ctx, ui),
            });

        // 4. MANDATORY HOST LOCAL CONFIRMATION MODAL (4-DIGIT SAS VERIFICATION)
        if host.phase == HostPhase::AwaitingConfirm {
            if let Some(req) = &host.pending_approval {
                egui::Window::new(lang.modal_incoming_title())
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .default_width(420.0)
                    .max_width(420.0)
                    .show(ctx, |ui| {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(lang.modal_incoming_desc())
                                .size(14.0)
                                .color(Color32::WHITE),
                        );
                        ui.add_space(10.0);

                        egui::Frame::none()
                            .fill(Color32::from_rgb(26, 32, 44))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(Margin::same(12.0))
                            .show(ui, |ui| {
                                ui.label(format!("{}: {}", lang.label_device(), req.controller_name));
                                ui.label(format!("{}: {}", lang.label_platform(), req.controller_platform));
                                ui.label(format!("{}: {}", lang.label_address(), req.remote_addr));
                                ui.label(format!("{}: {}", lang.label_channel(), req.transport_label));
                                ui.add_space(10.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(lang.sas_code_title())
                                            .size(12.0)
                                            .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                    ui.label(
                                        RichText::new(&req.sas_code)
                                            .font(FontId::monospace(34.0))
                                            .strong()
                                            .color(Color32::from_rgb(96, 165, 250)),
                                    );
                                    ui.label(
                                        RichText::new(lang.sas_code_hint())
                                            .size(11.5)
                                            .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                });
                            });

                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            let reject_btn = egui::Button::new(
                                RichText::new(lang.btn_reject()).strong().color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(153, 27, 27))
                            .min_size(Vec2::new(140.0, 34.0));
                            if ui.add(reject_btn).clicked() {
                                self.engine.host_reject_pending("Rejected by host user");
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let accept_btn = egui::Button::new(
                                    RichText::new(lang.btn_accept_share())
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(Color32::from_rgb(22, 163, 74))
                                .min_size(Vec2::new(160.0, 34.0));
                                if ui.add(accept_btn).clicked() {
                                    self.engine.host_accept_pending();
                                }
                            });
                        });
                    });
            }
        }
    }
}

impl W2wDesktopApp {
    fn render_connect_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        net: &crate::session::NetworkSnapshot,
        ctrl: &crate::session::ControllerSnapshot,
    ) {
        let lang = self.lang;
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Active status banner if connecting or awaiting approval
            if ctrl.phase != ControllerPhase::Disconnected {
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let status_line = lang.localized_controller_status(
                            &ctrl.phase,
                            &ctrl.remote_name,
                            &ctrl.status_text,
                        );
                        ui.label(
                            RichText::new(status_line)
                                .strong()
                                .color(Color32::from_rgb(96, 165, 250)),
                        );
                        if !ctrl.sas_code.is_empty() {
                            ui.add_space(10.0);
                            badge(
                                ui,
                                &format!("{}: {}", lang.sas_label(), ctrl.sas_code),
                                Color32::from_rgb(30, 58, 138),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(lang.btn_cancel_disconnect()).clicked() {
                                self.engine.disconnect_controller("user_cancelled");
                            }
                            if ctrl.phase == ControllerPhase::Connected
                                && ui.button(lang.btn_open_viewer()).clicked()
                            {
                                self.active_tab = ActiveTab::Viewer;
                            }
                        });
                    });
                });
                ui.add_space(10.0);
            }

            // Section 1: Quick Direct Connect (LAN IPv4 / IPv6 / QR Code)
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.section_quick_direct())
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("transport_mode_combo")
                            .selected_text(lang.transport_selected(self.transport_mode))
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.transport_mode,
                                    TransportMode::Auto,
                                    lang.transport_option(TransportMode::Auto),
                                );
                                ui.selectable_value(
                                    &mut self.transport_mode,
                                    TransportMode::WebRtc,
                                    lang.transport_option(TransportMode::WebRtc),
                                );
                                ui.selectable_value(
                                    &mut self.transport_mode,
                                    TransportMode::DirectStream,
                                    lang.transport_option(TransportMode::DirectStream),
                                );
                            });
                    });
                });
                ui.add_space(8.0);

                // Sub-card 1: LAN / Overlay IPv4 Direct Connect
                subcard_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        badge(ui, "LAN", Color32::from_rgb(30, 64, 175));
                        ui.label(
                            RichText::new(lang.subcard_lan_ip())
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 140.0).clamp(220.0, 520.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.lan_ip_input)
                                .hint_text(lang.hint_lan_ip())
                                .desired_width(input_w),
                        );
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let btn = egui::Button::new(
                            RichText::new(lang.btn_connect_lan())
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(37, 99, 235));
                        if (ui.add(btn).clicked() || enter_pressed)
                            && !self.lan_ip_input.trim().is_empty()
                        {
                            let target = self.lan_ip_input.clone();
                            self.engine.connect_lan_ip(&target, self.transport_mode);
                        }
                    });
                });

                ui.add_space(8.0);

                // Sub-card 2: IPv6 Direct Connect
                subcard_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        badge(ui, "IPv6", Color32::from_rgb(109, 40, 217));
                        ui.label(
                            RichText::new(lang.subcard_ipv6())
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.add_space(6.0);
                        if net.profile.has_global_ipv6 {
                            badge(ui, lang.badge_ipv6_ready(), Color32::from_rgb(21, 128, 61));
                        } else {
                            badge(
                                ui,
                                lang.badge_no_global_ipv6(),
                                Color32::from_rgb(100, 116, 139),
                            );
                        }
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 140.0).clamp(220.0, 520.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.ipv6_input)
                                .hint_text(lang.hint_ipv6())
                                .desired_width(input_w),
                        );
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let btn = egui::Button::new(
                            RichText::new(lang.btn_connect_ipv6())
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(109, 40, 217));
                        if (ui.add(btn).clicked() || enter_pressed)
                            && !self.ipv6_input.trim().is_empty()
                        {
                            let target = self.ipv6_input.clone();
                            self.engine.connect_ipv6(&target, self.transport_mode);
                        }
                    });
                });

                ui.add_space(8.0);

                // Sub-card 3: QR Code Direct Connect
                subcard_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        badge(ui, "QR", Color32::from_rgb(15, 118, 110));
                        ui.label(
                            RichText::new(lang.subcard_qr_connect())
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        let input_w = (ui.available_width() - 320.0).clamp(200.0, 440.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.qr_file_path_input)
                                .hint_text(lang.hint_qr_file())
                                .desired_width(input_w),
                        );
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if ui.button(lang.btn_decode_qr_file()).clicked() || enter_pressed {
                            let path = self.qr_file_path_input.clone();
                            self.decode_qr_file_and_connect(&path);
                        }
                        let clip_btn = egui::Button::new(
                            RichText::new(lang.btn_read_qr_clipboard())
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(15, 118, 110));
                        if ui.add(clip_btn).clicked() {
                            self.decode_qr_clipboard_and_connect();
                        }
                    });

                    if let Some((ok, msg)) = &self.qr_scan_status {
                        ui.add_space(4.0);
                        let color = if *ok {
                            Color32::from_rgb(134, 239, 172)
                        } else {
                            Color32::from_rgb(252, 165, 165)
                        };
                        ui.label(RichText::new(msg).size(12.0).color(color));
                    }
                });
            });

            ui.add_space(10.0);

            // Section 2: Discovered LAN / Overlay Devices
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new(lang.section_nearby_devices())
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);

                if net.peers.is_empty() {
                    ui.label(
                        RichText::new(lang.nearby_empty_hint())
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                } else {
                    for peer in &net.peers {
                        ui.add_space(4.0);
                        subcard_frame().show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&peer.beacon.device_name)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                badge(
                                    ui,
                                    peer.beacon.platform.as_str(),
                                    Color32::from_rgb(51, 65, 85),
                                );
                                if !peer.beacon.overlay_ips.is_empty() {
                                    badge(ui, "Overlay", Color32::from_rgb(21, 128, 61));
                                } else {
                                    badge(ui, "LAN", Color32::from_rgb(30, 64, 175));
                                }
                                ui.label(
                                    RichText::new(format!(
                                        "{}:{}",
                                        peer.source_addr.ip(),
                                        peer.beacon.signal_port
                                    ))
                                    .monospace()
                                    .size(12.0)
                                    .color(Color32::from_rgb(148, 163, 184)),
                                );

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let enabled = peer.beacon.host_ready
                                            && peer.beacon.signal_port > 0;
                                        let label = if enabled {
                                            lang.btn_connect()
                                        } else {
                                            lang.btn_host_off()
                                        };
                                        if ui
                                            .add_enabled(enabled, egui::Button::new(label))
                                            .clicked()
                                        {
                                            self.engine
                                                .connect_to_peer(peer, self.transport_mode);
                                        }
                                    },
                                );
                            });
                        });
                    }
                }
            });

            ui.add_space(10.0);

            // Section 3: Serverless Offline Code Exchange (w2w1:...)
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new(lang.section_offline_exchange())
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(lang.offline_exchange_desc())
                        .size(12.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    if ui.button(lang.btn_generate_offer()).clicked() {
                        self.engine.controller_generate_offline_offer();
                    }
                    if !ctrl.offline_offer_code.is_empty() {
                        if ui.button(lang.btn_copy_offer()).clicked() {
                            ui.ctx().copy_text(ctrl.offline_offer_code.clone());
                        }
                        let qr_toggle_label = if self.show_offer_qr {
                            lang.btn_hide_offer_qr()
                        } else {
                            lang.btn_show_offer_qr()
                        };
                        if ui.button(qr_toggle_label).clicked() {
                            self.show_offer_qr = !self.show_offer_qr;
                        }
                    }
                });

                if !ctrl.offline_offer_code.is_empty() {
                    ui.add_space(6.0);
                    let mut offer_ro = ctrl.offline_offer_code.clone();
                    ui.add(
                        egui::TextEdit::multiline(&mut offer_ro)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .font(egui::TextStyle::Monospace),
                    );

                    if self.show_offer_qr {
                        ui.add_space(8.0);
                        if let Some(tex) = ensure_qr_texture(
                            ctx,
                            &mut self.offer_qr_cache,
                            "w2w_offer_qr_tex",
                            &ctrl.offline_offer_code,
                        ) {
                            render_qr_box(ui, &tex, 200.0);
                        }
                    }
                }

                ui.add_space(8.0);
                ui.label(lang.label_paste_answer());
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.controller_answer_input)
                            .hint_text("w2w1:...")
                            .desired_width(420.0),
                    );
                    let can_apply = ctrl.phase == ControllerPhase::WaitingOfflineAnswer
                        && !self.controller_answer_input.trim().is_empty();
                    if ui
                        .add_enabled(can_apply, egui::Button::new(lang.btn_apply_answer()))
                        .clicked()
                    {
                        let code = self.controller_answer_input.trim().to_string();
                        self.engine.controller_apply_offline_answer(code);
                    }
                });
            });

            ui.add_space(10.0);

            // Section 4: Local Network Profile & Diagnostic Triplet
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.section_network_diag())
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let probe_label = if net.stun_probing {
                            lang.btn_probing_nat()
                        } else {
                            lang.btn_probe_nat()
                        };
                        if ui
                            .add_enabled(!net.stun_probing, egui::Button::new(probe_label))
                            .clicked()
                        {
                            self.engine.trigger_stun_probe();
                        }
                        if ui.button(lang.btn_refresh_interfaces()).clicked() {
                            self.engine.refresh_network_interfaces();
                        }
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        lang.label_local_profile(),
                        net.profile.summary()
                    ))
                    .monospace()
                    .size(12.5)
                    .color(Color32::from_rgb(203, 213, 225)),
                );

                ui.add_space(6.0);
                let diag = ctrl
                    .last_diagnostic
                    .as_ref()
                    .unwrap_or(&net.preflight_diagnostic);
                render_diagnostic_card(ui, diag, lang);
            });
        });
    }

    fn render_host_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        net: &crate::session::NetworkSnapshot,
        host: &crate::session::HostSnapshot,
    ) {
        let lang = self.lang;
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Host control card
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.section_host_title())
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if host.phase == HostPhase::Idle {
                            let start_btn = egui::Button::new(
                                RichText::new(lang.btn_start_hosting())
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(37, 99, 235))
                            .min_size(Vec2::new(140.0, 32.0));
                            if ui.add(start_btn).clicked() {
                                self.engine.set_prefer_h264(self.prefer_h264);
                                self.engine.start_hosting();
                            }
                        } else {
                            let stop_btn = egui::Button::new(
                                RichText::new(lang.btn_stop_hosting())
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(185, 28, 28))
                            .min_size(Vec2::new(140.0, 32.0));
                            if ui.add(stop_btn).clicked() {
                                self.engine.stop_hosting();
                            }
                        }
                    });
                });

                ui.add_space(6.0);
                let host_status_line = lang.localized_host_status(
                    &host.phase,
                    host.listen_port,
                    host.active_peer_name.as_deref(),
                    &host.status_text,
                );
                ui.label(
                    RichText::new(host_status_line)
                        .color(Color32::from_rgb(203, 213, 225)),
                );
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(lang.label_video_codec());
                    if is_h264_compiled() {
                        if ui
                            .selectable_label(self.prefer_h264, "H.264 (OpenH264)")
                            .clicked()
                        {
                            self.prefer_h264 = true;
                            self.engine.set_prefer_h264(true);
                        }
                    }
                    if ui
                        .selectable_label(!self.prefer_h264, lang.codec_jpeg_fast())
                        .clicked()
                    {
                        self.prefer_h264 = false;
                        self.engine.set_prefer_h264(false);
                    }
                    ui.separator();
                    let mut gaming_on = self.engine.gaming_mode();
                    if ui
                        .checkbox(&mut gaming_on, lang.gaming_mode_toggle())
                        .changed()
                    {
                        self.engine.set_gaming_mode(gaming_on);
                    }
                    if !host.hw_pipeline_label.is_empty() {
                        badge(ui, &host.hw_pipeline_label, Color32::from_rgb(21, 128, 61));
                    }
                });

                #[cfg(target_os = "macos")]
                let notice = Some(lang.macos_host_notice().to_string());
                #[cfg(not(target_os = "macos"))]
                let notice = platform_host_notice();

                if let Some(notice) = notice {
                    ui.add_space(8.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(49, 46, 20))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(Margin::same(8.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(notice)
                                    .size(12.0)
                                    .color(Color32::from_rgb(254, 240, 138)),
                            );
                        });
                }
            });

            ui.add_space(10.0);

            // Direct Connect QR Code & Local Reachable Addresses card (two-column when wide)
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new(lang.section_host_qr_and_addrs())
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(10.0);

                let host_qr_tex = if host.phase != HostPhase::Idle
                    && !host.host_direct_qr_code.is_empty()
                {
                    ensure_qr_texture(
                        ctx,
                        &mut self.host_qr_cache,
                        "w2w_host_direct_qr_tex",
                        &host.host_direct_qr_code,
                    )
                } else {
                    None
                };

                let wide = ui.available_width() >= 680.0;
                if wide {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(240.0, 0.0),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                render_host_qr_column(ui, lang, host, host_qr_tex.as_ref());
                            },
                        );
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            render_host_addresses_column(ui, lang, net, host.listen_port);
                        });
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        render_host_qr_column(ui, lang, host, host_qr_tex.as_ref());
                    });
                    ui.add_space(12.0);
                    render_host_addresses_column(ui, lang, net, host.listen_port);
                }
            });

            ui.add_space(10.0);

            // Offline Offer -> Answer card for Host
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new(lang.section_host_offline_offer())
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);
                ui.label(lang.label_paste_offer());
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.host_offer_input)
                            .hint_text("w2w1:...")
                            .desired_width(420.0),
                    );
                    if ui.button(lang.btn_generate_answer()).clicked()
                        && !self.host_offer_input.trim().is_empty()
                    {
                        let code = self.host_offer_input.trim().to_string();
                        self.engine.host_import_offline_offer(code);
                    }
                });

                if !host.offline_answer_code.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(lang.label_send_answer_back());
                        if ui.button(lang.btn_copy_answer()).clicked() {
                            ui.ctx().copy_text(host.offline_answer_code.clone());
                        }
                    });
                    let mut ans_ro = host.offline_answer_code.clone();
                    ui.add(
                        egui::TextEdit::multiline(&mut ans_ro)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .font(egui::TextStyle::Monospace),
                    );
                }
            });
        });
    }

    fn render_logs_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let lang = self.lang;
        let all_logs = snapshot_logs();
        let query_lower = self.log_search_query.trim().to_ascii_lowercase();
        let filtered: Vec<&LogEntry> = all_logs
            .iter()
            .filter(|entry| entry.matches(self.log_level_filter, &query_lower))
            .collect();

        // Toolbar card
        card_frame().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(lang.section_logs_title())
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.separator();

                render_log_level_button(
                    ui,
                    &mut self.log_level_filter,
                    None,
                    lang.log_filter_all(),
                    Color32::from_rgb(59, 130, 246),
                );
                render_log_level_button(
                    ui,
                    &mut self.log_level_filter,
                    Some(LogLevel::Info),
                    "INFO",
                    Color32::from_rgb(14, 116, 144),
                );
                render_log_level_button(
                    ui,
                    &mut self.log_level_filter,
                    Some(LogLevel::Warn),
                    "WARN",
                    Color32::from_rgb(180, 83, 9),
                );
                render_log_level_button(
                    ui,
                    &mut self.log_level_filter,
                    Some(LogLevel::Error),
                    "ERROR",
                    Color32::from_rgb(185, 28, 28),
                );

                ui.add_space(6.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.log_search_query)
                        .hint_text(lang.log_search_hint())
                        .desired_width(180.0),
                );

                ui.checkbox(&mut self.log_auto_scroll, lang.log_auto_scroll());

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(lang.btn_clear_logs()).clicked() {
                        clear_logs();
                        self.log_notice = None;
                    }
                    if ui.button(lang.btn_open_log_folder()).clicked() {
                        match open_log_directory() {
                            Ok(()) => self.log_notice = None,
                            Err(err) => self.log_notice = Some(err),
                        }
                    }
                    if ui.button(lang.btn_copy_logs()).clicked() {
                        let exported =
                            export_logs_text(self.log_level_filter, &self.log_search_query);
                        ctx.copy_text(exported);
                        self.log_notice = Some(lang.logs_copied_notice().to_string());
                    }
                });
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(lang.logs_count_summary(filtered.len(), all_logs.len()))
                        .size(12.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                if let Some(path) = log_file_path() {
                    ui.separator();
                    ui.label(
                        RichText::new(format!("{}: {}", lang.logs_file_label(), path.display()))
                            .monospace()
                            .size(11.5)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                }
                if let Some(notice) = &self.log_notice {
                    ui.separator();
                    ui.label(
                        RichText::new(notice)
                            .size(12.0)
                            .color(Color32::from_rgb(134, 239, 172)),
                    );
                }
            });
        });

        ui.add_space(8.0);

        // Dark monospace scrollable log panel
        egui::Frame::none()
            .fill(Color32::from_rgb(11, 14, 20))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 61)))
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::same(10.0))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(self.log_auto_scroll)
                    .show(ui, |ui| {
                        if filtered.is_empty() {
                            ui.label(
                                RichText::new(lang.logs_empty_hint())
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                        } else {
                            for entry in &filtered {
                                let level_color = match entry.level {
                                    LogLevel::Info => Color32::from_rgb(56, 189, 248),
                                    LogLevel::Warn => Color32::from_rgb(251, 191, 36),
                                    LogLevel::Error => Color32::from_rgb(248, 113, 113),
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(&entry.timestamp)
                                            .monospace()
                                            .size(12.0)
                                            .color(Color32::from_rgb(100, 116, 139)),
                                    );
                                    ui.label(
                                        RichText::new(format!("{:5}", entry.level.as_str()))
                                            .monospace()
                                            .strong()
                                            .size(12.0)
                                            .color(level_color),
                                    );
                                    ui.label(
                                        RichText::new(format!("[{}]", entry.tag))
                                            .monospace()
                                            .size(12.0)
                                            .color(Color32::from_rgb(165, 180, 252)),
                                    );
                                    ui.label(
                                        RichText::new(&entry.message)
                                            .monospace()
                                            .size(12.0)
                                            .color(Color32::from_rgb(226, 232, 240)),
                                    );
                                });
                            }
                        }
                    });
            });
    }

    fn render_viewer_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        ctrl: &crate::session::ControllerSnapshot,
    ) {
        let lang = self.lang;
        if ctrl.phase != ControllerPhase::Connected {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(lang.viewer_no_session())
                            .size(18.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add_space(8.0);
                    ui.label(lang.localized_controller_status(
                        &ctrl.phase,
                        &ctrl.remote_name,
                        &ctrl.status_text,
                    ));
                    ui.add_space(12.0);
                    if ui.button(lang.btn_go_to_connect()).clicked() {
                        self.active_tab = ActiveTab::Connect;
                    }
                });
            });
            return;
        }

        // Floating viewer HUD toolbar
        egui::Frame::none()
            .fill(Color32::from_rgb(24, 30, 42))
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::symmetric(12.0, 8.0))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(&ctrl.remote_name)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    if let Some(p) = ctrl.remote_platform {
                        badge(ui, p.as_str(), Color32::from_rgb(51, 65, 85));
                    }

                    // Live HUD telemetry pill (Gaming/Std · UDP/TCP · Codec · FPS · RTT ms · Mbps · Loss %)
                    let mode_tag = lang.gaming_mode_badge(ctrl.gaming_mode);
                    let link_tag = if ctrl.udp_active { "UDP" } else { "TCP" };
                    let rtt_text = ctrl
                        .rtt_ms
                        .map(|ms| format!("{ms} ms"))
                        .unwrap_or_else(|| "-- ms".into());
                    let codec_txt = if ctrl.codec_label.is_empty() {
                        "--"
                    } else {
                        ctrl.codec_label.as_str()
                    };
                    let mbps = ctrl.bitrate_kbps / 1000.0;
                    let loss_pct = ctrl.loss_permille as f32 / 10.0;
                    let telemetry = format!(
                        "{mode_tag} · {link_tag} · {codec_txt} · {:.1} FPS · RTT {rtt_text} · {:.1} Mbps · Loss {:.1}% · {}x{}",
                        ctrl.fps, mbps, loss_pct, ctrl.resolution.0, ctrl.resolution.1
                    );
                    egui::Frame::none()
                        .fill(Color32::from_rgb(15, 23, 42))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(51, 65, 85)))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(Margin::symmetric(10.0, 3.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(telemetry)
                                    .monospace()
                                    .size(11.5)
                                    .color(Color32::from_rgb(186, 230, 253)),
                            );
                        });

                    ui.separator();

                    // Gaming Mode (1080p 240Hz) toggle & Windows Fullscreen D3D11 240Hz launcher
                    let mut gaming_on = self.engine.gaming_mode();
                    if ui
                        .toggle_value(&mut gaming_on, lang.gaming_mode_toggle())
                        .changed()
                    {
                        self.engine.set_gaming_mode(gaming_on);
                    }

                    #[cfg(target_os = "windows")]
                    {
                        if ctrl.d3d11_viewer_active {
                            if ui.small_button(lang.btn_close_d3d11()).clicked() {
                                self.engine.close_d3d11_gaming_viewer();
                            }
                        } else {
                            let d3d_btn = egui::Button::new(
                                RichText::new(lang.btn_fullscreen_d3d11())
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(21, 128, 61));
                            if ui.add(d3d_btn).clicked() {
                                if !self.engine.gaming_mode() {
                                    self.engine.set_gaming_mode(true);
                                }
                                if let Err(err) = self.engine.open_d3d11_gaming_viewer() {
                                    log_error("gpu_win", format!("Open D3D11 viewer failed: {err}"));
                                }
                            }
                        }
                        ui.label(
                            RichText::new(lang.pointer_lock_hint())
                                .size(11.0)
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }

                    ui.separator();

                    // Viewport controls: Fit / Fill, Rotate 90°, Zoom - / + / Reset
                    if ui
                        .selectable_label(
                            self.viewport_scale_mode == ViewportScaleMode::Fit,
                            lang.viewer_mode_fit(),
                        )
                        .clicked()
                    {
                        self.viewport_scale_mode = ViewportScaleMode::Fit;
                    }
                    if ui
                        .selectable_label(
                            self.viewport_scale_mode == ViewportScaleMode::Fill,
                            lang.viewer_mode_fill(),
                        )
                        .clicked()
                    {
                        self.viewport_scale_mode = ViewportScaleMode::Fill;
                    }

                    let rot_label = if self.viewport_user_rotation_deg == 0 {
                        lang.viewer_rotate_90().to_string()
                    } else {
                        format!(
                            "{} ({}°)",
                            lang.viewer_rotate_90(),
                            self.viewport_user_rotation_deg
                        )
                    };
                    if ui.small_button(rot_label).clicked() {
                        self.viewport_user_rotation_deg =
                            (self.viewport_user_rotation_deg + 90) % 360;
                    }

                    if ui.small_button("−").clicked() {
                        self.viewport_zoom = (self.viewport_zoom - 0.25).clamp(1.0, 4.0);
                        if self.viewport_zoom <= 1.0 {
                            self.viewport_pan = Vec2::ZERO;
                        }
                    }
                    ui.label(
                        RichText::new(format!("{:.1}×", self.viewport_zoom))
                            .monospace()
                            .size(11.5)
                            .color(Color32::from_rgb(203, 213, 225)),
                    );
                    if ui.small_button("+").clicked() {
                        self.viewport_zoom = (self.viewport_zoom + 0.25).clamp(1.0, 4.0);
                    }
                    if (self.viewport_zoom > 1.001
                        || self.viewport_pan.length_sq() > 0.1
                        || self.viewport_user_rotation_deg != 0)
                        && ui.small_button(lang.viewer_zoom_reset()).clicked()
                    {
                        self.viewport_zoom = 1.0;
                        self.viewport_pan = Vec2::ZERO;
                        self.viewport_user_rotation_deg = 0;
                        self.viewport_scale_mode = ViewportScaleMode::Fit;
                    }

                    ui.separator();
                    if ui.small_button("Esc").clicked() {
                        self.send_key_tap(0x1B, 0);
                    }
                    if ui.small_button("Ctrl+Alt+Del").clicked() {
                        self.send_key_tap(0x2E, MOD_CTRL | MOD_ALT);
                    }

                    let is_android = ctrl.remote_platform == Some(Platform::Android)
                        || self.show_android_nav_override;
                    if is_android {
                        ui.separator();
                        if ui.small_button(lang.nav_back()).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Back,
                            });
                        }
                        if ui.small_button(lang.nav_home()).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Home,
                            });
                        }
                        if ui.small_button(lang.nav_recents()).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Recents,
                            });
                        }
                        if ui.small_button(lang.nav_notifications()).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Notifications,
                            });
                        }
                    } else if ui.small_button(lang.btn_android_nav()).clicked() {
                        self.show_android_nav_override = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let disc_btn = egui::Button::new(
                            RichText::new(lang.btn_disconnect())
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(185, 28, 28));
                        if ui.add(disc_btn).clicked() {
                            self.active_drag_buttons = 0;
                            self.engine.disconnect_controller("user_disconnected");
                            self.active_tab = ActiveTab::Connect;
                        }
                    });
                });
            });

        ui.add_space(8.0);

        // Upload latest decoded frame to GPU texture only when seq changes
        if let Some(frame) = self.engine.latest_remote_frame() {
            if frame.seq != self.last_uploaded_seq {
                let image = ColorImage::from_rgba_unmultiplied(
                    [frame.width as usize, frame.height as usize],
                    &frame.rgba,
                );
                match &mut self.remote_texture {
                    Some(tex) => tex.set(image, TextureOptions::LINEAR),
                    None => {
                        self.remote_texture = Some(ctx.load_texture(
                            "w2w_remote_video_frame",
                            image,
                            TextureOptions::LINEAR,
                        ));
                    }
                }
                self.last_uploaded_seq = frame.seq;
                self.last_frame_rotation_deg = frame.rotation_deg;
            }
        }

        // Aspect-ratio preserving / rotatable / zoomable GPU mesh surface + pixel-exact inverse pointer capture
        let avail = ui.available_size();
        let (canvas_rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        ui.painter()
            .rect_filled(canvas_rect, Rounding::same(6.0), Color32::BLACK);

        if let Some(tex) = &self.remote_texture {
            let tex_size = tex.size_vec2();
            let remote_rot = ctrl
                .remote_display_info
                .map(|d| d.rotation_deg)
                .unwrap_or(self.last_frame_rotation_deg);
            let total_rot = (remote_rot + self.viewport_user_rotation_deg) % 360;

            let transform = ViewportTransform {
                canvas_rect,
                video_size: tex_size,
                rotation_deg: total_rot,
                scale_mode: self.viewport_scale_mode,
                zoom: self.viewport_zoom,
                pan: self.viewport_pan,
            };
            self.viewport_pan = transform.clamped_pan();

            let mesh = transform.build_mesh(tex.id());
            ui.painter()
                .with_clip_rect(canvas_rect)
                .add(egui::Shape::mesh(mesh));

            self.capture_viewer_inputs(ctx, &response, &transform);
        } else {
            ui.painter().text(
                canvas_rect.center(),
                egui::Align2::CENTER_CENTER,
                lang.viewer_waiting_keyframe(),
                FontId::proportional(16.0),
                Color32::from_rgb(148, 163, 184),
            );
        }
    }

    fn capture_viewer_inputs(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        transform: &ViewportTransform,
    ) {
        if self.active_drag_buttons == 0 && !response.hovered() && !response.dragged() {
            return;
        }

        // Allow Alt+Drag to pan locally when zoomed in (> 1.0x) without injecting remote clicks.
        let alt_held = ctx.input(|i| i.modifiers.alt);
        if alt_held && self.viewport_zoom > 1.001 && response.dragged() {
            let delta = ctx.input(|i| i.pointer.delta());
            if delta.length_sq() > 0.0 {
                let mut next = *transform;
                next.pan = self.viewport_pan + delta;
                self.viewport_pan = next.clamped_pan();
            }
            return;
        }

        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::PointerMoved(pos) => {
                    let is_dragging = self.active_drag_buttons != 0;
                    if let Some((x, y)) = transform.screen_to_video_norm(pos, is_dragging) {
                        let moved_enough = self
                            .last_pointer_norm
                            .map(|(lx, ly)| (x - lx).abs() > 0.001 || (y - ly).abs() > 0.001)
                            .unwrap_or(true);
                        if moved_enough {
                            self.last_pointer_norm = Some((x, y));
                            self.engine.send_control(ControlMessage::PointerEvent {
                                action: PointerAction::Move,
                                x_norm: x,
                                y_norm: y,
                                button: 0,
                                delta_y: 0.0,
                            });
                        }
                    }
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } => {
                    let (btn_id, btn_mask) = match button {
                        PointerButton::Primary => (0u8, 1u8 << 0),
                        PointerButton::Secondary => (1u8, 1u8 << 1),
                        PointerButton::Middle => (2u8, 1u8 << 2),
                        _ => (0u8, 1u8 << 0),
                    };

                    if pressed {
                        // Ignore clicks outside rendered video rect (e.g. black letterbox/pillarbox bars).
                        if let Some((x, y)) = transform.screen_to_video_norm(pos, false) {
                            self.active_drag_buttons |= btn_mask;
                            self.last_pointer_norm = Some((x, y));
                            self.engine.send_control(ControlMessage::PointerEvent {
                                action: PointerAction::Down,
                                x_norm: x,
                                y_norm: y,
                                button: btn_id,
                                delta_y: 0.0,
                            });
                        }
                    } else if (self.active_drag_buttons & btn_mask) != 0 {
                        // Always deliver Up clamped to [0.0, 1.0] even if released over black bars!
                        self.active_drag_buttons &= !btn_mask;
                        if let Some((x, y)) = transform.screen_to_video_norm(pos, true) {
                            self.last_pointer_norm = Some((x, y));
                            self.engine.send_control(ControlMessage::PointerEvent {
                                action: PointerAction::Up,
                                x_norm: x,
                                y_norm: y,
                                button: btn_id,
                                delta_y: 0.0,
                            });
                        }
                    }
                }
                egui::Event::MouseWheel { delta, .. } => {
                    if response.hovered() && delta.y.abs() > 0.01 {
                        let (x, y) = self.last_pointer_norm.unwrap_or((0.5, 0.5));
                        self.engine.send_control(ControlMessage::PointerEvent {
                            action: PointerAction::Scroll,
                            x_norm: x,
                            y_norm: y,
                            button: 0,
                            delta_y: (delta.y / 30.0).clamp(-10.0, 10.0),
                        });
                    }
                }
                egui::Event::Key {
                    key,
                    pressed,
                    modifiers,
                    ..
                } => {
                    if let Some(vk) = egui_key_to_vk(key) {
                        let mut mods = 0u8;
                        if modifiers.shift {
                            mods |= MOD_SHIFT;
                        }
                        if modifiers.ctrl {
                            mods |= MOD_CTRL;
                        }
                        if modifiers.alt {
                            mods |= MOD_ALT;
                        }
                        if modifiers.mac_cmd || modifiers.command {
                            mods |= MOD_META;
                        }
                        self.engine.send_control(ControlMessage::KeyEvent {
                            key_code: vk,
                            pressed,
                            modifiers: mods,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    fn send_key_tap(&self, key_code: u32, modifiers: u8) {
        self.engine.send_control(ControlMessage::KeyEvent {
            key_code,
            pressed: true,
            modifiers,
        });
        self.engine.send_control(ControlMessage::KeyEvent {
            key_code,
            pressed: false,
            modifiers,
        });
    }
}

/// Launch the native `eframe` desktop window.
pub fn run_gui(device_name: Option<String>, preferred_port: u16) -> Result<(), eframe::Error> {
    let initial_lang = Language::load_or_detect();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(initial_lang.window_title())
        .with_inner_size([1120.0, 740.0])
        .with_min_inner_size([760.0, 520.0]);
    if let Some(icon) = load_embedded_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "w2w",
        options,
        Box::new(move |cc| Ok(Box::new(W2wDesktopApp::new(cc, device_name, preferred_port)))),
    )
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(20, 24, 32);
    visuals.panel_fill = Color32::from_rgb(15, 18, 25);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 38, 52);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(44, 56, 76);
    visuals.widgets.active.bg_fill = Color32::from_rgb(37, 99, 235);
    visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
    ctx.set_visuals(visuals);
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(Color32::from_rgb(22, 27, 37))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 61)))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(12.0))
}

fn subcard_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(Color32::from_rgb(28, 34, 46))
        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(45, 55, 72)))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(10.0, 8.0))
}

fn ensure_qr_texture(
    ctx: &egui::Context,
    cache: &mut Option<(String, TextureHandle)>,
    tex_name: &str,
    payload: &str,
) -> Option<TextureHandle> {
    if let Some((cached_payload, handle)) = cache.as_ref() {
        if cached_payload == payload {
            return Some(handle.clone());
        }
    }
    let (w, h, rgba) = generate_qr_rgba(payload, 3, 5).ok()?;
    let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
    let handle = ctx.load_texture(tex_name, image, TextureOptions::NEAREST);
    *cache = Some((payload.to_string(), handle.clone()));
    Some(handle)
}

fn render_qr_box(ui: &mut egui::Ui, tex: &TextureHandle, size_px: f32) {
    egui::Frame::none()
        .fill(Color32::WHITE)
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(8.0))
        .show(ui, |ui| {
            ui.add(egui::Image::new((tex.id(), Vec2::splat(size_px))));
        });
}

fn render_host_qr_column(
    ui: &mut egui::Ui,
    lang: Language,
    host: &crate::session::HostSnapshot,
    qr_tex: Option<&TextureHandle>,
) {
    ui.label(
        RichText::new(lang.host_qr_title())
            .strong()
            .size(13.5)
            .color(Color32::WHITE),
    );
    ui.add_space(8.0);

    if let Some(tex) = qr_tex {
        render_qr_box(ui, tex, 200.0);
        ui.add_space(6.0);
        ui.label(
            RichText::new(lang.host_qr_scan_hint())
                .size(11.5)
                .color(Color32::from_rgb(148, 163, 184)),
        );
        ui.add_space(6.0);
        if ui.button(lang.btn_copy_qr_code()).clicked() {
            ui.ctx().copy_text(host.host_direct_qr_code.clone());
        }
    } else {
        egui::Frame::none()
            .fill(Color32::from_rgb(28, 34, 46))
            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(51, 65, 85)))
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_min_size(Vec2::new(200.0, 150.0));
                ui.vertical_centered(|ui| {
                    ui.add_space(28.0);
                    ui.label(
                        RichText::new(lang.host_qr_idle_hint())
                            .size(12.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                });
            });
    }
}

fn render_host_addresses_column(
    ui: &mut egui::Ui,
    lang: Language,
    net: &crate::session::NetworkSnapshot,
    port: u16,
) {
    ui.label(
        RichText::new(lang.section_local_addresses())
            .strong()
            .size(13.5)
            .color(Color32::WHITE),
    );
    ui.add_space(6.0);

    let groups = [
        (
            AddressKind::LanPrivate,
            lang.addr_group_lan(),
            "LAN",
            Color32::from_rgb(30, 64, 175),
        ),
        (
            AddressKind::GlobalIpv6,
            lang.addr_group_ipv6(),
            "IPv6",
            Color32::from_rgb(109, 40, 217),
        ),
        (
            AddressKind::Overlay,
            lang.addr_group_overlay(),
            "Overlay",
            Color32::from_rgb(21, 128, 61),
        ),
    ];

    let mut shown_any = false;
    for (kind, group_title, tag, color) in groups {
        let items: Vec<_> = net
            .interfaces
            .iter()
            .filter(|iface| iface.kind == kind)
            .collect();
        if items.is_empty() {
            continue;
        }
        shown_any = true;
        subcard_frame().show(ui, |ui| {
            ui.label(
                RichText::new(group_title)
                    .strong()
                    .size(12.5)
                    .color(Color32::from_rgb(203, 213, 225)),
            );
            ui.add_space(4.0);
            for iface in items {
                ui.horizontal_wrapped(|ui| {
                    badge(ui, tag, color);
                    let addr_text = if port > 0 {
                        if iface.ip.is_ipv6() {
                            format!("[{}]:{}", iface.ip, port)
                        } else {
                            format!("{}:{}", iface.ip, port)
                        }
                    } else {
                        iface.ip.to_string()
                    };
                    ui.label(
                        RichText::new(format!("{}  ({})", addr_text, iface.name))
                            .monospace()
                            .size(12.5),
                    );
                    if ui.small_button(lang.btn_copy()).clicked() {
                        ui.ctx().copy_text(addr_text);
                    }
                });
            }
        });
        ui.add_space(6.0);
    }

    if !shown_any {
        ui.label(
            RichText::new(lang.no_active_interface()).color(Color32::from_rgb(148, 163, 184)),
        );
    }
}

fn render_log_level_button(
    ui: &mut egui::Ui,
    current: &mut Option<LogLevel>,
    target: Option<LogLevel>,
    label: &str,
    active_bg: Color32,
) {
    let selected = *current == target;
    let fill = if selected {
        active_bg
    } else {
        Color32::from_rgb(30, 38, 52)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.0).strong().color(Color32::WHITE))
        .fill(fill)
        .rounding(Rounding::same(5.0));
    if ui.add(btn).clicked() {
        *current = target;
    }
}

fn badge(ui: &mut egui::Ui, text: &str, bg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(6.0, 2.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(Color32::WHITE));
        });
}

fn tab_button(ui: &mut egui::Ui, current: &mut ActiveTab, target: ActiveTab, label: &str) {
    let selected = *current == target;
    let fill = if selected {
        Color32::from_rgb(37, 99, 235)
    } else {
        Color32::from_rgb(30, 36, 48)
    };
    let btn = egui::Button::new(RichText::new(label).color(Color32::WHITE))
        .fill(fill)
        .rounding(Rounding::same(6.0));
    if ui.add(btn).clicked() {
        *current = target;
    }
}

fn render_diagnostic_card(ui: &mut egui::Ui, diag: &DiagnosticTriplet, lang: Language) {
    let label = lang.diag_severity(diag.severity);
    let (bg, border, title_color) = match diag.severity {
        DiagnosticSeverity::Info => (
            Color32::from_rgb(17, 35, 30),
            Color32::from_rgb(21, 128, 61),
            Color32::from_rgb(134, 239, 172),
        ),
        DiagnosticSeverity::Warning => (
            Color32::from_rgb(46, 37, 15),
            Color32::from_rgb(202, 138, 4),
            Color32::from_rgb(253, 224, 71),
        ),
        DiagnosticSeverity::Error => (
            Color32::from_rgb(48, 20, 22),
            Color32::from_rgb(185, 28, 28),
            Color32::from_rgb(252, 165, 165),
        ),
    };

    egui::Frame::none()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::same(10.0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("[{label}] {}", diag.failure_reason))
                    .strong()
                    .color(title_color),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "{}: {}  |  {}: {}",
                    lang.diag_local(),
                    diag.local_net,
                    lang.diag_remote(),
                    diag.remote_net
                ))
                .size(12.0)
                .color(Color32::from_rgb(203, 213, 225)),
            );
            ui.label(
                RichText::new(format!("{}: {}", lang.diag_action(), diag.suggested_action))
                    .size(12.5)
                    .color(Color32::WHITE),
            );
        });
}

fn egui_key_to_vk(key: Key) -> Option<u32> {
    Some(match key {
        Key::Backspace => 0x08,
        Key::Tab => 0x09,
        Key::Enter => 0x0D,
        Key::Escape => 0x1B,
        Key::Space => 0x20,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
        Key::End => 0x23,
        Key::Home => 0x24,
        Key::ArrowLeft => 0x25,
        Key::ArrowUp => 0x26,
        Key::ArrowRight => 0x27,
        Key::ArrowDown => 0x28,
        Key::Insert => 0x2D,
        Key::Delete => 0x2E,
        Key::Num0 => 0x30,
        Key::Num1 => 0x31,
        Key::Num2 => 0x32,
        Key::Num3 => 0x33,
        Key::Num4 => 0x34,
        Key::Num5 => 0x35,
        Key::Num6 => 0x36,
        Key::Num7 => 0x37,
        Key::Num8 => 0x38,
        Key::Num9 => 0x39,
        Key::A => 0x41,
        Key::B => 0x42,
        Key::C => 0x43,
        Key::D => 0x44,
        Key::E => 0x45,
        Key::F => 0x46,
        Key::G => 0x47,
        Key::H => 0x48,
        Key::I => 0x49,
        Key::J => 0x4A,
        Key::K => 0x4B,
        Key::L => 0x4C,
        Key::M => 0x4D,
        Key::N => 0x4E,
        Key::O => 0x4F,
        Key::P => 0x50,
        Key::Q => 0x51,
        Key::R => 0x52,
        Key::S => 0x53,
        Key::T => 0x54,
        Key::U => 0x55,
        Key::V => 0x56,
        Key::W => 0x57,
        Key::X => 0x58,
        Key::Y => 0x59,
        Key::Z => 0x5A,
        Key::F1 => 0x70,
        Key::F2 => 0x71,
        Key::F3 => 0x72,
        Key::F4 => 0x73,
        Key::F5 => 0x74,
        Key::F6 => 0x75,
        Key::F7 => 0x76,
        Key::F8 => 0x77,
        Key::F9 => 0x78,
        Key::F10 => 0x79,
        Key::F11 => 0x7A,
        Key::F12 => 0x7B,
        Key::Semicolon => 0xBA,
        Key::Equals => 0xBB,
        Key::Comma => 0xBC,
        Key::Minus => 0xBD,
        Key::Period => 0xBE,
        Key::Slash => 0xBF,
        Key::Backtick => 0xC0,
        Key::OpenBracket => 0xDB,
        Key::Backslash => 0xDC,
        Key::CloseBracket => 0xDD,
        Key::Quote => 0xDE,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn viewport_transform_fit_and_fill_black_bar_ignore_and_drag_clamp() {
        // 16:9 canvas (1600x900) showing a portrait 9:16 video (900x1600) in Fit mode -> pillarboxed!
        let canvas = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(1600.0, 900.0));
        let fit = ViewportTransform {
            canvas_rect: canvas,
            video_size: Vec2::new(900.0, 1600.0),
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 1.0,
            pan: Vec2::ZERO,
        };
        let rendered = fit.rendered_rect();
        // Height fills 900, width = 900 * (900/1600) = 506.25, centered at x=800 -> [546.875..1053.125]
        assert!(approx(rendered.height(), 900.0));
        assert!(approx(rendered.width(), 506.25));
        assert!(approx(rendered.center().x, 800.0));

        // Click on left black bar (x = 100) must be ignored when clamp_outside = false!
        assert_eq!(fit.screen_to_video_norm(Pos2::new(100.0, 450.0), false), None);

        // Dragging onto left black bar (x = 100) with clamp_outside = true must clamp cleanly to u=0.0!
        let (u, v) = fit
            .screen_to_video_norm(Pos2::new(100.0, 450.0), true)
            .expect("clamped drag must return Some");
        assert!(approx(u, 0.0));
        assert!(approx(v, 0.5));

        // Fill mode fills width=1600 -> height = 1600 * (1600/900) = 2844.444, visible_video_rect == canvas!
        let fill = ViewportTransform {
            scale_mode: ViewportScaleMode::Fill,
            ..fit
        };
        assert!(approx(fill.rendered_rect().width(), 1600.0));
        assert!(fill.rendered_rect().height() > 900.0);
        assert_eq!(fill.visible_video_rect(), canvas);
        assert!(fill.screen_to_video_norm(Pos2::new(100.0, 450.0), false).is_some());
    }

    #[test]
    fn viewport_transform_all_rotations_match_mesh_uvs_and_inverse_pointer() {
        let canvas = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(1000.0, 1000.0));

        for rot in [0u16, 90, 180, 270] {
            let tf = ViewportTransform {
                canvas_rect: canvas,
                video_size: Vec2::new(1600.0, 800.0),
                rotation_deg: rot,
                scale_mode: ViewportScaleMode::Fit,
                zoom: 1.0,
                pan: Vec2::ZERO,
            };
            let mesh = tf.build_mesh(egui::TextureId::Managed(0));
            assert_eq!(mesh.vertices.len(), 4);
            assert_eq!(mesh.indices, vec![0, 1, 2, 0, 2, 3]);

            // Every mesh corner vertex must inverse-map back to its exact texture UV!
            for vtx in &mesh.vertices {
                let (u, v) = tf
                    .screen_to_video_norm(vtx.pos, true)
                    .expect("corner maps to valid UV");
                assert!(
                    approx(u, vtx.uv.x) && approx(v, vtx.uv.y),
                    "rot={rot}: pos={:?} mapped to ({u}, {v}) != expected uv ({}, {})",
                    vtx.pos,
                    vtx.uv.x,
                    vtx.uv.y
                );
            }

            // Asymmetric interior point (rx=0.25, ry=0.75) inverse-maps consistently with bilinear UV!
            let r = tf.rendered_rect();
            let p = Pos2::new(r.min.x + 0.25 * r.width(), r.min.y + 0.75 * r.height());
            let (u, v) = tf.screen_to_video_norm(p, false).unwrap();
            let expected = match rot {
                0 => (0.25, 0.75),
                90 => (0.75, 0.75),
                180 => (0.75, 0.25),
                270 => (0.25, 0.25),
                _ => unreachable!(),
            };
            assert!(
                approx(u, expected.0) && approx(v, expected.1),
                "rot={rot}: interior ({u}, {v}) != expected {expected:?}"
            );
        }
    }

    #[test]
    fn viewport_transform_zoom_and_pan_clamping() {
        let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let tf = ViewportTransform {
            canvas_rect: canvas,
            video_size: Vec2::new(1600.0, 800.0),
            rotation_deg: 0,
            scale_mode: ViewportScaleMode::Fit,
            zoom: 2.0,
            pan: Vec2::new(9999.0, -9999.0),
        };
        // At 2x zoom on exact 2:1 match: rendered is 1600x800, max pan = (400, 200)
        let clamped = tf.clamped_pan();
        assert!(approx(clamped.x, 400.0));
        assert!(approx(clamped.y, -200.0));

        // Top-left of canvas (0, 0) now sits at rendered left edge (u=0.0) and half-way down (v=0.5)
        let (u, v) = tf.screen_to_video_norm(Pos2::new(0.0, 0.0), false).unwrap();
        assert!(approx(u, 0.0));
        assert!(approx(v, 0.5));
    }
}

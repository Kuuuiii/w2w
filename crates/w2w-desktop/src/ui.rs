//! Cross-platform `eframe` / `egui` desktop GUI for Windows, Linux, and macOS.

use std::path::PathBuf;
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, FontId, Key, Margin, PointerButton, Pos2, Rect, RichText, Rounding,
    Sense, Stroke, TextureHandle, TextureOptions, Vec2,
};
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

        // Keep UI responsive for live video frames, discovery beacons, and host requests.
        let repaint_ms = if is_connected || host.phase == HostPhase::Sharing {
            16
        } else {
            120
        };
        ctx.request_repaint_after(Duration::from_millis(repaint_ms));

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
                        ui.label(
                            RichText::new(format!(
                                "{}: {peer_name}  |  {}: {sas}  |  {}x{}  |  {:.1} fps  |  {:.0} kbps ({})",
                                lang.banner_peer_label(),
                                lang.sas_label(),
                                host.resolution.0,
                                host.resolution.1,
                                host.fps,
                                host.bitrate_kbps,
                                host.codec_label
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

                ui.horizontal(|ui| {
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
                    let rtt_text = ctrl
                        .rtt_ms
                        .map(|ms| format!("{ms} ms"))
                        .unwrap_or_else(|| "-- ms".into());
                    ui.label(
                        RichText::new(format!(
                            "RTT: {rtt_text}  |  {:.1} fps  |  {}x{}  |  {}  |  {}",
                            ctrl.fps,
                            ctrl.resolution.0,
                            ctrl.resolution.1,
                            ctrl.codec_label,
                            ctrl.transport_label
                        ))
                        .monospace()
                        .size(12.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                    );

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
            }
        }

        // Aspect-ratio preserving video surface + normalized input capture
        let avail = ui.available_size();
        let (canvas_rect, response) = ui.allocate_exact_size(avail, Sense::click_and_drag());
        ui.painter()
            .rect_filled(canvas_rect, Rounding::same(6.0), Color32::BLACK);

        if let Some(tex) = &self.remote_texture {
            let tex_size = tex.size_vec2();
            let img_rect = fit_rect_aspect(canvas_rect, tex_size);
            ui.painter().image(
                tex.id(),
                img_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );

            self.capture_viewer_inputs(ctx, &response, img_rect);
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
        img_rect: Rect,
    ) {
        if !response.hovered() && !response.dragged() {
            return;
        }

        let norm_from_pos = |pos: Pos2| -> Option<(f32, f32)> {
            if img_rect.width() <= 1.0 || img_rect.height() <= 1.0 {
                return None;
            }
            if !img_rect.contains(pos) {
                return None;
            }
            let x = ((pos.x - img_rect.min.x) / img_rect.width()).clamp(0.0, 1.0);
            let y = ((pos.y - img_rect.min.y) / img_rect.height()).clamp(0.0, 1.0);
            Some((x, y))
        };

        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::PointerMoved(pos) => {
                    if let Some((x, y)) = norm_from_pos(pos) {
                        let moved_enough = self
                            .last_pointer_norm
                            .map(|(lx, ly)| (x - lx).abs() > 0.0015 || (y - ly).abs() > 0.0015)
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
                    if let Some((x, y)) = norm_from_pos(pos) {
                        let btn_id = match button {
                            PointerButton::Primary => 0,
                            PointerButton::Secondary => 1,
                            PointerButton::Middle => 2,
                            _ => 0,
                        };
                        self.last_pointer_norm = Some((x, y));
                        self.engine.send_control(ControlMessage::PointerEvent {
                            action: if pressed {
                                PointerAction::Down
                            } else {
                                PointerAction::Up
                            },
                            x_norm: x,
                            y_norm: y,
                            button: btn_id,
                            delta_y: 0.0,
                        });
                    }
                }
                egui::Event::MouseWheel { delta, .. } => {
                    if delta.y.abs() > 0.01 {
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

fn fit_rect_aspect(container: Rect, content_size: Vec2) -> Rect {
    if content_size.x <= 0.0 || content_size.y <= 0.0 {
        return container;
    }
    let scale = (container.width() / content_size.x).min(container.height() / content_size.y);
    let fitted = content_size * scale;
    Rect::from_center_size(container.center(), fitted)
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

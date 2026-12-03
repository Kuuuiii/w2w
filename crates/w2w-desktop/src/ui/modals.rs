//! Top-level persistent chrome & security modals:
//! - Non-hideable red Active Sharing Banner (anti-fraud safety redline)
//! - Top Navigation Bar with Streamer Privacy Mask toggle & Language switcher
//! - Mandatory 4-Digit SAS Local Confirmation Modal

use eframe::egui::{self, Color32, FontId, Margin, RichText, Rounding, Stroke, Vec2};

use super::app::{ActiveTab, W2wDesktopApp};
use super::theme::{badge, looks_like_ip_or_endpoint, mask_ip_or_endpoint, tab_button};
use crate::i18n::Language;
use crate::session::{ControllerSnapshot, HostPhase, HostSnapshot, NetworkSnapshot};

impl W2wDesktopApp {
    /// 1. NON-HIDEABLE PERSISTENT RED STATUS BAR WHILE HOSTING/SHARING SCREEN
    pub(crate) fn render_active_sharing_banner(
        &mut self,
        ctx: &egui::Context,
        host: &HostSnapshot,
    ) {
        if host.phase != HostPhase::Sharing {
            return;
        }
        let lang = self.lang;
        let s = lang.strings();

        egui::TopBottomPanel::top("w2w_active_sharing_banner")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(185, 28, 28))
                    .inner_margin(Margin::symmetric(14.0, 8.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(s.banner_sharing_active)
                            .strong()
                            .color(Color32::WHITE)
                            .size(14.0),
                    );
                    if !host.is_encrypted {
                        badge(ui, s.badge_unencrypted, Color32::from_rgb(217, 119, 6));
                    }
                    ui.separator();
                    let raw_peer = host
                        .active_peer_name
                        .as_deref()
                        .unwrap_or(s.remote_controller_fallback);
                    let peer_display = if self.privacy_mask && looks_like_ip_or_endpoint(raw_peer) {
                        mask_ip_or_endpoint(raw_peer)
                    } else {
                        raw_peer.to_string()
                    };
                    let sas = host.active_sas_code.as_deref().unwrap_or("----");
                    let mode_tag = lang.gaming_mode_badge(host.gaming_mode);
                    let link_tag = if host.udp_active { "UDP" } else { "TCP" };
                    let audio_tag = if host.audio_active {
                        format!(" · {}", s.audio_badge)
                    } else {
                        String::new()
                    };
                    let mbps = host.bitrate_kbps / 1000.0;
                    let loss_pct = host.loss_permille as f32 / 10.0;
                    ui.label(
                        RichText::new(format!(
                            "{}: {peer_display}  |  {}: {sas}  |  {mode_tag} · {link_tag}{audio_tag} · {}  |  {}x{} @ {:.1} fps  |  {:.1} Mbps  |  Loss {:.1}% ({})",
                            s.banner_peer_label,
                            s.sas_label,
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
                            RichText::new(s.btn_disconnect)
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

    /// 2. TOP NAVIGATION BAR (tabs, Streamer Privacy Mode toggle, language switcher)
    pub(crate) fn render_top_nav_bar(
        &mut self,
        ctx: &egui::Context,
        net: &NetworkSnapshot,
        ctrl: &ControllerSnapshot,
        is_connected: bool,
    ) {
        let lang = self.lang;
        let s = lang.strings();

        let nav_margin = if self.active_tab == ActiveTab::Viewer && is_connected {
            Margin::symmetric(10.0, 5.0)
        } else {
            Margin::symmetric(14.0, 10.0)
        };
        egui::TopBottomPanel::top("w2w_nav_bar")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(20, 24, 32))
                    .inner_margin(nav_margin)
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
                        RichText::new(s.app_subtitle)
                            .size(13.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add_space(14.0);

                    tab_button(ui, &mut self.active_tab, ActiveTab::Connect, s.tab_connect);
                    tab_button(ui, &mut self.active_tab, ActiveTab::Host, s.tab_host);
                    let viewer_label = if is_connected {
                        let display_name =
                            if self.privacy_mask && looks_like_ip_or_endpoint(&ctrl.remote_name) {
                                mask_ip_or_endpoint(&ctrl.remote_name)
                            } else {
                                ctrl.remote_name.clone()
                            };
                        lang.tab_viewer_with_name(&display_name)
                    } else {
                        s.tab_viewer.into()
                    };
                    tab_button(ui, &mut self.active_tab, ActiveTab::Viewer, &viewer_label);
                    tab_button(ui, &mut self.active_tab, ActiveTab::Logs, s.tab_logs);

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
                            self.save_preferences();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                                self.lang.window_title().to_string(),
                            ));
                        }

                        ui.add_space(8.0);

                        // Prominent Streamer Privacy Mask Mode toggle button
                        let (priv_label, priv_fill, priv_text_color) = if self.privacy_mask {
                            (
                                s.privacy_mode_on,
                                Color32::from_rgb(180, 83, 9),
                                Color32::WHITE,
                            )
                        } else {
                            (
                                s.privacy_mode_off,
                                Color32::from_rgb(30, 38, 52),
                                Color32::from_rgb(203, 213, 225),
                            )
                        };
                        let priv_btn = egui::Button::new(
                            RichText::new(priv_label)
                                .size(12.0)
                                .strong()
                                .color(priv_text_color),
                        )
                        .fill(priv_fill)
                        .rounding(Rounding::same(6.0));
                        if ui
                            .add(priv_btn)
                            .on_hover_text(s.privacy_mode_tooltip)
                            .clicked()
                        {
                            self.toggle_privacy_mask();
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
    }

    /// 4. MANDATORY HOST LOCAL CONFIRMATION MODAL (4-DIGIT SAS VERIFICATION)
    pub(crate) fn render_incoming_approval_modal(
        &mut self,
        ctx: &egui::Context,
        host: &HostSnapshot,
    ) {
        if host.phase != HostPhase::AwaitingConfirm {
            return;
        }
        let Some(req) = &host.pending_approval else {
            return;
        };
        let s = self.lang.strings();
        let addr_display = if self.privacy_mask {
            mask_ip_or_endpoint(&req.remote_addr)
        } else {
            req.remote_addr.clone()
        };

        egui::Window::new(s.modal_incoming_title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(420.0)
            .max_width(420.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(s.modal_incoming_desc)
                        .size(14.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(10.0);

                egui::Frame::none()
                    .fill(Color32::from_rgb(26, 32, 44))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(Margin::same(12.0))
                    .show(ui, |ui| {
                        ui.label(format!("{}: {}", s.label_device, req.controller_name));
                        ui.label(format!("{}: {}", s.label_platform, req.controller_platform));
                        ui.label(format!("{}: {addr_display}", s.label_address));
                        ui.horizontal(|ui| {
                            ui.label(format!("{}: {}", s.label_channel, req.transport_label));
                            if !host.is_encrypted {
                                badge(ui, s.badge_unencrypted, Color32::from_rgb(217, 119, 6));
                            }
                        });
                        ui.add_space(10.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(s.sas_code_title)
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
                                RichText::new(s.sas_code_hint)
                                    .size(11.5)
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                        });
                    });

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    let reject_btn = egui::Button::new(
                        RichText::new(s.btn_reject).strong().color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(153, 27, 27))
                    .min_size(Vec2::new(140.0, 34.0));
                    if ui.add(reject_btn).clicked() {
                        self.engine.host_reject_pending("Rejected by host user");
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let accept_btn = egui::Button::new(
                            RichText::new(s.btn_accept_share)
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

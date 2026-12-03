//! Connect / Discover tab: Quick Direct Connect (LAN IPv4 / IPv6 / QR), Nearby LAN/Overlay
//! Auto-Discovery, Serverless Offline Code Exchange, and Network Profile & Diagnostics.
//! Fully respects Streamer Privacy Mask Mode while preserving real clipboard Copy actions.

use eframe::egui::{self, Color32, Key, RichText};

use super::app::{ActiveTab, W2wDesktopApp};
use super::theme::{
    badge, card_frame, ensure_qr_texture, mask_connect_code, mask_ip_or_endpoint,
    mask_network_summary, render_diagnostic_card, render_masked_qr_box, render_qr_box,
    subcard_frame,
};
use crate::session::{ControllerPhase, ControllerSnapshot, NetworkSnapshot, TransportMode};

impl W2wDesktopApp {
    pub(crate) fn render_connect_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        net: &NetworkSnapshot,
        ctrl: &ControllerSnapshot,
    ) {
        let lang = self.lang;
        let s = lang.strings();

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
                        let status_display = if self.privacy_mask {
                            mask_network_summary(&status_line)
                        } else {
                            status_line
                        };
                        ui.label(
                            RichText::new(status_display)
                                .strong()
                                .color(Color32::from_rgb(96, 165, 250)),
                        );
                        if !ctrl.sas_code.is_empty() {
                            ui.add_space(10.0);
                            badge(
                                ui,
                                &format!("{}: {}", s.sas_label, ctrl.sas_code),
                                Color32::from_rgb(30, 58, 138),
                            );
                        }
                        if !ctrl.is_encrypted {
                            ui.add_space(6.0);
                            badge(ui, s.badge_unencrypted, Color32::from_rgb(217, 119, 6));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(s.btn_cancel_disconnect).clicked() {
                                self.engine.disconnect_controller("user_cancelled");
                            }
                            if ctrl.phase == ControllerPhase::Connected
                                && ui.button(s.btn_open_viewer).clicked()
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
                        RichText::new(s.section_quick_direct)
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
                        ui.add_space(8.0);
                        let mut legacy_plain = self.engine.allow_legacy_plaintext();
                        if ui
                            .checkbox(&mut legacy_plain, s.allow_legacy_plaintext_toggle)
                            .on_hover_text(s.allow_legacy_plaintext_hint)
                            .changed()
                        {
                            self.engine.set_allow_legacy_plaintext(legacy_plain);
                        }
                    });
                });
                ui.add_space(8.0);

                // Sub-card 1: LAN / Overlay IPv4 Direct Connect
                subcard_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        badge(ui, "LAN", Color32::from_rgb(30, 64, 175));
                        ui.label(
                            RichText::new(s.subcard_lan_ip)
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let extra_w = if self.privacy_mask { 200.0 } else { 140.0 };
                        let input_w = (ui.available_width() - extra_w).clamp(200.0, 500.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.lan_ip_input)
                                .password(self.privacy_mask && !self.reveal_lan_input)
                                .hint_text(s.hint_lan_ip)
                                .desired_width(input_w),
                        );
                        if self.privacy_mask {
                            let toggle_lbl = if self.reveal_lan_input {
                                s.btn_hide
                            } else {
                                s.btn_show
                            };
                            if ui.small_button(toggle_lbl).clicked() {
                                self.reveal_lan_input = !self.reveal_lan_input;
                            }
                        }
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let btn = egui::Button::new(
                            RichText::new(s.btn_connect_lan)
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
                        ui.label(RichText::new(s.subcard_ipv6).strong().color(Color32::WHITE));
                        ui.add_space(6.0);
                        if net.profile.has_global_ipv6 {
                            badge(ui, s.badge_ipv6_ready, Color32::from_rgb(21, 128, 61));
                        } else {
                            badge(ui, s.badge_no_global_ipv6, Color32::from_rgb(100, 116, 139));
                        }
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let extra_w = if self.privacy_mask { 200.0 } else { 140.0 };
                        let input_w = (ui.available_width() - extra_w).clamp(200.0, 500.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.ipv6_input)
                                .password(self.privacy_mask && !self.reveal_ipv6_input)
                                .hint_text(s.hint_ipv6)
                                .desired_width(input_w),
                        );
                        if self.privacy_mask {
                            let toggle_lbl = if self.reveal_ipv6_input {
                                s.btn_hide
                            } else {
                                s.btn_show
                            };
                            if ui.small_button(toggle_lbl).clicked() {
                                self.reveal_ipv6_input = !self.reveal_ipv6_input;
                            }
                        }
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let btn = egui::Button::new(
                            RichText::new(s.btn_connect_ipv6)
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

                // Sub-card 3: One-step Connect Code Direct (w2w1:... from Android or Desktop Host)
                subcard_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        badge(ui, "w2w1", Color32::from_rgb(21, 128, 61));
                        ui.label(
                            RichText::new(s.subcard_connect_code)
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        let extra_w = if self.privacy_mask { 200.0 } else { 140.0 };
                        let input_w = (ui.available_width() - extra_w).clamp(200.0, 500.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.connect_code_input)
                                .password(self.privacy_mask && !self.reveal_connect_code_input)
                                .hint_text(s.hint_connect_code)
                                .desired_width(input_w),
                        );
                        if self.privacy_mask {
                            let toggle_lbl = if self.reveal_connect_code_input {
                                s.btn_hide
                            } else {
                                s.btn_show
                            };
                            if ui.small_button(toggle_lbl).clicked() {
                                self.reveal_connect_code_input = !self.reveal_connect_code_input;
                            }
                        }
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let btn = egui::Button::new(
                            RichText::new(s.btn_connect_code)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(21, 128, 61));
                        if (ui.add(btn).clicked() || enter_pressed)
                            && !self.connect_code_input.trim().is_empty()
                        {
                            let payload = self.connect_code_input.trim().to_string();
                            self.handle_qr_payload(&payload);
                        }
                    });
                });

                ui.add_space(8.0);

                // Sub-card 4: QR Code Direct Connect
                subcard_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        badge(ui, "QR", Color32::from_rgb(15, 118, 110));
                        ui.label(
                            RichText::new(s.subcard_qr_connect)
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        let input_w = (ui.available_width() - 320.0).clamp(200.0, 440.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.qr_file_path_input)
                                .hint_text(s.hint_qr_file)
                                .desired_width(input_w),
                        );
                        let enter_pressed =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if ui.button(s.btn_decode_qr_file).clicked() || enter_pressed {
                            let path = self.qr_file_path_input.clone();
                            self.decode_qr_file_and_connect(&path);
                        }
                        let clip_btn = egui::Button::new(
                            RichText::new(s.btn_read_qr_clipboard)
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
                    RichText::new(s.section_nearby_devices)
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);

                if net.peers.is_empty() {
                    ui.label(
                        RichText::new(s.nearby_empty_hint).color(Color32::from_rgb(148, 163, 184)),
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
                                let raw_endpoint = format!(
                                    "{}:{}",
                                    peer.source_addr.ip(),
                                    peer.beacon.signal_port
                                );
                                let endpoint_display = if self.privacy_mask {
                                    mask_ip_or_endpoint(&raw_endpoint)
                                } else {
                                    raw_endpoint
                                };
                                ui.label(
                                    RichText::new(endpoint_display)
                                        .monospace()
                                        .size(12.0)
                                        .color(Color32::from_rgb(148, 163, 184)),
                                );

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let enabled =
                                            peer.beacon.host_ready && peer.beacon.signal_port > 0;
                                        let label = if enabled {
                                            s.btn_connect
                                        } else {
                                            s.btn_host_off
                                        };
                                        if ui
                                            .add_enabled(enabled, egui::Button::new(label))
                                            .clicked()
                                        {
                                            self.engine.connect_to_peer(peer, self.transport_mode);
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
                    RichText::new(s.section_offline_exchange)
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(s.offline_exchange_desc)
                        .size(12.0)
                        .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    if ui.button(s.btn_generate_offer).clicked() {
                        self.reveal_offer_code = false;
                        self.engine.controller_generate_offline_offer();
                    }
                    if !ctrl.offline_offer_code.is_empty() {
                        if ui.button(s.btn_copy_offer).clicked() {
                            // Always copy the real unmasked Offer code!
                            ui.ctx().copy_text(ctrl.offline_offer_code.clone());
                            if self.privacy_mask {
                                self.copied_notice = Some(s.copied_hidden_notice.to_string());
                            }
                        }
                        if self.privacy_mask {
                            let toggle_lbl = if self.reveal_offer_code {
                                s.btn_hide
                            } else {
                                s.btn_show
                            };
                            if ui.small_button(toggle_lbl).clicked() {
                                self.reveal_offer_code = !self.reveal_offer_code;
                            }
                        }
                        let qr_toggle_label = if self.show_offer_qr {
                            s.btn_hide_offer_qr
                        } else {
                            s.btn_show_offer_qr
                        };
                        if ui.button(qr_toggle_label).clicked() {
                            self.show_offer_qr = !self.show_offer_qr;
                        }
                    }
                });

                if !ctrl.offline_offer_code.is_empty() {
                    ui.add_space(6.0);
                    let mut offer_ro = if self.privacy_mask && !self.reveal_offer_code {
                        mask_connect_code(&ctrl.offline_offer_code)
                    } else {
                        ctrl.offline_offer_code.clone()
                    };
                    ui.add(
                        egui::TextEdit::multiline(&mut offer_ro)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .font(egui::TextStyle::Monospace),
                    );

                    if self.show_offer_qr {
                        ui.add_space(8.0);
                        if self.privacy_mask && !self.reveal_offer_code {
                            if render_masked_qr_box(ui, s, 200.0) {
                                self.reveal_offer_code = true;
                            }
                        } else if let Some(tex) = ensure_qr_texture(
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
                ui.label(s.label_paste_answer);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.controller_answer_input)
                            .password(self.privacy_mask)
                            .hint_text("w2w1:...")
                            .desired_width(420.0),
                    );
                    let can_apply = ctrl.phase == ControllerPhase::WaitingOfflineAnswer
                        && !self.controller_answer_input.trim().is_empty();
                    if ui
                        .add_enabled(can_apply, egui::Button::new(s.btn_apply_answer))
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
                        RichText::new(s.section_network_diag)
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let probe_label = if net.stun_probing {
                            s.btn_probing_nat
                        } else {
                            s.btn_probe_nat
                        };
                        if ui
                            .add_enabled(!net.stun_probing, egui::Button::new(probe_label))
                            .clicked()
                        {
                            self.engine.trigger_stun_probe();
                        }
                        if ui.button(s.btn_refresh_interfaces).clicked() {
                            self.engine.refresh_network_interfaces();
                        }
                    });
                });
                ui.add_space(6.0);
                let raw_summary = net.profile.summary();
                let summary_display = if self.privacy_mask {
                    mask_network_summary(&raw_summary)
                } else {
                    raw_summary
                };
                ui.label(
                    RichText::new(format!("{}: {summary_display}", s.label_local_profile))
                        .monospace()
                        .size(12.5)
                        .color(Color32::from_rgb(203, 213, 225)),
                );

                ui.add_space(6.0);
                let diag = ctrl
                    .last_diagnostic
                    .as_ref()
                    .unwrap_or(&net.preflight_diagnostic);
                render_diagnostic_card(ui, diag, lang, self.privacy_mask);
            });
        });
    }
}

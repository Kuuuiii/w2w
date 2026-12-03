//! Host / Share Screen tab: on-demand hosting toggle, Video Codec, Share System Audio,
//! Gaming Mode (1080p 240Hz), localized platform notice, Host Direct Connect QR (with Streamer
//! Privacy Mask shield), Local Reachable Addresses (masked on screen, real clipboard Copy),
//! and Serverless Offline Offer -> Answer exchange.

use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke, TextureHandle, Vec2};
use w2w_core::AddressKind;

use super::app::W2wDesktopApp;
use super::theme::{
    badge, card_frame, ensure_qr_texture, mask_connect_code, mask_ip_or_endpoint,
    render_masked_qr_box, render_qr_box, subcard_frame,
};
use crate::codec::is_h264_compiled;
use crate::i18n::Strings;
use crate::platform::platform_host_notice;
use crate::session::{HostPhase, HostSnapshot, NetworkSnapshot};

impl W2wDesktopApp {
    pub(crate) fn render_host_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        net: &NetworkSnapshot,
        host: &HostSnapshot,
    ) {
        let lang = self.lang;
        let s = lang.strings();

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Host control card
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(s.section_host_title)
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if host.phase == HostPhase::Idle {
                            let start_btn = egui::Button::new(
                                RichText::new(s.btn_start_hosting)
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
                                RichText::new(s.btn_stop_hosting)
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
                ui.label(RichText::new(host_status_line).color(Color32::from_rgb(203, 213, 225)));
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    ui.label(s.label_video_codec);
                    if is_h264_compiled()
                        && ui
                            .selectable_label(self.prefer_h264, "H.264 (OpenH264)")
                            .clicked()
                    {
                        self.prefer_h264 = true;
                        self.engine.set_prefer_h264(true);
                    }
                    if ui
                        .selectable_label(!self.prefer_h264, s.codec_jpeg_fast)
                        .clicked()
                    {
                        self.prefer_h264 = false;
                        self.engine.set_prefer_h264(false);
                    }

                    ui.separator();
                    let mut audio_on = self.audio_enabled;
                    if ui.checkbox(&mut audio_on, s.audio_share_toggle).changed() {
                        self.audio_enabled = audio_on;
                        self.engine.set_audio_enabled(audio_on);
                    }
                    if host.audio_active && !host.audio_backend.is_empty() {
                        badge(
                            ui,
                            &format!("{}: {}", s.audio_badge, host.audio_backend),
                            Color32::from_rgb(14, 116, 144),
                        );
                    }

                    ui.separator();
                    let mut gaming_on = self.engine.gaming_mode();
                    if ui.checkbox(&mut gaming_on, s.gaming_mode_toggle).changed() {
                        self.engine.set_gaming_mode(gaming_on);
                    }
                    if !host.hw_pipeline_label.is_empty() {
                        badge(ui, &host.hw_pipeline_label, Color32::from_rgb(21, 128, 61));
                    }

                    ui.separator();
                    let mut legacy_plain = self.engine.allow_legacy_plaintext();
                    if ui
                        .checkbox(&mut legacy_plain, s.allow_legacy_plaintext_toggle)
                        .on_hover_text(s.allow_legacy_plaintext_hint)
                        .changed()
                    {
                        self.engine.set_allow_legacy_plaintext(legacy_plain);
                    }
                    if !host.is_encrypted {
                        badge(ui, s.badge_unencrypted, Color32::from_rgb(217, 119, 6));
                    }
                });

                if let Some(notice_kind) = platform_host_notice() {
                    let notice = lang.localized_host_notice(notice_kind);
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
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(s.section_host_qr_and_addrs)
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    );
                    if let Some(notice) = &self.copied_notice {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(notice)
                                    .size(12.0)
                                    .color(Color32::from_rgb(134, 239, 172)),
                            );
                        });
                    }
                });
                ui.add_space(10.0);

                let host_qr_tex =
                    if host.phase != HostPhase::Idle && !host.host_direct_qr_code.is_empty() {
                        ensure_qr_texture(
                            ctx,
                            &mut self.host_qr_cache,
                            "w2w_host_direct_qr_tex",
                            &host.host_direct_qr_code,
                        )
                    } else {
                        None
                    };

                let wide = ui.available_width() >= 700.0;
                if wide {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(276.0, 0.0),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                render_host_qr_column(
                                    ui,
                                    s,
                                    host,
                                    host_qr_tex.as_ref(),
                                    self.privacy_mask,
                                    &mut self.reveal_host_qr,
                                    &mut self.copied_notice,
                                );
                            },
                        );
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            render_host_addresses_column(
                                ui,
                                s,
                                net,
                                host.listen_port,
                                self.privacy_mask,
                                &mut self.copied_notice,
                            );
                        });
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        render_host_qr_column(
                            ui,
                            s,
                            host,
                            host_qr_tex.as_ref(),
                            self.privacy_mask,
                            &mut self.reveal_host_qr,
                            &mut self.copied_notice,
                        );
                    });
                    ui.add_space(12.0);
                    render_host_addresses_column(
                        ui,
                        s,
                        net,
                        host.listen_port,
                        self.privacy_mask,
                        &mut self.copied_notice,
                    );
                }
            });

            ui.add_space(10.0);

            // Offline Offer -> Answer card for Host
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new(s.section_host_offline_offer)
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);
                ui.label(s.label_paste_offer);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.host_offer_input)
                            .password(self.privacy_mask)
                            .hint_text("w2w1:...")
                            .desired_width(420.0),
                    );
                    if ui.button(s.btn_generate_answer).clicked()
                        && !self.host_offer_input.trim().is_empty()
                    {
                        self.reveal_answer_code = false;
                        let code = self.host_offer_input.trim().to_string();
                        self.engine.host_import_offline_offer(code);
                    }
                });

                if !host.offline_answer_code.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(s.label_send_answer_back);
                        if ui.button(s.btn_copy_answer).clicked() {
                            // Always copy real unmasked Answer code!
                            ui.ctx().copy_text(host.offline_answer_code.clone());
                            if self.privacy_mask {
                                self.copied_notice = Some(s.copied_hidden_notice.to_string());
                            }
                        }
                        if self.privacy_mask {
                            let toggle_lbl = if self.reveal_answer_code {
                                s.btn_hide
                            } else {
                                s.btn_show
                            };
                            if ui.small_button(toggle_lbl).clicked() {
                                self.reveal_answer_code = !self.reveal_answer_code;
                            }
                        }
                    });
                    let mut ans_ro = if self.privacy_mask && !self.reveal_answer_code {
                        mask_connect_code(&host.offline_answer_code)
                    } else {
                        host.offline_answer_code.clone()
                    };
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
}

#[allow(clippy::too_many_arguments)]
fn render_host_qr_column(
    ui: &mut egui::Ui,
    s: &Strings,
    host: &HostSnapshot,
    qr_tex: Option<&TextureHandle>,
    privacy_mask: bool,
    reveal_host_qr: &mut bool,
    copied_notice: &mut Option<String>,
) {
    ui.label(
        RichText::new(s.host_qr_title)
            .strong()
            .size(13.5)
            .color(Color32::WHITE),
    );
    ui.add_space(8.0);

    if let Some(tex) = qr_tex {
        if privacy_mask && !*reveal_host_qr {
            if render_masked_qr_box(ui, s, 240.0) {
                *reveal_host_qr = true;
            }
        } else {
            render_qr_box(ui, tex, 240.0);
            if privacy_mask {
                ui.add_space(4.0);
                if ui.small_button(s.btn_hide_qr).clicked() {
                    *reveal_host_qr = false;
                }
            }
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(s.host_qr_scan_hint)
                .size(11.5)
                .color(Color32::from_rgb(148, 163, 184)),
        );
        ui.add_space(6.0);
        if ui.button(s.btn_copy_qr_code).clicked() {
            // Always copy the real unmasked w2w1: QR payload to clipboard!
            ui.ctx().copy_text(host.host_direct_qr_code.clone());
            if privacy_mask {
                *copied_notice = Some(s.copied_hidden_notice.to_string());
            }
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
                        RichText::new(s.host_qr_idle_hint)
                            .size(12.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                });
            });
    }
}

fn render_host_addresses_column(
    ui: &mut egui::Ui,
    s: &Strings,
    net: &NetworkSnapshot,
    port: u16,
    privacy_mask: bool,
    copied_notice: &mut Option<String>,
) {
    ui.label(
        RichText::new(s.section_local_addresses)
            .strong()
            .size(13.5)
            .color(Color32::WHITE),
    );
    ui.add_space(6.0);

    let groups = [
        (
            AddressKind::LanPrivate,
            s.addr_group_lan,
            "LAN",
            Color32::from_rgb(30, 64, 175),
        ),
        (
            AddressKind::GlobalIpv6,
            s.addr_group_ipv6,
            "IPv6",
            Color32::from_rgb(109, 40, 217),
        ),
        (
            AddressKind::Overlay,
            s.addr_group_overlay,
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
                    let real_addr_text = if port > 0 {
                        if iface.ip.is_ipv6() {
                            format!("[{}]:{}", iface.ip, port)
                        } else {
                            format!("{}:{}", iface.ip, port)
                        }
                    } else {
                        iface.ip.to_string()
                    };
                    let display_addr = if privacy_mask {
                        mask_ip_or_endpoint(&real_addr_text)
                    } else {
                        real_addr_text.clone()
                    };
                    ui.label(
                        RichText::new(format!("{display_addr}  ({})", iface.name))
                            .monospace()
                            .size(12.5),
                    );
                    if ui.small_button(s.btn_copy).clicked() {
                        // Always copy the real unmasked IP address to clipboard!
                        ui.ctx().copy_text(real_addr_text);
                        if privacy_mask {
                            *copied_notice = Some(s.copied_hidden_notice.to_string());
                        }
                    }
                });
            }
        });
        ui.add_space(6.0);
    }

    if !shown_any {
        ui.label(RichText::new(s.no_active_interface).color(Color32::from_rgb(148, 163, 184)));
    }
}

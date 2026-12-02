//! Diagnostic Logs tab: level filtering, search, auto-scroll, clipboard export, log folder
//! shortcut, and automatic IP/code redaction on screen when Streamer Privacy Mask Mode is active.

use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke};

use super::app::W2wDesktopApp;
use super::theme::{card_frame, mask_network_summary, render_log_level_button};
use crate::logger::{
    clear_logs, export_logs_text, log_file_path, open_log_directory, snapshot_logs, LogEntry,
    LogLevel,
};

impl W2wDesktopApp {
    pub(crate) fn render_logs_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let lang = self.lang;
        let s = lang.strings();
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
                    RichText::new(s.section_logs_title)
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.separator();

                render_log_level_button(
                    ui,
                    &mut self.log_level_filter,
                    None,
                    s.log_filter_all,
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
                        .hint_text(s.log_search_hint)
                        .desired_width(180.0),
                );

                ui.checkbox(&mut self.log_auto_scroll, s.log_auto_scroll);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(s.btn_clear_logs).clicked() {
                        clear_logs();
                        self.log_notice = None;
                    }
                    if ui.button(s.btn_open_log_folder).clicked() {
                        match open_log_directory() {
                            Ok(()) => self.log_notice = None,
                            Err(err) => self.log_notice = Some(err),
                        }
                    }
                    if ui.button(s.btn_copy_logs).clicked() {
                        let exported =
                            export_logs_text(self.log_level_filter, &self.log_search_query);
                        ctx.copy_text(exported);
                        self.log_notice = Some(s.logs_copied_notice.to_string());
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
                        RichText::new(format!("{}: {}", s.logs_file_label, path.display()))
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
                                RichText::new(s.logs_empty_hint)
                                    .color(Color32::from_rgb(148, 163, 184)),
                            );
                        } else {
                            for entry in &filtered {
                                let level_color = match entry.level {
                                    LogLevel::Info => Color32::from_rgb(56, 189, 248),
                                    LogLevel::Warn => Color32::from_rgb(251, 191, 36),
                                    LogLevel::Error => Color32::from_rgb(248, 113, 113),
                                };
                                let msg_display = if self.privacy_mask {
                                    mask_network_summary(&entry.message)
                                } else {
                                    entry.message.clone()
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
                                        RichText::new(msg_display)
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
}

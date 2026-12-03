//! Remote Viewer tab: compact single-row HUD bar, cross-platform egui fullscreen immersive mode
//! with top-edge draggable micro-handle & auto-hiding floating HUD, cursor-anchored zoom,
//! Real-Time Audio ON/Mute button, Gaming Mode toggle + Windows D3D11 240Hz fullscreen launcher,
//! Fit/Fill/Rotate/Zoom controls, GPU UV mesh rendering with `DisplayInfo.content_*` cropping,
//! overflow pan indicators, and pixel-exact inverse pointer & keyboard capture.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, ColorImage, FontId, Key, Margin, MouseWheelUnit, PointerButton, Pos2, Rect,
    RichText, Rounding, Sense, Stroke, TextureOptions, Vec2,
};
use w2w_proto::{AndroidNavButton, ControlMessage, Platform, PointerAction};

use super::app::{ActiveTab, W2wDesktopApp};
use super::theme::{badge, looks_like_ip_or_endpoint, mask_ip_or_endpoint};
use super::viewport::{
    fullscreen_handle_rect, match_viewer_local_hotkey, should_suppress_remote_pointer,
    ViewerLocalHotkey, ViewportScaleMode, ViewportTransform, FULLSCREEN_HANDLE_HOVER_OPEN_MS,
    FULLSCREEN_HUD_LEAVE_CLOSE_MS, FULL_CONTENT_RECT,
};
#[cfg(target_os = "windows")]
use crate::logger::log_error;
#[cfg(target_os = "macos")]
use crate::platform::MOD_META;
use crate::platform::{MOD_ALT, MOD_CTRL, MOD_SHIFT};
use crate::session::{ControllerPhase, ControllerSnapshot};

impl W2wDesktopApp {
    pub(crate) fn render_viewer_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        ctrl: &ControllerSnapshot,
    ) {
        let lang = self.lang;
        let s = lang.strings();

        if ctrl.phase != ControllerPhase::Connected {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(s.viewer_no_session)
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
                    if ui.button(s.btn_go_to_connect).clicked() {
                        self.active_tab = ActiveTab::Connect;
                    }
                });
            });
            return;
        }

        // Process local viewer hotkeys (Ctrl+Alt+Shift+F / H / 0) before rendering so transitions
        // take effect immediately even while waiting for the first video keyframe.
        if !ctx.wants_keyboard_input() {
            let local_hotkeys: Vec<ViewerLocalHotkey> = ctx.input(|i| {
                i.events
                    .iter()
                    .filter_map(|ev| match ev {
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => match_viewer_local_hotkey(*key, *modifiers),
                        _ => None,
                    })
                    .collect()
            });
            for hk in local_hotkeys {
                match hk {
                    ViewerLocalHotkey::ToggleFullscreen => {
                        self.set_viewer_fullscreen(ctx, !self.viewer_fullscreen);
                    }
                    ViewerLocalHotkey::ToggleHud => {
                        if self.viewer_fullscreen {
                            if self.viewer_hud_open || self.viewer_hud_pinned {
                                self.viewer_hud_open = false;
                                self.viewer_hud_pinned = false;
                                self.viewer_hud_leave_since = None;
                            } else {
                                self.viewer_hud_open = true;
                                self.viewer_handle_hover_since = None;
                                self.viewer_hud_leave_since = None;
                            }
                        }
                    }
                    ViewerLocalHotkey::ResetZoom => {
                        self.viewport_zoom = 1.0;
                        self.viewport_pan = Vec2::ZERO;
                        self.viewport_scale_mode = ViewportScaleMode::Fit;
                    }
                }
            }
        }

        // Zero spacing between optional docked toolbar and full-bleed video canvas.
        ui.spacing_mut().item_spacing = Vec2::ZERO;

        // Compact single-row viewer toolbar (hidden in immersive fullscreen; replaced by floating HUD)
        if !self.viewer_fullscreen {
            egui::Frame::none()
                .fill(Color32::from_rgb(20, 25, 36))
                .inner_margin(Margin::symmetric(10.0, 4.0))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(35, 43, 58)))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    self.render_viewer_toolbar_contents(ctx, ui, ctrl, false);
                });
        }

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
            .rect_filled(canvas_rect, Rounding::ZERO, Color32::BLACK);

        // Render floating fullscreen micro-handle or expanded HUD BEFORE input capture so exact
        // occlusion rect is known on the same frame with zero lag.
        let hud_rect = if self.viewer_fullscreen {
            self.render_fullscreen_floating_hud(ctx, ctrl, canvas_rect)
        } else {
            None
        };

        if let Some(tex) = &self.remote_texture {
            let tex_size = tex.size_vec2();
            let remote_rot = ctrl
                .remote_display_info
                .map(|d| d.rotation_deg)
                .unwrap_or(self.last_frame_rotation_deg);
            let content_rect = ctrl
                .remote_display_info
                .map(|d| {
                    [
                        d.content_left,
                        d.content_top,
                        d.content_right,
                        d.content_bottom,
                    ]
                })
                .unwrap_or(FULL_CONTENT_RECT);
            let total_rot = (remote_rot + self.viewport_user_rotation_deg) % 360;

            let transform = ViewportTransform {
                canvas_rect,
                video_size: tex_size,
                content_rect,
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

            // Paint subtle edge indicators whenever Fill or Zoom clips content outside canvas_rect
            if transform.can_pan() {
                paint_pan_indicators(ui.painter(), &transform);
            }

            self.capture_viewer_inputs(ctx, &response, &transform, hud_rect);
        } else {
            ui.painter().text(
                canvas_rect.center(),
                egui::Align2::CENTER_CENTER,
                s.viewer_waiting_keyframe,
                FontId::proportional(16.0),
                Color32::from_rgb(148, 163, 184),
            );
        }
    }

    fn render_fullscreen_floating_hud(
        &mut self,
        ctx: &egui::Context,
        ctrl: &ControllerSnapshot,
        canvas_rect: Rect,
    ) -> Option<Rect> {
        let now = Instant::now();
        let pointer_pos = ctx.input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()));
        let any_popup = ctx.memory(|m| m.any_popup_open());

        if self.viewer_hud_open || self.viewer_hud_pinned {
            let area_resp = egui::Area::new(egui::Id::new("w2w_viewer_fullscreen_hud"))
                .order(egui::Order::Foreground)
                .movable(false)
                .pivot(egui::Align2::CENTER_TOP)
                .fixed_pos(Pos2::new(canvas_rect.center().x, canvas_rect.min.y + 6.0))
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(Color32::from_rgba_unmultiplied(15, 20, 30, 234))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 68, 92)))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(10.0, 5.0))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                            self.render_viewer_toolbar_contents(ctx, ui, ctrl, true);
                        });
                });
            let hud_rect = area_resp.response.rect;

            if !self.viewer_hud_pinned && !any_popup {
                let inside_hud = pointer_pos.is_some_and(|p| hud_rect.expand(4.0).contains(p));
                if inside_hud {
                    self.viewer_hud_leave_since = None;
                } else {
                    let since = *self.viewer_hud_leave_since.get_or_insert(now);
                    if now.duration_since(since)
                        >= Duration::from_millis(FULLSCREEN_HUD_LEAVE_CLOSE_MS)
                    {
                        self.viewer_hud_open = false;
                        self.viewer_hud_leave_since = None;
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(40));
                    }
                }
            } else {
                self.viewer_hud_leave_since = None;
            }
            return Some(hud_rect);
        }

        let handle_rect = fullscreen_handle_rect(canvas_rect, self.viewer_handle_x_ratio);
        let area_resp = egui::Area::new(egui::Id::new("w2w_viewer_fullscreen_handle"))
            .order(egui::Order::Foreground)
            .movable(false)
            .fixed_pos(handle_rect.min)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let (rect, resp) =
                    ui.allocate_exact_size(handle_rect.size(), Sense::click_and_drag());
                let hovered = resp.hovered() || pointer_pos.is_some_and(|p| rect.contains(p));
                let fill = if hovered || resp.dragged() {
                    Color32::from_rgba_unmultiplied(226, 232, 240, 215)
                } else {
                    Color32::from_rgba_unmultiplied(148, 163, 184, 135)
                };
                let stroke = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(15, 23, 42, 180));
                ui.painter()
                    .rect(rect, Rounding::same(rect.height() * 0.5), fill, stroke);

                if resp.dragged() {
                    let dx = ctx.input(|i| i.pointer.delta().x);
                    if canvas_rect.width() > 1.0 && dx.abs() > 0.0 {
                        self.viewer_handle_x_ratio = (self.viewer_handle_x_ratio
                            + dx / canvas_rect.width())
                        .clamp(0.05, 0.95);
                    }
                    self.viewer_handle_hover_since = None;
                } else if resp.clicked() {
                    self.viewer_hud_open = true;
                    self.viewer_handle_hover_since = None;
                    self.viewer_hud_leave_since = None;
                } else if hovered && self.active_drag_buttons == 0 {
                    let since = *self.viewer_handle_hover_since.get_or_insert(now);
                    if now.duration_since(since)
                        >= Duration::from_millis(FULLSCREEN_HANDLE_HOVER_OPEN_MS)
                    {
                        self.viewer_hud_open = true;
                        self.viewer_handle_hover_since = None;
                        self.viewer_hud_leave_since = None;
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(30));
                    }
                } else {
                    self.viewer_handle_hover_since = None;
                }
                rect
            });
        Some(area_resp.inner)
    }

    fn render_viewer_toolbar_contents(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        ctrl: &ControllerSnapshot,
        floating_fullscreen: bool,
    ) {
        let lang = self.lang;
        let s = lang.strings();

        ui.horizontal(|ui| {
            let remote_label =
                if self.privacy_mask && looks_like_ip_or_endpoint(&ctrl.remote_name) {
                    mask_ip_or_endpoint(&ctrl.remote_name)
                } else {
                    ctrl.remote_name.clone()
                };
            ui.label(
                RichText::new(remote_label)
                    .strong()
                    .size(12.5)
                    .color(Color32::WHITE),
            );
            if let Some(p) = ctrl.remote_platform {
                badge(ui, p.as_str(), Color32::from_rgb(51, 65, 85));
            }
            if !ctrl.is_encrypted {
                badge(ui, s.badge_unencrypted, Color32::from_rgb(217, 119, 6));
            }

            // Compact telemetry badge with full metrics on hover
            let mode_tag = lang.gaming_mode_badge(ctrl.gaming_mode);
            let link_tag = if ctrl.udp_active { "UDP" } else { "TCP" };
            let rtt_short = ctrl
                .rtt_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_else(|| "--ms".into());
            let codec_txt = if ctrl.codec_label.is_empty() {
                "--"
            } else {
                ctrl.codec_label.as_str()
            };
            let mbps = ctrl.bitrate_kbps / 1000.0;
            let loss_pct = ctrl.loss_permille as f32 / 10.0;
            let compact_telemetry = format!("{link_tag} · {:.0} FPS · {rtt_short}", ctrl.fps);
            let full_telemetry = format!(
                "{mode_tag} · {link_tag} · {codec_txt} · {:.1} FPS · RTT {rtt_short} · {:.1} Mbps · Loss {:.1}% · {}x{}",
                ctrl.fps, mbps, loss_pct, ctrl.resolution.0, ctrl.resolution.1
            );
            let pill_resp = egui::Frame::none()
                .fill(Color32::from_rgb(15, 23, 42))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(51, 65, 85)))
                .rounding(Rounding::same(10.0))
                .inner_margin(Margin::symmetric(8.0, 2.0))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(compact_telemetry)
                            .monospace()
                            .size(11.0)
                            .color(Color32::from_rgb(186, 230, 253)),
                    );
                })
                .response;
            pill_resp.on_hover_text(full_telemetry);

            ui.separator();

            // Real-Time Audio ON / Mute button
            let (audio_lbl, audio_fill) = if self.audio_enabled {
                (
                    format!("🔊 {}", s.audio_on),
                    Color32::from_rgb(14, 116, 144),
                )
            } else {
                (
                    format!("🔇 {}", s.audio_muted),
                    Color32::from_rgb(71, 85, 105),
                )
            };
            let audio_btn = egui::Button::new(
                RichText::new(audio_lbl)
                    .size(11.0)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(audio_fill);
            if ui.add(audio_btn).clicked() {
                self.audio_enabled = !self.audio_enabled;
                self.engine.set_audio_enabled(self.audio_enabled);
            }

            ui.separator();

            // Primary viewport controls: Fit / Fill, Zoom - / + / Reset
            if ui
                .selectable_label(
                    self.viewport_scale_mode == ViewportScaleMode::Fit,
                    s.viewer_mode_fit,
                )
                .clicked()
            {
                self.viewport_scale_mode = ViewportScaleMode::Fit;
                self.viewport_pan = Vec2::ZERO;
            }
            let fill_resp = ui.selectable_label(
                self.viewport_scale_mode == ViewportScaleMode::Fill,
                s.viewer_mode_fill,
            );
            if fill_resp.clicked() {
                self.viewport_scale_mode = ViewportScaleMode::Fill;
            }
            fill_resp.on_hover_text(s.viewer_pan_hint);

            if ui.small_button("−").clicked() {
                self.viewport_zoom = (self.viewport_zoom - 0.25).clamp(1.0, 4.0);
                if self.viewport_zoom <= 1.0 && self.viewport_scale_mode == ViewportScaleMode::Fit {
                    self.viewport_pan = Vec2::ZERO;
                }
            }
            ui.label(
                RichText::new(format!("{:.1}×", self.viewport_zoom))
                    .monospace()
                    .size(11.0)
                    .color(Color32::from_rgb(203, 213, 225)),
            );
            if ui.small_button("+").clicked() {
                self.viewport_zoom = (self.viewport_zoom + 0.25).clamp(1.0, 4.0);
            }
            if (self.viewport_zoom > 1.001
                || self.viewport_pan.length_sq() > 0.1
                || self.viewport_user_rotation_deg != 0
                || self.viewport_scale_mode != ViewportScaleMode::Fit)
                && ui.small_button(s.viewer_zoom_reset).clicked()
            {
                self.viewport_zoom = 1.0;
                self.viewport_pan = Vec2::ZERO;
                self.viewport_user_rotation_deg = 0;
                self.viewport_scale_mode = ViewportScaleMode::Fit;
            }

            ui.separator();

            // Cross-platform egui Fullscreen toggle (+ Pin toggle when in floating fullscreen HUD)
            if floating_fullscreen {
                let (pin_lbl, pin_fill) = if self.viewer_hud_pinned {
                    (s.viewer_hud_pinned, Color32::from_rgb(37, 99, 235))
                } else {
                    (s.viewer_hud_pin, Color32::from_rgb(51, 65, 85))
                };
                let pin_btn = egui::Button::new(
                    RichText::new(pin_lbl)
                        .size(11.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(pin_fill);
                if ui.add(pin_btn).clicked() {
                    self.viewer_hud_pinned = !self.viewer_hud_pinned;
                    if self.viewer_hud_pinned {
                        self.viewer_hud_open = true;
                        self.viewer_hud_leave_since = None;
                    }
                }
            }

            let fs_lbl = if self.viewer_fullscreen {
                s.btn_viewer_exit_fullscreen
            } else {
                s.btn_viewer_fullscreen
            };
            let fs_btn = egui::Button::new(
                RichText::new(fs_lbl)
                    .size(11.0)
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(Color32::from_rgb(30, 58, 138));
            if ui
                .add(fs_btn)
                .on_hover_text(s.viewer_fullscreen_hint)
                .clicked()
            {
                self.set_viewer_fullscreen(ctx, !self.viewer_fullscreen);
            }

            // Expose compact one-click D3D11 zero-copy 240Hz viewer toggle directly on the Windows toolbar
            // (also retained inside the `More ▾` menu below for discoverability).
            #[cfg(target_os = "windows")]
            {
                let (d3d_lbl, d3d_fill, d3d_tip) = if ctrl.d3d11_viewer_active {
                    (
                        "⚡ D3D11 ●",
                        Color32::from_rgb(22, 163, 74),
                        s.btn_close_d3d11,
                    )
                } else {
                    (
                        "⚡ D3D11",
                        Color32::from_rgb(124, 58, 237),
                        s.pointer_lock_hint,
                    )
                };
                let d3d_btn = egui::Button::new(
                    RichText::new(d3d_lbl)
                        .size(11.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(d3d_fill);
                if ui.add(d3d_btn).on_hover_text(d3d_tip).clicked() {
                    if ctrl.d3d11_viewer_active {
                        self.engine.close_d3d11_gaming_viewer();
                    } else {
                        if !self.engine.gaming_mode() {
                            self.engine.set_gaming_mode(true);
                        }
                        if let Err(err) = self.engine.open_d3d11_gaming_viewer() {
                            log_error("gpu_win", format!("Open D3D11 viewer failed: {err}"));
                        }
                    }
                }
            }

            // Secondary actions folded into a compact dropdown menu so the top bar never wraps
            let is_android = ctrl.remote_platform == Some(Platform::Android)
                || self.show_android_nav_override;
            ui.menu_button(s.viewer_more, |ui| {
                let rot_label = if self.viewport_user_rotation_deg == 0 {
                    s.viewer_rotate_90.to_string()
                } else {
                    format!(
                        "{} ({}°)",
                        s.viewer_rotate_90, self.viewport_user_rotation_deg
                    )
                };
                if ui.button(rot_label).clicked() {
                    self.viewport_user_rotation_deg = (self.viewport_user_rotation_deg + 90) % 360;
                    ui.close_menu();
                }

                ui.separator();

                let mut gaming_on = self.engine.gaming_mode();
                if ui.checkbox(&mut gaming_on, s.gaming_mode_toggle).changed() {
                    self.engine.set_gaming_mode(gaming_on);
                }

                #[cfg(target_os = "windows")]
                {
                    if ctrl.d3d11_viewer_active {
                        if ui.button(s.btn_close_d3d11).clicked() {
                            self.engine.close_d3d11_gaming_viewer();
                            ui.close_menu();
                        }
                    } else {
                        let d3d_resp = ui
                            .button(s.btn_fullscreen_d3d11)
                            .on_hover_text(s.pointer_lock_hint);
                        if d3d_resp.clicked() {
                            if !self.engine.gaming_mode() {
                                self.engine.set_gaming_mode(true);
                            }
                            if let Err(err) = self.engine.open_d3d11_gaming_viewer() {
                                log_error("gpu_win", format!("Open D3D11 viewer failed: {err}"));
                            }
                            ui.close_menu();
                        }
                    }
                    ui.label(
                        RichText::new(s.pointer_lock_hint)
                            .size(10.5)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                }

                ui.separator();

                if ui.button("Esc").clicked() {
                    self.send_key_tap(0x1B, 0);
                    ui.close_menu();
                }
                if ui.button("Ctrl+Alt+Del").clicked() {
                    self.send_key_tap(0x2E, MOD_CTRL | MOD_ALT);
                    ui.close_menu();
                }
                if ui.button("Win").clicked() {
                    self.send_key_tap(0x5B, 0);
                    ui.close_menu();
                }

                ui.separator();

                if is_android {
                    if ui.button(s.nav_back).clicked() {
                        self.engine.send_control(ControlMessage::AndroidNavAction {
                            action: AndroidNavButton::Back,
                        });
                        ui.close_menu();
                    }
                    if ui.button(s.nav_home).clicked() {
                        self.engine.send_control(ControlMessage::AndroidNavAction {
                            action: AndroidNavButton::Home,
                        });
                        ui.close_menu();
                    }
                    if ui.button(s.nav_recents).clicked() {
                        self.engine.send_control(ControlMessage::AndroidNavAction {
                            action: AndroidNavButton::Recents,
                        });
                        ui.close_menu();
                    }
                    if ui.button(s.nav_notifications).clicked() {
                        self.engine.send_control(ControlMessage::AndroidNavAction {
                            action: AndroidNavButton::Notifications,
                        });
                        ui.close_menu();
                    }
                } else if ui.button(s.btn_android_nav).clicked() {
                    self.show_android_nav_override = true;
                }
            });

            let mut render_disconnect = |ui: &mut egui::Ui| {
                let disc_btn = egui::Button::new(
                    RichText::new(s.btn_disconnect)
                        .size(11.5)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(Color32::from_rgb(185, 28, 28));
                if ui.add(disc_btn).clicked() {
                    self.active_drag_buttons = 0;
                    self.set_viewer_fullscreen(ctx, false);
                    self.engine.disconnect_controller("user_disconnected");
                    self.active_tab = ActiveTab::Connect;
                }
            };

            if floating_fullscreen {
                ui.separator();
                render_disconnect(ui);
            } else {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    render_disconnect(ui);
                });
            }
        });
    }

    fn capture_viewer_inputs(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        transform: &ViewportTransform,
        hud_rect: Option<Rect>,
    ) {
        let pointer_pos = ctx.input(|i| i.pointer.hover_pos().or(i.pointer.latest_pos()));
        let popup_open = ctx.memory(|m| m.any_popup_open());
        let suppress_pointer = should_suppress_remote_pointer(
            pointer_pos,
            hud_rect,
            popup_open,
            self.active_drag_buttons,
        );
        let pointer_active = !suppress_pointer
            && (self.active_drag_buttons != 0 || response.hovered() || response.dragged());

        // Allow Alt+Drag to pan locally whenever rendered quad overflows canvas_rect
        // (both Zoom > 1.0x AND Fill mode at zoom == 1.0x) without injecting remote clicks.
        let alt_held = ctx.input(|i| i.modifiers.alt);
        if !suppress_pointer && alt_held && transform.can_pan() && response.dragged() {
            let delta = ctx.input(|i| i.pointer.delta());
            if delta.length_sq() > 0.0 {
                let mut next = *transform;
                next.pan = self.viewport_pan + delta;
                self.viewport_pan = next.clamped_pan();
            }
            return;
        }

        let forward_keyboard = !ctx.wants_keyboard_input();
        if !pointer_active && !forward_keyboard {
            return;
        }

        let mut cur_tf = *transform;
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::PointerMoved(pos) if pointer_active => {
                    let is_dragging = self.active_drag_buttons != 0;
                    if !is_dragging && hud_rect.is_some_and(|r| r.contains(pos)) {
                        continue;
                    }
                    if let Some((x, y)) = cur_tf.screen_to_video_norm(pos, is_dragging) {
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
                } if pointer_active || (!pressed && self.active_drag_buttons != 0) => {
                    let (btn_id, btn_mask) = match button {
                        PointerButton::Primary => (0u8, 1u8 << 0),
                        PointerButton::Secondary => (1u8, 1u8 << 1),
                        PointerButton::Middle => (2u8, 1u8 << 2),
                        _ => (0u8, 1u8 << 0),
                    };

                    if pressed {
                        if popup_open || hud_rect.is_some_and(|r| r.contains(pos)) {
                            continue;
                        }
                        if let Some((x, y)) = cur_tf.screen_to_video_norm(pos, false) {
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
                        self.active_drag_buttons &= !btn_mask;
                        if let Some((x, y)) = cur_tf.screen_to_video_norm(pos, true) {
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
                egui::Event::Zoom(zoom_delta) if pointer_active => {
                    if response.hovered()
                        && zoom_delta.is_finite()
                        && (zoom_delta - 1.0).abs() > 1e-4
                    {
                        let anchor = pointer_pos.unwrap_or(cur_tf.canvas_rect.center());
                        let (new_zoom, new_pan) =
                            cur_tf.zoom_around_point(anchor, cur_tf.zoom * zoom_delta);
                        self.viewport_zoom = new_zoom;
                        self.viewport_pan = new_pan;
                        cur_tf.zoom = new_zoom;
                        cur_tf.pan = new_pan;
                    }
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if pointer_active => {
                    if modifiers.ctrl && modifiers.alt && modifiers.shift {
                        if delta.y.abs() > 1e-4 {
                            let factor = match unit {
                                MouseWheelUnit::Line => 1.15_f32.powf(delta.y.clamp(-6.0, 6.0)),
                                MouseWheelUnit::Page => 1.25_f32.powf(delta.y.clamp(-4.0, 4.0)),
                                MouseWheelUnit::Point => (1.0 + delta.y * 0.0025).clamp(0.5, 2.0),
                            };
                            let anchor = pointer_pos.unwrap_or(cur_tf.canvas_rect.center());
                            let (new_zoom, new_pan) =
                                cur_tf.zoom_around_point(anchor, cur_tf.zoom * factor);
                            self.viewport_zoom = new_zoom;
                            self.viewport_pan = new_pan;
                            cur_tf.zoom = new_zoom;
                            cur_tf.pan = new_pan;
                        }
                    } else if response.hovered() && delta.y.abs() > 0.01 {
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
                } if forward_keyboard => {
                    // Never forward local viewer hotkeys (Ctrl+Alt+Shift+F / H / 0) to remote host.
                    if match_viewer_local_hotkey(key, modifiers).is_some() {
                        continue;
                    }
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
                        #[cfg(target_os = "macos")]
                        if modifiers.mac_cmd {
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

/// Paints subtle 4pt translucent scroll indicators along edges where the rendered video quad
/// extends past `canvas_rect` (in `Fill` mode or when zoomed in), signaling that `Alt+Drag`
/// can pan to reach clipped top/bottom or left/right areas.
fn paint_pan_indicators(painter: &egui::Painter, transform: &ViewportTransform) {
    let canvas = transform.canvas_rect;
    let rsize = transform.rendered_size();
    let max_pan = transform.max_pan();
    let pan = transform.clamped_pan();
    let track_pad = 6.0;
    let thickness = 4.0;
    let thumb_color = Color32::from_rgba_unmultiplied(255, 255, 255, 115);

    if max_pan.y > 0.5 && rsize.y > 1.0 {
        let track_h = (canvas.height() - track_pad * 2.0).max(16.0);
        let thumb_h = (track_h * (canvas.height() / rsize.y)).clamp(24.0, track_h);
        // pan.y = +max_pan.y shows top edge (t = 0.0); pan.y = -max_pan.y shows bottom edge (t = 1.0)
        let t = (0.5 - pan.y / (2.0 * max_pan.y)).clamp(0.0, 1.0);
        let y0 = canvas.min.y + track_pad + t * (track_h - thumb_h);
        let rect = Rect::from_min_size(
            Pos2::new(canvas.max.x - thickness - 3.0, y0),
            Vec2::new(thickness, thumb_h),
        );
        painter.rect_filled(rect, Rounding::same(2.0), thumb_color);
    }

    if max_pan.x > 0.5 && rsize.x > 1.0 {
        let track_w = (canvas.width() - track_pad * 2.0).max(16.0);
        let thumb_w = (track_w * (canvas.width() / rsize.x)).clamp(24.0, track_w);
        let t = (0.5 - pan.x / (2.0 * max_pan.x)).clamp(0.0, 1.0);
        let x0 = canvas.min.x + track_pad + t * (track_w - thumb_w);
        let rect = Rect::from_min_size(
            Pos2::new(x0, canvas.max.y - thickness - 3.0),
            Vec2::new(thumb_w, thickness),
        );
        painter.rect_filled(rect, Rounding::same(2.0), thumb_color);
    }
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

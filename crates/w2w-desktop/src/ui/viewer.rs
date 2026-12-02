//! Remote Viewer tab: floating HUD telemetry pill, Real-Time Audio ON/Mute button, Gaming Mode
//! toggle + Windows D3D11 240Hz fullscreen launcher, Fit/Fill/Rotate/Zoom controls, GPU UV mesh
//! rendering, and pixel-exact inverse pointer & keyboard capture.

use eframe::egui::{
    self, Color32, ColorImage, FontId, Key, Margin, PointerButton, RichText, Rounding, Sense,
    Stroke, TextureOptions, Vec2,
};
use w2w_proto::{AndroidNavButton, ControlMessage, Platform, PointerAction};

use super::app::{ActiveTab, W2wDesktopApp};
use super::theme::{badge, looks_like_ip_or_endpoint, mask_ip_or_endpoint};
use super::viewport::{ViewportScaleMode, ViewportTransform};
#[cfg(target_os = "windows")]
use crate::logger::log_error;
use crate::platform::{MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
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

        // Floating viewer HUD toolbar
        egui::Frame::none()
            .fill(Color32::from_rgb(24, 30, 42))
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::symmetric(12.0, 8.0))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let remote_label =
                        if self.privacy_mask && looks_like_ip_or_endpoint(&ctrl.remote_name) {
                            mask_ip_or_endpoint(&ctrl.remote_name)
                        } else {
                            ctrl.remote_name.clone()
                        };
                    ui.label(RichText::new(remote_label).strong().color(Color32::WHITE));
                    if let Some(p) = ctrl.remote_platform {
                        badge(ui, p.as_str(), Color32::from_rgb(51, 65, 85));
                    }

                    // Live HUD telemetry pill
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
                        RichText::new(audio_lbl).size(11.5).strong().color(Color32::WHITE),
                    )
                    .fill(audio_fill);
                    if ui.add(audio_btn).clicked() {
                        self.audio_enabled = !self.audio_enabled;
                        self.engine.set_audio_enabled(self.audio_enabled);
                    }

                    // Gaming Mode (1080p 240Hz) toggle & Windows Fullscreen D3D11 240Hz launcher
                    let mut gaming_on = self.engine.gaming_mode();
                    if ui
                        .toggle_value(&mut gaming_on, s.gaming_mode_toggle)
                        .changed()
                    {
                        self.engine.set_gaming_mode(gaming_on);
                    }

                    #[cfg(target_os = "windows")]
                    {
                        if ctrl.d3d11_viewer_active {
                            if ui.small_button(s.btn_close_d3d11).clicked() {
                                self.engine.close_d3d11_gaming_viewer();
                            }
                        } else {
                            let d3d_btn = egui::Button::new(
                                RichText::new(s.btn_fullscreen_d3d11)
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
                            RichText::new(s.pointer_lock_hint)
                                .size(11.0)
                                .color(Color32::from_rgb(148, 163, 184)),
                        );
                    }

                    ui.separator();

                    // Viewport controls: Fit / Fill, Rotate 90°, Zoom - / + / Reset
                    if ui
                        .selectable_label(
                            self.viewport_scale_mode == ViewportScaleMode::Fit,
                            s.viewer_mode_fit,
                        )
                        .clicked()
                    {
                        self.viewport_scale_mode = ViewportScaleMode::Fit;
                    }
                    if ui
                        .selectable_label(
                            self.viewport_scale_mode == ViewportScaleMode::Fill,
                            s.viewer_mode_fill,
                        )
                        .clicked()
                    {
                        self.viewport_scale_mode = ViewportScaleMode::Fill;
                    }

                    let rot_label = if self.viewport_user_rotation_deg == 0 {
                        s.viewer_rotate_90.to_string()
                    } else {
                        format!("{} ({}°)", s.viewer_rotate_90, self.viewport_user_rotation_deg)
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
                        && ui.small_button(s.viewer_zoom_reset).clicked()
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
                        if ui.small_button(s.nav_back).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Back,
                            });
                        }
                        if ui.small_button(s.nav_home).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Home,
                            });
                        }
                        if ui.small_button(s.nav_recents).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Recents,
                            });
                        }
                        if ui.small_button(s.nav_notifications).clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Notifications,
                            });
                        }
                    } else if ui.small_button(s.btn_android_nav).clicked() {
                        self.show_android_nav_override = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let disc_btn = egui::Button::new(
                            RichText::new(s.btn_disconnect)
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
                s.viewer_waiting_keyframe,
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

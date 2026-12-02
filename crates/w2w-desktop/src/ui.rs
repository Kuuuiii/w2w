//! Cross-platform `eframe` / `egui` desktop GUI for Windows, Linux, and macOS.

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
use crate::platform::{platform_host_notice, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
use crate::session::{
    ControllerPhase, DesktopEngine, HostPhase, TransportMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Connect,
    Host,
    Viewer,
}

/// Top-level `eframe::App` state.
pub struct W2wDesktopApp {
    engine: DesktopEngine,
    active_tab: ActiveTab,
    manual_target: String,
    transport_mode: TransportMode,
    controller_answer_input: String,
    host_offer_input: String,
    prefer_h264: bool,
    show_android_nav_override: bool,
    remote_texture: Option<TextureHandle>,
    last_uploaded_seq: u64,
    last_pointer_norm: Option<(f32, f32)>,
    was_connected: bool,
}

impl W2wDesktopApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        device_name: Option<String>,
        preferred_port: u16,
    ) -> Self {
        apply_dark_theme(&cc.egui_ctx);
        let engine = DesktopEngine::new(device_name, preferred_port);
        let prefer_h264 = engine.prefer_h264();
        Self {
            engine,
            active_tab: ActiveTab::Connect,
            manual_target: String::new(),
            transport_mode: TransportMode::Auto,
            controller_answer_input: String::new(),
            host_offer_input: String::new(),
            prefer_h264,
            show_android_nav_override: false,
            remote_texture: None,
            last_uploaded_seq: 0,
            last_pointer_norm: None,
            was_connected: false,
        }
    }
}

impl eframe::App for W2wDesktopApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let host = self.engine.host_snapshot();
        let ctrl = self.engine.controller_snapshot();
        let net = self.engine.network_snapshot();

        // Auto-switch to Viewer tab when controller transitions to Connected.
        let is_connected = ctrl.phase == ControllerPhase::Connected;
        if is_connected && !self.was_connected {
            self.active_tab = ActiveTab::Viewer;
        }
        self.was_connected = is_connected;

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
                            RichText::new("● SCREEN SHARING ACTIVE")
                                .strong()
                                .color(Color32::WHITE)
                                .size(14.0),
                        );
                        ui.separator();
                        let peer_name = host
                            .active_peer_name
                            .as_deref()
                            .unwrap_or("Remote Controller");
                        let sas = host.active_sas_code.as_deref().unwrap_or("----");
                        ui.label(
                            RichText::new(format!(
                                "Peer: {peer_name}  |  SAS: {sas}  |  {}x{}  |  {:.1} fps  |  {:.0} kbps ({})",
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
                                RichText::new("Disconnect")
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
                        RichText::new("P2P Remote Desktop")
                            .size(13.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add_space(16.0);

                    tab_button(ui, &mut self.active_tab, ActiveTab::Connect, "Connect / Discover");
                    tab_button(ui, &mut self.active_tab, ActiveTab::Host, "Host / Share Screen");
                    let viewer_label = if is_connected {
                        format!("Remote Viewer ({})", ctrl.remote_name)
                    } else {
                        "Remote Viewer".into()
                    };
                    tab_button(ui, &mut self.active_tab, ActiveTab::Viewer, &viewer_label);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                ActiveTab::Connect => self.render_connect_tab(ui, &net, &ctrl),
                ActiveTab::Host => self.render_host_tab(ui, &net, &host),
                ActiveTab::Viewer => self.render_viewer_tab(ctx, ui, &ctrl),
            });

        // 4. MANDATORY HOST LOCAL CONFIRMATION MODAL (4-DIGIT SAS VERIFICATION)
        if host.phase == HostPhase::AwaitingConfirm {
            if let Some(req) = &host.pending_approval {
                egui::Window::new("Incoming Remote Assistance Request")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .default_width(420.0)
                    .max_width(420.0)
                    .show(ctx, |ui| {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("A remote device is requesting screen access and control.")
                                .size(14.0)
                                .color(Color32::WHITE),
                        );
                        ui.add_space(10.0);

                        egui::Frame::none()
                            .fill(Color32::from_rgb(26, 32, 44))
                            .rounding(Rounding::same(8.0))
                            .inner_margin(Margin::same(12.0))
                            .show(ui, |ui| {
                                ui.label(format!("Device: {}", req.controller_name));
                                ui.label(format!("Platform: {}", req.controller_platform));
                                ui.label(format!("Address: {}", req.remote_addr));
                                ui.label(format!("Channel: {}", req.transport_label));
                                ui.add_space(10.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("4-Digit SAS Verification Code")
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
                                        RichText::new(
                                            "Verify this 4-digit code matches the remote controller before accepting.",
                                        )
                                        .size(11.5)
                                        .color(Color32::from_rgb(148, 163, 184)),
                                    );
                                });
                            });

                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            let reject_btn = egui::Button::new(
                                RichText::new("Reject").strong().color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(153, 27, 27))
                            .min_size(Vec2::new(140.0, 34.0));
                            if ui.add(reject_btn).clicked() {
                                self.engine.host_reject_pending("Rejected by host user");
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let accept_btn = egui::Button::new(
                                    RichText::new("Accept & Share")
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
        ui: &mut egui::Ui,
        net: &crate::session::NetworkSnapshot,
        ctrl: &crate::session::ControllerSnapshot,
    ) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Active status banner if connecting or awaiting approval
            if ctrl.phase != ControllerPhase::Disconnected {
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&ctrl.status_text)
                                .strong()
                                .color(Color32::from_rgb(96, 165, 250)),
                        );
                        if !ctrl.sas_code.is_empty() {
                            ui.add_space(10.0);
                            badge(
                                ui,
                                &format!("SAS: {}", ctrl.sas_code),
                                Color32::from_rgb(30, 58, 138),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Cancel / Disconnect").clicked() {
                                self.engine.disconnect_controller("user_cancelled");
                            }
                            if ctrl.phase == ControllerPhase::Connected
                                && ui.button("Open Viewer").clicked()
                            {
                                self.active_tab = ActiveTab::Viewer;
                            }
                        });
                    });
                });
                ui.add_space(10.0);
            }

            // Section 1: Discovered LAN / Overlay Devices
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Nearby Devices (LAN / Overlay Auto-Discovery)")
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("transport_mode_combo")
                            .selected_text(match self.transport_mode {
                                TransportMode::Auto => "Transport: Auto",
                                TransportMode::WebRtc => "Transport: WebRTC (E2EE)",
                                TransportMode::DirectStream => "Transport: Direct Stream (Android)",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.transport_mode,
                                    TransportMode::Auto,
                                    "Auto (WebRTC Desktop / Direct Android)",
                                );
                                ui.selectable_value(
                                    &mut self.transport_mode,
                                    TransportMode::WebRtc,
                                    "WebRTC (DTLS-SRTP)",
                                );
                                ui.selectable_value(
                                    &mut self.transport_mode,
                                    TransportMode::DirectStream,
                                    "Direct Stream (Android P2P)",
                                );
                            });
                    });
                });
                ui.add_space(6.0);

                if net.peers.is_empty() {
                    ui.label(
                        RichText::new(
                            "Listening on UDP 47820 for nearby w2w devices. Enable Hosting on the target device to connect with one click.",
                        )
                        .color(Color32::from_rgb(148, 163, 184)),
                    );
                } else {
                    for peer in &net.peers {
                        ui.add_space(4.0);
                        egui::Frame::none()
                            .fill(Color32::from_rgb(28, 34, 46))
                            .rounding(Rounding::same(6.0))
                            .inner_margin(Margin::symmetric(10.0, 8.0))
                            .show(ui, |ui| {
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
                                                "Connect"
                                            } else {
                                                "Host Off"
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

            // Section 2: Manual Direct IP:Port Connect
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new("Direct IP:Port Connection (LAN / Overlay / IPv6)")
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.manual_target)
                            .hint_text("e.g. 192.168.1.25:47821 or 100.64.0.10:47821")
                            .desired_width(340.0),
                    );
                    if ui.button("Connect").clicked() && !self.manual_target.trim().is_empty() {
                        let target = self.manual_target.clone();
                        self.engine.connect_manual(&target, self.transport_mode);
                    }
                });
            });

            ui.add_space(10.0);

            // Section 3: Serverless Offline Code Exchange (w2w1:...)
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new("Serverless Offline Code Exchange (WAN / Cross-Network)")
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(
                        "Exchange compact w2w1: Offer/Answer codes out-of-band to establish direct DTLS-SRTP encrypted WebRTC without any relay server.",
                    )
                    .size(12.0)
                    .color(Color32::from_rgb(148, 163, 184)),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    if ui.button("1. Generate Offer Code").clicked() {
                        self.engine.controller_generate_offline_offer();
                    }
                    if !ctrl.offline_offer_code.is_empty()
                        && ui.button("Copy Offer Code").clicked()
                    {
                        ui.ctx().copy_text(ctrl.offline_offer_code.clone());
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
                }

                ui.add_space(8.0);
                ui.label("2. Paste Host Answer Code (w2w1:...):");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.controller_answer_input)
                            .hint_text("w2w1:...")
                            .desired_width(420.0),
                    );
                    let can_apply = ctrl.phase == ControllerPhase::WaitingOfflineAnswer
                        && !self.controller_answer_input.trim().is_empty();
                    if ui
                        .add_enabled(can_apply, egui::Button::new("Apply Answer & Connect"))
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
                        RichText::new("Network Profile & Diagnostics")
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let probe_label = if net.stun_probing {
                            "Probing NAT…"
                        } else {
                            "Probe NAT (STUN)"
                        };
                        if ui
                            .add_enabled(!net.stun_probing, egui::Button::new(probe_label))
                            .clicked()
                        {
                            self.engine.trigger_stun_probe();
                        }
                        if ui.button("Refresh Interfaces").clicked() {
                            self.engine.refresh_network_interfaces();
                        }
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Local Profile: {}", net.profile.summary()))
                        .monospace()
                        .size(12.5)
                        .color(Color32::from_rgb(203, 213, 225)),
                );

                ui.add_space(6.0);
                let diag = ctrl
                    .last_diagnostic
                    .as_ref()
                    .unwrap_or(&net.preflight_diagnostic);
                render_diagnostic_card(ui, diag);
            });
        });
    }

    fn render_host_tab(
        &mut self,
        ui: &mut egui::Ui,
        net: &crate::session::NetworkSnapshot,
        host: &crate::session::HostSnapshot,
    ) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Host control card
            card_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Host / Share This Screen")
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if host.phase == HostPhase::Idle {
                            let start_btn = egui::Button::new(
                                RichText::new("Start Hosting")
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
                                RichText::new("Stop Hosting")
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
                ui.label(
                    RichText::new(&host.status_text)
                        .color(Color32::from_rgb(203, 213, 225)),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label("Video Codec:");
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
                        .selectable_label(!self.prefer_h264, "JPEG Fast Frame")
                        .clicked()
                    {
                        self.prefer_h264 = false;
                        self.engine.set_prefer_h264(false);
                    }
                });

                if let Some(notice) = platform_host_notice() {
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

            // Reachable local addresses card
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new("Local Reachable Addresses")
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);
                let port = host.listen_port;
                let mut shown = false;
                for iface in &net.interfaces {
                    if matches!(
                        iface.kind,
                        AddressKind::Overlay | AddressKind::LanPrivate | AddressKind::GlobalIpv6
                    ) {
                        shown = true;
                        ui.horizontal(|ui| {
                            let (tag, color) = match iface.kind {
                                AddressKind::Overlay => ("Overlay", Color32::from_rgb(21, 128, 61)),
                                AddressKind::LanPrivate => ("LAN", Color32::from_rgb(30, 64, 175)),
                                AddressKind::GlobalIpv6 => ("IPv6", Color32::from_rgb(109, 40, 217)),
                                _ => ("Other", Color32::from_rgb(71, 85, 105)),
                            };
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
                                    .monospace(),
                            );
                            if port > 0 && ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(addr_text);
                            }
                        });
                    }
                }
                if !shown {
                    ui.label("No active LAN, Overlay, or Global IPv6 interface detected.");
                }
            });

            ui.add_space(10.0);

            // Offline Offer -> Answer card for Host
            card_frame().show(ui, |ui| {
                ui.label(
                    RichText::new("Accept Offline Offer Code (Serverless WAN)")
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);
                ui.label("Paste Controller Offer Code (w2w1:...):");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.host_offer_input)
                            .hint_text("w2w1:...")
                            .desired_width(420.0),
                    );
                    if ui.button("Generate Answer Code").clicked()
                        && !self.host_offer_input.trim().is_empty()
                    {
                        let code = self.host_offer_input.trim().to_string();
                        self.engine.host_import_offline_offer(code);
                    }
                });

                if !host.offline_answer_code.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label("Send this Answer Code back to Controller:");
                        if ui.button("Copy Answer Code").clicked() {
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

    fn render_viewer_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        ctrl: &crate::session::ControllerSnapshot,
    ) {
        if ctrl.phase != ControllerPhase::Connected {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("No active remote session")
                            .size(18.0)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                    ui.add_space(8.0);
                    ui.label(&ctrl.status_text);
                    ui.add_space(12.0);
                    if ui.button("Go to Connect / Discover").clicked() {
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
                        if ui.small_button("◀ Back").clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Back,
                            });
                        }
                        if ui.small_button("● Home").clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Home,
                            });
                        }
                        if ui.small_button("■ Recents").clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Recents,
                            });
                        }
                        if ui.small_button("Notifications").clicked() {
                            self.engine.send_control(ControlMessage::AndroidNavAction {
                                action: AndroidNavButton::Notifications,
                            });
                        }
                    } else if ui.small_button("Android Nav").clicked() {
                        self.show_android_nav_override = true;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let disc_btn = egui::Button::new(
                            RichText::new("Disconnect").strong().color(Color32::WHITE),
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
                "Waiting for first video keyframe…",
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
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("w2w — P2P Remote Desktop")
            .with_inner_size([1120.0, 740.0])
            .with_min_inner_size([760.0, 520.0]),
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

fn render_diagnostic_card(ui: &mut egui::Ui, diag: &DiagnosticTriplet) {
    let (bg, border, title_color, label) = match diag.severity {
        DiagnosticSeverity::Info => (
            Color32::from_rgb(17, 35, 30),
            Color32::from_rgb(21, 128, 61),
            Color32::from_rgb(134, 239, 172),
            "INFO",
        ),
        DiagnosticSeverity::Warning => (
            Color32::from_rgb(46, 37, 15),
            Color32::from_rgb(202, 138, 4),
            Color32::from_rgb(253, 224, 71),
            "WARNING",
        ),
        DiagnosticSeverity::Error => (
            Color32::from_rgb(48, 20, 22),
            Color32::from_rgb(185, 28, 28),
            Color32::from_rgb(252, 165, 165),
            "ERROR",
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
                    "Local: {}  |  Remote: {}",
                    diag.local_net, diag.remote_net
                ))
                .size(12.0)
                .color(Color32::from_rgb(203, 213, 225)),
            );
            ui.label(
                RichText::new(format!("Action: {}", diag.suggested_action))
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

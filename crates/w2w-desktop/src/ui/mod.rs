//! Cross-platform `eframe` / `egui` desktop GUI for Windows, Linux, and macOS.

mod app;
mod connect;
mod host;
mod logs;
mod modals;
mod theme;
mod viewer;
mod viewport;

use eframe::egui;

use crate::i18n::Language;

pub use app::W2wDesktopApp;
pub use theme::{mask_connect_code, mask_ip_or_endpoint, mask_network_summary};
pub use viewport::{ViewportScaleMode, ViewportTransform};

/// Launch the native `eframe` desktop window.
pub fn run_gui(device_name: Option<String>, preferred_port: u16) -> Result<(), eframe::Error> {
    let initial_lang = Language::load_or_detect();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(initial_lang.window_title())
        .with_inner_size([1120.0, 740.0])
        .with_min_inner_size([760.0, 520.0]);
    if let Some(icon) = theme::load_embedded_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "w2w",
        options,
        Box::new(move |cc| {
            Ok(Box::new(W2wDesktopApp::new(
                cc,
                device_name,
                preferred_port,
            )))
        }),
    )
}

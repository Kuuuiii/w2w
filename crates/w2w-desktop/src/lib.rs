//! `w2w-desktop`: Cross-platform desktop remote assistance application (Windows, Linux, macOS).

pub mod audio;
pub mod codec;
pub mod direct_stream;
pub mod gaming_transport;
pub mod gpu;
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
pub mod gpu_linux;
#[cfg(target_os = "macos")]
pub mod gpu_macos;
#[cfg(target_os = "windows")]
pub mod gpu_win;
pub mod i18n;
pub mod logger;
pub mod platform;
pub mod qr;
pub mod session;
pub mod ui;
#[cfg(target_os = "windows")]
pub mod win_com;

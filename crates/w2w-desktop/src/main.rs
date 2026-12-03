//! Entry point for the `w2w-desktop` Windows / Linux / macOS application.

// Use the Windows GUI subsystem so launching `w2w-desktop.exe` never spawns a black console window.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::process::ExitCode;

use clap::Parser;
use w2w_desktop::direct_stream::DEFAULT_HOST_PORT;
use w2w_desktop::logger::{init_logger, log_error, log_info};
use w2w_desktop::session::{codec_display_name, run_headless_self_test};
use w2w_desktop::ui::run_gui;

#[derive(Debug, Parser)]
#[command(
    name = "w2w-desktop",
    version,
    about = "Open-source serverless P2P remote desktop for Windows, Linux, macOS, and Android"
)]
struct CliArgs {
    /// Custom device display name advertised over LAN discovery and signaling.
    #[arg(long)]
    device_name: Option<String>,

    /// Preferred on-demand TCP host port (bound only when user clicks Start Hosting).
    #[arg(long, default_value_t = DEFAULT_HOST_PORT)]
    port: u16,

    /// Run an automated end-to-end loopback self-test (capture -> encode -> str0m DTLS-SRTP -> decode) without opening a GUI window.
    #[arg(long)]
    headless_self_test: bool,
}

#[cfg(target_os = "windows")]
fn attach_parent_console_if_cli_mode() {
    let wants_cli_output = std::env::args_os().skip(1).any(|arg| {
        matches!(
            arg.to_string_lossy().as_ref(),
            "--headless-self-test" | "-h" | "--help" | "-V" | "--version"
        )
    });
    if wants_cli_output {
        // SAFETY: `AttachConsole(ATTACH_PARENT_PROCESS)` only attaches to an already-existing
        // parent console (e.g. PowerShell/cmd) and never allocates a new console window.
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }
}

#[cfg(target_os = "windows")]
fn enable_windows_dpi_awareness() {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    // Runtime Per-Monitor V2 DPI fallback in case the executable was built without rc.exe/windres
    // embedding the application manifest.
    // SAFETY: `user32.dll` is loaded in GUI processes; all symbols are NUL-terminated CStr literals
    // and the transmuted function pointer types match the exact Win32 ABI.
    unsafe {
        let user32 = GetModuleHandleA(c"user32.dll".as_ptr().cast());
        if user32.is_null() {
            return;
        }
        if let Some(proc) = GetProcAddress(user32, c"SetProcessDpiAwarenessContext".as_ptr().cast())
        {
            type SetDpiCtxFn = unsafe extern "system" fn(*mut c_void) -> i32;
            let set_dpi_ctx: SetDpiCtxFn = std::mem::transmute(proc);
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 == ((DPI_AWARENESS_CONTEXT)-4)
            let ok = set_dpi_ctx(-4isize as *mut c_void);
            if ok != 0 {
                return;
            }
        }
        if let Some(proc) = GetProcAddress(user32, c"SetProcessDPIAware".as_ptr().cast()) {
            type SetDpiAwareFn = unsafe extern "system" fn() -> i32;
            let set_dpi_aware: SetDpiAwareFn = std::mem::transmute(proc);
            let _ = set_dpi_aware();
        }
    }
}

fn main() -> ExitCode {
    #[cfg(target_os = "windows")]
    {
        enable_windows_dpi_awareness();
        attach_parent_console_if_cli_mode();
    }

    let args = CliArgs::parse();
    init_logger();
    log_info(
        "app",
        format!(
            "w2w-desktop starting (preferred_port={}, headless_self_test={})",
            args.port, args.headless_self_test
        ),
    );

    if args.headless_self_test {
        match run_headless_self_test() {
            Ok(report) => {
                log_info(
                    "app",
                    format!(
                        "Headless self-test passed (backend={}, codec={}, sas={})",
                        report.capture_backend,
                        codec_display_name(report.codec),
                        report.sas_code
                    ),
                );
                println!(
                    "w2w-desktop headless self-test PASSED:\n  capture_backend : {}\n  codec           : {}\n  encoded_bytes   : {} B\n  captured_size   : {}x{}\n  decoded_size    : {}x{}\n  sas_code        : {}\n  non_zero_pixels : {}",
                    report.capture_backend,
                    codec_display_name(report.codec),
                    report.encoded_bytes,
                    report.original_resolution.0,
                    report.original_resolution.1,
                    report.decoded_resolution.0,
                    report.decoded_resolution.1,
                    report.sas_code,
                    report.non_zero_pixels
                );
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                log_error("app", format!("Headless self-test failed: {err}"));
                eprintln!("w2w-desktop headless self-test FAILED: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Err(err) = run_gui(args.device_name, args.port) {
        log_error("app", format!("GUI exited with error: {err}"));
        eprintln!("w2w-desktop GUI error: {err}");
        return ExitCode::FAILURE;
    }

    log_info("app", "w2w-desktop exited cleanly");
    ExitCode::SUCCESS
}

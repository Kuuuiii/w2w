//! Entry point for the `w2w-desktop` Windows / Linux / macOS application.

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

fn main() -> ExitCode {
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

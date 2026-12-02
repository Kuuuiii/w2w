use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use w2w_core::{DEFAULT_STUN_SERVER_A, DEFAULT_STUN_SERVER_B};
use w2w_netcheck::{
    bind_host_socket, format_ips, parse_bind_addr, run_host_on_socket, run_join, run_probe,
    HostConfig, JoinConfig,
};

#[derive(Debug, Parser)]
#[command(
    name = "w2w-netcheck",
    version,
    about = "Phase 0 network probe & sustained UDP P2P steady-state verifier for w2w"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Detect local IPv4/IPv6 addresses, Overlay interfaces, and dual-STUN NAT classification.
    Probe {
        #[arg(long, default_value = DEFAULT_STUN_SERVER_A)]
        stun_a: String,
        #[arg(long, default_value = DEFAULT_STUN_SERVER_B)]
        stun_b: String,
        #[arg(long, default_value_t = 2500)]
        timeout_ms: u64,
        #[arg(long)]
        json: bool,
    },
    /// Run the UDP responder/reflector side for hole-punching and steady-state stream tests.
    Host {
        #[arg(long, default_value_t = 47821)]
        port: u16,
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// Optional remote peer IP:PORT for simultaneous UDP hole-punching.
        #[arg(long)]
        peer: Option<SocketAddr>,
        /// Maximum seconds to keep host alive (0 = run until FIN received).
        #[arg(long, default_value_t = 700)]
        max_duration: u64,
        #[arg(long)]
        json: bool,
    },
    /// Run controlled UDP hole-punch + sustained 30fps CBR stream + silence aging verification.
    Join {
        /// Target host UDP endpoint (IP:PORT).
        #[arg(long)]
        peer: SocketAddr,
        #[arg(long, default_value = "0.0.0.0:0")]
        bind: SocketAddr,
        /// Total test duration in seconds (default 600s = 10 min; use 5s for quick verification).
        #[arg(long, default_value_t = 600)]
        duration: u64,
        /// Target stream bitrate in kbps (default 2000 kbps = 2 Mbps).
        #[arg(long, default_value_t = 2000)]
        bitrate_kbps: u64,
        /// Simulated video frame rate in frames per second.
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// Number of planned silence intervals to test NAT/conntrack aging.
        #[arg(long, default_value_t = 2)]
        silence_count: u32,
        /// Duration of each silence interval in seconds (auto-capped for short --duration runs).
        #[arg(long, default_value_t = 20)]
        silence_secs: u64,
        /// Hole-punch handshake timeout in seconds.
        #[arg(long, default_value_t = 10)]
        punch_timeout: u64,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Commands::Probe {
            stun_a,
            stun_b,
            timeout_ms,
            json,
        } => {
            let report = run_probe(&stun_a, &stun_b, Duration::from_millis(timeout_ms));
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("=== w2w-netcheck probe ===");
                println!("Platform       : {}", report.platform);
                println!("LAN IPv4       : {}", format_ips(&report.lan_ipv4));
                println!("Global IPv6    : {}", format_ips(&report.global_ipv6));
                println!("Overlay IPs    : {}", format_ips(&report.overlay_ips));
                println!("NAT Type       : {}", report.stun.nat_type.as_str());
                println!("STUN Mapped A  : {:?}", report.stun.mapped_a);
                println!("STUN Mapped B  : {:?}", report.stun.mapped_b);
                println!("STUN Mapped V6 : {:?}", report.stun.mapped_v6);
                println!(
                    "Diagnostic     : [{:?}] {} -> {}",
                    report.diagnostic.severity,
                    report.diagnostic.failure_reason,
                    report.diagnostic.suggested_action
                );
            }
            ExitCode::SUCCESS
        }

        Commands::Host {
            port,
            bind,
            peer,
            max_duration,
            json,
        } => {
            let bind_addr = match parse_bind_addr(&bind, port) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("invalid --bind IP '{bind}': {e}");
                    return ExitCode::FAILURE;
                }
            };
            let socket = match bind_host_socket(bind_addr) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("failed to bind {bind_addr}: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let actual_addr = socket.local_addr().unwrap_or(bind_addr);
            if !json {
                eprintln!("w2w-netcheck host listening on {actual_addr} (peer hint: {peer:?})");
            }
            match run_host_on_socket(
                socket,
                HostConfig {
                    bind_addr: actual_addr,
                    peer_hint: peer,
                    max_duration: Duration::from_secs(max_duration),
                },
            ) {
                Ok(summary) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!("=== w2w-netcheck host summary ===");
                        println!("Bind Addr      : {}", summary.bind_addr);
                        println!("Peer Seen      : {:?}", summary.peer_seen);
                        println!("Punches Recv   : {}", summary.punches_received);
                        println!("Data Pkts Recv : {}", summary.data_packets_received);
                        println!("ACKs Sent      : {}", summary.acks_sent);
                        println!("Elapsed        : {} ms", summary.elapsed_ms);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("host error: {e}");
                    ExitCode::FAILURE
                }
            }
        }

        Commands::Join {
            peer,
            bind,
            duration,
            bitrate_kbps,
            fps,
            silence_count,
            silence_secs,
            punch_timeout,
            json,
        } => {
            match run_join(JoinConfig {
                bind_addr: bind,
                peer_addr: peer,
                duration_secs: duration,
                bitrate_kbps,
                fps,
                silence_count,
                silence_secs,
                punch_timeout: Duration::from_secs(punch_timeout),
            }) {
                Ok(report) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!("=== w2w-netcheck join report ===");
                        println!("Peer             : {}", report.peer);
                        println!(
                            "Stream           : {}s @ {} kbps ({} fps, achieved {:.2} kbps)",
                            report.duration_secs,
                            report.target_bitrate_kbps,
                            report.fps,
                            report.achieved_bitrate_kbps
                        );
                        println!(
                            "Punch            : {}",
                            if report.punch_succeeded {
                                "OK"
                            } else {
                                "FAILED"
                            }
                        );
                        println!(
                            "Packets          : sent={}, acked={}, loss={:.2}%",
                            report.packets_sent, report.packets_acked, report.loss_rate_pct
                        );
                        println!(
                            "RTT (ms)         : p50={:.2}, p90={:.2}, max={:.2}",
                            report.rtt_p50_ms, report.rtt_p90_ms, report.rtt_max_ms
                        );
                        println!("Max Blackout     : {} ms", report.max_blackout_ms);
                        println!(
                            "Silence Aging    : {}/{} recovered ({}s each)",
                            report.silence_intervals_survived,
                            report.silence_count,
                            report.effective_silence_secs
                        );
                        println!("Pass Criteria    : {}", report.pass_criteria);
                        println!("VERDICT          : {}", report.verdict);
                    }
                    if report.verdict == "TRUE PASS" {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(e) => {
                    eprintln!("join error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

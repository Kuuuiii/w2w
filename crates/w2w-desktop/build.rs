use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let has_h264 = std::env::var("CARGO_FEATURE_H264").is_ok();

    // On Windows GNU toolchains, stage static `libstdc++.a` in OUT_DIR (without `libstdc++.dll.a`)
    // and prepend it to the native link search path. This ensures `-lstdc++` emitted by `openh264-sys2`
    // links statically into `w2w-desktop.exe` with zero runtime dependency on `libstdc++-6.dll`.
    if target_os == "windows" && target_env == "gnu" && has_h264 {
        let Ok(out_dir) = std::env::var("OUT_DIR") else {
            return;
        };
        let stage_dir = PathBuf::from(out_dir).join("static-stdcxx");
        let _ = fs::create_dir_all(&stage_dir);

        let candidates = [
            std::env::var("CXX").ok(),
            Some("x86_64-w64-mingw32-g++".to_string()),
            Some("g++".to_string()),
        ];

        for cxx in candidates.into_iter().flatten() {
            if let Ok(output) = Command::new(&cxx).arg("-print-file-name=libstdc++.a").output() {
                if output.status.success() {
                    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    let src = PathBuf::from(&raw);
                    if src.is_file() {
                        let dst = stage_dir.join("libstdc++.a");
                        if !dst.is_file() {
                            let _ = fs::copy(&src, &dst);
                        }
                        if dst.is_file() {
                            println!("cargo:rustc-link-search=native={}", stage_dir.display());
                            println!("cargo:rustc-link-arg=-L{}", stage_dir.display());
                            break;
                        }
                    }
                }
            }
        }
    }
}

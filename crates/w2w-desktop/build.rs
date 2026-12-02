use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let has_h264 = std::env::var("CARGO_FEATURE_H264").is_ok();

    if target_os == "windows" {
        embed_windows_icon(&target_env);
    }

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
            if let Ok(output) = Command::new(&cxx)
                .arg("-print-file-name=libstdc++.a")
                .output()
            {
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

fn embed_windows_icon(target_env: &str) {
    let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };

    let ico_src = PathBuf::from(&manifest_dir)
        .join("..")
        .join("..")
        .join("assets")
        .join("icons")
        .join("w2w.ico");
    println!("cargo:rerun-if-changed={}", ico_src.display());
    if !ico_src.is_file() {
        return;
    }

    // Copy icon into OUT_DIR to avoid spaces or relative path issues in rc/windres.
    let out_dir = PathBuf::from(out_dir);
    let ico_staged = out_dir.join("w2w.ico");
    if fs::copy(&ico_src, &ico_staged).is_err() {
        return;
    }

    let rc_path = out_dir.join("w2w_icon.rc");
    let rc_content = "1 ICON \"w2w.ico\"\n";
    if fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    if target_env == "gnu" {
        let obj_path = out_dir.join("w2w_icon.o");
        let candidates = ["x86_64-w64-mingw32-windres", "windres"];
        for tool in candidates {
            let ok = Command::new(tool)
                .current_dir(&out_dir)
                .args(["-i", "w2w_icon.rc", "-o", "w2w_icon.o", "-O", "coff"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok && obj_path.is_file() {
                println!("cargo:rustc-link-arg={}", obj_path.display());
                return;
            }
        }
    } else if target_env == "msvc" {
        let res_path = out_dir.join("w2w_icon.res");
        let rc_tool = find_msvc_rc_exe();
        if let Some(rc) = rc_tool {
            let ok = Command::new(rc)
                .current_dir(&out_dir)
                .args(["/nologo", "/fo", "w2w_icon.res", "w2w_icon.rc"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok && res_path.is_file() {
                println!("cargo:rustc-link-arg={}", res_path.display());
            }
        }
    }
}

fn find_msvc_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe")
        .arg("/?")
        .output()
        .map(|o| !o.stdout.is_empty() || !o.stderr.is_empty())
        .unwrap_or(false)
    {
        return Some(PathBuf::from("rc.exe"));
    }

    let pf86 = std::env::var_os("ProgramFiles(x86)")?;
    let kits_bin = Path::new(&pf86).join("Windows Kits").join("10").join("bin");
    let entries = fs::read_dir(&kits_bin).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    for ver in versions.into_iter().rev() {
        let candidate = ver.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let has_h264 = std::env::var("CARGO_FEATURE_H264").is_ok();

    if target_os == "windows" {
        embed_windows_resources(&target_env);
    }

    if target_os == "macos" {
        compile_macos_bridge();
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

fn parse_pkg_version_quad() -> (u16, u16, u16, u16, String) {
    let raw = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.2.0".to_string());
    let core = raw.split('-').next().unwrap_or("1.2.0");
    let mut parts = core.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(1);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (major, minor, patch, 0, raw)
}

fn embed_windows_resources(target_env: &str) {
    let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let out_dir = PathBuf::from(out_dir);

    let (maj, min, pat, rev, pkg_ver) = parse_pkg_version_quad();
    let ver_quad_dots = format!("{maj}.{min}.{pat}.{rev}");
    let ver_quad_commas = format!("{maj},{min},{pat},{rev}");

    let ico_src = PathBuf::from(&manifest_dir)
        .join("..")
        .join("..")
        .join("assets")
        .join("icons")
        .join("w2w.ico");
    println!("cargo:rerun-if-changed={}", ico_src.display());
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    let has_icon = if ico_src.is_file() {
        let ico_staged = out_dir.join("w2w.ico");
        fs::copy(&ico_src, &ico_staged).is_ok()
    } else {
        false
    };

    // Embed an explicit Windows application manifest (asInvoker, Win10/11 compatibility,
    // PerMonitorV2 DPI awareness, UTF-8/longPath) plus full VS_VERSION_INFO metadata.
    let manifest_path = out_dir.join("w2w-desktop.manifest");
    let manifest_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity
    version="{ver_quad_dots}"
    processorArchitecture="*"
    name="w2w.Desktop"
    type="win32"/>
  <description>w2w Cross-Platform Peer-to-Peer Remote Desktop</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#
    );
    if fs::write(&manifest_path, manifest_xml).is_err() {
        return;
    }

    let mut rc_content = String::new();
    if has_icon {
        rc_content.push_str("1 ICON \"w2w.ico\"\n");
    }
    rc_content.push_str("1 24 \"w2w-desktop.manifest\"\n");
    rc_content.push_str(&format!(
        r#"1 VERSIONINFO
FILEVERSION {ver_quad_commas}
PRODUCTVERSION {ver_quad_commas}
FILEOS 0x00040004
FILETYPE 0x00000001
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "w2w Contributors\0"
      VALUE "FileDescription", "w2w Peer-to-Peer Remote Desktop\0"
      VALUE "FileVersion", "{ver_quad_dots}\0"
      VALUE "InternalName", "w2w-desktop\0"
      VALUE "LegalCopyright", "Copyright (C) w2w Contributors (AGPL-3.0-only)\0"
      VALUE "OriginalFilename", "w2w-desktop.exe\0"
      VALUE "ProductName", "w2w Remote Desktop\0"
      VALUE "ProductVersion", "{pkg_ver}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    ));

    let rc_path = out_dir.join("w2w_resources.rc");
    if fs::write(&rc_path, rc_content).is_err() {
        return;
    }

    if target_env == "gnu" {
        let obj_path = out_dir.join("w2w_resources.o");
        let candidates = ["x86_64-w64-mingw32-windres", "windres"];
        for tool in candidates {
            let ok = Command::new(tool)
                .current_dir(&out_dir)
                .args([
                    "-i",
                    "w2w_resources.rc",
                    "-o",
                    "w2w_resources.o",
                    "-O",
                    "coff",
                ])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok && obj_path.is_file() {
                println!(
                    "cargo:rustc-link-arg-bin=w2w-desktop={}",
                    obj_path.display()
                );
                return;
            }
        }
        println!(
            "cargo:warning=w2w-desktop: windres not found; Windows icon/DPI manifest was not embedded (runtime DPI awareness fallback remains active)"
        );
    } else if target_env == "msvc" {
        let res_path = out_dir.join("w2w_resources.res");
        let rc_tool = find_msvc_rc_exe();
        if let Some(rc) = rc_tool {
            let ok = Command::new(rc)
                .current_dir(&out_dir)
                .args(["/nologo", "/fo", "w2w_resources.res", "w2w_resources.rc"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok && res_path.is_file() {
                println!(
                    "cargo:rustc-link-arg-bin=w2w-desktop={}",
                    res_path.display()
                );
                return;
            }
        }
        println!(
            "cargo:warning=w2w-desktop: rc.exe not found; Windows icon/DPI manifest was not embedded (runtime DPI awareness fallback remains active)"
        );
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

fn compile_macos_bridge() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "aarch64".into());
    let apple_arch = match target_arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("unsupported macOS target architecture: {other}"),
    };

    let bridge_src = PathBuf::from(&manifest_dir)
        .join("src")
        .join("gpu_macos")
        .join("bridge.m");
    let obj_path = out_dir.join("bridge.o");
    let lib_path = out_dir.join("libw2w_macos_bridge.a");

    println!("cargo:rerun-if-changed=src/gpu_macos/bridge.m");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");

    let clang_status = Command::new("clang")
        .args([
            "-fobjc-arc",
            "-arch",
            apple_arch,
            "-mmacosx-version-min=12.3",
            "-O2",
            "-Wall",
            "-Wno-unguarded-availability-new",
            "-c",
        ])
        .arg(&bridge_src)
        .arg("-o")
        .arg(&obj_path)
        .status()
        .expect("failed to execute clang for macOS bridge.m");
    assert!(
        clang_status.success(),
        "clang failed compiling {} for arch {apple_arch}",
        bridge_src.display()
    );

    let ar_status = Command::new("ar")
        .args(["rcs"])
        .arg(&lib_path)
        .arg(&obj_path)
        .status()
        .expect("failed to execute ar for libw2w_macos_bridge.a");
    assert!(
        ar_status.success(),
        "ar failed creating {}",
        lib_path.display()
    );

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=w2w_macos_bridge");
    println!("cargo:rustc-link-arg=-mmacosx-version-min=12.3");
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    for framework in [
        "Foundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreVideo",
        "VideoToolbox",
        "CoreAudio",
        "AudioToolbox",
        "CoreFoundation",
        "ApplicationServices",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

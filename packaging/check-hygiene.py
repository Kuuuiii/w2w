#!/usr/bin/env python3
"""
w2w repository and release artifact hygiene checker (zero external dependencies, Python 3.8+).

Checks enforced:
1. No hardcoded Windows drive or Unix user-home absolute paths in source, scripts, CI, or docs.
2. No private keys, keystores, .env files, .cache dirs, netcheck logs, or model weights in git
   tracking or in release staging directories.
3. Valid XML/plist structure and required TCC usage keys in packaging/macos/Info.plist.
"""

from __future__ import annotations

import argparse
import fnmatch
import plistlib
import re
import subprocess
import sys
from pathlib import Path

# Relative paths from the repository root scanned for hardcoded absolute paths.
SCAN_TARGETS = [
    "Cargo.toml",
    "README.md",
    "README.zh-CN.md",
    "ARCHITECTURE.md",
    "SECURITY.md",
    "CONTRIBUTING.md",
    "CHANGELOG.md",
    "SPEC.md",
    "docs",
    "crates",
    "android",
    "ios",
    "packaging",
    ".github",
]

# Build, cache, and dependency directories skipped during text scanning.
SKIP_DIR_NAMES = {
    ".git",
    "target",
    "dist",
    "release",
    ".cache",
    ".gradle",
    "build",
    "node_modules",
    "__pycache__",
    "jniLibs",
}

# Repository-relative directory prefixes that are gitignored local-only drafts.
SKIP_REL_PREFIXES = (
    "docs/grill",
    "docs/internal",
    "docs/drafts",
)

# Common text file extensions scanned for hardcoded absolute paths.
TEXT_EXTENSIONS = {
    ".rs",
    ".toml",
    ".md",
    ".yml",
    ".yaml",
    ".sh",
    ".ps1",
    ".py",
    ".kt",
    ".kts",
    ".java",
    ".swift",
    ".strings",
    ".entitlements",
    ".xml",
    ".plist",
    ".desktop",
    ".gradle",
    ".properties",
    ".json",
    ".txt",
    ".cfg",
    ".ini",
}

# Sensitive, private, or large artifact patterns forbidden in git or release bundles.
FORBIDDEN_FILE_PATTERNS = [
    ".env",
    ".env.*",
    "*.key",
    "*.pem",
    "*.p12",
    "*.pfx",
    "*.crt",
    "*.cer",
    "*.jks",
    "*.keystore",
    "*.mobileprovision",
    "*.p8",
    "key.properties",
    "keystore.properties",
    "signing.properties",
    "local.properties",
    "*.secret",
    "*.token",
    "netcheck-results*.json",
    "netcheck-results*.csv",
    "*.pt",
    "*.pth",
    "*.onnx",
    "*.safetensors",
    "*.gguf",
    "*.ggml",
    "*.ckpt",
    "*.tflite",
]

FORBIDDEN_DIR_NAMES = {
    ".cache",
    "secrets",
    "credentials",
}

ALLOWED_EXCEPTIONS = {
    ".env.example",
}

# Absolute path patterns (concatenated so this script never triggers on itself).
WIN_DRIVE_RE = re.compile(
    r"(?<![A-Za-z0-9_:/])" + r"[A-Za-z]" + r":" + r"(?:\\|/(?![/*]))" + r"[^\s\"'`<>|;]+"
)
UNIX_USER_HOME_RE = re.compile(
    r"(?<![A-Za-z0-9_])" + r"/" + r"(?:Users|home|root)" + r"/[A-Za-z0-9._-]+/"
)


def is_forbidden_path(rel_path: Path) -> bool:
    name = rel_path.name
    if name in ALLOWED_EXCEPTIONS:
        return False
    for part in rel_path.parts:
        if part in FORBIDDEN_DIR_NAMES:
            return True
    for pattern in FORBIDDEN_FILE_PATTERNS:
        if fnmatch.fnmatch(name, pattern):
            return True
    return False


def is_skipped_rel_path(rel_posix: str) -> bool:
    for prefix in SKIP_REL_PREFIXES:
        if rel_posix == prefix or rel_posix.startswith(prefix + "/"):
            return True
    if rel_posix.endswith(".draft.md") or ".scratch." in Path(rel_posix).name:
        return True
    return False


def scan_text_file(file_path: Path, repo_root: Path) -> list[str]:
    findings: list[str] = []
    rel = file_path.relative_to(repo_root).as_posix()

    if rel == "packaging/check-hygiene.py" or is_skipped_rel_path(rel):
        return findings

    try:
        content = file_path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        return findings

    for lineno, line in enumerate(content.splitlines(), start=1):
        # Single-line opt-out marker for explicit documentation examples.
        if "hygiene: ignore" in line:
            continue
        for match in WIN_DRIVE_RE.finditer(line):
            token = match.group(0)
            findings.append(f"{rel}:{lineno}: Windows hardcoded path detected: {token}")
        for match in UNIX_USER_HOME_RE.finditer(line):
            token = match.group(0)
            findings.append(f"{rel}:{lineno}: Unix home hardcoded path detected: {token}")

    return findings


def check_hardcoded_paths(repo_root: Path) -> list[str]:
    findings: list[str] = []
    for target in SCAN_TARGETS:
        p = repo_root / target
        if not p.exists():
            continue
        if p.is_file():
            findings.extend(scan_text_file(p, repo_root))
        else:
            for item in p.rglob("*"):
                if any(part in SKIP_DIR_NAMES for part in item.parts):
                    continue
                rel_posix = item.relative_to(repo_root).as_posix()
                if is_skipped_rel_path(rel_posix):
                    continue
                if item.is_file() and (
                    item.suffix.lower() in TEXT_EXTENSIONS or item.name in {"Dockerfile", "Makefile"}
                ):
                    findings.extend(scan_text_file(item, repo_root))
    return findings


def check_git_tracked_privacy(repo_root: Path) -> list[str]:
    findings: list[str] = []
    try:
        proc = subprocess.run(
            ["git", "ls-files"],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=True,
        )
    except (OSError, subprocess.CalledProcessError):
        return findings

    for line in proc.stdout.splitlines():
        rel = Path(line.strip())
        if is_forbidden_path(rel):
            findings.append(f"Git tracked forbidden/private file: {rel.as_posix()}")
    return findings


def check_directory_privacy(scan_dir: Path) -> list[str]:
    findings: list[str] = []
    if not scan_dir.exists():
        return findings
    for item in scan_dir.rglob("*"):
        rel = item.relative_to(scan_dir)
        if is_forbidden_path(rel):
            findings.append(f"Release staging/output contains forbidden file: {rel.as_posix()}")
    return findings


def check_macos_plist(repo_root: Path) -> list[str]:
    plist_path = repo_root / "packaging" / "macos" / "Info.plist"
    if not plist_path.exists():
        return ["Missing packaging/macos/Info.plist"]
    try:
        with plist_path.open("rb") as f:
            data = plistlib.load(f)
    except Exception as exc:
        return [f"Invalid packaging/macos/Info.plist XML: {exc}"]

    required_keys = [
        "CFBundleExecutable",
        "CFBundleIdentifier",
        "CFBundleShortVersionString",
        "NSScreenCaptureUsageDescription",
        "NSAudioCaptureUsageDescription",
        "NSLocalNetworkUsageDescription",
        "NSAccessibilityUsageDescription",
    ]
    missing = [k for k in required_keys if not data.get(k)]
    if missing:
        return [f"packaging/macos/Info.plist missing required keys: {', '.join(missing)}"]
    return []


def check_ios_plists(repo_root: Path) -> list[str]:
    findings: list[str] = []
    app_plist = repo_root / "ios" / "W2wApp" / "Info.plist"
    ext_plist = repo_root / "ios" / "W2wBroadcastExtension" / "Info.plist"
    for plist_path, req_keys in [
        (
            app_plist,
            [
                "NSLocalNetworkUsageDescription",
                "NSCameraUsageDescription",
            ],
        ),
        (
            ext_plist,
            [
                "NSExtension",
            ],
        ),
    ]:
        if not plist_path.exists():
            findings.append(f"Missing {plist_path.relative_to(repo_root).as_posix()}")
            continue
        try:
            with plist_path.open("rb") as f:
                data = plistlib.load(f)
        except Exception as exc:
            findings.append(f"Invalid {plist_path.relative_to(repo_root).as_posix()} XML: {exc}")
            continue
        missing = [k for k in req_keys if not data.get(k)]
        if missing:
            findings.append(
                f"{plist_path.relative_to(repo_root).as_posix()} missing required keys: {', '.join(missing)}"
            )
    return findings


def main() -> int:
    parser = argparse.ArgumentParser(description="w2w repository & release hygiene checker")
    parser.add_argument("--repo-root", default=".", help="Path to repository root (default: .)")
    parser.add_argument(
        "--scan-dir",
        default="",
        help="Optional staging/dist directory to check for private files",
    )
    args = parser.parse_args()

    repo_root = Path(args.repo_root).resolve()
    errors: list[str] = []

    errors.extend(check_hardcoded_paths(repo_root))
    errors.extend(check_git_tracked_privacy(repo_root))
    errors.extend(check_macos_plist(repo_root))
    errors.extend(check_ios_plists(repo_root))

    if args.scan_dir:
        errors.extend(check_directory_privacy(Path(args.scan_dir).resolve()))

    if errors:
        print("[FAIL] Hygiene check failed with the following issues:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        "[OK] Hygiene check passed: no hardcoded absolute paths, no private/secret files, Info.plist valid."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

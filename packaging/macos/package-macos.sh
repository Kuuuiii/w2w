#!/usr/bin/env bash
# ==============================================================================
# w2w macOS 标准化打包脚本（.app Bundle + .tar.gz + .dmg）
# 全部基于相对路径，兼容 GitHub Actions (macos-14 / macos-13) 与本地 Mac 构建
#
# 用法:
#   bash packaging/macos/package-macos.sh [OPTIONS]
#
# 选项:
#   --version <vX.Y.Z>   发版版本号（默认: v1.0.0）
#   --arch <arch>        架构标识: arm64 | x86_64 | universal（默认自动检测）
#   --bin-dir <dir>      二进制所在目录（默认按架构自动探测 target/）
#   --out-dir <dir>      产物输出目录（默认: dist/<version>）
#   --template-only      仅生成不含二进制的 .app 结构模板（用于跨平台打包检查）
#   --no-dmg             跳过 .dmg 生成（仅生成 .app 与 .tar.gz）
# ==============================================================================
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

VERSION="v1.0.0"
ARCH=""
BIN_DIR=""
OUT_DIR=""
TEMPLATE_ONLY=0
NO_DMG=0

usage() {
  cat <<'EOF'
w2w macOS Packager (.app Bundle + .tar.gz + .dmg)

Usage:
  bash packaging/macos/package-macos.sh [OPTIONS]

Options:
  --version <vX.Y.Z>   Release version tag (default: v1.0.0)
  --arch <arch>        Architecture label: arm64 | x86_64 | universal
  --bin-dir <dir>      Directory containing w2w-desktop and w2w-netcheck
  --out-dir <dir>      Output directory (default: dist/<version>)
  --template-only      Assemble .app bundle template without compiled binaries
  --no-dmg             Skip .dmg creation (only build .app and .tar.gz)
  -h, --help           Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="$2"
      shift 2
      ;;
    --arch)
      ARCH="$2"
      shift 2
      ;;
    --bin-dir)
      BIN_DIR="$2"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    --template-only)
      TEMPLATE_ONLY=1
      shift
      ;;
    --no-dmg)
      NO_DMG=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "[ERROR] Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ -z "${ARCH}" ]]; then
  HOST_ARCH="$(uname -m 2>/dev/null || echo arm64)"
  case "${HOST_ARCH}" in
    arm64|aarch64) ARCH="arm64" ;;
    x86_64|amd64)  ARCH="x86_64" ;;
    *)             ARCH="${HOST_ARCH}" ;;
  esac
fi

SEMVER="${VERSION#v}"
OUT_DIR="${OUT_DIR:-${REPO_ROOT}/dist/${VERSION}}"

if [[ -z "${BIN_DIR}" ]]; then
  case "${ARCH}" in
    arm64)  TARGET_TRIPLE="aarch64-apple-darwin" ;;
    x86_64) TARGET_TRIPLE="x86_64-apple-darwin" ;;
    *)      TARGET_TRIPLE="" ;;
  esac
  if [[ -n "${TARGET_TRIPLE}" && -f "${REPO_ROOT}/target/${TARGET_TRIPLE}/release/w2w-desktop" ]]; then
    BIN_DIR="${REPO_ROOT}/target/${TARGET_TRIPLE}/release"
  else
    BIN_DIR="${REPO_ROOT}/target/release"
  fi
fi

mkdir -p "${OUT_DIR}"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

APP_DIR="${WORK_DIR}/w2w.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"

mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"

# 1. 写入 Info.plist 并注入版本号
PLIST_SRC="${SCRIPT_DIR}/Info.plist"
if [[ ! -f "${PLIST_SRC}" ]]; then
  echo "[ERROR] Missing ${PLIST_SRC}" >&2
  exit 1
fi

python3 - "${PLIST_SRC}" "${CONTENTS_DIR}/Info.plist" "${SEMVER}" <<'PY'
import sys
from pathlib import Path

src, dst, ver = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
text = src.read_text(encoding="utf-8")
text = text.replace(
    "<key>CFBundleShortVersionString</key>\n  <string>1.0.0</string>",
    f"<key>CFBundleShortVersionString</key>\n  <string>{ver}</string>",
)
text = text.replace(
    "<key>CFBundleVersion</key>\n  <string>1.0.0</string>",
    f"<key>CFBundleVersion</key>\n  <string>{ver}</string>",
)
dst.write_text(text, encoding="utf-8")
PY

printf 'APPL????' > "${CONTENTS_DIR}/PkgInfo"

# 2. 拷贝二进制或生成模板占位说明
if [[ "${TEMPLATE_ONLY}" -eq 0 ]]; then
  if [[ ! -f "${BIN_DIR}/w2w-desktop" ]]; then
    echo "[ERROR] Cannot find w2w-desktop binary at ${BIN_DIR}/w2w-desktop" >&2
    echo "        Build first: cargo build --release -p w2w-desktop -p w2w-netcheck" >&2
    exit 1
  fi
  install -m 0755 "${BIN_DIR}/w2w-desktop" "${MACOS_DIR}/w2w-desktop"
  if [[ -f "${BIN_DIR}/w2w-netcheck" ]]; then
    install -m 0755 "${BIN_DIR}/w2w-netcheck" "${MACOS_DIR}/w2w-netcheck"
  fi
else
  cat > "${MACOS_DIR}/README-BUILD-ON-MACOS.txt" <<EOF
w2w macOS App Bundle Template (${VERSION})

This archive was assembled in template-only mode without compiled Darwin binaries.
To build the runnable macOS application on a Mac (or via GitHub Actions macos-14 / macos-13):

  cargo build --release -p w2w-desktop -p w2w-netcheck
  bash packaging/macos/package-macos.sh --version ${VERSION} --arch ${ARCH}
EOF
fi

# 3. 拷贝应用图标、文档与许可证
if [[ -f "${REPO_ROOT}/assets/icons/w2w.icns" ]]; then
  cp "${REPO_ROOT}/assets/icons/w2w.icns" "${RESOURCES_DIR}/w2w.icns"
fi
for doc in README.md LICENSE-MIT LICENSE-APACHE; do
  if [[ -f "${REPO_ROOT}/${doc}" ]]; then
    cp "${REPO_ROOT}/${doc}" "${RESOURCES_DIR}/${doc}"
  elif [[ -f "${REPO_ROOT}/packaging/${doc}" ]]; then
    cp "${REPO_ROOT}/packaging/${doc}" "${RESOURCES_DIR}/${doc}"
  fi
done

# 4. 隐私与敏感文件门禁扫描（确保绝不夹带私钥/证书/缓存/.env）
BAD_FILES="$(find "${APP_DIR}" \( \
  -name "*.key" -o -name "*.pem" -o -name "*.p12" -o -name "*.pfx" -o \
  -name "*.jks" -o -name "*.keystore" -o -name "*.mobileprovision" -o \
  -name "*.p8" -o -name ".env" -o -name ".env.*" -o -name ".cache" -o \
  -name "netcheck-results*.json" -o -name "netcheck-results*.csv" \
\) ! -name ".env.example" -print)"

if [[ -n "${BAD_FILES}" ]]; then
  echo "[ERROR] Privacy gate failed! Forbidden files detected in bundle:" >&2
  echo "${BAD_FILES}" >&2
  exit 1
fi

# 5. 代码签名（仅在 macOS 且非模板模式下执行）
if [[ "${TEMPLATE_ONLY}" -eq 0 && "$(uname -s 2>/dev/null || echo '')" == "Darwin" ]] && command -v codesign >/dev/null 2>&1; then
  if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
    echo "[w2w] Signing w2w.app with Developer ID identity..."
    codesign --deep --force --options runtime --timestamp --sign "${CODESIGN_IDENTITY}" "${APP_DIR}"
  else
    echo "[w2w] Applying ad-hoc signature to w2w.app (set CODESIGN_IDENTITY for Developer ID)..."
    codesign --deep --force --sign - "${APP_DIR}" || true
  fi
fi

# 6. 生成标准 .tar.gz
STAGE_TAR="${WORK_DIR}/tar-stage"
mkdir -p "${STAGE_TAR}"
cp -R "${APP_DIR}" "${STAGE_TAR}/w2w.app"
for doc in README.md LICENSE-MIT LICENSE-APACHE; do
  if [[ -f "${RESOURCES_DIR}/${doc}" ]]; then
    cp "${RESOURCES_DIR}/${doc}" "${STAGE_TAR}/${doc}"
  fi
done

if [[ "${TEMPLATE_ONLY}" -eq 1 ]]; then
  TAR_NAME="w2w-${VERSION}-macos-app-template.tar.gz"
else
  TAR_NAME="w2w-${VERSION}-macos-${ARCH}.tar.gz"
fi

tar -C "${STAGE_TAR}" -czf "${OUT_DIR}/${TAR_NAME}" .
echo "[w2w] Created ${OUT_DIR}/${TAR_NAME}"

# 7. 在 macOS 上额外生成标准 .dmg（包含 w2w.app 与 Applications 快捷方式）
if [[ "${TEMPLATE_ONLY}" -eq 0 && "${NO_DMG}" -eq 0 && "$(uname -s 2>/dev/null || echo '')" == "Darwin" ]] && command -v hdiutil >/dev/null 2>&1; then
  DMG_STAGE="${WORK_DIR}/dmg-stage"
  mkdir -p "${DMG_STAGE}"
  cp -R "${APP_DIR}" "${DMG_STAGE}/w2w.app"
  ln -s /Applications "${DMG_STAGE}/Applications"
  for doc in README.md LICENSE-MIT LICENSE-APACHE; do
    if [[ -f "${RESOURCES_DIR}/${doc}" ]]; then
      cp "${RESOURCES_DIR}/${doc}" "${DMG_STAGE}/${doc}"
    fi
  done

  DMG_NAME="w2w-${VERSION}-macos-${ARCH}.dmg"
  DMG_PATH="${OUT_DIR}/${DMG_NAME}"
  rm -f "${DMG_PATH}"
  hdiutil create \
    -volname "w2w ${VERSION}" \
    -srcfolder "${DMG_STAGE}" \
    -ov \
    -format UDZO \
    "${DMG_PATH}"
  echo "[w2w] Created ${DMG_PATH}"
elif [[ "${NO_DMG}" -eq 0 && "${TEMPLATE_ONLY}" -eq 0 ]]; then
  echo "[INFO] hdiutil is only available on macOS; skipped .dmg creation."
fi

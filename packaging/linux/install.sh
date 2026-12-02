#!/usr/bin/env bash
# ==============================================================================
# w2w Linux 安装 / 卸载脚本（纯相对路径与 XDG 标准目录）
# 支持从解压后的 Release 包目录或源码仓库 packaging/linux/ 目录运行
# 用法:
#   ./install.sh                    # 安装到 $HOME/.local（默认，无需 root）
#   ./install.sh --prefix "$DIR"    # 安装到指定前缀目录
#   ./install.sh --uninstall        # 卸载已安装的文件
# ==============================================================================
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${W2W_PREFIX:-${HOME}/.local}"
UNINSTALL=0

usage() {
  cat <<'EOF'
w2w Linux Installer

Usage:
  ./install.sh [OPTIONS]

Options:
  --prefix <dir>   Install prefix (default: $HOME/.local)
  --uninstall      Remove installed w2w binaries and desktop entry
  -h, --help       Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix)
      if [[ $# -lt 2 ]]; then
        echo "[ERROR] --prefix requires a directory argument" >&2
        exit 1
      fi
      PREFIX="$2"
      shift 2
      ;;
    --uninstall)
      UNINSTALL=1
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

BIN_DIR="${PREFIX}/bin"
SHARE_DIR="${XDG_DATA_HOME:-${PREFIX}/share}"
APP_DIR="${SHARE_DIR}/applications"
ICON_DIR="${SHARE_DIR}/icons/hicolor"
DOC_DIR="${SHARE_DIR}/doc/w2w"

# 若用户显式传了非默认 --prefix，桌面入口跟随该前缀的 share 目录
if [[ "${PREFIX}" != "${HOME}/.local" ]]; then
  SHARE_DIR="${PREFIX}/share"
  APP_DIR="${SHARE_DIR}/applications"
  ICON_DIR="${SHARE_DIR}/icons/hicolor"
  DOC_DIR="${SHARE_DIR}/doc/w2w"
fi

if [[ "${UNINSTALL}" -eq 1 ]]; then
  echo "[w2w] Uninstalling from ${PREFIX} ..."
  rm -f "${BIN_DIR}/w2w-desktop" "${BIN_DIR}/w2w-netcheck"
  rm -f "${APP_DIR}/w2w.desktop"
  rm -f "${ICON_DIR}/256x256/apps/w2w.png" "${ICON_DIR}/512x512/apps/w2w.png"
  rm -rf "${DOC_DIR}"
  if command -v update-desktop-database >/dev/null 2>&1 && [[ -d "${APP_DIR}" ]]; then
    update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1 && [[ -d "${ICON_DIR}" ]]; then
    gtk-update-icon-cache -f -t "${ICON_DIR}" >/dev/null 2>&1 || true
  fi
  echo "[w2w] Uninstall complete."
  exit 0
fi

# 探测二进制与 .desktop 源文件（兼容 Release 解压目录与源码仓库目录）
resolve_source_file() {
  local name="$1"
  shift
  for candidate in "$@"; do
    if [[ -f "${candidate}" ]]; then
      echo "${candidate}"
      return 0
    fi
  done
  return 1
}

REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." 2>/dev/null && pwd || echo "${SCRIPT_DIR}")"

DESKTOP_BIN="$(resolve_source_file "w2w-desktop" \
  "${SCRIPT_DIR}/w2w-desktop" \
  "${SCRIPT_DIR}/bin/w2w-desktop" \
  "${REPO_ROOT}/target/release/w2w-desktop" \
  "${REPO_ROOT}/target/x86_64-unknown-linux-gnu/release/w2w-desktop" \
  "${REPO_ROOT}/target/x86_64-unknown-linux-musl/release/w2w-desktop" || true)"

NETCHECK_BIN="$(resolve_source_file "w2w-netcheck" \
  "${SCRIPT_DIR}/w2w-netcheck" \
  "${SCRIPT_DIR}/bin/w2w-netcheck" \
  "${REPO_ROOT}/target/release/w2w-netcheck" \
  "${REPO_ROOT}/target/x86_64-unknown-linux-gnu/release/w2w-netcheck" \
  "${REPO_ROOT}/target/x86_64-unknown-linux-musl/release/w2w-netcheck" || true)"

DESKTOP_FILE="$(resolve_source_file "w2w.desktop" \
  "${SCRIPT_DIR}/w2w.desktop" \
  "${REPO_ROOT}/packaging/linux/w2w.desktop" || true)"

if [[ -z "${DESKTOP_BIN}" ]]; then
  echo "[ERROR] Cannot find w2w-desktop binary in current release package or target/release/." >&2
  echo "        If running from source, build first: cargo build --release -p w2w-desktop -p w2w-netcheck" >&2
  exit 1
fi

mkdir -p "${BIN_DIR}" "${APP_DIR}" "${DOC_DIR}"

echo "[w2w] Installing w2w-desktop -> ${BIN_DIR}/w2w-desktop"
install -m 0755 "${DESKTOP_BIN}" "${BIN_DIR}/w2w-desktop"

if [[ -n "${NETCHECK_BIN}" ]]; then
  echo "[w2w] Installing w2w-netcheck -> ${BIN_DIR}/w2w-netcheck"
  install -m 0755 "${NETCHECK_BIN}" "${BIN_DIR}/w2w-netcheck"
else
  echo "[WARN] w2w-netcheck binary not found, skipping."
fi

if [[ -n "${DESKTOP_FILE}" ]]; then
  echo "[w2w] Installing desktop entry -> ${APP_DIR}/w2w.desktop"
  install -m 0644 "${DESKTOP_FILE}" "${APP_DIR}/w2w.desktop"
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true
  fi
fi

ICON_256="$(resolve_source_file "w2w-icon-256.png" \
  "${SCRIPT_DIR}/icons/w2w-icon-256.png" \
  "${SCRIPT_DIR}/w2w-icon-256.png" \
  "${REPO_ROOT}/assets/icons/w2w-icon-256.png" || true)"
ICON_512="$(resolve_source_file "w2w-icon-512.png" \
  "${SCRIPT_DIR}/icons/w2w-icon-512.png" \
  "${SCRIPT_DIR}/w2w-icon-512.png" \
  "${REPO_ROOT}/assets/icons/w2w-icon-512.png" || true)"

if [[ -n "${ICON_256}" ]]; then
  mkdir -p "${ICON_DIR}/256x256/apps"
  install -m 0644 "${ICON_256}" "${ICON_DIR}/256x256/apps/w2w.png"
fi
if [[ -n "${ICON_512}" ]]; then
  mkdir -p "${ICON_DIR}/512x512/apps"
  install -m 0644 "${ICON_512}" "${ICON_DIR}/512x512/apps/w2w.png"
fi
if [[ -n "${ICON_256}" || -n "${ICON_512}" ]] && command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "${ICON_DIR}" >/dev/null 2>&1 || true
fi

for doc in README.md LICENSE-MIT LICENSE-APACHE; do
  DOC_SRC="$(resolve_source_file "${doc}" "${SCRIPT_DIR}/${doc}" "${REPO_ROOT}/${doc}" "${REPO_ROOT}/packaging/${doc}" || true)"
  if [[ -n "${DOC_SRC}" ]]; then
    install -m 0644 "${DOC_SRC}" "${DOC_DIR}/${doc}"
  fi
done

echo ""
echo "[w2w] Installation completed!"
case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    echo "[NOTE] ${BIN_DIR} is not in your PATH. Add the following line to your shell profile:"
    echo "       export PATH=\"${BIN_DIR}:\$PATH\""
    ;;
esac
echo ""
echo "[INFO] Linux permissions reminder:"
echo "  - X11: Works out of the box via XShm / XTest."
echo "  - Wayland: Requires xdg-desktop-portal + PipeWire (GNOME/KDE) and interactive confirmation per session."
echo "  - Firewall: Allow UDP 47820 (LAN discovery) and ephemeral UDP ports for P2P sessions."

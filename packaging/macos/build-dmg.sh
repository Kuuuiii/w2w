#!/usr/bin/env bash
# Thin wrapper delegating to package-macos.sh for building w2w.app + .dmg + .tar.gz
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec bash "${SCRIPT_DIR}/package-macos.sh" "$@"

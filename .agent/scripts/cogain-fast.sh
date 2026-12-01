#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${COGAIN_FAST_BIN:-${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast}"

if [ ! -x "$BIN" ]; then
  bash "$SCRIPT_DIR/ensure-rust-tools.sh" --quiet
fi

exec "$BIN" "$@"

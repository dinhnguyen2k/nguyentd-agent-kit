#!/usr/bin/env bash
set -euo pipefail

BIN="${COGAIN_FAST_BIN:-${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast}"

if [ ! -x "$BIN" ]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  bash "$SCRIPT_DIR/ensure-rust-tools.sh" --quiet
fi

exec "$BIN" "$@"

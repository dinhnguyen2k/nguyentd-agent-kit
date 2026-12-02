#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
CRATE_DIR="$ROOT/.agent/tools/cogain-fast"
BIN="${COGAIN_FAST_BIN:-${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast}"

is_stale=0
if [ ! -x "$BIN" ]; then
  is_stale=1
elif [ "$CRATE_DIR/Cargo.toml" -nt "$BIN" ]; then
  is_stale=1
elif [ -d "$CRATE_DIR/src" ] && [ -n "$(find "$CRATE_DIR/src" -type f -name '*.rs' -newer "$BIN" -print -quit 2>/dev/null)" ]; then
  is_stale=1
fi

if [ "$is_stale" -eq 1 ]; then
  bash "$SCRIPT_DIR/ensure-rust-tools.sh" --quiet
fi

exec "$BIN" "$@"

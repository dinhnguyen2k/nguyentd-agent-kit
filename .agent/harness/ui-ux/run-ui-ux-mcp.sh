#!/usr/bin/env bash
set -euo pipefail

BIN="${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}"
if [ -x "$BIN" ]; then
  exec "$BIN" ui-mcp "$@"
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
if [ -f "$REPO_ROOT/.agent/scripts/cogain-fast.sh" ]; then
  exec bash "$REPO_ROOT/.agent/scripts/cogain-fast.sh" ui-mcp "$@"
fi

exec "$BIN" ui-mcp "$@"

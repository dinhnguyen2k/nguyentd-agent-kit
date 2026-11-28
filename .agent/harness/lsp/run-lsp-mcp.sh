#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AGY_LSP_HOME="${AGY_LSP_HOME:-$HOME/.local/share/agy-lsp}"
BRIDGE="$AGY_LSP_HOME/bin/cogain-mcp-bridge"
if [ -x "$BRIDGE" ]; then
  exec "$BRIDGE" "$@"
fi
exec node "$SCRIPT_DIR/stdio-proxy.mjs" "$@"

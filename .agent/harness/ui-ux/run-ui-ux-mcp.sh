#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
UI_SERVER="$REPO_ROOT/.agent/harness/ui-ux/mcp-server.mjs"
if [ ! -f "$UI_SERVER" ]; then
  UI_SERVER="$SCRIPT_DIR/mcp-server.mjs"
fi

if ! command -v node >/dev/null 2>&1; then
  echo "ui-ux MCP: thiếu Node.js trong PATH" >&2
  exit 1
fi

exec node "$UI_SERVER" "$@"

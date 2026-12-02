#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
UI_HOME="${AGY_UI_UX_HOME:-$HOME/.local/share/agy-ui-ux}"
MCP_SCHEMA_DIR="${AGY_MCP_SCHEMA_DIR:-$HOME/.gemini/antigravity-cli/mcp/ui-ux}"
AGY_MCP_CONFIG="${AGY_MCP_CONFIG:-$HOME/.gemini/config/mcp_config.json}"
COGAIN_FAST_BIN="${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}"

mkdir -p "$UI_HOME" "$HOME/.local/bin" "$MCP_SCHEMA_DIR"

bash "$REPO_ROOT/.agent/scripts/ensure-rust-tools.sh"

rm -f "$UI_HOME"/*.mjs
chmod +x "$SCRIPT_DIR/run-ui-ux-mcp.sh"
cp -f "$SCRIPT_DIR/run-ui-ux-mcp.sh" "$UI_HOME/"
chmod +x "$UI_HOME/run-ui-ux-mcp.sh"

rm -f "$HOME/.local/bin/cogain-ui" "$HOME/.local/bin/cogain-ui-mcp"
ln -sf "$COGAIN_FAST_BIN" "$HOME/.local/bin/cogain-ui"
ln -sf "$COGAIN_FAST_BIN" "$HOME/.local/bin/cogain-ui-mcp"

"$COGAIN_FAST_BIN" ui-mcp --install-schemas "$MCP_SCHEMA_DIR"

mkdir -p "$(dirname "$AGY_MCP_CONFIG")"
if [[ ! -f "$AGY_MCP_CONFIG" ]]; then
  printf '{"mcpServers":{}}\n' > "$AGY_MCP_CONFIG"
fi
if command -v jq >/dev/null 2>&1; then
  TMP_CFG="$(mktemp)"
  jq --arg cmd "$UI_HOME/run-ui-ux-mcp.sh" \
    '.mcpServers = (.mcpServers // {}) | .mcpServers["ui-ux"] = {"command": $cmd, "disabled": false}' \
    "$AGY_MCP_CONFIG" > "$TMP_CFG" && mv "$TMP_CFG" "$AGY_MCP_CONFIG"
elif command -v node >/dev/null 2>&1; then
  node -e 'const fs=require("fs");const [p,cmd]=process.argv.slice(1);const j=JSON.parse(fs.readFileSync(p,"utf8"));j.mcpServers=j.mcpServers||{};j.mcpServers["ui-ux"]={command:cmd,disabled:false};fs.writeFileSync(p,JSON.stringify(j,null,2)+"\n");' "$AGY_MCP_CONFIG" "$UI_HOME/run-ui-ux-mcp.sh"
else
  echo "WARNING: Cần jq hoặc node để đăng ký ui-ux vào $AGY_MCP_CONFIG" >&2
fi

echo "Installed AGY UI-UX MCP schemas into $MCP_SCHEMA_DIR, registered ui-ux in $AGY_MCP_CONFIG, and linked $HOME/.local/bin/cogain-ui."

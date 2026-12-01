#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
UI_HOME="${AGY_UI_UX_HOME:-$HOME/.local/share/agy-ui-ux}"
MCP_SCHEMA_DIR="${AGY_MCP_SCHEMA_DIR:-$HOME/.gemini/antigravity-cli/mcp/ui-ux}"
COGAIN_FAST_BIN="${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}"

mkdir -p "$UI_HOME" "$HOME/.local/bin" "$MCP_SCHEMA_DIR"

bash "$REPO_ROOT/.agent/scripts/ensure-rust-tools.sh"

chmod +x "$SCRIPT_DIR/run-ui-ux-mcp.sh"
cp -f "$SCRIPT_DIR/run-ui-ux-mcp.sh" "$UI_HOME/"
chmod +x "$UI_HOME/run-ui-ux-mcp.sh"

rm -f "$HOME/.local/bin/cogain-ui"
cat > "$HOME/.local/bin/cogain-ui" <<'EOF'
#!/usr/bin/env bash
exec "${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}" ui "$@"
EOF
chmod +x "$HOME/.local/bin/cogain-ui"

"$COGAIN_FAST_BIN" ui-mcp --install-schemas "$MCP_SCHEMA_DIR"
echo "Installed AGY UI-UX MCP schemas into $MCP_SCHEMA_DIR and $HOME/.local/bin/cogain-ui."

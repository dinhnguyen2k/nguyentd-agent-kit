#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UI_HOME="${AGY_UI_UX_HOME:-$HOME/.local/share/agy-ui-ux}"
MCP_SCHEMA_DIR="${AGY_MCP_SCHEMA_DIR:-$HOME/.gemini/antigravity-cli/mcp/ui-ux}"

mkdir -p "$UI_HOME" "$HOME/.local/bin" "$MCP_SCHEMA_DIR"
chmod +x "$SCRIPT_DIR/run-ui-ux-mcp.sh" "$SCRIPT_DIR/ui-cli.mjs" "$SCRIPT_DIR/mcp-server.mjs"

cp -f "$SCRIPT_DIR/engine.mjs" "$SCRIPT_DIR/tools-schema.mjs" "$SCRIPT_DIR/mcp-server.mjs" "$SCRIPT_DIR/ui-cli.mjs" "$SCRIPT_DIR/run-ui-ux-mcp.sh" "$UI_HOME/"
chmod +x "$UI_HOME/run-ui-ux-mcp.sh" "$UI_HOME/ui-cli.mjs" "$UI_HOME/mcp-server.mjs"
ln -sfn "$UI_HOME/ui-cli.mjs" "$HOME/.local/bin/cogain-ui"

node -e '
  const { writeFileSync, mkdirSync } = require("node:fs");
  const { join } = require("node:path");
  const { pathToFileURL } = require("node:url");
  (async () => {
    const { TOOLS } = await import(pathToFileURL(process.argv[1]).href);
    const outDir = process.argv[2];
    mkdirSync(outDir, { recursive: true });
    for (const tool of TOOLS) {
      const schema = {
        name: tool.name,
        description: tool.description,
        parameters: tool.inputSchema,
      };
      writeFileSync(join(outDir, `${tool.name}.json`), JSON.stringify(schema));
    }
    console.log(`Installed ${TOOLS.length} AGY UI-UX MCP schema(s) into ${outDir} and cogain-ui CLI.`);
  })();
' "$SCRIPT_DIR/tools-schema.mjs" "$MCP_SCHEMA_DIR"

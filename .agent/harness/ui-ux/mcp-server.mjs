#!/usr/bin/env node
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
import { TOOLS } from "./tools-schema.mjs";
import {
  inspectAppPalette,
  catalogUiPrimitives,
  calculateViewportBudget,
  auditTsxUx,
  validateUxBlueprint,
} from "./engine.mjs";

async function loadMcpSdk() {
  const agyLspHome = process.env.AGY_LSP_HOME || join(homedir(), ".local", "share", "agy-lsp");
  const candidates = [
    join(agyLspHome, "node_modules", "@modelcontextprotocol", "sdk", "package.json"),
    join(process.cwd(), "node_modules", "@modelcontextprotocol", "sdk", "package.json"),
  ];
  for (const pkgPath of candidates) {
    if (!existsSync(pkgPath)) continue;
    const sdkRoot = dirname(pkgPath);
    const serverMod = await import(pathToFileURL(join(sdkRoot, "dist", "esm", "server", "index.js")).href);
    const stdioMod = await import(pathToFileURL(join(sdkRoot, "dist", "esm", "server", "stdio.js")).href);
    const typesMod = await import(pathToFileURL(join(sdkRoot, "dist", "esm", "types.js")).href);
    return {
      Server: serverMod.Server,
      StdioServerTransport: stdioMod.StdioServerTransport,
      CallToolRequestSchema: typesMod.CallToolRequestSchema,
      ListToolsRequestSchema: typesMod.ListToolsRequestSchema,
    };
  }
  const req = createRequire(import.meta.url);
  const serverMod = await import(pathToFileURL(req.resolve("@modelcontextprotocol/sdk/server/index.js")).href);
  const stdioMod = await import(pathToFileURL(req.resolve("@modelcontextprotocol/sdk/server/stdio.js")).href);
  const typesMod = await import(pathToFileURL(req.resolve("@modelcontextprotocol/sdk/types.js")).href);
  return {
    Server: serverMod.Server,
    StdioServerTransport: stdioMod.StdioServerTransport,
    CallToolRequestSchema: typesMod.CallToolRequestSchema,
    ListToolsRequestSchema: typesMod.ListToolsRequestSchema,
  };
}

const { Server, StdioServerTransport, CallToolRequestSchema, ListToolsRequestSchema } = await loadMcpSdk();

const server = new Server({ name: "cogain-ui-ux", version: "1.0.0" }, { capabilities: { tools: {} } });

server.setRequestHandler(ListToolsRequestSchema, async () => ({ tools: TOOLS }));

server.setRequestHandler(CallToolRequestSchema, async (request) => {
  const { name, arguments: args = {} } = request.params;
  try {
    let result;
    if (name === "inspect_app_palette") result = inspectAppPalette(args);
    else if (name === "catalog_ui_primitives") result = catalogUiPrimitives(args);
    else if (name === "calculate_viewport_budget") result = calculateViewportBudget(args);
    else if (name === "audit_tsx_ux") result = auditTsxUx(args);
    else if (name === "validate_ux_blueprint") result = validateUxBlueprint(args);
    else {
      return { isError: true, content: [{ type: "text", text: `Unknown tool: ${name}` }] };
    }
    return { content: [{ type: "text", text: JSON.stringify(result, null, 2) }] };
  } catch (err) {
    return {
      isError: true,
      content: [{ type: "text", text: `Error: ${err instanceof Error ? err.message : String(err)}` }],
    };
  }
});

const transport = new StdioServerTransport();
await server.connect(transport);

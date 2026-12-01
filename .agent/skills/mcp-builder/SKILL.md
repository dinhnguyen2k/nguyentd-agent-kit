---
name: mcp-builder
description: "Use when designing, reviewing, or implementing Model Context Protocol servers, tools, resources, or read/write permission boundaries."
metadata:
  category: "tools"
  version: "5.0.0"
---

# MCP Builder

Follow `.agent/knowledge/skill-governance.json` (`mcpPilot`): keep external MCP servers read-only by default, validate inputs strictly, never expose production write scopes or direct canonical skill writes.
For Cogain's reference zero-dep stdio MCP architecture, inspect `.agent/harness/ui-ux/mcp-server.mjs` and `.agent/harness/ui-ux/tools-schema.mjs`.

## Reference
- Consolidated MCP design, transport, schema, URI, error & security checklist: [MCP Design Checklist](references/mcp-design-checklist.md)

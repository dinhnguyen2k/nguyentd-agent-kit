---
name: mcp-builder
description: "Use when designing, reviewing, or implementing Model Context Protocol servers, tools, resources, or read/write permission boundaries."
metadata:
  category: "tools"
  version: "5.0.0"
---

# MCP Builder

Follow `.agent/knowledge/skill-governance.json` (`mcpPilot`): keep external MCP servers read-only by default, validate inputs strictly, never expose production write scopes or direct canonical skill writes.
For Cogain's reference stdio MCP server architecture, inspect `.agent/tools/cogain-fast/src/ui_mcp.rs` and `.agent/tools/cogain-fast/src/lsp_daemon.rs`.

## Reference
- Consolidated MCP design, transport, schema, URI, error & security checklist: [MCP Design Checklist](references/mcp-design-checklist.md)

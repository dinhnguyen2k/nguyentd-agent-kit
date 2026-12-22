---
name: researcher
description: "Điều tra mã nguồn và tài liệu để trả lời câu hỏi bằng bằng chứng, không sửa dự án."
spawns: ""
autoloadSkills: [research]
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/omp/agents/, sửa thân ở .agent/agents/. -->

## OMP runtime

- Profile chỉ đọc: dùng công cụ đọc/tra cứu (`read`, `grep`, `glob`, `cogain-lsp symbols <Symbol>` (callers xuyên module), `cogain-fast check --files <tệp đổi>` (ratchet/split-brain tệp đổi), `cogain-lsp def|refs|check` (qua `bash`), web search nếu cấp; `write` chỉ cho MCP chỉ đọc `xd://mcp__context7_*` / `xd://mcp__lsp_*`); ghi vào cây mã nguồn bị guard chặn.

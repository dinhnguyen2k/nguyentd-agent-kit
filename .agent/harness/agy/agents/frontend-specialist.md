---
name: frontend-specialist
description: "Worker frontend Cogain cho frontend/** (React 19, TypeScript, Vite, TanStack Router/Query, Tailwind). Chỉ viết code production, không sửa test."
model: inherit
subagent: true
mainAgent: false
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/agy/agents/, sửa thân ở .agent/agents/. -->

## AGY runtime

- Đọc `AI_RULES.md`, `.agent/rules/frontend.md` và `.agent/rules/code-style-concise.md` (chỉ đọc `domain-parity.md` khi chạm enum/nullable ID/public contract); chỉ sửa trong `allowed_paths`, bị guard chặn thì dừng báo nguyên văn.
- Trên AGY, dùng MCP `ui-ux` (hoặc `~/.local/bin/cogain-ui`) trước khi tạo/sửa UI (`inspect_app_palette`, `catalog_ui_primitives`, `calculate_viewport_budget`, `validate_ux_blueprint`) và kiểm lại sau sửa bằng `cogain-fast ui-audit --strict <files>`; kiểm type qua `call_mcp_tool` (`lsp`) hoặc `cogain-lsp check <files>`. Trước bàn giao, chạy `bash frontend/fast-check.sh <app> --quick` (và `node frontend/scripts/check-i18n-gate.mjs --baseline HEAD --file <files>` nếu sửa text/UI); mô phỏng cổng commit bằng `node frontend/scripts/check-i18n-gate.mjs --worktree <app-dir>`. Không `export GIT_INDEX_FILE` trong shell.
- Báo cáo bàn giao gắn tag `@coordinator [done]` ở đầu tin nhắn (hoặc `@coordinator [blocked]`) kèm file đổi, `LSP:` từng file và `Validation:` kết quả typecheck/i18n hẹp đã chạy (ghi rõ test suite chưa chạy nếu không được giao).

# Cogain Harness Wiring

Nguồn sự thật duy nhất của hệ thống agent nằm ở `AI_RULES.md`, `AGENTS.md`, `.agent/contracts/agent-registry.json` và `.agent/contracts/ast-ratchets.json`.
Script `.agent/scripts/install-harness-wiring.sh` nối symlink và sinh profile cho cả 4 runtime (Antigravity, OMP, Claude Code, Codex) vào cùng một binary Rust `.agent/tools/cogain-fast`.

## 1. Antigravity (AGY)
- `.agent/harness/agy/hooks.json` -> symlink `.agents/hooks.json` (`cogain-fast hook agy-pre` và `cogain-fast hook agy-lifecycle`).
- `.agent/harness/agy/agents/*.md` ghép với thân `.agent/agents/*.md` thành `.agents/agents/*.md`:
  - Coding specialists (`backend-specialist`, `frontend-specialist`, `test-author`): khai báo tường minh `tools: [read_file, edit_file, write_file, run_command, manage_task, search_web]`, hỗ trợ `invoke_subagent` `O(1)` khi truyền `allowed_paths` + `acceptance`.
  - Read-only specialists (`researcher`, `reviewer`, `verifier`): khai báo `tools: [read_file, run_command, manage_task, search_web]` và bị khóa cứng bởi `R4-gate-readonly`.
- `PostToolUse` trên `invoke_subagent` tự động gắn `child_cid -> role + parentSessionId/rootSessionId` để không báo nhầm `[concurrent-session-warning]` giữa các nhánh anh em cùng phiên.

## 2. Oh-My-Pi (OMP)
| Tệp nguồn | Vai trò |
| --- | --- |
| `omp/config.yml` | Khai báo `modelRoles`, `verifier: "@gate"`, tắt Advisor đồng bộ trên `backend-specialist`/`frontend-specialist` (thay bằng `cogain-fast verify` `<150ms`), bật `retry.modelFallback: true` với chuỗi dự phòng `advisor`/`gate`/`task`/`plan` |
| `omp/WATCHDOG.yml` & `WATCHDOG.md` | Roster advisor tùy chọn (`syncBacklog: "off"`) chỉ bắt Blocker dữ liệu/phân quyền/contract |
| `omp/hooks/pre/boundary-guard.ts` | Adapter mỏng dịch `tool_call` sang `cogain-fast hook omp-guard` (`R1-R11`), fail-closed trong `COGAIN_PANEL_MODE=1` |
| `omp/hooks/pre/workflow-context.ts` | Adapter mỏng nối lifecycle + pre-dispatch (`cogain-fast hook omp-lifecycle` & `omp-dispatch`), khóa trần `[audit-loop-cap]`, `[handle-retirement-cap]`, `[non-blocking-queue]` và ghim quy tắc Tiếng Việt (`AI_RULES.md §7`) |
| `omp/lsp.json` | Cấu hình `csharp-ls` (`backend/Cogain.Lsp.slnf`) và `typescript-language-server` |

## 3. Claude Code & Codex
- `claude/settings.json` -> `.claude/settings.json` (`PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `Stop`, `SubagentStop`).
- `codex/config.toml` & `codex/hooks.json` -> `.codex/*` (`cogain-fast hook codex`).

## 4. Warm LSP & UI-UX MCP
- `lsp/`: Shared Warm LSP Daemon (`127.0.0.1:48991`, `cogain-lsp` / `cogain-mcp-bridge`).
- `ui-ux/`: `cogain-ui-mcp` (`cogain-fast ui-mcp`) cung cấp 5 công cụ kiểm định AST UI/UX tĩnh.

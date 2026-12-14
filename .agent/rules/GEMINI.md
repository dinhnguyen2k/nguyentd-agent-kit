---
trigger: always_on
---

# AGY Runtime Extension

Tuân `AI_RULES.md` và `AGENTS.md`; báo trung thực mọi lỗi tool/build/test.

- **Điều phối**: `DEEP`, `Gap-Auditor`, logic phức tạp (DB tx, Saga/compensation, quyền, kỳ lương, contract chung) và `verifier` dùng model phiên chính (`swarm add` bỏ `model`, `invoke_subagent` `Model: "inherit"`). Đọc đơn giản dùng `invoke_subagent`; mọi vai trò ghi mã/test hoặc chạy kiểm định (`backend-specialist`, `frontend-specialist`, `test-author`, `verifier`) ở cả Plan và Execution Mode **qua `swarm add`** (tiền tố `be1-`, `fe1-`, `ver1-`, kèm `allowed_paths` + `acceptance`, `@coordinator [done|blocked]`, không thêm `monitor`/`narrator`). Kiểm `get_diagnostics` trước `swarm kill`; phiên sửa song song tách worktree bằng `cogain-fast treehouse`.
- **Kiểm tra & Đọc**: `lsp-circuit` `CLOSED` -> `get_diagnostics`/`cogain-lsp check`; `OPEN` -> build/typecheck hẹp + `rg` caller (chỉ ở lượt triển khai). Gom song song `read_file` độc lập (`<= 800` dòng/`45 KB`), tránh MCP `filesystem` để đọc; đọc `.agent/rules/{backend,frontend}.md` trước lần sửa đầu.
- **Hook**: `.agent/harness/agy/hooks.json` -> `cogain-fast hook agy-pre|agy-lifecycle`; bảo trì `.agent/` theo `/upgrade-agent`.

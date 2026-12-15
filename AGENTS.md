# Cogain Agent Entry

`AGENTS.md` là entry bootstrap duy nhất (`CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` là symlink).
Luật chuẩn duy nhất: @AI_RULES.md

Nếu nội dung `AI_RULES.md` chưa có trong context, đọc trực tiếp `AI_RULES.md` trước quyết định thiết kế, sửa mã hoặc giao việc.
Chỉ nạp `.agent/rules/` và `.agent/skills/` khi đổi được quyết định; không đọc lại nguồn chưa đổi đã có trong context.

## Định tuyến & Phiên
- `backend/**` -> `backend-specialist`; `frontend/**` -> `frontend-specialist`; liên phân hệ/rủi ro cao -> `.agent/workflows/orchestrate.md`; workflow theo `.agent/workflows/<name>.md` (tra `.agent/workflows/README.md` nếu thiếu).
- Trước khi dò nhiều tệp hoặc giao việc: chạy `cogain-fast slice <entity|symbol>` (1 bước lấy shards + callers + ratchets); trước bàn giao chạy `cogain-fast verify [--build] --files <f1,f2>` (`dotnet test --filter` kèm `-nodeReuse:false`); nhiều phiên chạy song song phải tách worktree bằng `cogain-fast treehouse`. Tra cứu dùng `read_file`, `rg`, `jq`, `lsp`, `context7`, `cogain-fast <subcmd>`; nghiên cứu sâu theo `.agent/skills/research/SKILL.md`, tránh `python3 -c`/`node -e` ad-hoc.
- Tài liệu `.planning/codebase/` chỉ nạp theo nhu cầu: `STRUCTURE`/`CONVENTIONS` (module mới), `ARCHITECTURE`/`INTEGRATIONS` (liên dịch vụ/auth/broker/gRPC), `CONCERNS` (bề mặt rủi ro).
- Phiên làm tính năng không sửa `.agent/**`; ghi ma sát vào `.agent/reports/agent-friction.jsonl`, ghi lời sửa/quyết định người dùng theo khóa bất biến qua `cogain-fast feedback add --source user-correction|user-decision --invariant <key> [--repeated]` để kết tinh trong `/upgrade-agent`.
- Ranh giới cưỡng chế: `.agent/contracts/agent-registry.json` và `.agent/tools/cogain-fast/src/guard.rs`.

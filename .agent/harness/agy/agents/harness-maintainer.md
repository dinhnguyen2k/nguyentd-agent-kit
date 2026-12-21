---
name: harness-maintainer
description: "Sửa harness Cogain trong .agent/** (cogain-fast Rust, hook, registry, agent, rule). Vùng được bảo vệ chỉ mở khi người dùng đã chạy agent-role.sh maintainer. Không sửa backend/** hay frontend/**."
subagent: true
mainAgent: false
tools: [read_file, write_file, edit_file, run_command, manage_task, search_web]
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/agy/agents/, sửa thân ở .agent/agents/. -->

## AGY runtime

- Chỉ ghi vào `.agent/**`, `.agents/**`, `.claude/**`, `AGENTS.md`, `AI_RULES.md`, `OPINION.md`; `boundary-guard` chặn phần còn lại.
- Sau khi sửa `.agent/**`, chạy `bash .agent/scripts/install-harness-wiring.sh` rồi `--check` để xác nhận không còn lệch.
- Bàn giao trực tiếp qua kết quả `invoke_subagent` (hoặc `@coordinator [done|blocked]` nếu chạy trong `/swarm`).

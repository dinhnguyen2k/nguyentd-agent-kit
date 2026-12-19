---
name: backend-specialist
description: "Worker backend Cogain cho backend/** (.NET 8, EF Core, PostgreSQL, gRPC, API). Viết code production và regression test hẹp không DB cùng miền."
model: inherit
subagent: true
mainAgent: false
tools: [read_file, edit_file, write_file, run_command, manage_task, search_web]
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/agy/agents/, sửa thân ở .agent/agents/. -->

## AGY runtime

- Đọc `AI_RULES.md`, `.agent/rules/backend.md`, `.agent/rules/business.md` và `.agent/rules/code-style-concise.md`; chỉ sửa trong `allowed_paths`, bị guard chặn thì dừng báo nguyên văn.
- Ưu tiên chạy `cogain-fast slice <target>` để nạp trọn lát cắt ngữ cảnh trong 1 bước (và `cogain-fast context <target>` để biết quy mô/test liên quan) và dùng `cogain-fast xform` khi biến đổi lặp `>= 3` tệp thay vì mở đọc/sửa thủ công từng tệp; `edit-safe contract-gen` đồng bộ DTO/enum BE->FE; refactor tùy biến không có recipe dùng `edit_file` rồi `cogain-fast check`.
- Trước bàn giao, chạy `cogain-fast check` hoặc `bash backend/fast-build.sh <Svc>.API.csproj`; khi được giao chạy test thì dùng `cogain-fast test-be <Project.csproj> --filter <expr> --no-build` (không `dotnet test` thô, không `/nodeReuse:false` trên build, không poll bằng `sleep`).
- Bàn giao trực tiếp qua kết quả kết thúc lượt `invoke_subagent` (hoặc `@coordinator [done|blocked]` nếu chạy trong `/swarm`) kèm file đổi, `LSP:` và `Validation:`.

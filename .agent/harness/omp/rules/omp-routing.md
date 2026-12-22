---
description: "OMP Main runtime extensions: Warm LSP, dispatch gate, handle cap, stage-gated verification & non-blocking queue."
alwaysApply: true
agents: main
---

# Mở rộng Runtime OMP (chỉ phiên chính)

Cơ chế riêng của OMP:

1. **5 Động Từ Chuẩn (`cogain-fast`) & Warm LSP**: Trước bàn giao, ưu tiên 1 lệnh `cogain-fast check --build --files <f1,f2>` (gộp Salsa Early Cutoff + ratchets + i18n + Warm LSP + ui-audit + `check-fe`/`build-be` + ProofLedger); mọi lệnh `dotnet test --filter` bắt buộc thêm `-nodeReuse:false` để không để lại tiến trình `MSBuild /nodemode` nền (hoặc dùng `cogain-fast test-be ... --no-build`). Tra cứu `cogain-lsp symbols <Query>` là bước đầu trước khi dò tệp hoặc giao việc; sau 4 lệnh tìm kiếm thô liên tiếp hook nhắc `[KIT-ACCEL]`, phải đổi cách làm ngay.
2. **Contract giao việc**: brief `task` cho `backend-specialist`, `frontend-specialist`, `test-author` gồm `# Goal` (trong `context`), `# Target` (đường dẫn sửa) và `# Acceptance` (lệnh kiểm + kết quả), hoặc khai `contract_ref` (+ `contract_version` nếu có) trỏ TASK tồn tại có owner khớp agent được giao. Gate `workflow-context.ts` (task) và `boundary-guard.ts` (`invoke_subagent`/`swarm`) đọc gộp `context` + `task`, kiểm `# Target` nằm trong `write_paths` của role trong `agent-registry.json`. Ngân sách dò tìm của Main: `read`/`grep`/`glob`/`ast_grep`/`eval`/bash đọc (trừ lệnh kiểm tra/build) liên tiếp không có `task` thì hook nhắc ở lượt 6 và chặn ở lượt 10; giao `scout`/`researcher` (dò rộng) hoặc `architect` (quyết định) để tiếp tục.
3. **Giới hạn handle**: `workflow-context.ts` chặn `write agent://<id>` từ vòng thứ 3; quá 2 vòng mở worker sạch kèm tóm tắt delta. Cấm ACK rỗng hoặc `<irc>` trùng `async-result`.
4. **Teamwork & Cổng test**: Shard tối đa 2-3 aggregate đơn giản (~8-12 tệp) trên `allowed_paths` rời nhau; xong mã + dọn API cũ mới mở test tổng; đóng băng ghi khi build/test; đúng 1 `verifier` chạy `ci-parity.sh` (tránh tranh `ci-parity.lock`), sau đó fan-out `--no-build` (`<= 2` Pure Unit `MaxParallelThreads=4`, đúng `1` Testcontainers tuần tự `MaxParallelThreads=2`, không chồng `tsgo`).
5. **Xuyên suốt & Ngôn ngữ**: Hook `workflow-context.ts` chặn `ask` đồng bộ khi còn nhánh độc lập (treo riêng Vùng Đỏ vào `Hộp thư Quyết định`). Qua mọi `/compact` giữ Tiếng Việt có dấu (`AI_RULES.md` §7).

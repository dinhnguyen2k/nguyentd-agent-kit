---
description: "OMP Main runtime extensions: Warm LSP, dispatch-contract hook, handle cap, stage-gated verification & non-blocking queue."
alwaysApply: true
agents: main
---

# Mở rộng Runtime OMP (chỉ phiên chính)

Luật gốc và quyền tuân `AI_RULES.md` và `AGENTS.md`. Cơ chế riêng của OMP:

1. **5 Động Từ Chuẩn (`cogain-fast`) & Warm LSP**: Trước khi chạy chuỗi `grep`/`read` dò tệp hoặc giao việc, chạy `cogain-fast context <entity|symbol>` (`<120ms`, gồm Blast-Radius P0 + X-Ray). Trước bàn giao, ưu tiên 1 lệnh `cogain-fast check --build --files <f1,f2>` (gộp Salsa Early Cutoff + ratchets + i18n + Warm LSP + ui-audit + `check-fe`/`build-be` + ProofLedger); mọi lệnh `dotnet test --filter` bắt buộc thêm `-nodeReuse:false` để không để lại tiến trình `MSBuild /nodemode` nền (hoặc dùng `cogain-fast test-be ... --no-build`). Bổ sung: `cogain-fast context` KHÔNG trả nội dung mã nên đọc mã dùng tool `read` native; "ai gọi/định nghĩa ở đâu" dùng `cogain-lsp`/`cogain-fast slice`; cấm `eval`/`bash` (`cat`, `sed`, `node -e`, `python3 -c`) để đọc hoặc lọc tệp. Sau 4 lệnh tìm kiếm thô liên tiếp hook nhắc `[KIT-ACCEL]`, phải đổi cách làm ngay.
2. **Contract giao việc**: TASK lưu đĩa truyền đúng 2 dòng `contract_ref` và `contract_version` cho hook `dispatch-contract.ts`; `BuildFix` thuần giữ nguyên phạm vi dùng block `json dispatch-contract` inline không tăng version.
3. **Giới hạn handle**: Tối đa 2 vòng `write agent://<id>` trên 1 handle (`workflow-context.ts` chặn từ vòng 3); quá 2 vòng mở worker sạch kèm tóm tắt delta. Cấm ACK rỗng hoặc `<irc>` trùng `async-result`.
4. **Teamwork & Cổng test**: Shard tối đa 2-3 aggregate đơn giản (~8-12 tệp) trên `allowed_paths` rời nhau; xong mã + dọn API cũ mới mở test tổng; đóng băng ghi khi build/test; đúng 1 `verifier` chạy `ci-parity.sh` (tránh tranh `ci-parity.lock`), sau đó fan-out `--no-build` (`<= 2` Pure Unit `MaxParallelThreads=4`, đúng `1` Testcontainers tuần tự `MaxParallelThreads=2`, không chồng `tsgo`).
5. **Xuyên suốt & Ngôn ngữ**: Nối tiếp hạng mục sẵn sàng trong cùng lượt; hook chặn `ask` đồng bộ khi còn nhánh độc lập (treo riêng Vùng Đỏ vào `Hộp thư Quyết định`). Qua mọi `/compact` giữ Tiếng Việt có dấu (`AI_RULES.md` §8).

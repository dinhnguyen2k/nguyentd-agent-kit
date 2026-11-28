---
trigger: always_on
---

# AGY Runtime Extension

Nguồn luật duy nhất là `AI_RULES.md` và `AGENTS.md`.
Báo cáo trung thực mọi lỗi công cụ, build hoặc test, kể cả khi kết quả đó làm hỏng kết luận trước đó.

## Điều phối Specialist & Chính sách Chọn Model Theo Độ Khó

- **Ưu tiên Độ sâu & Độ chính xác theo Độ khó Tác vụ**:
  - Với nghiên cứu `EXHAUSTIVE` / `DEEP`, nhánh kiểm toán đối kháng (`Gap-Auditor`), thiết kế/triển khai logic phức tạp (giao dịch DB, `Saga` / bù trừ liên dịch vụ, phân quyền, báo cáo kỳ lương, hợp đồng dùng chung) hoặc kiểm định sâu: **ưu tiên giữ nguyên model mạnh của phiên chính** (`swarm` `action: "add"` bỏ tham số hạ model để kế thừa model của phiên chính, hoặc `invoke_subagent` `Model: "inherit"`).
  - Chỉ ghim `model: "gemini-4-hydrogen-high"` khi cần tăng tốc cho các tác vụ quét sơ bộ đơn giản, `CONVERGENT` hẹp, hoặc sửa cơ học đồng loạt có công thức đã khóa cứng hoàn toàn.
  - Mở đọc `.agent/skills/research/SKILL.md` trước khi giao nghiên cứu (`FOCUSED` 1-2 nhánh hoặc `DEEP` đa nhánh theo `.agent/skills/research/references/deep.md`). Đặt tiền tố tên mới theo đợt (`res1`, `res2`, `gap1`...) khi gọi `swarm` để tránh trùng tên cũ.
  - Khi chỉ xử lý 1 nhánh đơn giản (`<= 2` tệp cùng miền), ưu tiên `invoke_subagent` (`Model: "inherit"`) để dùng sẵn `call_mcp_tool` (`lsp` -> `get_diagnostics`) không qua bảng tin. Nếu gọi `>= 3` nhánh song song bị `initialized by another opener`, gọi bù đúng nhánh trượt.
- Trong `brief` của `swarm add`, yêu cầu worker đọc `.agents/agents/<role>.md` cùng `AI_RULES.md`, ghi rõ `allowed_paths` + `acceptance` (với nhánh viết code), không tự thêm `monitor`/`narrator` trừ khi user yêu cầu, và dặn đăng `@coordinator [done]` hoặc `@coordinator [blocked]` khi hoàn tất; ở lượt vừa gọi `swarm add`, Main dừng lượt để chờ tin đánh thức, nghiệm thu xong gọi `swarm` (`action: "kill"`).
- Khi `lsp-circuit` mở (`OPEN`), **Main không gọi lại `get_diagnostics`** mà rà tĩnh; riêng sửa contract dùng chung (`BuildingBlocks/**`, `frontend/shared/**`, `.proto`) hoặc ghép đa nhánh phải quét hết caller (`rg`) và qua cổng biên dịch trong `gitlab-mr.mjs`, không dùng đọc mắt thay. Khi cầu chì đóng (`CLOSED`), kiểm nhanh qua `get_diagnostics` / `cogain-lsp check` nếu worker `swarm` chưa có.
- Khi `get_diagnostics` báo lỗi thuộc phạm vi giao việc, Main nhắn trả đúng worker đó để sửa bổ sung trước khi `kill`; đạt 0 lỗi mới gọi `swarm` (`action: "kill"`) dọn worker.
- Chẩn đoán tĩnh từ LSP không phải lệnh validation; khi user chưa yêu cầu chạy build/lint/test vẫn ghi `Validation: not run - not requested`.

## Vòng đời Hook AGY & Bảo trì

- AGY cưỡng chế bằng 4 điểm hook trong `.agent/harness/agy/hooks.json`: `PreToolUse` (`agy/boundary-guard.mjs` kiểm R1-R10, dispatch contract, `R4` theo session và tự ghi ma sát vào `.agent/reports/agent-friction.jsonl`), `PostToolUse` + `PreInvocation` + `Stop` (`agy/lifecycle-hook.mjs` theo dõi `dirtyFiles`/LSP, phát nhịp đồng bộ tiến độ xuyên suốt mỗi 30 lượt mà không thúc nghỉ sớm, và nhắc kiểm tra tĩnh trước bàn giao tối đa 1 lần).
- Kiểm thử luật guard dùng `--sandbox` (không ghi log/trace và bỏ qua state role trên đĩa); ngoại lệ `R10` khai báo tại `enforcement.allowlist` bắt buộc có `expires_at` TTL; nâng cấp `.agent/` thực hiện theo quy trình `/upgrade-agent`.

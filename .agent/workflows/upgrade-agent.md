---
name: upgrade-agent
description: Quy trình chuẩn cho Phiên Bảo Trì Hệ Thống Agent, chuyển hóa lỗi lặp thành thuộc tính kiểm thử hoặc cơ chế tự động theo thang L0-L4 và giữ hệ thống gọn.
---

# /upgrade-agent - Chu Trình Dọn Nợ & Tự Miễn Dịch

$ARGUMENTS

Chỉ chạy trong **Phiên Bảo Trì Hệ Thống Agent** khi user yêu cầu nâng cấp `.agent/`, rule, skill hoặc harness. Phiên làm tính năng thường không sửa `.agent/**` mà ghi ma sát vào `.agent/reports/agent-friction.jsonl` và phản hồi qua `cogain-fast feedback add`.

## Phạm Vi Thực Thi
- **Audit chỉ đọc**: chỉ đọc và đo; không đổi role, không `--snapshot`, không `--write-catalog`, không sửa tệp.
- **Nâng cấp cục bộ trong repo** (khi user duyệt): chỉ sửa hạng mục được duyệt và chạy kiểm định cục bộ (`cogain-fast validate-system`, `cogain-fast bench-static`, `cargo test`); không tự ý chạy `prune-state`, `sync-kit` ra ngoài repo hay đổi role nếu chưa được yêu cầu rõ.
- **Ngoài phạm vi repo gốc** (`prune-state`, `treehouse`, `sync-kit` sang `~/nguyentd-agent-kit`): chỉ chạy từ checkout chính khi user duyệt đích danh.

## Quy Trình 5 Bước

1. **Mở quyền `maintainer` & Khóa Baseline**:
   - Xác nhận cổng `.agent/scripts/agent-role.sh maintainer`.
   - Đo baseline trước khi sửa: `cogain-fast summarize-friction`, `cogain-fast feedback stats`, `cogain-fast report-context`, `omp render-system | wc -c` (kiểm `INV-AI-01`: mỗi nguồn luật chỉ xuất hiện 1 lần), và `cogain-fast validate-system`.
   - Rà độ trôi: allowlist hết hạn `expires_at`, rule chặn nhầm, quyết định trùng sở hữu giữa tài liệu và `agent-registry.json`.

2. **Chuyển Hóa Lỗi Theo Thang `L0 -> L4` & Khóa Lần Sửa Thứ 2**:
   - Thứ tự xử lý nguyên nhân gốc (không nhồi prompt cho lỗi có thể loại bỏ hoặc kiểm thử tự động):
     - **L0 (Eliminate)**: Xóa công việc thừa, trạng thái trùng, hook/nhánh gây phát sinh lỗi.
     - **L1 (Design / Type)**: Sửa API, kiểu dữ liệu hoặc lớp nền (`BaseService`, `@shared`) để trạng thái sai không biểu diễn được.
     - **L2 (Executable Test)**: Thêm unit/property (`[Theory]`, `it.each`), component hoặc `Architecture.Tests` ngay trong ứng dụng thật; kiểm định theo **Red - Green - Mutation** (fail trên lỗi gốc, pass sau sửa, fail trên biến thể sai nhưng pass trên dữ liệu biên hợp lệ).
     - **L3 (Static Analyzer / Guard)**: Chỉ thêm kiểm tĩnh (`R10`, `ui-audit`, analyzer) khi L0-L2 chưa đủ; bổ sung đủ cặp `valid`/`invalid` vào `.agent/evals/guard-fixtures.json`.
     - **L4 (Prose / Skill)**: Chỉ dành cho phần bắt buộc cần phán đoán. **Cấm đóng ở `L4` với lỗi lặp lần thứ 2** (kể cả khi user xác nhận lặp bằng lời); bắt buộc hạ xuống `L0-L3` hoặc ghi rõ `blocked`.
   - Quyết định user (`--source user-decision`) chỉ kết tinh khi lặp `>= 2` lần hoặc là nguyên lý kiến trúc chung; cục bộ 1 màn hình đóng `wontfix --layer task-local`.
   - Mọi luật tĩnh mới hoặc hiện có chỉ có **1 nguồn sự thật** tại `agent-registry.json` + `guard.rs`, không chép tay danh sách sang router/skill.

3. **Tỉa Gọn Tài Liệu & Cắt Trùng Lặp**:
   - Áp phép thử cắt bỏ cho chính `.agent/`: tài liệu, quy trình hoặc công cụ nào không còn nghĩa vụ độc lập thì xóa/gộp; giữ dưới ngưỡng `.agent/contracts/context-budget.json` và không chuyển tải văn xuôi sang JSON/Rust.
   - Không sửa tay `.agent/SKILLS.md` hay `CHANGELOG.md`.

4. **Kiểm Định Toàn Hệ Thống**:
   - Biên dịch lại `cogain-fast` nếu sửa Rust (`bash .agent/scripts/ensure-rust-tools.sh` + `cargo test`).
   - Chạy `bash .agent/scripts/install-harness-wiring.sh` (hoặc `--check`), `cogain-fast validate-system --write-catalog` (`0 error(s), 0 warning(s)`), và `cogain-fast bench-static`.

5. **Đóng Quyền & Mở Phiên Mới**:
   - Chạy `.agent/scripts/agent-role.sh clear` khi kết thúc bảo trì (theo xác nhận user) để quay về `implementer` và mở phiên mới để harness nạp cấu hình sạch.

---
name: upgrade-agent
description: Quy trình 6 bước chuẩn cho Phiên Nâng Cấp Hệ Thống Agent Riêng, chuyển hóa ma sát thực chiến thành guard/exemplar và tỉa gọn tài liệu.
---

# /upgrade-agent - Chu Trình Chống Outmeta

$ARGUMENTS

Chỉ chạy trong **Phiên Nâng Cấp Hệ Thống Agent Riêng** khi người dùng yêu cầu nâng cấp `.agent/`, rule, skill hoặc harness.
Phiên làm tính năng thường (Luồng 1) KHÔNG sửa `.agent/**`; mọi ma sát gặp phải chỉ ghi vào `.agent/reports/agent-friction.jsonl` để xử lý tập trung ở phiên này.

Phân tách phạm vi thực thi bắt buộc:
- **Chế độ kiểm toán chỉ đọc (audit)**: chỉ đọc và phân tích; KHÔNG đổi role, KHÔNG chạy `--snapshot`, KHÔNG `--write-catalog`, KHÔNG dọn log/state hay sửa tệp.
- **Chế độ nâng cấp cục bộ trong repo (mặc định khi user duyệt sửa rule/skill/tool)**: chỉ sửa đúng hạng mục được duyệt trong repo và chạy kiểm định cục bộ (`validate-system`, `bench-static`, `cargo test`); KHÔNG tự động chạy `prune-state`, `install-harness-wiring.sh`, `sync-kit` ra ngoài repo hay đổi role khi chưa được yêu cầu rõ.
- **Thao tác ngoài phạm vi repo gốc (`prune-state`, `install-harness-wiring.sh`, `treehouse`, `sync-kit` sang `~/nguyentd-agent-kit`, đổi/xóa role)**: là các bước tách biệt, chỉ chạy từ checkout chính khi người dùng duyệt đích danh; tuyệt đối không chạy từ workspace cô lập của `agent-updater`.

## Quy Trình 6 Bước Chuẩn

1. **Mở quyền `maintainer` (tạm thời trong phiên bảo trì)**:
   - Người dùng mở cổng: `.agent/scripts/agent-role.sh maintainer` (hoặc cấp quyền `maintainer` cho phiên nâng cấp).
2. **Chụp baseline trước khi dọn rác & kiểm toán độ trôi 3 chiều**:
   - Chạy `cogain-fast summarize-friction --snapshot` (tính replay FP rate, burst `guard-deny` lặp và lưu `.agent/reports/learning-baseline/<YYYY-MM-DD>.json`), `cogain-fast session-bench --workspace --mine --json` (khai thác mẫu ma sát lặp ở `>= 2` phiên trên đúng workspace trong 6 tháng gần nhất), `cogain-fast feedback stats` (đo hàng đợi `.planning/errors/FEEDBACK.jsonl` và `repeat_after_done`), và `cogain-fast feedback list --source user-decision --status open` (rà các quyết định user đã ghi nhận ở Luồng 1) **trước khi dọn log**.
   - Chạy `cogain-fast prune-state --days 10` để dọn sạch phân tích, plan và log quá 10 ngày (giữ nguyên `.planning/codebase/`, `.planning/errors/`, `.agent/reports/learning-baseline/` và bản xoay `.1`).
   - Rà soát độ trôi giữa **Code thực tế ↔ Tài liệu/Rule/Skill ↔ Khuôn mẫu** (`.agent/contracts/archetype-exemplars.json`): xử lý allowlist đã/sắp hết hạn `expires_at`, rule bị nghi chặn nhầm và tài liệu lỗi thời.
   - Báo cáo ma sát gồm cả log lịch sử: đối chiếu ngày, mã hiện tại và mẫu hồi quy trước khi sửa luật.
   - Với ca đọc bị báo là ghi, xác định harness, tên công cụ và đối số đã khử bí mật để kiểm tra lớp ánh xạ; riêng đường dẫn trong log `DENY` không đủ căn cứ để nới quyền.
3. **Chuyển xuống Code theo thang L1 -> L2 -> L3 -> L4 & Tỉa bớt Chữ**:
   - Áp dụng đúng thứ tự ưu tiên cho feedback lặp: `L1` (tạo shared abstraction/exemplar chuẩn và dọn nợ) -> `L2` (đo prevalence và gợi ý L1 qua `cogain-fast rule-propose`, thêm R10 ở `mode=warn|shadow` kèm `screen`) -> `L3` (bổ sung test/ui-gate) -> `L4` (cập nhật skill/rule). Không nhồi prompt cho lỗi tĩnh lặp.
   - Chọn runtime theo nút cổ chai: guard/hook/CLI -> `cogain-fast` (Rust release binary qua `ensure-rust-tools.sh`, 0 Python mới), Playwright/TS Compiler -> Node.js (`.cjs`/`.mjs`). Không nhân đôi nguồn luật ngoài `agent-registry.json` & `guard.rs`/`contracts.rs`.
   - Đưa các lỗi tĩnh đã có chuẩn L1 xuống `R10` trong `.agent/contracts/agent-registry.json` và `.agent/tools/cogain-fast/src/guard.rs`, dùng `cogain-fast feedback triage ... --status done` kèm `--acceptance` và `--control-ref` đã xác minh tồn tại.
   - **Lọc & Kết tinh Quyết định User (`--source user-decision`) theo 3 tầng**: chỉ thăng hạng khi lặp `>= 2` lần (cùng `recurrence_key` xuất hiện trong `promotable_user_decision_keys`) hoặc là nguyên lý kiến trúc tổng quát; quyết định cục bộ cho riêng 1 màn hình/MR đóng ngay `--status wontfix --layer task-local`. Kết tinh đúng đích (không nhồi vào `AI_RULES.md`): nguyên tắc ưu tiên/phân xử -> `OPINION.md` (`--control-type opinion --control-ref OPINION.md`), mẫu code/UI -> `.agent/contracts/archetype-exemplars.json` (`--control-type exemplar`) hoặc `R10`/`ui_audit.rs`, ranh giới miền -> `.agent/rules/references/{backend,frontend}.md` (`--control-type rule`).
   - Bắt buộc bổ sung cặp mẫu đúng (`valid`) và mẫu sai (`invalid`) vào `.agent/evals/guard-fixtures.json` rồi kiểm nhanh bằng `--sandbox`.
   - Khi cách ly/gỡ skill hoặc sửa rule/workflow: cập nhật đồng bộ `skill-governance.json`, `cli-registry.json`, `context-budget.json`, `evals/cases/*.json`, `workflows/README.md`, `harness/README.md`. Không sửa tay `.agent/SKILLS.md` hay `CHANGELOG.md`.
   - **Đối chiếu bản đồ `Rule <-> Enforcer`**: mọi luật cấm tĩnh mới hoặc hiện có phải ánh xạ tới đúng rule `R10` trong `agent-registry.json`/`guard.rs` hoặc kiểm tra trong `validate_system.rs`, không để luật tĩnh nằm trơ dạng văn xuôi.
   - Tỉa gọn prose trùng lặp trong `SKILL.md` / `rules/` / `agents/`, bảo đảm dưới ngưỡng `.agent/contracts/context-budget.json`.
4. **Kiểm tra toàn hệ thống & đồng bộ catalog**:
   - Chạy `cogain-fast validate-system --write-catalog` (xác nhận `0 error(s)`, kiểm đủ `guard-fixtures.json`, `allowlist`, `archetype-exemplars.json` và `context-budget.json`).
5. **Đồng bộ wiring harness, worktree & kho Agent Kit (chỉ chạy từ checkout chính khi user yêu cầu)**:
   - Chạy `bash .agent/scripts/install-harness-wiring.sh` và `COGAIN_AGENT_ROLE=maintainer cogain-fast treehouse --all` (khi có Treehouse worktree).
   - Chạy `cogain-fast sync-kit` để tự động lọc khử riêng tư, đồng bộ sang `~/nguyentd-agent-kit` và kiểm định độc lập trên kho kit (chỉ thêm `--commit "<thông điệp>"` / `push` khi người dùng yêu cầu).
6. **Đóng quyền `maintainer` & mở phiên mới (checkout chính)**:
   - Chạy `.agent/scripts/agent-role.sh clear` để quay về `implementer` và mở phiên làm việc mới để harness nạp hook/profile mới.

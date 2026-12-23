---
name: merge-gate
description: Kiểm tra trước merge theo yêu cầu rõ ràng (on-demand) - review theo rubric D1-D11 và kiểm tra CI parity khi user cấp quyền.
---

# /merge-gate - Kiểm tra trước merge theo yêu cầu (On-Demand)

Chỉ kích hoạt khi user yêu cầu rõ ràng (`/merge-gate` hoặc yêu cầu review/kiểm tra trước merge).
Không tự động chặn hay tự động chạy sau mỗi task viết code thông thường.

## 1. Phạm vi và nguyên tắc

- **On-demand only**: Mặc định `main` nghiệm thu trực tiếp kết quả từ specialist bằng source evidence mà không tự động mở merge gate hay spawn agent review.
- **Read-only review**: Đối chiếu diff hiện tại với Rubric D1-D11 bên dưới và checklist tại `.agent/skills/code-reviewer/SKILL.md`. Chỉ spawn `reviewer` khi user yêu cầu rõ ràng hoặc phạm vi review độc lập được yêu cầu.
- **CI Parity (ON-DEMAND ONLY)**: Mặc định khi sửa xong chỉ chạy build/typecheck hẹp theo phạm vi đổi. Khi user yêu cầu đích danh kiểm tra CI đầy đủ (`run ci`, `verify`, `/merge-gate`), chạy `.agent/scripts/ci-parity.sh` (`AI_RULES.md` §2).

## 2. Quy trình thực hiện khi được gọi

1. **Kiểm tra diff trên đĩa**: Xem `git diff --stat` và đối chiếu Rubric D1-D11 tại `.agent/skills/code-reviewer/SKILL.md` theo mức rủi ro (chạm transaction/gRPC/phân quyền phải đọc xuyên thân hàm & callers; chạm `frontend/**` chạy `cogain-fast ui-audit --strict --confirmed-only` + đối chiếu `.agent/skills/code-reviewer/references/checklist/ui-ux.md`).
2. **Kiểm định 4 câu hỏi cốt lõi (Zero-Tolerance với Blocker/Major)**:
   - *Scope & Requirement*: Đúng và đủ theo yêu cầu ban đầu?
   - *Standards & Security*: Đúng kiến trúc Cogain (`AI_RULES.md`), phân quyền, parameterize SQL, không secret/PII?
   - *Robustness & Edge Cases*: An toàn cả Happy Path, Edge Cases, Failure Cases?
   - *Certification*: Đạt Zero-Tolerance (không Blocker/Critical) để merge?
3. **Xử lý finding (nếu có quyền sửa)**: Nếu phát hiện lỗi trong phạm vi task đang mở và user cho phép sửa, điều phối specialist sở hữu sửa trực tiếp; nếu chỉ được yêu cầu review (`READ-ONLY INTENT`), trả danh sách finding kèm `<file>:<line>` và kịch bản hỏng cụ thể.
4. **Kiểm tra bằng chứng T0/T1/T2 & CI Parity**: chạy `cogain-fast ship proof-check` (chế độ `warn`: báo thiếu `TestRun`/`UiProbe`/Charter v2 cho `T1`/`T2`, comment-only -> `T0`, hỗ trợ `--hotfix-reason`). Khi user yêu cầu rõ kiểm tra CI đầy đủ, chạy:
   ```bash
   bash .agent/scripts/ci-parity.sh
   ```
   Script mặc định chạy chế độ nhanh (`tsgo` + Vite fast-check + tối đa 12 luồng CPU) và dùng cache fingerprint theo target bị thay đổi; chỉ truyền `--prod-parity` hoặc `--strict` khi user yêu cầu rõ.
5. **Báo cáo kết quả**:
   - `pass`: Đạt các tiêu chí review D1-D11 và 4 câu hỏi cốt lõi (không ngụ ý đã chạy build/CI nếu user không yêu cầu validation).
   - `rework`: Có finding kỹ thuật cần xử lý kèm `<file>:<line>`; các lỗi lặp hoặc mang tính hệ thống cần ghi thêm vào hàng đợi bằng `cogain-fast feedback add --source merge-gate ...`.
   - `blocked-user`: Vướng mắc về nghiệp vụ, spec hoặc quyền thực thi cần user quyết định.

## 3. Rubric Review (D1-D11)

Nguồn duy nhất của bảng Rubric `D1-D11` (gồm `D5` FluentValidation/`partial` Service và `D11` UI-UX theo `solution-complexity.md` + `useWorkItemActions`) nằm tại `.agent/skills/code-reviewer/SKILL.md`; không nhân đôi bảng tại đây để tránh lệch chuẩn.

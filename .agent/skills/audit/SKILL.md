---
name: audit
description: Audit phân tầng ngữ cảnh (Progressive Disclosure) với 5 bước phân cấp rủi ro & kiểm định 4 câu hỏi cốt lõi. Use when auditing code quality, compliance, or delivery readiness.
---

# /audit

Procedure owner: `.agent/workflows/audit.md`.
Đọc `.agent/workflows/audit.md` và `AI_RULES.md` trước khi thực hiện; không duy trì quy trình hoặc danh mục skill riêng trong adapter.

- Mặc định **chỉ đọc** (trả findings, 4 câu hỏi cốt lõi, citations và `PASSED`/`REJECTED` trong chat).
- Với Medium/High risk: đọc xuyên thân hàm thực tế, giao dịch/bù trừ, phân quyền và dùng `bash .agent/scripts/cogain-fast.sh inventory --mode callers` khi chạm hợp đồng dùng chung.
- Đối chiếu checklist chuẩn tại `.agent/skills/code-reviewer/references/checklist/`.
- Chỉ chạy validation hoặc ghi file khi user yêu cầu rõ (`AI_RULES.md` §2); không thì ghi `Validation: not run - not requested`.

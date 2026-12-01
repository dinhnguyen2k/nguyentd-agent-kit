---
name: security
description: Quét lỗ hổng và bảo mật theo chuẩn Security Senior. Use when auditing security vulnerabilities, scanning secrets, or hardening systems.
---

# /security

Procedure owner: `.agent/workflows/security.md`.
Đọc `.agent/workflows/security.md`, `.agent/rules/security-compliance.md` và `.agent/rules/execution-safety.md` trước khi thực hiện.

- Mặc định **chỉ đọc** (trả bảng rủi ro kèm `file:line` và phương án khắc phục trong chat); không tự quét SAST/DAST, chạy exploit hay sửa code khi chưa được cấp quyền.
- Ưu tiên rà `[HasPermission]` / `[Authorize]`, luồng `X-Employee-Id`, `FromSqlRaw`, `dangerouslySetInnerHTML` và rò rỉ secret/PII trong log.
- Ẩn toàn bộ secret/token khỏi kết quả trả ra và ghi `Validation: not run - not requested` nếu chưa chạy kiểm tra.

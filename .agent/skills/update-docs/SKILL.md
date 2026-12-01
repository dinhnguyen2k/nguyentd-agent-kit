---
name: update-docs
description: "Tự động cập nhật tài liệu khi có tính năng mới hoặc thay đổi hệ thống. Use when syncing documentation with recent codebase changes."
---

# /update-docs

Procedure owner: `.agent/workflows/update-docs.md`.
Đọc `.agent/workflows/update-docs.md` và `.agent/rules/docs-update.md` trước khi cập nhật tài liệu.

- Xem/review chỉ trả lời kèm nguồn trong chat; cập nhật tại đúng owner tài liệu hiện có, không tạo summary/walkthrough trùng lặp.
- Không sửa tay `CHANGELOG.md` hay `.agent/SKILLS.md` (`.agent/SKILLS.md` chỉ sinh qua `bash .agent/scripts/cogain-fast.sh validate-system --write-catalog`).
- `update-docs.js` không tồn tại; không tự chạy build, validate hoặc commit khi chưa có yêu cầu rõ ràng.

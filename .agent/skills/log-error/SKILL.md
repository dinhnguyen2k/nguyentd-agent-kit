---
name: log-error
description: "Ghi lại lỗi vào Error Log để học tập và cải thiện. Use when explicitly asked to document bugs, record troubleshooting steps, or update ERRORS.md."
---

# /log-error

Procedure owner: `.agent/workflows/log-error.md`.
Đọc `.agent/workflows/log-error.md` và `.agent/rules/error-logging.md` trước khi thao tác.

- Tra cứu nhanh lỗi cũ không cần đọc toàn bộ `ERRORS.md` (>46 KB): `node .agent/skills/log-error/scripts/append-error.mjs search --query "<kw>" --json`.
- Chỉ ghi thêm khi user yêu cầu rõ (`/log-error`): chạy preview mặc định rồi thêm `--apply` qua `node .agent/skills/log-error/scripts/append-error.mjs append --title ... --file ... --root-cause ... --fix ... --prevention ... [--apply]` (tự redact bí mật và báo trùng lặp `>= 2` lần để đề xuất lên `R10`).

---
name: orchestrate
description: "Route governed Cogain work to the right specialist with explicit ownership and independent evidence. Use when orchestrating complex, cross-domain, or high-risk tasks between backend and frontend."
---

# /orchestrate

Procedure owner: `.agent/workflows/orchestrate.md`.
Đọc `.agent/workflows/orchestrate.md` và `AI_RULES.md` §6 trước khi điều phối; không duy trì quy trình song song trong adapter.

- Chỉ tạo Task Manifest và gọi verifier độc lập cho luồng `governed`; task nhỏ giữ route gọn theo `AI_RULES.md` §6.
- Trước khi giao việc song song, kiểm đủ `allowed_paths` + `acceptance` + không chồng lấn vùng ghi qua `node .agent/skills/orchestrate/scripts/check-dispatch.mjs validate --role <role> --paths-a <csv> [--paths-b <csv>] --acceptance "..." --json`.
- Với chuyển đổi AST lặp lại trên nhiều tệp, ưu tiên `[skill:codemod]` thay vì giao sửa tay; không tự chạy build/test (`AI_RULES.md` §2).

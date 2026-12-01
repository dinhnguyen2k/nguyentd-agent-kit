---
name: brainstorm
description: "Nghiên cứu và phản biện nhiều phương án bằng hiện trạng hệ thống, nguồn chính thức và case thực chiến. Use for evidence-backed ideation or architecture decisions, not implementation."
---

# /brainstorm

Procedure owner: `.agent/workflows/brainstorm.md`.
Đọc `.agent/workflows/brainstorm.md`, `.agent/skills/research/SKILL.md` và `AI_RULES.md` trước khi thực hiện; không tự viết implementation code.

- Chạy `bash .agent/scripts/cogain-fast.sh inventory` trước khi phản biện để tránh thiên kiến gần đây.
- Dùng [evidence-review.md](references/evidence-review.md) khi rủi ro cao, nguồn mâu thuẫn, độ tin cậy ảnh hưởng kết luận hoặc user yêu cầu nghiên cứu sâu.
- Tạo 2-3 option khác nhau thực chất, phân biệt rõ `fact`, `reported-experience`, `inference`, `open-question`, và hỏi user chọn trước khi triển khai.
- Chỉ ghi artifact tại `.agent/artifacts/` khi user yêu cầu rõ.

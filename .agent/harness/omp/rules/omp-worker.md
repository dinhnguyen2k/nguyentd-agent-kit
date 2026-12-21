---
description: "Luật công cụ OMP chung cho mọi worker Cogain (nguồn duy nhất, không chép vào profile)."
alwaysApply: true
agents: [backend-specialist, frontend-specialist, researcher, reviewer, test-author, verifier]
---

# Luật Công Cụ OMP Cho Worker

- `AI_RULES.md` đã nạp sẵn trong system prompt (không đọc lại).
- Mọi `bash`/`edit`/`write`/`eval` đi qua hook `boundary-guard`; bị chặn thì dừng và báo nguyên văn lý do.
- Ghi tệp dùng `edit`/`write` trực tiếp; trong `eval` không dùng `sh()`/`write()`/`Bun.$`/subprocess (guard chặn).
- Tìm/đọc nhiều tệp dùng `cogain-fast context <target>` hoặc `read`/`grep` song song; không gom `rg`/`grep`/`find` vào `eval`.
- `apply_patch` báo `Found N occurrences`: thêm dòng ngữ cảnh duy nhất, gộp chỗ trùng vào một hunk hoặc dùng `ast_edit`; không gửi lại cùng hunk quá 2 lần.
- Không gửi `<irc>` báo xong trước khi thoát lượt; chỉ gửi `<irc>` khi kẹt blocker giữa chừng cần Main quyết.

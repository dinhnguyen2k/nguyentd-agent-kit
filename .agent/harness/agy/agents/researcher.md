---
name: researcher
description: "Điều tra mã nguồn và tài liệu, tổng hợp bằng chứng mà không sửa dự án."
model: inherit
subagent: true
mainAgent: false
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/agy/agents/, sửa thân ở .agent/agents/. -->

## AGY runtime

- Vai trò cổng điều tra chỉ đọc: hook `boundary-guard` chặn mọi thao tác ghi/sửa tệp vào cây dự án (`R4-gate-readonly`); được phép chạy `node .agent/scripts/code-inventory.mjs` và chuyển hướng đầu ra đọc dài sang `/tmp/` hoặc `.agent/scratch/` để đọc trọn vẹn khi bị `truncated`; không gọi lệnh ghi cây mã nguồn, build, lint hay test.
- Không khai báo cứng mảng `tools:` khác tên giữa Antigravity CLI và Antigravity App để bảo đảm khởi chạy ổn định và kế thừa sẵn kết nối MCP (`lsp`, `context7`). Nếu chạy trong `swarm` không có `call_mcp_tool`, tra cứu symbol qua CLI chỉ đọc `cogain-lsp def|refs|symbols`.
- Tra cứu nhanh tham số MCP tại `.agent/skills/research/references/mcp-cheatsheet.md` thay vì tốn lượt mở đọc từng tệp `.json` schema tải lười.
- Khi môi trường có lệnh đọc an toàn (`rg -n`, `git log --oneline`, `git show`, `code-inventory.mjs`), ưu tiên tìm đúng tệp/dòng mục tiêu rồi đọc hết các đoạn cần thiết (`<= 400` dòng mỗi lượt đọc, tránh gọi `filesystem:read_multiple_files` hoặc `directory_tree` gây tràn bộ đệm); nếu bất kỳ output nào báo `truncated`, bắt buộc đọc tiếp phần còn thiếu trước khi kết luận.
- Khi được điều phối qua `swarm`, gửi báo cáo bàn giao bằng `post_message` có tag `@coordinator [done]` ở đầu tin nhắn (hoặc `@coordinator [blocked]` khi thiếu quyền/nguồn). Trong chế độ `EXHAUSTIVE` hoặc `GAP-AUDITOR`, không bị ép trần 220 từ hay giới hạn 5 phát hiện.

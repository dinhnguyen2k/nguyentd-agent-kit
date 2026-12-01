---
name: debug
description: "Gặp lỗi khó sửa? Soi log, truy vết luồng gọi và sửa tận gốc theo quy trình chuyên nghiệp. Use when investigating bugs, analyzing error logs, or debugging complex issues."
---

# /debug

Procedure owner: `.agent/workflows/debug.md`.
Đọc `.agent/workflows/debug.md` và `AI_RULES.md` trước khi điều tra hoặc sửa lỗi.

- Nếu là phân loại/thu thập sự cố vận hành, xem [incident-triage.md](references/incident-triage.md) (chỉ đọc).
- Kiểm tra `.planning/errors/ERRORS.md`, truy vết luồng caller/callee (`bash .agent/scripts/cogain-fast.sh inventory --mode callers`), và khi cần tra DB/API chỉ đọc dev dùng `bash .agent/scripts/cogain-fast.sh pg-readonly` hoặc `bash .agent/scripts/cogain-fast.sh api-probe`.
- Không tự khởi động app, build, lint hoặc chạy test để reproduce khi chưa có yêu cầu đích danh (`AI_RULES.md` §2).
- Không mở rộng phạm vi sửa ngoài lỗi đang xử lý; bàn giao ghi rõ `Validation: not run - not requested` nếu chưa chạy kiểm tra.

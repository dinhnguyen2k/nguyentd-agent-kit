---
trigger: always_on
---

# NO-GUARD-BYPASS.MD - Cấm Lách Cổng Guard

- Áp dụng cho mọi agent và mọi cổng guard, ranh giới và dispatch (R1-R11, gồm `R10-raw-browser-launch`, `R10-e2e-new-file`), không riêng e2e.
- Bị chặn là chủ đích. Cấm tìm cách lách: ghi bằng công cụ/lệnh khác, tách/ghép chuỗi, mã hóa base64, đổi tên tệp, ghi vào đường dẫn khác, tắt hook, sửa registry để nới luật.
- Gặp chặn: dừng, làm theo cách đúng được nêu trong thông báo chặn, hoặc báo blocker cho người dùng (hoặc Main).
- Ngoại lệ chỉ đi qua cơ chế có sẵn và được ghi lại (ví dụ marker `cogain-allow-raw-browser: <lý do>`). Không tự tạo ngoại lệ mới.

---
name: debug
description: Gặp lỗi khó sửa? Truy vết nguyên nhân gốc bằng X-Ray tĩnh, khóa bất biến và sửa dứt điểm.
---

# /debug - Chẩn Đoán Nguyên Nhân Gốc & Sửa Dứt Điểm

$ARGUMENTS

Mặc định phân tích lỗi ở chế độ **Read-Only** (`AI_RULES.md` §2): truy vết từ log/stack trace và mã nguồn tĩnh; **cấm tự khởi động app hoặc chạy full test để tái hiện lỗi** khi user chưa yêu cầu đích danh.

## 1. Khoanh Vùng Tất Định & Truy Vết Chuỗi Gọi
1. Chạy `cogain-fast slice <symbol|route>` để gom toàn bộ tệp liên quan, caller xuyên module, lỗi tĩnh `ast-ratchets` và `Orphan Query Keys` trong `< 120ms`.
2. Tra lịch sử hồi quy & sổ lỗi đã biết: `cogain-fast why <file:line>` và `cogain-fast append-error search --query "<triệu chứng>"`.
3. Đọc xuyên thân hàm toàn trình (controller -> service -> transaction/compensation -> snapshot/cache/event -> UI state) để chỉ ra đúng **bất biến bị vỡ** và quét luôn các điểm anh em mắc cùng mẫu lỗi.

## 2. Sửa Nguyên Nhân Gốc & Khóa Tái Phát (Khi User Yêu Cầu Sửa)
- Áp `.agent/rules/solution-complexity.md`: phân biệt dữ liệu biên hợp lệ từ DB/input ngoài (xử lý tường minh) với bất biến nội bộ (cấm nuốt lỗi bằng `catch {}` hay fallback che giấu bug).
- Sửa đúng nguyên nhân gốc nhỏ nhất theo phân quyền (`Main` sửa nhỏ dưới ngưỡng hoặc giao `backend-specialist` / `frontend-specialist`).
- Kiểm chứng trước bàn giao bằng `cogain-fast verify` (hoặc `cogain-lsp check` + `fast-build.sh` / `fast-check.sh <app> --quick`) và khóa bất biến bằng regression test hẹp không DB (`dotnet test --filter` trên `*UnitTests*`/`*Architecture.Tests*` hoặc `vitest run <1 tệp>` theo `R1`/`R2`).
- Nếu là lỗi hệ thống hoặc lặp lần 2: ghi `cogain-fast feedback add` và `cogain-fast append-error append`, hạ xuống kiểm tra tự động `L0-L3`.

## 3. Mẫu Báo Cáo Gọn
- **Nguyên nhân gốc**: 1-2 câu chỉ thẳng `file:line` và bất biến bị vỡ.
- **Giải pháp / Thay đổi**: diff hoặc phương án sửa + phạm vi anh em chịu ảnh hưởng.
- **Kiểm chứng**: lệnh thực tế đã chạy + kết quả (hoặc `Validation: not run - not requested`) và rủi ro còn lại.

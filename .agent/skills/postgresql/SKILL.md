---
name: postgresql
description: Designs and reviews PostgreSQL schemas, data types, indexes, constraints, and query patterns. Use for PostgreSQL-specific data modeling or persistence decisions; not generic database administration.
metadata:
  version: 5.0.0
---

# PostgreSQL Design & Read-Only Inspection

## 1. Read-Only DB Inspector CLI (`cogain-fast pg-readonly`)
Dùng `cogain-fast pg-readonly` với hồ sơ PostgreSQL chỉ định tường minh theo mục **Quy trình kiểm dữ liệu SQL** trong `rule://dev-data-seed`.
Xác nhận DB và địa chỉ máy chủ trước khi dùng `tables`, `columns`, `indexes`, `explain` hay `query`; không rơi về cấu hình ứng dụng.
CLI chạy trong giao dịch chỉ đọc có timeout và tự ẩn cột nhạy cảm; ngoài dev không chạy SQL ghi.

## 2. Schema, Index & Query Checklist (Áp cho thay đổi schema/index hoặc tối ưu query lớn)
1. **Access patterns**: liệt kê truy vấn đại diện (`list`, `detail`, `report/job`) khi thiết kế bảng/index mới hoặc xử lý bảng lớn.
2. **Index-to-query mapping**: mọi index mới/sửa phải khớp predicate & thứ tự cột (`equality` trước `range`/`sort`); cột FK mặc định có index; unique trên bảng soft-delete cần `.HasFilter("\"deleted_date\" IS NULL")`.
3. **Plan evidence (khi tối ưu hoặc thêm index bảng lớn)**: đính kèm `EXPLAIN` bằng `cogain-fast pg-readonly explain` để kiểm chứng tránh `Seq Scan` / `Nested Loop` thừa (không đòi `EXPLAIN` cho thêm cột nullable đơn giản).
4. **Migration safety**: đánh giá khóa bảng (`CREATE INDEX CONCURRENTLY` không chạy trong transaction) và tuân thủ `backend.md` §4.6.

## 2b. Đo trước khi tối ưu
1. Chạy `.agent/scripts/pg-slowlog.sh --app-only` trước khi đề xuất tối ưu, xếp theo total time.
2. Slow log chỉ thấy câu chậm đơn lẻ; N+1 nhiều câu nhanh do guard DBG-03 chặn.
3. Phản mẫu có bằng chứng UAT 7 ngày:
- Khóa advisory hằng số toàn cục tuần tự hóa mọi nghiệp vụ; khóa theo tài nguyên, nhiều khóa thì lấy theo thứ tự sắp xếp.
- Cập nhật heartbeat/lease trên dòng mà transaction nghiệp vụ dài cũng giữ khóa.
- Đọc hàng loạt cột jsonb lớn khi chỉ cần vài trường.
4. Guard tự động DBG-01..04 trong `backend/tests/Architecture.Tests`: model khớp snapshot, FK có index, ratchet N+1, include chỉ trên navigation thật.

## 3. Core Cogain Modeling Rules
- Chuẩn Cogain: `snake_case`, `UUID`/`Guid` PK, `TIMESTAMPTZ`, `NUMERIC` cho tiền (cấm `float`), `varchar(n)` qua EF `HasMaxLength`, chuẩn 3NF trước khi phi chuẩn hóa có số đo; `ON CONFLICT` hỗ trợ partial unique index có `WHERE deleted_date IS NULL`; dùng `GIN` index cho cột `JSONB` cần lọc containment `@>`.
- Chi tiết kiểu dữ liệu & gotchas: [PG Types & Gotchas](references/pg-types-gotchas.md).

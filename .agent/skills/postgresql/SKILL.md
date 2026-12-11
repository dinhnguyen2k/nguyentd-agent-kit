---
name: postgresql
description: Designs and reviews PostgreSQL schemas, data types, indexes, constraints, and query patterns. Use for PostgreSQL-specific data modeling or persistence decisions; not generic database administration.
metadata:
  version: 5.0.0
---

# PostgreSQL Design & Read-Only Inspection

## 1. Read-Only DB Inspector CLI (`cogain-fast pg-readonly`)
Dùng CLI này thay cho lệnh `psql` kèm mật khẩu trực tiếp (chống lộ secret `R5-secret-inline`, chạy trong `BEGIN TRANSACTION READ ONLY` + timeout 5s + tự ẩn cột nhạy cảm):

```bash
cogain-fast pg-readonly tables --service ServiceDesk --json
cogain-fast pg-readonly columns --service ServiceDesk --table work_items --json
cogain-fast pg-readonly indexes --service ServiceDesk --table work_items --json
cogain-fast pg-readonly explain --service ServiceDesk --sql "SELECT id FROM work_items LIMIT 10" --json
```

## 2. Schema, Index & Query Checklist (Áp cho thay đổi schema/index hoặc tối ưu query lớn)
1. **Access patterns**: liệt kê truy vấn đại diện (`list`, `detail`, `report/job`) khi thiết kế bảng/index mới hoặc xử lý bảng lớn.
2. **Index-to-query mapping**: mọi index mới/sửa phải khớp predicate & thứ tự cột (`equality` trước `range`/`sort`); cột FK mặc định có index; unique trên bảng soft-delete cần `.HasFilter("\"deleted_date\" IS NULL")`.
3. **Plan evidence (khi tối ưu hoặc thêm index bảng lớn)**: đính kèm `EXPLAIN` bằng `cogain-fast pg-readonly explain` để kiểm chứng tránh `Seq Scan` / `Nested Loop` thừa (không đòi `EXPLAIN` cho thêm cột nullable đơn giản).
4. **Migration safety**: đánh giá khóa bảng (`CREATE INDEX CONCURRENTLY` không chạy trong transaction) và tuân thủ `backend.md` §4.6.

## 3. Core Cogain Modeling Rules
- Chuẩn Cogain: `snake_case`, `UUID`/`Guid` PK, `TIMESTAMPTZ`, `NUMERIC` cho tiền (cấm `float`), `varchar(n)` qua EF `HasMaxLength`, chuẩn 3NF trước khi phi chuẩn hóa có số đo; `ON CONFLICT` hỗ trợ partial unique index có `WHERE deleted_date IS NULL`; dùng `GIN` index cho cột `JSONB` cần lọc containment `@>`.
- Chi tiết kiểu dữ liệu & gotchas: [PG Types & Gotchas](references/pg-types-gotchas.md).

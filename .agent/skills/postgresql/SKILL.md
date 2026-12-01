---
name: postgresql
description: Designs and reviews PostgreSQL schemas, data types, indexes, constraints, and query patterns. Use for PostgreSQL-specific data modeling or persistence decisions; not generic database administration.
metadata:
  version: 5.0.0
---

# PostgreSQL Design & Read-Only Inspection

## 1. Read-Only DB Inspector CLI (`pg-readonly.mjs`)
Dùng CLI này thay cho lệnh `psql` kèm mật khẩu trực tiếp (chống lộ secret `R5-secret-inline`, chạy trong `BEGIN TRANSACTION READ ONLY` + timeout 5s + tự ẩn cột nhạy cảm):

```bash
node .agent/skills/postgresql/scripts/pg-readonly.mjs tables --service ServiceDesk --json
node .agent/skills/postgresql/scripts/pg-readonly.mjs columns --service ServiceDesk --table work_items --json
node .agent/skills/postgresql/scripts/pg-readonly.mjs indexes --service ServiceDesk --table work_items --json
node .agent/skills/postgresql/scripts/pg-readonly.mjs explain --service ServiceDesk --sql "SELECT id FROM work_items LIMIT 10" --json
```

## 2. Hard DoD Extension (Mandatory for Schema/Index/Query Changes)
1. **Access patterns**: liệt kê 1-3 truy vấn đại diện (`list`, `detail`, `report/job`) và phân biệt tải `OLTP` vs `Report`.
2. **Index-to-query mapping**: mọi index mới/sửa phải khớp predicate & thứ tự cột (`equality` trước `range`/`sort`); cột FK mặc định phải có index; unique trên bảng soft-delete cần `.HasFilter("\"deleted_date\" IS NULL")`.
3. **Plan evidence**: đính kèm `EXPLAIN` (dùng `pg-readonly.mjs explain`), tránh `Seq Scan` / `Nested Loop` thừa trên bảng lớn.
4. **Migration safety**: đánh giá rủi ro khóa bảng (`CREATE INDEX CONCURRENTLY` không chạy trong transaction) và kế hoạch rollback (`backend.md` §4.6).

## 3. Core Cogain Modeling Rules & Modules
- Chuẩn Cogain: `snake_case`, `TIMESTAMPTZ`, `NUMERIC` cho tiền (cấm `float`), chuẩn 3NF trước khi phi chuẩn hóa có số đo.
- Chi tiết kiểu dữ liệu & gotchas: [PG Types & Gotchas](references/pg-types-gotchas.md).
- Workload modules (đọc khi chạm): [Update-Heavy](sub-skills/update-heavy-tables.md), [Insert-Heavy](sub-skills/insert-heavy-workloads.md), [Upsert](sub-skills/upsert-friendly-design.md), [Schema Evolution](sub-skills/safe-schema-evolution.md), [JSONB](sub-skills/jsonb.md), [Forbidden Types](sub-skills/do-not-use-the-following-data-types.md), [Users](sub-skills/users.md), [Orders](sub-skills/orders.md).

# EF Core 8 Best Practices for Cogain

> **Nguồn**: [Microsoft EF Core Documentation](https://learn.microsoft.com/ef/core/)

## Standard EF Core Rules for Cogain
1. **`AsNoTracking()` cho Read-Only**: Mọi truy vấn chỉ đọc danh sách/chi tiết bắt buộc dùng `.AsNoTracking()` (hoặc projection `.Select()`).
2. **Avoid N+1 Queries**: Dùng `.Select()` projection hoặc `.Include()` có chủ đích cho write path.
3. **Soft Delete Filter**: Lọc `DeletedDate == null` qua Query Filter; unique index bắt buộc kèm `.HasFilter("\"deleted_date\" IS NULL")`.
4. **PostgreSQL `23505` (Duplicate Key)**: Bắt lỗi trùng khóa qua `HandleDuplicateKeyAsync` của `BaseService`.

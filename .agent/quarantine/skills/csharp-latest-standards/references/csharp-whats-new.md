# Microsoft .NET 8 & C# 12 Reference Notes

> **Nguồn**: [Microsoft .NET Docs](https://learn.microsoft.com/dotnet/csharp/whats-new/csharp-12) (đối chiếu thực tế `TargetFramework: net8.0` trong Cogain; kiểm chứng qua MCP `context7` khi cần API mới).

## Trọng tâm áp dụng trên .NET 8 / C# 12
1. **Collection Expressions `[...]` (C# 12)**: Cú pháp gọn cho mảng, `List<T>`, `Span<T>`.
2. **Primary Constructors (C# 12)**: Dùng cho service thông thường, tránh dùng trên các lớp kế thừa `BaseService<...>` khi constructor phức tạp.
3. **FrozenDictionary / FrozenSet (.NET 8)**: Tra cứu immutable `O(1)` cho bảng cấu hình tĩnh đọc nhiều.
4. **SearchValues\<T\> (.NET 8)**: Tăng tốc quét ký tự/chuỗi nóng thay cho vòng lặp thủ công.

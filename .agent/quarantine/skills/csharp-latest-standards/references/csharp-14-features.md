# Modern C# Language Notes (Cogain .NET 8 / C# 12 Baseline)

> **Nguồn**: [Microsoft Learn — What's new in C#](https://learn.microsoft.com/dotnet/csharp/whats-new/) (kiểm chứng tính năng mới hơn so với `.NET 8` qua MCP `context7` trước khi áp dụng).

## C# 12 (Khả dụng mặc định trên `.NET 8`)
- **Primary Constructors**: `public class Service(ILogger logger)` — không áp dụng cho class kế thừa `BaseService<...>` phức tạp.
- **Collection Expressions**: `int[] arr = [1, 2, 3];` và spread `[..listA, ..listB]`.
- **Ref Readonly Parameters**: Tối ưu truyền tham số struct lớn.
- **Alias Any Type**: `using` alias cho tuple, array, pointer types khi làm gọn signature.

## Ghi chú C# 13+ / .NET 9+ (Chỉ tham chiếu, chưa khả dụng mặc định trên `net8.0`)
- `System.Threading.Lock`, `field` keyword, extension members yêu cầu nâng `<TargetFramework>` / `<LangVersion>`; không tự áp vào codebase Cogain `.NET 8`.

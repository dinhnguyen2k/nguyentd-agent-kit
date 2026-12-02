# ASP.NET Core API Design & Architecture Patterns

> **Nguồn**: [Microsoft ASP.NET Core Docs](https://learn.microsoft.com/aspnet/core/)

## Cogain BaseController Rules
- **Route Convention**: `api/v{version:apiVersion}/[controller]`
- **Authorization**: Yêu cầu `[Authorize]` / `[HasPermission]` trên Controller hoặc Action.
- **Standard Response**: Dùng `Result<T>` / `PagedResult<T>` chuẩn hóa kết quả và mã lỗi (HTTP 400 cho validation/business error).
- **Built-in CRUD**: Tận dụng endpoint CRUD và `AutoFilter` từ `BaseController<>`. Chỉ bổ sung endpoint custom khi thật sự cần.

---
trigger: glob
glob: 'backend/**/*'
description: "Router BE: đọc đúng mục trong references/backend.md trước lần sửa đầu tiên của từng file."
condition: ["backend/**/*"]
paths: ["backend/**/*"]
interruptMode: never
---

# Backend

> `AI_RULES.md` là nguồn sự thật cao nhất. Trước lần sửa đầu tiên của từng file, đọc đúng mục liên quan trong [references/backend.md](references/backend.md) (và [backend-excel-import.md](backend-excel-import.md) khi chạm Import/Export), không nạp thừa.

| File / Tác vụ đang chạm | Mục cần đọc trong `references/backend.md` |
| --- | --- |
| Service CRUD, `BaseService` hooks, `partial`, `AggregateShape`, Ocelot | §1 Kiến Trúc Bắt Buộc |
| Controller, `Result<T>`, gRPC, exception handling | §2 API Contract & gRPC |
| Permission `Resource.Action`, edit-guard parity | §3 Auth & Guard Parity |
| EF Core, LINQ, soft-delete, snapshot cùng DB, Migration (§4.6) | §4 Data, EF Core, LINQ & Migration |
| Transaction nhiều bước, `WorkItem` compensation, Outbox/Saga | §5 ACID & Compensation Xuyên Service |
| `AbstractValidator<TDto>`, logging, narrow build & unit test | §6 Validation, Logging & Testing |
| `Shared.Enums`, `[Description]`, `IEnumLabelProvider` | §7 Enum, Nhãn Động & Description Metadata |

## Bất biến nhanh (cưỡng chế bởi `R10` / `R1-R11`)
- Phân lớp `API -> Services -> Repositories -> Data`; trả `Result<T>` (`400 BadRequest` cho lỗi nghiệp vụ); giữ nghiệp vụ chính trong `<Entity>Service.cs` (`#region`), chỉ tách `partial` thuộc whitelist `.Method/.Import/.Export/.Excel/.Print`; gom mọi `AbstractValidator<TDto>` cùng entity vào `<Entity>Validators.cs`.
- Cấm `ReconcileCollections`, `BeginTransactionAsync`/`CommitTransactionAsync` trực tiếp, `FromSqlRaw($"...")`, `.MaxBatchSize(...)`, `using` chéo tầng `Data`/`Repositories` khác service, `catch {}`, sửa tay migration/`ocelot.json` hay chạy `update-db`.
- Kiểm biên dịch hẹp bằng `cogain-lsp check` và `bash backend/fast-build.sh <Svc>.API.csproj`; được chạy unit/architecture test lọc không DB và `Edit` test sẵn có bị gãy (`AI_RULES.md` §2).

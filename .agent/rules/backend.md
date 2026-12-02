---
trigger: glob
glob: 'backend/**/*'
description: "Cogain backend domain rules: BaseService hooks, Result<T> error contract, permissions, EF Core/gRPC performance, logging."
condition: ["backend/**/*"]
paths: ["backend/**/*"]
interruptMode: never
---

# BACKEND.MD - Quy Tắc Miền Backend Cogain

> `AI_RULES.md` là source of truth cao nhất. Quy tắc đầy đủ (query optimization, gRPC helpers, Excel import, auth guardrails) xem [references/backend.md](references/backend.md) và [backend-excel-import.md](backend-excel-import.md).

## 1. Kiến trúc & Hợp đồng (§1, §1.6, §2, §3)
- Tầng `API -> Services -> Repositories -> Data`; dùng `BuildingBlocks/*`; tùy biến CRUD qua `BaseService` hooks (cấm override gốc); trả `Result<T>`/`Result`/`PagedResult<T>`, lỗi nghiệp vụ `400 BadRequest` (`Result.Failure(msg)` — cấm trả `401/403/409` tùy tiện gây lỗi interceptor FE).
- **Pragmatic SOLID**: Chỉ tách interface/factory/strategy khi có >=2 implementation thật, boundary IO/gRPC/DB/cache, hoặc lý do thay đổi độc lập; không đẻ wrapper 1-1 vô nghĩa.
- Cấm `catch (Exception)` quanh `Create`/`Update`/`SaveChangesAsync`; gRPC unary dùng `GrpcLookupFetchHelpers.FetchResultAsync` (`IGrpcStatusResponse`).
- **§1.6 Snapshot liên service**: Chức năng mới tham chiếu liên service bắt buộc dùng `[SnapshotReference]` + `AggregateShape` + `AggregateSnapshotService`; cấm fetch hoặc gán code/name thủ công trong luồng ghi. Quan hệ **cùng DB cấm snapshot code/name** (chỉ lưu FK).
- `AutoMapper` `MapFrom` cấm `is ... or/and` (`CS8122`). Permission dùng `Resource.Action`; employee-scoped đòi `X-Employee-Id` GUID; mọi đường ghi thay thế CRUD phải chạy đủ edit-guard (`ValidateCanEditAsync`, `ApprovedDate`, WorkItem).

## 2. EF Core, Migration & Performance (§4, §4.6)
- Soft-delete dùng `DeletedDate` + unique index `.HasFilter("\"deleted_date\" IS NULL")`. Read-only dùng `.AsNoTracking()`, `CancellationToken`, `.ToArray()` (`ANY(...)`), `.ToHashSet()`. Cột non-null mới phải khai báo `HasDefaultValue(...)`.
- **§4.6 Migration & CI**: Cấm tự viết/sửa tay migration/snapshot; chỉ dùng `./dev.sh add-migration|remove-migration`. **Cấm chạy hoặc nhắc user chạy `update-db` lên DB dev** (GitLab CI `migrate:<service>-api:dev` áp tự động).

## 3. ACID, Compensation & Enum (§5, §6, §7)
- **§5 ACID**: Multi-step write bắt buộc chạy qua `_workItemLifecycleService.ExecuteCompensatedTransactionAsync` (có gRPC WorkItem) hoặc `_unitOfWork.ExecuteInTransactionAsync` (chỉ DB). **Cấm** gọi `BeginTransactionAsync`/`CommitTransactionAsync`/`RollbackTransactionAsync` trực tiếp (`EnableRetryOnFailure`). gRPC không idempotent đặt ngoài lambda sau commit; cross-service/delete phải có compensation/outbox/saga.
- **§7 Enum & Nhãn động**: Enum `Shared.Enums` bắt buộc underlying `int`, `Type.Name` duy nhất, mọi member gắn `[Description("...")]` tiếng Việt; runtime lấy nhãn/parse qua `IEnumLabelProvider` (`EnumLabelSnapshot`) hoặc `StatusImportParser`, cấm `switch/case` dịch tay.
- Log Serilog qua `ILogger`; worker backend không sửa `backend/tests/*` (`R2`) hay chạy `dotnet test`/`build` (`R1`/`R8`).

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
- **Tách `partial` Service & `#region`**: `<Entity>Service.cs` chứa logic nghiệp vụ chính và chia gọn bằng `#region`; chỉ tách `partial` mới cho hậu tố chuẩn `.Method.cs`, `.Import.cs`, `.Export.cs`, `.Excel.cs`, `.Print.cs` (cấm đẻ partial vụn như `.PublicSubmit.cs`/`.Transition.cs` — chặn bởi `R10-no-micro-partial-service`).
- **Validation phân tầng**: stateless DTO validation (required, độ dài, enum, ngày, định dạng, quy tắc chéo trong DTO) đặt tại `AbstractValidator<TDto>` trong `<Service>.Services/Validation/`; Service chỉ giữ normalize và stateful/DB validation.
- Cấm `catch (Exception)` quanh `Create`/`Update`/`SaveChangesAsync`; gRPC unary dùng `GrpcLookupFetchHelpers.FetchResultAsync` (`IGrpcStatusResponse`).
- **§1.6 Snapshot liên service**: Chức năng mới tham chiếu danh mục `(Code, Name)` liên service bắt buộc dùng `[SnapshotReference]` + `AggregateShape` + `AggregateSnapshotService`; cấm fetch hoặc gán code/name thủ công trong luồng ghi. Với bảng con liên service nhiều trường tùy biến phi-`(Code, Name)` (như `SalesOrderPartnerContact`), lưu `Guid?` + các cột text snapshot nullable ngay trên bảng con sở hữu. Quan hệ **cùng DB cấm snapshot code/name** (chỉ lưu FK).
- Permission dùng `Resource.Action`; employee-scoped đòi `X-Employee-Id` GUID; mọi đường ghi thay thế CRUD phải chạy đủ edit-guard (`ValidateCanEditAsync`, `ApprovedDate`, WorkItem).
- **Đồng bộ bảng con & Cấm chéo tầng**: bắt buộc `IAggregateRoot<TEntity>` + `AggregateShape<TEntity>` + override `BuildIncomingGraph`; cấm `using` chéo tầng `Data`/`Repositories` của service khác (các mẫu tĩnh như `ReconcileCollections`, `catch {}`, `FromSqlRaw($"...")`, `.MaxBatchSize(...)`, secret cứng đã do guard `R10` chặn tự động).

## 2. EF Core, Migration & Performance (§4, §4.6)
- Soft-delete dùng `DeletedDate` + unique index `.HasFilter("\"deleted_date\" IS NULL")`. Read-only dùng `.AsNoTracking()`, `CancellationToken`, `.ToArray()` (`ANY(...)`), `.ToHashSet()`. Cột non-null mới phải khai báo `HasDefaultValue(...)`.
- **§4.6 Migration & CI**: Cấm tự viết/sửa tay migration/snapshot; chỉ dùng `./dev.sh add-migration|remove-migration`. **Cấm chạy hoặc nhắc user chạy `update-db` lên DB dev** (GitLab CI `migrate:<service>-api:dev` áp tự động). Khi thêm cột/quan hệ DB, chỉ hỏi xác nhận 1 câu trước khi code/sinh migration nếu yêu cầu thật sự mơ hồ giữa `>= 2` mô hình dữ liệu/cardinality khác hẳn nhau; khi ngữ cảnh/tiền lệ đã rõ bảng sở hữu và chỉ thêm cột nullable tương thích ngược thì tự chốt.

## 3. ACID, Compensation & Enum (§5, §6, §7)
- **§5 ACID**: Multi-step write bắt buộc chạy qua `_workItemLifecycleService.ExecuteCompensatedTransactionAsync` (có gRPC WorkItem) hoặc `_unitOfWork.ExecuteInTransactionAsync` (chỉ DB). **Cấm** gọi `BeginTransactionAsync`/`CommitTransactionAsync`/`RollbackTransactionAsync` trực tiếp (`EnableRetryOnFailure`). gRPC không idempotent đặt ngoài lambda sau commit; cross-service/delete phải có compensation/outbox/saga.
- **§7 Enum & Nhãn động**: Enum `Shared.Enums` bắt buộc underlying `int`, `Type.Name` duy nhất, mọi member gắn `[Description("...")]` tiếng Việt; runtime lấy nhãn/parse qua `IEnumLabelProvider` (`EnumLabelSnapshot`) hoặc `StatusImportParser`, cấm `switch/case` dịch tay.
- Log Serilog qua `ILogger`; worker backend kiểm biên dịch qua `cogain-lsp check` và `backend/fast-build.sh <Svc>.API.csproj` sau khi xong. Được chạy unit/architecture test lọc đích danh không chạm DB (`dotnet test --filter` trên `*UnitTests*`/`*Architecture.Tests*`) và `Edit` tệp test sẵn có cùng miền bị chính thay đổi làm gãy; cấm tự tạo file test mới (`test-author`) hoặc chạy toàn bộ test suite/`IntegrationTests` (`R1`/`R2`).

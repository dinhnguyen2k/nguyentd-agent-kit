# Backend Domain Reference (Cogain)

Chi tiết đầy đủ cho router [.agent/rules/backend.md](../backend.md). `AI_RULES.md` vẫn là source of truth cao nhất.

## §1. Kiến Trúc Bắt Buộc

1. **4 lớp**: `API -> Services -> Repositories -> Data`. Shared logic tại `backend/src/BuildingBlocks/*` (`Contracts`, `Infrastructure`, `Shared`). Gateway cấu hình qua `OcelotApiGw`.
2. **BaseService Hooks**: Cấm override phương thức gốc của `BaseService` (ngoại lệ duy nhất: aggregate nhiều sheet kèm `WorkItem` bỏ qua `ImportFromExcel` theo `backend-excel-import.md §0`). Tùy biến qua hooks (`BeforeCreateAsync`, `AfterMapperAsync`, `BeforeUpdateAsync`...).
   - **Quy ước `partial` Service, `#region` & ranh giới phân rã** ([solution-complexity.md](../solution-complexity.md)): Giữ nghiệp vụ chính (`Create`, `Update`, `PublicSubmit`, transition, helper vừa) trong `<Entity>Service.cs` chia gọn bằng `#region`; chỉ tách file `partial` cho phần thực sự dài thuộc whitelist `.Method.cs`, `.Import.cs`, `.Export.cs`, `.Excel.cs`, `.Print.cs` (hậu tố khác trong `/Implement/` bị chặn bởi `R10-no-micro-partial-service`). Phân biệt rõ: tách **pure domain policy** (không phụ thuộc DB/DI, đóng gói bất biến phức tạp để kiểm thử độc lập) là hợp lệ dù chỉ có 1 nơi gọi, còn tách micro-partial chỉ để dời thân hàm thì cấm. Khi dịch vụ lớn trộn nhiều miền trách nhiệm độc lập, phân rã theo miền nghiệp vụ thay vì dồn hết vào `.Method.cs`; luôn đối chiếu năng lực `BaseService`/`AggregateShape`/`BuildingBlocks` trước khi tự viết, nhưng tránh ép tái dùng sai hợp đồng bằng chuỗi cờ.
3. **Excel Import/Export**: Xem [.agent/rules/backend-excel-import.md](../backend-excel-import.md).
4. **Snapshot liên service (§1.6)**: Chức năng mới tham chiếu danh mục `(Code, Name)` liên service bắt buộc dùng `[SnapshotReference]` + `AggregateShape` + `AggregateSnapshotService` (`docs/adr/0003-aggregate-write-pipeline.md`). Cấm fetch hoặc gán code/name thủ công trong luồng ghi. Với bảng con liên service nhiều trường tùy biến phi-`(Code, Name)` (vd `SalesOrderPartnerContact`), lưu `Guid?` + các cột text snapshot nullable ngay trên bảng con sở hữu. Quan hệ cùng DB cấm snapshot code/name (chỉ lưu FK).
5. **AutoMapper Expression**: Trong `*MappingProfile*.cs`, `opt.MapFrom(...)` nhận `Expression<Func<...>>` - cấm dùng `is ... or/and` (`CS8122`, bị chặn bởi `R10`).
6. **Đồng bộ bảng con (`AggregateShape`)**: Cấm dùng `ReconcileCollections`/`ReconcileCollectionsAsync` (`[Obsolete]`, `R10`); aggregate root phải implement `IAggregateRoot<TEntity>`, khai báo `AggregateShape<TEntity> Shape` và override `BuildIncomingGraph` trong Service.
7. **Route Ocelot**: `backend/src/ApiGateways/OcelotApiGw/ocelot.json` là file sinh ra, cấm sửa tay. Controller mới khai báo khóa entity số ít (vd `DeliveryAcceptanceReport`) vào mục `CacheKeys` của `<Svc>.API/appsettings.json` bằng `cogain-fast ocelot-keys add --service <Svc> --key <Key> [--value <Prefix>] --merge` (report/controller không sinh mã để `--value` trống; lệnh chạy `node backend/merge-ocelot.js` + prettier); xem khóa hiện có bằng `cogain-fast ocelot-keys list --service <Svc>`. Chỉ commit diff `ocelot.json` khi chỉ có route mới, không mất route cũ. Sàn gRPC `RequiredServiceVersions` cũng sửa qua lane riêng: `cogain-fast service-versions list|set --service <Svc> [--dependency <Dep> --version <x.y.z>]` (từ chối hạ sàn).

## §2. API Contract & gRPC

1. **Wrapper chuẩn**: `Result<T>`, `Result`, `PagedResult<T>`. Lỗi nghiệp vụ trả `400 BadRequest` (`Result.Failure(msg)`); cấm trả `401`, `403`, `409` tùy tiện gây lỗi interceptor Frontend.
2. **gRPC qua core**: Bắt buộc dùng `GrpcLookupFetchHelpers.FetchResultAsync` (`backend/src/BuildingBlocks/Infrastructure/Services/Import/GrpcLookupFetchHelpers.cs`) cho unary RPC có `Success`/`Message`; response implement `IGrpcStatusResponse` (`backend/src/BuildingBlocks/Contracts/Protos/GrpcStatusResponse.cs`, không sửa `.proto` sinh tự động). Không lặp `try/catch` hay wrapper kiểm tra null/`Success` ở service; lỗi nghiệp vụ trả `Result.Failure(msg)` (không tự chọn `5xx`, không nuốt lỗi).
3. **Không bọc luồng ghi bằng `catch (Exception)`**: Cấm `catch (Exception)` quanh `base.Create`/`base.Update`/`SaveChangesAsync`/`CreateWithWorkItemAsync` vì `GlobalExceptionHandlerMiddleware` và `PostgresErrorFormatter` xử lý log + mã tham chiếu chuẩn.

## §3. Auth & Guard Parity

1. **Permission Model**: `Resource.Action` (resolve qua `PermissionPolicyProvider`, `PermissionAuthorizationHandler`). Employee-scoped flow yêu cầu header `X-Employee-Id` GUID hợp lệ. Cấm hardcode secrets hoặc bypass auth/authz.
2. **Edit-guard parity**: Mọi đường ghi thay thế CRUD chuẩn (bulk update, endpoint từng tab, background job) phải chạy đủ guard nghiệp vụ (`ValidateCanEditAsync`, `ApprovedDate`, trạng thái WorkItem). Với luồng import Excel có upsert, xem yêu cầu kiểm `ApprovedDate` và khóa hàng `ExecuteUpdateAsync` tại [backend-excel-import.md §4.2](../backend-excel-import.md).

## §4. Data, EF Core, LINQ & Migration

1. **Soft-delete**: Dùng `DeletedDate`; khi kết hợp Unique index phải có `.HasFilter("\"deleted_date\" IS NULL")`.
2. **Query & gRPC & LINQ Optimization**:
   - Read-only lượng lớn dùng `.AsNoTracking()`. Truyền `CancellationToken` xuyên suốt. Tránh N+1 bằng projection/include có chủ đích.
   - `IN` tập lớn dùng `arrayIds.Contains(x.Id)` (`.ToArray()`) để dịch thành `ANY(...)` trên PostgreSQL.
   - Chỉ gọi gRPC khi list request có phần tử; rỗng trả `Task.FromResult`.
   - Lookup dùng `.ToHashSet()` thay cho `.Distinct().ToList()`. Distinct/lọc rỗng trên `Guid`/`int` trước `.ToString()`.
3. **CẤM snapshot code/name cùng DB**: Entity cùng database chỉ lưu khóa ngoại ID và resolve qua navigation/projection/lookup khi đọc; không tự ý xóa cột cũ khi chưa có yêu cầu.
4. **EF Core Migration & CI (§4.6)**: Cấm tự viết/sửa tay migration hoặc snapshot; chỉ dùng `./dev.sh add-migration|remove-migration`. **Cấm chạy hoặc nhắc user chạy `update-db` lên DB dev dùng chung** - GitLab CI áp tự động qua `migrate:<service>-api:dev` (`.gitlab/ci/migrate.yml`). Đổi schema xong: chạy `add-migration` cục bộ (1 lần/service, kiểm tra drift sạch); chỉ `git commit`, `git push`, tạo hoặc merge MR vào `develop` (`cogain-fast gitlab-mr`) khi người dùng yêu cầu rõ ràng (`AI_RULES.md` §4). Dừng báo ngay nếu phát hiện drift ngoài phạm vi.
5. **Default cột non-null mới**: Enum/bool/số có default nghiệp vụ khác `default(T)` phải khai báo `HasDefaultValue(...)` trước `add-migration`.
6. **Cấm cứng an toàn dữ liệu (`R10`)**: Cấm nội suy chuỗi trong `FromSqlRaw($"...")`/`ExecuteSqlRaw($"...")` (dùng `FromSqlInterpolated` hoặc tham số hóa), cấm `.MaxBatchSize(...)`, cấm `using` chéo tầng `Data`/`Repositories` của service khác, và cấm để `catch {}` rỗng hoặc `new NotImplementedException()`.

## §5. ACID & Compensation Xuyên Service

1. **Multi-step write trong cùng service**: Mọi `DbContext` đều bật `EnableRetryOnFailure`, bắt buộc mở transaction qua execution strategy:
   - Có gRPC ghi WorkItem: `_workItemLifecycleService.ExecuteCompensatedTransactionAsync(scopeName, async scope => ...)` (trả `Result.Failure` tự rollback DB và compensate remote).
   - Chỉ ghi DB: `_unitOfWork.ExecuteInTransactionAsync(async () => ...)` (tự join transaction lồng).
   - **CẤM** gọi `_unitOfWork.BeginTransactionAsync`/`CommitTransactionAsync`/`RollbackTransactionAsync` hoặc `Database.BeginTransactionAsync` trực tiếp (`InvalidOperationException` với `NpgsqlRetryingExecutionStrategy`).
   - Lambda có thể retry khi lỗi transient: gRPC không idempotent đặt ngoài lambda sau commit. Xóa hẳn code transaction cũ/try-catch rỗng.
2. **Cross-service & Delete flow**: Chọn rõ Compensation (strong consistency), Outbox/Inbox (eventual), hoặc Saga (long-running). Import gRPC trước commit phải có hoàn tác khi local commit fail; `remote first -> local second` phải compensate; `local first -> remote second` phải ngăn/sửa orphaned remote state.

## §6. Validation, Logging & Testing

- **Phân tầng Validation (FluentValidation vs Service)**:
  - **Stateless DTO validation** (required, `MaximumLength`, `IsInEnum`, khoảng ngày/regex, quy tắc chéo giữa các trường trong cùng DTO) **bắt buộc** khai báo qua `AbstractValidator<TDto>` trong `<Service>.Services/Validation/`, gom mọi validator của cùng một entity vào duy nhất 1 tệp `<Entity>Validators.cs` (đã auto-scan qua `AddValidatorsFromAssemblyContaining` và chặn tự động trước Controller bởi `FluentValidationActionFilter`; không mutate/Trim DTO trong validator; form công khai có honeypot bọc bằng `When(x => string.IsNullOrWhiteSpace(x.Honeypot), ...)`). Mẫu tham chiếu: `HR.Services/Validation/HR/EmployeeContractValidators.cs`.
  - **Service layer** chỉ giữ chuẩn hóa (`Trim`, rỗng -> `null`) và **stateful/DB validation** (kiểm tra khóa ngoại tồn tại/active, quyền, trạng thái WorkItem/lifecycle, check dữ liệu đã lưu trong DB).
- **Luật vệ sinh C# bắt buộc trên Pre-commit & MR CI (`docs/coding-rules.md` / `be-conventions` / `cogain-fast check lint`):** cấm `.Wait()` / `.GetAwaiter().GetResult()` (`no-sync-over-async`), cấm `async void` trừ `*EventArgs` (`no-async-void`), cấm `new HttpClient(...)` dùng `IHttpClientFactory` (`no-new-httpclient`), cấm `Console.Write/WriteLine` trừ `Program.cs`/`*Seeder.cs` (`no-console-in-backend`), cấm `catch` rỗng không comment giải thích (`no-empty-catch`). Lưu ý: `// cogain-allow:` đã bị tắt toàn repo từ 16/12/2026 (`ccd403f379`), phải sửa đúng code thay vì né rule; kiểm tra thay đổi rule gốc từ Git bằng `cogain-fast check rules`.
- Log Serilog có cấu trúc qua `ILogger`; cấm nuốt lỗi. Worker backend chạy `cogain-fast check` + `cogain-fast check be <Svc>.API.csproj` trước khi bàn giao; được chạy `dotnet test --filter` hẹp trên `*UnitTests*`/`*Architecture.Tests*` (không chạm DB/`IntegrationTests`), sửa test cũ bị gãy và thêm regression test hẹp vào hạ tầng test sẵn có cùng miền (`AI_RULES.md` §2).

## §7. Enum, Nhãn Động & Description Metadata

1. Enum trong `Shared.Enums` bắt buộc underlying `int`, `Type.Name` (`EnumKey`) không trùng giữa các namespace, gắn `[Description("...")]` tiếng Việt có dấu cho **tất cả** member; nếu cần tiếng Anh/alias cũ cập nhật `en.json` và `aliases.json` trong `BuildingBlocks/Infrastructure/Localization/EnumLabels/`.
2. Runtime lấy nhãn/options/parse qua `IEnumLabelProvider` (`EnumLabelSnapshot`: `labels.Label(...)`, `labels.Options<TEnum>()`, `labels.TryParse<TEnum>(...)`). `EStatus` Excel dùng `StatusImportParser.TryParse`/`Options`. Chỉ dùng `enumValue.GetDescription()` ở chỗ thuần tĩnh không DI. Cấm tự viết `switch/case` hay map chuỗi thủ công để dịch/parse enum.

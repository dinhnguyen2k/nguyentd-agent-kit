---
name: cogain-baseservice-hooks
description: Extends Cogain BaseService through supported hooks without replacing shared CRUD orchestration. Use when changing CRUD, AutoFilter, create/update/delete lifecycles, dropdowns, or shared service behavior in backend/**.
metadata:
  version: 2.0.0
  layer: project-skill
---

# Cogain BaseService Hooks

`BaseService` sở hữu orchestration; service con chỉ override hook nhỏ nhất đúng pha.

## 1. Hook Inspector CLI (`cogain-fast inspect-hooks`)
Tra chữ ký thật trong `BaseService*.cs` và các service lân cận đang override trước khi sửa:
```bash
cogain-fast inspect-hooks --list --json
cogain-fast inspect-hooks --hook BeforeApplyAutoFilterCoreAsync --service HR --json
```
Bản đồ định tuyến chi tiết: [references/hook-map.md](references/hook-map.md).

## 2. Choose the Seam
| Need | Preferred Seam |
| --- | --- |
| Include riêng 1 read path | `BeforeGetByIdAsync`, `BeforeGetPagedAsync`, `BeforeGetAllAsync`, `BeforeGetDropdownAsync` |
| Filter chung paged + non-paged / chỉ paged | `BeforeApplyAutoFilterCoreAsync` / `BeforeApplyAutoFilterAsync` |
| Enrich entity / DTO | `AfterGet*Async` / `BeforeReturnGet*Async` |
| Stateful/DB validation & mapping (stateless DTO validation → `AbstractValidator<TDto>`) | `BeforeCreateAsync`, `AfterMapperAsync`, `BeforeUpdateAsync`, `AfterMappingAsync` |
| Child sync / sau khi sync con | `[skill:cogain-child-sync]` / `AfterChildrenSyncedAsync` |
| Wrap Create/Update trong WorkItem/Tx | `ExecuteCreateWriteAsync` / `ExecuteUpdateWriteAsync` (`write.PersistAsync()`) |
| Post-save / Delete / Excel | `AfterCreateAsync`, `AfterUpdateAsync` / `GetEntityForDeleteAsync`, `BeforeDelete*Async` / `[skill:cogain-excel-import-export]` |

**Read-path parity**: DTO có trường map/tính từ navigation (vd loại phiếu cha dùng cho policy) phải nạp navigation đó ở mọi read path trả DTO; Include trong `BeforeApplyAutoFilter*Async` không phủ GetById, nên bổ sung qua `BeforeGetByIdAsync` hoặc gán tường minh trước khi tính policy.

## 3. Hard Boundaries
- Không override orchestration chính hoặc chèn nhánh entity riêng vào `BaseService`.
- Không gọi `ReconcileCollections*` (dùng `AggregateShape`); không tự viết kiểm trùng mã khi đã dùng `[CodeGeneration]` + `CodeReservationScope`.
- Không bọc `base.Create`/`base.Update` trong outer transaction (snapshot thu thập ngoài transaction sẽ fail-fast); lưu ý `AfterMappingAsync` chạy *trước* child sync (`AfterChildrenSyncedAsync` chạy *sau*).
- Không gọi remote write trong transaction mà thiếu compensation/outbox/saga.
- Không viết tay stateless DTO validation (required, độ dài, enum, format) trong hook `BeforeCreateAsync`/`BeforeUpdateAsync` hoặc Service khi DTO đi qua `FluentValidationActionFilter`; hãy đặt ở `AbstractValidator<TDto>` trong `<Service>.Services/Validation/`. Không đẻ file `partial` nhỏ vụn; chỉ tách `.Method.cs`, `.Import.cs`, `.Export.cs`, `.Excel.cs`, `.Print.cs` và dùng `#region` trong file Service chính.

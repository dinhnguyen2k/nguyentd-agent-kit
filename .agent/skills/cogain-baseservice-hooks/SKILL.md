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
bash .agent/scripts/cogain-fast.sh inspect-hooks --list --json
bash .agent/scripts/cogain-fast.sh inspect-hooks --hook BeforeApplyAutoFilterCoreAsync --service HR --json
```
Bản đồ định tuyến chi tiết: [references/hook-map.md](references/hook-map.md).

## 2. Choose the Seam
| Need | Preferred Seam |
| --- | --- |
| Include riêng 1 read path | `BeforeGetByIdAsync`, `BeforeGetPagedAsync`, `BeforeGetAllAsync`, `BeforeGetDropdownAsync` |
| Filter chung paged + non-paged / chỉ paged | `BeforeApplyAutoFilterCoreAsync` / `BeforeApplyAutoFilterAsync` |
| Enrich entity / DTO | `AfterGet*Async` / `BeforeReturnGet*Async` |
| Create / Update validation & mapping | `BeforeCreateAsync`, `AfterMapperAsync`, `BeforeUpdateAsync`, `AfterMappingAsync` |
| Child sync / sau khi sync con | `[skill:cogain-child-sync]` / `AfterChildrenSyncedAsync` |
| Wrap Create/Update trong WorkItem/Tx | `ExecuteCreateWriteAsync` / `ExecuteUpdateWriteAsync` (`write.PersistAsync()`) |
| Post-save / Delete / Excel | `AfterCreateAsync`, `AfterUpdateAsync` / `GetEntityForDeleteAsync`, `BeforeDelete*Async` / `[skill:cogain-excel-import-export]` |

## 3. Hard Boundaries
- Không override orchestration chính hoặc chèn nhánh entity riêng vào `BaseService`.
- Không gọi `ReconcileCollections*` (dùng `AggregateShape`); không tự viết kiểm trùng mã khi đã dùng `[CodeGeneration]` + `CodeReservationScope`.
- Không bọc `base.Create`/`base.Update` trong outer transaction (snapshot thu thập ngoài transaction sẽ fail-fast); lưu ý `AfterMappingAsync` chạy *trước* child sync (`AfterChildrenSyncedAsync` chạy *sau*).
- Không gọi remote write trong transaction mà thiếu compensation/outbox/saga.

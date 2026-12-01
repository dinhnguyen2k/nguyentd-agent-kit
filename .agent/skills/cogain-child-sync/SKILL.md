---
name: cogain-child-sync
description: Declares and changes Cogain aggregate child collections through AggregateShape (sync, soft-delete, includes, snapshot nodes, mapping). Use when adding or changing nested update DTOs, child tables, BuildIncomingGraph, AggregateShape, SyncCollection on tab/import/confirm paths, or legacy ReconcileCollections behavior.
metadata:
  version: 2.1.0
  layer: project-skill
---

# Cogain Aggregate Child Sync

Quyết định chuẩn: `docs/adr/0003-aggregate-write-pipeline.md` & `docs/snapshot-policy-development-guide.md`.
Mẫu chuẩn: `SalesOrder.cs`, `SalesOrderService.cs`, `ProductionOrderService.cs`.

## 1. Required Pattern
1. Root entity implement `IAggregateRoot<TSelf>` và khai báo `public static AggregateShape<TSelf> Shape`.
2. Mỗi collection con là `ChildrenById` hoặc `ChildrenByKey` kèm callback `update` (grandchild lồng trong builder con).
3. Service override `BuildIncomingGraph(TUpdateDto dto, TEntity existing)` — giữ `null` khi DTO gửi `null`.
4. AutoMapper: `IgnoreAggregateChildren()` (DTO -> entity) & `MapActiveChildren()` (entity -> DTO).
5. Có `[SnapshotReference]`: inject `AggregateSnapshotService` và gọi `UseSnapshots(service)` trong constructor; write path WorkItem override `ExecuteCreateWriteAsync`/`ExecuteUpdateWriteAsync` + `write.PersistAsync()`.

## 2. Keys, Null Semantics & Write Paths
- `ChildrenById`: khớp theo `Id`; `ChildrenByKey`: khớp `Id` trước rồi natural key (chỉ cột định danh); duplicate `Id` ném lỗi trước khi ghi; dòng mới giữ `Id` (`IUnitOfWork.MarkAdded(sync.Added)`).
- `NullMeans.Keep` (mặc định giữ nguyên khi `null`), `NullMeans.ClearAll` (soft-delete toàn bộ khi `null`); mảng rỗng luôn soft-delete toàn bộ; `ManagedWhen(predicate)` giới hạn phạm vi màn hình sở hữu; soft-delete lan xuống subtree.
- Tab update: `TabUpdateHelpers.UpsertTabWithSnapshotAsync`. Import/confirm: `AggregateSynchronizer.SyncCollection` + `MarkAdded`, thu thập snapshot ngoài transaction và `Apply` trước `SaveChanges`.

## 3. Boundaries
- Quan hệ 1-1 xử lý trong `update` của node cha; callback `update` phải copy đủ mọi cột mutable (không đụng `Id`, parent FK, audit, snapshot).
- Không tự viết update includes/ignore/soft-delete filter cho collection đã có trong `Shape`; không remove khỏi EF navigation khi FK required; không gán `LastModified*` thủ công; không dùng `ReconcileCollections*` (`[Obsolete]`, `R10`); entity không phụ thuộc DTO.
- `AddAggregateShapeValidation<AppDbContext>()` kiểm tra shape khớp model EF khi khởi động app.

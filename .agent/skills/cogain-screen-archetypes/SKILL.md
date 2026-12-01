---
name: cogain-screen-archetypes
description: Maps Cogain feature and screen archetypes to mandatory backend helpers and frontend shared components. Use when planning, creating, reviewing, or refactoring CRUD list screens, document forms, HR confirmation flows, or payroll/period reports.
metadata:
  version: 2.0.0
  layer: project-skill
---

# Cogain Screen Archetypes

Nguồn chân lý máy đọc được: `.agent/contracts/archetype-exemplars.json` (gồm 4 archetype `crud-list`, `document-child-sync-form`, `payroll-period-report`, `hr-confirm` và 5 bất biến toàn cục).

## 1. CLI Kiểm Tra Archetype & UI Budget
```bash
# Liệt kê archetypes & 5 bất biến toàn cục từ archetype-exemplars.json
bash .agent/scripts/cogain-fast.sh audit-archetype list --json
bash .agent/scripts/cogain-fast.sh audit-archetype info --archetype crud-list --json

# Rà tĩnh 5 bất biến Cogain trên phạm vi file/thư mục sửa
bash .agent/scripts/cogain-fast.sh audit-archetype audit --paths frontend/bizdoc/src/routes/_app/foo/ --json

# Quét AST UI-UX & khóa token / chiều ngang UI
bash .agent/scripts/cogain-fast.sh ui-audit frontend/bizdoc/src/routes/_app/foo/
bash .agent/scripts/cogain-fast.sh ui palette <app>
bash .agent/scripts/cogain-fast.sh ui budget --help
```

- Khi sửa hàng loạt `loading={*.isFetching}` trên `CustomTable`/`ReportDetailTable` hoặc `meta.sortKey` chết, gọi `[skill:codemod]` thay vì sửa tay.

## 2. Cổng UX & 5 Bất Biến Cốt Lõi
- **UI Blueprint**: khóa semantic tokens của app đích (`palette`), kiểm `budget` với số cột + nút `ActionStack` thực tế, khai báo đủ nhánh `loading` vs `fetching`, `empty`, `error`, `isLocked`. Ưu tiên bố cục tối ưu tiện ích người dùng, không sao chép UX debt màn cũ.
- **CRUD List**: `MasterDetailLayout` + `TableToolbar` + `CustomTable` với `rowActions` (cấm tự dựng cột `id: 'actions'`).
- **Document Form & Child Sync**: nạp `[skill:cogain-form-rhf-zod]` & `[skill:cogain-child-sync]`; giữ `createdById`/`createdOrganizationId` khi có `CreatorSelector`/`useRefDocSelector`; bảng con `ResizableWrapTable` dùng `insert`/`remove` (tránh `replace()`); snapshot thu thập ngoài transaction.
- **Payroll Report**: dùng `PayrollReportQueryHelper.TryResolvePayrollPeriod` & `GetClosedWorkItemIdsAsync` (không suy từ `HrConfirmedDate != null`); FE xử lý `isFilterPending` ẩn số liệu kỳ cũ.
- **HR Confirm**: dùng `HrConfirmSnapshotPolicy<TEntity>`; chỉ ghi `HrConfirmedDate`/`HrConfirmedById` khi `StatusEnum == (int)EWorkItemStatus.Closed`.

Chi tiết đầy đủ 4 archetype & tối ưu render báo cáo: [Archetype Details](references/archetype-details.md), [Payroll Report Render Proposal](references/payroll-report-render-proposal.md).

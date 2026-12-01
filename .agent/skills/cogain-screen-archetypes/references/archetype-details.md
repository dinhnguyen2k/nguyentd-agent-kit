# Cogain Screen Archetypes — Chi Tiết 4 Mẫu Chuẩn

Tra bảng file mẫu mới nhất qua `node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs info --archetype <name> --json` hoặc `.agent/contracts/archetype-exemplars.json`.

## 1. Màn Danh Sách CRUD (`crud-list`)
- Khung: `MasterDetailLayout` + `TableToolbar` + `CustomTable` với `rowActions` (`RowActionsConfig`), `<ColumnCode />`, `<DoubleLineCell />`, `useAuditColumns()`.

## 2. Form Chứng Từ & Bảng Con (`document-child-sync-form`)
- Nạp kèm `[skill:cogain-form-rhf-zod]` và `[skill:cogain-child-sync]`.
- `CreatorSelector` / `useRefDocSelector`: giữ `createdById` và `createdOrganizationId` từ schema -> defaults -> `reset` -> submit -> `CreateWorkItemRequest`.
- Bảng con FE: `FormTabsSection`, `ResizableWrapTable` (`isSubTable`, `headerVariant="sub-primary"`, `disableEntryAnimation`) + `useFieldRowActions` + `DeleteConfirm`, cô lập `useWatch` mảng con xuống component lá `React.memo`, giữ `field.id` qua `insert`/`remove` thay vì `replace()`.
- Snapshot BE: `[SnapshotReference]` trên FK, node trong `AggregateShape`, `UseSnapshots(AggregateSnapshotService)`; thu thập ngoài transaction.

## 3. Báo Cáo Kỳ Lương (`payroll-period-report`)
- **BE**: dùng `PayrollReportQueryHelper.TryResolvePayrollPeriod` & `GetClosedWorkItemIdsAsync` (không suy từ `HrConfirmedDate != null`); kỳ chấm công dùng `AttendancePeriodCalendar` (`TYPQUA03`); cảnh báo dùng `PayrollWarningPolicy` (`IsSuppressed`, kiểm `WarningPolicyChanged`); cắt kỳ theo mốc nghiệp vụ đã chốt; xuất Excel qua `ReportExecution.RunPageAsync`/`RunReadAsync`/`RunExportStreamAsync` (`MaxExportRows` 100.000) + `ExcelReportWriter.WriteToStream` + `FilterLabels`. Export đầu phiếu+chi tiết: truy vấn chi tiết giữ `ORDER BY`, đầu phiếu dùng subquery `Contains` + `ToDictionaryAsync`. `pg_stat_activity` `ClientWrite` = chờ ghi client, chưa đủ kết luận SQL chậm.
- **FE**: `ReportLayout`, `ReportPanel`, `ReportSummaryTable`, `ReportDetailTable`, `ReportFilterChips`, `<PayrollPeriodInput />`; hooks `useReportSummaryQuery`, `useReportPageQuery`, `useReportExcelExport`; khi `isFilterPending` (đổi kỳ/lọc) ẩn số cũ (`undefined`/`[]`) và hiện `ReportLoadingIndicator` cạnh `PayrollPeriodInput`. Tối ưu render bảng nặng: [payroll-report-render-proposal.md](payroll-report-render-proposal.md).

## 4. Luồng Nhân Sự Xác Nhận (`hr-confirm`)
- **BE**: implement `IHrConfirmable`, đăng ký `HrConfirmSnapshotPolicy<TEntity>`, `CollectAsync` trước transition và `Apply` trong transaction; chỉ ghi `HrConfirmedDate`, `HrConfirmedById` (và `IsHrConfirm = true`) khi `StatusEnum == (int)EWorkItemStatus.Closed`.
- **FE**: hiển thị `hrConfirmedDate`, `hrConfirmedByNameSnapshot`; màn dưới `frontend/hrm/src/routes/_app/hr-confirm/*` dùng `HR_CONFIRM` và `hr-confirm-utils.ts`.

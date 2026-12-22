---
name: cogain-excel-import-export
description: Extends Cogain BaseService Excel import/export through supported hooks, ClosedXML conventions, validation, batch lookup, and compensation rules. Use for ImportFromExcel, ExportTemplateAsync, ExportDataAsync, templates, or spreadsheet mappings.
metadata:
  version: 1.2.0
  layer: project-skill
---

# Cogain Excel Import/Export

Đọc `.agent/rules/backend-excel-import.md` và [detailed-rules.md](references/detailed-rules.md) khi thiết kế schema sheet, batch lookup, layout `ExcelDataExporter`/`ExcelReportWriter`, hoặc luồng upsert; xác nhận signature thật trong `BaseService.cs` & `WorkItemImportExecution.cs`.

## 1. Orchestration & Batching
- **Mặc định (`BaseService`)**: KHÔNG override `ImportFromExcel`/`ExportTemplateAsync`/`ExportDataAsync`; mở rộng qua hooks (`CustomParseExcelToDtosAsync`, `LoadImportReferencesAsync`, `ValidateImportDtosAsync`, `CustomImportMappingAsync`, `PrepareImportEntitiesAsync`, `SaveImportEntitiesAsync`).
- **Luồng lớn nhiều sheet (`WorkItem`)**: đọc bằng `ExcelWorkbookStreamReader` (tôn trọng `Date1904` qua `ExcelParsingHelpers`); điều phối qua `WorkItemImportExecution.RunAsync`; tạo mới `AddRangeAsync` + `SaveChangesAsync` trong vùng tắt `AutoDetectChanges`; cập nhật `QueryAggregate()` (`AsSplitQuery`) + `AggregateSynchronizer.Sync` + `MarkAdded` + `SaveTrackedChangesAsync` (tự khôi phục `AutoDetectChanges` trong `finally`). Cấm tự dựng SQL `INSERT`/`COPY`.
- Batch-load toàn bộ lookup (`Task.WhenAll` cho lookup độc lập) trước vòng lặp dòng; không gọi DB/gRPC theo từng ô/dòng.
- Chặn bản ghi đã duyệt (`ApprovedDate != null`) và giành khóa có điều kiện trong transaction cả lần đầu lẫn retry (`ClaimUnapprovedOrdersAsync`); thu thập snapshot ngoài transaction; **cấm ghi `AsyncLocal`** trong `BeforeTransactionAsync`.

## 2. Export & Verification
- Re-importable: `ExcelDataExporter.WriteBytes`; báo cáo phân tích: `ExcelReportWriter.Write` với `FilterLabels` đọc được (không xuất GUID thô, secret, audit nội bộ).
- Bảo đảm đối xứng cột Template <-> Parser <-> Validation <-> Export; không ép giá trị lỗi về default; benchmark tuân thủ `.agent/rules/backend-excel-import.md` §5 (`>= 7` lượt, tính median/min/max/p95 và delta% từ kết quả đo): đo bằng `cogain-fast run measure` theo [performance-profiling §1](../performance-profiling/SKILL.md), không tự viết script đo. Import/export file dài vượt timeout 30 giây của `run measure`: đo bằng luồng E2E, không so bằng `run measure`.

---
trigger: glob
glob: 'backend/src/Services/**/*.Import*.cs,backend/src/Services/**/*.Export*.cs,backend/src/Services/**/*ReportService*.cs'
description: "Router & bất biến cốt lõi cho Backend Excel Import/Export/Report; chi tiết schema, streaming và upsert xem tại cogain-excel-import-export."
condition: ["backend/src/Services/**/*.Import*.cs", "backend/src/Services/**/*.Export*.cs", "backend/src/Services/**/*ReportService*.cs"]
paths: ["backend/src/Services/**/*.Import*.cs", "backend/src/Services/**/*.Export*.cs", "backend/src/Services/**/*ReportService*.cs"]
interruptMode: never
---

# Backend Excel Import/Export Rules

> Chi tiết schema legacy, builder xuất file, upsert nâng cao và streaming nằm tại `[skill:cogain-excel-import-export]` (`.agent/skills/cogain-excel-import-export/references/detailed-rules.md`); tệp này chỉ giữ các bất biến bắt buộc khi chạm mã Import/Export/Report.

## Bất biến bắt buộc
1. **Mở rộng qua hook `BaseService`**: `CustomParseExcelToDtosAsync` -> `LoadImportReferencesAsync` -> `ValidateImportDtosAsync`/`ValidateImportAsync` -> `CustomImportMappingAsync` -> `PrepareImportEntitiesAsync` -> `SaveImportEntitiesAsync` (gom lỗi qua `CreateImportValidationFailure`); export qua `GetExportTemplateFileName`/`GenerateTemplateBytesAsync`/`GenerateExportDataBytesAsync`. Ngoại lệ đa sheet kèm `WorkItem` (`ProductionOrderService`, `OvertimeRequestService`) bắt buộc đi qua `WorkItemImportExecution.RunAsync` (tôn trọng `Date1904`, `AutoDetectChanges` scope, tải lại graph khi retry `attempt > 0`).
2. **Tuyến tính & Không N+1**: Hàm parse chỉ đọc ô ra `Parsed{Sheet}Row` giữ mã thô và báo lỗi `sheet + dòng + trường`; **cấm tuyệt đối gọi DB/gRPC hay `AddAsync`/`SaveChangesAsync` trong vòng parse/validate**. Gom khóa cần tra vào `HashSet`, ngắt sớm khi rỗng, tải song song nguồn độc lập bằng `Task.WhenAll`.
3. **Một trục ghi EF Core chuẩn (`ADR-0003`/`ADR-0004`)**: Tạo mới bằng `AddRangeAsync` + `SaveChangesAsync`; cập nhật truy vấn ID trước -> tải `QueryAggregate().AsSplitQuery()` -> đồng bộ qua `AggregateShape`/`AggregateSynchronizer.Sync` để bảo toàn snapshot lịch sử. Cấm cấu hình `MaxBatchSize`, SQL `INSERT`/`COPY` thủ công hay tầng bulk song song.
4. **Xuất chuẩn & Đối xứng Import/Export**: Mọi xuất Excel dùng `Infrastructure.Services.Excel` (`ExcelDataExporter.WriteBytes` cho dữ liệu tái nhập - không cột STT/dòng tổng làm gãy nhập lại; `ExcelReportWriter.Write` cho báo cáo đối soát - truyền ngày/giờ đúng kiểu, không in GUID thô). Cấm tự dựng `new XLWorkbook()` hay gọi `AdjustToContents()`.
5. **Gọn cấu trúc (`R10-no-micro-partial-service`)**: Import `< 100` dòng giữ `#region Import` trong `{Entity}Service.cs`; import lớn gom tối đa 1 tệp `{Entity}Service.Import.cs` (+ `.Export.cs` nếu cần), cấm tách partial 2 tầng.
6. **Thông báo lỗi đọc được & hành động được (`import-error-message-actionable`)**: Mỗi lỗi resolve/validate nói rõ lỗi nằm ở file, danh mục hay hệ thống bằng lời người dùng cuối hiểu (không thuật ngữ kỹ thuật); kèm sheet, dòng, cột, giá trị, mã nhân viên nếu có; khi trùng hoặc mơ hồ liệt kê mã các bản ghi xung đột; nêu cách xử lý chạy được. Gom mọi dòng lỗi trong một lượt, không `throw` ở dòng đầu (sẽ rơi vào thông báo chung "Lỗi khi đọc file Excel"). Comment hàm resolve phải nói "trùng" là trùng cái gì.
   - Xấu: `Giá trị "Phòng ban A" trùng với nhiều bản ghi.`
   - Tốt: `Sheet "Nhân viên", dòng 12, cột "Phòng ban": "Phòng ban A" trùng tên ở 2 danh mục (mã PB01, PB07). Đổi tên một trong hai danh mục để tên không trùng, rồi nhập lại.`

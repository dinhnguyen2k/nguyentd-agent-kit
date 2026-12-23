---
description: "Tạo implementation plan có bất biến và tiêu chí kiểm chứng rõ ràng trước khi viết code."
---

# Planning Workflow

Giao thức lập kế hoạch, khóa bất biến và nghiệm thu cho `Main` (luật gốc, quyền và Xanh - Vàng - Đỏ theo `AI_RULES.md` §1-§6).

## 1. Discovery & 5 Bất Biến
- Đọc trực tiếp Entity/DTO/Service/Route và caller (`Runtime Fact`), kiểm `git log -n 10 --oneline -- <module>` và `cogain-fast why <file:line>` khi gặp workaround/hồi quy. Không kế thừa nợ cũ (`Precedent`); `.agent/contracts/archetype-exemplars.json` là chuẩn **bất biến**.
- Đối chiếu hết mọi luồng song hành cùng sở hữu quy tắc (tạo/sửa/tab con/import/preview/duyệt) và ước lượng tải theo `[skill:performance-profiling]` §0 cho API danh sách, gRPC hoặc batch/export.
- Khóa 5 bất biến theo `[skill:cogain-screen-archetypes]`: (1) trạng thái tính số liệu (`EWorkItemStatus.Closed` vs nội bộ), (2) snapshot liên dịch vụ (`AggregateShape`/`AggregateSnapshotService`), (3) mốc hiệu lực (`HrConfirmedDate`/`EffectiveDate`/`CreatedDate`), (4) ràng buộc Excel (`MaxExportRows`, `CompensationScope`), (5) quyền sửa trước/sau khóa và nhánh `loading`/`fetching`/`empty`/`error`/`locked`.
- **Phản biện (`.agent/rules/solution-complexity.md`)**: Đánh giá **Eliminate -> Reuse -> Replace** và phép thử cắt bỏ; khóa *hành vi & bất biến* trong brief. UI bố cục mới ngoài 9 archetype hoặc tái thiết kế lớn -> gọi `ui-designer` xuất `.planning/design/<feature>-ui-spec.md` trước bước `tester`/`frontend-specialist` (và mở `frontend-development/references/ui-ux/README.md`); màn theo mẫu sẵn bỏ qua `ui-designer`, bám bất biến archetype + `cogain-fast ui-audit --strict --confirmed-only`.
- Rủi ro cao (`T2`: Saga/compensation, máy trạng thái, tiền/lương/thuế/tồn kho/`BuildingBlocks`/`frontend/shared`): `architect` ghi `## Testability Seams & Invariant Contract`, `tester` lập `.planning/test-plans/<id>.json` (Charter v2, kiểm bằng `cogain-fast qa check-charter`), tách pure policy, kiểm `cogain-fast spec status|check`, regression test không DB và `cogain-fast panel` khi cần. Nghiên cứu rộng dùng `cogain-fast inventory` + `[skill:research]`.

## 2. Phạm Vi & `task-contract`
- 1 miền gọn gom **1 slice** inline (không tạo file plan thừa). Đa miền/song song tách `allowed_paths` rời nhau; khóa `M0` (public contract) trước; tệp dùng chung (`enums`, `ServiceExtensions`, i18n, router/index) chỉ có 1 owner tại một thời điểm.
- Brief giao việc tự chứa: mục tiêu thực cần đạt, `allowed_paths` (+ loại trừ), `source_paths` kèm `file:line`, `execution` (`changes`, `preserve`, `mapping`), `acceptance` đo được (**ghi trực tiếp bất biến cần bảo toàn và phản ví dụ/phép kiểm bác bỏ của tác vụ**, không gửi khẩu hiệu chung) và `permitted_checks`.
- Persisted TASK dưới `.agent/planning/YYYY-MM-DD-<slug>/`: `TASK-<NN>-<slug>.md` (1 fence `json task-contract`), `00-OVERVIEW.md` (1 fence `json task-lifecycle` theo `.agent/contracts/task-manifest.schema.json`), dispatch truyền 2 dòng `contract_ref` + `contract_version`.

## 3. Nghiệm Thu, Rework & Phase Snapshot
- Tách 3 mức bằng chứng: `Source` (đọc đủ thân hàm/caller), `LSP / AST` (tĩnh), `Runtime / Visual` (build/typecheck/i18n/regression test hẹp thực chạy; suite rộng/Playwright khi user yêu cầu).
- Phân loại finding: `ImplementationBug` -> delta hẹp tối đa **2 vòng** trên cùng contract/handle (quá 2 vòng mở worker sạch kèm Phase Snapshot); `ContractGap` -> Main sửa contract + tăng `contract_version` + `superseded_by` (chỉ miễn tăng version với `BuildFix` thuần); `RequirementChange` -> cập nhật TASK/version.
- **Phase Snapshot (5 trường nghĩa vụ chưa hoàn thành)** khi chuyển sang Code, trước `/compact` hoặc đổi handle: `Mục tiêu & quyết định đã khóa` | `Contract hiệu lực & phiên bản` | `Bất biến chưa chứng minh & phản ví dụ mở` | `File đã đổi & check còn thiếu` | `Giới hạn phạm vi & việc còn mở`.

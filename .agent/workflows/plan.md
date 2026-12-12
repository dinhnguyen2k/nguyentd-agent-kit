---
description: "Tạo implementation plan có verification rõ ràng trước khi viết code."
---

# Planning & Orchestration Workflow

Tài liệu này khóa giao thức lập kế hoạch, chia slice, giao việc (`dispatch`), nghiệm thu (`acceptance`) và quản lý trạng thái hợp đồng (`TASK` / `Overview`) cho `Main`.

## 1. Quyền thực thi và Phân tầng Tự quyết

1. **Read-only / Proposal**: Chỉ khảo sát và trả phương án + evidence trong chat; cấm sửa code khi user chưa yêu cầu triển khai rõ ràng (`AI_RULES.md` §2).
2. **Phân biệt Yêu cầu với Đề xuất**: User nêu điểm muốn cân nhắc hoặc hướng chưa chốt không phải lệnh tự mở rộng phạm vi; giữ phương án đơn giản hơn nếu đủ đạt yêu cầu và báo rõ lý do.
3. **Phân tầng Vùng Xanh - Vàng - Đỏ (`AI_RULES.md` §3)**:
   - **Vùng Xanh**: Chi tiết kỹ thuật cục bộ, mẫu chuẩn từ `.agent/contracts/archetype-exemplars.json`, tối ưu hiệu năng/bộ nhớ theo `OPINION.md`, hoặc doc/comment cũ lệch runtime code mà code thực tế đã rõ -> tự tra cứu và chốt ngay.
   - **Vùng Vàng (Cửa 2 chiều khả nghịch)**: Giá trị hiển thị mặc định, thứ tự cột phụ, chi tiết UI phục vụ tiện ích người dùng không đổi công thức nghiệp vụ hay schema -> tự chọn phương án tương thích ngược tối ưu, ghi tối đa 5 mục vào bảng `Quyết định kỹ thuật đã tự chốt` khi bàn giao.
   - **Vùng Đỏ (Cửa 1 chiều)**: Công thức tiền/lương/quyền/tồn kho/mốc hiệu lực chưa có tiền lệ, phá vỡ public contract, schema DB/migration phá hủy; thêm cột/quan hệ DB chỉ hỏi xác nhận 1 câu khi yêu cầu thật sự mơ hồ giữa >= 2 mô hình dữ liệu/cardinality khác hẳn nhau (khi ngữ cảnh/tiền lệ đã rõ bảng sở hữu và chỉ thêm cột nullable tương thích ngược thì tự chốt) -> cấm đoán; đóng gói câu hỏi có chứng cứ vào `Hộp thư Quyết định`, **chỉ treo riêng nhánh vướng Vùng Đỏ hoặc lỗi công cụ/worktree/guard cục bộ**, tiếp tục chạy xuyên suốt các nhánh độc lập khác thay vì dừng cả phiên. Cấm hỏi điều đã nêu rõ trong yêu cầu, Vùng Vàng, hoặc nhồi câu hỏi phụ vào lượt hỏi Vùng Đỏ.
4. **Cổng Validation & Mô hình Lai Phân Tầng Rủi ro**: Build/typecheck/i18n phạm vi hẹp và unit test lọc đích danh không chạm DB (`dotnet test --filter` trên `*UnitTests*`/`*Architecture.Tests*`, `vitest run <1 tệp>`) ĐƯỢC PHÉP chạy ngay trong vòng lặp viết mã (`AI_RULES.md` §2). Với luồng rủi ro cao (Saga/compensation, máy trạng thái nhiều bước, tiền/lương), ưu tiên kiểm `cogain-fast spec covered|check` + tách pure policy + test lọc hẹp (+ phản biện chéo `cogain-fast panel` mặc định `--no-tools` khi cần); với CRUD tiêu chuẩn, shared hook đơn giản và sửa nhỏ giữ luồng gọn không viết đặc tả TLA+. Full test suite (`IntegrationTests`, unfiltered `dotnet test`/`vitest`, `playwright`) vẫn bị khóa mặc định (`permitted_checks: []`) trừ khi user yêu cầu đích danh qua đúng vai trò; riêng `update-db` bị cấm tuyệt đối (`AI_RULES.md` §2).

## 2. Discovery Theo Rủi ro & 5 Bất biến Nghiệp vụ

1. **Đọc đủ ngữ cảnh sống (Runtime Fact vs Pattern Authority)**:
   - Đọc mã nguồn trực tiếp tại điểm chạm, caller/consumer liên quan để nắm đúng hợp đồng đang chạy; **không sao chép pattern kiến trúc từ các tệp lân cận chưa kiểm định** (`AI_RULES.md` §3). Mọi cấu trúc thiết kế mới phải bám theo `.agent/contracts/archetype-exemplars.json` (có lưu ý trường `caution` nếu mẫu đang chờ dọn).
   - **Kiểm tra thực tế miền trước khi chốt thiết kế**: (a) đọc trực tiếp file Entity/DTO hiện có để xác định rõ cột nằm ở header hay bảng con (không suy đoán); (b) xem nhanh `git log -n 10 --oneline -- <service/module>` để nắm thay đổi/quy ước vừa merge gần nhất (và dùng `cogain-fast why <file:line>` khi gặp workaround lạ/lỗi hồi quy); (c) kiểm tra `BaseService` / `AggregateShape` / `@shared/*` xem đã có sẵn helper/component chưa trước khi thiết kế mới; (d) với thay đổi `governed`/rủi ro cao, đối chiếu `Blast Radius B1..B5` tại `.agent/skills/code-reviewer/references/checklist/correctness.md`.
   - Khi quy tắc nghiệp vụ có nhiều luồng song hành (tạo, cập nhật, tab con, import Excel, preview/submit, chuyển bước duyệt), bắt buộc đối chiếu hết tất cả các luồng cùng sở hữu quy tắc đó trước khi chốt recipe.
   - Khi bài toán cần kiểm kê rộng (`DEEP`), dùng `cogain-fast inventory` (`--mode hotspots|mechanisms|agent-system|frontend-ux-drift`) kết hợp `lsp` (`find_definition`, `find_references`) và `context7`.
2. **5 Bất biến Nghiệp vụ Bắt buộc (khi tạo/mở rộng màn hình, form, luồng duyệt hoặc báo cáo)**:
   Đối chiếu `[skill:cogain-screen-archetypes]` và `.agent/contracts/archetype-exemplars.json` để khóa trước:
   1. Trạng thái vòng đời hợp lệ được tính số liệu (`EWorkItemStatus.Closed` so với trạng thái nội bộ).
   2. Chính sách snapshot lịch sử khi tạo/duyệt (`AggregateShape` / `AggregateSnapshotService`).
   3. Mốc thời gian hiệu lực (`HrConfirmedDate` vs `EffectiveDate` vs `CreatedDate`).
   4. Ràng buộc Import/Export Excel (`template` cột bắt buộc, `MaxExportRows`, bù trừ `CompensationScope`).
   5. Tách bạch quyền sửa trước và sau khóa (`IsApproved` / `IsLocked`), xử lý đủ nhánh `loading`/`fetching`/`empty`/`error`/`locked`.
   - **Pre-Code UX Gate (chạm UI Frontend)**: màn CRUD/Dialog/Sheet theo mẫu sẵn bám trực tiếp `archetype-exemplars.json` + hậu kiểm `cogain-fast ui-audit`; chỉ khi thiết kế mới màn hình phức tạp hoặc tái thiết kế lớn mới cần hoàn tất `ux-design-brief.md` và đo ngân sách qua `cogain-fast ui`. Tổ chức tệp theo co-location gọn (`.agent/rules/solution-complexity.md`), không tách tệp vụn chỉ vì số dòng; tránh sao chép UX debt màn cũ (`loading={*.isFetching}`, vỏ tab rỗng, dialog nhồi `>12` trường, card-in-card `>=3` tầng). Xem `[skill:cogain-screen-archetypes]` §1-§2.
3. **Solution Critic & Hysteresis** (đối chiếu `.agent/rules/solution-complexity.md`):
   - Trước khi chọn giải pháp, phản biện ngắn gọn: (a) Đã tận dụng đúng năng lực sẵn có (`BaseService`, `AggregateShape`, `CustomTable`, `@shared/ui`) mà không ép tái dùng sai hợp đồng chưa? (b) Có sinh lặp tri thức nghiệp vụ, tách vụn hình thức hay dồn nhiều trục thay đổi độc lập, hoặc thiếu `min-w-0`/nullable guard/compensation/pure policy không? (c) Brief giao việc đã khóa *hành vi và bất biến* thay vì áp cơ chế tự viết chưa đối chiếu nền tảng chưa? (d) Dễ hiểu với dev mới không?
   - **Luật trễ (`Hysteresis`)**: Cấm đổi phương án hoặc dựng abstraction mới khi không có bằng chứng mới (`file:line`, chẩn đoán LSP, docs `context7`). Chỉ sửa recipe khi phát hiện sai/thiếu invariant hoặc phương án mới đơn giản hơn rõ rệt.

## 3. Chia Slice & Hợp đồng Thực thi (`task-contract`)

1. **Quy tắc Slicing**:
   - Tác vụ đơn giản cùng 1 miền: gom thành **1 slice** (không xé lẻ gây thừa vòng handoff).
   - Multi-domain / cross-service: tách theo ranh giới `allowed_paths` hoàn toàn không giao nhau giữa các specialist đang chạy; public contract / DTO dùng chung (`M0`) phải chốt và nghiệm thu xong trước khi giao slice phụ thuộc.
   - Ghi rõ dependency có loại (`hard_prerequisite`, `contract_only`, `shared_read_only`). File dùng chung (`enums`, `ServiceExtensions`, i18n, router/index) chỉ có đúng 1 owner tại một thời điểm.
2. **Cấu trúc Contract Bắt buộc khi Giao việc**:
   Mọi giao việc cho specialist viết code (`backend-specialist`, `frontend-specialist`, `test-author`) phải tự chứa đủ:
   - `allowed_paths` & ranh giới file không chạm (`exclude` / test / migration).
   - `source_paths` đã đọc kèm `file:line` đối chứng khai báo gốc (signature, prop, nullability).
   - `execution`: `changes` (cần làm gì, từng bước cụ thể), `preserve` (bất biến phải giữ), `mapping` (mapping BE<->FE nếu có, hoặc `null`).
   - `acceptance`: tiêu chí định lượng kiểm được trên code.
   - `permitted_checks`: `[]` nếu user chưa cấp quyền chạy test suite (build/typecheck hẹp trước bàn giao vẫn được phép theo `AI_RULES.md` §2).
   - *Với persisted TASK*: đặt tại `.agent/planning/YYYY-MM-DD-<slug>/TASK-<NN>-<slug>.md` kèm đúng 1 fence `json task-contract` theo `$defs.contract` của `.agent/contracts/task-manifest.schema.json`, và `00-OVERVIEW.md` cùng thư mục giữ đúng 1 fence `json task-lifecycle` theo `$defs.lifecycle` (tránh lặp prose metadata ra ngoài fence).
   - *Ký hiệu máy đọc khi dispatch có TASK*: ghi đủ 2 dòng riêng `contract_ref: <đường dẫn TASK thực tế>` và `contract_version: <số nguyên>` trong `tasks[].task` (OMP tự trích và kiểm hợp đồng từ 2 dòng này; harness khác gửi kèm trích đoạn khớp chính xác `TASK` + `version`).

## 4. Cổng Trước & Sau Dispatch

1. **Pre-dispatch**:
   - Đọc `readTaskContract(repoRoot, contractPath)` khi dùng TASK canonical; lane governed `/orchestrate` dẫn xuất manifest v2 qua `deriveTaskManifest(contract)` hoặc `cogain-fast task-contract manifest --contract <TASK> --output <manifest>`.
   - Đối chiếu `computeSourceIdentity` xem mã nguồn nền có đổi không.
   - Phân biệt `structural gate` (`dispatch-contract.ts` kiểm schema/field/độ tồn tại dòng evidence) với `semantic gate` (Main chịu trách nhiệm đọc đủ source, logic nghiệp vụ và `mapping`).
2. **Nghiệm thu tại Main**:
   - Đối chiếu trực tiếp source sau sửa, caller bị ảnh hưởng, độ gọn kiến trúc (không dead code, không lặp quy tắc ở 2 nơi, không tách micro-file dùng 1 lần, không AI slop) và `acceptance`.
   - Với slice chạm `frontend/**/*.tsx`: kiểm `cogain-fast ui-audit --strict --confirmed-only <changed .tsx>` đạt `0` lỗi `[confirmed:broken]` và xử lý sạch các cảnh báo thực chất ở dòng mới sửa.
   - Đọc đủ thân hàm trước khi kết luận; thấy output cắt phải đọc nốt phần thiếu.
   - LSP từ revision cuối của worker là nguồn chẩn đoán tĩnh; nếu `circuit-open` hoặc chạm `.proto`/contract dùng chung nhiều worker thì đọc mắt không thay thế cổng biên dịch (`cogain-fast gitlab-mr` khi user cho phép).
   - **3 Mức Bằng chứng Bắt buộc Tách bạch**:
     - `Source`: đối chiếu mã nguồn tĩnh đã đọc đủ.
     - `LSP / AST`: chẩn đoán cú pháp/type/token tĩnh trên tệp sửa (không suy ra runtime đúng).
     - `Runtime / Visual`: chạy thực tế build/typecheck hẹp (được phép khi xong code) và test suite/trình duyệt (chỉ thực hiện khi user yêu cầu đích danh; không thì ghi `Validation: not run - not requested` hoặc trạng thái build hẹp đã chạy).

## 5. Phân loại Rework, Giới hạn Vòng & Supersession

1. **Phân loại Finding trước khi trả worker**:
   - `ImplementationBug`: code lệch contract hợp lệ -> gửi delta hẹp cho đúng worker cũ.
   - `ContractGap`: recipe thiếu/sai, API khác thực tế hoặc thiếu invariant -> **Main sửa contract/version trước rồi mới giao tiếp**, không đẩy lỗi thiết kế sang worker.
   - `RequirementChange`: user đổi yêu cầu -> cập nhật TASK/version và supersede.
2. **Giới hạn Vòng Rework (Thống nhất 1 chuẩn duy nhất)**:
   - Giao sửa tiếp theo cùng finding lặp lại tối đa **2 vòng** trên cùng contract; chạm 2 vòng không hội tụ phải dừng vá triệu chứng để Main đọc lại nguyên nhân gốc và chỉnh recipe (hoặc đưa Vùng Đỏ vào `Hộp thư Quyết định`).
   - Tổng số lượt continuation trên cùng một agent handle (`write agent://<handle>`) tối đa **2 vòng** (hoặc dưới ~90 turn tích lũy theo `workflow-context.ts`). Chạm ngưỡng 2 vòng -> nghỉ hưu handle cũ, ghi gọn 5 trường `Phase Snapshot` và chuyển sang worker sạch mới.
3. **Miễn & Bắt buộc Tăng `contract_version`**:
   - **`BuildFix` thuần túy**: chỉ sửa lỗi compile/syntax trong đúng `allowed_paths` và `acceptance` gốc, không thay đổi `execution.changes` -> được gửi delta inline gọn mà không tăng `contract_version`.
   - Mọi thay đổi nội dung thực thi (`execution.changes`, `allowed_paths`, `acceptance`, `mapping`): bắt buộc tăng `contract_version`, cập nhật `task-lifecycle`, đánh dấu `superseded_by` cho packet cũ và không resume bản `closed`/`blocked`/`archived`/`superseded`.

## 6. Artifact Ownership & Bản chụp Chuyển chặng (`Phase Snapshot`)

- Task nhỏ 1 slice: giữ contract gọn trong dispatch, không tạo file plan thừa trong `.agent/planning/` hay `walkthrough.md`.
- Task multi-slice / cross-domain: chỉ giữ 1 cặp `00-OVERVIEW.md` + `TASK-<NN>-<slug>.md` dưới `.agent/planning/YYYY-MM-DD-<slug>/`.
- **Phase Snapshot (5 trường cố định)** — ghi khi chuyển chặng sang Code, trước `/compact`, hoặc khi đổi handle worker:
  1. `Quyết định đã khóa`: phương án, contract và tọa độ `path:line` đã chốt.
  2. `Phương án đã loại & lý do`: các hướng đã bác bỏ để không lặp lại.
  3. `Bất biến nghiệp vụ`: trạng thái, mốc hiệu lực, bảo toàn bắt buộc.
  4. `File đã đổi & trạng thái kiểm tra`: danh sách tệp kèm trạng thái LSP/Validation thực tế.
  5. `Việc còn mở`: bước tiếp theo hoặc nhánh Vùng Đỏ đang treo.

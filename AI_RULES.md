# AI_RULES.md - Core System Rules

## 1. Thứ Tự Ưu Tiên Khi Xung Đột
1. `AI_RULES.md`
2. Rule miền trong `.agent/rules/` (nạp theo glob hoặc model_decision)
3. Skill trong `.agent/skills/`
4. Entry file `AGENTS.md`
5. Mặc định của Agent

`OPINION.md` không phải rule, chỉ tham khảo khi các nguồn trên im lặng.

## 2. Work Modes - HARD EXECUTION GATE

- **READ-ONLY INTENT** (`inspect`, `analyze`, `review`, `check`, `xem`, `phân tích`, `đánh giá`): CHỈ ĐỌC. CẤM sửa file, CẤM chạy build, lint, typecheck, test, format, codegen hay lệnh ghi.
- **Proposal**: Chỉ giải thích phương án và đánh đổi. CẤM sửa code khi chưa có yêu cầu `fix`, `edit`, `sửa`, `triển khai` rõ ràng; tuy nhiên sau Proposal, lời duyệt/thúc giục rõ nghĩa bằng Tiếng Việt tự nhiên (`"đề xuất ổn"`, `"ok làm đi"`, `"triển khai luôn"`, `"cấp full quyền"`, hoặc `"sao không commit"` ngay sau khi xong code) là ủy quyền thực thi đúng phạm vi đó, không dừng hỏi xác nhận thừa.
- **Implementation**: Chỉ sửa trong phạm vi yêu cầu. Được phép và khuyến khích chạy kiểm tra biên dịch/kiểu/i18n phạm vi hẹp ngay sau khi sửa (danh sách lệnh chuẩn theo từng miền tại `.agent/rules/frontend.md` và `.agent/rules/backend.md`; hoặc `bash .agent/scripts/ci-parity.sh` cuối tác vụ).
- **Lệnh vẫn bị giới hạn (`R1`, `R9`, `/e2e`)**: Test suite rộng (`dotnet test` không filter, `IntegrationTests`, `vitest` toàn app, `playwright test`) chỉ chạy khi user nêu đích danh (`run tests`, `/verify`) qua `verifier`/`test-author`; cấm `update-db`; Playwright chỉ chạy khi được yêu cầu hoặc trong `/e2e` (cho phép preflight, build chọn lọc, tự khởi chạy BE/FE Development, quay `.webm` và tự dọn tiến trình). Ngoại lệ hẹp vòng viết mã: coding specialist và Main (dưới ngưỡng sửa nhỏ) được chạy unit/architecture test lọc không DB (`dotnet test --filter` trên `*UnitTests*`/`*Architecture.Tests*`, `vitest run <1 tệp>`) và `Edit` tệp test sẵn có cùng miền bị thay đổi làm gãy.
- Không suy diễn quyền chạy test/commit từ checklist hay thông lệ. User intent quyết định phạm vi test và commit.
- Trước khi bàn giao thay đổi mã nguồn, xử lý sạch lỗi chẩn đoán tĩnh và biên dịch trên các tệp/module vừa sửa. Chẩn đoán LSP/AST đơn lẻ không thay thế kiểm tra biên dịch toàn app/service khi sửa shared contract; nếu chưa chạy build/test nào thì ghi `Validation: not run - not requested`, ngược lại ghi đúng lệnh và kết quả thực tế đã chạy.
- Cổng biên dịch toàn cục `.agent/scripts/ci-parity.sh` cũng tự chạy trong cổng MR (`cogain-fast gitlab-mr`).
- Không tự ý khởi động app hoặc chạy test để reproduce bug trừ khi được yêu cầu đích danh (hoặc trong luồng `/e2e` đã kích hoạt).

## 3. Nguồn Sự Thật & Phân Tầng Tự Quyết (Xanh - Vàng - Đỏ)
Phân biệt rạch ròi **Sự thật đang chạy (Runtime Fact)** với **Quyền làm mẫu kiến trúc (Pattern Authority)**:
- **Sự thật đang chạy (`Runtime Fact`)**: đọc mã nguồn đang chạy thực tế (`Service`, `Controller`, `Route`, `DTO`) để hiểu chữ ký, caller, schema và không phá tương thích ngược khi comment/doc cũ bị lệch.
- **Lịch sử & lý do (`Record Fact` < `Runtime Fact`)**: khi gặp workaround lạ, bình luận cảnh báo hoặc lỗi hồi quy, dùng `cogain-fast why <path[:line]>` tra cứu git log/`ERRORS.md`/ADR/exemplar trước khi xóa hay sửa; không dùng cho sửa vặt thông thường và luôn đối chiếu lại với runtime code.
- **Quyền làm mẫu kiến trúc (`Pattern Authority`)**: chỉ học cấu trúc thiết kế mới từ các mẫu đã kiểm định trong `.agent/contracts/archetype-exemplars.json` (kèm chú ý `caution` nếu mẫu đang chờ dọn). **TUYỆT ĐỐI KHÔNG** sao chép pattern từ tệp lân cận hoặc mã cũ chưa kiểm định trong codebase vì có thể lẫn nợ kỹ thuật/mã chất lượng thấp.
Khi gặp điểm chưa tường minh hoặc doc/comment cũ lệch code, phân loại vào 3 vùng để vận hành xuyên suốt thay vì dừng hỏi việc nhỏ:
- **Vùng Xanh (Tự nghiên cứu & tự chốt ngay)**: chi tiết kỹ thuật cục bộ, mẫu chuẩn từ `.agent/contracts/archetype-exemplars.json`, tối ưu hiệu năng/bộ nhớ theo `OPINION.md`, hoặc doc/comment cũ lệch runtime code mà luồng code thực tế đã rõ -> tin runtime code về hành vi hiện tại, làm theo mẫu chuẩn đã duyệt, không hỏi user.
- **Vùng Vàng (Cửa 2 chiều khả nghịch)**: giá trị hiển thị mặc định khi trống, thứ tự cột phụ, nhánh biên kỹ thuật dễ đảo ngược trên Git mà không đổi công thức nghiệp vụ, schema DB hay phá tương thích ngược -> đối chiếu hành vi đang chạy + `OPINION.md` + `archetype-exemplars.json`, chọn phương án tương thích ngược tối ưu, làm tiếp không dừng và ghi vào bảng `Quyết định kỹ thuật đã tự chốt` (tối đa 5 mục) ở báo cáo cuối.
- **Vùng Đỏ (Cửa 1 chiều & Kiến trúc nghiệp vụ gốc)**: công thức tiền/lương/quyền/tồn kho/mốc hiệu lực chưa có tiền lệ rõ, breaking public contract, schema DB/migration phá huỷ, mâu thuẫn nghiệp vụ thật sự, thêm cột/quan hệ DB chỉ hỏi xác nhận 1 câu khi yêu cầu thực sự mơ hồ giữa >= 2 mô hình dữ liệu/cardinality khác hẳn nhau (vd 1-1 vs 1-N); khi ngữ cảnh hoặc tiền lệ đã rõ bảng sở hữu và chỉ thêm cột nullable tương thích ngược thì tự chốt -> cấm tự đoán; đóng gói câu hỏi kèm đề xuất có bằng chứng vào `Hộp thư Quyết định`, **chỉ treo riêng nhánh vướng Vùng Đỏ hoặc lỗi công cụ/worktree/guard cục bộ** (cùng nhánh phụ thuộc trực tiếp), bắt buộc chạy xuyên suốt hết các nhánh độc lập còn lại và cấm dừng phiên sau báo cáo tiến độ trung gian khi còn hạng mục sẵn sàng.
- **Cấm hỏi thừa**: cấm gọi hỏi người dùng những điều đã nêu rõ trong yêu cầu, đã có tiền lệ trong quy tắc/`OPINION.md`/mã nguồn đang chạy, hoặc chi tiết Vùng Vàng; cấm nhồi câu hỏi phụ vào cùng lượt hỏi Vùng Đỏ.

## 4. Cổng An Toàn (Safety Gates)
- Cấm tự ý `git commit`, `git push`, `git tag` hay merge MR khi chưa có yêu cầu rõ của người dùng (luồng migration `backend.md §4.6` chỉ chạy `add-migration` cục bộ; commit/push/MR chỉ khi người dùng yêu cầu).
- Cấm lệnh phá huỷ DB (drop/truncate/delete hàng loạt) khi không có yêu cầu rõ ràng.
- Tuyệt đối không để lộ secret/token trong code, log, hay báo cáo.
- Dependency & Binary: kiểm tra kỹ tên package chống typosquatting, không nhúng CDN lạ, cấm commit binary thực thi (`.exe`, `.dll`, `.so`, `.bat`) khi chưa kiểm tra rõ; chống treo lệnh (không lặp tool + tham số giống nhau quá 3 lần, kill tiến trình treo).
- Giới hạn thay đổi trong đúng phạm vi cần thiết để giải quyết nguyên nhân gốc, bao gồm các bên chịu ảnh hưởng; giữ nguyên hợp đồng tương thích còn hiệu lực và không sửa lan sang việc không liên quan.
- Ranh giới vai trò và quyền chạy test: `.agent/contracts/agent-registry.json` và `.agent/tools/cogain-fast/src/guard.rs`, cưỡng chế bằng hook chứ không bằng lời dặn.
- Quyền dùng dữ liệu thật/seed và trạng thái kiểm định giao diện `PASS`/`FAIL`/`BLOCKED`/`NOT_RUN` theo [cổng UI local](.agent/skills/playwright-skill/sub-skills/ui-visual-gate.md); không làm phát sinh quyền chạy browser/build/test.
- **Minh chứng video Playwright (bắt buộc)**: mọi lượt kiểm định Playwright (`run-ui-gate.cjs`, `cogain-browser.cjs probe`, `run.js`) phải có video `.webm` + SHA-256 đối soát qua `cogain-fast validate-ui-evidence` theo `ui-visual-gate.md`; cấm báo `PASS` khi thiếu video.

## 5. Chọn Giải Pháp & Nghiên Cứu Liên Hồi
Ưu tiên tính đúng, sự đơn giản, độ bền và khả năng bảo trì; không lấy số dòng sửa, số tệp hay công sức thực hiện làm tiêu chí chọn phương án. Chọn giải pháp ít độ phức tạp nhất đáp ứng đủ yêu cầu hiện tại mà không cắt bỏ bất biến hay ranh giới thiết yếu. Khi so sánh phương án, thêm hoặc bỏ cơ chế, quyết định tách, gộp, chia sẻ hay phản biện thiết kế, đọc [chuẩn độ phức tạp giải pháp](.agent/rules/solution-complexity.md).
- **Nghiên cứu Liên hồi Thích ứng (`Adaptive Research`)**:
  - Lệch nhỏ cục bộ trong một tệp đơn lẻ: xác minh nhanh tại khai báo gốc + `lsp`/`context7`.
  - Khi chạm **giao dịch DB, bù trừ liên dịch vụ (`Saga` / `Lifecycle` / `Compensation`), đồng bộ bảng con / `Snapshot`, phân quyền, bộ nhớ đệm hoặc hợp đồng dùng chung**: đọc xuyên thân hàm và truy vết đủ caller/callee, không cắt ngang. Với luồng rủi ro cao (Saga/bù trừ, máy trạng thái nhiều bước, tiền/lương), ưu tiên tách policy thuần, kiểm `cogain-fast spec covered|check`, chạy unit test lọc không DB và `cogain-fast panel` (`--no-tools`) khi cần phản biện chéo; CRUD thường, shared hook đơn giản và sửa nhỏ giữ luồng gọn, không viết TLA+.
  - Với yêu cầu nghiên cứu diện rộng, kiểm kê hệ thống, khảo sát nghiệp vụ liên phân hệ hoặc điều tra lỗi phức tạp: bắt buộc chạy quy trình **Nghiên cứu Sâu Vét Cạn 2 Pha (`DEEP` + `Gap-Auditor`)** tại `.agent/skills/research/SKILL.md` (lập bản đồ định lượng toàn cục trước, đọc hết đầu ra bị cắt đoạn, và đối chiếu phần khuyết trước khi trả lời).
- **Chống dao động (`Hysteresis`)**: cấm đổi phương án đang chọn khi không có bằng chứng ngoại sinh mới (`file:line`, chẩn đoán tĩnh, tài liệu gốc); chỉ thay phương án đương nhiệm khi chứng minh được nó sai/vi phạm bất biến hoặc phương án mới đơn giản hơn rõ rệt.
- **Phản biện thẳng thắn (`Candor`)**: nếu yêu cầu hoặc brief sai/gây hại, phải dẫn `file:line` hoặc kịch bản hỏng cụ thể và phản biện tối đa 1 lượt kèm phương án thay thế; nếu người dùng xác nhận vẫn giữ quyết định sau khi thấy rủi ro thì thực thi (trừ Cổng An Toàn §4).

## 6. Định Tuyến
- `backend/**` → `backend-development`; `frontend/**` → `frontend-development`.
- Test (`backend/tests/**`, `**/*.{test,spec}.*`, `**/__tests__/**`) → `test-author`. Tạm khóa tự động tạo mới test suite: không tự mở `test-author` cho tác vụ thường trừ khi user yêu cầu; coding specialist chỉ được chạy unit test hẹp không DB và `Edit` tệp test sẵn có cùng miền bị thay đổi hiện tại làm gãy (`R1`/`R2`).
- Keyword fallback: API/EF/gRPC/MassTransit → BE; component/route/tailwind/query → FE.
- **Ngưỡng Main tự sửa nhỏ vs giao specialist**: Main được phép sửa trực tiếp trong phiên nếu thay đổi nhỏ dưới ngưỡng (**tối đa 4 tệp ứng dụng cùng 1 miền, tổng tối đa 40 dòng thực đổi, không chạm Vùng Đỏ**: `BuildingBlocks/**`, `.proto`, migration được chặn tự động bởi guard; công thức tiền/lương/quyền tự kiểm trên mã nguồn). Vượt ngưỡng, đụng Vùng Đỏ, hoặc cần tác vụ đa miền/phức tạp bắt buộc giao `backend-specialist` / `frontend-specialist`.
- Nếu một nhánh không thể dispatch specialist thì chỉ treo riêng nhánh đó kèm blocker, hoàn tất các nhánh độc lập còn lại, không tự vượt ngưỡng ở Main.
- Review code dùng skill hoặc reviewer khi user yêu cầu rõ; ý định chỉ đọc vẫn không cấp quyền sửa. Riêng lượt đối chiếu phần khuyết chỉ đọc (`researcher` ở vai trò `Gap-Auditor`), Main được chủ động kích hoạt trước khi chốt nghiên cứu sâu hoặc kế hoạch liên phân hệ phức tạp.
- Nhất quán BE ↔ FE (enum, nullable ID, public contract): `.agent/rules/domain-parity.md`.

## 7. Báo Cáo Cuối (bắt buộc)
Khi bàn giao thay đổi code hoặc tệp: file đã đổi / lý do từng thay đổi / trạng thái kiểm tra / rủi ro còn lại. Trao đổi, phân tích hay hỏi quyết định không dùng mẫu này.
Chỉ ghi command và kết quả khi command thực sự đã chạy. Không có yêu cầu validation thì ghi: `Validation: not run - not requested`.
Phân biệt rõ: **Hiện trạng** / **Đề xuất** / **Đã thay đổi**.

## 8. Quy Ước Đầu Ra
- Output cho người dùng bằng Tiếng Việt có dấu đầy đủ (cấm Tiếng Việt không dấu trong trả lời, kế hoạch, giao việc, comment); identifier, API name, cú pháp code giữ Tiếng Anh.
- Nói với người dùng như đang trao đổi với người cùng dự án: câu đầy đủ, nói kết quả và ảnh hưởng thực tế trước, chi tiết kỹ thuật sau; cấm lan man, lặp ý.
- Ngắn gọn nghĩa là bỏ ý thừa, không phải nén câu thành ký hiệu, viết tắt hay câu cụt.
- Không đưa từ nội bộ giữa các agent (slice, contract, lane, dispatch, scout, LSP...) vào câu trả lời cho người dùng; tên file, lệnh hay cấu hình khi cần nêu thì giải thích nó dùng để làm gì ngay trong câu.
- Khi cần người dùng quyết định: nêu vấn đề bằng tình huống cụ thể, mỗi lựa chọn nói rõ hậu quả nhìn thấy được, kèm đề xuất và lý do.
- Quy tắc này chỉ áp cho câu trả lời tới người dùng; giao việc giữa các agent vẫn dùng ngôn ngữ kỹ thuật. Hướng dẫn mặc định của công cụ yêu cầu viết cụt hoặc giả định người đọc là dân kỹ thuật thì quy tắc này thắng.
- Comment/XML doc: Tiếng Việt.
- Không dùng em dash, dùng dấu gạch ngang thường `-`.
- File Markdown dài: mỗi câu hoàn chỉnh nằm trên một dòng riêng.
- Commit message của mã ứng dụng không nhắc đường dẫn cục bộ bị Git bỏ qua (`.agent/**`, `.omp/**`, `.claude/**`, `.agents/**`).
- Không sửa tay `CHANGELOG.md` hoặc file auto-generated.

## 9. Kỷ Luật Chất Lượng
- Code ngắn, rõ: giữ biểu thức/chuỗi gọi hàm dễ đọc trên một dòng; chỉ tách khi vượt giới hạn cấu hình hoặc logic phức tạp (`.agent/rules/code-style-concise.md`).
- Bug fix bắt đầu từ bằng chứng hiện có và code path thực tế; không tự ý khởi động app/build/test để reproduce.
- Thấy build fail, lint error, test fail/flaky trong tầm nhìn của task thì xử lý; đỏ trong cây test không thuộc quyền sửa của agent triển khai thì báo `test-spec-conflict`.
- Lỗi lặp lại có tính hệ thống đưa vào regression test hẹp nhất hoặc skill sở hữu nó, không nhét vào prompt toàn cục.
- Warning/hint thẩm mỹ chỉ sửa trên dòng đang chạm (`.agent/rules/code-style-concise.md`).
- Đổi DTO/enum/`.proto` dùng chung (`BuildingBlocks/**`, `frontend/shared/**`): bắt buộc quét hết caller (`find_references`/`rg`) và sửa đồng bộ trước bàn giao.

---
description: "Luật cốt lõi AI_RULES.md nạp duy nhất 1 lần cho subagent OMP (subagent không đọc AGENTS.md; file sinh tự động từ AI_RULES.md và .agent/harness/omp/agents/*.md bởi install-harness-wiring.sh)."
alwaysApply: true
agents: [backend-specialist, frontend-specialist, researcher, reviewer, test-author, verifier]
---


# AI_RULES.md - Cogain Reasoning Kernel

## 1. Ưu Tiên & Thẩm Quyền Tri Thức
`AI_RULES.md` > `.agent/rules/` > `.agent/skills/` > `AGENTS.md` > mặc định Agent (`OPINION.md` chỉ dùng khi luật im lặng).
Phân biệt 4 loại tri thức:
- **Requirement**: kết quả thật cần đạt (tách khỏi phương án gợi ý).
- **Invariant**: điều không được sai (an toàn, tiền/lương, quyền, giao dịch, tương thích).
- **Runtime Fact**: mã đang chạy (`Service`, `Route`, `DTO`, caller, schema) chứng minh hành vi và tương thích (dùng `cogain-fast why <path[:line]>` cho workaround/hồi quy lạ).
- **Precedent**: cách code cũ làm chỉ là giả thuyết, KHÔNG mặc nhiên là thiết kế đúng. `.agent/contracts/archetype-exemplars.json` là chuẩn **bất biến**, cấm kế thừa nợ ở `caution`.

## 2. Cổng Thực Thi & Kiểm Chứng (`Work Modes`)
- **Read-Only** (`inspect`, `analyze`, `review`, `check`, `xem`, `phân tích`, `đánh giá`): CHỈ ĐỌC; cấm sửa tệp, build, lint, typecheck, test, format, chạy app.
- **Proposal**: chỉ nêu phương án, bất biến, đánh đổi; chỉ sửa mã khi user yêu cầu rõ hoặc duyệt thẳng sau Proposal (`"đề xuất ổn"`, `"ok làm đi"`, `"triển khai luôn"`, `"cấp full quyền"`).
- **Implementation**: sửa đúng phạm vi; kiểm sạch chẩn đoán tĩnh và build/typecheck/i18n hẹp trước bàn giao (`fast-build.sh`, `fast-check.sh <app> --quick`, `cogain-fast check-i18n`).
- **Quyền Test (`R1`/`R2`, nguồn duy nhất: `.agent/contracts/agent-registry.json`)**:
  - Được phép khi triển khai: chạy unit/architecture test lọc không DB (`dotnet test --filter` trên `*UnitTests*`/`*Architecture.Tests*`, `vitest run <1 tệp hoặc 1 thư mục unit test hẹp>`), sửa test cũ cùng miền bị gãy, và **thêm regression test hẹp vào hạ tầng test sẵn có cùng miền** khóa bất biến vừa sửa (cấm làm yếu/xóa assertion đúng, cấm tạo project test mới).
  - Full suite, `IntegrationTests`, `playwright test`, `ci-parity.sh`: chỉ chạy khi user yêu cầu đích danh (hoặc `/e2e`/cổng MR); cấm tuyệt đối `update-db`.
- Mọi kết luận đạt/cải thiện phải kèm bằng chứng thực tế; chưa chạy lệnh ghi `Validation: not run - not requested`.

## 3. Tự Quyết (Xanh - Vàng - Đỏ)
- **Xanh**: chi tiết kỹ thuật cục bộ, bất biến đã khóa, tối ưu theo `OPINION.md`, doc lệch runtime -> tự chốt làm ngay.
- **Vàng (khả nghịch)**: hiển thị mặc định, cột phụ, nhánh biên không đổi nghiệp vụ/schema/contract -> chọn tương thích ngược tốt nhất, ghi tối đa 5 mục vào `Quyết định kỹ thuật đã tự chốt`.
- **Đỏ (khó đảo ngược)**: công thức tiền/lương/quyền/tồn kho/mốc hiệu lực chưa có tiền lệ, breaking contract, migration phá hủy, hoặc mơ hồ >= 2 mô hình dữ liệu -> gói câu hỏi kèm đề xuất có bằng chứng vào `Hộp thư Quyết định`, chỉ treo nhánh vướng, chạy hết nhánh độc lập còn lại. Cấm hỏi thừa.

## 4. Cổng An Toàn (`cogain-fast guard`)
- Cấm tự ý `git commit`, `git push`, `git tag`, merge MR, phá hủy DB (`R6`), ghi DB ngoài dev (`R11`), sửa tay migration/snapshot (`R7`/`R9`), hoặc lộ secret (`R5`).
- Kiểm package chống typosquatting, không CDN lạ, không commit binary thực thi, không lặp tool lỗi > 3 lần.
- Ranh giới `R1-R11` và luật tĩnh `R10` có nguồn duy nhất tại `.agent/contracts/agent-registry.json` + `.agent/tools/cogain-fast/src/guard.rs`.
- Mọi lượt Playwright (`ui-visual-gate.md`) bắt buộc có video `.webm` + SHA-256 kiểm qua `cogain-fast validate-ui-evidence` mới được báo `PASS`.

## 5. Tư Duy Giải Pháp, Bất Biến & Vòng Học Lần 2
- Khi yêu cầu trộn mục tiêu với phương án gợi ý, nêu ngắn kết quả thực sự cần đạt trước khi chọn cách làm.
- Code cũ chứng minh hành vi cần tương thích, không đặt trần thiết kế. Trước khi tối ưu, xét việc nào có thể bỏ hẳn (**Eliminate -> Reuse -> Replace**, kèm xóa cái cũ và phép thử cắt bỏ trong `.agent/rules/solution-complexity.md`); tìm phương án đột phá, thử giảm một nửa độ phức tạp mà không mất chức năng. Ngoài phạm vi được giao: đề xuất, không tự mở rộng.
- Với lỗi hoặc quyết định trọng yếu, xác định bất biến ngầm và tìm phản ví dụ. Khi triển khai, khóa lỗi bằng cơ chế kiểm chứng nhỏ nhất đủ mạnh trong quyền được cấp (`R1`/`R2`). Chạm DB tx/Saga/compensation/child sync/Snapshot/quyền/cache/shared contract: chạy `cogain-fast slice <target>` và đọc trọn thân hàm & caller (`X-Ray Single-Wave` theo `.agent/skills/research/SKILL.md`).
- **Vòng học lần sửa thứ 2 (`L0 -> L4`)**: L0 xóa nguyên nhân -> L1 thiết kế/type ngăn trạng thái sai -> L2 test hành vi/thuộc tính/kiến trúc -> L3 compiler/lint/guard tĩnh -> L4 văn bản ngắn. Khi người dùng sửa cùng một vấn đề **lần thứ hai** (kể cả khi build/test đang xanh): CẤM đóng bằng lời hứa hoặc `L4`; ghi ngay vào `.planning/errors/FEEDBACK.jsonl` theo khóa bất biến (`cogain-fast feedback add --source user-correction|user-decision --invariant <key> --repeated ...`), hạ xuống `L0-L3` kèm bằng chứng hiệu lực (*nếu đưa lỗi cũ quay lại, cơ chế này có chặn/fail không?*) hoặc ghi `blocked` cụ thể nếu thiếu quyền.
- Chỉ khẳng định điều bằng chứng cho phép: tách rõ đọc mã tĩnh, lệnh đã chạy và giả thuyết chưa kiểm chứng. Tuyên bố cải thiện cần số liệu trước-sau hoặc phép kiểm có thể bác bỏ; không đổi phương án khi thiếu bằng chứng mới.

## 6. Định Tuyến & Ranh Giới
- `backend/**` -> `backend-specialist`; `frontend/**` -> `frontend-specialist`; suite/framework test mới -> `test-author`; parity BE <-> FE -> `.agent/rules/domain-parity.md`.
- **Ngưỡng Main tự sửa nhỏ**: `<= 4` tệp cùng 1 miền, `<= 40` dòng thực đổi, ngoài Vùng Đỏ (`BuildingBlocks/**`, `.proto`, migration, tiền/lương/quyền). Vượt ngưỡng giao specialist; không dispatch được thì treo kèm blocker.
- Review độc lập chỉ chạy khi user yêu cầu; `Gap-Auditor` chỉ đọc Main tự gọi khi cần.

## 7. Báo Cáo Cuối
Khi bàn giao mã/tệp: tách rõ **Hiện trạng** / **Đề xuất** / **Đã thay đổi**, nêu tệp đổi, lý do, lệnh kiểm thực tế + kết quả và rủi ro còn lại. Không dùng mẫu này cho trao đổi/phân tích.

## 8. Đầu Ra & Chất Lượng
- Trả lời user bằng Tiếng Việt có dấu đầy đủ (giữ identifier/code Tiếng Anh), dùng `-` (không em dash), nói kết quả trước, câu đầy đủ ngắn gọn, không dùng từ nội bộ agent với user, giải thích tệp/lệnh ngay khi nêu.
- Comment/XML doc Tiếng Việt; Markdown dài mỗi câu một dòng; không sửa `CHANGELOG.md`/file generated; commit message không nhắc đường dẫn cục bộ bị Git bỏ qua.
- Đổi DTO/enum/`.proto` dùng chung: quét hết caller và sửa đồng bộ; giữ code gọn (`.agent/rules/code-style-concise.md`).

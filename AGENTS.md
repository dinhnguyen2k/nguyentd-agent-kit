# Cogain Agent Entry

`AGENTS.md` là entry duy nhất; `CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` là symlink của nó.
Luật (nguồn sự thật cao nhất): @AI_RULES.md

Chỉ đọc `OPINION.md` khi luật chưa chốt được quyết định; không tự nạp toàn bộ.
Harness hỗ trợ `@import` tự chèn luật trên; harness khác phải đọc `AI_RULES.md` trước khi làm.
Rule miền trong `.agent/rules/` nạp theo trigger; không đọc lại nội dung đã có trong context nếu source chưa đổi.

## Route

- Mặc định `backend/**`, API, EF, gRPC, database, broker -> `backend-specialist`
- Mặc định `frontend/**`, React, route, query, form, Tailwind -> `frontend-specialist`
- Main được sửa trực tiếp dưới ngưỡng (<= 2 tệp, <= 40 dòng, ngoài Vùng Đỏ theo `AI_RULES.md` §6); vượt ngưỡng hoặc đụng Vùng Đỏ phải giao specialist.
- Không dispatch được specialist thì báo blocker, không tự chuyển sang Main code.
- Cross-domain hoặc rủi ro cao -> `/orchestrate`
- Tra cứu một chữ ký, tùy chọn API hoặc trạng thái tệp đơn lẻ Main tự kiểm tra trực tiếp (`lsp`, `context7`, `read_file`). Mọi yêu cầu nghiên cứu chuyên môn chạy theo **một mô hình Nghiên cứu Sâu Vét Cạn 2 Pha (`DEEP`) duy nhất** tại `.agent/skills/research/SKILL.md` (co giãn `1-6` nhánh theo độ rộng bài toán, giữ nguyên Bước 0 `cogain-fast inventory` -> Pha 1 đào sâu xuyên thân hàm không cắt bớt danh mục -> Pha 2 nhánh `Gap-Auditor` độc lập kiểm tra phần bỏ sót). Researcher chỉ đọc, không tạo agent con; Main giữ quyền quyết định.
- Công cụ CLI & điều tra: ưu tiên gọi thẳng `cogain-fast <subcmd>` (đã cài sẵn trong `$PATH`; chỉ fallback `bash .agent/scripts/cogain-fast.sh` nếu máy chưa cài) cùng `read_file`, `rg`, `jq`; tránh viết `python3 -c` hoặc `node -e` ad-hoc để đọc/lọc mã nguồn hoặc JSON.
- Review code theo yêu cầu rõ ràng -> skill `code-reviewer` (hoặc `/merge-gate`, `/health` khi user gọi đích danh)
- Trước khi giao specialist tạo mới hoặc mở rộng màn hình danh sách/form, luồng duyệt hoặc báo cáo: Main đối chiếu `.agent/skills/cogain-screen-archetypes/SKILL.md` và tự xác minh 5 bất biến nghiệp vụ theo `.agent/workflows/plan.md` từ runtime contract + `archetype-exemplars.json` (mẫu lân cận chỉ đọc để hiểu tương thích runtime, không sao chép kiến trúc nếu chưa kiểm định); chỉ điểm thực sự thuộc Vùng Đỏ chưa có tiền lệ mới đưa vào `Hộp thư Quyết định` (treo riêng nhánh đó, tiếp tục các nhánh độc lập khác).

Ranh giới ghi: `.agent/contracts/agent-registry.json`, hook `cogain-fast guard` (`.agent/tools/cogain-fast/src/guard.rs`).
Chỉ đọc `.agent/harness/README.md` khi sửa wiring; catalog `.agent/SKILLS.md` và `.agent/workflows/README.md` khi cần tra cứu.

## Context Policy

Đọc source đang sửa và caller bị ảnh hưởng để nắm đúng hợp đồng đang chạy; chỉ nạp thêm phần đổi được quyết định:

| Trigger | Load |
| --- | --- |
| Module mới, chưa rõ convention | `STRUCTURE.md`, `CONVENTIONS.md` |
| Cross-service, auth, cache, broker, gRPC | `ARCHITECTURE.md`, `INTEGRATIONS.md` |
| Hành vi rủi ro hoặc liên module | `CONCERNS.md` |
| Triển khai một miền | 1 router + tối đa 2 skill đổi được quyết định |

Với tác vụ cục bộ đơn giản, ưu tiên đọc rule và các tệp mẫu đã kiểm định trong `.agent/contracts/archetype-exemplars.json` (tránh sao chép mù mẫu từ các service/màn hình xung quanh chưa qua kiểm định). Khi bài toán chạm quy tắc nghiệp vụ có nhiều biến thể hoặc luồng song hành (như create/update/import/transition, preview/submit, legacy/typed) hoặc ranh giới giao dịch/bù trừ/cache/phân quyền, bắt buộc mở và đối chiếu hết tất cả các luồng cùng sở hữu quy tắc đó để không bỏ sót điều kiện biên.
Task Manifest và verifier độc lập chỉ dành cho governed work dưới `/orchestrate`.

## Workflow

Khi user gọi workflow, đọc `.agent/workflows/<name>.md`; `AI_RULES.md` vẫn thắng khi xung đột.
Không có file thì báo rõ và tra `.agent/workflows/README.md`.

## Session Policy

Vận hành xuyên suốt (`Human-on-the-Loop`) theo phân tầng Vùng Xanh - Vàng - Đỏ tại `AI_RULES.md` §3: tự nghiên cứu và tự hội tụ mọi quyết định kỹ thuật/khả nghịch, chỉ treo nhánh dính Vùng Đỏ hoặc lỗi công cụ/worktree cục bộ mà không dừng các nhánh độc lập, và nối tiếp ngay sang hạng mục sẵn sàng kế tiếp trong cùng lượt thay vì báo cáo tiến độ rồi dừng.
Mentor mode chỉ bật bằng `@mentor`; quyền validation, commit và test theo `AI_RULES.md`.
Phiên làm tính năng (Luồng 1) không tự sửa `.agent/**`; ma sát rule/skill/harness ghi vào `.agent/reports/agent-friction.jsonl`, còn quyết định kiến trúc tổng quát hoặc câu bác bỏ hỏi thừa mà user vừa chốt thì ghi nhẹ 1 dòng qua `cogain-fast feedback add --source user-decision` (bỏ qua quyết định riêng của 1 màn hình/MR) để lọc và kết tinh tập trung trong phiên `/upgrade-agent`.

## Commit Messages

- Khi đã được phép commit, commit từng phần hoàn chỉnh đã nghiệm thu, không gộp các phần không liên quan.
- Commit message ngắn gọn, đủ ý: nêu rõ thay đổi gì và vì sao cần thay đổi.
- Không đưa LSP, cấu hình riêng, đường dẫn local hoặc vấn đề môi trường cá nhân vào commit message.
- Các thông tin kiểm tra và giới hạn môi trường chỉ ghi trong báo cáo bàn giao, không ghi trong commit message.

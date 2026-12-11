# Cogain Agent Entry

`AGENTS.md` là entry duy nhất; `CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` là symlink của nó.
Luật (nguồn sự thật cao nhất): @AI_RULES.md

Chỉ đọc `OPINION.md` khi luật chưa chốt được quyết định; không tự nạp toàn bộ.
Harness hỗ trợ `@import` tự chèn luật trên; harness khác phải đọc `AI_RULES.md` trước khi làm.
Rule miền trong `.agent/rules/` nạp theo trigger; không đọc lại nội dung đã có trong context nếu source chưa đổi.

## Route

- Mặc định `backend/**` -> `backend-specialist`; `frontend/**` -> `frontend-specialist`; cross-domain hoặc rủi ro cao -> `/orchestrate`.
- Main chỉ tự sửa nhỏ theo đúng ngưỡng `AI_RULES.md` §6; không dispatch được specialist thì treo nhánh đó kèm blocker, không tự vượt ngưỡng.
- Tra cứu đơn lẻ Main tự đọc (`lsp`, `context7`, `read_file`). Nghiên cứu chuyên môn chạy theo mô hình `DEEP` tại `.agent/skills/research/SKILL.md` (1-6 nhánh + `Gap-Auditor` độc lập); Researcher chỉ đọc, không tạo agent con.
- Ưu tiên gọi thẳng `cogain-fast <subcmd>` cùng `read_file`, `rg`, `jq`; tránh viết `python3 -c`/`node -e` ad-hoc để đọc/lọc mã nguồn hoặc JSON.
- Review code khi user yêu cầu rõ -> `code-reviewer` (hoặc `/merge-gate`, `/health`).
- Trước khi tạo mới/tái thiết kế màn hình, đối chiếu `.agent/contracts/archetype-exemplars.json` (màn CRUD/dialog theo mẫu sẵn đi thẳng; chỉ bố cục mới hoặc tái thiết kế lớn mới mở `ux-design-brief.md`).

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

Vận hành xuyên suốt (`Human-on-the-Loop`) theo phân tầng Xanh - Vàng - Đỏ tại `AI_RULES.md` §3; nối tiếp hạng mục sẵn sàng kế tiếp trong cùng lượt khi không phải chờ worker nền.
Mentor mode chỉ bật bằng `@mentor`; quyền validation, commit và test theo `AI_RULES.md` (§2, §4, §8).
Phiên làm tính năng không tự sửa `.agent/**`; ma sát ghi vào `.agent/reports/agent-friction.jsonl`, còn quyết định kiến trúc tổng quát ghi qua `cogain-fast feedback add --source user-decision` để kết tinh trong `/upgrade-agent`.

## Commit Messages

Khi được phép commit (`AI_RULES.md` §4, §8): commit từng phần hoàn chỉnh, ngắn gọn rõ thay đổi gì và vì sao; không đưa đường dẫn cục bộ hay chi tiết môi trường cá nhân vào commit message.

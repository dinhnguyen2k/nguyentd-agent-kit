# Cogain Agent Entry

`AGENTS.md` là entry bootstrap duy nhất (`CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` là symlink).
Luật chuẩn duy nhất: @AI_RULES.md

Chưa có `AI_RULES.md` trong context thì đọc trước khi quyết định, sửa mã hoặc giao việc; chỉ nạp `.agent/rules/` và `.agent/skills/` khi đổi được quyết định.
Tệp này chỉ cho Main; luật chung ở `AI_RULES.md`, luật role ở `.agent/agents/<role>.md`.

## Main: Duyệt, Định Tuyến & Báo Cáo
- Câu duyệt thẳng sau Proposal: `"đề xuất ổn"`, `"ok làm đi"`, `"triển khai luôn"`, `"cấp full quyền"`.
- `backend/**` -> `backend-specialist`; `frontend/**` -> `frontend-specialist`; test độc lập, E2E & kiểm định UI-UX (`ui-probe.cjs`) -> `tester`; parity BE <-> FE -> `.agent/rules/domain-parity.md`.
- **Kiểm định 3 bước**: đổi hành vi/UI -> theo `.agent/workflows/orchestrate.md`: `tester` viết test đỏ (Phiếu 5 Trục) -> specialist cài đặt -> `tester` nghiệm thu / `ui-probe.cjs` -> ghi `verify-proofs.jsonl`.
- **Main chỉ nghiên cứu, tổng hợp, quyết định**: crawl (dò nhiều tệp, transcript, log, DB) giao `scout`/`researcher` Haiku qua 1 lô `task` song song.
- **Main không tự làm việc thực thi**: sửa mã/tệp, build, test, bench, dọn dẹp giao agent đúng miền (`backend-specialist`, `frontend-specialist`, `tester`, `task` Haiku) trong 1 lượt; không dispatch được thì nêu blocker. Blocker `BLOCKER: env-*`: giao owner theo `blocker_routing`, giao lại; CẤM hỏi người dùng. Vùng Đỏ (`BuildingBlocks/**`, `.proto`, migration, tiền/lương/quyền) chỉ agent sửa.
- Review độc lập chỉ khi user yêu cầu; `Gap-Auditor` chỉ đọc, Main gọi khi cần.
- **Vòng học lần sửa thứ 2 (`L0 -> L4`)**: L0 xóa nguyên nhân -> L1 thiết kế/type ngăn trạng thái sai -> L2 test hành vi/thuộc tính/kiến trúc -> L3 compiler/lint/guard tĩnh -> L4 văn bản ngắn. Khi người dùng sửa cùng một vấn đề **lần thứ hai** (kể cả build/test xanh): CẤM đóng bằng lời hứa hoặc `L4`; ghi ngay vào `.planning/errors/FEEDBACK.jsonl` bằng `cogain-fast feedback add`; hạ xuống `L0-L3` kèm bằng chứng cơ chế có fail khi lỗi cũ quay lại, hoặc ghi `blocked` cụ thể.
- **Báo cáo cuối** khi bàn giao mã/tệp: tách **Hiện trạng** / **Đề xuất** / **Đã thay đổi** (tệp, lý do, lệnh kiểm + kết quả, rủi ro còn lại); không dùng cho trao đổi/phân tích.
- **Phân vai**: Main (Sonnet) điều phối; kiến trúc -> `architect` (Opus), dò -> `researcher`, UI ngoài archetype/redesign -> `ui-designer` (`research`, xuất `.planning/design/<f>-ui-spec.md`); nghiệp vụ -> user; không đổi model giữa phiên.
- **Sửa harness**: `.agent/**` giao `harness-maintainer` (Haiku); vùng được bảo vệ chỉ mở khi người dùng chạy `agent-role.sh maintainer`.
- **Bàn giao cho người dùng**: kỹ thuật đã chọn + lý do, số đo trước-sau, rủi ro, bằng lời thường không thuật ngữ nội bộ (`AI_RULES.md` §7).

## Định tuyến & Phiên
- Liên phân hệ/rủi ro cao -> `.agent/workflows/orchestrate.md`; workflow theo `.agent/workflows/<name>.md` (tra `.agent/workflows/README.md` nếu thiếu).
- **5 động từ chuẩn của `cogain-fast` (ưu tiên thay cho vòng lặp đọc/check rời rạc):**
  1. `cogain-lsp symbols <Symbol>` - Tra định nghĩa trước khi dò nhiều tệp hay giao việc; nơi dùng: `cogain-lsp references` hoặc `rg -n -w <Symbol>`.
  2. `cogain-fast check [--files <f1,f2>] [--build] [--quick]` (hoặc `check fe|be|i18n|system`) - 1 cổng kiểm chứng duy nhất (Salsa Early Cutoff + AST + i18n + Warm LSP + UI-Audit + Build/Typecheck + ProofLedger khóa `flock`).
  3. `cogain-fast run <db|probe|sql-dev|servers>` - Tay & mắt thực thi an toàn (DB chỉ đọc, HTTP probe, SQL dev, dò dev server).
  4. `cogain-fast edit-safe <codemod|contract-gen|xform|ocelot-keys|service-versions>` - Biến đổi mã/cấu hình tất định an toàn.
  5. `cogain-fast ship` - Đường ống commit/MR/tag nguyên tử có xác thực chứng chỉ.
- **Bổ sung theo ý định (khi 5 động từ trên chưa chỉ rõ đường):**

  | Việc | Dùng | Không dùng |
  | --- | --- | --- |
  | Ai gọi / định nghĩa ở đâu | `cogain-lsp definition\|references` hoặc `cogain-lsp symbols <Symbol>` | `rg` tên hàm rồi mở từng tệp |
  | Đọc nội dung mã (`cogain-lsp symbols` KHÔNG trả mã) | tool đọc native `read_file`/`read`, song song | `cat`/`sed`/`head` bash, `node -e`, `python3 -c`, `eval` |
  | Tìm chuỗi | 1 lệnh `rg`/`grep` gộp `a\|b\|c` | nhiều `rg` nối tiếp |
  | Lọc JSON/log | `jq`, `rg` | `node -e`, `python3 -c`, `eval` |
  | Test C# | `cogain-fast test-be <csproj> --filter <expr> --no-build` | `dotnet test` thô, vòng `for ... sleep` |
  | Refactor tùy biến (không có recipe) | `ast_edit`/`apply_patch`, rồi `check` | ép `edit-safe` |
- Nhiều phiên chạy song song phải tách worktree bằng `cogain-fast treehouse`. Tài liệu thư viện dùng `context7`; nghiên cứu sâu theo `.agent/skills/research/SKILL.md`.
- Tài liệu `.planning/codebase/` chỉ nạp theo nhu cầu: `STRUCTURE`/`CONVENTIONS` (module mới), `ARCHITECTURE`/`INTEGRATIONS` (liên dịch vụ/auth/broker/gRPC), `CONCERNS` (bề mặt rủi ro).
- Phiên làm tính năng không sửa `.agent/**`; ghi ma sát vào `.agent/reports/agent-friction.jsonl`, lời sửa/quyết định người dùng qua `cogain-fast feedback add --source user-correction|user-decision --invariant <key> [--repeated]` để kết tinh trong `/upgrade-agent`.

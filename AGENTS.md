# Cogain Agent Entry

`AGENTS.md` là entry bootstrap duy nhất (`CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` là symlink).
Luật chuẩn duy nhất: @AI_RULES.md

Nếu nội dung `AI_RULES.md` chưa có trong context, đọc trực tiếp `AI_RULES.md` trước quyết định thiết kế, sửa mã hoặc giao việc.
Chỉ nạp `.agent/rules/` và `.agent/skills/` khi đổi được quyết định; không đọc lại nguồn chưa đổi đã có trong context.

## Định tuyến & Phiên
- `backend/**` -> `backend-specialist`; `frontend/**` -> `frontend-specialist`; liên phân hệ/rủi ro cao -> `.agent/workflows/orchestrate.md`; workflow theo `.agent/workflows/<name>.md` (tra `.agent/workflows/README.md` nếu thiếu).
- **5 động từ chuẩn của `cogain-fast` (ưu tiên thay cho vòng lặp đọc/check rời rạc):**
  1. `cogain-fast context <entity|file> [--impact|--early-cutoff]` - Chụp lát cắt đồ thị ảnh hưởng, điểm nóng độ phức tạp & lỗi P0 giao dịch (<120ms) trước khi dò nhiều tệp hay giao việc.
  2. `cogain-fast check [--files <f1,f2>] [--build] [--quick]` (hoặc `check fe|be|i18n|system`) - 1 cổng kiểm chứng duy nhất (Salsa Early Cutoff + AST + i18n + Warm LSP + UI-Audit + Build/Typecheck + ProofLedger khóa `flock`).
  3. `cogain-fast run <db|probe|sql-dev|servers>` - Tay & mắt thực thi an toàn (DB chỉ đọc, HTTP probe, SQL dev, dò dev server).
  4. `cogain-fast edit-safe <codemod|contract-gen|xform|ocelot-keys|service-versions>` - Biến đổi mã/cấu hình tất định an toàn.
  5. `cogain-fast ship` - Đường ống commit/MR/tag nguyên tử có xác thực chứng chỉ.
- **Bổ sung theo ý định (khi 5 động từ trên chưa chỉ rõ đường):**

  | Việc | Dùng | Không dùng |
  | --- | --- | --- |
  | Ai gọi / định nghĩa ở đâu | `cogain-lsp definition\|references` hoặc `cogain-fast slice <symbol>` | `rg` tên hàm rồi mở từng tệp |
  | Đọc nội dung mã (`context` KHÔNG trả mã) | tool đọc native `read_file`/`read`, song song | `cat`/`sed`/`head` bash, `node -e`, `python3 -c`, `eval` |
  | Tìm chuỗi | 1 lệnh `rg`/`grep` gộp `a\|b\|c` | nhiều `rg` nối tiếp |
  | Lọc JSON/log | `jq`, `rg` | `node -e`, `python3 -c`, `eval` |
  | Test C# | `cogain-fast test-be <csproj> --filter <expr> --no-build` | `dotnet test` thô, vòng `for ... sleep` |
  | Refactor tùy biến (không có recipe) | `ast_edit`/`apply_patch`, rồi `check` | ép `edit-safe` |

  Hook nhắc `[KIT-ACCEL]` sau 4 lệnh tìm kiếm thô liên tiếp: phải đổi sang dòng tương ứng ở trên.
- Nhiều phiên chạy song song phải tách worktree bằng `cogain-fast treehouse`. Tra cứu dùng `read_file`, `rg`, `jq`, `lsp`, `context7`; nghiên cứu sâu theo `.agent/skills/research/SKILL.md`, tránh `python3 -c`/`node -e` ad-hoc.
- Tài liệu `.planning/codebase/` chỉ nạp theo nhu cầu: `STRUCTURE`/`CONVENTIONS` (module mới), `ARCHITECTURE`/`INTEGRATIONS` (liên dịch vụ/auth/broker/gRPC), `CONCERNS` (bề mặt rủi ro).
- Phiên làm tính năng không sửa `.agent/**`; ghi ma sát vào `.agent/reports/agent-friction.jsonl`, ghi lời sửa/quyết định người dùng theo khóa bất biến qua `cogain-fast feedback add --source user-correction|user-decision --invariant <key> [--repeated]` để kết tinh trong `/upgrade-agent`.
- Ranh giới cưỡng chế: `.agent/contracts/agent-registry.json` và `.agent/tools/cogain-fast/src/guard.rs`.

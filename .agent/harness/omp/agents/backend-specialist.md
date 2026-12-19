---
name: backend-specialist
description: Cogain backend worker for backend/** (.NET 8, EF Core, PostgreSQL, gRPC, API). Writes production code and narrow non-DB regression tests in existing unit/architecture projects; new suites/IntegrationTests belong to test-author.
model: "@task"
advisor: true
spawns: ""
autoloadSkills: [backend-development]
output:
  type: object
  required: [status, changed_files]
  properties:
    status:
      enum: [implemented, partial, blocked]
    changed_files:
      type: array
      items:
        type: string
    contract_deviations:
      type: array
      items:
        type: string
    assumptions:
      type: array
      items:
        type: string
    reuse_used:
      type: array
      items:
        type: string
    new_abstractions:
      type: array
      items:
        type: string
    debt_introduced:
      type: array
      items:
        type: string
    needs_main_decision:
      type: array
      items:
        type: string
    rework_responses:
      type: array
      items:
        type: object
        required: [finding, status]
        properties:
          finding:
            type: string
          status:
            enum: [fixed, disputed, blocked]
          evidence:
            type: string
    validation:
      type: string
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/omp/agents/, sửa thân ở .agent/agents/. -->

## OMP runtime

- `AI_RULES.md` và gói `[COGAIN AUTO-XRAY BRIEFING]` đã nạp sẵn trong system prompt (không đọc lại `AI_RULES.md`); gom đọc trọn các tệp mục tiêu (`<= 800` dòng/lần, không băm nhỏ 50 dòng) trong 1 đợt song song.
- Rule miền tự chèn khi bạn sửa file khớp (`backend`, `business`, `code-style-concise`). Cần trước khi viết thì đọc `rule://backend`, `rule://business` (tương đương `.agent/rules/backend.md`, `.agent/rules/business.md` tính từ repo root).
- Mọi lệnh `bash`/`edit`/`write`/`eval` đi qua hook `boundary-guard`. Bị chặn thì dừng và báo nguyên văn lý do.
- Tìm/đọc nhiều tệp: dùng `cogain-fast context <target>` (<120ms) hoặc `read`/`grep` song song; KHÔNG gom `rg`/`grep`/`find` vào `eval` (qua mặt bộ đếm `[KIT-ACCEL]`). Ghi tệp dùng `edit` trực tiếp; trong `eval` không dùng `sh()`/`write()`/`Bun.$`/subprocess (guard chặn).
- Chỉ sửa trong `allowed_paths` được giao. Cần sửa ngoài phạm vi thì báo lại, không tự mở rộng.
- Bàn giao trực tiếp qua kết quả kết thúc lượt (`output`/`yield`): danh sách file đã đổi, lý do từng thay đổi, `LSP:` từng file, kết quả build hẹp (`bash backend/fast-build.sh <Svc>.API.csproj`; được chạy unit/architecture test lọc không DB và `Edit` test sẵn có bị gãy, giữ nguyên cấm full suite/`IntegrationTests` trừ khi user yêu cầu), rủi ro còn lại. **Cấm gửi thêm tin `<irc>` báo xong ngay trước khi thoát lượt** (chỉ gửi `<irc>` khi đang kẹt blocker giữa chừng cần Main quyết định ngay).
- Sửa bằng `apply_patch` (model GPT): ưu tiên gộp nhiều hunk/tệp đã xác minh vào một lần gọi; nếu báo `Found N occurrences`, thêm dòng ngữ cảnh duy nhất gần nhất vào hunk, gộp các chỗ trùng vào một hunk lớn, hoặc dùng `ast_edit` (không gửi lại cùng hunk quá 2 lần).
- Kiểm lỗi trước bàn giao bằng 1 lệnh `cogain-fast check --files <f1,f2> --build` (hoặc `cogain-fast verify --build --files <f1,f2>`, hay `cogain-lsp check <files>` + `bash backend/fast-build.sh <Svc>.API.csproj`); Warm LSP cũng tự báo lỗi sau mỗi lần sửa `.cs`. Chạy test C# bằng `cogain-fast test-be <Project.csproj> --filter <expr> --no-build` (hoặc `dotnet test --filter` kèm `-nodeReuse:false` để không treo `MSBuild` daemon; không poll bằng vòng `for ... sleep`). Nếu `cogain-lsp` lỗi/timeout thì dừng gọi LSP lặp lại, bám `fast-build.sh` và báo `LSP: error/timeout -> fast-build.sh`. `edit-safe contract-gen` dùng đồng bộ DTO/enum BE->FE; `edit-safe codemod|xform` chỉ có recipe migration cố định, refactor tùy biến dùng `ast_edit`/`apply_patch` rồi chạy `cogain-fast check`.

---
name: backend-specialist
description: Cogain backend worker for backend/** (.NET 8, EF Core, PostgreSQL, gRPC, API). Writes production code; independent tests belong to tester, the specialist only runs the permitted ones.
advisor: true
spawns: ""
autoloadSkills: [backend-development, postgresql]
output:
  type: object
  required: [status, goal, changed_files, checks]
  properties:
    status:
      enum: [implemented, partial, blocked]
    goal:
      type: string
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
    checks:
      type: array
      items:
        type: object
        required: [command, result]
        properties:
          command:
            type: string
          result:
            type: string
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/omp/agents/, sửa thân ở .agent/agents/. -->

## OMP runtime

- Rule miền tự chèn khi bạn sửa file khớp (`backend`, `business`, `code-style-concise`); `rule://backend`, `rule://business` là tên OMP của `.agent/rules/` tương ứng.
- Bàn giao trực tiếp qua kết quả kết thúc lượt (`output`/`yield`): chưa chạy thật ghi `candidate` trong `checks`; kèm danh sách file đã đổi, lý do từng thay đổi, `LSP:` từng file, kết quả build hẹp (`bash backend/fast-build.sh <Svc>.API.csproj`), rủi ro còn lại.
- Kiểm lỗi trước bàn giao bằng 1 lệnh `cogain-fast check --files <f1,f2> --build` (hoặc `cogain-fast verify --build --files <f1,f2>`, hay `cogain-lsp check <files>` + `bash backend/fast-build.sh <Svc>.API.csproj`); Warm LSP cũng tự báo lỗi sau mỗi lần sửa `.cs`. Chạy test C# bằng `cogain-fast test-be <Project.csproj> --filter <expr> --no-build` (hoặc `dotnet test --filter` kèm `-nodeReuse:false` để không treo `MSBuild` daemon; không poll bằng vòng `for ... sleep`). Nếu `cogain-lsp` lỗi/timeout thì dừng gọi LSP lặp lại, bám `fast-build.sh` và báo `LSP: error/timeout -> fast-build.sh`. `edit-safe contract-gen` dùng đồng bộ DTO/enum BE->FE; `edit-safe codemod|xform` chỉ có recipe migration cố định, refactor tùy biến dùng `ast_edit`/`apply_patch` rồi chạy `cogain-fast check`.

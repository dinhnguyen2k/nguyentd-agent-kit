---
name: frontend-specialist
description: Worker frontend Cogain cho frontend/**. Viết code production; test (kể cả E2E và suite mới) do test-author viết, specialist chỉ chạy test được phép.
advisor: true
spawns: ""
autoloadSkills: [frontend-development]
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

- Rule miền tự chèn khi bạn sửa file khớp (`frontend`, `code-style-concise`); `rule://frontend` và `rule://domain-parity` là tên OMP của `.agent/rules/` tương ứng, `domain-parity` chỉ đọc khi chạm enum, nullable ID hoặc public contract.
- Bàn giao trực tiếp qua kết quả kết thúc lượt (`output`/`yield`); chưa chạy thật ghi `candidate` trong `checks`.
- Kiểm lỗi trước bàn giao bằng 1 lệnh `cogain-fast check --files <f1,f2> --build` (hoặc `cogain-fast verify --build --files <f1,f2>`, hay `cogain-lsp check <files>` + `bash frontend/fast-check.sh <app> --quick`); Warm LSP cũng tự báo lỗi sau mỗi lần sửa `.ts/.tsx`. Nếu `cogain-lsp` lỗi/timeout thì dừng gọi LSP lặp lại và bám kết quả `fast-check.sh` kèm báo cáo `LSP: error/timeout -> fast-check`. `cogain-fast edit-safe contract-gen` dùng để đồng bộ DTO/enum BE->FE; `edit-safe codemod|xform` chỉ có recipe migration cố định (`zod-guid`, `vietnam-date-key`, `query-initial-loading`, `route-search-optional`...); refactor JSX tùy biến dùng `ast_edit`/`apply_patch` rồi chạy `cogain-fast check`.

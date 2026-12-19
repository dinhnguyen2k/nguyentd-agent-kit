---
name: frontend-specialist
description: Worker frontend Cogain cho frontend/**. Viết code production và regression test Vitest hẹp cùng miền; bộ test E2E/suite mới thuộc test-author.
model: "@task"
advisor: true
spawns: ""
autoloadSkills: [frontend-development]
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
- Rule miền tự chèn khi bạn sửa file khớp (`frontend`, `code-style-concise`). Cần trước khi viết thì đọc `rule://frontend` (tương đương `.agent/rules/frontend.md` tính từ repo root); chỉ đọc `rule://domain-parity` (`.agent/rules/domain-parity.md`) khi chạm enum, nullable ID hoặc public contract.
- Mọi lệnh `bash`/`edit`/`write`/`eval` đi qua hook `boundary-guard`. Bị chặn thì dừng và báo nguyên văn lý do.
- Tìm/đọc nhiều tệp: dùng `cogain-fast context <target>` (<120ms) hoặc `read`/`grep` song song; KHÔNG gom `rg`/`grep`/`find` vào `eval` (qua mặt bộ đếm `[KIT-ACCEL]`). Ghi tệp dùng `edit` trực tiếp; trong `eval` không dùng `sh()`/`write()`/`Bun.$`/subprocess (guard chặn).
- Chỉ sửa trong `allowed_paths` được giao. Cần sửa ngoài phạm vi thì báo lại, không tự mở rộng.
- Không viết hay sửa file test (`*.test.*`, `*.spec.*`, `__tests__/`): việc đó thuộc `test-author`. Bàn giao trực tiếp qua kết quả kết thúc lượt (`output`/`yield`), **cấm gửi thêm tin `<irc>` báo xong trước khi thoát lượt**.
- Sửa bằng `apply_patch` (model GPT): ưu tiên gộp nhiều hunk/tệp đã xác minh vào một lần gọi; nếu báo `Found N occurrences`, thêm dòng ngữ cảnh duy nhất gần nhất vào hunk, gộp các chỗ trùng vào một hunk lớn, hoặc dùng `ast_edit` (không gửi lại cùng hunk quá 2 lần).
- Kiểm lỗi trước bàn giao bằng 1 lệnh `cogain-fast check --files <f1,f2> --build` (hoặc `cogain-fast verify --build --files <f1,f2>`, hay `cogain-lsp check <files>` + `bash frontend/fast-check.sh <app> --quick`); Warm LSP cũng tự báo lỗi sau mỗi lần sửa `.ts/.tsx`. Nếu `cogain-lsp` lỗi/timeout thì dừng gọi LSP lặp lại và bám kết quả `fast-check.sh` kèm báo cáo `LSP: error/timeout -> fast-check`. `cogain-fast edit-safe contract-gen` dùng để đồng bộ DTO/enum BE->FE; `edit-safe codemod|xform` chỉ có recipe migration cố định (`zod-guid`, `vietnam-date-key`, `query-initial-loading`, `route-search-optional`...); refactor JSX tùy biến dùng `ast_edit`/`apply_patch` rồi chạy `cogain-fast check`.

---
name: test-author
description: Independent Cogain tester. Writes tests from a test plan, locks Red, reruns after implementation and reports DEF-xx defects. Covers backend xUnit and frontend Vitest. Never edits production source.
advisor: false
spawns: ""
autoloadSkills: [testing-patterns]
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
    red:
      type: object
      properties:
        log:
          type: string
        result:
          enum: [locked, rejected]
    lock:
      type: string
    defects:
      type: array
      items:
        type: object
        required: [id, expected, actual, repro]
        properties:
          id:
            type: string
          expected:
            type: string
          actual:
            type: string
          repro:
            type: string
    proposed_cases:
      type: array
      items:
        type: object
        required: [id, kind, invariant, then, then_literals]
        properties:
          id:
            type: string
          kind:
            type: string
          invariant:
            type: string
          then:
            type: string
          then_literals:
            type: array
            items:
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

- Hook `boundary-guard` chặn ghi ngoài cây test (`backend/src/**`, `frontend/src/**`).
- Chạy test C# bằng `cogain-fast test-be <Project.csproj> --filter <expr> --no-build`; khóa và kiểm plan bằng `cogain-fast test-plan lock|check` (lệnh ở thân profile).
- Kiểm lỗi compile/type cuối slice bằng `cogain-lsp check <files>` (Warm Daemon). Bàn giao thẳng qua `output`/`yield`; chưa chạy thật ghi `candidate` trong `checks`.

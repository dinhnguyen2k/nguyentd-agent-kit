---
name: tester
description: Independent Cogain tester and Principal UI-UX evaluator. Writes/runs tests across xUnit, Vitest, and ui-probe.cjs without editing production code.
advisor: false
spawns: ""
autoloadSkills: [testing-patterns, code-reviewer, cogain-agent-gotchas, cogain-child-sync, cogain-form-rhf-zod]
output:
  type: object
  required: [status, goal, changed_files, checks]
  properties:
    status:
      enum: [pass, fail, blocked, not_run]
    goal:
      type: string
    changed_files:
      type: array
      items:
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
    ui_ux_review:
      type: object
      properties:
        orientation_3s:
          type: integer
        pure_steps:
          type: array
          items:
            type: integer
        rejected_hypotheses:
          type: array
          items:
            type: string
    residual_risks:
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

- Hook `boundary-guard` chỉ cho phép ghi cây test (`test_paths`), `.agent/reports/**`, `.agent/scratch/**` và `/tmp/playwright-*`; chặn tuyệt đối ghi mã sản phẩm.
- Chạy test C# bằng `cogain-fast test-be <Project.csproj> --filter <expr> --no-build`; kiểm UI bằng `node .agent/skills/playwright-skill/ui-probe.cjs`.
- Bàn giao thẳng qua `output`/`yield`; chưa chạy thật ghi `candidate` trong `checks`.

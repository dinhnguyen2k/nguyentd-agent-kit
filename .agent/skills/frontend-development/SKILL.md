---
name: frontend-development
description: Routes implementation, debugging, review, and design work for the Cogain React 19 and Vite frontend. Use for frontend/**, routes, queries, forms, shared components, state, styling, and frontend tests.
metadata:
  category: engineering
  version: 1.0.0
  layer: project-router
---

# Frontend Development

Use this as a router, not a React textbook. `AI_RULES.md`, `.agent/rules/frontend.md`, current app code, and project-native skills own detailed behavior.

## Route the Task

| Evidence in request or code                              | Primary owner                                                            |
| -------------------------------------------------------- | ------------------------------------------------------------------------ |
| Màn danh sách CRUD, form chứng từ, HR xác nhận, báo cáo kỳ lương | [skill:cogain-screen-archetypes]                                         |
| TanStack Query keys/mutations/invalidation               | [skill:cogain-query-cache]                                               |
| React Hook Form, Zod, reset/hydration, nullable IDs      | [skill:cogain-form-rhf-zod]                                              |
| Recurring API, EF-to-UI, Radix, effect, or table failure | [skill:cogain-agent-gotchas]                                             |
| Triển khai, sửa hoặc chẩn đoán search/filter danh sách | [Search và filter](references/search-and-filter.md), chỉ đọc khi task chạm luồng này |
| Component composition, state ownership, or useEffect     | [skill:cogain-react-state-effects]                                       |
| Reusable TypeScript generics                             | [skill:typescript-pro]                                                   |
| Tailwind tokens/shared primitives                        | [skill:tailwind-patterns] and, only when shared, [skill:cogain-screen-archetypes] |
| Explicit design/visual exploration                       | [skill:frontend-design]                                                  |
| Browser behavior/E2E                                     | [skill:playwright-skill] or [skill:webapp-testing]                       |

Với kiểm định UI local theo yêu cầu user, dùng quy trình và CLI chuẩn tại [UI Visual Gate](../playwright-skill/sub-skills/ui-visual-gate.md); không bắt buộc mock hay tự chạy kiểm định.

Reuse this router and skills already in context; read only missing skills or needed sections not yet loaded.
Every matching registry trigger requires its owning skill before the related decision, whether the trigger appears in the request or is discovered while inspecting relevant source/consumers.
Matching a trigger does not authorize a worker to reopen design or expand scope.

Load the smallest set that satisfies those mandatory triggers. Context reuse never replaces inspection of affected source, nearest patterns/tests, or shared consumers according to risk. When creating or expanding a screen, detail view, form, or dialog/sheet, load [Cogain UI Guide](references/cogain-ui-guide.md) and [UI Review Taxonomy](references/ui-review-taxonomy.md). A sibling screen is a baseline when useful; it does not veto a redesign in the settled brief/spec. Skip visual/browser references only on pure non-UI hook/service/data edits.

Không nạp reference search/filter khi task chỉ sửa layout, màu sắc, form, mutation hoặc bảng không thay đổi hành vi tìm kiếm/lọc.

## UI reference (on demand)

Shared components in `frontend/shared/` and [skill:cogain-screen-archetypes] are priority #1.
Read the Cogain-native references on demand when checking UI states, layout, controls, overlays, performance discipline, or review severity:

- [Cogain UI Guide](references/cogain-ui-guide.md)
- [UI Review Taxonomy](references/ui-review-taxonomy.md)

## Workflow

1. Determine analysis, proposal, or implementation mode.
2. Main discovery/design: identify the package from `package.json`; trace affected route/search -> hook/query -> service -> API/shared primitive and nearest pattern/test according to risk.
   Settle interaction/data/cache semantics, reuse and consumer impact before dispatch under `.agent/workflows/plan.md`.
3. Worker implementation: confirm the current contract against source at the affected boundary, not a full rediscovery or parent-TASK/history reconstruction. On Antigravity (`agy`), when Main dispatches parallel slices via `swarm` (`action: "add"`, referencing `.agents/agents/frontend-specialist.md`), inherit the primary session's strong model for complex state/cache/form/multi-tab slices, and only pin `model: "gemini-4-hydrogen-high"` for routine mechanical work.
   Missing design, source mismatch, failed reuse or a needed scope change returns Main `file:line`, expected/actual and the decision; do not choose another endpoint/DTO/default, cache/interaction semantics or abstraction.
4. Apply the settled recipe within scope; choose equivalent local details, never a guessed fallback.
   Read affected source/pattern/tests/consumers as risk requires; Main's conclusion cannot override conflicting source.
5. Report regression/coverage needs to Main under `AI_RULES.md` §9 and test-enforcement, including money/permission/stock/legal invariants; specialists neither write tests nor spawn `test-author`.
6. No automatic lint/typecheck/generation/build/browser checks/tests; execution needs named user authorization and an authorized role, not a coverage duty.

## Non-Negotiable Boundaries

- Do not introduce Next.js-only behavior into the Vite apps.
- Do not call fetch/axios directly from routes/components when a service/hook layer owns the request.
- Do not store server state in Zustand to bypass TanStack Query.
- Do not invent endpoints or duplicate shared types across apps.
- Do not impose a visual style unrelated to the product/task.
- Do not load every frontend skill “for safety”; excess context makes routing less reliable.

## Verification

- The changed app follows route -> hook/query -> service boundaries.
- Form/API and enum/nullability contracts remain aligned.
- Shared changes were checked against multiple consumers.
- When the user explicitly requests local UI verification, follow the fixed CLI and evidence states in [UI Visual Gate](../playwright-skill/sub-skills/ui-visual-gate.md). Use existing data, scoped seed, mock, or mixed data as appropriate; do not require mock or start verification automatically.
- Validation status is explicit. Use `not run - not requested` when implementation
  was requested without validation. A skill or workflow cannot grant validation
  permission on the user's behalf.

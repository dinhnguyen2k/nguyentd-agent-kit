---
name: frontend-development
description: Routes implementation, debugging, review, and design work for the Cogain React 19 and Vite frontend. Use for frontend/**, routes, queries, forms, shared components, state, styling, and frontend tests.
metadata:
  category: engineering
  version: 2.1.0
  layer: project-router
---

# Frontend Development (Router)

`AI_RULES.md`, `.agent/rules/frontend.md`, app source code, and project-native skills own detailed rules.

## Route the Task
| Evidence in request or code | Primary Owner |
| --- | --- |
| Thiết kế màn hình/form mới, surface-fit, anti-slop | [UX Design Brief](references/ux-design-brief.md) |
| Màn danh sách CRUD, form chứng từ, HR xác nhận, báo cáo kỳ lương | `[skill:cogain-screen-archetypes]` |
| TanStack Query keys/mutations/invalidation | `[skill:cogain-query-cache]` |
| React Hook Form, Zod, reset/hydration, nullable IDs | `[skill:cogain-form-rhf-zod]` |
| Recurring API, EF-to-UI, Radix, effect, or table failure | `[skill:cogain-agent-gotchas]` |
| Search/filter danh sách (chỉ đọc khi chạm tìm kiếm/lọc) | [Search và filter](references/search-and-filter.md) |
| Component state ownership, `useEffect`, URL search | `[skill:cogain-react-state-effects]` |
| AST bulk refactor (`isFetching`, `zod-guid`, `lucide`, `sortKey`) | `[skill:codemod]` |
| Browser probe, CDP perf, UI evidence gate | `[skill:playwright-skill]` |

## UI & Verification Discipline
- Before coding any screen/form/dialog: run the 7-point check in [UX Design Brief](references/ux-design-brief.md) and read [Cogain UI Guide](references/cogain-ui-guide.md) + [UI Review Taxonomy](../code-reviewer/references/ui-review-taxonomy.md). Use `ui-ux` MCP (`inspect_app_palette`, `catalog_ui_primitives`, `calculate_viewport_budget`, `validate_ux_blueprint`) or `cogain-fast ui`. Never copy UX debt (`loading={*.isFetching}` on `CustomTable`/`ReportDetailTable` or cached single-fetch `Combobox`, hardcoded Tailwind colors, deprecated `async-combobox`/`ui/radio`/`filter-field`/`action-confirm`, or monolith `> 500L` files) from legacy screens.
- After editing `.tsx`/`.jsx`: check `ui-ux` MCP `audit_tsx_ux` / `cogain-fast ui-audit --strict` (zero confirmed broken findings and address heuristic anti-slop/god-component/palette findings on touched lines).
- Enforce `route -> hook/query -> service` and `shared/ui -> !shared/components` boundaries (no fetch/axios in routes, no server state in Zustand, no `font-mono` outside `CodeWithCopy`).
- Local UI verification follows [UI Visual Gate](../playwright-skill/sub-skills/ui-visual-gate.md) ONLY when requested (`AI_RULES.md` §2).

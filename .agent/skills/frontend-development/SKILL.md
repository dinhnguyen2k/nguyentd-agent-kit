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
| Màn danh sách CRUD, form chứng từ, HR xác nhận, báo cáo kỳ lương | `[skill:cogain-screen-archetypes]` |
| TanStack Query keys/mutations/invalidation | `[skill:cogain-query-cache]` |
| React Hook Form, Zod, reset/hydration, nullable IDs | `[skill:cogain-form-rhf-zod]` |
| Recurring API, EF-to-UI, Radix, effect, or table failure | `[skill:cogain-agent-gotchas]` |
| Search/filter danh sách (chỉ đọc khi chạm tìm kiếm/lọc) | [Search và filter](references/search-and-filter.md) |
| Component state ownership, `useEffect`, URL search | `[skill:cogain-react-state-effects]` |
| AST bulk refactor (`isFetching`, `zod-guid`, `lucide`, `sortKey`) | `[skill:codemod]` |
| Reusable TypeScript generics / Tailwind tokens | `[skill:typescript-pro]` / `[skill:tailwind-patterns]` |
| Explicit design/visual exploration | `[skill:frontend-design]` |
| Browser probe, CDP perf, UI evidence gate | `[skill:playwright-skill]` |

## UI & Verification Discipline
- When creating/expanding a screen, form, or dialog: read [Cogain UI Guide](references/cogain-ui-guide.md) + [UI Review Taxonomy](../code-review/references/ui-review-taxonomy.md), and inspect palette + primitives + horizontal viewport budget via `ui-ux` MCP or `bash .agent/scripts/cogain-fast.sh ui`. Never copy UX debt (`loading={*.isFetching}`, hardcoded colors) from legacy screens.
- Enforce `route -> hook/query -> service` boundaries (no fetch/axios in routes, no server state in Zustand, no Next.js patterns, check shared consumers).
- Local UI verification follows [UI Visual Gate](../playwright-skill/sub-skills/ui-visual-gate.md) ONLY when requested (`AI_RULES.md` §2).

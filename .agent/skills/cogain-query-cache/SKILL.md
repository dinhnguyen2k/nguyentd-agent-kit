---
name: cogain-query-cache
description: Maintains Cogain TanStack Query keys, mutations, invalidation, and cache consistency. Use when adding or changing frontend query hooks, mutation success handlers, optimistic updates, or cross-view refresh behavior.
metadata:
  version: 2.0.0
  layer: project-skill
---

# Cogain Query Cache

## 1. Query Key Graph CLI (`cogain-fast query-key-graph`)
Trước khi thêm/sửa `queryKey` hoặc `invalidateQueries`, chạy CLI AST chỉ đọc để liệt kê toàn bộ producer (`useQuery`/`queryOptions`) và consumer (`invalidateQueries`/`setQueryData`) cùng family:
```bash
cogain-fast query-key-graph --path frontend/<app>/src --key <baseKey> --json
```

Common Cogain families (giữ nguyên key hiện hữu của app trừ khi migrate toàn bộ producer + consumer):
- detail: `[queryKey, id, ...shape]` | paged: ``[`${queryKey}s`, params]`` | all: ``[`${queryKey}-all`, params]`` | dropdown: ``[`${queryKey}-dropdown`, params]``

## 2. Mutation Invalidation & Boundaries
- Liệt kê đủ view bị ảnh hưởng (detail, paged, all, dropdown, aggregate, domain phụ thuộc) và invalidate theo prefix ổn định hẹp nhất (tránh `exact: true` nếu cần làm mới mọi bộ lọc).
- Không dùng UI label làm key, không đưa object/function không ổn định vào key, không `clear()` toàn cache, không thay thế invalidation bằng Zustand.
- Kiểm tra typecheck hẹp (`bash frontend/fast-check.sh <app> --quick`) sau khi hoàn tất thay đổi; chỉ chạy `vitest`/`playwright` khi user yêu cầu rõ (`AI_RULES.md` §2).

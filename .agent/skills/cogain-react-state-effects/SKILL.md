---
name: cogain-react-state-effects
description: Enforces Cogain React 19.1 + Vite SWC state ownership and eliminates unnecessary useEffect across TanStack Router, TanStack Query, React Hook Form, and Radix UI. Use when adding or changing component state, derived values, useEffect, ref callbacks, URL filters, or form/query synchronization in frontend/**.
metadata:
  version: 2.0.0
  layer: project-skill
---

# Cogain React State Ownership & Effects

Stack: `react@^19.1.1`, `@vitejs/plugin-react-swc` (KHÔNG có React Compiler), `@tanstack/react-router`, `@tanstack/react-query`, `react-hook-form`, Radix UI.

## 1. State Ownership Gate (Kiểm tra trước khi mở `useEffect`)
Mỗi giá trị chỉ có 1 chủ sở hữu duy nhất:
1. **Render derivation** (tính từ props/local state/`query.data`/`useWatch`; bọc `useMemo` khi nặng hoặc cần ổn định reference cho bảng/Radix).
2. **Event handler** (lookup/reset phụ thuộc trong `onValueChange`/`field.onChange`, kiểm `form.getValues(field) === expected` sau mọi `await`).
3. **TanStack Router URL search** (`Route.useSearch()` với `.optional()`, cập nhật qua `navigate`/`useTableChange`).
4. **TanStack Query cache** (`select` hoặc `useMutation({ onSuccess })`, xem `[skill:cogain-query-cache]`).
5. **React Hook Form** (`useWatch` / `resetOptions: { keepDirtyValues: true }`, xem `[skill:cogain-form-rhf-zod]`).

## 2. Six Forbidden `useEffect` Patterns -> Cogain Replacements
- **Derived values**: tính trực tiếp khi render (dùng `useWatch`), không copy vào `useState` qua `useEffect`.
- **Dependent fields**: xử lý trong event handler nguồn + race guard sau `await`, không `watch` + `useEffect` + `setValue`.
- **URL filters/paging/sort**: giữ một nguồn tại `Route.useSearch()`, không mirror sang `useState`.
- **Post-fetch / post-mutation**: dùng `query.data` / `select` và `useMutation({ onSuccess })`.
- **Child->parent emit**: gọi `onChange(next)` trong handler (chỉ khi `next !== current`).
- **Edit form hydration**: khi chuyển đổi bản ghi (đã có `data` ổn định), ưu tiên mount `<FormBody key={recordId ?? 'create'} defaultValues={mapped} />` để reset sạch state nội bộ mà không cần `useEffect`; chỉ dùng `values + keepDirtyValues: true` hoặc `form.reset(mapped)` gắn `hydratedKeyRef` (`${open}:${mode}:${recordId ?? 'create'}`) bên trong modal/dialog đơn lẻ mà remount sẽ làm giật animation/focus (tránh lạm dụng cả `key` lẫn `reset()` cùng lúc).

## 3. React 19.1 + SWC Safety Gates & Automated Codemods
- **CẤM `useEffectEvent`** (React pinned `19.1.1`).
- **Ref cleanup**: bọc `useCallback` hoặc hàm tĩnh cấp module (do Vite SWC không tự memoize).
- **Cấm bypass**: không `setState`/`navigate` trong render, không `queueMicrotask`/`setTimeout(..., 0)`, không `eslint-disable react-hooks/exhaustive-deps` (`R10`).
- **Tự động hóa bằng `[skill:codemod]`** (không sửa tay hàng loạt): dùng `route-search-optional` (đổi `.catch('')` -> `.optional().catch(undefined)`), `query-initial-loading` (`CustomTable` `isFetching`), `lucide-named-import`.
- Kiểm tra tĩnh TSX qua `cogain-fast ui-audit --strict <files...>`, `node frontend/scripts/check-i18n-gate.mjs --baseline HEAD --file <files>` và typecheck hẹp (`bash frontend/fast-check.sh <app> --quick`) sau khi sửa (`AI_RULES.md` §2); chỉ chạy `vitest`/`playwright` khi user yêu cầu.

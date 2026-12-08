---
trigger: glob
glob: "frontend/**/*"
description: "Router FE: đọc reference phù hợp trước lần sửa đầu tiên của từng file."
condition: ["frontend/**/*"]
paths: ["frontend/**/*"]
interruptMode: never
---

# Frontend

Trước lần sửa đầu tiên của từng file, đọc đúng mục trong `.agent/rules/references/frontend.md`, không nạp toàn bộ reference.

| File đang chạm | Mục phải đọc |
| --- | --- |
| Mọi file FE | Chung, Quy ước import module từ @shared |
| Index page/danh sách bảng | Index page |
| Route, form, schema | Routes và forms |
| Type, enum/options, hook, service | Data flow và shared contracts |
| Lookup, table control | Lookup và table |
| Import/export dữ liệu Excel | Import/export |
| Import module, shared UI/component | Quy ước import module từ @shared |

## Ranh giới bổ sung (ngoài `R10`)
- Các cấm cứng cú pháp (`@shared/*` barrel, `lucide-react` namespace, `as unknown as`, `@ts-ignore`, `exhaustive-deps`, `useEffectEvent`, `z.guid()`/`.optional()`, `<input type="number">`/`<select>`, `X-Employee-Id`, `font-mono`, `@/`, `@shared/components/` trong `shared/ui`) do guard `R10` chặn tự động.
- Cấm import `-hooks`/`_hooks` nội bộ của route khác (chỉ dùng của chính route hiện tại hoặc route tổ tiên).

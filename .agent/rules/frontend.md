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

## Cấm cứng (R10)
- **Import `@shared`**: cấm barrel `@shared/components`, `@shared/hooks` (kể cả `@shared/hooks/master-data`), `@shared/services` (import thẳng subpath file định nghĩa); cấm `import * as ... from 'lucide-react'`.
- **Type & React**: cấm `as unknown as`, `@ts-ignore`, `eslint-disable react-hooks/exhaustive-deps`, `useEffectEvent` (React 19.1.1).
- **Zod & Route**: dùng `z.guid()` thay `.uuid()` cho ID .NET; `SearchSchema` dùng `.optional()` thay `.catch('')`; cấm import `_components`/`-components`/`_hooks`/`-hooks` của route khác (chỉ dùng của chính route hiện tại hoặc route tổ tiên).
- **UI & Header**: cấm `<input type="number">` (dùng `NumericInput`), cấm `<select>` thô (dùng `Select`/`CustomSelect`/`LazyCombobox`), cấm gán tay `X-Employee-Id`, cấm `font-mono` ngoài `CodeWithCopy`.
- **Ranh giới `@shared`**: `frontend/shared/**` cấm import `@/...`; `frontend/shared/ui/**` cấm import `@shared/components/`.

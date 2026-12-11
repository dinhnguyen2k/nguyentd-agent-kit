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
- Các luật cú pháp tĩnh trong `.agent/contracts/agent-registry.json` (`R10`: `no-shared-barrel`, `no-lucide-namespace`, `no-double-cast-unknown`, `no-ts-ignore`, `no-eslint-disable-exhaustive-deps`, `no-use-effect-event`, `no-zod-uuid` -> dùng `z.guid()`, `no-route-catch-empty` -> dùng `.optional()`, `no-html-number-input`/`no-raw-select`, `no-hardcoded-employee-id-header`, `no-font-mono`, `no-at-slash-alias`, `no-shared-ui-import-components`, `no-cross-route-private-components`) được guard kiểm tra tự động; tra định nghĩa và ví dụ chuẩn tại registry và `.agent/evals/guard-fixtures.json`.
- Import `-hooks`/`_hooks`/`-components`/`_components` nội bộ chỉ dùng của chính route hiện tại hoặc route tổ tiên; cấm mượn của route anh em/khác.

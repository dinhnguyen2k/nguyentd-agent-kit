---
trigger: glob
glob: "frontend/**/*"
description: "Router FE: đọc đúng mục trong references/frontend.md trước lần sửa đầu tiên của từng file."
condition: ["frontend/**/*"]
paths: ["frontend/**/*"]
interruptMode: never
---

# Frontend

Đọc đúng mục liên quan trong [references/frontend.md](references/frontend.md) trước khi sửa, không nạp toàn bộ.

| File đang chạm | Mục phải đọc |
| --- | --- |
| Mọi file FE | Chung, Quy ước import module từ @shared |
| Index page / bảng danh sách | Index page |
| Route, form, schema | Routes và forms |
| Type, enum/options, hook, service | Data flow và shared contracts |
| Lookup, table control | Lookup và table |
| Import / export Excel | Import/export |

## Ranh giới bổ sung (ngoài guard tĩnh)
- Các luật cú pháp tĩnh `R10` và ranh giới quyền `R1-R11` có nguồn sự thật duy nhất tại `.agent/contracts/agent-registry.json` (kèm ví dụ chuẩn tại `.agent/evals/guard-fixtures.json`); guard tự chặn kèm hướng sửa đúng lúc vi phạm.
- Import `-hooks`/`_hooks`/`-components`/`_components` nội bộ chỉ dùng của chính route hiện tại hoặc route tổ tiên; không mượn của route khác.

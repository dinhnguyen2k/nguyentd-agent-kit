---
name: codemod
description: Apply safe AST-based codemods instead of manual repetitive edits. Use when migrating or refactoring patterns across multiple TypeScript/TSX files via span-based TextChange transforms.
---

# AST Codemod Runner

**Nguyên tắc vàng:** Agent suy luận, chọn phạm vi và chốt mapping/ngoại lệ có bằng chứng; Codemod thực thi biến đổi cú pháp hàng loạt một cách tất định. Không viết script codemod dùng một lần trong `/tmp`.

## 1. Danh mục Transform sẵn có
- `query-initial-loading`: tách `loading={q.isFetching}` -> `loading={q.isLoading} fetching={q.isFetching}` trên `CustomTable` / `ReportDetailTable` đã import với receiver query chuẩn (`q`, `query`, `*Query`).
- `zod-guid`: đổi `z.string().uuid(...)` -> `z.guid(...)` (bỏ qua nếu có `.trim()`/`.min()` phía trước hoặc không phải root `z`).
- `lucide-named-import`: chuyển `import * as Icons from 'lucide-react'` -> named import (bỏ qua nếu truy cập động hoặc trùng tên scope/type/built-in global như `Map`, `User`).
- `route-search-optional`: đổi `.catch('')` trên Zod `SearchSchema` / `validateSearch` -> `.optional().catch(undefined)` (bỏ qua ngoài scope search hoặc nếu đã có `.default()`/`.nullable()`/`.nonempty()`).
- `apply-sortkey-mapping`: gỡ `meta.sortKey` chết trên `ColumnDef` thuần `id` (hỗ trợ `--mapping approved.json`).
- Tách barrel `@shared/*`: dùng công cụ sẵn có `frontend/scripts/rewrite-shared-barrel-imports.mjs` (`node frontend/scripts/rewrite-shared-barrel-imports.mjs <app|shared> [--dry-run|--write]`, chạy từ checkout đích, cần `frontend/bizdoc/node_modules/typescript`).

## 2. Cách chạy (Dry-run mặc định, ưu tiên Rust `cogain-fast`)
```bash
cogain-fast codemod list --json

# Xem trước unified diff + lý do bỏ qua (không ghi đĩa)
cogain-fast codemod preview \
  --transform query-initial-loading \
  --paths frontend/bizdoc/src/routes/_app/foo/ --diff

# Áp dụng thật (bắt buộc --paths tường minh; có thể kèm --mapping approved.json khóa sha256)
cogain-fast codemod apply \
  --transform zod-guid \
  --paths frontend/erp/src/routes/_app/foo/form.schema.ts --json
```

## 3. Ranh giới an toàn
- Dùng `TextChange` tối thiểu theo offset để giữ comment, CRLF, BOM và Unicode ngoài vùng sửa.
- Tự kiểm syntax + idempotence `T(T(s)) === T(s)` + fail-closed qua `cogain-fast guard` (`.agent/tools/cogain-fast/src/guard.rs`) cho từng tệp; chặn `test_paths`, `Migrations`, `routeTree.gen.ts`, symlink thoát root.
- Sau `--apply`, kiểm tra nhanh tệp đã sửa bằng `cogain-lsp check <files>` và `bash frontend/fast-check.sh <app> --quick` (`AI_RULES.md` §2); không tự chạy full test suite khi user chưa yêu cầu.

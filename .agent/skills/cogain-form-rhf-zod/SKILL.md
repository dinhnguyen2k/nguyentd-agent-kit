---
name: cogain-form-rhf-zod
description: Implements Cogain React Hook Form and Zod forms with safe API hydration, empty-value normalization, watched-field effects, and backend validation parity. Use when changing frontend forms, schemas, zodResolver, reset, setValue, or nullable IDs.
metadata:
  version: 2.0.0
  layer: project-skill
---

# Cogain React Hook Form + Zod

## 1. Data & Validation Boundary
- **Hydration & Submit**: map `null` API sang giá trị an toàn cho form khi `reset`; chuyển `""` UI về `null`/`undefined` theo contract API khi submit.
- **Async submit safety**: khóa cả Save và Cancel bằng `form.formState.isSubmitting || mutation.isPending`; sau mọi `await` trước `mutateAsync`, đọc payload từ `form.getValues()` thay vì biến `values` cũ.
- **Submit báo lỗi**: `form.handleSubmit(onValid)` một đối số bị cấm (nút Lưu im lặng khi form lỗi); dùng `const { handleInvalid } = useFormErrorHandler()` từ `@shared/hooks/use-form-error-handler` và gọi `form.handleSubmit(onValid, handleInvalid)`.
- **Kiểu payload**: kiểu request gửi BE dùng `type XPayload = ErpSchema<'XUpsertDto'>` (`@shared/types/api/<service>`), không khai báo tay `*Request|*Payload|*UpsertDto|*CreateDto|*UpdateDto`; giá trị form đặt `*FormValues`, query string đặt `*Params`. Mẫu: `frontend/erp/src/types/payment-voucher.type.ts`.
- **Backend parity**: BE sở hữu rule nghiệp vụ; Zod giữ đồng bộ giá trị số enum với BE và dùng `z.guid()` thay cho `.uuid()` (`R10`, có thể chuyển hàng loạt qua `[skill:codemod]` transform `zod-guid`).

## 2. Controls & Child `useFieldArray` Tables
- Normalize multi-select/tree thành array trước `.map`; không truyền `""` cho Radix Select nếu không có empty option (dùng `undefined`); dùng `FormTitle` cho `SheetTitle`/`DialogTitle`, `FormSection` (`@shared/components/form-section`) cho nhóm trường, `FormFooterAction` (`@shared/components/custom/form-footer-action`) cho thanh nút cuối, `NumericInput` thay `<input type="number">`, và `useEnumLabel`/`useEnumOptions` (`@shared/hooks/master-data/use-enum-labels`) cho nhãn enum BE.
- **Child Tables (`ResizableWrapTable`)**: giữ `field.id` bằng `insert(idx, item, { shouldFocus: false })` và `remove(idx)` (chỉ dùng `replace([])` khi reset/xóa hết); dùng `useFieldRowActions` (ổn định qua `useCallback`), `useFirstErrorRowId` + `useFormState({ control, name: 'details' })`; cô lập `useWatch` xuống component lá `React.memo`; với `Combobox` tải 1 lần có cache thì truyền `dropdownQuery.isLoading` (không `isFetching`), còn với `Combobox` cuộn vô hạn (`onBottomReached`) thì ưu tiên `LazyCombobox` hoặc truyền `isLoading || isFetchingNextPage` theo `cogain-ui-guide.md`.

## 3. Watched Fields, Edit Hydration & Verification
- Kiểm `form.getValues(field)` trước `setValue` trong effect; hoist watched value thay vì gọi `form.watch()` trong deps hoặc gọi `form.watch()` không tham số.
- Edit form hydration (thống nhất với `[skill:cogain-react-state-effects]`): khi sửa nhiều bản ghi liên tiếp trên trang chi tiết/sheet, ưu tiên tách `<FormBody key={recordId ?? 'create'} defaultValues={mapped} />` để remount sạch ngay khi `data` sẵn sàng; chỉ dùng `form.reset(mapped)` (hoặc `values + resetOptions: { keepDirtyValues: true }`) khi dialog cần giữ nguyên shell đang mở (tránh kết hợp cả `key` lẫn `reset()` trùng lặp).
- Sau khi sửa TSX, kiểm tra AST qua `cogain-fast ui-audit --strict`, kiểm i18n qua `cogain-fast check-i18n --baseline HEAD --file <files>` và typecheck hẹp qua `bash frontend/fast-check.sh <app> --quick`.

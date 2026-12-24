# Frontend references

Chỉ đọc mục được router `.agent/rules/frontend.md` chỉ định trước khi sửa file.
- Nguồn sự thật bộ luật FE (gate chặn khi commit/MR) là `docs/coding-rules.md` + `scripts/gate/fe-diff-rules.mjs`; file này chỉ tóm tắt cho agent, xem chi tiết ở đó khi cần.

## Chung
- Chọn mức kiểm tra UI-UX theo độ phức tạp: với màn CRUD/Dialog/Sheet theo mẫu có sẵn, bám thẳng [archetype-exemplars.json](../../contracts/archetype-exemplars.json) + quét `cogain-fast ui-audit` sau khi sửa TSX; chỉ với màn hình bố cục mới, đa chiều hoặc tái thiết kế lớn mới cần đọc đủ [UI-UX](../../skills/frontend-development/references/ui-ux/README.md), [Cogain UI Guide](../../skills/frontend-development/references/cogain-ui-guide.md).
- Mỗi khai báo `import` bắt buộc một dòng, kể cả `import type` và nhiều symbol.
- Bắt buộc reuse `frontend/shared/components/` và `frontend/shared/ui/`; không dựng UI inline thay component shared, không dùng component deprecated (`async-combobox`, `@shared/ui/radio`, `filter-field`, `action-confirm` cũ).
- Đọc props/contract shared trước khi dùng; thiếu capability thì báo Main, không tự tạo implementation riêng.
- Radius khối con phải nhỏ hơn khối cha; quy ước tĩnh `R10` và quyền `R1-R11` do `.agent/contracts/agent-registry.json` + `cogain-fast guard` cưỡng chế tự động.
- Quyền dùng `@shared/permission` và `useHasPermission`; `X-Employee-Id` do interceptor gán.
- Text dùng locale key đủ `vi`/`en`, không hardcode hoặc fallback text; nhãn nghiệp vụ tiếng Việt tự nhiên, không rò tên kỹ thuật nội bộ.
- **Cổng `oxlint` toàn tệp & `cogain-fast check lint` trên Pre-commit & MR CI (`docs/coding-rules.md`):** khi chạm bất kỳ tệp `.ts/.tsx` nào, `oxlint` kiểm **toàn bộ tệp đó** (không chỉ dòng mới): cấm `console.log`/`debug`/`trace` (chỉ cho `info`/`warn`/`error`, trừ `**/e2e/**`), cấm `debugger`, cấm khối rỗng `{}`, cấm `==`/`!=` trừ so sánh `null` (`eqeqeq`), cấm biến/tham số thừa (`no-unused-vars`, trừ tiền tố `_`), cấm trùng giá trị enum (`typescript/no-duplicate-enum-values`), cấm import trực tiếp `qrcode`/`qrcode.react` (phải dùng `QrCode`/`QrCodeCanvas` từ `@shared/components/qr-code`), cấm `.uuid()` (dùng `z.guid()`), cấm `import * as ... from 'lucide-react'` và cấm barrel `@shared/{components,hooks,services}`. Ngoài ra không có miễn trừ: `// cogain-allow:` đã bị tắt (16/12/2026) và thêm mới `eslint-disable`/`oxlint-disable` bị chặn (`no-lint-disable-comment`). Kiểm tra cập nhật rule gốc từ Git bằng `cogain-fast check rules`.
- Trước bàn giao: chạy `cogain-fast check` (gồm Rust Lint-Gate + Early Cutoff + i18n + Warm LSP + UI-Audit) và `cogain-fast check fe <app> --quick` (quyền test chi tiết theo `AI_RULES.md` §2 và `agent-registry.json`).
- Co-location và ranh giới tách tệp ([solution-complexity.md](../solution-complexity.md)):
  - Ưu tiên giữ chung tệp theo tính gắn kết cho cùng một màn hình/form (thường gọn trong 2-8 tệp tùy độ lớn); **CẤM** tách tệp vụn máy móc để né ngưỡng số dòng.
  - Chỉ tách tệp con khi có lý do thực tế: (1) tái sử dụng cùng lý do thay đổi (`>= 2` nơi), (2) cô lập phạm vi render/subscription nặng (`useWatch` bảng con/lịch) hoặc vòng đời độc lập, (3) cô lập đồ thị import/ranh giới đóng gói (vd tách `.schema.ts` cho `validateSearch` của route để không kéo trang nặng vào gói khởi động), hoặc (4) tệp trộn nhiều trách nhiệm độc lập (ngưỡng `> 10-12 useState` chỉ là tín hiệu rà soát, không phải thước đo duy nhất).
- Code trong `frontend/shared/**` cấm import `@/...` của app; dùng đường dẫn tương đối hoặc `@shared/...`.
- Package mà `frontend/shared/**` import phải khai trong `frontend/shared/package.json` (`dependencies`, hoặc `peerDependencies` nếu app cung cấp instance), không dựa vào `package.json` gốc.
- Đổi bất kỳ `package.json` nào thì commit phải kèm `pnpm-lock.yaml` đã cập nhật; agent không ghi lockfile, user chạy `pnpm install` trước. Lockfile chưa khớp thì không push.

## Quy ước import module từ @shared
CẤM import qua barrel `@shared/components`, `@shared/hooks` (kể cả `@shared/hooks/master-data`), `@shared/services` (kể cả hậu tố `/index`).
Mọi component, hook và service dùng chung phải import trực tiếp từ subpath file định nghĩa để tối ưu đóng gói Vite và khớp bộ chặn `R10-no-shared-barrel`.

| Loại import | Cách viết chuẩn |
| --- | --- |
| Component dùng chung (`Container`, `CustomTable`, `CustomSelect`, `TreeTable`, `TableToolbar`, `MasterDetailLayout`, `QueryStateGate`...) | Import trực tiếp từ subpath định nghĩa (ví dụ `@shared/components/container`, `@shared/components/custom-table`, `@shared/components/custom/custom-select`, `@shared/components/custom/tree-table`, `@shared/components/custom/table-toolbar`, `@shared/components/master-detail-layout`, `@shared/components/query-state-gate`) |
| Component dùng `export default` (`StatusTag`, `DebouncedInput`, `DateRangeInput`, `ModifierInfo`, `DebouncedTextarea`) | Bắt buộc viết default import từ subpath gốc (`import StatusTag from '@shared/components/common/status-tag'`, `import DebouncedInput from '@shared/components/custom/debounce-input'`, `import DateRangeInput from '@shared/components/custom/date-range-input'`, `import ModifierInfo from '@shared/components/modifier-info'`, `import DebouncedTextarea from '@shared/components/custom/debounce-textarea'`); cấm viết named import `{ DebouncedInput }` |
| 4 symbol đổi tên (import trực tiếp qua subpath, không đi qua `@shared/components`) | `formatAttachmentBytes` từ `@shared/components/attachment-upload-item`; `TreeTableGlobalFilterElementProps`, `TreeTableTitleProps` từ `@shared/components/custom/tree-table`; `BusinessProcessManagement` từ `@shared/components/master-data/business-process` (hoặc `@shared/components/master-data/business-process/business-process-page`) |
| Hook và service | Import trực tiếp subpath file định nghĩa (ví dụ `@shared/hooks/use-audit-columns`, `@shared/hooks/master-data/use-enum-labels`, `@shared/services/...`) |
| UI primitive nhẹ (`Button`, `Input`, `Checkbox`, `Dialog`, `NumericInput`, `Combobox`...) | Gom một dòng qua `@shared/ui` (hoặc subpath `@shared/ui/...`) |
| `ChartContainer`, `ChartTooltip`, `ChartLegend`, `Calendar`, `Sidebar`, `SidebarProvider` | Bắt buộc subpath `@shared/ui/chart`, `@shared/ui/calendar`, `@shared/ui/sidebar` |
| Editor tiptap (`RichTextEditor`, `NotionEditor`) | Bắt buộc subpath `@shared/components/tiptap/...`, ưu tiên `lazy()` tại route dùng |
| Type, enum, helper, permission | Dùng `@shared/types/...` (hoặc `@shared/types`), `@shared/enums/...` (hoặc `@shared/enums`), `@shared/lib/...` (hoặc `@shared/lib`), `@shared/permission` |

Ví dụ chuẩn:

```ts
import StatusTag from '@shared/components/common/status-tag';
import { Container } from '@shared/components/container';
import { CustomTable } from '@shared/components/custom-table';
import { CustomSelect } from '@shared/components/custom/custom-select';
import DebouncedInput from '@shared/components/custom/debounce-input';
import { deepFilterTree, sortTreeData, TreeTable, type TreeTableTitleProps } from '@shared/components/custom/tree-table';
import { useAuditColumns } from '@shared/hooks/use-audit-columns';
import { Button, Checkbox, Dialog, NumericInput } from '@shared/ui';
import { ChartContainer } from '@shared/ui/chart';
```

- Mỗi nguồn import bắt buộc viết gọn trên một dòng (kể cả `import type` và khi gom nhiều symbol cùng subpath); không tách cùng một nguồn ra nhiều câu import.
- Khi import subpath, đọc kiểu export của file gốc trước để phân biệt named export và `export default`.
- Không tự refactor các dòng import cũ ngoài phạm vi task đang chạm.
- Không sửa `index.ts` hay tự tạo barrel mới trong `frontend/shared/**` khi chưa có task kiến trúc riêng.

## Index page
- Index page dạng bảng bắt buộc dùng `TableToolbar` shared; dùng search có sẵn của layout/toolbar, không dựng ô search riêng.
- `TableRowActions` (`RowActionsConfig` tại `frontend/shared/components/custom/table-row-actions.tsx`) dùng `RowActionButton` và xác nhận shared, đặt ngoài thân render nhưng có thể cùng file; không ép tách file riêng.
- Giữ columns, options và callback truyền xuống bảng ổn định khi memoization có tác dụng; không memo hóa hình thức.
- Enum và bộ hằng số giá trị (`enum`) đặt trong `frontend/shared/enums/` hoặc `frontend/shared/types/`; page/form chỉ import để so sánh/lọc giá trị, không liệt kê lại values.
- Hiển thị nhãn và options của enum BE: tuân thủ quy tắc tại mục `Data flow và shared contracts` (`useEnumLabel`/`useEnumOptions`, không hardcode).

## Routes và forms
- Route dùng `createFileRoute`, search params dùng Zod + `zodValidator`.
- Thư mục không phải route chấp nhận song song `-components`/`-hooks`/`-utils` (ưu tiên cho route TanStack Router mới) và `_components`/`_hooks`/`_schema`/`_utils` (tương thích code cũ).
- Không lạm dụng tạo hàng loạt file con lắt nhắt trong `-components`/`_components`, `-hooks`/`_hooks`, `-utils`/`_utils` nếu logic chỉ phục vụ nội bộ một màn hình/form; giữ logic tập trung để dễ theo dõi và bảo trì toàn bộ luồng.
- Form dùng React Hook Form + `zodResolver`; schema nội bộ 1 form đặt chung trong tệp form (hoặc 1 tệp schema+mapper gọn); chỉ tách `*.schema.ts` khi chia sẻ `>= 2` nơi, logic phức tạp, hoặc dùng cho `validateSearch` của route để tránh kéo mã trang vào gói khởi động.
- Cấm `form.handleSubmit(onValid)` chỉ 1 đối số (gate chặn `fe-form-submit-must-report-invalid`): form không hợp lệ thì nút Lưu im lặng. Đúng: `const { handleInvalid } = useFormErrorHandler()` từ `@shared/hooks/use-form-error-handler`, gọi `form.handleSubmit(onValid, handleInvalid)`.
- Zod 4 dùng `z.guid()` thay cho `.uuid()` khi validate ID .NET; `SearchSchema` của route dùng `.optional()` thay cho `.catch('')`; cấm import `_components`/`-components`/`_hooks`/`-hooks` của route khác (chỉ dùng của chính route hiện tại hoặc route tổ tiên).
- Schema có thông báo dịch dùng factory nhận `t: TFunction`; form type suy ra bằng `z.infer`.
- Đổi nguồn `RefDocumentSelector` qua `requestSourceContextChange` và reset trường phụ thuộc.
- Phiếu có nguồn cấu hình qua WorkItemCategory (`category_reference`) phải lấy dữ liệu phiếu nguồn từ `refDocData`/`isRefDocLoading` của `useRefDocSelector`.
  Không gọi thêm hook theo loại phiếu (`useProject`, `useSaleOrder`...) để fetch lại phiếu đã chọn.
  - Includes khai báo một lần qua `mappingIncludes` theo `catRef.refWorkItemCategory.code`; hằng includes đặt trong helper của module.
  - Sẵn sàng khi `refDocId` có giá trị, `!isRefDocLoading` và dữ liệu đúng shape (vd `Array.isArray(refDocData.details)`); không gate theo `isFetching`.
  - Không dựng khối lỗi/retry riêng cho phiếu nguồn; lỗi đã có toast toàn cục và query tự retry, chỉ hiển thị loading.
  - Tab/component con nhận `refDocData`, `isRefDocLoading` qua props optional từ form, không tự fetch lại.
  - Key xử lý chờ (autofill theo nguồn) gắn với `refDocId`, không gắn id theo loại phiếu.
  - Lọc combobox theo danh sách id dùng `id|=a,b`; không dùng `=in=` vì AutoFilter không hỗ trợ và bỏ qua điều kiện đó.
- Tiêu đề form (`SheetTitle`/`DialogTitle`) dùng `FormTitle` shared (không viết tay ternary `mode === 'create'`), nhóm trường dùng `FormSection` (`@shared/components/form-section`), thanh nút cuối form/sheet dùng `FormFooterAction` (`@shared/components/custom/form-footer-action`).
- Trang chi tiết chứng từ WorkItem (`WorkItemDetailLayout`): mọi nút hành động trên header **bắt buộc** đi theo cấu hình cây phê duyệt (`workItem.currentStep.actions` qua `useWorkItemActions` + `customCallbacks`); cấm tự dựng cứng nút hành động (như nút Chỉnh sửa) ngoài cấu hình quy trình nếu chưa được người dùng đồng ý rõ ràng.
- Nhãn và options của enum BE trong form/select: dùng `useEnumLabel` / `useEnumOptions` theo mục `Data flow và shared contracts`.

## Data flow và shared contracts
- Luồng `routes -> hooks -> services -> api-client`; route/component không gọi trực tiếp fetch/axios.
- Query/mutation đặt trong shared hooks; CRUD service dùng `createBaseService`; Zustand chỉ giữ client state.
- Type, enum (giá trị số khớp BE) đặt trong `frontend/shared/types/<domain>/` hoặc `frontend/shared/enums/`, export qua `index.ts`; app import từ `@shared/types` hoặc `@shared/enums`. Hiển thị nhãn và options của enum BE bắt buộc dùng `useEnumLabel(enumKey, value)` / `useEnumOptions(enumKey, { include? })` từ `@shared/hooks/master-data/use-enum-labels` (hoặc `<StatusTag>`); map `{ label: o.label, value: String(o.value) }` khi truyền `CustomSelect`/`Combobox`, không hardcode nhãn tĩnh.
- Không copy type/enum/options/hook sang app; app chỉ re-export hook shared, không viết wrapper chứa logic.
- Domain contract dùng TypeScript `interface`/`type`; không thêm Zod cho props nội bộ.
- Khai báo MỚI `interface`/`type` tên kết thúc `Request`, `RequestType`, `Payload`, `UpsertDto`, `CreateDto`, `UpdateDto` viết tay bị gate chặn (`fe-api-dto-type-must-be-generated`); kiểu cũ và thêm field vào kiểu cũ không bị chặn. Đúng: `type XPayload = ErpSchema<'XUpsertDto'>` (hoặc `Omit<ErpSchema<...>, ...> & {...}`), import một dòng `import type { ErpSchema } from '@shared/types/api/erp'` (helper: `ErpSchema`, `HrSchema`, `MasterDataSchema`, `ServiceDeskSchema`, `CrmSchema`, `WorkFlowSchema`).
- Kiểu không phải body gửi backend đặt tên khác: giá trị form `*FormValues`, query string `*Params`.
- Sửa DTO request/response backend thì chạy `pnpm --filter @cogain/shared gen:api:<service>` (`crm|erp|hr|masterdata|servicedesk|workflow`) và commit cùng `frontend/shared/types/api/<service>.gen.ts`; không sửa tay `*.gen.ts`. CI `check:api-types` fail MR nếu lệch.
- Cấm thêm `// cogain-allow: ...` để qua gate: directive đã tắt từ 16/12/2026; chỉ sửa code.
- Gate chỉ xét dòng mới hoặc dòng sửa; code cũ không bị chặn, refactor dần khi chạm tới.

## Lookup và table
- FK danh sách dùng `useFkLookup` + batch `fetchByIds`; Select/Combobox dùng `useMasterTableDropdown`.
- Không gọi `useEntityByIdQuery` trong từng dòng/cell.
- Màn danh sách chính dùng `CustomTable` (`loading={q.isLoading} fetching={q.isFetching}` + `rowActions`); bảng con nhập liệu (`useFieldArray`) và lưới ma trận lớn dùng `ResizableWrapTable` (`isSubTable`, `disableEntryAnimation`, textarea dùng `useAutoResizeTextareaRow`).
- Trường số dùng `NumericInput` shared, không dùng native `input type="number"`.
- Read-only phải tắt sortable behavior.

## Import/export
- Gom logic vào hook domain; export template bằng `useMutation` khi click, không tự tải bằng `useQuery`.
- Tên file: `Template_<Entity_Name>.xlsx`, `DataExport_<Entity_Name>.xlsx`.

# Cogain UI Guide

Tài liệu này tổng hợp các quy ước component và token hiện có của Cogain từ `frontend/shared/` và theme ứng dụng.
Trước khi thiết kế hoặc viết TSX cho màn hình mới/tái thiết kế, bắt buộc đọc [UX Design Brief](ux-design-brief.md) để chốt 7 điểm Task Brief, surface-fit, control-vs-cardinality và ngân sách tách tệp, đối chiếu `[skill:cogain-screen-archetypes]` và kiểm tra theme app đích qua `ui-ux` MCP.

## 1. Trạng thái dữ liệu và tương tác

- Mọi màn hình hoặc panel dữ liệu phải xử lý đủ bốn trạng thái: loading, empty, error và disabled.
- Khi dùng `CustomTable` hoặc `ReportDetailTable` với TanStack Query, phân tách `loading={query.isLoading} fetching={query.isFetching}` (`custom-table.tsx:1768-1769`) để refetch nền giữ dữ liệu hiện có (`opacity-65` kèm thanh tải mảnh) thay vì xóa trắng bảng thành skeleton; khi query bật `placeholderData: (prev) => prev` (hoặc `keepPreviousData`), lúc đổi trang/bộ lọc `isLoading` vẫn là `false` còn `isFetching` và `isPlaceholderData` là `true`, nên cần kiểm tra `query.isPlaceholderData` nếu màn hình cần khóa chuyển trang tiếp hoặc chặn thao tác trên dữ liệu tạm cũ; trạng thái khóa/đã phát hành (`isLocked`) hiển thị badge/chỉ báo trạng thái sạch thay vì checklist lỗi đỏ.
- Tránh để tổng nhóm 1 dòng (`group.count === 1`) khi thông tin dòng đã hiển thị đủ trên dòng đơn.
- Panel chi tiết (như vùng detail của `MasterDetailLayout`) dùng `QueryStateGate` (`frontend/shared/components/query-state-gate.tsx`).
- Khi dùng `QueryStateGate`, bắt buộc kiểm tra `selected` trước `isLoading` vì TanStack Query v5 để query disabled ở `status === 'pending'` nên đảo thứ tự sẽ gây treo trạng thái tải vĩnh viễn.
- Khi cần hiển thị lỗi tải kèm nút thử lại tại chỗ, dùng `QueryErrorAlert` (`frontend/shared/components/query-error-alert.tsx`) với prop `onRetry`.
- Trạng thái rỗng của khối riêng dùng `Empty` (`frontend/shared/ui/empty.tsx`), còn bảng dùng prop `emptyMessage` của `CustomTable` (`frontend/shared/components/custom-table.tsx`).
- Khi chuyển trạng thái (loading, hover, chọn dòng, thông báo lỗi), không để bố cục xung quanh bị nhảy hoặc co giãn theo nội dung mới xuất hiện.
- Thanh gợi ý chế độ (như chọn từng ngày / chọn khoảng ngày) hoặc nút thao tác phụ xuất hiện có điều kiện (như áp dụng mặc định) nằm phía trên lịch hoặc bảng phải đặt trong hàng tiêu đề/trạng thái có chiều cao cố định (`min-h-*`) thay vì chèn khối dọc có điều kiện gây nhảy tọa độ `Y` khi đang thao tác.
- Trạng thái loading trên nút thao tác giữ nguyên chiều rộng nút để không đẩy lệch các nút đứng cạnh.
- Nút disabled giữ `disabled:pointer-events-none disabled:opacity-50` chuẩn của `Button` (`frontend/shared/ui/button.tsx`).
- Khi nút disabled cần giải thích lý do qua tooltip, truyền prop `tooltip` trực tiếp cho `Button` (component tự bọc wrapper `cursor-not-allowed pointer-events-auto`) thay vì tự bọc thẻ ngoài.
- Mọi phần tử bấm được phải có `cursor-pointer` và phản hồi hover rõ ràng trên chính phần tử tương tác.
- Phần tử chỉ để đọc (như `ReportMetricCard` hoặc dòng tĩnh) không gắn nền hover gây hiểu nhầm là bấm được.

## 2. Bố cục, token và lồng khối

- Trang danh sách CRUD thường dùng `TableToolbar` (`frontend/shared/components/custom/table-toolbar.tsx`) và `CustomTable`; chỉ dùng `MasterDetailLayout` (`frontend/shared/components/master-detail-layout.tsx`) khi tác vụ cần giữ danh sách và chi tiết trong cùng ngữ cảnh.
- Trang báo cáo dùng `ReportLayout`, `ReportPanel`, `ReportSummaryTable`, `ReportDetailTable` và `ReportFilterChips` (`frontend/shared/components/report-layout.tsx`).
- Trang form hoặc trang chi tiết độc lập dùng `Container` (`frontend/shared/components/container.tsx`) với `variant="default"` cho màn bảng hoặc `variant="card"` cho form và chi tiết độc lập.
- Giữ nguyên token semantic do theme của app đích cung cấp (`--background`, `--foreground`, `--card`, `--popover`, `--primary`, `--primary-hover`, `--destructive`, `--border`, `--input`, `--ring`, `--muted`, `--muted-foreground` ở cả `:root` và `.dark`). Khi tạo màn mới, khóa màu + primitive nhưng tự do tối ưu bố cục, phân cấp và số thao tác cho tiện ích người dùng (không sao chép UX debt của màn cũ, bỏ vỏ tab 1 tab dư thừa).
- Không tự chế màu nền, mã hex cứng hoặc màu Tailwind thô (`bg-red-500`, `text-blue-600`, ...) trong JSX route (trừ file `@react-pdf/renderer` hoặc thuộc tính hình học SVG).
- Tính trước ngân sách chiều ngang qua `ui-ux` MCP (`calculate_viewport_budget`) theo zoom (`use-zoom.tsx`), sidebar 2 cấp (`parent-sidebar-constants.ts`), khung `WorkItemDetailLayout` (80/20 ngang) hoặc `MasterDetailLayout` (70/30 dọc) và rộng cột thao tác `ActionStack`.
- `Card` (`frontend/shared/ui/card.tsx`) giữ nguyên `shadow-sm`, viền chuẩn và nền `--card`.
- Không lồng quá hai tầng khối và không bọc `CustomTable` vào thêm một `Card` có padding thừa bên ngoài vì bảng đã có khung riêng.
- Đường chia giữa các nhóm trong menu hoặc card cần chạm sát mép khối hợp lý, tránh dùng margin âm thủ công lệch padding cha.
- Mọi flex item hoặc grid item chứa chữ dài, mã hoặc số động phải đặt `min-w-0` để không đẩy vỡ lưới và gây cuộn ngang cả trang.
- Tránh bẫy cuộn dọc lồng nhau: không bọc thêm vùng `overflow-y-auto` bên ngoài `MasterDetailLayout` hoặc bảng đã tự quản lý thanh cuộn riêng.
- Trên màn hình hẹp, ưu tiên cuộn ngang trong khung bảng hoặc ẩn bớt cột phụ qua `defaultColumnVisibility`, tuyệt đối không làm mất thao tác chính của dòng.

## 3. Chữ, số, ngày và ô trống

- Dùng font và thiết lập chữ do theme của app đích khai báo; không lấy theme ERP làm mặc định toàn sản phẩm.
- Không dùng `font-mono` trong giao diện app (theo `.agent/rules/references/frontend.md`).
- Mã chứng từ trong bảng dùng `<ColumnCode />` (`frontend/shared/components/column-code.tsx`) để đồng bộ kiểu link xanh hoặc plain text.
- Ô ghép hai dòng gồm tên và mã dùng `<DoubleLineCell />` (`frontend/shared/components/double-line-cell.tsx`).
- Tiêu đề ngắn một dòng trong ô bảng dùng `truncate` kèm `min-w-0`.
- Câu mô tả hoặc ghi chú nhiều dòng cho phép xuống dòng tự nhiên thay vì cắt cụt làm mất nội dung giải thích.
- Cột số, tiền tệ, phần trăm và cột ngày giờ xếp dọc bắt buộc gắn class `tabular-nums` để thẳng hàng giữa các dòng.
- Cột số và tiền căn phải (`text-right`), đồng thời giữ giá trị và đơn vị tiền tệ trên cùng một dòng (`whitespace-nowrap`).
- Định dạng tiền tệ, số lượng và ngày tháng phải gọi thống nhất `formatVndSafe`, `formatNumber` và `formatDate` từ `@shared/lib` (`frontend/shared/lib/utils.ts`).
- Ô không có giá trị trong bảng hoặc khối nhãn-giá trị hiển thị `-` (hoặc giá trị fallback thống nhất của component shared), không để ô trống hoàn toàn.
- Mốc thời gian trong bảng nhật ký hoặc lịch sử hiển thị ngày giờ tuyệt đối rõ ràng, tránh dùng giờ tương đối mơ hồ khi đối chiếu chứng từ.

## 4. Control, bộ lọc và form

- Giữ nguyên chuẩn kích thước và hình khối của `frontend/shared/ui/`: control cao `h-9` (mặc định) và `h-8` (compact `sm`), bo góc `rounded-md`, vòng focus `focus-visible:ring-[3px]`.
- `Button` giữ mặc định `variant="default"`, nút phá hủy dùng `variant="destructive"` nền đặc, giữ nguyên `transition-all` và `whitespace-nowrap` (đã có sẵn trong `Button`, không lặp lại ở callsite).
- Không thay đổi chiều mũi tên sắp xếp trên header của `frontend/shared/components/custom-table.tsx`.
- Chọn control theo số lượng phương án: `2-5` nhãn ngắn dùng `SwitchButton` (`@shared/ui/switch-button`) hoặc `RadioGroup` (`@shared/ui/radio-group`, không dùng `@shared/ui/radio` cũ); `6-30` mục có sẵn dùng `CustomSelect` (`@shared/components/custom/custom-select`, prop `onChangeValue`); `> 30` mục hoặc tìm qua API dùng `LazyCombobox` (`@shared/components/lazy-combobox`, không dùng deprecated `@shared/components/async-combobox`).
- Khi sửa bản ghi hoặc hydrate từ URL/chi tiết, luôn truyền `selectedOption` vào `LazyCombobox` để hiển thị nhãn ngay lập tức trước khi người dùng mở dropdown.
- Bộ lọc nâng cao trên thanh công cụ dùng `TableToolbar filters` / `FilterPopoverLayout` (`@shared/components/filter-popover-layout`), tránh import mới deprecated `@shared/components/filter-field`. Giải thích ngắn dùng `InfoTooltip` (`@shared/components/info-tooltip`).
- Trường nhập số dùng `NumericInput` (`frontend/shared/ui/numeric-input.tsx`), không dùng native `<input type="number">`.
- Form dùng React Hook Form + `zodResolver` với `frontend/shared/ui/form.tsx` (`Form`, `FormField`, `FormItem`, `FormLabel`, `FormMessage`), kết hợp `FormTitle` (`@shared/ui/form-title`), `FormSection` (`@shared/components/form-section`), `FormFooterAction` (`@shared/components/custom/form-footer-action`), `FormTabsSection` (`@shared/components/form-tabs-section`), `CollapsibleInfoGrid` (`@shared/components/custom/collapsible-info-grid`).
- Câu lỗi validate phải hiển thị ngay dưới ô nhập qua `FormMessage`; không đưa câu lỗi vào `placeholder` hay `tooltip`.
- Trong nhóm tab hoặc dialog form nhiều bước, giữ nguyên hiển thị lỗi rõ ở từng trường và không làm mất dữ liệu người dùng vừa nhập khi có lỗi từ server.
- Mọi `<label>` gắn đúng `htmlFor` trùng với `id` của control để bấm vào nhãn là focus đúng ô nhập.
- Giữ nguyên quy ước placeholder bắt đầu bằng `Nhập...` và khai báo đủ locale key `vi` / `en`, không rò tên kỹ thuật nội bộ vào nhãn hiển thị.

## 5. Lớp nổi và thao tác dòng

- Hộp thoại và panel trượt phải dùng `Dialog` (`frontend/shared/ui/dialog.tsx`, gồm `DialogBody` cho vùng cuộn), `Sheet` (`frontend/shared/ui/sheet.tsx`), `PopConfirm` (`@shared/components/pop-confirm`), `ActionConfirmDialog` (`@shared/components/action-confirm-dialog`) hoặc `DeleteConfirm` (`@shared/components/delete-confirm`); tránh `@shared/components/action-confirm` cũ.
- `DialogContent` mặc định `showCloseButton={true}`, còn `SheetContent` luôn tự render nút đóng `X` (không nhận prop `showCloseButton`): không tự vẽ nút `X` thứ hai trong header.
- Cấm tự dựng backdrop bằng `position: fixed` vì sẽ mất focus trap, khóa cuộn nền và quản lý phím `Esc` của Radix.
- Mọi portal Radix (`DialogPortal`, `SheetPortal`, `Select`, `Popover`, `HoverCard`, `AlertDialog`) phải truyền container qua `getPortalContainer()` từ `@shared/lib`.
- Cơ chế `getPortalContainer()` giữ overlay nằm trong `#app-scale` (`frontend/erp/src/index.css`) để đồng bộ tỷ lệ zoom và không bị lệch tọa độ.
- `DialogContent` và `SheetContent` có form nhập liệu giữ mặc định `onPointerDownOutside={(e) => e.preventDefault()}` để bấm nhầm ra ngoài không làm mất dữ liệu đang nhập.
- Modal hoặc sheet chỉ đóng chủ động qua nút đóng, nút Hủy hoặc phím `Esc`.
- Thao tác trên dòng bảng `CustomTable` truyền qua prop `rowActions` (`RowActionsConfig` từ `@shared/components/custom/table-row-actions`).
- `RowActionsConfig` hỗ trợ `onView`, `onEdit`, `onDelete`, `canView`, `canUpdate`, `canDelete`, `editDisabledReason`, `deleteDisabledReason` và tự co số nút hiển thị theo bề rộng bảng (`maxVisible` mặc định 3, co còn 2 dưới 768px và 1 dưới 480px); mọi `ActionItem` dùng `element` tùy biến phải khai báo `width` dương hữu hạn.
- `CustomSelect` (`@shared/components/custom/custom-select`) nhận prop **`onChangeValue`** (KHÔNG phải `onValueChange` như `LazyCombobox`).
- Cấm tự dựng cột `id: 'actions'` và state `DeleteConfirm` riêng trong từng route danh sách.
- Bảng con nhập liệu (`useFieldArray`) dùng `ResizableWrapTable` (`frontend/shared/components/resizable-wrap-table.tsx`) với `headerVariant="sub-primary"`, `isSubTable`, `disableEntryAnimation` và `useFieldRowActions` (`frontend/shared/hooks/use-field-row-actions.ts`); lưu ý bug hiện hữu tại `resizable-wrap-table.tsx:1602` render `footer=` ngoài `</table>`, nên tránh thêm mới `footer=` trên `ResizableWrapTable` (dùng summary bar riêng hoặc `CustomTable enableFooter`).
- Khóa cứng độ rộng pixel cho cột checkbox (`40px`), cột `STT` (`defaultWidth: 48, minWidth: 48, maxWidth: 48`) và cột `Thao tác`, chỉ phân bổ phần dư khung nhìn cho các cột dữ liệu co giãn.
- Mọi thao tác xóa hàng loạt (`Xóa hết` hoặc xóa các dòng đang chọn) trên bảng nhập liệu nháp không thể hoàn tác bắt buộc phải xác nhận qua `DeleteConfirm` trước khi thực thi.

## 6. Kỷ luật hiệu năng UI

- Cấm tuyệt đối `import * as LucideIcons from 'lucide-react'`; chỉ import đích danh từng icon cần dùng hoặc dùng `DynamicIcon` (`lucide-react/dynamicIconImports`).
- Cấm import qua barrel `@shared/components`, `@shared/hooks` hoặc `@shared/services`; phải import trực tiếp subpath file (ví dụ `@shared/components/custom-table`, `@shared/components/double-line-cell`).
- Cấm khai báo component con bên trong thân hàm render của component cha vì gây unmount và remount toàn bộ nhánh DOM mỗi lần render lại.
- Cấm truyền hàm component inline vào prop `components={{ Root: (...) => ..., Day: (...) => ... }}` của thư viện giao diện (`react-day-picker` trong `Calendar`, bảng/lưới) kể cả khi bọc trong `useMemo` phụ thuộc state động, vì đổi tham chiếu hàm làm hủy và dựng lại toàn bộ nhánh DOM con.
- Bắt buộc đưa các slot component của thư viện giao diện ra cấp module kết hợp Context và `React.memo` với prop nguyên thủy.
- Trên `Combobox` (`frontend/shared/ui/combobox.tsx`), tách rõ 2 trường hợp khi truyền prop `loading`: (1) danh mục tải 1 lần có cache (`useQuery`, không dùng `onBottomReached`) truyền `loading={query.isLoading}` để lần làm tươi ngầm không làm nháy vòng xoay trên nút trigger và tạm ẩn nút xóa; (2) phân trang cuộn vô hạn (`onBottomReached` / `useInfiniteQuery`) hoặc tìm kiếm phía server thì ưu tiên dùng `LazyCombobox` (đã tự chặn gọi trùng bằng `isFetchingNextPage` và hiện vòng xoay ở `extraFooter`), còn khi dùng trực tiếp `Combobox` cần truyền `loading={isLoading || isFetchingNextPage}` (hoặc tự chặn gọi trùng trong `onBottomReached`) vì `Combobox` dựa vào `loading` cho chốt chặn `isLoadingRef` khi cuộn tới đáy và vòng xoay cuối danh sách.
- Không mount sẵn `Tooltip` hoặc `Popover` trên hàng nghìn ô bảng khi chưa hover hoặc tương tác.
- Giữ callback, cột `useMemo` và bảng tra cứu `O(1)` ổn định để tránh khóa main thread khi render bảng dữ liệu lớn.
- Không gọi `console.log` dữ liệu mảng hoặc object kích thước lớn trên môi trường Production.

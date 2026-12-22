# Checklist D11: UI-UX & Tuân thủ Hệ thống Thiết kế (Cogain Frontend)

Chạy cho mọi PR/diff có chạm `frontend/**` trước khi kết luận `APPROVE` trong `code-reviewer` và `merge-gate`.

## 1. Cấu trúc, Bề mặt & Phá vỡ Component (`Blocking nếu vi phạm`)

- [ ] **Đúng Surface & Exemplar**: Màn hình mới/sửa bám đúng layout chuẩn (`CustomTable`/`ResizableWrapTable`, `MasterDetailLayout`, `WorkItemDetailLayout`, `ReportLayout`, `Dialog`/`Sheet`), không nhồi form >12 trường hoặc bảng con phức tạp vào Dialog nhỏ.
- [ ] **Co-location & Không Inline Render Component**: Tổ chức tệp gắn kết theo `.agent/rules/solution-complexity.md` (không ép tách micro-file dùng 1 lần chỉ vì số dòng, chỉ tách khi tái sử dụng `>= 2` nơi hoặc cô lập state nặng `> 10-12 useState`); không khai báo sub-component bên trong thân render component cha (`inline-component-in-render`).
- [ ] **Nút hành động WorkItem đúng cây phê duyệt**: Trên trang chi tiết chứng từ WorkItem (`WorkItemDetailLayout`), mọi nút hành động quy trình trên header bắt buộc sinh từ `workItem.currentStep.actions` qua `useWorkItemActions` + `customCallbacks`; không tự dựng cứng nút hành động ngoài quy trình.
- [ ] **Không Nested Interactive & Duplicate Close**: Không đặt `<button>`/`<a>`/[role=button] bên trong phần tử tương tác khác; không tự vẽ nút đóng `X` trùng trên `DialogContent`/`SheetContent`.
- [ ] **Tái sử dụng `@shared` & Không Component Deprecated**: Dùng `CustomSelect` (`onChangeValue`), `LazyCombobox` (+ `selectedOption`), `SwitchButton`, `NumericInput`, `InfoTooltip`, `DialogBody`, `ActionConfirmDialog`; không import mới `async-combobox`, `@shared/ui/radio`, `filter-field`, `action-confirm` cũ, hay `@shared/components/` bên trong `frontend/shared/ui/`.

## 2. Token Màu, Chống AI Slop & Bền vững Trực quan

- [ ] **Khóa Semantic Tokens theo App**: Không có lớp Tailwind màu thô (`bg-blue-*`, `text-amber-*`, `#hex`, `rgb()`, `oklch()`) trong TSX màn hình app.
- [ ] **Không AI Slop Chrome**: Không lạm dụng card-in-card `>= 3` lớp bo viền, gradient trang trí (`bg-gradient-to-*`), `animate-bounce`, `shadow-2xl`, `shadow-[...]`, `rounded-[...]`, hay `font-mono` ngoài `CodeWithCopy`.
- [ ] **Bảng, Toolbar & Nút bấm chuẩn**: `CustomTable` truyền cả `loading={q.isLoading}` và `fetching={q.isFetching}`; `ResizableWrapTable` mới không gắn `footer=`; `ActionStack` custom element có `width` hữu hạn; không truyền `whitespace-nowrap` thừa trên `Button`; không dùng `form.watch()` không tham số hay hook form thô làm giật render.
- [ ] **Thứ bậc & Microcopy tiếng Việt**: Tối đa 1-2 CTA chính dựng thủ công cùng cấp (miễn giới hạn cho các nút sinh động từ cây phê duyệt `workItem.currentStep.actions`); nhãn và thông báo dùng tiếng Việt tự nhiên cho người dùng nghiệp vụ, không rò tên kỹ thuật nội bộ.

## 3. Thẩm định Công cụ & Evidence

- [ ] `cogain-fast ui-audit --strict --confirmed-only <changed .tsx>` cho `0` lỗi `[confirmed:broken]` và xử lý các cảnh báo thực chất ở dòng mới sửa.
- [ ] Mỗi finding UI trích ID `UX-*` kèm số đo hoặc lệnh kiểm; mức nghiêm trọng theo [tester-rubric](../../../frontend-development/references/ui-ux/tester-rubric.md).
- [ ] Khi user yêu cầu kiểm thử trình duyệt (ON-DEMAND ONLY): đã kiểm tra Visual Gate Playwright (`ui-evidence` bundle + video `.webm` + `dom_metrics` không tràn ngang, `nonGilroyFontCount == 0`, `interactiveNestingCount == 0`).

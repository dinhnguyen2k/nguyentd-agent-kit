# Checklist D11: UI-UX & Tuân thủ Hệ thống Thiết kế (Cogain Frontend)

Chạy cho mọi PR/diff có chạm `frontend/**` trước khi kết luận `APPROVE` trong `code-reviewer` và `merge-gate`.

## 1. Cấu trúc, Bề mặt & Phá vỡ Component (`Blocking nếu vi phạm`)

- [ ] **Đúng Surface & Exemplar**: Màn hình mới/sửa bám đúng layout chuẩn (`CustomTable`/`ResizableWrapTable`, `MasterDetailLayout`, `WorkItemDetailLayout`, `ReportLayout`, `Dialog`/`Sheet`), không nhồi form >12 trường hoặc bảng con phức tạp vào Dialog nhỏ.
- [ ] **Không God-File & Inline Render Component**: File mới/sửa không phình `> 500` dòng khi có thể tách dialog/section/columns; không khai báo sub-component bên trong thân render component cha (`inline-component-in-render`).
- [ ] **Không Nested Interactive & Duplicate Close**: Không đặt `<button>`/`<a>`/[role=button] bên trong phần tử tương tác khác; không tự vẽ nút đóng `X` trùng trên `DialogContent`/`SheetContent`.
- [ ] **Tái sử dụng `@shared` & Không Component Deprecated**: Dùng `CustomSelect` (`onChangeValue`), `LazyCombobox` (+ `selectedOption`), `SwitchButton`, `NumericInput`, `InfoTooltip`, `DialogBody`, `ActionConfirmDialog`; không import mới `async-combobox`, `@shared/ui/radio`, `filter-field`, `action-confirm` cũ, hay `@shared/components/` bên trong `frontend/shared/ui/`.

## 2. Token Màu, Chống AI Slop & Bền vững Trực quan

- [ ] **Khóa Semantic Tokens theo App**: Không có lớp Tailwind màu thô (`bg-blue-*`, `text-amber-*`, `#hex`, `rgb()`, `oklch()`) trong TSX màn hình app.
- [ ] **Không AI Slop Chrome**: Không lạm dụng card-in-card `>= 3` lớp bo viền, gradient trang trí (`bg-gradient-to-*`), `animate-bounce`, `shadow-2xl`, `shadow-[...]`, `rounded-[...]`, hay `font-mono` ngoài `CodeWithCopy`.
- [ ] **Bảng, Toolbar & Nút bấm chuẩn**: `CustomTable` truyền cả `loading={q.isLoading}` và `fetching={q.isFetching}`; `ResizableWrapTable` mới không gắn `footer=`; `ActionStack` custom element có `width` hữu hạn; không truyền `whitespace-nowrap` thừa trên `Button`; không dùng `form.watch()` không tham số hay hook form thô làm giật render.
- [ ] **Thứ bậc & Microcopy tiếng Việt**: Tối đa 1-2 CTA chính cùng cấp; nhãn và thông báo dùng tiếng Việt tự nhiên cho người dùng nghiệp vụ, không rò tên kỹ thuật nội bộ.

## 3. Thẩm định Công cụ & Evidence

- [ ] `cogain-fast ui-audit --strict <changed .tsx>` cho `0` lỗi `[confirmed:broken]` và không để lọt `[heuristic]` rõ ràng ở dòng mới sửa.
- [ ] Với màn hình/tuyến mới hoặc đổi layout đáng kể: đã kiểm tra Visual Gate Playwright (`ui-evidence` bundle + video `.webm` + `dom_metrics` không tràn ngang, `nonGilroyFontCount == 0`, `interactiveNestingCount == 0`) với reviewer độc lập.

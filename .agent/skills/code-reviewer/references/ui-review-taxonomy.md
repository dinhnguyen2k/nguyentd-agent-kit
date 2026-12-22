# UI Review Taxonomy (Cogain)

Tài liệu này quy định 3 mức phân hạng lỗi khi review giao diện trong `frontend/**`, đối chiếu theme của app đích (`frontend/<app>/src/index.css`), primitive dùng chung trong `frontend/shared/ui/` và thành phần bảng `CustomTable`.
Mọi nhận định review phải dựa trên bằng chứng đọc code, lệnh grep kèm `file:line`, hoặc kết quả `cogain-fast ui-audit` + ảnh chụp trình duyệt thật khi được phép kiểm thử trình duyệt; không suy diễn từ ảnh chụp giả định hay kết quả chưa chạy (`AI_RULES.md` §2).

## 1. Bảng phân hạng 3 mức

| Hạng | Căn cứ xác định | Ví dụ thực tế trong Cogain | Hành động mặc định |
| --- | --- | --- | --- |
| **Hỏng** (`critical`) | Vỡ bố cục, sai hành vi hoặc kẹt thao tác khiến người dùng không thể hoàn thành nghiệp vụ | Tràn/cuộn ngang cả trang do thiếu `min-w-0`; hai control tương tác chồng lên nhau hoặc chữ ô bảng tràn không ellipsis; interactive lồng interactive (`button`/`a` lồng nhau); portal không gọi `getPortalContainer()` làm dropdown/modal lệch khỏi `#app-scale`; lộ chuỗi UUID/GUID kỹ thuật, `undefined`/`NaN` hoặc khóa i18n thô lên giao diện; trộn chọn bộ lọc trên toolbar với tự bật hộp thoại tạo mới; dùng `ResizableWrapTable footer=` trên code mới (render `<tfoot>` ngoài `<table>`); `QueryStateGate` kiểm tra `isLoading` trước `selected` gây treo loading; khai báo component con trong thân render gây mất focus hoặc treo tab; lỗi runtime console/pageerror/serverErrors trên Playwright | Bắt buộc sửa trước khi bàn giao (Chặn `APPROVE`) |
| **Lệch hệ / Nợ kiến trúc UI** (`major`, `system_drift`) | Dùng sai token, sai primitive, vi phạm quy trình phê duyệt hoặc tạo UI slop dù app chưa crash | Tự dựng `<table>`, `<select>`, `<input type="number">` hoặc backdrop `position: fixed` thay `@shared`; nhồi form `> 12` trường hoặc child table vào Dialog nhỏ; tự dựng cứng nút hành động header WorkItem ngoài `useWorkItemActions` (`workItem.currentStep.actions`); lạm dụng card-in-card `>= 3` lớp bo viền, gradient/animate-bounce/shadow-2xl trang trí dư, hoặc tự vẽ nút `X` đóng thứ hai trên `DialogContent`/`SheetContent`; tách quá nhiều micro-file dùng 1 lần trái `solution-complexity.md` hoặc dồn quá nhiều state rời rạc (`> 12 useState`); dùng `loading={q.isFetching}` thiếu `fetching={q.isFetching}` trên `CustomTable`; viết cứng mã hex (ngoài `@react-pdf/renderer`/SVG) hoặc màu Tailwind mặc định thay token `--primary`/`--destructive`/`--border`/`--muted-foreground`; dùng `font-mono` ngoài `CodeWithCopy`; dùng `CustomSelect` với >30 mục hoặc truyền nhầm `onValueChange`; dùng component deprecated (`async-combobox`, `@shared/ui/radio`, `filter-field`, `action-confirm` cũ); `frontend/shared/ui/**` import ngược `@shared/components/`; đặt `> 2` CTA chính dựng thủ công cùng cấp hoặc nhãn người dùng rò tên kỹ thuật (`binding`, `camelCase`, `regex`) | Bắt buộc sửa trước khi bàn giao nếu nằm trên code mới/vừa sửa (Chặn `APPROVE` với `D11`) |
| **Gu** (`minor`, `taste`) | Đúng token, đúng surface, đúng component chuẩn và sạch mật độ, chỉ khác lựa chọn trình bày chủ quan | Đổi thứ bậc variant giữa hai nút hợp lệ (`default` vs `outline`), điều chỉnh độ rộng cột mặc định hoặc `defaultColumnVisibility`, tinh chỉnh khoảng cách nhóm trường trong cùng quy chuẩn | Chỉ nêu gợi ý ngắn, ghi rõ là gu và không ép sửa |

Chi tiết ID, mức nghiêm trọng và trục chấm xem [tester-rubric](../../frontend-development/references/ui-ux/tester-rubric.md).

## 2. Chuẩn Cogain không được báo nhầm là lỗi

Reviewer phải loại trừ các điểm thiết kế chủ đích của Cogain dưới đây để tránh báo lỗi sai:

- Khác biệt giữa màn cũ và mới, tỷ lệ heuristic hoặc ngưỡng chưa được kiểm chứng không tự thân là lỗi **Hỏng**. Đánh giá trên tác vụ, source, kích thước render và điều kiện áp dụng; nếu chỉ là hướng dẫn thẩm mỹ thì xếp **Gu**.
- Không kết luận vùng bấm vi phạm chỉ vì số đo source nhỏ hơn 24px: WCAG 2.2 SC 2.5.8 có điều kiện và ngoại lệ. Kiểm kích thước mục tiêu thực tế, khoảng cách/ngoại lệ và tiêu chí áp dụng trước khi phân hạng.

- Vòng focus bàn phím `focus-visible:ring-[3px]` trên các primitive `@shared/ui` là chuẩn truy cập mặc định của Cogain, không yêu cầu gỡ bỏ.
- `Button` mặc định dùng `variant="default"`, nút `variant="destructive"` dùng nền đặc, không dùng `transition-all` (chỉ `transition` chọn lọc) và có `whitespace-nowrap`.
- `Card` giữ `shadow-sm` và dùng token `--card` / `--background` do theme app đích cung cấp.
- Chiều mũi tên sắp xếp trên header bảng giữ theo cài đặt hiện tại của `frontend/shared/components/custom-table.tsx`.
- Quy ước placeholder bắt đầu bằng `Nhập...` và ký hiệu `-` cho ô dữ liệu trống được giữ thống nhất.
- `DialogContent` và `SheetContent` có form nhập liệu chặn đóng khi bấm ra ngoài (`onPointerDownOutside={(e) => e.preventDefault()}`) là chủ đích bảo vệ dữ liệu đang nhập.
- Bảng tổng hợp trong `ReportSummaryTable` có `enablePagination={false}` và `enableSorting={false}` là thiết kế chuẩn của `frontend/shared/components/report-layout.tsx`, không coi là thiếu phân trang.

## 5. Nguyên tắc phạm vi khi báo cáo

- Nếu phát hiện mẫu lệch hệ cũ nằm ngoài các file trong phạm vi task, tách riêng thành mục tồn đọng để xử lý ở đợt dọn kỹ thuật thay vì tự ý mở rộng phạm vi sửa.
- Với mỗi finding xếp hạng **Hỏng** hoặc **Lệch hệ**, báo cáo phải ghi rõ hạng, `file:line` bị ảnh hưởng và `file:line` của mẫu chuẩn cần dùng lại.

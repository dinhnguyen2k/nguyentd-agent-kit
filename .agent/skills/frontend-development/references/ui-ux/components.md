# Ràng buộc tối thiểu theo loại thành phần

Chỉ giữ điều mà nguyên tắc và cây quyết định chưa nói, và chỉ ở mức hành vi người dùng thấy.
Cách dựng bằng `@shared/ui` (shadcn/Radix) thuộc skill `frontend-development`; tệp này không dạy code.
Cơ chế kiểm của từng ID tra trong `.agent/contracts/ui-ux-invariants.json`.

## Bảng
- `UX-TBL-02` Số, tiền, ngày thẳng cột và đọc được theo cột; mã chứng từ là chữ định danh, không căn như số.
- `UX-TBL-03` Trang không cuộn ngang; bảng rộng cuộn trong khung riêng và không bao giờ ẩn thao tác chính.
- `UX-TBL-04` Mỗi dòng hiện tối đa 3 thao tác, thứ tự cố định giữa các dòng; phần còn lại vào menu.
- `UX-TBL-06` Chọn hàng loạt luôn nói rõ "N dòng" và phạm vi (trang này hay toàn bộ kết quả lọc); với lương, sai phạm vi là sai tiền.
- `UX-TBL-10` Sắp xếp được bằng bàn phím và trình đọc màn hình biết chiều đang sắp.

## Điều hướng
- `UX-NAV-01` Bộ lọc, trang, sắp xếp, tab nằm trong URL: F5, Back, gửi link giữ nguyên màn; dữ liệu nhạy cảm chỉ đưa ID.
- `UX-NAV-02` Mở màn không tự ghi giá trị mặc định vào URL (bài học ERRORS.md).
- `UX-NAV-03` Không dựng vỏ tab khi chỉ còn 1 tab sau khi lọc quyền.
- `UX-NAV-05` Mục phá hủy nằm cuối menu, tách nhóm.

## Chọn giá trị
- `UX-CBX-01` Nhãn lựa chọn không lặp tiền tố mã (bài học FB-20261211-03).
- `UX-CBX-04` Chọn control theo số lựa chọn: 2-5 hiện hết, 6-30 danh sách, trên 30 phải gõ để lọc.
- `UX-CBX-07` Tìm danh mục không phân biệt dấu tiếng Việt.
- `UX-SEL-01` Switch chỉ dùng cho thay đổi có hiệu lực ngay (xem cây "Áp dụng tức thì hay Lưu").

## Nút
- `UX-BTN-01` Mỗi vùng hành động một nút chính.
- `UX-BTN-02` Hủy bên trái, hành động chính bên phải ngoài cùng (từ `sm` trở lên); footer xếp dọc của Sheet thì Hủy trên.
- `UX-BTN-03` Nhãn nút là động từ cụ thể ("Duyệt phiếu"), không "OK".
- `UX-BTN-04` Đang gửi thì khóa và giữ nguyên kích thước nút; bấm hai lần chỉ gửi một request.

## Form
- `UX-FRM-05` Hiện lỗi, thêm dòng, mở lịch không đẩy lệch phần phía trên (bài học LeaveTicketForm).
- `UX-FRM-06` Trường bắt buộc đánh dấu nhất quán và đọc được bằng trình đọc màn hình.
- `UX-FRM-07` Không lộ khóa i18n, GUID, `undefined`, `NaN`, tên kỹ thuật.
- `UX-FRM-08` Dialog tối đa 12 trường, không chứa bảng con (xem cây "Trang, sheet hay dialog").
- `UX-FRM-09` Mọi ô nhập có nhãn thật; placeholder không thay nhãn.
- `UX-FRM-04` Đóng form đang sửa (Esc, bấm ngoài, điều hướng) phải hỏi trước khi bỏ dữ liệu.

## Lớp nổi
- `UX-OVL-01` Một nút đóng mỗi lớp nổi.
- `UX-OVL-02` Không mở dialog chồng dialog.
- `UX-OVL-05` Phần tử đang focus không bị header dính, footer hay toast che.
- `UX-OVL-07` Độ trễ tooltip một nguồn cho toàn sản phẩm: hover tới hiện tối đa 300ms, sang nút kề tối đa 100ms.

## Trạng thái và hiệu năng cảm nhận
- `UX-FBK-03` Rỗng do bộ lọc thì có nút xóa lọc ngay tại chỗ.
- `UX-MOT-05` Tương tác chính phản hồi trong 200ms (INP lab); `UX-MOT-06` tải màn không xô lệch (CLS tối đa 0.1).

## Thứ bậc thị giác
- `UX-DEN-02` Tối đa 2 tầng khung viền lồng nhau; `UX-DEN-03` một vùng cuộn dọc chính mỗi màn.
- `UX-DEN-05` Tối đa 5 cỡ chữ trên một màn.

## Nghiệp vụ
- `UX-ERP-01` Nút quy trình trên chứng từ WorkItem đi theo cấu hình bước duyệt, không tự dựng (bài học FB-20261209-03).
- `UX-ERP-03` Lịch sử, nhật ký duyệt, mốc hiệu lực hiện ngày giờ tuyệt đối; tương đối chỉ là phụ.

## Tiếp cận và tiếng Việt
- `UX-A11Y-01` Vùng bấm tối thiểu 24px hoặc đủ khoảng cách (WCAG 2.5.8), tính cả checkbox, radio, switch kèm nhãn.
- `UX-A11Y-02` Không lồng phần tử tương tác.
- `UX-A11Y-03` Chữ đạt 4.5:1 (chữ lớn 3:1); `UX-A11Y-08` viền control và vòng focus đạt 3:1.
- `UX-A11Y-04` Focus luôn nhìn thấy; `UX-A11Y-05` nút chỉ có icon có tên.
- `UX-A11Y-06` Dấu tiếng Việt không bị cắt; `UX-A11Y-09` trang khai báo `lang="vi"`.
- `UX-A11Y-07` Chạy được ở 1280px với zoom 125%.

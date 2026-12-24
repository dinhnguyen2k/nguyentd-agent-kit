# Cây quyết định UX

Mỗi cây trả lời một câu hỏi lặp lại khi thiết kế màn Cogain. Đi từ trên xuống, dừng ở nhánh đầu tiên khớp.
Nhánh có ID `UX-*` được máy kiểm (tra `.agent/contracts/ui-ux-invariants.json`); nhánh ghi "hướng dẫn thuần" thì reviewer chấm bằng lập luận, không chặn merge.

## 1. Trang, sheet hay dialog
1. Có bảng con, nhiều tab, hoặc người dùng cần đối chiếu dữ liệu khác trong lúc nhập -> trang riêng (route).
2. Cần nhìn danh sách nền trong lúc sửa -> sheet.
3. Ngắn (tối đa 12 trường), một việc, xong trong khoảng một phút -> dialog.
4. Chỉ một giá trị hoặc một xác nhận -> popover hoặc dialog xác nhận.
- Ví dụ: sửa tên phòng ban -> dialog. Phiếu đề nghị thanh toán có dòng chi tiết -> trang.
- Phản ví dụ đã thử: "dialog cho nhanh" với phiếu 16 trường + bảng con; người dùng không cuộn được tới dòng lỗi và không đối chiếu được phiếu nguồn.
- Kiểm: `UX-FRM-08`, `UX-OVL-02` (không dialog chồng dialog).
- Vì: NN/g giữ modal cho việc ngắn, quan trọng, không cần nhìn nền [S120]; Carbon chuyển sang trang khi cần thêm thông tin và cấm lồng modal [S40].

## 2. Áp dụng tức thì, nút Lưu hay tự lưu
1. Dữ liệu tiền, lương, duyệt, tồn kho, mốc hiệu lực -> luôn nút Lưu, không tự lưu, không optimistic (`UX-FRM-12`, `UX-FBK-05`).
   Tồn kho và mốc hiệu lực: mặc định áp dụng, chờ người dùng xác nhận.
2. Nhiều trường liên quan nhau -> form với nút Lưu; Switch không nằm trong form này (`UX-SEL-01`).
3. Một cờ nhị phân, đảo lại được không cần xác nhận, không ảnh hưởng tiền -> Switch có hiệu lực ngay.
4. Một trường đơn lẻ sửa thường xuyên, ngoài form -> sửa tại chỗ, Enter lưu, Esc hủy, nút Lưu/Hủy nhìn thấy.
- Ví dụ: bật "Hiện nhân viên đã nghỉ" trên bộ lọc -> Switch tức thì.
- Phản ví dụ đã thử: Atlassian lưu khi rời ô [S66]; với ô số tiền, Tab nhầm sang ô khác là đã ghi sổ.
- Vì: Carbon chỉ dùng toggle cho thay đổi đảo lại được không cần xác nhận [S121]; GitLab mặc định lưu thủ công [S62].

## 3. Không hỏi, cho hoàn tác, hay chặn bằng xác nhận
1. Thao tác lặp lại hằng ngày, đảo lại được trên server -> không hỏi; cho khôi phục trong trang (không qua toast, `UX-FBK-04`).
2. Không đảo lại được hoặc tác động nhiều bản ghi -> dialog xác nhận nêu đối tượng, số lượng, hậu quả, nút là động từ cụ thể (`UX-BTN-07`, `UX-BTN-03`).
3. Không đảo lại được và có hệ quả pháp lý (chốt kỳ lương, gửi thuế) -> xác nhận bằng cách gõ mã kỳ; dữ liệu đã chốt chỉ cho "hủy chốt", không cho xóa.
- Ví dụ: xóa một dòng nháp trong bảng nhập -> không hỏi, dòng còn trong form tới khi Lưu.
- Phản ví dụ đã thử: confirm cho mọi thao tác xóa; người dùng bấm "Xóa" theo phản xạ ở lần thứ 20 và confirm mất tác dụng.
- Vì: Raskin - cảnh báo bị bấm theo thói quen, Undo mới bảo vệ [S122]; Nielsen giữ xác nhận cho việc hiếm, hậu quả nặng [S08]. Cogain lấy cả hai theo mức đảo lại được.

## 4. Ẩn, khóa có lý do, hay để bật
1. Người dùng không có quyền -> ẩn; nếu cả vùng trống thì hiện một câu giải thích (`UX-BTN-06`).
   Màn chỉ xem: mặc định giữ hành vi hiện tại của từng màn, chờ người dùng xác nhận.
2. Thiếu điều kiện tạm thời của dữ liệu (chưa đủ chữ ký, kỳ đang khóa) -> khóa, vẫn focus được, có lý do đọc được và cách mở (`UX-BTN-06`).
3. Form chưa hợp lệ -> để nút bật; bấm thì đưa tới lỗi đầu tiên (`UX-BTN-08`, `UX-FRM-02`).
4. Đang gửi -> khóa trong lúc gửi (`UX-BTN-04`).
- Ví dụ: "Duyệt" khi phiếu còn thiếu chứng từ -> khóa kèm "Thiếu hóa đơn đầu vào".
- Phản ví dụ đã thử: ẩn "Duyệt" khi thiếu chứng từ; người dùng gọi hỗ trợ vì tưởng mất quyền.
- Vì: Carbon tách ba trường hợp quyền, điều kiện, chỉ đọc [S43]; Silver chứng minh nút khóa không báo lỗi và không focus được [S97].

## 5. Báo ở đâu
1. Lỗi của một trường -> ngay dưới trường, và submit đưa focus tới lỗi đầu tiên kể cả trong tab ẩn (`UX-FRM-02`).
2. Lỗi lưu, lỗi tải, lỗi nghiệp vụ cần người dùng làm gì đó -> alert trong trang, giữ dữ liệu đã nhập, có nút thử lại (`UX-FRM-03`, `UX-FBK-01`, `UX-FBK-04`).
3. Xác nhận việc vừa làm mà kết quả không nhìn thấy trên trang -> toast không có nút (`UX-FBK-04`).
4. Việc chạy nền lâu (xuất, tính lương) -> trạng thái bền trong trang hoặc thông báo trong chuông, không toast.
- Ví dụ: Lưu xong một dòng đang hiện trên bảng -> không toast, dòng tự cập nhật.
- Phản ví dụ đã thử: import 200 dòng có 12 dòng lỗi báo bằng toast; 6 giây sau người dùng không còn biết dòng nào lỗi.
- Vì: GitLab - lỗi thuộc alert vì toast tự tắt và không mang được hành động thử lại [S62][S63]; Silver muốn bỏ toast, Emil làm toast tốt hơn [S98][S133]; Cogain giữ toast chỉ cho xác nhận.

## 6. Khi nào kiểm dữ liệu nhập
1. Mặc định kiểm khi bấm Lưu; sau lần đầu, trường đã báo lỗi được kiểm lại theo từng thay đổi để lỗi tắt ngay khi sửa đúng (`UX-FRM-10`).
2. Trường định danh (MST, CCCD, số tài khoản) chỉ được kiểm khi rời trường nếu backend ĐÃ có luật định dạng cố định cho đúng trường đó (`UX-FRM-13`).
   Khi đủ điều kiện: kiểm lúc rời trường chỉ khi có giá trị, không báo "bắt buộc" lúc rời trường, bỏ khoảng trắng và gạch nối khi kiểm nhưng không ghi giá trị đã chuẩn hóa, không gọi server.
   Hôm nay 0 trường đủ điều kiện: backend chỉ có NotEmpty/MaxLength cho các trường này, nên vẫn theo nhánh 1.
3. Không bao giờ kiểm theo từng ký tự khi người dùng đang gõ lần đầu.
- Phản ví dụ đã thử: kiểm theo ký tự ở ô lương; gõ "1" đã báo "dưới mức tối thiểu vùng".
- Phản ví dụ của nhánh 2: người dùng Tab lướt form, trình quản lý mật khẩu, trình đọc màn hình nhận lỗi trước khi nhập xong [S52]; Adam Silver kết luận chỉ kiểm khi submit.
- Vì: GOV.UK không kiểm khi rời trường và bảo bỏ qua khoảng trắng, gạch nối trong mã số [S52]; NN/g chấp nhận báo lỗi sau khi người dùng rời trường và cho kiểm sớm với tương tác dễ sai [S06]; Wroblewski đo trên mẫu nhỏ (n = 22) [S126][S127].

## 7. Khi phải chờ
1. Dưới 100ms -> không hiện gì.
2. Đổi bộ lọc, kỳ, trang -> giữ dữ liệu cũ, đánh dấu đang chờ, khóa thao tác ghi; kết quả cuối khớp bộ lọc cuối (`UX-TBL-09`).
3. 1-10 giây -> chỉ báo tại vùng đang chờ, không phủ cả màn (`UX-FBK-02`).
4. Trên 10 giây -> tiến độ và nút Hủy; trên 1 phút -> chạy nền và báo khi xong.
- Phản ví dụ đã thử: giữ bảng kỳ cũ không đánh dấu; người dùng duyệt dòng của kỳ trước dưới tiêu đề kỳ mới.
- Vì: ngưỡng 0.1/1/10 giây [S01]; phản hồi thị giác trong khung hình kế tiếp [S80].

## 8. Dày hay thoáng
1. Màn quét và so sánh nhiều bản ghi (danh sách, bảng lương) -> dày: nhiều dòng trên màn, không thêm khoảng trắng trang trí (`UX-DEN-06`).
2. Màn ra quyết định trên một bản ghi (duyệt, đối chiếu) -> thoáng hơn, nhóm theo việc, tiết lộ theo lớp.
3. Không bỏ trường nghiệp vụ để "gọn"; gom nhóm và ẩn theo ngữ cảnh.
- Phản ví dụ đã thử: "start with too much white space" trên bảng chấm công; 1280x720 còn 9 dòng thay vì 18.
- Vì: mật độ là giá trị nhận được trên thời gian và không gian [S123]; heuristic tối giản phải đổi cách áp cho ứng dụng phức tạp [S124]; Refactoring UI viết cho giao diện thưa [S100].

## 9. Có chuyển động không
1. Thao tác lặp lại hằng ngày hoặc từ bàn phím -> không (`UX-MOT-07`).
2. Giải thích thay đổi không gian hiếm gặp (mở sheet, mở dialog) -> có, trong ngân sách thời lượng (`UX-MOT-01`).
3. Người dùng bật giảm chuyển động -> chỉ còn đổi opacity (`UX-MOT-02`).
4. Trang trí -> không (`UX-MOT-03`).
- Chi tiết kỹ thuật, 12 bất biến Radix/Cogain và 5 Cổng tiền kiểm: xem [motion-craft.md](motion-craft.md).
- Vì: chuyển động lặp lần thứ một trăm thành gánh nặng [S132][S94].

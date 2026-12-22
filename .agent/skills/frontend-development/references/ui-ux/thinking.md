# Cách nghĩ trước khi chọn giao diện

## Thứ tự ưu tiên khi hai mục tiêu xung đột
Đúng tiền và đúng dữ liệu > tốc độ thao tác lặp lại > nhất quán > thẩm mỹ.
Xếp hạng thay vì cân bằng ngang hàng là cách các đội design system giải xung đột nguyên tắc [S136].
Phép thử: mỗi lần lệch khỏi một quy tắc, ghi một câu "đổi X lấy Y vì mục ưu tiên N"; reviewer bác nếu Y xếp dưới X.

## Nguyên tắc
1. **Bắt đầu từ việc người dùng làm, không từ màn cũ.** Viết một câu "người dùng xong việc gì trong 10 giây" và chuỗi phím dự kiến; màn cũ chỉ là giả thuyết [S129]. Kiểm: `UX-ERP-05`, `UX-ERP-06`.
2. **Lỗi là lỗi thiết kế.** Gõ nhầm (trượt) chống bằng ràng buộc và mặc định đúng; hiểu nhầm (sai kỳ, sai đối tượng) chống bằng hiển thị ngữ cảnh ngay chỗ thao tác [S128][S125]. Hướng dẫn thuần; phân loại 10 lỗi nhập gần nhất trong FEEDBACK trước khi thêm xác nhận.
3. **Tần suất quyết định chi phí.** Thứ gì người dùng gặp hàng trăm lần mỗi ngày phải nhanh và im lặng: không chuyển động, không xác nhận, không toast [S132][S94][S122]. Kiểm: `UX-MOT-07`, `UX-ERP-06`.
4. **Mật độ là giá trị trên thời gian và không gian, không phải ít hay nhiều thứ.** Quét nhiều bản ghi thì dày; quyết định trên một bản ghi thì thoáng hơn [S123][S124][S138]. Kiểm: `UX-DEN-06`.
5. **Không bỏ trường nghiệp vụ để "gọn".** Mỗi tính năng thêm vào làm trải nghiệm xấu đi [S130], nhưng quy định lương bắt buộc thêm trường; gom nhóm, tiết lộ theo lớp, suy ra được thì đừng hỏi [S127]. Hướng dẫn thuần; phép thử: với từng trường, "bỏ đi thì có ai làm sai không".
6. **Trạng thái nói thật.** Không hiện "đã lưu" trước khi server nhận, không hiện dữ liệu cũ như dữ liệu mới, không ẩn nút vì lý do tạm thời [S131][S43][S62]. Kiểm: `UX-FBK-05`, `UX-TBL-09`, `UX-BTN-06`.
7. **Lỗi phải ở nơi sửa được và không tự biến mất.** Toast tự tắt nên chỉ dùng cho xác nhận [S62][S63][S98]. Kiểm: `UX-FBK-04`, `UX-FRM-02`, `UX-FRM-03`.
8. **Nhất quán hành vi, không đồng nhất hình thức.** Cùng nghĩa thì cùng hành vi và cùng chữ; lệch được nếu ghi lý do [S137]. Kiểm: `UX-BTN-02`, `UX-BTN-03`, `UX-OVL-07`.
9. **Bàn phím là đường chính.** Tác vụ chính xong không cần chuột, focus luôn thấy và không bị che [S125][S96]. Kiểm: `UX-ERP-06`, `UX-A11Y-04`, `UX-OVL-05`.
10. **Primitive lo phần tiếp cận, không lo quyết định.** Radix/shadcn cho sẵn focus, bàn phím, ARIA nhưng không chọn hộ dialog hay trang, toast hay alert [S134][S135]. Cách dùng primitive xem skill `frontend-development`.

## Lăng kính chuyên gia: dùng khi gặp quyết định chưa có cây
Mỗi dòng: luận điểm, đánh đổi họ chọn, ai ngược họ, áp vào Cogain.
| Người | Luận điểm và đánh đổi | Ngược với | Cogain |
| --- | --- | --- | --- |
| Don Norman [S128] | Lỗi người dùng là lỗi thiết kế; trượt và nhầm cần cách chống khác nhau | Spool nhấn ý định, Norman nhấn ràng buộc tiến độ | Đúng; không thêm confirm cho lỗi trượt |
| Jakob Nielsen [S125][S01][S08] | Phòng lỗi hơn sửa lỗi; tối giản; 0.1/1/10 giây; confirm chỉ cho việc hiếm | Kaplan: ứng dụng phức tạp cần mật độ [S124]; Raskin: confirm bị bấm theo thói quen [S122] | Sửa: giữ phòng lỗi và ngưỡng thời gian, bỏ "tối giản" khi hiểu là bớt cột |
| Jared Spool [S129][S130] | Thiết kế là thể hiện ý định; thêm tính năng làm trải nghiệm mục rữa | Yêu cầu pháp lý buộc thêm trường | Sửa: giữ ý định một câu cho mỗi màn, thay "cắt tính năng" bằng "gom và ẩn theo ngữ cảnh" |
| Luke Wroblewski [S126][S127] | Kiểm sau khi rời trường, cho trường dễ sai; hỏi ít hơn trước khi kiểm nhiều hơn | GOV.UK không kiểm khi rời trường [S52] | Sửa: mặc định kiểm khi Lưu, kiểm khi rời trường chỉ cho trường định dạng chặt; số liệu n = 22 |
| GOV.UK [S52][S137] | Làm việc khó để cái đơn giản dùng được; nhất quán không phải áo khuôn | Wroblewski về thời điểm kiểm | Đúng cho form; lệch có lý do được ghi lại |
| Alla Kholmatova [S136] | 3-5 nguyên tắc có thứ tự và ví dụ; không giải thích được phần tử thì bỏ | Carbon cho người dùng chọn mật độ [S138] | Đúng về thứ tự ưu tiên; sai nếu cắt lựa chọn mật độ của power user |
| Carbon [S40][S43][S121][S138] | Ẩn khi thiếu quyền, khóa khi thiếu điều kiện; toggle chỉ khi đảo được; nhiều cỡ hàng bảng | Silver cấm khóa nút [S97] | Đúng; khóa phải có lý do và focus được |
| GitLab Pajamas [S62][S63] | Mặc định lưu thủ công; lỗi thuộc alert, không toast; phản hồi lạc quan cho việc rủi ro thấp | Emil làm toast tốt hơn thay vì bỏ [S133] | Đúng; lạc quan không áp cho tiền, lương |
| Atlassian [S66] | Sửa tại chỗ ngoài form, lưu khi rời ô | GOV.UK, Pajamas lưu tường minh | Sai cho ô tiền; đúng cho ghi chú |
| Aza Raskin [S122] | Đừng cảnh báo khi ý bạn là hoàn tác | Nielsen giữ confirm [S08] | Sửa: hoàn tác cho việc thường, confirm cho việc không đảo lại được |
| Adam Silver [S97][S98] | Đừng khóa nút Lưu; toast nên bỏ | Carbon, Emil | Đúng cho form; giữ toast chỉ cho xác nhận |
| Rauno Freiberg, Emil Kowalski [S132][S94][S133] | Chuyển động lặp lần thứ một trăm là gánh nặng; tốt nhất đôi khi là không animate | Emil vẫn animate thứ hiếm gặp | Đúng; ERP là tần suất cao |
| Josh Comeau [S99] | Mặc định không chuyển động, chỉ bật khi người dùng không yêu cầu giảm | Cách tắt toàn cục bằng CSS | Đúng hướng; Cogain giữ opacity khi giảm |
| Matt Ström-Awn [S123] | Mật độ có bốn lớp: thị giác, thông tin, thiết kế, thời gian | Refactoring UI bắt đầu từ nhiều khoảng trắng [S100] | Đúng cho bảng; khoảng trắng chỉ cho màn quyết định |
| Radix, shadcn [S134][S135] | Primitive không style lo tiếp cận; code là của bạn để sửa | Design system tập trung (Brad Frost, chưa đọc được nguồn) | Cogain giữ một bản trong `@shared/ui`, không chép theo app |

Không lấy được nguồn gốc của Brad Frost, Nathan Curtis, Dan Mall, Polaris, bài nói Config/React Conf có transcript; chi tiết ở [SOURCES](SOURCES.md). Không rút nguyên tắc nào từ họ.

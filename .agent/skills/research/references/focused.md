# Nghiên cứu FOCUSED

Dùng `FOCUSED` cho một quyết định kỹ thuật cục bộ có thể được hỗ trợ bằng tối đa 3 câu hỏi ảnh hưởng đến lựa chọn. Một Researcher phụ trách việc tìm hiểu và có thể mở rộng kiểm tra khi phát hiện chuỗi phụ thuộc ngoài dự kiến, nhưng không tự tạo agent con.

## Chốt câu hỏi & Điều kiện tự nâng cấp lên `DEEP`

Main nêu quyết định cần hỗ trợ, dữ kiện đã biết, ràng buộc, nội dung cần loại trừ và dạng kết quả mong muốn.
**Tự động báo Main nâng cấp lên `DEEP` (2 Pha có `Gap-Auditor`)** nếu trong lúc điều tra phát hiện bất kỳ dấu hiệu nào sau đây:
- Luồng chạm giao dịch phân tán, bù trừ liên dịch vụ (`Saga`, `CompensationScope`, `RevertToken`), hoặc `AggregateShape`/`Snapshot` đa tầng;
- Có `> 3` phân hệ hoặc caller phụ thuộc lẫn nhau;
- Câu hỏi thực chất đòi hỏi kiểm kê toàn diện thay vì chọn 1 phương án cục bộ.

## Quy tắc về nguồn & Chống cắt cụt dữ liệu

- Một Researcher sở hữu việc tìm hiểu từ đầu đến cuối; tổng cộng mở tối đa **12 nguồn liên quan** (file nguồn + tài liệu chính thức) tính gộp cho quyết định này.
- Ưu tiên mã nguồn sống (`lsp`, thân hàm thực tế), tài liệu chính thức đúng phiên bản (`context7`), cảnh báo và báo cáo hậu kiểm trực tiếp.
- Khi lệnh tìm kiếm trả về `truncated`, bắt buộc đọc tiếp tệp đầu ra đầy đủ hoặc lọc hẹp lại để kiểm chứng trọn vẹn trước khi kết luận.

## Ghi chú và điểm dừng

Ghi ngắn gọn nhận định, phát hiện, nguồn trực tiếp (`tệp:dòng` hoặc URL), loại bằng chứng (`fact`, `reported-experience`, `inference`, `open-question`), mức độ chắc chắn và giới hạn.

Dừng khi có đủ bằng chứng chắc chắn để Main quyết định hoặc khi hết ngân sách. Nếu bằng chứng mâu thuẫn, còn thiếu hoặc đã vượt ranh giới `FOCUSED`, nêu rõ giới hạn và đề xuất nâng cấp lên `DEEP` thay vì tự bịa kết luận. Main quyết định; Researcher chỉ trả kết quả trong chat, không tự lưu artifact.

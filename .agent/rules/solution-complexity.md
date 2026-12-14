---
trigger: model_decision
description: "Khi chọn giải pháp, sửa nguyên nhân gốc, thêm hoặc bỏ cơ chế, quyết định tách, gộp, chia sẻ, tối ưu hay phản biện thiết kế."
---

# SOLUTION-COMPLEXITY.MD - Độ Phức Tạp Tương Xứng

Chọn phương án đơn giản nhất đáp ứng đầy đủ yêu cầu, bảo toàn bất biến và giảm tổng chi phí nhận thức, chi phí thay đổi và rủi ro vận hành toàn hệ thống.

## 1. Xác định bài toán & Thứ tự Eliminate -> Reuse -> Replace
- Tách yêu cầu bắt buộc khỏi cách làm đang gợi ý; theo dấu luồng thực thi, nguồn dữ liệu và mọi bên chịu ảnh hưởng bằng mã nguồn thật.
- Trước khi thêm bất kỳ cơ chế mới nào, hỏi theo đúng thứ tự:
  1. **Eliminate**: Có thể bỏ công việc thừa, trạng thái lưu trùng, nhánh chết hoặc lớp chuyển tiếp đã mất giá trị không?
  2. **Reuse**: Ngôn ngữ, thư viện chuẩn, `BaseService`/`AggregateShape`/`@shared` đã giải quyết đúng bất biến chưa? Chỉ tái dùng khi hợp đồng khớp, không ép tái dùng bằng chuỗi cờ ngoại lệ.
  3. **Replace**: Nếu cách cũ gây nợ (sửa 1 chỗ phải chạm nhiều nơi, tải dữ liệu thừa, bất biến vỡ), đề xuất thay thế đơn giản hơn kèm đường chuyển đổi/xóa cái cũ; cấm đẻ kiến trúc song song vô thời hạn.
- Với mọi cơ chế đề xuất thêm, áp **phép thử cắt bỏ**: *nếu bỏ cơ chế này, bằng chứng nào cho thấy yêu cầu hoặc bất biến bị phá vỡ?* Không trả lời được thì bỏ.

## 2. Ranh giới mô-đun & Trạng thái
- Giữ gần nhau phần luôn đọc/sửa cùng nhau; không tách tệp/hàm vỏ mỏng hình thức chỉ vì ngưỡng số dòng.
- Chỉ tách khi: (1) tái sử dụng cùng ý nghĩa và cùng lý do thay đổi, (2) cô lập phạm vi render/đóng gói/I/O, (3) bảo vệ bất biến độc lập, hoặc (4) gỡ tệp trộn nhiều trục thay đổi độc lập.
- Biểu diễn bằng kiểu dữ liệu/lớp nền sao cho trạng thái bất hợp lệ không thể hình thành thay vì thêm cờ rời rạc và nhánh vá hậu quả.
- Xác thực và chuẩn hóa tại ranh giới tin cậy; bên trong tận dụng bất biến đã xác lập; không nuốt lỗi hay bịa giá trị mặc định biến thất bại thành thành công giả.

## 3. Khả nghịch & Phép thử bác bỏ 2 chiều
- Làm chặt từ đầu với quyết định khó đảo ngược (schema, public contract, phân quyền, bất biến đồng thời/giao dịch); giữ phẳng và dễ xóa với chi tiết nội bộ.
- Bác bỏ giải pháp nếu có phương án đơn giản hơn giữ đủ bảo đảm, hoặc lợi ích chỉ dựa trên nhu cầu giả định; đồng thời bác bỏ phương án ngắn hơn nếu nó che lỗi, làm mất bất biến an toàn/bù trừ/truy vết hoặc đẩy độ phức tạp sang bên gọi.
- Khi các phương án cùng đúng và an toàn, chọn phương án ít nguồn sự thật trùng, ít phụ thuộc và ít nơi phải sửa đồng thời nhất. Mọi ngưỡng số dòng/số tệp chỉ là tín hiệu rà soát, không phải luật cấm tuyệt đối.

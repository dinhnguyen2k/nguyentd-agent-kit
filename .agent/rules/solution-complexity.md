---
trigger: model_decision
description: "Khi chọn giải pháp, sửa nguyên nhân gốc, thêm hoặc bỏ cơ chế, quyết định tách, gộp, chia sẻ, tối ưu hay phản biện thiết kế."
---

# SOLUTION-COMPLEXITY.MD - Độ Phức Tạp Tương Xứng

Chọn giải pháp đơn giản nhất đáp ứng đầy đủ yêu cầu hiện tại.
Mục tiêu là giảm tổng chi phí nhận thức, chi phí thay đổi và rủi ro vận hành của toàn hệ thống, không chỉ làm ngắn đoạn mã đang sửa.
Cả vẽ thừa cơ chế lẫn thiếu cấu trúc bảo vệ đều làm hệ thống khó hiểu, khó sửa và dễ sinh lỗi.

## 1. Hiểu đúng bài toán trước khi chọn cách làm
- Xác định kết quả cần đạt, hợp đồng phải giữ, bất biến và giới hạn thực tế.
  Phân biệt rõ yêu cầu bắt buộc với cách làm đang được gợi ý; nếu bản giao việc chỉ định cách làm dư thừa so với năng lực sẵn có, phản biện một nhịp kèm bằng chứng trước khi triển khai.
- Theo dấu luồng thực thi thật, nguồn dữ liệu, nơi sở hữu quyết định và mọi bên chịu ảnh hưởng; không suy đoán chỉ từ tên gọi hay tài liệu cũ.
- Với lỗi, tìm nguyên nhân gốc khiến hành vi sai có thể xảy ra và sửa tại nơi sở hữu nguyên nhân cùng các bên liên quan, thay vì vá riêng biểu hiện để giữ bản sửa nhỏ.

## 2. Xóa và tận dụng trước khi thêm mới
- Trước khi thêm cơ chế mới, kiểm tra xem có thể bỏ công việc thừa, trạng thái dẫn xuất lưu trùng, nhánh không còn dùng hoặc lớp trung gian đã mất giá trị hay không.
- Khảo sát năng lực có sẵn của ngôn ngữ, thư viện chuẩn, nền tảng và hệ thống hiện hữu trước khi tự viết; chỉ dùng lại khi hợp đồng, bất biến và chi phí tích hợp thực sự phù hợp.
- Không dựng sẵn điểm mở rộng, cờ cấu hình hay tầng trừu tượng cho biến thể giả định chưa tồn tại.
  Ngược lại, không ép dùng lại một cơ chế sẵn có nếu việc đó buộc bài toán đơn giản phải gánh thêm phụ thuộc hoặc chuỗi cờ ngoại lệ.

## 3. Chọn ranh giới theo bản chất thay đổi
- Tách đơn vị mới khi nó tạo trách nhiệm rõ, che giấu được tri thức phức tạp sau giao diện đơn giản, bảo vệ bất biến độc lập, tạo ranh giới kiểm thử sạch, hoặc cô lập chi phí thực thi (phạm vi render, đồ thị đóng gói, ranh giới I/O).
  Một nơi gọi duy nhất vẫn có thể đủ lý do hợp lệ.
- Giữ gần nhau những phần luôn cần đọc và thay đổi cùng nhau.
  Không tách từng bước tuần tự thành nhiều tệp hoặc hàm vỏ mỏng chỉ vì có thể đặt tên cho từng bước.
- Chia sẻ khi các bên cùng ý nghĩa nghiệp vụ, cùng bất biến và cùng lý do thay đổi.
  Giữ riêng phần chỉ giống nhau ngẫu nhiên về cú pháp; tránh hợp nhất bằng nhiều cờ điều kiện (riêng bất biến tiền tệ, bảo mật và phân quyền luôn giữ một nguồn chân lý duy nhất ở dạng hàm thuần).
- Chất vấn mọi lớp chỉ chuyển tiếp hoặc buộc bên gọi vẫn phải hiểu hết chi tiết bên dưới; chỉ giữ nếu nó thực sự bảo vệ hợp đồng, chuyển đổi ngữ nghĩa hoặc cô lập phụ thuộc bất ổn.
- Nếu một tệp hay hàm trộn nhiều trục thay đổi độc lập, gây sửa lan rộng hoặc buộc người đọc nạp quá nhiều ngữ cảnh cùng lúc, hãy xem xét phân rã theo miền trách nhiệm thay vì tiếp tục dồn mã.

## 4. Kiểm soát trạng thái, ranh giới tin cậy và thất bại
- Giảm số nguồn sự thật và tổ hợp trạng thái; ưu tiên biểu diễn bằng kiểu dữ liệu sao cho trạng thái bất hợp lệ không thể hình thành thay vì thêm cờ rời rạc và nhánh vá hậu quả.
- Xác thực và chuẩn hóa dữ liệu tại ranh giới tin cậy (đầu vào ngoài, dữ liệu cũ, mạng, đồng thời).
  Bên trong ranh giới đã bảo đảm, tận dụng bất biến đã xác lập và chỉ kiểm tra lại khi bảo đảm đó có thể mất hiệu lực.
- Trước mỗi nhánh phòng vệ, trả lời rõ: trạng thái này xuất hiện qua đường nào, hậu quả ra sao và tầng nào chịu trách nhiệm xử lý.
  Không thêm nhánh xử lý cho tình huống không có căn cứ, không nuốt lỗi và không tự bịa giá trị mặc định để biến thất bại thành thành công giả.
- Không cắt bỏ cơ chế thiết yếu cho an toàn, phân quyền, toàn vẹn dữ liệu, giao dịch, bù trừ, chống trùng lặp, khả năng truy vết hay khả năng tiếp cận chỉ để mã ngắn hơn.

## 5. Định giá cơ chế mới theo độ khả nghịch
- Đầu tư thiết kế tương xứng với chi phí đảo ngược: quyết định khó đảo ngược (lược đồ lưu trữ, hợp đồng công khai, mô hình phân quyền, bất biến trạng thái và đồng thời) phải làm chặt từ đầu; chi tiết nội bộ dễ đổi giữ phẳng, cụ thể và dễ xóa.
- Với mọi cơ chế đề xuất thêm, nêu rõ vấn đề hiện tại nó giải quyết và điều gì hỏng nếu bỏ nó, rồi cân đối với số khái niệm, phụ thuộc, trạng thái và nghĩa vụ bảo trì phát sinh.
- Tối ưu theo giới hạn thực, cơ chế chi phí rõ hoặc bằng chứng đo được; không đánh đổi tính đúng và sự rõ ràng cho tối ưu giả định.
- Tôn trọng ranh giới kiến trúc còn giá trị của hệ thống hiện hữu, nhưng không sao chép tiền lệ sai chỉ để giống xung quanh.

## 6. Phép thử bác bỏ 2 chiều & Nguyên tắc chống siết quá tay
- Bác bỏ giải pháp nếu có phương án đơn giản hơn giữ đủ hành vi và bảo đảm hiện tại, hoặc nếu lợi ích chỉ dựa trên nhu cầu giả định.
- Bác bỏ cả phương án ngắn hơn nếu nó che giấu lỗi, làm mất bất biến, tăng liên đới, dồn nhiều trách nhiệm độc lập hoặc đẩy độ phức tạp ngược sang bên gọi.
- Khi các phương án tương đương về tính đúng và độ an toàn, chọn phương án ít tri thức phải nhớ, ít phụ thuộc và ít điểm phải sửa đồng thời hơn.
- Mọi ngưỡng định lượng (số dòng, số tệp, số nơi sử dụng, số trạng thái cục bộ) chỉ là tín hiệu gợi ý để rà soát, không phải luật cấm tuyệt đối; bằng chứng về tính đúng đắn, cô lập thực thi hoặc ranh giới thay đổi độc lập luôn thắng con số hình thức.

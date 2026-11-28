# Cây quyết định thiết kế theo nhiệm vụ

Các câu hỏi dưới đây là khung thu thập bằng chứng cho màn mới và redesign, không phải form phải hỏi lại người dùng. Trả lời từ yêu cầu, source, dữ liệu, flow và nghiên cứu phù hợp; chỉ hỏi khi còn thiếu quyết định quan trọng không thể tìm được trong dự án.

## Brief nhiệm vụ

Trước khi chọn hướng thiết kế, làm rõ bảy điểm nghiệp vụ:

1. **Người dùng:** những vai trò nào thực hiện hoặc nhận kết quả của tác vụ?
2. **Công việc:** người dùng cần làm gì và kết quả nghiệp vụ mong muốn là gì?
3. **Tần suất và khối lượng:** tác vụ xảy ra thường xuyên hay hiếm, số lượng mục và số người dùng cùng lúc ra sao?
4. **Trình tự và gián đoạn:** các bước, phụ thuộc và quyết định nào diễn ra; khi bị gián đoạn, người dùng cần tiếp tục từ đâu và dữ liệu nào phải còn nguyên?
5. **Dữ liệu để quyết định:** thông tin nào cần xem, so sánh đồng thời hoặc giữ trong ngữ cảnh khi hoàn tất tác vụ?
6. **Hậu quả sai sót:** điều gì xảy ra nếu người dùng chọn, nhập, lưu hoặc hiểu sai; cách phát hiện, sửa và khôi phục ra sao?
7. **Bối cảnh sử dụng:** người dùng làm việc ở đâu, trên thiết bị nào và dưới điều kiện mạng/không gian/thời gian nào?

Ghi riêng các tiêu chí thành công và ràng buộc về quyền, nghiệp vụ, dữ liệu, thiết bị hỗ trợ, accessibility, thương hiệu, phạm vi và ngân sách triển khai; chúng bổ sung cho brief chứ không thay bảy điểm nghiệp vụ.

Phân biệt Explore và Operate: Explore là phương pháp tìm hiểu nhu cầu, quan sát luồng và kiểm tra giả thuyết; dùng cho redesign cũng như sản phẩm mới. Operate là mục tiêu dùng sản phẩm để hoàn tất tác vụ, không phủ định việc khám phá. Chọn bố cục theo hoạt động và dữ liệu, không gán màn vào nhãn để quyết định thay cho brief.

## Chọn hướng thiết kế

- Bắt đầu từ nhiệm vụ, flow và bằng chứng hiện tại; xem UI cũ là baseline để hiểu hành vi và ràng buộc, không là tiêu chuẩn tuyệt đối.
- Nếu nhiều hướng chỉ khác cách trình bày mà cùng workflow, chọn hướng tương thích theme, primitive và tác vụ; không dựng so sánh hình thức.
- Chỉ so sánh hai workflow khi quyết định quan trọng còn mở và tạo khác biệt quan sát được về bước làm, khả năng sai, thông tin cần giữ, quyền hoặc chi phí vận hành. Nêu giả định, lợi/hại và bằng chứng có thể phân định.
- Hỏi người dùng lựa chọn còn mở chỉ khi nguồn hiện có không giải đáp được và hệ quả ảnh hưởng đáng kể sản phẩm. Không hỏi sở thích màu sắc, loại menu, font hay hiệu ứng theo mẫu.
- Kế thừa theme của app đích; chọn màu theo vai trò/ngữ nghĩa và tương phản. Không tạo palette theo nhóm tuổi, phân khúc nhân khẩu hay cảm xúc suy đoán.
- Với yêu cầu redesign hoặc nâng cấp/tối ưu UX, đặt câu hỏi nghiên cứu bên ngoài gắn với lựa chọn quan trọng, tìm nguồn trực tiếp và ghi điều kiện áp dụng, giới hạn, bằng chứng nội bộ và phản chứng. Nguồn ngoài bổ sung, không thay nghiên cứu người dùng Cogain.
- Dùng heuristic làm giả thuyết cần kiểm tra, không làm tiêu chuẩn pass/fail nếu chưa có bằng chứng trên tác vụ, người dùng và bối cảnh cụ thể. Sửa UI cục bộ không cần ceremony nghiên cứu.

## Bố cục như giả thuyết

Danh sách, master/detail, form, báo cáo, dashboard, wizard hay settings là các phương án tổ chức, không phải phân loại nghiệp vụ cố định. Đối chiếu với route/exemplar đã xác minh trong `.agent/contracts/archetype-exemplars.json`; nếu không có mẫu phù hợp, nêu rõ đó là hướng đề xuất, không phải chuẩn hiện hữu.

Chọn danh sách/bảng khi người dùng cần quét, lọc, so sánh hoặc thao tác nhiều mục; dùng chi tiết kèm danh sách khi cần giữ ngữ cảnh chọn và thông tin chi tiết cùng lúc. Chọn form theo quan hệ dữ liệu, độ dài và nhu cầu giữ ngữ cảnh; chỉ chia bước tuần tự khi có thứ tự/phụ thuộc có ý nghĩa. Dashboard bắt đầu từ câu hỏi/quyết định và độ mới dữ liệu, không từ biểu đồ. Settings nhóm theo mục đích và giải thích trạng thái áp dụng/khôi phục.

Responsive, thứ tự đọc, vùng cuộn, keyboard/focus, reduced motion và trạng thái dữ liệu phải bám flow thực tế. Source có thể xác nhận cấu trúc và token, không tự chứng minh giao diện render đạt các tiêu chí này.

## Reference theo nhu cầu

- Màu sắc và tương phản: [color-system.md](color-system.md), cùng theme app đích.
- Kiểu chữ: [typography-system.md](typography-system.md).
- Chuyển động: [animation-guide.md](animation-guide.md); [motion-graphics.md](motion-graphics.md) chỉ khi yêu cầu chuyển động phong phú.
- Hiệu ứng: [visual-effects.md](visual-effects.md).
- Hành vi/ma sát quyết định: [ux-psychology.md](ux-psychology.md).
- Nghiên cứu tác vụ doanh nghiệp: [enterprise-ux-research.md](enterprise-ux-research.md).

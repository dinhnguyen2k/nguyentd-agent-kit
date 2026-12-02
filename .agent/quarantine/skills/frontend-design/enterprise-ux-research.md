# Nghiên cứu UX doanh nghiệp: nguồn, điều kiện và phản chứng

Dùng tài liệu này khi một lựa chọn UX cụ thể cần thêm bằng chứng bên ngoài. Bắt đầu từ câu hỏi tác vụ và source sản phẩm; không biến tổng hợp này thành checklist bắt buộc, đánh giá chất lượng UI, hoặc thay nghiên cứu người dùng thực tế.

## Cách dùng

Với mỗi nguồn được dùng, ghi kết luận liên quan, điều kiện áp dụng, giới hạn chuyển thể và quan sát nào có thể bác bỏ kết luận trong bối cảnh Cogain. Ưu tiên kiểm tra trên luồng/số liệu thực tế; không gọi benchmark, heuristic hoặc khuyến nghị vendor là bằng chứng người dùng của Cogain.

Chỉ trình bày hai phương án khi quyết định workflow còn mở và mỗi phương án dẫn tới hành vi khác có ý nghĩa. So sánh nhiệm vụ, thông tin cần thiết, chi phí sai sót, giữ ngữ cảnh, trạng thái lỗi/khôi phục và hệ quả vận hành. Nếu một lựa chọn đã được chốt bởi source hoặc yêu cầu, không dựng phương án giả để hỏi lại.

## Nguồn tham khảo

| Nguồn | Dùng khi | Điều kiện và giới hạn | Dấu hiệu phản chứng cần kiểm |
|---|---|---|---|
| [SAP Fiori - When to use which floorplan](https://www.sap.com/design-system/fiori-design-web/v1-142/page-types/floorplans/when-to-use-which-floorplan) | Cần phân biệt loại trang theo công việc và mật độ thao tác trong ứng dụng doanh nghiệp. | Đây là hệ sinh thái và quy ước SAP; dùng câu hỏi chọn mẫu, không bê nguyên floorplan hoặc thuật ngữ SAP. | Người dùng cần tác vụ phối hợp hoặc giữ ngữ cảnh mà floorplan không hỗ trợ; cấu trúc dữ liệu, quyền hoặc workflow Cogain khác giả định của mẫu. |
| [Carbon - Data table guidelines](https://www.carbondesignsystem.com/building-blocks/core/components/data-table/guidelines) | Bảng có nhiều cột, lựa chọn dòng, sắp xếp, phân trang hoặc cần cân bằng density và khả năng quét. | Carbon hướng dẫn component/hệ thống riêng; Cogain dùng `CustomTable`, theme và hành vi hiện có. Khuyến nghị về density/phân trang cần đối chiếu số lượng và tác vụ thật. | Người dùng không so sánh bản ghi theo hàng/cột; thao tác quan trọng cần ngữ cảnh khác; bảng làm tăng lỗi hoặc che mất thông tin thiết yếu. |
| [Atlassian - Inline edit usage](https://atlassian.design/components/inline-edit/usage) | Cân nhắc sửa trực tiếp tại chỗ so với form/modal/trang riêng. | Inline edit hợp trường hợp đơn giản, dễ nhận biết và có phản hồi rõ; hướng dẫn Atlassian không thay validation, quyền hay lifecycle Cogain. | Sửa nhiều trường có phụ thuộc/validation, khó nhận biết trạng thái lưu, có nguy cơ mất dữ liệu hoặc cần review/xác nhận tập trung. |
| [NN/g - Complex Application Design](https://www.nngroup.com/articles/complex-application-design/) | Hệ thống có nhiều vai trò, chức năng, dữ liệu hoặc workflow liên kết; cần giảm độ phức tạp mà không xóa năng lực cần thiết. | Nguyên tắc tổ chức thông tin cần kiểm trong ngữ cảnh và người dùng cụ thể; không mặc định thu gọn/ẩn chức năng hoặc thay đổi phân quyền. | Người dùng thường xuyên cần chuyển tác vụ, phân nhóm hiện tại làm chậm/che chức năng hoặc mental model thực tế không khớp cách nhóm đề xuất. |
| [GOV.UK - Error summary](https://design-system.service.gov.uk/components/error-summary/) | Form có nhiều lỗi cần điều hướng, liên kết tới trường và trình bày lỗi dễ nhận biết. | Mẫu GOV.UK và quy tắc dịch vụ công là tham khảo; cần phù hợp primitive, validation và ngôn ngữ Cogain. | Người dùng vẫn bỏ sót lỗi, liên kết không dẫn đúng trường/focus, hoặc lỗi phía máy chủ cần cách xử lý khác với lỗi nhập liệu. |
| [GOV.UK - Usability benchmarking](https://www.gov.uk/service-manual/measuring-success/usability-benchmarking-a-website-or-whole-service) | Cần đánh giá thay đổi bằng tác vụ/thước đo trước-sau hoặc kiểm tra khả năng hoàn thành. | Benchmark cần tác vụ, người tham gia và cách đo phù hợp; hướng dẫn không chứng minh cải thiện nếu chưa thu dữ liệu, không áp một ngưỡng chung cho mọi sản phẩm. | Tỷ lệ hoàn thành, thời gian hoặc lỗi không cải thiện; nhóm người dùng, điều kiện test hay tác vụ không đại diện. |
| [WCAG 2.2 - Target Size (Minimum)](https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html) | Đánh giá kích thước mục tiêu thao tác và tiêu chí tương ứng của WCAG 2.2. | Đọc tiêu chí chính thức cùng ngoại lệ, khoảng cách, mức tuân thủ và loại control; không suy ra vi phạm chỉ từ heuristic hoặc source CSS. | Kích thước/spacing thực tế, ngoại lệ áp dụng, cách vận hành trên thiết bị hoặc kết quả đo render thay đổi kết luận. |

## Gói so sánh quyết định workflow

Khi quyết định còn mở, viết ngắn gọn:

- **Tác vụ và người dùng:** ai làm gì, trong bối cảnh nào?
- **Hướng A / hướng B:** mô tả bước thao tác và nơi giữ ngữ cảnh, không chỉ tên bố cục.
- **Khác biệt quan sát được:** số bước, chuyển màn, lỗi có thể xảy ra, cách sửa/khôi phục và dữ liệu cần so sánh.
- **Bằng chứng:** nguồn ngoài nào gợi ý, điều kiện áp dụng, dữ liệu/source nội bộ liên quan.
- **Phản chứng:** quan sát nào cho thấy hướng này sai hoặc không có lợi?
- **Quyết định:** chọn theo mục tiêu và bằng chứng; hỏi người dùng chỉ khi thiếu thông tin quan trọng không thể suy từ source hoặc nghiên cứu.

---
name: frontend-design
description: Develops a context-specific visual direction and interaction design for web UI. Use for explicit UI/UX design or substantial visual redesign; not for routine frontend implementation.
metadata:
  category: design
  version: 5.0.0
  layer: master-skill
---

# Frontend Design

Thiết kế màn mới và redesign dựa trên mục tiêu tác vụ, giới hạn sản phẩm và giao diện hiện hữu; không áp checklist phong cách phổ quát.

## Router

1. Xác định phạm vi: màn mới, redesign, chuẩn hóa một phần hay sửa cục bộ. Với redesign, xem UI hiện hành là bằng chứng và baseline, không phải khuôn bắt buộc.
2. Chốt brief theo [bảy điểm nhiệm vụ](decision-trees.md#brief-nhiệm-vụ), rồi đọc route/source, flow liền kề, component dùng chung và theme của app đích.
3. Với redesign hoặc yêu cầu nâng cấp/tối ưu UX, xác định câu hỏi nghiên cứu ngoài cho các quyết định quan trọng, rồi đối chiếu nguồn, điều kiện áp dụng, giới hạn và phản chứng trong [reference nghiên cứu](enterprise-ux-research.md). Với sửa UI cục bộ, không cần ceremony nghiên cứu.
4. Chỉ mở reference cần cho câu hỏi còn lại: [cây quyết định](decision-trees.md), [chuyển động](motion-graphics.md), [hiệu ứng](visual-effects.md).
5. Ghi rõ các lựa chọn ảnh hưởng đáng kể đến tác vụ. So sánh hai workflow khác nhau chỉ khi quyết định còn mở và hệ quả của chúng khác nhau; không ép người dùng chọn sở thích không ảnh hưởng kết quả.

Explore là cách tìm hiểu và kiểm tra vấn đề, có thể áp dụng cho màn mới lẫn redesign. Operate mô tả mục tiêu sử dụng trong sản phẩm, không phải đối cực của Explore.

## Brief và hợp đồng thiết kế

Trước khi triển khai, chốt các quyết định thực sự ảnh hưởng đến công việc: phân cấp nội dung và hành động chính phục vụ tiện ích người dùng; khóa semantic color tokens của app đích (`inspect_app_palette` hoặc CLI `bash .agent/scripts/cogain-fast.sh ui palette <app>`) và tính ngân sách chiều ngang (`calculate_viewport_budget` hoặc `bash .agent/scripts/cogain-fast.sh ui budget`); tái sử dụng primitive `@shared` an toàn (`cogain-fast ui primitives`); kiểm tra TSX tĩnh (`cogain-fast ui-audit <files...>`); trạng thái `loading/fetching/empty/error/locked`; accessibility. Màn hình cũ chỉ là bằng chứng hiện trạng, không bắt buộc sao chép bố cục nếu thiết kế mới giúp giảm thao tác và rõ ràng hơn. Không yêu cầu nghi thức thiết kế cho sửa giao diện cục bộ.

## Ranh giới và xác minh

- Không tạo palette theo nhóm tuổi hoặc hỏi sở thích màu/chữ/bố cục theo mẫu. Kế thừa theme và primitive app; chỉ hỏi người dùng khi thiếu lựa chọn làm đổi đáng kể tác vụ, thương hiệu hoặc phạm vi.
- Không biến heuristic, tỷ lệ, xu hướng hoặc “premium” thành luật. Không thay UI library nếu chưa có quyết định migration.
- Không coi khác biệt so với màn cũ hoặc heuristic chưa được kiểm chứng là lỗi hỏng.
- Chọn nguồn dữ liệu kiểm tra theo môi trường và quyền đã cấp; không mặc định bắt mock hoặc seed. Không seed khi chưa có đích/môi trường được phép, và không tự ý tác động dữ liệu ngoài phạm vi kiểm thử.
- Không khẳng định accessibility, responsive hay chất lượng hình ảnh nếu chưa quan sát render tương ứng.
- Chỉ chạy kiểm tra theo `.agent/rules/frontend-fastcheck.md` khi người dùng yêu cầu rõ; nếu không, ghi `Validation: not run - not requested`.

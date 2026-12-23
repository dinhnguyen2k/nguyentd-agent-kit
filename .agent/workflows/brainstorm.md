---
name: brainstorm
description: Bí ý tưởng? Dùng cái này để AI khảo sát X-Ray và phản biện phương án thiết kế theo chuẩn Senior.
---

# /brainstorm - Khảo Sát & Phản Biện Phương Án Thiết Kế

$ARGUMENTS

Protocol chỉ đọc để đề xuất và phản biện phương án kiến trúc (`AI_RULES.md` §2 & §5 có ưu tiên cao nhất; không sửa mã sản phẩm trừ khi user duyệt triển khai).

## 1. Khảo Sát X-Ray Một Bước
- Chạy `cogain-lsp symbols <Query>` để tra định nghĩa và caller; `cogain-fast check --files <tệp đổi>` cho lỗi tĩnh `ast-ratchets`, `Split-Brain` và `Query Keys` của tệp đổi; nếu chạm UI bố cục mới ngoài 9 archetype (`archetype-exemplars.json`) hoặc tái thiết kế lớn, gọi `ui-designer` xuất `.planning/design/<feature>-ui-spec.md` (hoặc chạy thêm `cogain-fast ui-audit` và đọc `.agent/skills/frontend-development/references/ui-ux/README.md`). Màn chuẩn theo mẫu sẵn bỏ qua `ui-designer`.
- Chỉ gọi subagent `researcher` (theo `[skill:research]` `X-Ray Single-Wave`, `<= 4` lượt tool/shard) khi lát cắt `> 2,500` dòng; lát cắt nhỏ Main đọc song song trực tiếp.

## 2. Dựng 2-3 Phương Án Thực Sự Khác Biệt & Cổng 5 Câu Hỏi
Áp `.agent/rules/solution-complexity.md` (**Eliminate -> Reuse -> Replace**) và `.agent/rules/business.md` để dựng 2-3 phương án (A: Tối giản/Tái dùng nền tảng sẵn có; B: Thay thế cấu trúc xóa nợ gốc; C: Đột phá chuyển hóa nếu giảm được `>= 50%` độ phức tạp). Mỗi phương án bắt buộc trả lời gọn 1-2 dòng cho 5 câu:
1. **Vì sao chọn thiết kế này** thay vì phương án đơn giản hơn liền kề?
2. **Đánh đổi gì** (độ trễ, tính nhất quán, chi phí sửa caller, vận hành)?
3. **Kịch bản gãy cụ thể** (phản ví dụ / race / rollback / dữ liệu cũ)?
4. **Vận hành & Rollback** trên production ra sao?
5. **Tiến hóa**: có khóa đường mở rộng gần nhất đã biết không (cấm dựng generic layer cho nhu cầu giả định)?

## 3. Khuyến Nghị & Chuyển Giao
- Trình bày bảng so sánh gọn kèm dẫn chứng `file:line`, chốt **1 khuyến nghị tốt nhất** và hỏi user chọn phương án nào (không tự lưu artifact trừ khi user yêu cầu).
- Khi user chốt phương án và yêu cầu làm: chuyển thẳng sang thực thi (`fast`/`standard` hoặc `/orchestrate` theo độ rộng phạm vi).

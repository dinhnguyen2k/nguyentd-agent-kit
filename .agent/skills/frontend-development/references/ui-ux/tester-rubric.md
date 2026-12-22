# Chấm UI-UX bằng invariant

Dùng cho `tester` (nghiệm thu) và `reviewer` (review UI). Trục, trạng thái và cơ chế của từng ID nằm trong `.agent/contracts/ui-ux-invariants.json`.
Luật gốc: điểm trừ không có ID `UX-*` kèm số đo là ý kiến thẩm mỹ, ghi `Minor` và không chặn.

## Mức nghiêm trọng theo ID
| Mức | Khi nào |
| --- | --- |
| Blocker | Mất dữ liệu, ghi sai hoặc ghi trùng: `UX-FRM-03`, `UX-FRM-04`, `UX-FRM-12`, `UX-BTN-04`, `UX-TBL-09`, `UX-FBK-05`, `UX-TBL-06` |
| Major | hardFail của mọi ID khác có `status` là `has` hoặc `partial`, hoặc phép thử `needs` đã chạy tay và đỏ |
| Minor | signal của probe; hardFail của ID có ghi `[INFERENCE]` trong tệp tham chiếu |

## Trục chấm và ID nguồn điểm
Điểm 0-4 của mỗi trục: 4 khi mọi ID của trục đã chạy và xanh; trừ 1 cho mỗi Minor, 2 cho mỗi Major; Blocker đưa trục về 0.
Trục không chạy được ID nào ghi `not measured`, không cho điểm cảm tính.
| Trục | ID trong contract |
| --- | --- |
| P1 Thứ bậc và data-ink | trường `axis` chứa `P1` |
| P2 Gestalt và khoảng cách | `axis` chứa `P2` |
| P3 Mật độ và tiết lộ | `axis` chứa `P3` |
| P4 Độ quét bảng | `axis` chứa `P4` |
| P5 Kinh tế tương tác | `axis` chứa `P5`, bắt buộc có `UX-ERP-06` khi màn có kịch bản tác vụ |
| P6 Rỗng, tải, lỗi | `axis` chứa `P6` |
| P7 Nhất quán | `axis` chứa `P7` |
| T1-T5 của Phiếu 5 Trục | `axis` chứa `T1`..`T5` tương ứng |

Lệnh lấy danh sách ID theo trục: `jq -r '.invariants[] | select(.axis|index("P5")) | "\(.id) \(.status) \(.check)"' .agent/contracts/ui-ux-invariants.json`.

## Định dạng một điểm trừ
`[UX-ID] [som_id] số đo / ngưỡng -> tác động -> phép kiểm lại`, ví dụ: `[UX-TBL-04] [som 12] 5 nút trên dòng / tối đa 3 -> bấm nhầm Xóa cạnh Sửa -> high_row_action_density = 0`.
ID đạt ghi vào `rejected_hypotheses` để lần sau không chấm lại.

## Phần vẫn là nhận định
"Định hướng 3 giây" và PURE 1-2-3 giữ làm ghi chú, không cộng vào điểm trục và không tạo Blocker/Major.

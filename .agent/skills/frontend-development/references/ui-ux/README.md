# UI-UX Cogain: cách nghĩ, cây quyết định, invariant

Bộ này là nguồn duy nhất cho nguyên lý UI-UX của `frontend/**` (ERP/HR/lương, desktop 1280-1920px, người dùng nhập liệu hằng ngày).
Nó dạy cách quyết định, không dạy code: cách dùng `@shared/ui` (shadcn/Radix), form, query, effect nằm ở skill `frontend-development` và các skill con.
Mỗi mục `UX-*` là một invariant; cơ chế kiểm, trạng thái và trục chấm nằm trong `.agent/contracts/ui-ux-invariants.json`.
Nguồn `[Sxx]` tra trong [SOURCES](SOURCES.md); `[T0]` là sự kiện đọc từ mã repo; điều chưa đo được ghi `[INFERENCE]` và không được chặn merge.

## Nạp theo việc
| Việc đang làm | Đọc |
| --- | --- |
| Màn mới, tái thiết kế, phản biện thiết kế | [thinking](thinking.md) rồi [decisions](decisions.md) |
| Chọn trang/dialog, Lưu/tức thì, xác nhận/hoàn tác, ẩn/khóa, báo lỗi, chờ, mật độ, chuyển động | [decisions](decisions.md) |
| Sửa một thành phần cụ thể (bảng, form, nút, lớp nổi, tiếp cận) | [components](components.md) |
| Làm chuyển động, micro-interaction, pointer hoặc tiện ích UI trong `frontend/shared/{ui,components}/**` | [motion-craft](motion-craft.md) cùng [SOURCES](SOURCES.md) (`S140..S163`) |
| Chấm điểm UI (tester, reviewer) | [tester-rubric](tester-rubric.md) |
| Gặp quyết định chưa có cây | bảng "Lăng kính chuyên gia" trong [thinking](thinking.md) |

## Trước khi code màn mới hoặc tái thiết kế
Màn theo archetype có sẵn trong `.agent/contracts/archetype-exemplars.json` thì đi thẳng theo mẫu; còn lại chốt 5 dòng trước khi viết TSX:
1. Việc người dùng làm xong trong 10 giây, kèm chuỗi phím dự kiến (`UX-ERP-06` đo).
2. App đích và token semantic khai báo trong `frontend/<app>/src/index.css`.
3. Bề mặt, mô hình lưu, mức xác nhận theo cây 1-3 trong [decisions](decisions.md).
4. Một CTA chính mỗi vùng hành động (`UX-BTN-01`); control theo số lựa chọn (`UX-CBX-04`).
5. Trạng thái tải, rỗng, lỗi, quyền của từng vùng dữ liệu (`UX-FBK-01`).
Lệch khỏi một nhánh cây thì ghi một câu "đổi X lấy Y vì ưu tiên N" theo thứ tự ưu tiên trong [thinking](thinking.md).

## Sau khi sửa
- `cogain-fast ui-audit --strict --confirmed-only <tệp .tsx>`: 0 finding `confirmed:broken`.
- Khi được phép kiểm trình duyệt: `ui-probe.cjs` sạch hardFail; điểm trừ phải trích ID `UX-*` kèm số đo.
- Lỗi UX lặp lại ghi `cogain-fast feedback add --invariant UX-<AREA>-NN`; lần hai phải đổi `status` của invariant sang `has`.

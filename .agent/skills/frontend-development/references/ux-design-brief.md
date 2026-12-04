# UX Design Brief & Biện chứng Giao diện Doanh nghiệp

Tài liệu này là cổng thiết kế bắt buộc trước khi viết UI mới hoặc tái thiết kế màn hình nghiệp vụ trên `frontend/**`. Không viết TSX khi chưa chốt được 7 điểm dưới đây.

## 1. Bản tóm tắt 7 điểm trước khi code (`7-Point Task Brief`)

1. **Mục tiêu người dùng (`user_goal`)**: Người dùng vào màn hình này để hoàn thành nghiệp vụ gì đầu tiên trong 10 giây?
2. **App đích & Bảng màu (`app` & tokens)**: Xác định đúng 1 trong 7 app (`bizdoc`, `crm`, `erp`, `helpdesk`, `hrm`, `interactive`, `workflow`) bằng `ui-ux` MCP `inspect_app_palette` (hoặc `cogain-fast ui palette <app>`). Khóa token `--primary`, `--background`, `--foreground`, `--destructive`, `--border`, `--muted-foreground`.
3. **Archetype & Surface (`screen_archetype`, `layout`, `surface`)**: Đối chiếu `archetype-exemplars.json` và `cogain-screen-archetypes` trước khi chọn khung bố cục.
4. **Thứ bậc thông tin & CTA (`primary_actions <= 2`)**: Mỗi đầu trang hoặc hộp thoại chỉ giữ **1-2 hành động chính cùng cấp**. Các nút phụ gom vào nhóm phụ hoặc menu `...`.
5. **Control theo số lượng lựa chọn (`Control-vs-Cardinality`)**: Không dùng dropdown cho 2 lựa chọn ngắn; không tải dropdown phẳng cho danh mục lớn.
6. **Bốn trạng thái bắt buộc (`states`)**: Mô tả cụ thể cách xử lý `loading` (`QueryStateGate` / `CustomTable fetching`), `empty` (tiếng Việt kèm CTA), `error` (toast hoặc inline retry), và `permission` (ẩn/disabled theo quyền).
7. **Ngân sách tách module (`component_split`)**: Khai báo file nào giữ form, file nào giữ columns/mapper, file nào giữ dialog con nếu ước lượng vượt `450-500` dòng.

## 2. Bảng chọn Surface (`Surface-Fit Matrix`)

| Tình huống nghiệp vụ | Surface bắt buộc | Ngưỡng chặn |
| --- | --- | --- |
| Tạo/sửa danh mục gọn, xác nhận, đổi trạng thái nhanh | `Dialog` (`@shared/ui/dialog`, `DialogBody`) | Tối đa `<= 10-12` trường, không nhét bảng con phức tạp |
| Xem/sửa form trung bình cần giữ ngữ cảnh danh sách nền | `Sheet` (`@shared/ui/sheet`) | Rộng tối đa hợp lý, dùng `FormTabsSection` khi chia 2-3 nhóm |
| Chứng từ nhiều tab, bảng con CRUD, cấu hình trường/quy trình | Route Detail Page (`PageLayout` / `WorkItemDetailLayout`) | Tách file theo tab/section/dialog khi vượt ngưỡng 450-500 dòng (dưới 350 dòng giữ gọn cùng file theo §4) |
| Chọn dòng xem chi tiết ngay bên dưới mà giữ 100% bề rộng bảng | `MasterDetailLayout` | Chia dọc, không bóp bề ngang bảng chính |
| Báo cáo đa kỳ, chỉ số tổng hợp + bảng chi tiết | `ReportLayout` + `ReportPanel` | Không tự chế shell báo cáo riêng |

## 3. Bảng chọn Control theo số lượng phương án

| Số phương án / Đặc tính | Control chuẩn Cogain | Cấm dùng |
| --- | --- | --- |
| `2-5` nhãn ngắn cố định, đổi nhanh | `SwitchButton` (`@shared/ui/switch-button`) hoặc `RadioGroup` (`@shared/ui/radio-group`) | `@shared/ui/radio` cũ, `<select>` thô |
| `6-30` lựa chọn danh mục vừa, dữ liệu sẵn | `CustomSelect` (`@shared/components/custom/custom-select`, prop `onChangeValue`) | Truyền `onValueChange` (sai tên prop) |
| `> 30` bản ghi hoặc phân trang/tìm API | `LazyCombobox` (`@shared/components/lazy-combobox`, bắt buộc truyền `selectedOption` khi edit) | `@shared/components/async-combobox` (deprecated) |
| Nhập số, tiền tệ, số lượng | `NumericInput` (`@shared/ui/numeric-input`) + `tabular-nums` | `<input type="number">`, `font-mono` |

## 4. Ngân sách tách tệp (`Decomposition Budget`)

- **Dưới `350` dòng** cho 1 màn hình/dialog gắn kết: giữ gọn cùng tệp, không tách vụn vô nghĩa.
- **Trên `450-500` dòng**, hoặc `> 10 useState`, hoặc có dialog con/trình dựng công thức/columns dài: **bắt buộc tách** sub-component, pure mapper/schema và columns ra `_components/` hoặc `schema.ts`.
- **Cấm hàm lồng JSX tạo component** inside render (như `const SubRow = () => ...` trong thân cha) và **cấm interactive lồng interactive**.

## 5. Luật chống UI Slop & Microcopy tiếng Việt

- **Tỷ lệ khung sạch**: Tối đa **2 tầng hộp bo viền (`border + rounded`) lồng nhau**; không bọc card trong card lặp 3-4 lớp; không nhúng nhiều vùng cuộn dọc lồng nhau.
- **Màu sắc & typography**: Cấm `bg-blue-*`, `text-emerald-*`, `#hex`, `rgb()`, `oklch()` trong TSX màn hình app; cấm `bg-gradient-to-*`, `animate-bounce`, `shadow-2xl`; cấm `font-mono` ngoài `CodeWithCopy`. Font chuẩn toàn hệ thống là `--app-font-sans` (`Gilroy`).
- **Overlay**: `DialogContent` (mặc định `showCloseButton = true`) và `SheetContent` (luôn tự render nút đóng `X`) đã có nút đóng gốc; không tự vẽ thêm nút `X` thứ hai trong header.
- **Microcopy doanh nghiệp tiếng Việt**: Nhãn, placeholder, empty state, lỗi kiểm tra dùng tiếng Việt có dấu rõ nghĩa cho người vận hành; **cấm** đưa tên kỹ thuật schema/JSON/regex/flag (`camelCase`, `binding`, `fieldType`) vào nhãn hiển thị cho người dùng cuối.

## 6. 7 Nguồn tham chiếu chuẩn UX Doanh nghiệp

1. **Nielsen Norman Group (10 Heuristics & Enterprise Forms)**: Tối đa 1-2 CTA chính, feedback tức thì, phòng lỗi trước khi nhập sai.
2. **Carbon Design System (IBM Data Tables & Productivity)**: Bảng dữ liệu mật độ chuẩn, toolbar tách bạch nút hành động và filter.
3. **SAP Fiori Design Guidelines (Floorplans)**: Tách rạch ròi List Report, Object Page và Worklist thay vì nhồi hết vào một modal.
4. **Ant Design Enterprise Patterns (Dense B2B Data)**: Giữ dữ liệu cũ khi refetch (`fetching` overlay), nhãn ngắn gọn không thừa chữ.
5. **W3C WCAG 2.1 Level AA**: Tương phản chữ thường `>= 4.5:1`, chữ lớn `>= 3.0:1`, vùng bấm tối thiểu `24x24px`, không interactive lồng nhau.
6. **Radix UI Primitives Accessibility**: Focus trap, Esc close, portal đúng tầng, không đè nút đóng hoặc viết trùng handler của primitive.
7. **Tailwind CSS v4 Semantic Tokens**: Mọi màu giao diện đi qua `@theme inline` và token semantic của từng app trong `src/index.css`.

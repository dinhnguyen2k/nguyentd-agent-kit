# Chuẩn Kiến Trúc UI Motion & Interaction Craft (Cogain)

- **Phạm vi:** Luật lõi thường trực cho mọi thay đổi chuyển động, sự kiện `pointer` và micro-interaction trong `frontend/shared/{ui,components}/**` (vùng T2) cùng các màn nghiệp vụ ERP.
- **Ranh giới tài liệu:** Tệp này chỉ giữ **nguyên lý, bất biến và cổng kiểm duyệt dùng lâu dài**. Phiếu đặc tả cho từng tính năng/component cụ thể xuất vào `.planning/design/<slug>-motion-spec.md`; kho nguồn nghiên cứu nằm ở [SOURCES.md](SOURCES.md) (`S140..S163`); quyết định *có nên có chuyển động hay không* nằm ở [decisions.md](decisions.md) mục 9.
- **Sự thật runtime nền tảng của Cogain (bắt buộc đối chiếu trước mọi thiết kế):**
  - `frontend/shared/zoom/use-zoom.tsx` co giãn giao diện bằng `transform: scale()` trên `#app-scale`, mặc định chạy **70%** với cửa sổ desktop rộng `< 1366px` hoặc cao `< 768px`.
  - Top layer gốc của trình duyệt (`popover=`, `<dialog>.showModal()`) thoát khỏi `transform: scale()` của `#app-scale`, khiến overlay bật `100%` trên màn `70%` — **cấm dùng** trong `frontend/shared/ui/`.
  - `grid-template-rows` chạy lại **layout** mỗi khung hình, không phải GPU compositor.
  - Repo khóa `react@19.2.4` và không cài `motion`/`framer-motion`; vòng đời overlay dựa trên Radix `Presence`.
  - `prefers-reduced-motion` phải được tôn trọng ở cả CSS, WAAPI và `rAF` (`UX-MOT-02`).

## 1. Phân tầng Motion System 6 bậc & Quyết định 0-Dependency

| Tầng | Khi nào dùng | Kỹ thuật chuẩn | Giới hạn bắt buộc |
| --- | --- | --- | --- |
| **0. Không chuyển động** | Bàn phím, hover dòng, sắp xếp, phân trang, đổi tab | Đổi trạng thái ngay | `0ms` (`UX-MOT-07`) |
| **1. CSS compositor** | Nhấn nút, menu, popover, dialog, badge | `transform`, `opacity`, `linear()` | `100-250ms` (`UX-MOT-01`) |
| **2. CSS có paint** | Lộ nội dung trong vùng nhỏ | `clip-path`, màu nền/viền | Vùng nhỏ, `<= 250ms` |
| **3. WAAPI** | Cần ngắt giữa chừng, đảo chiều, đo lúc chạy | `element.animate()` | 1 đồng hồ duy nhất |
| **4. `rAF` trực tiếp** | Hình học SVG 3D, kéo thả phức tạp | Ghi thẳng thuộc tính DOM/SVG qua `ref`, bước lò xo cố định `1/240s` (đồng nhất 60Hz/144Hz) | Tự dừng khi ổn định; cấm `setState`/`setFrame` và cấm đọc layout trong vòng lặp |
| **5. Layout** | Mở/đóng vùng hiếm dùng, không chứa bảng lớn | `grid-template-rows` | Cấm đặt trên bảng lớn hoặc trang `~1,800` node |

**Quyết định kiến trúc: Giữ 0-dependency (CSS + WAAPI + `rAF` trực tiếp), không cài `motion/react`.**
- **Lý do:** Lỗi hành vi thường gặp trên `@shared` nằm ở tầng sự kiện pointer, vòng đời unmount và đồng bộ dữ liệu React; `motion` không tự giải quyết các lỗi đó, trong khi `AnimatePresence` dễ tạo chủ thể quản lý unmount thứ hai cạnh Radix `Presence` và tăng kích thước bundle.
- **Tiêu chí mở lại đánh giá `motion/react`:** Chỉ xem xét lại khi có **từ 3 màn nghiệp vụ trở lên** thật sự cần `layoutId` xuyên cây hoặc tương tác kéo thả có quán tính mà giải pháp WAAPI + CSS phức tạp hơn rõ rệt.

## 2. 12 Bất biến bắt buộc khi ghép Motion + Pointer với Radix & Cogain

| # | Bất biến kỹ thuật | Quy tắc cụ thể với Radix & Cogain | Phản ví dụ kiểm chứng bắt buộc |
| --- | --- | --- | --- |
| 1 | **1 đồng hồ unmount** | Chỉ Radix `Presence` quyết định unmount; hiệu ứng ra phải dùng đúng 1 đồng hồ với `Presence`, không ghép CSS timer cố định với `rAF` kẹp `32ms/khung` | Đóng menu khi CPU throttle `4x` không bị cắt ngang |
| 2 | **Chặn `pointerup` + nhấp đúp** | Nội dung `sideOffset` âm phủ lên trigger phải chặn `pointerup` của cú mở **và** cú nhấn thứ hai có `pointerdown` thật trên mục đầu | Nhấp đúp nút 3 chấm không bao giờ kích hoạt mục đầu tiên |
| 3 | **Ngưỡng kéo `10px`** | Lưu tọa độ `pointerdown` (kiểu Radix `Select`); thả trong bán kính `<= 10px` thì bỏ qua, kéo vượt `10px` thì cho chọn khi thả | Nhấn giữ mở menu -> kéo xuống mục 2 -> thả vẫn chọn được mục 2 |
| 4 | **Bàn phím `0ms`** | Mở và điều hướng bằng bàn phím bỏ qua hiệu ứng theo `UX-MOT-07`, không chạy đầy đủ lò xo/transition như chuột | `Enter` / `Space` / `ArrowDown` mở menu tức thì (`0ms`) |
| 5 | **`modal={false}` + giữ focus Dialog** | Menu trong bảng dùng `modal={false}` (tránh `hideOthers` và `body.style.pointerEvents = 'none'`); Dialog mở từ menu phải giữ focus sau khi menu unmount | Mở Dialog từ menu dòng, chờ `300ms`, gõ phím vẫn vào đúng trường trong Dialog |
| 6 | **Tỷ lệ `#app-scale` (`70/100/150%`)** | Tọa độ từ `getBoundingClientRect()` phải chia cho tỷ lệ scale; `offsetWidth`/`offsetHeight` không chia; kiểm hit target sau scale (`32px * 0.7 = 22.4px < 24px` của `UX-A11Y-01`) | Chạy đo hình học và bấm trúng ở cả 3 mức `70%`, `100%`, `150%` |
| 7 | **Portal trong `#app-scale`, cấm top layer gốc** | Mọi overlay gắn Portal vào `#app-scale` (`getPortalContainer()`); cấm dùng `popover=` hoặc `<dialog>.showModal()` top layer gốc (`FB-2403b-no-native-top-layer-in-shared-ui`) | Mở popover/menu ở zoom `70%` vẫn hiển thị đúng tỷ lệ `70%`, không phình `100%` |
| 8 | **Đo ngầm `ResizeObserver` sạch** | Phần tử đo ngầm bắt buộc gắn `data-ghost`, `inert`, `aria-hidden="true"` và tắt transition; dùng ngưỡng trễ `>= 16px` chống rung bố cục | Kéo co cửa sổ liên tục không nhấp nháy, không nhận focus hay tính vào đo kích thước |
| 9 | **Chống echo `DebouncedInput` & IME tiếng Việt** | Ghi nhớ giá trị vừa emit để bỏ qua khi URL/cha dội ngược; kiểm `isComposing` cả ở debounce lẫn `Escape`; vẫn nhận thay đổi thật (Xóa lọc/Back); nút xóa & `Enter` emit ngay và hủy timer | Gõ nhanh liên tiếp khi URL đang cập nhật và gõ dấu tiếng Việt không mất chữ |
| 10 | **`prefers-reduced-motion` ở cả CSS và JS** | Áp dụng cho CSS, WAAPI và vòng lặp `rAF`; khi bật `reduce`, mọi `transform` `<= 1ms`, chỉ cho phép `opacity <= 200ms` (`UX-MOT-02`) | Bật `reducedMotion: 'reduce'` rồi mở từng overlay, đồ thị và thanh tìm kiếm |
| 11 | **Vẽ lại `ref` theo nội dung dữ liệu** | Effect vẽ SVG/canvas qua `ref` phải phụ thuộc **nội dung** mảng dữ liệu, không chỉ `.length`; dọn timer phải đồng bộ trạng thái đích (không bỏ kẹt `opacity: 0`) | Đổi số liệu giữ nguyên số lát, và đổi chế độ giữa lúc chuyển động không mất phần tử |
| 12 | **Định danh DOM/SVG theo `id`** | Phần tử DOM/SVG tái dùng gắn theo `id` ổn định của lát/mục, cấm gắn theo chỉ số mảng | Nhấc hoặc lọc phần tử đầu tiên không gây loang màu `transition: fill` sang phần tử kế tiếp |

## 3. Chính sách Web Platform tại Cogain

Danh sách URL tham chiếu chi tiết (T1/T2/T3) xem [SOURCES.md](SOURCES.md) mục `S140..S163`.

| Kỹ thuật Web Platform | Trạng thái hỗ trợ | Quyết định áp dụng cho Cogain |
| --- | --- | --- |
| `linear()` (`S140`) | Widely available | **Dùng ngay** thay lò xo JS khi đích đã biết trước |
| `@starting-style` (`S141`) | Newly available (08/2024) | **Dùng ngay** cho hiệu ứng vào; Radix `Presence` vẫn giữ hiệu ứng ra |
| WAAPI `element.animate()` (`S142`) | Ổn định | **Dùng ngay** khi cần ngắt, đảo chiều hoặc đồng bộ 1 đồng hồ |
| Scroll-driven animations (`S143`) | Newly available (10/2026) | **Chỉ làm lớp tăng cường** (ví dụ bóng mép khi cuộn bảng) |
| Anchor Positioning (`S144`) | Newly available (12/2026) | **Chưa dùng**; Radix Popper đã xử lý định vị trong `#app-scale` |
| View Transitions (`S145`) | Baseline (10/2025); `<ViewTransition>` từ React 19.3 | **Chưa dùng**; repo đang khóa `react@19.2.4` |
| `interpolate-size` | Limited availability | **Không dùng** làm nền tảng |
| Top layer gốc (`popover=`, `<dialog>.showModal()`) | Chuẩn trình duyệt | **Cấm dùng** vì thoát khỏi `transform: scale()` của `#app-scale` (phình `100%` ở màn `70%`) |

## 4. Quy trình 11 bước giải phẫu mẫu, 5 Cổng kiểm duyệt & Mẫu phiếu Motion Spec

**Phạm vi kích hoạt:** Mọi thay đổi motion, xử lý pointer hoặc micro-interaction trong `frontend/shared/{ui,components}/**` bắt buộc hoàn tất phiếu `.planning/design/<slug>-motion-spec.md` trước khi giao nhánh lập trình. Luật lõi nằm tại tệp này; phiếu đặc tả từng tính năng xuất riêng vào `.planning/design/<slug>-motion-spec.md`.

**Quy trình 11 bước giải phẫu mẫu trước khi viết code:**
1. **Việc cần giải quyết:** người dùng hiểu hoặc làm nhanh hơn điều gì; không trả lời được thì dừng.
2. **Tần suất & thiết bị:** thao tác bao nhiêu lần mỗi ngày, bằng chuột hay bàn phím.
3. **Đọc trọn mã gốc:** đọc đủ tệp nguồn, chú thích tác giả và giấy phép.
4. **Bảng khác biệt:** liệt kê từng quy tắc của bản gốc giữ, đổi hay bỏ kèm lý do.
5. **Dòng thời gian:** mốc bắt đầu, kết thúc, đường cong và thuộc tính của từng lớp.
6. **Chi phí khung hình:** gắn nhãn từng thuộc tính là composite, paint hay layout.
7. **Vòng đời thư viện:** đọc mã `Presence`, `DismissableLayer`, `FocusScope`, `Popper` đang cài thật trong `node_modules`.
8. **Bảng sự kiện:** lập ma trận `pointerdown`, `pointerup`, `click`, `cancel`, `blur`, phím và phần tử nhận ở từng mốc.
9. **Phản ví dụ biên:** nhấp đúp, giữ lâu, kéo ra ngoài, đảo chiều giữa chừng, Alt-Tab, dữ liệu đổi giữa chừng.
10. **Môi trường Cogain:** tỷ lệ `70/100/150%`, CPU chậm `4x`, `prefers-reduced-motion`, IME tiếng Việt, trang `~1,800` node.
11. **Phép thử bản đơn giản nhất:** đối chiếu với CSS `<= 200ms`; bản phức tạp phải chứng minh thắng rõ ràng mới được giữ.

**5 Cổng kiểm duyệt bắt buộc trước khi bàn giao lập trình (thiếu bất kỳ cổng nào -> `BLOCKED`, trả lại nghiên cứu):**
1. **Kỷ luật ERP & bàn phím `0ms`:** thao tác lặp và bàn phím chạy `0ms` (`UX-MOT-07`); không có animation `>= 500ms` (`UX-MOT-01`).
2. **Kiến trúc & Vòng đời:** đã đọc mã Radix trong `node_modules`; chỉ đúng 1 chủ thể (`Presence`) và 1 đồng hồ quyết định unmount.
3. **Phản ví dụ máy kiểm được:** tối thiểu `5` phản ví dụ biến thành test tự động chạy đỏ trước khi sửa.
4. **Ngân sách hiệu năng CDP:** đo style/layout/paint và INP `<= 200ms` (`UX-MOT-05`) với CPU chậm `4x` trên màn `~1,800` node.
5. **Độ mượt, tỷ lệ & phương án đơn giản nhất:** ngắt/đảo chiều mượt ở `70%`, `100%`, `150%`, sạch dưới `prefers-reduced-motion`, và đã đối chiếu bản CSS `<= 200ms` (`Eliminate -> Reuse -> Replace`).

**Mẫu phiếu chuẩn `.planning/design/<slug>-motion-spec.md` (7 mục lõi):**
```markdown
# Motion Spec: <Tên component/tương tác>
- Phạm vi tệp: ... | Tầng Motion (0-5): ... | Tần suất/ngày & Chuột/Phím: ...
## 1. Mục tiêu người dùng & So sánh bản CSS <= 200ms (Eliminate -> Reuse -> Replace)
## 2. Bảng khác biệt với mẫu gốc (Giữ / Đổi / Bỏ + Lý do + Giấy phép)
## 3. Dòng thời gian, Thuộc tính & Chi phí (composite/paint/layout)
## 4. Vòng đời Radix đang cài & Bảng sự kiện (pointerdown/pointerup/click/blur/key)
## 5. Danh sách >= 5 phản ví dụ bắt buộc (kèm kịch bản tái hiện đỏ)
## 6. Kiểm tra môi trường Cogain (#app-scale 70/100/150%, CPU 4x, reduced-motion, IME)
## 7. Đánh dấu 5 Cổng kiểm duyệt (PASS/BLOCKED) & Câu hỏi nghiệp vụ mở
```

## 5. Testability Seams & Kỷ luật kiểm chứng (`T2` `frontend/shared`)

**Seam thuần bắt buộc tách để kiểm thử không cần trình duyệt nặng:**
- **Chính sách pointer & modality (`pure`):** hàm quyết định bỏ qua `pointerup` / nhấp đúp theo `(downPoint, upPoint, elapsedMs, thresholdPx = 10)` và xác định `modality` (`keyboard` -> `0ms` vs `pointer`).
- **Bộ chống echo & bộ lọc IME (`pure`):** máy trạng thái nhận `(localValue, lastEmittedValue, externalValue, isComposing)` quyết định khi nào đồng bộ từ ngoài vào mà không nuốt ký tự vừa gõ.
- **Quy đổi hình học `#app-scale` (`pure`):** hàm chuẩn hóa tọa độ `DOMRect` theo hệ số scale và tách rạch ròi với `offsetWidth`/`offsetHeight`.
- **Hình học đồ thị (`pure`):** ánh xạ ổn định theo `slice.id` tách khỏi mảng vị trí vẽ.

**3 tầng kiểm chứng tự động (L2/L3, cấm đóng lỗi lặp bằng văn bản L4):**
1. **Bộ kịch bản tương tác nhanh (L2 - Vitest/Playwright):** nhấp đúp nút kích hoạt, giữ `300ms` rồi thả, kéo-thả chọn mục, mở Dialog từ menu rồi chờ `300ms` gõ phím, đổi chế độ giữa lúc chuyển động, đổi giá trị giữ nguyên số phần tử, Alt-Tab lúc đang nhập tìm kiếm, chạy ở `70%`/`100%`/`150%` và `reducedMotion: 'reduce'`.
2. **Cổng AST ratchet (L2/L3 - `.agent/contracts/ast-ratchets.json`):** chặn `setFrame`/`setState`/`setAnimFrame` trong vòng lặp `requestAnimationFrame` (`FB-2403a-no-raf-setframe-react-loop`) và chặn `popover=` / `.showModal()` trong `frontend/shared/ui/` (`FB-2403b-no-native-top-layer-in-shared-ui`). Định hướng mở rộng thêm ratchet khi `rAF` ghi `width`/`height` (layout thrash) hoặc `animation` nội tuyến vượt `400ms`.
3. **Probe đo chuyển động `rAF` (L2 - `ui-probe`):** đo độ dài/số khung hình của vòng lặp `rAF` vì `document.getAnimations()` không nhìn thấy lò xo viết bằng JS.

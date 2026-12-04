# NguyenTD's Opinions - Cách nghĩ và thứ tự ưu tiên

**Description:** Ghi chép cách suy nghĩ và ưu tiên của NguyenTD để chọn hướng xử lý khi rule chưa quy định.
Đây không phải rule; rule chính thức nằm ở `AI_RULES.md` và `.agent/rules/`.

## Xử lý lỗi khi resolve qua gRPC
- Phân tách rõ các tầng lỗi, không nuốt lỗi:
  - **Lỗi nghiệp vụ (`!response.Success`)**: Phải trả đúng lỗi/thông điệp nghiệp vụ từ service đích (`response.Message`), không được lẳng lặng trả fallback rỗng làm sai lệch hoặc ẩn dữ liệu.
  - **Lỗi giao thức gRPC (`RpcException`)**: Bắt riêng, ghi log mã lỗi và trả về chi tiết status/detail của gRPC để client/caller biết rõ service nào gặp sự cố.
  - **Lỗi hệ thống khác (`Exception`)**: Bắt 2 vòng để log và trả lỗi hệ thống, tránh crash unhandled nhưng tuyệt đối không nuốt âm thầm.
- Dùng `try/catch` khi gRPC lấy dữ liệu phụ và nghiệp vụ có fallback hợp lệ, nhưng không được biến fallback thành nơi che giấu lỗi dịch vụ.

## Tối ưu Collection & Zero-Allocation với gRPC Protobuf
- **Không dùng `.ToList()` hay clone mảng khi dữ liệu đã là collection in-memory**:
  - Dữ liệu dạng danh sách trả về từ Protobuf (`RepeatedField<T>`) bản chất đã là một in-memory collection hoàn chỉnh (cài đặt sẵn `IReadOnlyList<T>`, `IList<T>`, `IEnumerable<T>`).
  - **Cấm gọi `.ToList()` hoặc clone `[.. field]`** khi chỉ cần đọc hoặc trả về cho caller duyệt. Việc gọi `.ToList()` tạo ra heap allocation và copy phần tử hoàn toàn vô nghĩa.
  - **Ưu tiên khai báo kiểu trả về là `IReadOnlyList<T>`** (hoặc `IReadOnlyCollection<T>`) ở các hàm helper query/fetch và trả thẳng `RepeatedField<T>` để đạt **zero-allocation** (zero-copy).
  - Khi danh sách rỗng, dùng collection expression `[]` (tránh `new List<T>()`).

## Quy ước định dạng, Co-location & EF Migration (đã thuộc rule chính)
- Format code & comment ngắn "tại sao": xem `.agent/rules/code-style-concise.md`.
- Frontend co-location / tránh chia micro-files: xem `.agent/rules/solution-complexity.md`.
- EF Core Migration (chỉ dùng `./dev.sh add-migration`, cấm viết/sửa tay): xem `.agent/rules/backend.md` §4.6.

## Kim chỉ nam tự quyết khi quy tắc im lặng (Vùng Xanh & Vùng Vàng)

- **Tài liệu hoặc comment cũ lệch mã nguồn thực chạy**: Đọc mã nguồn thật để nắm hợp đồng đang chạy và caller hiện hữu (`Runtime Fact`), không dừng luồng chỉ vì XML doc/comment cũ chưa cập nhật; nhưng **không lấy mã cũ chưa kiểm định làm mẫu kiến trúc** (`AI_RULES.md` §3).
- **Dữ liệu lịch sử trống hoặc trường nullable trên UI/Báo cáo**: Giữ nguyên kiểu `null`/`undefined` trung thực ở DTO, state và payload API (tuyệt đối không gán chuỗi giả `"N/A"` hay `""` xuống dữ liệu lưu); chỉ hiển thị ký hiệu `"-"` ở tầng cell/view cuối cùng theo chuẩn `@shared/lib` và `ReportLayout`.
- **Mở rộng hợp đồng API/DTO nội bộ**: Luôn ưu tiên phương án tương thích ngược 100% (thêm trường `optional`/nullable, giữ nguyên hành vi cho caller cũ chưa truyền trường mới); chỉ đẩy vào `Hộp thư Quyết định` khi bắt buộc phải phá tương thích ngược hoặc đổi ý nghĩa nghiệp vụ của trường cũ.
- **Phân xử giữa hai phương án kỹ thuật cùng đúng**: Chọn phương án (1) tải theo lô (batch query / batch gRPC) thay vì gọi lẻ trong vòng lặp, (2) ít khái niệm, ít tệp và ít tầng trung gian hơn, (3) đặt logic ngay tại nơi sở hữu dữ liệu thay vì tạo helper/wrapper dùng một lần.

## Ma trận Quyết định Cogain (Tự chốt không hỏi)
1. **Tham chiếu danh mục `(Code, Name)` liên service**: bắt buộc dùng `[SnapshotReference]` + `AggregateShape` + `AggregateSnapshotService` (`.agent/rules/backend.md` §1.6), không hỏi lại hay gán tay.
2. **Tham chiếu bảng con liên service nhiều trường tùy biến (phi-`(Code, Name)`)**: ví dụ `SalesOrderPartnerContact` lưu `BusinessPartnerContactId`/`BusinessPartnerAddressId` kèm các cột chuỗi chụp lại thông tin - lưu `Guid?` + cột text snapshot nullable ngay trên bảng con đã sở hữu thực thể đó (tương thích ngược), không tạo bảng mới và không hỏi lại khi entity đã tồn tại.
3. **Hiển thị dữ liệu phiếu nguồn liên service trên phiếu đích** (vd `Project` thuộc `MasterData` đọc dữ liệu từ `SalesOrder` thuộc `ServiceDesk` qua `WorkItem.RefDocId`): đọc sống qua `useRefDocSelector` + `mappingIncludes` (`.agent/rules/references/frontend.md`), không sao chép/tạo bảng trùng ở DB phiếu đích trừ khi yêu cầu nêu rõ cần chỉnh sửa độc lập.
4. **Quan hệ trong cùng một DB**: chỉ lưu khóa ngoại (FK), cấm lưu snapshot `Code`/`Name`.
5. **Chi tiết hiển thị & mặc định khả nghịch (Vùng Vàng)**: tự động điền dòng đầu tiên hợp lý, ẩn trường cũ đã thay bằng bảng mới, đồng bộ hiển thị giữa form và màn xem chi tiết, ánh xạ mặc định loại enum -> tự chọn phương án tiện ích nhất, làm luôn và ghi tối đa 5 mục vào `Quyết định kỹ thuật đã tự chốt`.

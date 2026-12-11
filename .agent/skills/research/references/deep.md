# Nghiên cứu Sâu 2 Pha (`DEEP`: Vét cạn Đa chiều & Kiểm toán Phần Khuyết)

Tra cứu đơn lẻ (1 khai báo, 1 tệp, 1 chữ ký) Main đọc trực tiếp qua `lsp`/`read_file` và **không mở `DEEP`**. Các yêu cầu nghiên cứu chuyên môn vận hành theo chuẩn `DEEP` 2 pha này, co giãn số nhánh thu thập ở Pha 1 theo độ rộng bài toán (`1-2` nhánh cho một miền/cụm hẹp; `3-6` nhánh trực giao 2 chiều cho liên phân hệ hoặc toàn kho mã). Pha 2 (`Gap-Auditor`) **bắt buộc** khi nghiên cứu diện rộng, khi có đề xuất thiết kế/tái cấu trúc, hoặc khi chạm giao dịch, phân quyền, đồng thời hay hợp đồng dùng chung.

Main điều phối, giữ quyền quyết định và tổng hợp cuối cùng; `researcher` chỉ đọc/tra cứu theo góc nhìn được giao, không tạo agent con.

## 1. Bước 0 Bắt buộc: Bản đồ Kiểm kê Định lượng (`Baseline Structural Census`)

Trước khi chia nhánh hoặc kết luận bất kỳ điều gì:
- Main chạy `cogain-fast inventory`:
  - `--mode hotspots` để khóa danh sách các tệp mã nguồn thuần lớn nhất theo từng phân hệ và các thư mục đặc biệt ngoài luồng chính (`.agent/`, `.planning/`, `docs/adr/`).
  - `--mode mechanisms` để quét 5 trục cơ chế xuyên phân hệ (`Saga/Lifecycle/Compensation`, `AggregateShape/Snapshot/Import`, `MassTransit/ScheduledTasks/PubSub`, `Permission/Lock/Auth`, `BuildingBlocks/Shared`).
  - `--mode git-author` (khi tổng hợp đóng góp theo tác giả/thời gian) để có số liệu từng tháng/quý, từng phân hệ và top 30 tệp đóng góp nhiều nhất, triệt tiêu thiên kiến chỉ nhìn tháng cuối hoặc nhìn `docs/adr/`.
  - `--mode callers --symbol <Tên>` khi cần đo độ phủ hoặc rà hết nơi gọi của một hợp đồng dùng chung.
- Kết quả Bước 0 được gắn vào brief của các nhánh làm khung kiểm kê bắt buộc (100% các mục lớn trong Bước 0 phải được kiểm chứng và giải thích). Khi nghiên cứu bài toán giao diện/FE, chạy thêm `cogain-fast ui palette` / `ui primitives` / `ui-audit` (hoặc `ui-ux` MCP) để khóa bằng chứng token và primitive thực tế của app đích.

## 2. Thang Chia Nhánh Linh Hoạt & Đầu Ra Không Mất Mát

- **Phạm vi hẹp / đơn miền**: chạy `1-2` nhánh `researcher` sâu (vẫn đọc xuyên thân hàm, caller/callee liên quan, dữ liệu cũ và vẫn có Pha 2 `Gap-Auditor` đối chiếu nếu bài toán chạm giao dịch, phân quyền hoặc đa luồng).
- **Phạm vi liên phân hệ / toàn kho**: chia tối đa **6 nhánh trực giao 2 chiều (`Module Vật lý x Cơ chế Xuyên tầng`)** để kiến trúc liên dịch vụ không bị xé lẻ mất dấu:
  1. **Nhánh 1 - Giao dịch Phân tán, Saga, Vòng đời & Bù trừ Xuyên phân hệ**: `WorkItemLifecycleService`, `CompensationScope`, `RevertToken`, `UnitOfWorkBase`, `CodeReservationScope`, cascade rollback và retry safety xuyên `BuildingBlocks` <-> các service.
  2. **Nhánh 2 - Kiến trúc Dữ liệu, Aggregate Write, Snapshot & Import/Export Lớn**: `AggregateShape`, `AggregateSynchronizer`, `AggregateSnapshotService`, `ExcelWorkbookStreamReader`, `BulkInsertEntitiesAsync`, `AutoFilter`, EF model validator.
  3. **Nhánh 3 - Nghiệp vụ Cụm Dịch vụ Backend & Messaging/Background Jobs**: các domain service trọng yếu (`ServiceDesk`, `MasterData`, `HR`, `ERP`, `WorkFlow`, `CRM`, `BusinessDocument`), MassTransit consumers, Hangfire/ScheduledTasks, gRPC & Ocelot Gateway.
  4. **Nhánh 4 - Kiến trúc Lõi Frontend (`@cogain/shared`), Auth/Security & Hạ tầng Build/CI**: shared components/hooks/services, `token-manager`/`auth-store`, Redis Pub/Sub logout, RBAC 3 tầng, `vite-*` plugins, `.gitlab/ci/**`.
  5. **Nhánh 5 - Hệ sinh thái Ứng dụng Frontend & Hạ tầng Điều phối Nội bộ**: các màn hình nghiệp vụ đầu-cuối trên 7 SPA FE và `frontend/shared`, cùng tài liệu thiết kế/quy trình `.planning/**`, `docs/**`, `.agent/**`.
  6. **Nhánh 6 (hoặc tách sang Pha 2) - Phản biện & Trường hợp biên (`Devil's Advocate`)**: kiểm tra `.planning/errors/ERRORS.md`, dữ liệu lịch sử (`legacy`), tương thích ngược và lọc nhiễu số liệu.

**Quy tắc đầu ra**:
- **KHÔNG áp trần 220 từ hay giới hạn 5 phát hiện**.
- Mỗi nhánh nộp **Sổ Kiểm kê Đầy đủ 100%** các cơ chế/module trong phạm vi + phân tích chiều sâu (bài toán -> cơ chế -> phạm vi hưởng lợi -> `SHA` & `file:line`), ghi rõ loại bằng chứng (`fact`, `reported-experience`, `inference`, `open-question`).

## 3. Pha 2 Bắt buộc: Kiểm Toán Phần Khuyết Độc Lập (`Sequential Adversarial Gap-Audit`)

**CẤM trả lời ngay sau Pha 1** với mọi cuộc nghiên cứu chuyên sâu:
1. Main tổng hợp đầy đủ phát hiện từ Pha 1 thành **Bản nháp Tổng hợp** (không gọt bỏ các hệ thống lõi lớn để làm đẹp bố cục).
2. Main khởi chạy **1 nhánh `researcher` độc lập hoàn toàn mới** (trên Antigravity dùng `swarm` `action: "add"` với tiền tố `gap1`, kế thừa model mạnh của phiên chính; trên harness khác dùng subagent `researcher` với model mạnh), cung cấp: Bản nháp Tổng hợp + kết quả `cogain-fast inventory` Bước 0.
3. Nhiệm vụ của `Gap-Auditor` (kiểm toán **2 trục đối trọng**):
   - **Trục 1 - Kiểm phần thiếu & độ chính xác**: đối chiếu Bản nháp với bảng `hotspots`, `mechanisms`, `git-author`, `callers` và mã nguồn sống để chỉ ra chính xác (a) các hệ thống lõi, vòng đời, Saga, consumer, job, phân quyền hoặc tính năng lớn bị thiếu/gọt mỏng; (b) số liệu/luận điểm chưa khớp source hoặc bị thiên kiến commit gần nhất/ADR.
   - **Trục 2 - Chống over-engineering & kiểm phần thừa** (bắt buộc khi nghiên cứu có kèm đề xuất thiết kế/triển khai, bám `.agent/rules/solution-complexity.md`):
     - Chỉ rõ hạng mục nào đề xuất viết mới nhưng `@shared/*`, `BaseService` hoặc `AggregateShape` đã hỗ trợ sẵn.
     - Chỉ đích danh tệp, hook, schema, interface hoặc helper dùng 1 lần bị tách vụn vô ích để gộp lại; đối chiếu danh sách tệp dự kiến tạo/sửa sao cho gọn dễ bảo trì.
     - Tách rạch ròi yêu cầu nghiệp vụ thật sự cần làm ngay khỏi phần "phòng xa" giả định chưa có nhu cầu thực.
     - Công cụ/kỹ thuật nặng không tương xứng chi phí với cỡ repo (như Z3, mutation testing, hoặc TLA+ cho luồng CRUD/đơn tuyến) phải ghi thẳng **"Không cần"** kèm lý do, cấm vẽ thêm bước, thêm lớp hay thêm đặc tả cho đủ KPI; TLA+ (`cogain-fast spec`) chỉ mở cho luồng bù trừ liên service hoặc đồng thời nhiều bước.
4. Main kiểm chứng bằng `lsp`/`read_file`, bổ sung phần thiếu và cắt gọn phần thừa theo phản biện của `Gap-Auditor` rồi mới hoàn tất câu trả lời.

## 4. Điều phối Thực thi & Quy tắc Đọc Đầy Đủ

- **Antigravity (`agy`)**: gọi `swarm` (`action: "add"`, tên `res<đợt>` hoặc `gap<đợt>`), **giữ model mạnh của phiên chính** (bỏ tham số hạ model). Thu đủ báo cáo thì gọi `swarm` (`action: "kill"`).
- **Cấm kết luận trên đầu ra bị cắt (`truncated`)**: công cụ báo `truncated` thì đọc trực tiếp tệp output có sẵn của công cụ hoặc chia khung `read_file` để đọc trọn vẹn (trong phiên chỉ đọc, không tự tạo tệp tạm mới trong repo; nếu vẫn thiếu bằng chứng thì nêu rõ phần chưa kiểm thay vì suy đoán).
- **Thứ tự trọng tài**: `runtime source > đặc tả gốc > báo cáo bên ngoài`, cùng mức mạnh bằng chứng (`fact` > `inference`).

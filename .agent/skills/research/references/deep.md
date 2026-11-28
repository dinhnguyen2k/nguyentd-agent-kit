# Nghiên cứu DEEP (2 Pha: Vét cạn Đa chiều & Kiểm toán Phần Khuyết)

Dùng `DEEP` khi bài toán liên quan đến kiểm kê hệ thống/đóng góp, kiến trúc liên phân hệ, tính năng mới phức tạp hoặc lỗi xuyên dịch vụ.
Main điều phối, giữ quyền quyết định và tổng hợp cuối cùng; `researcher` chỉ đọc/tra cứu theo góc nhìn được giao, không tạo agent con.

## 1. Bước 0 Bắt buộc: Bản đồ Kiểm kê Định lượng (`Baseline Structural Census`)

Trước khi chia nhánh hoặc kết luận bất kỳ điều gì ở chế độ `DEEP-EXHAUSTIVE`:
- Main chạy `node .agent/scripts/code-inventory.mjs`:
  - `--mode hotspots` để khóa danh sách các tệp mã nguồn thuần lớn nhất theo từng phân hệ và các thư mục đặc biệt ngoài luồng chính (`.agent/`, `.planning/`, `docs/adr/`).
  - `--mode mechanisms` để quét 5 trục cơ chế xuyên phân hệ (`Saga/Lifecycle/Compensation`, `AggregateShape/Snapshot/Import`, `MassTransit/ScheduledTasks/PubSub`, `Permission/Lock/Auth`, `BuildingBlocks/Shared`).
  - `--mode git-author` (khi tổng hợp đóng góp theo tác giả/thời gian) để có số liệu từng tháng/quý, từng phân hệ và top 30 tệp đóng góp nhiều nhất, triệt tiêu thiên kiến chỉ nhìn tháng cuối hoặc nhìn `docs/adr/`.
- Mọi kết quả từ Bước 0 được gắn vào brief của các nhánh để làm khung kiểm kê bắt buộc (100% các mục lớn trong Bước 0 phải được giải thích hoặc phủ kín).

## 2. Hai Biến Thể Đầu Ra của `DEEP`

| Biến thể | Mục tiêu | Quy tắc đầu ra |
| --- | --- | --- |
| **`DEEP-DECISION`** | So sánh phương án để chốt một quyết định kiến trúc/thiết kế cụ thể. | Giữ gọn có cấu trúc (`<= 400-600` từ/nhánh nếu cần đủ ý), kèm `file:line`, điều kiện đánh đổi và rủi ro phá vỡ. |
| **`DEEP-EXHAUSTIVE`** | Kiểm kê toàn diện hệ thống, tổng hợp thành tích/lịch sử, rà soát toàn bộ caller hoặc thiết kế phân hệ lớn. | **KHÔNG áp trần 220 từ hay giới hạn 5 phát hiện**. Mỗi nhánh phải nộp **Sổ Kiểm kê Đầy đủ 100%** các cơ chế/module trong phạm vi + phân tích chiều sâu (bài toán -> cơ chế -> phạm vi hưởng lợi -> `SHA` & `file:line`). |

## 3. Pha 1: Chia Nhánh Trực Giao 2 Chiều (Module Vật lý x Cơ chế Xuyên tầng)

Thay vì cắt cứng theo thư mục khiến kiến trúc xuyên phân hệ (`Saga`, `CompensationScope`, `RevertToken`, `Snapshot`, `Permission`, `PubSub`) bị xé lẻ, chia tối đa **6 nhánh không chồng lấn** kết hợp cả 2 chiều:

1. **Nhánh 1 - Giao dịch Phân tán, Saga, Vòng đời & Bù trừ Xuyên phân hệ**: `WorkItemLifecycleService`, `CompensationScope`, `RevertToken`, `UnitOfWorkBase`, `CodeReservationScope`, cascade rollback và retry safety xuyên `BuildingBlocks` <-> các service.
2. **Nhánh 2 - Kiến trúc Dữ liệu, Aggregate Write, Snapshot & Import/Export Lớn**: `AggregateShape`, `AggregateSynchronizer`, `AggregateSnapshotService`, `ExcelWorkbookStreamReader`, `BulkInsertEntitiesAsync`, `AutoFilter`, EF model validator.
3. **Nhánh 3 - Nghiệp vụ Cụm Dịch vụ Backend & Messaging/Background Jobs**: các domain service trọng yếu (`ServiceDesk`, `MasterData`, `HR`, `ERP`, `WorkFlow`, `CRM`, `BusinessDocument`), MassTransit consumers, Hangfire/ScheduledTasks, gRPC & Ocelot Gateway.
4. **Nhánh 4 - Kiến trúc Lõi Frontend (`@cogain/shared`), Auth/Security & Hạ tầng Build/CI**: shared components/hooks/services, `token-manager`/`auth-store`, Redis Pub/Sub logout, RBAC 3 tầng, `vite-*` plugins, `.gitlab/ci/**`.
5. **Nhánh 5 - Hệ sinh thái Ứng dụng Frontend & Hạ tầng Điều phối Nội bộ**: các màn hình nghiệp vụ đầu-cuối trên 8 app FE, cùng tài liệu thiết kế/quy trình `.planning/**`, `docs/**`, `.agent/**` (tùy phạm vi bài toán).
6. **Nhánh 6 (Pha 1 hoặc Pha 2) - Phản biện & Trường hợp biên (`Devil's Advocate`)**: kiểm tra `.planning/errors/ERRORS.md`, dữ liệu lịch sử (`legacy`), tương thích ngược và lọc nhiễu số liệu.

*(Với bài toán chuyên sâu hẹp hơn toàn repo, Main ánh xạ tương đương sang tối đa 5 nhánh thu thập + 1 nhánh `Gap-Auditor` Pha 2).*

## 4. Pha 2 Bắt buộc: Kiểm Toán Phần Khuyết Độc Lập (`Sequential Adversarial Gap-Audit`)

Với mọi đợt nghiên cứu `EXHAUSTIVE` hoặc thiết kế kiến trúc phức tạp, **CẤM trả lời ngay sau Pha 1**:
1. Main tổng hợp đầy đủ phát hiện từ Pha 1 thành **Bản nháp Tổng hợp** (không gọt bỏ các hệ thống lõi lớn để làm đẹp bố cục).
2. Main khởi chạy **1 nhánh `researcher` độc lập hoàn toàn mới** (`swarm` `action: "add"` với tiền tố `gap1`, kế thừa model mạnh của phiên chính; hoặc `invoke_subagent` `Model: "inherit"`), cung cấp: Bản nháp Tổng hợp + kết quả `code-inventory.mjs` Bước 0.
3. Nhiệm vụ duy nhất của `Gap-Auditor`:
   - Đối chiếu Bản nháp với bảng `hotspots`, `mechanisms`, `git-author` và cây mã nguồn thực tế.
   - Chỉ ra chính xác: (a) các hệ thống lõi, vòng đời, Saga, consumer, job hoặc tính năng lớn đang bị thiếu hoàn toàn hoặc bị gọt chỉ còn 1 dòng; (b) các số liệu/luận điểm trong Bản nháp chưa khớp source hoặc bị thiên kiến tháng gần nhất/ADR.
4. Main kiểm chứng bằng `lsp`/`read_file`, bổ sung trọn vẹn phần thiếu từ `Gap-Auditor` rồi mới hoàn tất câu trả lời.

## 5. Điều phối Thực thi & Quy tắc Đọc Đầy Đủ

- **Antigravity (`agy`)**: gọi `swarm` (`action: "add"`, tên `res<đợt>` hoặc `gap<đợt>`). Giữ model mạnh của phiên chính cho phân tích sâu và `Gap-Auditor`; chỉ dùng `gemini-4-hydrogen-high` khi quét sơ bộ đơn giản. Thu đủ báo cáo thì gọi `swarm` (`action: "kill"`).
- **Cấm kết luận trên đầu ra bị cắt (`truncated`)**: công cụ báo `truncated` thì đọc tệp output đầy đủ hoặc xuất ra `/tmp/` / `.agent/scratch/` và đọc trọn vẹn trước khi tổng hợp.
- **Thứ tự trọng tài**: `runtime source > đặc tả gốc > báo cáo bên ngoài`, cùng mức mạnh bằng chứng (`fact` > `inference`).

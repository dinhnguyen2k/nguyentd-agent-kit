---
trigger: model_decision
description: "When seeding, backfilling or editing data on dev/test databases, writing seed/benchmark scripts, or when E2E/benchmark runs create records through the app."
---

# DEV-DATA-SEED.MD - Seed Dữ Liệu Dev Và Dữ Liệu Do E2E Tạo

> Quyền ghi DB vẫn theo `AI_RULES.md` §2, §4; rule này chỉ quy định cách ghi khi đã được phép.

## 1. Nguyên Tắc Gốc

Dữ liệu seed hoặc do E2E tạo phải trông như dữ liệu nghiệp vụ thật do người dùng thật nhập.
Người xem màn hình, file in, email hay báo cáo không được nhận ra đâu là bản ghi seed hoặc kiểm thử.
Việc nhận diện để dọn dẹp nằm ở sổ ghi (manifest) cục bộ, không nằm trên chính dữ liệu.

## 2. Người Tạo / Người Sửa

- `created_by_user`, `modified_by_user`, `created_by_id` và các cột audit tương tự phải là tài khoản có thật trong hệ thống.
- Thứ tự chọn: tài khoản E2E đang đăng nhập (`E2E_USERNAME`) khi dữ liệu do E2E tạo; nếu seed bằng SQL thì dùng tài khoản đang đứng tên phần lớn dữ liệu cùng bảng (tra bằng `group by created_by_user`) trên DB dev.
- Cột `*_id` của người tạo: điền id thật của tài khoản đó nếu các bản ghi cùng bảng có điền; bỏ trống nếu dữ liệu thật cùng tài khoản cũng bỏ trống.
- Cấm giá trị giả như `seed-dev`, `seed`, `e2e`, `test`, `bot`, `agent`.

## 3. Nội Dung Dữ Liệu

- Cấm chữ lộ bản chất kiểm thử trong mã, tên, ghi chú, địa chỉ, email: `E2E`, `TEST`, `SEED`, `DEMO`, `dummy`, `fake`, `abc`, `xxx`, `Lorem`, tiền tố tự đặt kiểu `E2E-AP-...`.
- Tên người, công ty, địa chỉ, số điện thoại, chức vụ theo đúng dạng dữ liệu thật của Việt Nam và nhất quán với bản ghi cha (người liên hệ thuộc đúng đối tác, địa chỉ đúng tỉnh/phường).
- Mã chứng từ:
  - Khi tạo qua API, để hệ thống tự sinh mã theo quy tắc sinh mã (`CodeGenerationRule`).
  - Khi seed trực tiếp vào DB bằng SQL, `code` bắt buộc phải bám đúng cấu trúc và định dạng của bản ghi thật đang có trong chính bảng đích (đúng tiền tố, dấu phân cách, phần ngày/tháng/năm nếu có và độ dài số thứ tự); đối chiếu từ bản ghi thật hiện có hoặc cấu hình `CodeGenerationRule` trong DB trước khi sinh.
  - Nối tiếp dải số hợp lệ hoặc chọn khoảng số không trùng khóa duy nhất (`unique`) với dữ liệu thật và không làm vấp bộ đếm khi người dùng tạo bản ghi mới qua UI; tuyệt đối không tự đặt mã kiểu `E2E-*`, `TEST-*`, `SEED-*`, `DEMO-*` hay định dạng lạ khác với cấu trúc trong DB.
- Ngoại lệ duy nhất: email và số điện thoại không được trùng với người thật ngoài công ty. Email dùng tên miền dành riêng không gửi được thư (`@example.com`) để hệ thống gửi mail không chạm người ngoài; số điện thoại dùng dải không cấp phát hoặc số nội bộ.

## 4. Đánh Dấu Bằng Sổ Ghi Cục Bộ

- Mỗi lần seed hoặc mỗi lượt E2E có ghi dữ liệu, lưu một file `.agent/reports/dev-seed/<yyyy-MM-dd>-<chủ-đề>.json` (thư mục bị Git bỏ qua).
- Nội dung tối thiểu: `date`, `actor` (tài khoản ghi), `reason`, và danh sách `{ database, table, action: insert|update, ids, before? }`; với `update` phải lưu giá trị cũ của các cột đã đổi để hoàn tác được.
- E2E lấy `id` từ phản hồi API tạo mới rồi ghi vào sổ ngay trong lượt chạy.
- Dọn dẹp chỉ theo `ids` trong sổ, qua API của ứng dụng (xóa mềm, giữ audit); chỉ dùng SQL khi ứng dụng không có API tương ứng, và chỉ khi user yêu cầu dọn.
- Cấm nhận diện bản ghi seed bằng `like '%seed%'`, tiền tố tên hay giá trị audit giả.
- Với phiên seed nhiều bước hoặc nhiều bản ghi, ghi checkpoint trung gian theo dạng nối thêm (`append-only .jsonl`) thay vì ghi đè toàn bộ tệp JSON lớn lặp đi lặp lại; cuối phiên tổng hợp thành tệp manifest `.json` chuẩn.

## 5. Cách Ghi

### Chọn Đường Ghi Theo Quy Mô

- Seed quy mô nhỏ hoặc E2E luồng nghiệp vụ (vài đến vài chục bản ghi): ưu tiên tạo qua API của ứng dụng để có sinh mã, snapshot, audit và WorkItem đúng luồng.
- Seed khối lượng lớn hoặc benchmark trên `*_dev` (ví dụ từ trên `100` chứng từ hoặc trên `10.000` dòng chi tiết): ưu tiên **kiến trúc hybrid (mẫu API + SQL bulk)** để hoàn tất trong vài giây thay vì gọi hàng chục nghìn HTTP request.
  1. Tạo `1-3` bản ghi mẫu qua API (hoặc đối chiếu bản ghi thật do UI vừa tạo) để nắm chính xác toàn bộ cột bắt buộc, cấu trúc `code`, các cột `*Snapshot`, trạng thái/mốc duyệt và bản ghi phụ thuộc (`WorkItem`, chi tiết con).
  2. Nhân bản phần dữ liệu khối lượng lớn trực tiếp vào `*_dev` bằng SQL bulk (`INSERT ... SELECT`, `generate_series` hoặc `COPY`) thực thi qua `cogain-fast pg-dev-exec --service <Name> --file <script.sql>` (tự nạp cấu hình kết nối an toàn, khóa cứng chỉ cho DB `*_dev`, không lộ mật khẩu, chạy `ON_ERROR_STOP` trong một transaction), giữ đúng cấu trúc `code` theo §3, kiểm tra số lượng và ràng buộc trước `COMMIT`, rồi ghi toàn bộ `ids` vào sổ manifest.
- Nếu bắt buộc phải đi qua API cho khối lượng lớn (ví dụ để đo chính hiệu năng ghi của API): dùng checkpoint `append-only .jsonl`, tránh dồn khóa tuần tự vào một bản ghi cha duy nhất trừ khi kịch bản cố ý kiểm thử tranh chấp khóa.

### Chọn Runtime Cho Script

- Chọn theo loại nút thắt, không ép viết script bằng Rust.
- Script seed, backfill, E2E, gọi API hoặc dùng Playwright/auth driver (chủ yếu I/O-bound, ngắn hạn): dùng Node.js (`.cjs`/`.mjs`), SQL (`psql`) hoặc bash để chạy ngay không cần biên dịch và tái sử dụng helper sẵn có.
- Chỉ dùng Rust cho công cụ CLI nội bộ chạy lặp lại nhiều lần, cần thời gian khởi động rất ngắn hoặc nặng CPU/quét nhiều tệp (ưu tiên gộp vào `cogain-fast` thay vì tạo binary rời).

### An Toàn Dữ Liệu Trên `*_dev`

- Phải dùng SQL trên `*_dev` thì thực thi qua `cogain-fast pg-dev-exec --service <Name> --file <script.sql>` để tự nạp kết nối, khóa cứng DB `*_dev`, chạy trong một transaction với `ON_ERROR_STOP` và không lộ mật khẩu; đọc đối chiếu bằng `cogain-fast pg-readonly`.
- Chỉ ghi trên DB dev (`*_dev`, lấy từ `appsettings.Development.json` hoặc `appsettings.json` của service qua wrapper `cogain-fast`); không tự đọc tệp cấu hình hay in mật khẩu chuỗi kết nối.
- Kiểu lưu địa chỉ, danh mục tham chiếu (quốc gia, tỉnh/thành, phường/xã...) phải đủ `id` + snapshot đúng như form của ứng dụng lưu; đối chiếu bản ghi do UI tạo trước khi seed.
- Chỉ seed bản ghi còn hoạt động (`deleted_date is null`); bỏ qua bản ghi cha đã xóa mềm và báo lại.

## 6. Môi Trường Ngoài Dev: Chỉ Đọc

- DB preuat (`*_preuat`), uat (`*_uat`), mtuat (`*_mtuat`), staging, production (cụm `pg-uat`, biến `DB_*_UAT`) chỉ được đọc bằng `select`.
- Cấm mọi câu ghi (`insert`, `update ... set`, `delete`, `truncate`, `drop`, `alter`, `create`, `grant`, `copy ... from`), chạy file SQL (`psql -f`, `\i`), `pg_restore`, `dotnet ef database update`, `update-db` hay EF bundle trên các DB đó; việc này do người dùng tự làm qua pipeline.
- Cưỡng chế bằng hook: luật `R11-db-nondev-write` trong `.agent/contracts/agent-registry.json` (`enforcement.rules.db_nondev_write`), chạy qua `cogain-fast` cho mọi lệnh shell và mã eval có gọi tiến trình con; không role nào được miễn.
- Hook chỉ nhận diện qua tên DB/host xuất hiện trong lệnh; không được lách bằng cách giấu tên DB vào biến dựng động hay file cấu hình riêng.

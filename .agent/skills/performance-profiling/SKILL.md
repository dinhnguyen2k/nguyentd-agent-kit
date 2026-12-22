---
name: performance-profiling
description: "Use when designing APIs or screens that load large lists, call cross-service gRPC, or export files, and when choosing profiling tools, measuring, analyzing traces, or validating performance improvements."
metadata:
  category: "infrastructure"
  version: "5.3.0"
---

# Performance Profiling

Measure, analyze, optimize - in that order. No Lighthouse runner is bundled; execute profiling/benchmarks only when explicitly authorized (`AI_RULES.md` §2).

## 0. Giả định tải khi thiết kế (trước khi viết mã)
- API/luồng mới đọc danh sách, gọi gRPC liên dịch vụ, xuất file hoặc chạy batch: ghi vào `acceptance` nguồn nạp, quy mô tối đa ước lượng (vd toàn bộ nhân sự x ngày trong tháng), điểm rẽ nhánh/lọc ứng viên trước khi nạp dữ liệu nặng, cách tra cứu theo ID và phân trang; áp các dòng **(thiết kế)** trong [C# Hot Paths](references/csharp-hot-paths.md).
- Chỉ đặt ngưỡng thời gian trong `acceptance` khi có SLA/căn cứ; không tự đặt SLA.
- Khi chạy E2E, đọc `api_timings` (`summarizeApiTimings` của `cogain-auth-driver.cjs`, có sẵn trong kết quả `probe`/`cdp-perf`). API vượt ngưỡng giải trình (đọc >1s, ghi >2s, tải file >5s sau warmup trên dữ liệu dev) chưa được báo đạt cho tới khi tách DB/mạng/app theo §2 và nêu nguyên nhân; ngưỡng này để điều tra, không phải SLA.

## 1. Đo thời gian API: dùng `cogain-fast run measure`, KHÔNG tự viết script đo
Cấm tự viết script `.mjs`/`.cjs`/`.py` đo bằng `performance.now`, `process.hrtime`, `perf_counter` hoặc `Date.now()` quanh `fetch`. Đường đo chuẩn là công cụ có sẵn; kết quả đo tay không so được với nhau và không có n, phân vị hay nhiễu.

Trạng thái: **kiểm nhanh, chưa nghiệm thu đầy đủ**. Dùng được cho so sánh có kiểm soát; chưa phải chuẩn pre-UAT.

Quy trình (kịch bản JSON theo mục 3.2 của `.planning/design/rust-bench-tooling.md`, rút gọn):
```bash
# 1. Kịch bản: .agent/scratch/measure/labor.json (thay <P> bằng id dữ liệu dev thật)
#    {"v":1,"name":"labor-report","runs":20,"warmup":2,
#     "targets":{"a":"http://127.0.0.1:5000"},
#     "cases":[{"id":"C1","path":"/api/labor/report?periodId=<P>"}]}
# 2. Đo qua with-auth (đăng nhập E2E; token đi qua COGAIN_MEASURE_HEADERS, không vào argv)
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs with-auth --app <app> -- cogain-fast run measure --scenario .agent/scratch/measure/labor.json --label before-labor
# 3. So sánh cùng lượt (chuẩn): kịch bản có hai máy chủ a/b (ví dụ bản cũ và bản mới), chạy xen kẽ, ghi <nhãn>.a.json và <nhãn>.b.json
cogain-fast run measure compare --a .agent/reports/benchmarks/measure/<nhãn>.a.json --b .agent/reports/benchmarks/measure/<nhãn>.b.json --equivalent 10
# 4. Hai lượt khác nhau (nhãn khác nhau): chỉ dùng --cross-run --control <case>, cần >= 7 mẫu mỗi bên; kết quả kém tin cậy hơn lượt cùng chạy
cogain-fast run measure compare --a .agent/reports/benchmarks/measure/<nhãn1>.a.json --b .agent/reports/benchmarks/measure/<nhãn2>.a.json --cross-run --control C1
```
- Kịch bản: `v`, `name`, `runs` (<=1000), `warmup` (<=100), `targets` (chỉ `http://127.0.0.1|127.0.0.2|localhost:<port>`, không path), `cases` (<=20, `id` + `path`), `equal` (tùy chọn, cặp `"C1#/ptr"` kiểm đúng nội dung), `rate` (tùy chọn, <=2000 req/s). Không khai header `Authorization`, `x-employee`, `Cookie` trong kịch bản; token chỉ qua `with-auth`.
- Nhãn: `a-z0-9-`, tối đa 64 ký tự, bắt buộc có `--label`. Kết quả ở `.agent/reports/benchmarks/measure/<nhãn>.<a|b>.json`, không ghi đè.
- Ngưỡng thống kê (theo code `measure.rs`): khuyến nghị n >= 7 mỗi bên; p95 chỉ có khi n >= 72, p99 khi n >= 368, dưới ngưỡng trả `null`; phân vị theo thứ hạng gần nhất. Chênh dưới ~10% coi là nhiễu.
- Số kiểm nhanh (để hiểu sai số, không phải kết luận chung): so Rust `run measure` với Node `ref-client` trên API thật: C3 lệch median -0,3%; C2 không kết luận được (khối lệch -0,9%, +6,4%, -20%). Nhiễu nền giữa hai lần chạy cùng cấu hình 5-12%. Sàn overhead loopback ~0,4-0,5 ms (curl 0,33 ms, Node 0,65 ms).
- Giới hạn: DB dev dùng chung và BE build Debug nên số tuyệt đối không đại diện pre-UAT; chỉ so tương đối trong cùng điều kiện. Không dùng C4 (xuất file dài, vượt timeout 30 giây của `run measure`) làm chuẩn; đo xuất file bằng luồng E2E tại [e2e-benchmark.md](references/e2e-benchmark.md).
- `with-auth` mặc định hạn chờ đăng nhập 60 giây (`--auth-timeout`); đăng nhập thường mất khoảng 29 giây.
- `with-auth` không phải đường vòng guard: lệnh con được chấm như khi chạy trực tiếp. Role chỉ đọc (researcher, reviewer, tester) chỉ bọc được `cogain-fast run measure|compare`, `run db explain` và `pg-readonly explain`; `node`, `curl`, `bash -c` hay `run sql-dev` sau `--` bị chặn.

## 1b. Phân tích SQL và UI (công cụ khác)
```bash
# SQL: EXPLAIN ANALYZE lặp N lần (1..30), bỏ lượt đầu, in phân vị Execution/Planning Time; chỉ đọc
cogain-fast pg-readonly explain --service <Svc> --sql "SELECT ..." --analyze --runs 7

# UI (không phải đo API): Chrome DevTools metrics + waterfall
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app <app> --route </...> --json
```
- Tách độ trễ thành DB (`pg-readonly explain --analyze --runs N`), mạng và app-side render trước khi kết luận.

## 2. Cogain Diagnostic Protocol & C# / FE Optimization Rules
- Always split latency into DB (`EXPLAIN ANALYZE`), network transfer (dev VPN can dominate), and app-side rendering before blaming code. Run >=7 runs (+1 warmup) across identical fixture/build/DB when comparing optimizations.
- Never add heavy infra (background jobs, custom streaming writers, denormalized columns) for a dev-network bottleneck.
- **Backend C# / EF Core hot paths**: use `.AsNoTracking()` on reads, batch DB/gRPC lookups (`WHERE Id = ANY(@ids)` + `Dictionary`/`HashSet` O(1)) instead of per-row queries, `.AsSplitQuery()` on multi-collection includes, `AnyAsync()` over `CountAsync() > 0`, return `RepeatedField<T>` directly as `IReadOnlyList<T>` (no `.ToList()` clone), and keep `AddRangeAsync` + single `SaveChangesAsync` (`AutoDetectChanges` toggled off around prebuilt large graphs only). Guard SQL translation vs in-memory LINQ changes carefully ([C# Hot Paths](references/csharp-hot-paths.md)).
- **Frontend**: keep query keys stable, memoize heavy client transforms, debounce scroll/resize/Zustand writes, and virtualize >100-row lists (`TreeTableVirtual` / `ResizableWrapTable`).
- For E2E browser-to-display/download benchmarks, follow [e2e-benchmark.md](references/e2e-benchmark.md).

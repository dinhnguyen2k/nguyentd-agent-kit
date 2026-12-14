---
name: performance-profiling
description: "Use when designing APIs or screens that load large lists, call cross-service gRPC, or export files, and when choosing profiling tools, measuring, analyzing traces, or validating performance improvements."
metadata:
  category: "infrastructure"
  version: "5.1.0"
---

# Performance Profiling

Measure, analyze, optimize - in that order. No Lighthouse runner is bundled; execute profiling/benchmarks only when explicitly authorized (`AI_RULES.md` §2).

## 0. Giả định tải khi thiết kế (trước khi viết mã)
- API/luồng mới đọc danh sách, gọi gRPC liên dịch vụ, xuất file hoặc chạy batch: ghi vào `acceptance` nguồn nạp, quy mô tối đa ước lượng (vd toàn bộ nhân sự x ngày trong tháng), điểm rẽ nhánh/lọc ứng viên trước khi nạp dữ liệu nặng, cách tra cứu theo ID và phân trang; áp các dòng **(thiết kế)** trong [C# Hot Paths](references/csharp-hot-paths.md).
- Chỉ đặt ngưỡng thời gian trong `acceptance` khi có SLA/căn cứ; không tự đặt SLA.
- Khi chạy E2E, đọc `api_timings` (`summarizeApiTimings` của `cogain-auth-driver.cjs`, có sẵn trong kết quả `probe`/`cdp-perf`). API vượt ngưỡng giải trình (đọc >1s, ghi >2s, tải file >5s sau warmup trên dữ liệu dev) chưa được báo đạt cho tới khi tách DB/mạng/app theo §2 và nêu nguyên nhân; ngưỡng này để điều tra, không phải SLA.

## 1. Reusable CLIs (`cogain-fast` & Browser)
```bash
# Kiểm độ mới DLL backend & tiến trình Vite so với HEAD trước khi đo (tránh đo nhầm bản cũ)
cogain-fast runtime-freshness check --service <Svc> --port <3001..3007> --json

# Tính median/min/max/p95/delta% và kiểm n >= 7 lượt, drift <= 15%
cogain-fast runtime-freshness bench-stats --input <bench.json> --json

# Thu Chrome DevTools metrics + waterfall / SQL EXPLAIN ANALYZE
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app <app> --route </...> --json
cogain-fast pg-readonly explain --service <Svc> --sql "SELECT ..." --analyze --json
```

## 2. Cogain Diagnostic Protocol & C# / FE Optimization Rules
- Always split latency into DB (`EXPLAIN ANALYZE`), network transfer (dev VPN can dominate), and app-side rendering before blaming code. Run >=7 runs (+1 warmup) across identical fixture/build/DB when comparing optimizations.
- Never add heavy infra (background jobs, custom streaming writers, denormalized columns) for a dev-network bottleneck.
- **Backend C# / EF Core hot paths**: use `.AsNoTracking()` on reads, batch DB/gRPC lookups (`WHERE Id = ANY(@ids)` + `Dictionary`/`HashSet` O(1)) instead of per-row queries, `.AsSplitQuery()` on multi-collection includes, `AnyAsync()` over `CountAsync() > 0`, return `RepeatedField<T>` directly as `IReadOnlyList<T>` (no `.ToList()` clone), and keep `AddRangeAsync` + single `SaveChangesAsync` (`AutoDetectChanges` toggled off around prebuilt large graphs only). Guard SQL translation vs in-memory LINQ changes carefully ([C# Hot Paths](references/csharp-hot-paths.md)).
- **Frontend**: keep query keys stable, memoize heavy client transforms, debounce scroll/resize/Zustand writes, and virtualize >100-row lists (`TreeTableVirtual` / `ResizableWrapTable`).
- For E2E browser-to-display/download benchmarks, follow [e2e-benchmark.md](references/e2e-benchmark.md).

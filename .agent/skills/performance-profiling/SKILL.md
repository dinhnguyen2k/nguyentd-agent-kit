---
name: performance-profiling
description: "Use when choosing profiling tools, creating measurements, analyzing traces, or validating performance improvements."
metadata:
  category: "infrastructure"
  version: "5.0.0"
---

# Performance Profiling

Measure, analyze, optimize - in that order. No Lighthouse runner is bundled; execute profiling/benchmarks only when explicitly authorized (`AI_RULES.md` §2).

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
- **Backend C# / EF Core hot paths**: use `.AsNoTracking()` on reads, batch DB/gRPC lookups (`WHERE Id = ANY(@ids)` + `Dictionary`/`HashSet` O(1)) instead of per-row queries, `.AsSplitQuery()` on multi-collection includes, `AnyAsync()` over `CountAsync() > 0`, return `RepeatedField<T>` directly as `IReadOnlyList<T>` (no `.ToList()` clone), and keep `AddRangeAsync` + single `SaveChangesAsync` (`AutoDetectChanges` toggled off around prebuilt large graphs only). Guard SQL translation vs in-memory LINQ changes carefully ([LINQ Collections](references/csharp-sub-skills/linq-collections.md), [Compiler Safety](references/csharp-sub-skills/clean-compiler-safety.md)).
- **Frontend**: keep query keys stable, memoize heavy client transforms, debounce scroll/resize/Zustand writes, and virtualize >100-row lists (`TreeTableVirtual` / `ResizableWrapTable`).
- For E2E browser-to-display/download benchmarks, follow [e2e-benchmark.md](references/e2e-benchmark.md).
- Sub-skill references: [Targets](./sub-skills/targets.md), [4-Step Process](./sub-skills/the-4-step-process.md), [Profiling Tools](./sub-skills/profiling-tool-selection.md), [What to Look For](./sub-skills/what-to-look-for.md), [Performance Tab](./sub-skills/performance-tab-analysis.md), [Memory Tab](./sub-skills/memory-tab-analysis.md), [By Symptom](./sub-skills/by-symptom.md).

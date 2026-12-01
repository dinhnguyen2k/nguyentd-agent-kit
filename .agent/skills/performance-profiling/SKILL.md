---
name: performance-profiling
description: "Use when choosing profiling tools, creating measurements, analyzing traces, or validating performance improvements."
metadata:
  category: "infrastructure"
  version: "5.0.0"
---

# Performance Profiling

Measure, analyze, optimize - in that order. No Lighthouse runner is bundled; execute profiling/benchmarks only when explicitly authorized (`AI_RULES.md` §2).

## 1. Reusable CLIs (`scripts/` & Browser/DB)
```bash
# Kiểm độ mới DLL backend & tiến trình Vite so với HEAD trước khi đo (tránh đo nhầm bản cũ)
node .agent/skills/performance-profiling/scripts/runtime-freshness.mjs check --service <Svc> --port <3001..3007> --json

# Tính median/min/max/p95/delta% và kiểm n >= 7 lượt, drift <= 15%
node .agent/skills/performance-profiling/scripts/runtime-freshness.mjs bench-stats --input <bench.json> --json

# Thu Chrome DevTools metrics + waterfall / SQL EXPLAIN ANALYZE
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app <app> --route </...> --json
node .agent/skills/postgresql/scripts/pg-readonly.mjs explain --service <Svc> --sql "SELECT ..." --analyze --json
```

## 2. Cogain Diagnostic Protocol
- Always split latency into DB (`EXPLAIN ANALYZE`), network transfer (dev VPN can dominate), and app-side rendering before blaming code.
- Never add heavy infra (background jobs, custom streaming writers, denormalized columns) for a dev-network bottleneck.
- For E2E browser-to-display/download benchmarks, follow [e2e-benchmark.md](../performance/references/e2e-benchmark.md) and `.agent/rules/performance-decision-rules.md`.
- Sub-skill references: [Targets](./sub-skills/targets.md), [4-Step Process](./sub-skills/the-4-step-process.md), [Profiling Tools](./sub-skills/profiling-tool-selection.md), [What to Look For](./sub-skills/what-to-look-for.md), [Performance Tab](./sub-skills/performance-tab-analysis.md), [Memory Tab](./sub-skills/memory-tab-analysis.md), [By Symptom](./sub-skills/by-symptom.md).

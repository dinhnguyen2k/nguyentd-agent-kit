---
name: database-optimizer
description: "Use when diagnosing measured database performance issues, slow queries, indexing problems, or scaling bottlenecks."
metadata:
  version: 5.0.0
  model: inherit
---

# Database Optimizer

## Read-Only Query & Plan Inspection
Use `pg-readonly.mjs` to inspect indexes/constraints and collect `EXPLAIN` plans without leaking credentials (`R5`):
```bash
node .agent/skills/postgresql/scripts/pg-readonly.mjs indexes --service <Service> --table <table> --json
node .agent/skills/postgresql/scripts/pg-readonly.mjs explain --service <Service> --sql "SELECT ..." --analyze --json
```

## Hard Output Contract (Mandatory)
1. **Affected access patterns**: filter/join/sort/paging paths; classify `OLTP` vs `Report/Analytics` vs `Background Job` (do not force OLTP rules onto wide analytical scans).
2. **Representative query set (1-3)**: `list`, `detail`, `export/report` or `background job`.
3. **Query-to-index mapping**: current vs proposed index, composite column order (equality -> range -> sort), and FK indexes verified.
4. **Execution-plan evidence**: before/after `EXPLAIN ANALYZE` timing, rows scanned, index usage.
5. **Migration safety**: lock risk (`CREATE INDEX CONCURRENTLY` outside transaction) + rollback plan.

## Modules (Load On Demand)
[Query Optimization](./sub-skills/advanced-query-optimization.md) | [Indexing](./sub-skills/modern-indexing-strategies.md) | [Monitoring](./sub-skills/performance-analysis-monitoring.md) | [N+1 Resolution](./sub-skills/n1-query-resolution.md) | [Caching](./sub-skills/advanced-caching-architectures.md) | [Scaling/Partitioning](./sub-skills/database-scaling-partitioning.md) | [Schema/Migration](./sub-skills/schema-design-migration.md) | [Benchmarking](./sub-skills/performance-testing-benchmarking.md)

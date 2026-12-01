---
name: agent-backend-patterns
description: >
  Backend patterns for the Cogain ASP.NET Core 8 microservices backend (C#).
  Layered architecture (API -> Services -> Repositories -> Data), Result<T> contract,
  BaseService hooks, EF Core / PostgreSQL optimization, transactions & compensation,
  Redis caching, permission-based authorization, Serilog logging.
  Use when writing, reviewing, or auditing anything under `backend/**`.
metadata:
  version: "5.1.0-csharp"
---

# Cogain Backend Patterns (.NET 8)

Precedence: `AI_RULES.md` > `.agent/rules/backend.md` > `.agent/rules/backend-pragmatic-solid.md` > this skill.
Repository stack facts live in `.planning/codebase/STACK.md`; CRUD/Excel/Child-Sync contracts live in `[skill:cogain-baseservice-hooks]`, `[skill:cogain-child-sync]`, `[skill:cogain-excel-import-export]`.

## Fast Audit Focus
- **Contract**: return `Result` / `Result<T>` / `PagedResult<T>`; business failures use 400 (`Result.Failure`); controllers stay thin.
- **Lifecycle & Hooks**: extend `BaseService` hooks (verify signatures via `node .agent/skills/cogain-baseservice-hooks/scripts/inspect-hooks.mjs`); never override `ImportFromExcel`/`Export*`.
- **Data**: `.AsNoTracking()` on read-only paths; projection/explicit `Include`; skip empty gRPC batches; `.HasFilter("\"deleted_date\" IS NULL")` on soft-delete unique indexes; propagate `CancellationToken`.
- **Consistency & Security**: use `ExecuteInTransactionAsync`/`ExecuteResultInTransactionAsync` (no manual Begin/Commit); declare compensation/outbox for cross-service writes; enforce `[HasPermission]` + `X-Employee-Id`; no empty `catch {}`.

## Knowledge Modules (Load On Demand)
- Core & Validation: [Layered Architecture](./sub-skills/layered-architecture-and-controllers.md), [Result Contract](./sub-skills/result-contract-and-status-codes.md), [Repository & UoW](./sub-skills/repository-and-unit-of-work.md), [BaseService Hook Pattern](./sub-skills/baseservice-hook-pattern.md), [FluentValidation](./sub-skills/validation-with-fluentvalidation.md), [Middleware & Filters](./sub-skills/middleware-and-filters.md), [Error Handling](./sub-skills/centralized-error-handling.md)
- Data & Concurrency: [EF Core Query Opt](./sub-skills/ef-core-query-optimization.md), [N+1 & Batch Loading](./sub-skills/n1-prevention-and-batch-loading.md), [Soft Delete & Filtered Indexes](./sub-skills/soft-delete-and-filtered-indexes.md), [Transactions & Locks](./sub-skills/transactions-and-advisory-locks.md), [Cross-Service Compensation](./sub-skills/cross-service-compensation.md)
- Infra & Security: [Redis Cache](./sub-skills/redis-cache-layer.md), [Cache-Aside](./sub-skills/cache-aside-pattern.md), [Resilience & Retry](./sub-skills/resilience-and-retry.md), [JWT Auth](./sub-skills/jwt-authentication.md), [Permissions](./sub-skills/permission-based-authorization.md), [Rate Limiting](./sub-skills/rate-limiting.md), [Background Jobs & Event Bus](./sub-skills/background-jobs-and-event-bus.md), [Serilog](./sub-skills/structured-logging-serilog.md)

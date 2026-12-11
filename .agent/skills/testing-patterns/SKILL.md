---
name: testing-patterns
description: Selects unit, integration, contract, and mocking strategies with meaningful assertions. Use when adding regression coverage or designing a test boundary; not for browser-only E2E work.
metadata:
  category: quality
  version: 5.0.0
---

# Testing Patterns & TDD Cycle

Choose the narrowest level (Unit > Integration > E2E) that proves the invariant; apply Arrange -> Act -> Assert (AAA).
Creating new test files belongs to `test-author`, and full test suites (`dotnet test` unfiltered, `IntegrationTests`, `vitest` full app, `playwright test`) run only on explicit user authorization (`AI_RULES.md` §2, §6). During implementation, coding specialists and Main (under small-edit threshold) may run filtered non-DB unit/architecture tests (`dotnet test --filter` on `*UnitTests*`/`*Architecture.Tests*`, `vitest run <1 file>`) and `Edit` an existing in-domain test file broken by the current change without weakening assertions.

## TDD Single-Slice Cycle
1. **Before**: inspect requirement, flow, nearest tests, and agree public seam.
2. **RED**: `test-author` writes the smallest test rejecting wrong behavior from spec/public contract (report RED as unobserved unless execution authorized).
3. **GREEN**: production writer implements minimal safe behavior satisfying contract & invariants.
4. **REFACTOR**: preserve behavior; report `test-spec-conflict` if an existing test contradicts spec instead of weakening assertions.
5. **SQLite != PostgreSQL**: unit tests run SQLite in-memory; any behavior depending on PG collation, `EF.Functions`, or JSONB requires `IntegrationTestBase` against real Postgres.

## Cogain Stack Notes
- **Backend (xUnit + Moq + FluentAssertions)**: inherit `ServiceDeskTestBase` for pure/unit seams (~1.5 ms) and `CoreDbTestBase` only when testing EF queries/mapping; never introduce mutable static state that breaks parallel test runs.
- **Frontend (Vitest)**: test pure mappers, schemas, and hooks with deterministic inputs; mock network boundaries instead of internal implementation details.

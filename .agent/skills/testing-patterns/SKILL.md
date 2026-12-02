---
name: testing-patterns
description: Selects unit, integration, contract, and mocking strategies with meaningful assertions. Use when adding regression coverage or designing a test boundary; not for browser-only E2E work.
metadata:
  category: quality
  version: 5.0.0
---

# Testing Patterns & TDD Cycle

Choose the narrowest level (Unit > Integration > E2E) that proves the invariant; apply Arrange -> Act -> Assert (AAA).
Never edit test files outside `test-author`, and never run test suites without explicit user authorization (`AI_RULES.md` §2, §6).

## TDD Single-Slice Cycle
1. **Before**: inspect requirement, flow, nearest tests, and agree public seam.
2. **RED**: `test-author` writes the smallest test rejecting wrong behavior from spec/public contract (report RED as unobserved unless execution authorized).
3. **GREEN**: production writer implements minimal safe behavior satisfying contract & invariants.
4. **REFACTOR**: preserve behavior; report `test-spec-conflict` if an existing test contradicts spec instead of weakening assertions.
5. **SQLite != PostgreSQL**: unit tests run SQLite in-memory; any behavior depending on PG collation, `EF.Functions`, or JSONB requires `IntegrationTestBase` against real Postgres.

## On-Demand References
- Strategy, unit/integration selection & setup: [Unit & Integration Strategy](references/dotnet-xunit-patterns.md)
- Mocking boundaries, naming & assertions: [Mocking & Assertions](references/frontend-vitest-patterns.md)

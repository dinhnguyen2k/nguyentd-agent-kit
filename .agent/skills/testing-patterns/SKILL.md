---
name: testing-patterns
description: Selects unit, integration, contract, and mocking strategies with meaningful assertions. Use when adding regression coverage or designing a test boundary; not for browser-only E2E work.
metadata:
  category: quality
  version: 5.0.0
---

# Testing Patterns & TDD Cycle

Choose the narrowest level (Unit > Integration > E2E) that proves the invariant; apply Arrange -> Act -> Assert (AAA).
Creating new test suites, E2E specs, and independent verification belongs to `tester`, and full test suites (`dotnet test` unfiltered, `IntegrationTests`, `vitest` full app, `playwright test`) run only on explicit user authorization. During implementation, coding specialists only run the tests permitted by their brief (`dotnet test --filter` on `*UnitTests*`/`*Architecture.Tests*`, `vitest run <1 file>`); they never edit test files when independent `tester` owns the verification pass.

## TDD Single-Slice Cycle
1. **Before**: inspect requirement, flow, nearest tests, and agree public seam.
2. **RED**: `tester` writes the smallest test rejecting wrong behavior from spec/public contract using the 5-axis Test Charter (report RED as unobserved unless execution authorized).
3. **GREEN**: production writer implements minimal safe behavior satisfying contract & invariants.
4. **REFACTOR**: preserve behavior; report `test-spec-conflict` if an existing test contradicts spec instead of weakening assertions.
5. **SQLite != PostgreSQL**: một số test unit cũ chạy SQLite in-memory; mọi hành vi phụ thuộc PG collation, `EF.Functions`, hoặc JSONB phải kiểm chứng trên PostgreSQL thật qua Testcontainers (ví dụ `MasterDataPostgresFixture`).

## Cogain Stack Notes
- **Backend (xUnit + Moq + FluentAssertions)**: đặt regression test hẹp trong các project test hiện hữu cùng miền (`Architecture.Tests`, `Excel.UnitTests`, `MasterData.UnitTests`); tuyệt đối không đưa trạng thái static thay đổi được làm hỏng chạy song song.
- **Frontend (Vitest)**: test pure mappers, schemas, and hooks with deterministic inputs; mock network boundaries instead of internal implementation details.

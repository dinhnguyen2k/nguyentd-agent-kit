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
- **Backend (xUnit + Moq + FluentAssertions)**: đặt regression test hẹp trong các project test hiện hữu cùng miền (`Architecture.Tests`, `Excel.UnitTests`, `MasterData.UnitTests`); tuyệt đối không đưa trạng thái static thay đổi được làm hỏng chạy song song. Chạy qua `cogain-fast test-be <proj> [--filter ...]` (phân tích TRX, từ chối `total == 0`, tự ghi `TestRun` proof).
- **Frontend (Vitest)**: test pure mappers, schemas, and hooks with deterministic inputs; mock network boundaries instead of internal implementation details. Chạy qua `cogain-fast test-fe <app> [file]` (JSON reporter, từ chối `total == 0`, tự ghi `TestRun` proof).

## Charter v2 (`.planning/test-plans/<id>.json`) & Kỹ Thuật Phủ Sâu
- **Schema v2**: `"schema_version": 2`, bắt buộc đủ 5 trục: `T1_lifecycle_state`, `T2_permission_bola`, `T3_concurrency_interrupt`, `T4_boundary_math_data`, `T5_ux_cta_a11y`. Trục `"status": "na"` phải có `na_reason`. Mỗi case ghi `axis`, `layer`, `oracle_source` (kiểm bằng `cogain-fast qa check-charter <path>`). 9 tệp v1 cũ được miễn trừ.
- **Pairwise / tham số hóa**: dùng `[Theory] + [MemberData]` (xUnit) hoặc `it.each` (Vitest) để phủ tổ hợp trạng thái x vai trò x cờ biên thay vì chỉ viết 1-2 happy path rời rạc.
- **Conservation & Metamorphic invariants**: tổng đầu vào == tổng phân bổ sau làm tròn (lệch <= 1 đồng); tính chất bất biến khi hoán vị dòng, nhân hệ số, hoặc import/export khứ hồi.
- **State-Machine transition matrix**: liệt kê bảng `(from_state, action, role) -> allowed | rejected`; test cả cạnh hợp lệ lẫn mọi cạnh cấm (nhảy cóc, ngược, sửa bản ghi đã khóa).
- **Phiếu Manual QA 1 màn hình (`manual_qa_items`)**: chỉ liệt kê mục cần mắt/nghiệp vụ người xác nhận (tối đa 1 màn hình), ký/miễn trừ qua `cogain-fast qa sign <plan-id> --item <MQA-xx> | --all | --waive "<lý do>"`. Mục `pending` (khi MR chưa đóng hoặc tuổi `<= 14` ngày) tự hiện ở tầng VÀNG của `cogain-fast debt`.
- **Mutation hardening (`cogain-mutate`, `warn` mode)**: chạy cho tệp `.cs` Pure Policy / Calculation / Validator / State-Machine trong tác vụ `T2`: `cogain-mutate <Policy.cs> --tests <UnitTests.csproj> --since origin/main --json .agent/reports/mutation/<id>.json` rồi ghi proof bằng `cogain-fast proof record-mutation --json <out.json>`. Mục tiêu `>= 80%` (loại trừ `CompileError`/`Ignored`).
- **UI Probe mở rộng (`--probes axe`, `--perf`)**: `--probes axe` (hoặc `all,axe`) quét WCAG 2.0/2.1 AA qua `@axe-core/playwright` ghi vào `signals` (`axe_violations`, không chặn APCA). `--perf` tắt `recordVideo`, ép `--concurrency 1`, đo Long Task (`> 50ms`) và `.vite/deps/`.

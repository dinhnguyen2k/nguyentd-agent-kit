---
name: orchestrate
description: Route governed Cogain work to the right specialist with explicit ownership and independent evidence.
---

# /orchestrate - Explicit Lane Ownership

Use this workflow when the user explicitly asks for orchestration or the task is
cross-domain, high-risk, parallel, or likely to require a long handoff. Do not
invoke it for ordinary local work.

## 1. Classify Before Loading Context

| Tier | Conditions | Required process |
| --- | --- | --- |
| `fast` | One existing domain, local behavior, no risky label (Main may directly edit `<= 4` app files in 1 domain / `<= 40` delta lines outside Red Zone) | Lean path (Chiều B): inspect source + verified `archetype-exemplars.json`, no TLA+ spec, narrow build/typecheck only |
| `standard` | One owner, multiple local files, no risky label | Lean path: short task summary, selective context, narrow build/typecheck (plus narrow filtered unit tests if touching existing unit-tested helpers) |
| `governed` | Cross-domain, public contract, Saga/compensation, state-machine, migration, permission, money, inventory, shared hook/service, parallel write, or long handoff | Tight path (Chiều A): Task Manifest, disjoint ownership, `cogain-fast spec covered|check` + pure policy + narrow unit tests + optional blind `cogain-fast panel` (`--no-tools`), independent verifier when requested |

If a task can be handled as `fast` or `standard`, stop tier escalation here and
use the routed specialist. A formal plan, manifest, or extra agent is not a quality signal by
itself.
Fast/standard are intentional standalone, user-owned lanes, not implicitly governed.
Do not add a governed manifest, independent verifier, or multi-slice plan merely to satisfy writer dispatch boundaries.

Ở bậc `fast`/`standard` (một nhánh cục bộ), Main không nạp toàn bộ `.agent/workflows/plan.md` mà giao trực tiếp gói 6 mục gọn cho specialist và nghiệm thu trên bằng chứng mã nguồn mà không cần cổng review bắt buộc:
1. `Mục tiêu & Acceptance`: kết quả quan sát được cần đạt cho luồng chính và nhánh biên/lỗi.
2. `Contract/bất biến đã khóa`: signature, DTO, enum/nullability và hành vi phải giữ nguyên.
3. `Tọa độ path:line & allowed_paths`: danh sách tệp được phép ghi kèm tọa độ khai báo/điểm sửa.
4. `Bằng chứng đã xác minh`: các seam tái sử dụng và điều kiện gọi Main đã kiểm tại ranh giới.
5. `Ngoài phạm vi & skill cần nạp`: phần cấm chạm, giới hạn lệnh kiểm tra và skill miền cần đọc.
6. `Mẫu bàn giao`: tệp đã sửa, chẩn đoán LSP lượt cuối, trạng thái Validation và rủi ro còn lại.

Main chỉ mở `.agent/workflows/plan.md` khi bước sang bậc `governed` / nhiều slice / cross-service, hoặc khi thiết kế mới/tái thiết kế lớn màn hình bố cục phức tạp (màn CRUD/dialog theo mẫu sẵn ở `archetype-exemplars.json` đi thẳng lane `standard` gọn, chỉ kiểm đúng bất biến thuộc archetype bị chạm); worker nhận quyết định đã chốt, không nhận lịch sử suy luận hay discovery còn mở.

Read-only returns answer and source citations only, no files absent explicit write permission.
Single-slice persistence is a compact canonical contract/checkpoint only when handoff/resume or writer dispatch needs it; multi-slice uses overview + TASK.
Only the coordinator updates overview lifecycle/supersession/index/review state; scope/acceptance are editable only in canonical TASK and must not be copied into the overview.
No repetitive PLAN, implementation_plan, walkthrough, or handoff.
Keep unique user-requested product docs, runbooks, rollback and diagrams at their appropriate owner.
Research persists only when requested in `.agent/artifacts`, not reports/artifacts.

## 2. Governed Task Contract

Reuse `.agent/workflows/plan.md` canonical TASK/overview pattern and `.agent/contracts/task-manifest.schema.json` `$defs.contract` / `$defs.lifecycle`.
Follow its metadata/packet protocol; use `readTaskContract` and `deriveTaskManifest` via `cogain-fast task-contract` (`.agent/tools/cogain-fast/src/contracts.rs`), not a second parser or editable manifest contract.
Do not repeat scope/acceptance/checks between canonical metadata and prose; generation still needs explicit user authorization.

- Parallel workers may run only with disjoint `allowed_paths` and without coupling to an unsettled Red-Zone business invariant.
- **2-Phase Slice Sharding (Fan-Out Disjoint Shards -> Single-Owner Wiring)**:
  - Cap each implementation worker shard at **2-3 simple aggregates (or 1 complex aggregate >= 10 files) / ~8-12 target files**, dispatching at most **2-4 parallel shards per wave** on strictly disjoint `allowed_paths`.
  - **When NOT to shard**: Never assign shared registration files (`enums`, `ServiceExtensions`, i18n, router/index - see `.agent/workflows/plan.md` §3), unsettled shared DTOs/base classes (`BaseService*.cs`, `@shared/*`), or single-transaction sagas across parallel workers. Lock shared contracts first (Phase 0), fan out disjoint feature shards in parallel (Phase A), and route shared registration to a single sequential integration owner (Phase B). Same-file edits are never a dependency edge between implementation tasks.
- **Stage-Gated Sequencing, Write-Freeze & 2-Tier Sharded Verification**:
  1. Complete all production code slices **and** any API deprecation/cleanup slices **before** opening full-suite test execution/repair, avoiding double test-repair cycles.
  2. **Write-Freeze during Build/Test**: NEVER run `backend-specialist` or `frontend-specialist` mutating source files concurrently while `verifier` or `test-author` is compiling or running tests on the same worktree (prevents `bin/obj` lock contention, dirty test reads, and `ci-parity.sh` `source-changed` aborts).
  3. When the user authorized test execution for the run, propagate narrow `permitted_checks` (`fast-build.sh` on test `.csproj` (omit `--no-restore` so SHA-256 restore stamp manages restore automatically) + `dotnet test --no-build --filter` or `vitest run <file>`) to `test-author` so test fixes are self-verified green before `verifier` runs the full suite once.
  4. **Compile-Once -> Bounded `--no-build` Verifier Shards**: Never spawn multiple `verifier` agents calling `.agent/scripts/ci-parity.sh` (`ci-parity.lock` exit `75`) or `dotnet test` without `--no-build`. When full build + suite verification is authorized, run **1 sequential Compile Gate** (`ci-parity.sh` + `fast-build.sh` on affected test `.csproj`s), then fan out bounded read-only shards: (a) Static/Anti-gaming/Boundary diff shard (`reviewer` or read-only `verifier`), (b) `<= 2` Pure In-Process Unit shards (`--no-build --no-restore -nodeReuse:false -- xUnit.MaxParallelThreads=4`), and (c) `1` isolated Testcontainers PostgreSQL serial shard (`ServiceDesk.IntegrationTests` + `Excel.UnitTests` `MasterDataImport` with `--no-build --no-restore -nodeReuse:false -- xUnit.MaxParallelThreads=2`, never overlapping `tsgo`).
- Backend and frontend run in parallel once Main has frozen the FE-facing shape inside the FE TASK (`plan.md` §3); sequence them only when that shape is still open.
- No worker may merge, deploy, or execute destructive production actions.
- Require human approval for breaking, destructive, or Red-Zone product-decision changes (`AI_RULES.md` §3): package any Red-Zone question with evidence-backed recommendation into `Hộp thư Quyết định`, suspend only that blocked branch (and direct dependents), and continue executing ready independent branches without halting the whole run.

## 3. Execute and Verify

1. Main chỉ dispatch sau khi đủ Điều kiện dispatch; giải quyết quyết định mở và nghiệm thu prerequisite trước slice phụ thuộc.
   Dispatch/packet theo protocol tại plan; worker chỉ nhận contract hiện hành, đọc source/pattern/tests theo risk và triển khai recipe.
   Source trái contract, thiếu symbol hoặc dependency không đáp ứng invariant thì trả Main; không redesign hoặc ghép acceptance từ TASK cha/lịch sử.
2. The worker returns source evidence, narrow build/typecheck status (`bash backend/fast-build.sh <Svc>.API.csproj`, `fast-check.sh <app> --quick`, `cogain-fast check-i18n`), and test-suite status (runs test suites only when user explicitly authorized that action and scope).
3. The coordinator verifies returned source evidence against canonical TASK `allowed_paths`, `Reuse`, and `Acceptance`. Với bậc `governed` hoặc đợt chạy nhiều nhánh song song, Main bắt buộc thực hiện **Đối chiếu Khớp nối Liên nhánh (`Cross-Slice Seam & Parity Check`)** ngay khi thu bài (kiểm tra khớp ranh giới transaction ngoài - compensation trong, đúng chính xác chữ hoa/thường của query key prefix hiện hữu, không ghi đè callback bước duyệt, khớp tuyệt đối enum/nullability BE ↔ FE và đủ 100% caller dùng chung). Khi chạm `.tsx`/UI mới hoặc tái thiết kế, chạy `cogain-fast ui-audit --strict` trước khi nghiệm thu và kiểm `D11` (`checklist/ui-ux.md`) / Visual Gate Playwright khi được yêu cầu. Code review is performed only when explicitly requested by the user (using `code-reviewer` or optional read-only `reviewer`).
4. When independent verification is active for governed work or explicitly requested, the read-only `verifier` checks a derived v2 manifest against canonical TASK and independently checks its criteria, returning
   `pass`, `fail`, or `blocked` with evidence.
5. On implementation `fail` against a valid contract, return to the owning worker with one bounded retry within scope.
   Thiếu/mâu thuẫn contract hoặc lỗi thiết kế được trả Main để nghiên cứu phần thiếu, chốt giải pháp và cập nhật contract/version/lifecycle theo protocol hiện có trước khi giao tiếp.
   Không yêu cầu worker hoặc advisor redesign trong vòng retry; chỉ giao phần còn thiếu/bị ảnh hưởng, không điều tra lại nguyên bài toán.
   On `blocked`, preserve the reason as a residual risk and request the missing authority/input.
   User đổi requirement được ghi riêng, không đánh đồng với lỗi plan hoặc implementation.

For every lane, **DO NOT RUN full test suites, integration tests, browser checks, lint/format, or EF migrations automatically (`dotnet test` unfiltered / `IntegrationTests`, `vitest` full app, `playwright`). ON-DEMAND ONLY.** Narrow in-process unit/architecture tests (`dotnet test --filter` on `*UnitTests*`/`*Architecture.Tests*`, `vitest run <single-file>`) and narrow build/typecheck (`bash backend/fast-build.sh <Svc>.API.csproj`, `fast-check.sh <app> --quick`, `cogain-fast check-i18n`) ARE allowed during the coding inner loop (`AI_RULES.md` §2). Add broad test-suite commands to the manifest only when the user explicitly requests that test action by name; report full test-suite status accurately (`full test suite not run - not requested` if not requested).
No automatic full-repo CI execution is permitted without request or MR submission. When the user explicitly authorizes CI validation,
`.agent/scripts/ci-parity.sh` is run cleanly (`AI_RULES.md` §2).
Do not infer CI pass from unexecuted, blocked-user, or waived states.

## Failure Conditions

Reject a governed result when any of these occur:

- an unregistered agent, command, script, or tool is required;
- write boundaries overlap without sequencing;
- manifest, validation result, or residual risk is missing;
- a verifier claims success without command/source evidence;
- a worker attempts a merge, deploy, or destructive action without authorization.

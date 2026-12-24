# Cogain Agent Architecture

**Updated:** 2026-12-23  
**Scope:** coding agents for the Cogain .NET 8 microservices and React/Vite monorepo

## Goal

Give agents the smallest high-signal context that changes decisions: repo facts stay in rules/codebase docs, procedures in skills, and profiles only route work.

## Canonical Layers

```text
Entry (AGENTS/CLAUDE/GEMINI)
  -> AI_RULES.md                         global invariants & precedence
  -> .agent/rules/{backend,frontend}.md  path/domain invariants
  -> .agent/contracts/*                  agent registry & contracts
  -> .agent/agents/*.md                  role, routing, evidence policy
  -> .agent/skills/*/SKILL.md            on-demand task procedures
  -> .agent/knowledge/*                  governance & MCP policy
  -> references/scripts/source           conditional detail & checks
  -> .agent/evals/cases/*.json           observable behavior evals
```

## Runtime Agent Registry

Source of truth: `.agent/contracts/agent-registry.json`.
Nine worker/gate roles (6 workers: `backend-specialist`, `frontend-specialist`, `tester`, `harness-maintainer`, `architect`, `ui-designer`; 3 read-only gates: `researcher`, `scout`, `reviewer`) operate under `orchestrator`.

| Agent | Kind | Write boundary |
| --- | --- | --- |
| `orchestrator` | control | none |
| `backend-specialist` | worker | `backend/**` (excl. `backend/tests/**`, `backend/src/**/Migrations/**`) |
| `frontend-specialist` | worker | `frontend/**` (excl. `__tests__`, `*.{test,spec}.{ts,tsx}`, `*/e2e/**`) |
| `tester` | worker | `backend/tests/**`, `frontend/**/__tests__/**`, `frontend/**/*.{test,spec}.{ts,tsx}`, `frontend/*/e2e/**`, `.agent/e2e/**`, `.planning/test-plans/**` (excl. `backend/src/**`; also writes `.agent/reports/ui-evidence/**`, `.agent/scratch/**`, `/tmp/playwright-*`) |
| `harness-maintainer` | worker | `.agent/**`, `.agents/**`, `.claude/**`, `AGENTS.md`, `AI_RULES.md`, `OPINION.md`, `design.md`, `.mcp.json` (excl. `backend/**`, `frontend/**`; protected paths need `agent-role.sh maintainer`) |
| `architect` | worker | `.planning/design/**` (excl. `backend/**`, `frontend/**`) |
| `ui-designer` | worker | `.planning/design/**` (+ `.agent/scratch/ui-design/**`; excl. `backend/**`, `frontend/**`, `.agent/reports/**`, `.agent/task-manifests/**`, `.agent/scratch/.runtime/**`) |
| `researcher` | gate | none (read-only + web/MCP + `inventory` + `/tmp/` or `.agent/scratch/`) |
| `scout` | gate | none (narrow read-only + web/MCP + `inventory` + `/tmp/` or `.agent/scratch/`) |
| `reviewer` | gate | none (read-only; opt-in on explicit user request) |

Per `AI_RULES.md` §2 and `agent-registry.json`:
- `tester` merges independent test authoring, validation suites, and Principal UI-UX evaluation (`ui-probe.cjs`; never edits production code).
- `ui-designer` performs open-web research and read-only Playwright reference crawling (`web-crawl.cjs`) to produce `.planning/design/<feature>-ui-spec.md` for screens outside the 9 standard archetypes or major redesigns (`architect` invokes `ui-designer` on both OMP and AGY; never edits production/test code or emits `UI_GATE: PASS`).
- Under `R2`, coding specialists focus on app code; they may `Edit` broken in-domain tests and `Write` narrow regression tests inside existing `*UnitTests` / `Architecture.Tests` / `frontend/<app>/*.test.ts(x)` trees without weakening assertions. New test projects, `IntegrationTests`, and E2E `*.spec.*` belong exclusively to `tester`.
- Under `R1`, filtered non-DB unit/architecture checks (`*UnitTests* --filter`, `*Architecture.Tests*`, single Vitest file) are allowed; full/DB/E2E suites stay restricted to `tester` on explicit request. `orchestrator` delegates edits rather than modifying source directly (`AGENTS.md`).

## Task Lifecycle

| Tier | Default context and gate |
| --- | --- |
| `fast` | Source + nearest test; static LSP + narrow build/typecheck; suites `ON-DEMAND ONLY` |
| `standard` | Selective rule/skill; static LSP + narrow build/typecheck; suites `ON-DEMAND ONLY` |
| `governed` | Task Manifest, explicit ownership; `tester` for independent tests/E2E/UI-UX gates |

- **Integration/DB/E2E & release checks** (`*IntegrationTests*`, `MasterDataImport`, `playwright test`, `eslint`, `ci-parity.sh`): **ON-DEMAND ONLY**.
- Narrow build/typecheck, pure unit tests, and `cogain-fast check-i18n` may run before handoff.
- Governed tasks follow `.agent/contracts/task-manifest.schema.json`:

```text
TRIAGED -> PLANNED -> IMPLEMENTING -> VALIDATING -> REVIEWING -> READY
                                      \-> FAILED -> IMPLEMENTING (bounded retry)
```

Multi-slice work uses `.agent/planning/{task-slug}/00-OVERVIEW.md` and `TASK-*.md` (`cogain-fast task-contract`).
`orchestrator`/`maintainer` own `gate-completion`; parallel work needs disjoint paths; `tester` never modifies production source.

## Context Budget

Tracked in `.agent/contracts/context-budget.json`; run `cogain-fast report-context` before/after policy changes. Static byte/token counts are fallback estimates alongside runtime telemetry.

## Runtime Routing & Mode-Specific Loading

| Evidence / Scope | Agent | Procedure loading |
| --- | --- | --- |
| `backend/**`, C#, EF Core, API, DB, gRPC, broker | `backend-specialist` | `backend-development`; decision skills on demand |
| `frontend/**`, React, route, query, form, UI | `frontend-specialist` | `frontend-development`; decision skills on demand |
| Independent tests, E2E & Principal UI-UX gates | `tester` | `testing-patterns`, `code-reviewer`, `cogain-agent-gotchas`, `cogain-child-sync`, `cogain-form-rhf-zod` |
| Harness/tool/rule changes (`.agent/**`, `.mcp.json`, `design.md`) | `harness-maintainer` | No preload; Rust tests + `install-harness-wiring.sh` |
| Architecture/technical design (`.planning/design/**`) | `architect` | `research` (delegates crawling to `researcher`, UI-UX specs to `ui-designer`) |
| Open-web UI-UX research & design specs (`.planning/design/<f>-ui-spec.md`) | `ui-designer` | `frontend-development`, `cogain-screen-archetypes` |
| Broad investigation & evidence synthesis | `researcher` | `research` (`X-Ray Single-Wave`) |
| Narrow read-only reconnaissance | `scout` | `research` (`X-Ray Single-Wave` investigator) |
| Opt-in diff review & checklist audit | `reviewer` | `code-reviewer` |
| Cross-service / cross-app contract | Domain specialist; `orchestrator` coordinates |

Specialists load one baseline router plus 1-2 decision skills.
Under `X-Ray Single-Wave` (`research`), Main runs `cogain-lsp symbols <Query>` (or `inventory`) first:
- `<= 8` files / `<= 2,500` lines: Main reads directly (`0` subagents).
- `> 2,500` lines: Main dispatches `2-3` `researcher` workers along `Disjoint Shards` with zero duplicate reads and `<= 4` tool turns per investigator.

## Project-Native Owners

| Concern | Owner |
| --- | --- |
| BaseService lifecycle & extension seams | `cogain-baseservice-hooks` |
| Excel import/export | `cogain-excel-import-export` |
| Aggregate child synchronization | `cogain-child-sync` |
| TanStack Query cache consistency | `cogain-query-cache` |
| React Hook Form / Zod boundaries | `cogain-form-rhf-zod` |
| React 19.1 + Vite SWC state/effect ownership | `cogain-react-state-effects` |
| Screen/feature archetypes & UI budget | `cogain-screen-archetypes` |
| Recurring repository failures | `cogain-agent-gotchas` |

Generic skills provide transferable guidance only and never override source code or project-native owners.

## Knowledge Lifecycle

`.agent/knowledge/skill-governance.json` tracks cleanup decisions, trust tiers, crawler/MCP policy, and eval cadence (`evidence -> proposal -> eval -> human approval -> publish`). Quarantined skills are tracked there and removed from `.agent/quarantine/skills/`.

## Multi-Harness Layout

`.agent/scripts/install-harness-wiring.sh` symlinks/generates profiles from `.agent/` across 4 runtimes (Antigravity, OMP, Claude Code, Codex) backed by `.agent/tools/cogain-fast`:
- **AGY**: `.agents/hooks.json -> ../.agent/harness/agy/hooks.json` (`agy-pre|agy-lifecycle`), `.agents/{skills,workflows} -> ../.agent/*`, `.agents/agents/*.md` from `.agent/harness/agy/agents/` + `.agent/agents/` (`PostToolUse` binds `child_cid`).
- **OMP**: `.omp/{WATCHDOG.*,config.yml,lsp.json,rules,hooks} -> ../.agent/harness/omp/*`, `.omp/agents/*.md` from `.agent/harness/omp/agents/` + `.agent/agents/`, `omp/hooks/pre/*.ts` -> `cogain-fast hook omp-guard|omp-lifecycle|omp-dispatch`.
- **Claude**: `.claude/settings.json -> ../.agent/harness/claude/settings.json`, `.claude/{skills,commands} -> ../.agent/{skills,workflows}`, `.claude/rules/*.md -> ../../.agent/rules/*.md`, `.claude/agents/*.md -> ../../.agent/agents/*.md`.
- **Codex**: `.codex/{config.toml,hooks.json}` from `.agent/harness/codex/` (`cogain-fast hook codex`; `cogain-fast ui-audit` for UI post-checks).
- **LSP**: `.agent/harness/lsp/` (Warm LSP `127.0.0.1:48991`, `cogain-lsp` / `cogain-mcp-bridge`, `CLOSED -> HALF_OPEN -> OPEN`).

New harness profiles take effect only in a new session.

## Core Runtime Tooling

- **`cogain-fast`** (`.agent/tools/cogain-fast/`), unified Rust runtime with 5 canonical verbs:
  - `cogain-lsp symbols`: định nghĩa symbol; `context`: `--early-cutoff`, `graph`, `keys`, `debt`, `why`, `hooks`, `inventory`; `check --files`: lỗi tĩnh tệp đổi.
  - `check`: Salsa Early Cutoff interface hashing, AST ratchets, i18n, Warm LSP, UI-Audit, narrow build/typecheck, `flock`-locked `ProofLedger`.
  - `run`: Read-only DB queries, HTTP probes, dev SQL, dev-server checks (canonical FE ports `3001..3007` + lease counts), `run measure` (interleaved API latency benchmark).
  - `edit-safe`: Deterministic `codemod`, `contract-gen`, `xform`, `ocelot-keys`, `service-versions`.
  - `ship`: Atomic commit/MR/tag pipeline with certificate verification (`ship proof-check` classifies `T0`/`T1`/`T2` semantic diffs, `warn` mode + `--hotfix-reason` Break-Glass recording `hotfix-qa-backfill`).
  - **Single Proof Producer (`test-be`, `test-fe`, `proof`)**: `test-be` parses VSTest `.trx` and `test-fe` parses Vitest JSON (rejects `total == 0`, hashes test tree, records `TestRun`); `proof record-ui|record-mutation` records `UiProbe` (shared `.agent/contracts/ui-probe-policy.json` blocking fatal React 19/Radix `console.error`) and `MutationRun` into `verify-proofs.jsonl`.
  - **Test Charter v2 & Manual QA (`qa`)**: `cogain-fast qa check-charter|sign` enforces 5-axis `schema_version: 2` test plans (legacy v1 plans exempt); pending `manual_qa_items` (14-day TTL after MR close) feed directly into `cogain-fast debt`.
  - **Cooperative Multi-Session E2E (`e2e-lease`)**: kernel `flock` + `/proc/<pid>/stat` `startTicks` lease registry outside worktrees (`be-stack` + 7 `fe-*`), paired with `R4-e2e-kill-guard` blocking unsafe `kill`/`pkill`/`killall`/`fuser -k` on shared dev processes/ports.
  - **Health & Debt Digest (`debt`)**: 3-tier Red/Yellow/Green report unifying `FEEDBACK.jsonl`, `e2e-lease`, `agent-friction.jsonl`, `prune-state`, `qa` pending items, and `.planning/design/*debt*.md` docs, with once-per-session `[DEBT-DIGEST]` notice in hooks.
  - **Security Audit (`security-scan`)**: static rule & baseline scanner powering `/security-audit`.
- **Playwright UI Probe & Reference Crawl**:
  - `ui-probe.cjs` (`.agent/skills/playwright-skill/ui-probe.cjs`): single-URL or batch mode (`1..=8` URLs, default `--concurrency 2`, in-memory `storageState` auth), auto-records `UiProbe` proof, `dialog_width_clamped`, opt-in `--probes axe` (`@axe-core/playwright` lazy-loaded into `signals`), and `--perf` (no video, Long Tasks + `.vite/deps/`).
  - `web-crawl.cjs` (`.agent/skills/playwright-skill/web-crawl.cjs`): standalone read-only SSRF-safe public-web crawler supporting single-URL flat output and shared-Chromium batch mode (auto `--concurrency`: `5` if RAM > 32GB, `3` if <= 32GB).
- **Learning Loop (`L0 -> L4`) & 3-Tier Benchmarks**:
  - `cogain-fast feedback add` (`.planning/errors/FEEDBACK.jsonl`) & `friction add` / `summarize-friction` (`.agent/reports/agent-friction.jsonl`) enforce `L0 -> L4` fixes.
  - `bench-static` (Tier 1 guard/latency/context budget) & `session-bench` (Tier 2 transcript metrics) pair with E2E benchmarks (Tier 3).
- **`fastmut` (`cogain-mutate` v2)** (`.agent/tools/fastmut/`, gated in `R1` for `tester`/`maintainer`): single-file C# mutation testing (unit & Testcontainers) via multi-gen EnC (`MetadataUpdater.ApplyUpdate`), direct xUnit v2 runner, dirty-table Postgres reset, `--filter`, `--since` three-dot merge-base (skipping deletion-only hunks, writing `no_diff` JSON), 4s init-phase heartbeats, `CompileFiles` timestamp stamping, and early line filtering.
- **TLA+ Specs** (`.agent/specs/`):
  - `SessionLifecycleAndDominance.tla` (lock safety, scope dominance, todo serializability).
  - `TestConeAndFeedbackSerializability.tla` (test-cone validity, TOCTOU manifest safety, feedback serializability; checked via `cogain-fast check spec`).

## Quality Gates

Run `cogain-fast validate-system` (checks frontmatter, links, skill refs, dependencies, eval coverage, size warnings, harness wiring) and `--write-catalog` after skill changes to regenerate `.agent/SKILLS.md`. Behavior cases live in `.agent/evals/cases/`.

## Design Decisions

- Keep non-obvious procedures concise with progressive disclosure; file size is diagnostic.
- Default to the two domain specialists; add roles only when distinct permission boundaries and evals justify cost.
- External skills require version alignment and review; MCP starts read-only (Microsoft Learn, GitHub) with no production or canonical skill write access.

References:
- https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
- https://www.anthropic.com/engineering/building-effective-agents
- https://learn.microsoft.com/en-us/agent-framework/agents/skills
- https://github.com/addyosmani/agent-skills/blob/main/docs/skill-anatomy.md
- https://github.com/Aaronontheweb/dotnet-skills
- https://tanstack.com/intent/latest/docs/overview

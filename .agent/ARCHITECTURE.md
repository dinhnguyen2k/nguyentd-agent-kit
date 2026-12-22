# Cogain Agent Architecture

**Updated:** 2026-12-21  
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
Nine worker/gate roles (5 workers: `backend-specialist`, `frontend-specialist`, `test-author`, `harness-maintainer`, `architect`; 4 read-only gates: `verifier`, `researcher`, `scout`, `reviewer`) operate under `orchestrator`.

| Agent | Kind | Write boundary |
| --- | --- | --- |
| `orchestrator` | control | none |
| `backend-specialist` | worker | `backend/**` (excl. `backend/tests/**`, `backend/src/**/Migrations/**`) |
| `frontend-specialist` | worker | `frontend/**` (excl. `__tests__`, `*.{test,spec}.{ts,tsx}`, `*/e2e/**`) |
| `test-author` | worker | `backend/tests/**`, `frontend/**/__tests__/**`, `frontend/**/*.{test,spec}.{ts,tsx}`, `frontend/*/e2e/**` (excl. `backend/src/**`) |
| `harness-maintainer` | worker | `.agent/**`, `.agents/**`, `.claude/**`, `AGENTS.md`, `AI_RULES.md`, `OPINION.md` (excl. `backend/**`, `frontend/**`; protected paths need `agent-role.sh maintainer`) |
| `architect` | worker | `.planning/design/**` (excl. `backend/**`, `frontend/**`) |
| `verifier` | gate | none (read-only; runs validation suites only on explicit request) |
| `researcher` | gate | none (read-only + web/MCP + `inventory` + `/tmp/` or `.agent/scratch/`) |
| `scout` | gate | none (narrow read-only + web/MCP + `inventory` + `/tmp/` or `.agent/scratch/`) |
| `reviewer` | gate | none (read-only + `MCP:ui-ux`; opt-in on explicit user request) |

Per `AI_RULES.md` §2 and `agent-registry.json`:
- `test-author` authors tests from `.planning/test-plans/<id>.json` and locks Red/Green baselines via `cogain-fast test-plan lock|check` (never edits production code or `.agent/reports/test-runs/**`).
- Under `R2`, coding specialists focus on app code; they may `Edit` broken in-domain tests and `Write` narrow regression tests inside existing `*UnitTests` / `Architecture.Tests` / `frontend/<app>/*.test.ts(x)` trees without weakening assertions. New test projects, `IntegrationTests`, and E2E `*.spec.*` belong exclusively to `test-author`.
- Under `R1`, filtered non-DB unit/architecture checks (`*UnitTests* --filter`, `*Architecture.Tests*`, single Vitest file) are allowed; full/DB/E2E suites stay restricted to `test-author` and `verifier` on explicit request. `orchestrator` delegates edits rather than modifying source directly (`AGENTS.md`).

## Task Lifecycle

| Tier | Default context and gate |
| --- | --- |
| `fast` | Source + nearest test; static LSP + narrow build/typecheck; suites `ON-DEMAND ONLY` |
| `standard` | Selective rule/skill; static LSP + narrow build/typecheck; suites `ON-DEMAND ONLY` |
| `governed` | Task Manifest, explicit ownership; `verifier` only on explicit request |

- **Integration/DB/E2E & release checks** (`*IntegrationTests*`, `MasterDataImport`, `playwright test`, `eslint`, `ci-parity.sh`): **ON-DEMAND ONLY**.
- Narrow build/typecheck, pure unit tests, and `cogain-fast check-i18n` may run before handoff.
- Governed tasks follow `.agent/contracts/task-manifest.schema.json`:

```text
TRIAGED -> PLANNED -> IMPLEMENTING -> VALIDATING -> REVIEWING -> READY
                                      \-> FAILED -> IMPLEMENTING (bounded retry)
```

Multi-slice work uses `.agent/planning/{task-slug}/00-OVERVIEW.md` and `TASK-*.md` (`cogain-fast task-contract`).
`orchestrator`/`maintainer` own `gate-completion`; parallel work needs disjoint paths; `verifier` is read-only.

## Context Budget

Tracked in `.agent/contracts/context-budget.json`; run `cogain-fast report-context` before/after policy changes. Static byte/token counts are fallback estimates alongside runtime telemetry.

## Runtime Routing & Mode-Specific Loading

| Evidence / Scope | Agent | Procedure loading |
| --- | --- | --- |
| `backend/**`, C#, EF Core, API, DB, gRPC, broker | `backend-specialist` | `backend-development`; decision skills on demand |
| `frontend/**`, React, route, query, form, UI | `frontend-specialist` | `frontend-development`; decision skills on demand |
| Test-plan authoring & Red/Green locking | `test-author` | `testing-patterns` |
| Harness/tool/rule changes (`.agent/**`) | `harness-maintainer` | No preload; Rust tests + `install-harness-wiring.sh` |
| Architecture/technical design (`.planning/design/**`) | `architect` | `research` (delegates crawling to `researcher`) |
| Validation & invariant checks (explicit request) | `verifier` | `testing-patterns`, `code-reviewer` (verify only) |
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
- **LSP & UI-UX MCP**: `.agent/harness/lsp/` (Warm LSP `127.0.0.1:48991`, `cogain-lsp` / `cogain-mcp-bridge`, `CLOSED -> HALF_OPEN -> OPEN`); `.agent/harness/ui-ux/` (`cogain-ui-mcp` / `cogain-fast ui-mcp`).

New harness profiles take effect only in a new session.

## Core Runtime Tooling

- **`cogain-fast`** (`.agent/tools/cogain-fast/`), unified Rust runtime with 5 canonical verbs:
  - `cogain-lsp symbols`: định nghĩa symbol; `context`: `--early-cutoff`, `graph`, `keys`, `debt`, `why`, `hooks`, `inventory`; `check --files`: lỗi tĩnh tệp đổi.
  - `check`: Salsa Early Cutoff interface hashing, AST ratchets, i18n, Warm LSP, UI-Audit, narrow build/typecheck, `flock`-locked `ProofLedger`.
  - `run`: Read-only DB queries, HTTP probes, dev SQL, dev-server checks.
  - `edit-safe`: Deterministic `codemod`, `contract-gen`, `xform`, `ocelot-keys`, `service-versions`.
  - `ship`: Atomic commit/MR/tag pipeline with certificate verification.
- **Learning Loop (`L0 -> L4`) & 3-Tier Benchmarks**:
  - `cogain-fast feedback add` (`.planning/errors/FEEDBACK.jsonl`) & `friction add` / `summarize-friction` (`.agent/reports/agent-friction.jsonl`) enforce `L0 -> L4` fixes.
  - `bench-static` (Tier 1 guard/latency/context budget) & `session-bench` (Tier 2 transcript metrics) pair with E2E benchmarks (Tier 3).
- **`fastmut` (`cogain-mutate` v2)** (`.agent/tools/fastmut/`): single-file C# mutation testing (unit & Testcontainers) via multi-gen EnC (`MetadataUpdater.ApplyUpdate`), direct xUnit v2 runner, dirty-table Postgres reset, incremental coverage.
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

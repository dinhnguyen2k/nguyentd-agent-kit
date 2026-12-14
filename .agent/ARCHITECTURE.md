# Cogain Agent Architecture

**Updated:** 2026-12-11  
**Scope:** coding agents for the Cogain .NET 8 microservices and React/Vite monorepo

## Goal

Give an agent the smallest high-signal context that changes its decisions. Repository facts stay in rules/codebase docs, repeatable procedures stay in skills, and specialist profiles only route work.

## Canonical Layers

```text
Entry (AGENTS/CLAUDE/GEMINI)
  -> AI_RULES.md                         global invariants and precedence
  -> .agent/rules/{backend,frontend}.md path/domain invariants
  -> .agent/contracts/*                  agent registry and task handoff contracts
  -> .agent/agents/*.md                  role, routing, evidence policy
  -> .agent/skills/*/SKILL.md            task procedure loaded on demand
  -> .agent/knowledge/*                  skill lifecycle, freshness, MCP policy
  -> references/scripts/source code      conditional detail and executable checks
  -> .agent/evals/cases/*.json           observable behavior expectations
```

One concept has one owner. Other files link to that owner instead of copying it.

## Runtime Agent Registry

The machine-readable source for available runtime agents is
`.agent/contracts/agent-registry.json`. There are 6 standard worker/gate roles
(`backend-specialist`, `frontend-specialist`, `test-author`, `verifier`, `researcher`,
`reviewer`) coordinated by the control-plane `orchestrator`. A role mentioned in a
workflow is not an agent unless it is registered there and has a profile.

| Agent | Kind | Write boundary |
| ----- | ---- | -------------- |
| `orchestrator` | control | none |
| `backend-specialist` | worker | `backend/**` (excludes tests and Migrations) |
| `frontend-specialist` | worker | `frontend/**` (excludes tests) |
| `test-author` | worker | `backend/tests/**`, `frontend/**/__tests__/**`, `frontend/**/*.{test,spec}.{ts,tsx}` (tạm khóa tự động viết test theo `AI_RULES.md` §6) |
| `verifier` | gate | none (read-only tools) |
| `researcher` | gate | none (read-only + web tools + `cogain-fast inventory` + ephemeral `/tmp/` or `.agent/scratch/` read redirect) |
| `reviewer` | gate | none (read-only tools; opt-in on explicit user request) |

Production code workers focus on application code, narrow edits to existing in-domain tests broken by contract changes, and narrow regression tests inside existing `*UnitTests` / `Architecture.Tests` / `frontend/<app>/*.test.ts(x)` trees (rule R2); creating new test projects, IntegrationTests, or E2E specs remains owned by `test-author`. Pure unit/architecture tests (`*UnitTests* --filter`, `*Architecture.Tests*`, single Vitest file) are permitted for narrow verification, while integration/DB/E2E suites are restricted to `test-author` and `verifier` on explicit user request (rule R1). Per `AI_RULES.md` §6, Main may directly apply small edits (`<= 4` app files in 1 domain, `<= 40` actual delta lines, outside Red Zone).

Security, database, performance, documentation, and release are conditional
capabilities. They become separate agents only when a distinct permission boundary
and an independent evaluation justify the additional coordination cost.

## Task Lifecycle

Classify work before loading broad context or adding coordination:

| Tier | Default context and gate |
| --- | --- |
| `fast` | Source + nearest test/pattern; static LSP + narrow build/typecheck; test suites `ON-DEMAND ONLY` |
| `standard` | Selective rule/skill/context; static LSP + narrow build/typecheck; test suites `ON-DEMAND ONLY` |
| `governed` | Task Manifest, explicit ownership; independent `verifier` only on explicit user request |

Fast and standard lanes are preserved for routine, low-risk work without manifest
overhead. **Integration/DB/E2E test suites and destructive/release checks** (`*IntegrationTests*`,
`MasterDataImport`, `playwright test`, `eslint`, `ci-parity.sh`) are **ON-DEMAND ONLY** (`AI_RULES.md` §2):
they run only when the user explicitly requests the action by name. Narrow build/typecheck,
narrow pure unit tests (`*UnitTests* --filter`, `*Architecture.Tests*`, single Vitest file),
and `cogain-fast check-i18n` may run before handoff.

Only governed work follows the manifest contract in
`.agent/contracts/task-manifest.schema.json`:

```text
TRIAGED -> PLANNED -> IMPLEMENTING -> VALIDATING -> REVIEWING -> READY
                                      \-> FAILED -> IMPLEMENTING (bounded retry)
```

Single-slice work keeps a compact contract or checkpoint. Multi-slice work tracks
structured lifecycle in `.agent/planning/{task-slug}/00-OVERVIEW.md` and slice contracts
in `TASK-*.md` with `task-contract` blocks (validated by `cogain-fast task-contract`).
Governed task manifests are derived from canonical TASK metadata rather than edited by hand.

Task checkpoints and verification:
- Full CI verification runs on explicit user request or MR submission via `.agent/scripts/ci-parity.sh`.
- Explicit task-contract freeze/completion checkpoints (`gate-completion`) are owned by `orchestrator`/`maintainer`.
- Parallel work requires disjoint write paths. The verifier is read-only and returns `pass`,
  `fail`, or `blocked` with command evidence; it never repairs the source under review.

## Context Budget

Context cost is a quality and latency constraint. The tracked budget is
`.agent/contracts/context-budget.json`; run
`cogain-fast report-context` before and after policy changes.
The report measures static bytes and estimates tokens conservatively. Runtime token
usage, tool calls, validation outcome, and rework must be recorded when the harness
exposes them; byte estimates are a fallback, not a billing metric.

## Runtime Routing & Mode-Specific Loading

Routing maps evidence to specialists without unconditional skill preloading:

| Evidence / Scope                                       | Agent                  | Mode-specific procedure loading                            |
| ------------------------------------------------------ | ---------------------- | ---------------------------------------------------------- |
| `backend/**`, C#, EF Core, API, DB, gRPC, broker       | `backend-specialist`   | `backend-development`; decision skills on demand           |
| `frontend/**`, React, route, query, form, Tailwind, UI | `frontend-specialist`  | `frontend-development`; decision skills on demand          |
| Test authoring, test repair (paused per `AI_RULES.md` §6) | `test-author`        | `testing-patterns` (only when explicitly enabled)              |
| Validation & invariant checks (only on explicit request) | `verifier`           | `testing-patterns` (verification only)                       |
| Scoped investigation & evidence synthesis (read-only)  | `researcher`           | `research`                                                 |
| Opt-in diff review, risk and checklist audit (user request) | `reviewer`         | `code-reviewer`                                            |
| Cross-service or cross-app decision                    | Primary domain specialist; Main coordinates cross-domain contracts |
Specialists load minimal context: one baseline router plus one or two decision-changing skills.

## Project-Native Owners

| Concern                                   | Owner                        |
| ----------------------------------------- | ---------------------------- |
| BaseService lifecycle and extension seams | `cogain-baseservice-hooks`   |
| Excel import/export                       | `cogain-excel-import-export` |
| Aggregate child synchronization           | `cogain-child-sync`          |
| TanStack Query cache consistency          | `cogain-query-cache`         |
| React Hook Form/Zod boundaries            | `cogain-form-rhf-zod`        |
| Recurring repository failures             | `cogain-agent-gotchas`       |

Generic skills remain available for transferable knowledge, but they do not override current source code or project-native owners.

## Knowledge Lifecycle

`.agent/knowledge/skill-governance.json` records cleanup decisions, source trust tiers, crawler policy, MCP pilot policy, and eval cadence. Skills should keep stable procedures; current external facts should come from source references or read-only MCP tools at run time.

External knowledge follows this gate:

```text
evidence -> proposal -> eval -> human approval -> publish
```

LinkedIn, Facebook, forum, and feed content are discovery leads only. They must be corroborated against Cogain source/rules or official documentation before any skill change.

Quarantined skills are tracked in `.agent/knowledge/skill-governance.json` (with `reason` and `ownerAfterCleanup`); dead skill files under `.agent/quarantine/skills/` are cleaned up from disk and excluded from active auto-discovery.

## Multi-Harness Layout

`.agent/` is canonical. Harness directories use links and generated wiring rather than copied trees:

- `.agents/skills -> ../.agent/skills`
- `.codex/skills -> ../.agent/skills`
- `.claude/skills -> ../.agent/skills` and `.claude/rules/*.md -> ../../.agent/rules/*.md` (only `paths:`-scoped rules, managed by `.agent/scripts/install-harness-wiring.sh`)
- `.claude/agents/{backend-specialist,frontend-specialist,test-author,verifier,researcher,reviewer}.md -> ../../.agent/agents/*.md` (`verifier`, `reviewer`, and `researcher` omit write tools)
- `.omp/agents/*.md` (generated from `.agent/harness/omp/agents/` headers and `.agent/agents/` bodies via `.agent/scripts/install-harness-wiring.sh`)
- `.agent/harness/ui-ux/` (`run-ui-ux-mcp.sh` / `install-ui-ux-mcp.sh` wrappers delegating UI-UX MCP, `cogain-fast ui` CLI, and post-edit TSX static diagnostics to `cogain-fast`)

New harness profiles take effect only in a new session; live profiles in an active session are not dynamically modified.

## Quality Gates

Run:

```bash
cogain-fast validate-system
```

The validator checks skill frontmatter/names, local reference links, cross-skill references, specialist skill dependencies, eval coverage, prompt-size warnings, and harness links. Use `cogain-fast validate-system --write-catalog` after adding/removing a skill to regenerate `.agent/SKILLS.md` and validate. No catalog count claim is made before authorized generation proves actual metadata.

Behavior cases live in `.agent/evals/cases/`. Static validation proves the package is connected; behavior evals prove instructions improve decisions. Model and routing evaluations run in isolated agent sessions using canonical cases before publishing changes to skills, models, or MCP configuration.
## Design Decisions

- Concision is not minimal knowledge: keep non-obvious project procedures, but disclose detailed references only when needed.
- File size is a diagnostic, not a target. Do not inflate a skill to match another repository's average KB.
- More agents are not inherently better. Use the two domain specialists by default; introduce an additional role only when independent evaluation or a distinct permission boundary proves useful.
- External library skills should be version-aligned and explicitly trusted. TanStack Intent may be adopted after reviewing its allowlist and generated changes; it is not run automatically by an agent.
- MCP starts with Microsoft Learn and GitHub read-only. Add other MCP servers only after scoped review; do not give MCP tools production write authority or direct canonical skill-write authority.

These decisions align with Anthropic's context-engineering guidance, Microsoft Agent Framework progressive disclosure, Addy Osmani's skill anatomy/eval conventions, Aaron Stannard's retrieval-led .NET skills, and TanStack Intent's versioned package knowledge:

- https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents
- https://www.anthropic.com/engineering/building-effective-agents
- https://learn.microsoft.com/en-us/agent-framework/agents/skills
- https://github.com/addyosmani/agent-skills/blob/main/docs/skill-anatomy.md
- https://github.com/Aaronontheweb/dotnet-skills
- https://tanstack.com/intent/latest/docs/overview

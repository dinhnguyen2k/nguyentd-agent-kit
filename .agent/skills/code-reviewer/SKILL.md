---
name: code-reviewer
description: "Use for evidence-backed security, performance, reliability, maintainability, and production-risk review of code or a technical decision."
metadata:
  version: "5.0.0"
---

# Cogain Code & Risk Reviewer

## Intent Boundaries
- Owns Cogain review rubric (D1-D11), fixed-point two-axis diff review (Standards vs Spec, see [Two-Axis Prompts](references/two-axis-prompts.md)), security/architecture risk review, UI-UX blocking audit (`D11` for `frontend/**`), and on-demand verification briefing.
- Read-only; never auto-run validation commands (`AI_RULES.md` §2).
- UI findings must apply [Checklist UI-UX](references/checklist/ui-ux.md) + [UI Review Taxonomy](references/ui-review-taxonomy.md) + `cogain-fast ui-audit --strict`.

## Cogain Review Rubric (D1-D11)
| # | Criterion | Severity |
| --- | --- | --- |
| D1 | Data integrity, transaction/retry safety, non-breaking migration | Blocker |
| D2 | Boundary discipline (`allowed_paths`) & BE <-> FE parity (`domain-parity`) | Blocker |
| D3 | Reuse existing shared helpers/components/hooks when contracts match; avoid both reinventing capabilities and flag-driven forced reuse (`solution-complexity.md`) | Major |
| D4 | Zero guessed code or silent fallbacks (`?? ''`, `as unknown as`, `catch {}`) | Blocker |
| D5 | Clean layer, `BaseService` / `AggregateShape`, `FluentValidation` (stateless DTO rules), `partial` Service (`#region`) & proportional boundaries (`solution-complexity.md`) | Major |
| D6 | Performance: avoid N+1 queries/requests, paginate large reads, no heavy load before branching/filtering, no whole-catalog RPC to resolve few IDs (`performance-profiling` §0) | Major |
| D7 | Core business invariants preserved (money, permissions, stock, status) | Blocker |
| D8 | Explicit errors (`Result.Failure` / Query error state), no swallowed exceptions | Major |
| D9 | Security: `[HasPermission]`, `X-Employee-Id`, parameterized SQL (`FromSqlInterpolated`), `DOMPurify` for dynamic HTML, secret/PII masking in Serilog | Blocker |
| D10 | Technical debt triage: fix irreversible flaws now; log local debt to `CONCERNS.md` | Minor |
| D11 | UI-UX & Design System Fidelity (surface-fit, `@shared` primitives, semantic tokens, anti-slop, WorkItem header actions via `useWorkItemActions`, cohesive co-location per `solution-complexity.md`, `ui-audit` / Visual Gate when requested) | Blocker |

## Risk-Surface Gates (Apply only to touched surfaces)
- **External HTTP/gRPC/Redis**: enforce explicit timeout, bounded transient retry only (no retry on validation/duplicate), circuit-break/degrade cleanly, offload heavy batch jobs instead of blocking HTTP requests.
- **DB & Consistency**: keep external HTTP/gRPC calls *outside* DB write transactions; verify idempotency and outbox/compensation for cross-service writes; unique soft-delete indexes require `.HasFilter("\"deleted_date\" IS NULL")`.
- **Stateless & Scale**: no process-memory/static mutable workflow state (`AsyncLocal`/mutable Dicts on Scoped services); distributed lock/idempotency for multi-replica jobs.

## Focused Checklists (`references/checklist/`)
1. [Correctness](./references/checklist/correctness.md) (incl. `Blast Radius B1..B5` for high-risk/governed changes & `Legitimate-State Test`) | 2. [Security](./references/checklist/security.md) | 3. [Code Quality](./references/checklist/code-quality.md) (incl. 3-branch warning comment rule) | 4. [UI-UX](./references/checklist/ui-ux.md)

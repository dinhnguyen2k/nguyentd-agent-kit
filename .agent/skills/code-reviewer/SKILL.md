---
name: code-reviewer
description: "Use for evidence-backed security, performance, reliability, maintainability, and production-risk review of code or a technical decision."
metadata:
  version: "5.0.0"
---

# Cogain Code & Risk Reviewer

## Intent Boundaries
- Owns Cogain review rubric (D1-D10) and canonical risk checklists for explicitly requested diff, design, decision, or health reviews.
- Fixed-point diff review (`HEAD` vs ref): use `[skill:code-review]` keeping Standards and Spec axes separate.
- Governed verification / review briefing: use `[skill:requesting-code-review]`. Read-only; never auto-run validation commands (`AI_RULES.md` §2).
- UI findings must apply [UI Review Taxonomy](../code-review/references/ui-review-taxonomy.md).

## Cogain Review Rubric (D1-D10)
| # | Criterion | Severity |
| --- | --- | --- |
| D1 | Data integrity, transaction/retry safety, non-breaking migration | Blocker |
| D2 | Boundary discipline (`allowed_paths`) & BE <-> FE parity (`domain-parity`) | Blocker |
| D3 | Reuse existing shared helpers/components/hooks (no duplicate conventions) | Major |
| D4 | Zero guessed code or silent fallbacks (`?? ''`, `as unknown as`, `catch {}`) | Blocker |
| D5 | Clean layer & `BaseService` / `AggregateShape` boundaries | Major |
| D6 | Performance: avoid N+1 queries/requests, paginate large reads | Major |
| D7 | Core business invariants preserved (money, permissions, stock, status) | Blocker |
| D8 | Explicit errors (`Result.Failure` / Query error state), no swallowed exceptions | Major |
| D9 | Security: `[HasPermission]`, `X-Employee-Id`, rate-limits, secret/PII safety | Blocker |
| D10 | Technical debt triage: fix irreversible flaws now; log local debt to `CONCERNS.md` | Minor |

## Focused Checklists (`references/checklist/`)
1. [Correctness](./references/checklist/correctness.md) | 2. [Security](./references/checklist/security.md) | 3. [Performance](./references/checklist/performance.md) | 4. [Code Quality](./references/checklist/code-quality.md)
5. [Testing](./references/checklist/testing.md) | 6. [Documentation](./references/checklist/documentation.md) | 7. [Logic & Hallucinations](./references/checklist/logic-hallucinations.md) | 8. [Prompt Engineering](./references/checklist/prompt-engineering-review.md)

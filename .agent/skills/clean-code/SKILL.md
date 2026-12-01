---
name: clean-code
description: "Use when reviewing or refactoring code for clarity, duplication, over-engineering, failure modes, or maintainability."
metadata:
  category: "development"
  version: "5.0.0"
  layer: "master-skill"
---

# Clean Code - Pragmatic Standards

`AI_RULES.md` and domain rules take precedence over this skill. Inspection is read-only; implementation covers only requested scope and `allowed_paths`, never auto-running build/lint/tests (`AI_RULES.md` §2).

## Critique Ladder (Highest Level First)

| # | Level | Core Question |
|---|-------|---------------|
| **1** | **Problem** | Is this the real root cause, or a symptom? |
| **2** | **Requirement** | What is the exact invariant and edge case? |
| **3** | **Design** | Who owns state? Failure mode on retry, partial write, concurrent edit? |
| **4** | **Implementation** | Naming, nesting, duplication, size |
| **5** | **Operation** | Migration/rollback safety and 100x data cost |

## Raising an Objection (`BLOCK` / `FLAG` / `NOTE`)
- Every `BLOCK` (data loss, security, broken caller) or `FLAG` (hidden coupling, N+1, silent failure) needs a concrete failure scenario (`inputs -> wrong outcome`) with `file:line`; otherwise it is a `NOTE`.
- Inspect affected callers (`bash .agent/scripts/cogain-fast.sh inventory --mode callers`) before changing shared symbols; escalate out-of-boundary caller updates to Main/user.
- For bulk deterministic refactors, prefer `[skill:codemod]` (`bash .agent/scripts/cogain-fast.sh codemod`) over repetitive manual edits.

## On-Demand Modules
- Heuristics, counter-forces & pre-handoff self-check: [Heuristics](references/heuristics.md)
- Deep failure-mode sweep & disagreement resolution: [Critical Review Protocol](sub-skills/critical-review-protocol.md)
- Authorized validation script selection: [Agent Script Mapping](sub-skills/agent-script-mapping.md)
- Script output handling: [Script Output Handling](sub-skills/script-output-handling-read-summarize-ask.md) ([Errors](sub-skills/errors-found-x-items.md), [Warnings](sub-skills/warnings-y-items.md), [Passed](sub-skills/passed-z-items.md))

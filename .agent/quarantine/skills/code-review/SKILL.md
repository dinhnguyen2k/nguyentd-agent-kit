---
name: code-review
description: "Review the changes since a fixed point (commit, branch, tag, or merge-base) along two axes: Standards (does the code follow this repo's documented coding standards?) and Spec (does the code match what the originating issue/spec asked for?). Runs both reviews in parallel sub-agents and reports them side by side. Use when the user wants to review a branch, a PR, work-in-progress changes, or asks to \"review since X\"."
metadata:
  category: "engineering"
  source: "https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock)"
---

# Two-Axis Diff Review

Run ONLY when explicitly requested for a fixed-point diff review (`HEAD` vs fixed point). Read-only; validation requires separate authorization. Risk checklists live in [code-reviewer](../code-reviewer/SKILL.md); governed verification lives in [requesting-code-review](../requesting-code-review/SKILL.md).

## 5-Step Procedure
1. **Pin fixed point**: verify `git rev-parse <fixed-point>` and non-empty `git diff <fixed-point>...HEAD` + `git log <fixed-point>..HEAD --oneline`.
2. **Locate spec**: check commit refs (`#123`, `!67`), user-passed path, or `docs/` / `.agent/planning/`; if absent, ask user or note "no spec available".
3. **Locate standards**: collect relevant repo rules + Cogain standards + smell baseline in [two-axis-prompts.md](references/two-axis-prompts.md) (and [ui-review-taxonomy.md](references/ui-review-taxonomy.md) when UI is touched).
4. **Inspect both axes separately**: run Standards and Spec independently (in parallel read-only sub-agents only if requested, otherwise in-process without mixing criteria) using prompt briefs in [two-axis-prompts.md](references/two-axis-prompts.md).
5. **Aggregate without merging**: report `## Standards` and `## Spec` side by side plus a one-line summary (total findings and worst issue per axis) so one axis never masks the other.

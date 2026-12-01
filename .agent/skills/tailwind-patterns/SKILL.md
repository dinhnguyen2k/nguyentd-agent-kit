---
name: tailwind-patterns
description: Applies Tailwind CSS v4 utilities, tokens, variants, and responsive composition. Use when changing Tailwind architecture or reusable styling patterns; not for isolated class edits.
metadata:
  category: design
  version: 5.0.0
---

# Tailwind CSS v4 Patterns

Always check the target app's semantic CSS tokens (`:root`/`.dark`/`@theme`) via `bash .agent/scripts/cogain-fast.sh ui palette <app>` before styling; avoid hardcoded palette colors (`bg-red-500`, hex literals) outside PDF/charts.

## Reference
- Consolidated Tailwind v4 guide (theme, dark mode, containers, grid/flex, OKLCH, transitions): [Tailwind v4 Patterns](references/tailwind-v4-patterns.md)

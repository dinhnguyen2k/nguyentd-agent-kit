---
name: testing-patterns
description: Selects unit, integration, contract, and mocking strategies with meaningful assertions. Use when adding regression coverage or designing a test boundary; not for browser-only E2E work.
metadata:
  category: quality
  version: 5.0.0
---

# Testing Patterns

Choose the narrowest level (Unit > Integration > E2E) that proves the invariant; apply Arrange -> Act -> Assert (AAA).
Never edit test files outside `test-author`, and never run test suites without explicit user authorization (`AI_RULES.md` §2, §6).

## On-Demand References
- Strategy, unit/integration selection & setup: [Unit & Integration Strategy](references/dotnet-xunit-patterns.md)
- Mocking boundaries, naming & assertions: [Mocking & Assertions](references/frontend-vitest-patterns.md)

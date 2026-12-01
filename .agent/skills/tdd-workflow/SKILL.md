---
name: tdd-workflow
description: "Use when writing a test first, making it pass minimally, and refactoring while preserving behavior."
metadata:
  category: "development"
  version: "5.0.0"
  layer: "master-skill"
  source: "Includes knowledge from https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock), tdd-workflow and tdd-master-workflow."
---

# TDD Workflow (RED -> GREEN -> REFACTOR)

`AI_RULES.md` §2, §6 and `.agent/rules/test-enforcement.md` govern test authorship (`test-author`) and execution (on-demand only).

## Single-Slice Cycle
1. **Before**: inspect requirement, flow, nearest tests, and agree public seam via [seams-and-quality.md](references/seams-and-quality.md).
2. **RED**: `test-author` writes the smallest test for one behavior slice from spec (report RED as unobserved unless execution was authorized).
3. **GREEN**: production writer implements minimal safe behavior satisfying contract & invariants.
4. **REFACTOR**: clean structure without altering contract; report `test-spec-conflict` if an existing test contradicts spec rather than weakening assertions.

## References
- Consolidated RED/GREEN/REFACTOR & role handoff rules: [RED-GREEN-REFACTOR Rules](references/red-green-refactor-rules.md)
- [Seam approval & quality](references/seams-and-quality.md) | [Test examples](references/tests.md) | [Mocking](references/mocking.md) | [Naming & AAA](references/unit_test_naming_convention.md) | [Legacy helper note](references/helper-semantics.md)

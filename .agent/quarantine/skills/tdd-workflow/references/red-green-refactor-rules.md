# RED-GREEN-REFACTOR Rules & Role Handoff


---

# GREEN Phase Rules

- Don't write unneeded code
- Avoid speculative optimization without discarding required safety or integrity.
- Implement the specified behavior minimally; test results are observed only through authorized execution.

---

See [the canonical cycle](../SKILL.md) for the REFACTOR phase.

---

# Minimum Code

| Principle | Meaning |
|-----------|---------|
| **YAGNI** | You Aren't Gonna Need It |
| **Simplest thing** | Write the minimum to pass |
| **No speculative optimization** | Preserve required correctness, safety and existing architecture |

---

# Multi-Agent Pattern

| Agent | Role |
|-------|------|
| test-author | Write tests for the agreed contract (RED); own all actual test-file edits |
| Production writer | Implement the agreed behavior (GREEN) and behavior-preserving refactoring |
| Authorized verifier | Execute only explicitly authorized checks and report observed results |

---

The approved specification is the source of expected behavior, not an existing test that contradicts it.
Report `test-spec-conflict` rather than changing production behavior to satisfy a conflicting test.
Do not spawn agents solely because this table lists roles; follow repository delegation rules.

---

# RED Phase Rules

- Write the test before implementation; confirm its expected failure only when execution is explicitly authorized.
- Test name describes expected behavior
- One coherent behavior per test; use the assertions needed to prove that behavior.

---

See [the canonical cycle](../SKILL.md) for the GREEN phase.

---

# REFACTOR Rules

- Preserve behavior and existing test expectations; green status requires observed, authorized test execution.
- Small incremental changes
- Do not commit unless the user explicitly requests it.

---

## 6. AAA Pattern

Every test follows:

| Step | Purpose |
|------|---------|
| **Arrange** | Set up test data |
| **Act** | Execute code under test |
| **Assert** | Verify expected outcome |

---

## 7. When to Use TDD

| Scenario | TDD Value |
|----------|-----------|
| New feature | High |
| Bug fix | High (write test first) |
| Complex logic | High |
| Exploratory | Low (spike, then TDD) |
| UI layout | Low |

---

## 8. Test Prioritization

| Priority | Test Type |
|----------|-----------|
| 1 | Happy path |
| 2 | Error cases |
| 3 | Edge cases |
| 4 | Performance |

---

## 9. Anti-Patterns

| ❌ Don't | ✅ Do |
|----------|-------|
| Skip the RED phase | Watch test fail first |
| Write tests after | Write tests before |
| Over-engineer initial | Keep it simple |
| Multiple asserts | One behavior per test |
| Test implementation | Test behavior |

---

## 10. AI-Augmented TDD

---

# What to Improve

| Area | Action |
|------|--------|
| Duplication | Reuse or extract only when contracts and reasons to change match |
| Naming | Make intent clear |
| Structure | Improve organization |
| Complexity | Simplify logic |

---

# What to Write

| Focus | Example |
|-------|---------|
| Behavior | "should add two numbers" |
| Edge cases | "should handle empty input" |
| Error states | "should throw for invalid data" |

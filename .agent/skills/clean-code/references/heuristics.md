# Clean Code Heuristics, Counter-Forces & Self-Check

## When The Rules Are Wrong (Counter-Forces)

| Principle | Cost when over-applied | Prefer the opposite when |
|---|---|---|
| **DRY** | Couples unrelated callers through shared abstraction | Coincidental shape today, different reasons to change (wait for 3rd real occurrence) |
| **SRP** | Shatters one workflow across 8 tiny files | Steps always execute together and never vary independently |
| **KISS** | Simple-now forces rewrite under known concurrency/auth/multi-tenant constraints | Complexity is already funded by a hard invariant |
| **YAGNI** | Deletes cheap seams at I/O edges, migration reversibility, versioned APIs | Reversal cost is asymmetric (data loss, stored formats, public contracts) |
| **Guard clauses** | 12 early returns obscure a genuine decision tree | Conditions form a structured state matrix |

## Naming, Function & Structure Conventions
- **Names**: reveal intent (`userCount`), verb+noun functions (`getUserById()`), boolean questions (`isActive`, `canEdit`), `SCREAMING_SNAKE` constants.
- **Functions**: keep single-purpose, flat (max 2 nesting levels via guard clauses), avoid unexpected input mutation.
- **AI Coding Discipline**: inspect actual callers/imports before changing shared modules; report out-of-boundary caller updates to Main/user instead of shipping broken cutovers; never invent symbols/defaults/contracts.

## Pre-Handoff Checklist
1. Every changed line traces to the user request within `allowed_paths`; unrelated user changes remain untouched.
2. Highest Critique Ladder level checked (L1 Problem -> L2 Requirement -> L3 Design/Concurrency/Retry -> L4 Implementation -> L5 Operation).
3. Claim `verified` only with authorized command evidence; otherwise report `Validation: not run - not requested`.

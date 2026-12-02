# Two-Axis Review Prompts & Fowler Smell Baseline

## Smell Baseline (Judgement Calls Only — Repo Standards Always Override)
- **Mysterious Name** -> rename to reveal intent.
- **Duplicated Code** -> extract shared shape if non-coincidental.
- **Feature Envy** -> move logic onto the data it inspects.
- **Data Clumps / Primitive Obsession** -> bundle coherent fields or type.
- **Repeated Switches** -> replace with map or polymorphism.
- **Shotgun Surgery / Divergent Change** -> align module boundaries by reason to change.
- **Speculative Generality / Middle Man** -> remove unused hooks or thin pass-throughs.
- **Message Chains / Refused Bequest** -> wrap deep walks; prefer composition.

## Sub-Agent Brief Templates
- **Standards brief**: include `git diff <fixed-point>...HEAD`, commit list, repo standards paths + smell baseline above; ask for `(a)` hard standard breaches with `file:line`, `(b)` baseline smell judgement calls (<400 words, skip tooling-enforced items).
- **Spec brief**: include diff command, commit list, and spec path/text; ask for `(a)` missing/partial requirements, `(b)` unrequested scope creep, `(c)` wrong behavior vs spec (<400 words).

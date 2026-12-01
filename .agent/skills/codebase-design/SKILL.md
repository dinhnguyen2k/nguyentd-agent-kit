---
name: codebase-design
description: Shared vocabulary for designing deep modules. Use when the user wants to design or improve a module's interface, find deepening opportunities, decide where a seam goes, make code more testable or AI-navigable, or when another skill needs the deep-module vocabulary.
metadata:
  category: "engineering"
  source: "https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock)"
---

# Codebase Design

Design **deep modules**: rich behaviour behind a small interface at a clean seam, testable through that interface.

## Core Principles
1. **Depth is a property of the interface, not the implementation**: hide complexity inside; keep internal seams private.
2. **The deletion test**: if deleting a module makes complexity vanish, it was a shallow pass-through.
3. **The interface is the test surface**: callers and tests cross the same seam; if tests must reach *past* the interface, move or deepen the seam.
4. **One adapter = hypothetical seam; two adapters = real seam**: never add an abstraction layer until variation is concrete.
5. **Interface design questions**: Can we reduce methods? Simplify params? Return values instead of mutating? Accept dependencies instead of constructing I/O inline?

## References
- Exact vocabulary (`Module`, `Interface`, `Depth`, `Seam`, `Adapter`, `Leverage`, `Locality`) & testability examples: [Glossary](references/glossary.md)
- Deepening a cluster given its dependencies: [DEEPENING.md](DEEPENING.md)
- Comparing radically different interface designs: [DESIGN-IT-TWICE.md](DESIGN-IT-TWICE.md)

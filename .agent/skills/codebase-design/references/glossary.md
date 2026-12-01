# Deep Modules Glossary & Testability Examples

## Glossary (Exact Terms)
- **Module**: anything with an interface and an implementation (function, class, package, or slice).
- **Interface**: everything a caller must know (types, invariants, ordering, error modes, config, performance).
- **Implementation / Adapter**: body behind the interface vs concrete slot-filler at a seam.
- **Depth**: leverage at the interface (behaviour per unit of interface callers/tests must learn).
- **Seam**: place where behaviour can be altered without editing at that site.
- **Leverage & Locality**: callers get depth; maintainers get single-place fixes.

## Deep vs Shallow
- **Deep**: small interface (few methods, simple params) + rich hidden implementation.
- **Shallow**: large interface + pass-through implementation (fails the deletion test).

## Designing for Testability
1. **Accept dependencies, don't instantiate concrete I/O inside.**
2. **Return computed results rather than mutating inputs when pure logic suffices.**
3. **Keep interface surface small**: fewer methods and params mean fewer brittle mocks.
4. **Rejected framings**: depth is NOT implementation-to-interface line ratio; "Interface" is NOT just a TypeScript `interface`; say "seam" or "interface" instead of DDD "boundary".

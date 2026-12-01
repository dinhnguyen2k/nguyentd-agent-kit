# Agent → Script Mapping

| Agent | Script | Command |
|-------|--------|---------|
| **backend-specialist** | LINQ/collection scan | `cogain-fast scan-linq` |
| **researcher** | Codebase & Git inventory | `cogain-fast inventory` |
| **reviewer** | Cross-service caller inventory | `cogain-fast inventory --mode callers` |
| **verifier** | Agent-system validation | `cogain-fast validate-system` |

Only scripts that exist in the repository are listed here. Frontend browser,
security, migration, and performance checks must use the target package's actual
commands or an explicitly added, validated script; do not invent a runner path.

---

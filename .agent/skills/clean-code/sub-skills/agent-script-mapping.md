# Agent → Script Mapping

| Agent | Script | Command |
|-------|--------|---------|
| **backend-specialist** | LINQ/collection scan | `bash .agent/scripts/cogain-fast.sh scan-linq` |
| **researcher** | Codebase & Git inventory | `bash .agent/scripts/cogain-fast.sh inventory` |
| **reviewer** | Cross-service caller inventory | `bash .agent/scripts/cogain-fast.sh inventory --mode callers` |
| **verifier** | Agent-system validation | `bash .agent/scripts/cogain-fast.sh validate-system` |

Only scripts that exist in the repository are listed here. Frontend browser,
security, migration, and performance checks must use the target package's actual
commands or an explicitly added, validated script; do not invent a runner path.

---

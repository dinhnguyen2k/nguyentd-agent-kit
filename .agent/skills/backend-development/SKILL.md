---
name: backend-development
description: Routes implementation, debugging, review, and design work for Cogain .NET 8 microservices. Use for backend/**, APIs, services, EF Core, PostgreSQL, gRPC, MassTransit, authorization, transactions, and backend tests.
metadata:
  category: engineering
  version: 2.1.0
  layer: project-router
---

# Backend Development (Router)

`AI_RULES.md`, `.agent/rules/backend.md`, source code, and project-native skills own detailed rules.

## Route the Task
| Evidence in request or touched code | Primary Owner |
| --- | --- |
| CRUD chứng từ, bước HR xác nhận, báo cáo kỳ lương | `[skill:cogain-screen-archetypes]` |
| `BaseService`, CRUD hooks, AutoFilter, lifecycle | `[skill:cogain-baseservice-hooks]` |
| ClosedXML, import/export, Excel template | `[skill:cogain-excel-import-export]` |
| `AggregateShape`, child collections, `BuildIncomingGraph` | `[skill:cogain-child-sync]` |
| PostgreSQL schema/index/query plan/read-only DB probe | `[skill:postgresql]` |
| API/luồng mới nạp danh sách lớn, gọi gRPC liên dịch vụ, xuất file/batch; hoặc đo hiệu năng | `[skill:performance-profiling]` |
| API shape, `.proto` compatibility, GET probe, enum parity | `[skill:api-patterns]` |
| Unit/integration test strategy | `[skill:testing-patterns]` |
| Recurring repo failure / cross-service architecture | `[skill:cogain-agent-gotchas]` |

## Execution Discipline
- Load the smallest skill set satisfying mandatory triggers; inspect affected source, callers (`cogain-fast inventory --mode callers`), and verified `archetype-exemplars.json` (`AI_RULES.md` §3: distinguish Runtime Fact from Pattern Authority; never blindly copy unvetted neighbor patterns).
- Workers implement settled recipes within `allowed_paths`; return `file:line`, expected/actual, and open decision to Main on missing design or source mismatch.
- Never invent endpoints/hooks/contracts, never assume local rollback reverses remote writes, never auto-run test suites (`dotnet test`) or `update-db` (`AI_RULES.md` §2, §6); compile affected service via `cogain-lsp check` and `backend/fast-build.sh <Svc>.API.csproj` after edits.

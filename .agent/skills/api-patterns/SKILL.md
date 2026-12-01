---
name: api-patterns
description: Guides API shape, compatibility, versioning, errors, pagination, and contract trade-offs. Use when designing or changing an API contract; not for routine endpoint implementation that preserves an existing contract.
metadata:
  category: architecture
  version: 5.0.0
---

# API Patterns & Contract Inspection

Cogain defaults to REST (`Result<T>` / `PagedResult<T>`, `api/v{version:apiVersion}/[controller]`) plus gRPC (`.proto`) via `OcelotApiGw`.

## 1. Reusable Contract & Probe CLIs (`cogain-fast` + `scripts/`)
```bash
# Kiểm tra BE <-> FE enum parity ([Description], lệch số nguyên, enum trùng ở app FE)
bash .agent/scripts/cogain-fast.sh check-parity enums --json

# Kiểm tra thay đổi .proto là backward-compatible hay breaking so với develop
bash .agent/scripts/cogain-fast.sh check-parity proto --base origin/develop --json

# Gọi thử endpoint GET loopback dev (chỉ đọc, no-redirect, kiểm AutoFilter params, redact secret)
node .agent/skills/api-patterns/scripts/cogain-api.mjs get --url http://localhost:5000/api/... --check-autofilter --json
```

## 2. Design Decision Checklist
- Identify consumers first (UI app, sibling microservice via gRPC, or external integration).
- Keep response envelopes consistent (`Result<T>` / `PagedResult<T>`, HTTP 400 for business validation); never invent endpoints or expose raw internal exceptions.
- Check backward compatibility before removing/renaming fields or changing field numbers (`.proto`), and update `RequiredServiceVersions` / `REQUIRED_BACKEND_VERSIONS` when bumping service floor.
- Related: `[skill:backend-development]`, `[skill:postgresql]`, `[skill:security]`.

## 3. Modules (Load On Demand)
[api-style](api-style.md) | [rest](rest.md) | [response](response.md) | [versioning](versioning.md) | [auth](auth.md) | [rate-limiting](rate-limiting.md) | [documentation](documentation.md) | [security-testing](security-testing.md)

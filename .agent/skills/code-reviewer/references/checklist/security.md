# Security (Cogain)

- [ ] Input validated via `AbstractValidator<TDto>` (BE) / Zod (FE) and sanitized at boundary
- [ ] Parameterized SQL only (`FromSqlInterpolated`, EF LINQ; no `FromSqlRaw($"...")`)
- [ ] A01: mọi đường đọc cùng dữ liệu (id, ids, paged, all, dropdown, export, hub, gRPC) có cùng mức kiểm quyền không? (`[HasPermission("Resource", Action)]`, `X-Employee-Id`, `CanAccessRecordAsync`, không IDOR)
- [ ] No XSS (`DOMPurify` for dynamic HTML), no open redirect, safe file upload validation
- [ ] No hardcoded secrets, tokens, credentials, or unmasked PII in logs/code

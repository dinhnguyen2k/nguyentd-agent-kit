# Security (Cogain)

- [ ] Input validated via `AbstractValidator<TDto>` (BE) / Zod (FE) and sanitized at boundary
- [ ] Parameterized SQL only (`FromSqlInterpolated`, EF LINQ; no `FromSqlRaw($"...")`)
- [ ] Authz enforced (`[HasPermission("Resource", Action)]`, `X-Employee-Id`, `CanAccessRecordAsync`, no IDOR)
- [ ] No XSS (`DOMPurify` for dynamic HTML), no open redirect, safe file upload validation
- [ ] No hardcoded secrets, tokens, credentials, or unmasked PII in logs/code

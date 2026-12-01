# Procedures by Ecosystem

#### Node.js / TypeScript (Cogain Frontend)
1. **Default Fast-Path (On-Demand Only):** Use `bash frontend/fast-check.sh <app> --quick` for single-app typechecks (~1s warm native `tsgo`), `bash frontend/fast-check.sh <app>` for single-app TS + Vite fast-check (add `--routes` only if routes changed), and `bash .agent/scripts/ci-parity.sh` for multi-target checks (already fast-by-default).
2. **Manual Debug Flags (Never Auto-Enable):** Only pass `--prod-parity`, `--tsc`, `--tsc-build`, `--cold`, or `--strict` if the user explicitly requests CI-compiler or production-bundler debugging.

#### .NET 8 / MSBuild (Cogain Backend)
1. **Default Fast-Path (On-Demand Only):** Use `bash backend/fast-build.sh backend/src/Services/<Svc>/<Svc>.API/<Svc>.API.csproj` for a single service (~2.6s warm) or `bash backend/fast-build.sh` for `.local-aspire/dev-run.slnf` (uses MSBuild `-m`, `DOTNET_CLI_USE_MSBUILD_SERVER=1`, and SHA-256 restore stamps without default `-graph`).
2. **Full Solution (Only When Needed):** Add `--sln` on `fast-build.sh` only when explicitly asked to include `*.Migrations`, or pass `-v q` on test `.csproj` builds (without hardcoded `--no-restore`).

#### Python
1. **Linter (Ruff):** `ruff check "path" --fix`
2. **Security (Bandit):** `bandit -r "path" -ll`
3. **Types (MyPy):** `mypy "path"`

## The Quality Loop - Only After Explicit Validation Authorization
1. **Write/Edit Code**
2. **Run Audit:** Run only the narrowest authorized ecosystem validation command.
3. **Analyze Report:** Inspect any compiler, bundler, or static analyzer errors directly from tool output.
4. **Fix & Repeat:** Handing off failed validation without reporting is NOT allowed.

## Error Handling
- If `fast-build.sh` or `fast-check.sh` fails: Inspect the exact compiler/bundler error lines before editing.
- If `ci-parity.sh` is requested before merge: Keep fast-by-default cache/identity separation intact.

---
**Strict Rule:** Do not claim a validation passed unless the command actually ran and passed after the final edit. Implementation may be handed off as `implemented - validation not requested`.

---

## Scripts

| Script | Purpose | Command |
|--------|---------|---------|
| `backend/fast-build.sh` | Fast local .NET 8 build | `bash backend/fast-build.sh [csproj\|--sln]` |
| `frontend/fast-check.sh` | Fast incremental `tsgo` + Vite check | `bash frontend/fast-check.sh <app> [--quick]` |
| `.agent/scripts/ci-parity.sh` | Fingerprint-cached fast pre-merge gate | `bash .agent/scripts/ci-parity.sh [--base <ref>] [--scope <path>]` |

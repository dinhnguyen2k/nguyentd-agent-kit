---
name: playwright-skill
description: 'Use when testing or automating browser behavior with Playwright, including authenticated Cogain screens, forms, screenshots, responsive checks, CDP performance profiling, and UI visual gates.'
metadata:
  version: '5.0.0'
---

# Playwright Browser & UI Gate

Prefer the reusable Cogain CLIs over writing ad-hoc temporary scripts.

## 1. Mandatory Video Evidence Protocol (No Video = Unverified)

Every Playwright verification run MUST record a real `.webm` session video for independent inspection. Reporting "tested with Playwright" or `PASS` without a verifiable video artifact + SHA-256 is prohibited.

1. **`cogain-browser.cjs probe`**: automatically records a `.webm` video (custom `--video <file.webm>` or `.agent/scratch/playwright-videos/<app>-<ts>.webm`) and returns `video: { path, sha256, bytes }`. Attach that exact path + SHA-256 in your report.
2. **`run-ui-gate.cjs capture` / `review`**: automatically records `<out>/session.webm`, embeds `video: { path: "session.webm", sha256, bytes }` into `evidence.json`, and requires `--video <sha256>` when running `review`. Missing/corrupt video fails `validate-ui-evidence`.
3. **Custom script fallback (`run.js`)**: must pass `recordVideo: { dir: '.agent/scratch/playwright-videos', size: { width: 1440, height: 900 } }` to `browser.newContext(...)`, keep `const video = page.video()`, call `await context.close()` before `await video.path()`, and cite the saved `.webm` path + SHA-256 in the report.

## 1A. Seed dữ liệu dev để test chức năng thật

- Khi DB dev chưa có dữ liệu đáp ứng chức năng cần test (ví dụ chưa có bản đồng bộ Vân tay): agent ĐƯỢC seed đủ dữ liệu trên dev để test chức năng thật; không dừng, không hỏi lại, không chỉ test trên dữ liệu hiện có rồi báo `blocked`.
- Ưu tiên seed qua UI/API của app; chỉ dùng SQL khi app không có đường tương ứng, chạy bằng `cogain-fast run sql-dev`.
- Tuân thủ `.agent/rules/dev-data-seed.md`: người tạo là tài khoản E2E, không dùng tên/mã mang dấu hiệu test, ghi manifest vào `.agent/reports/dev-seed/`, không ghi ra ngoài DB dev.
- Trước khi ghi: sao lưu và chụp checksum các bảng sẽ đổi.
- Sau test: GIỮ LẠI hay ROLLBACK do người dùng nói rõ từng trường hợp; chưa nói thì giữ nguyên, ghi manifest và báo lại để người dùng chọn.
- Khi được yêu cầu rollback mà boundary-guard chặn lệnh xóa/restore: soạn script rollback và nêu lệnh cho người dùng tự chạy; không lách guard.

## 2. Reusable CLIs (Prefer These First)

### A. Quick Probe, Server Discovery & Chrome DevTools Performance (`scripts/cogain-browser.cjs`)
```bash
# Detect running frontend (3001-3007) + backend (/health, /health/ready, freshness)
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs detect-servers --all --json

# Authenticated probe; --ensure-stack starts missing safe-mode BE + FE and cleans up afterward
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs probe --app bizdoc --route /sales-order --ensure-stack --ready-selector main --out .agent/scratch/probe.png --video .agent/scratch/probe.webm --json

# Chrome DevTools Protocol (CDP) metrics + resource waterfall; --start starts FE only
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app bizdoc --route /sales-order --start --ready-selector main --video .agent/scratch/perf.webm --json

# Generate a schema-valid UI gate plan.json skeleton
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs draft-plan --app bizdoc --route /sales-order --source frontend/bizdoc/src/routes/_app/sales-order/index.tsx --out .agent/reports/ui-evidence/my-task/plan.json
```

`--start` / `--start-backend` / `--ensure-stack` are opt-in: FE starts via `pnpm dev --host localhost --port <port> --strictPort`, and BE starts via Aspire `LocalOrchestrator` in `COGAIN_E2E_SAFE_MODE=1` (disables rate limiting on `ocelot-api-gw` only; background workers such as outbox, scheduled tasks, Redis TTL, codegen registrar and seeders still run against shared DB/Redis) only when no BE host is already listening. The runner never kills user-owned Aspire or Vite servers and cleans up only its own process groups afterward.
Browser and UI-gate origins use `http://localhost:<port>`; `detect-servers` probes loopback TCP/HTTP health endpoints.
Use `--ready-selector` for screen checks and benchmarks so a successful result requires the route's actual content to be visible; wrong destinations, HTTP failures, and visible application/authentication errors fail closed.

### B. Formal UI Evidence Gate (`run-ui-gate.cjs`)
Follow [UI Visual Gate](./sub-skills/ui-visual-gate.md) for formal evidence capture (screenshots + `session.webm` video) and independent review:
```bash
node .agent/skills/playwright-skill/run-ui-gate.cjs capture --plan .agent/reports/ui-evidence/<task>/plan.json --out .agent/reports/ui-evidence/<task> --ensure-stack
node .agent/skills/playwright-skill/run-ui-gate.cjs review --evidence ... --output ... --reviewer <name> --decision PASS --image <sha256> --video <video-sha256> --signal ...
```

### C. Custom Script Fallback (`run.js`)
Only when `cogain-browser.cjs` and `run-ui-gate.cjs` cannot express a custom multi-step interaction: write to `/tmp/playwright-test-*.js` (with `recordVideo` enabled in `browser.newContext`) and execute via `node .agent/skills/playwright-skill/run.js /tmp/playwright-test-*.js` (runs in `os.tmpdir()` and cleans up automatically; never writes temp files into `.agent/` and never auto-installs packages).

## 3. References & Modules
- Cogain login & monitor details: tệp nội bộ cogain-authenticated-e2e.md (nằm trong thư mục con của kỹ năng này tại repo dự án, không đồng bộ ra kit chung).
- User-POV Feature Maps (mẫu hành trình kiểm thử theo góc nhìn người dùng): xem thư mục nội bộ `.agent/skills/playwright-skill/features/` tại repo dự án (không đồng bộ ra kit chung).
- E2E coverage strategy & anti-patterns: [E2E Strategy](./references/e2e-strategy.md)
- Visual gate contract: [UI Visual Gate](./sub-skills/ui-visual-gate.md)

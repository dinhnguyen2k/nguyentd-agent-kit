---
name: playwright-skill
description: 'Use when testing or automating browser behavior with Playwright, including authenticated Cogain screens, forms, screenshots, responsive checks, CDP performance profiling, and unified UI probes.'
metadata:
  version: '6.1.0'
---

# Playwright Browser & Unified UI Probe

Prefer the reusable Cogain CLIs over writing ad-hoc temporary scripts.

## 1. Mandatory Video Evidence Protocol (No Video = Unverified)

Every Playwright verification run MUST record a real `.webm` session video for independent inspection. Reporting "tested with Playwright" or `PASS` without a verifiable video artifact + SHA-256 is prohibited.

1. **`ui-probe.cjs`** (preferred unified tester): records `<out>/session.webm` (with SHA-256 + bytes), captures `1440x900` + `1280x720` clean & Set-of-Mark (`-som.png`) screenshots, collects 12 deterministic UX metrics (`<200ms`), monitors HTTP `>=400` / slow APIs / runtime errors, runs 7 non-destructive behavioral probes, and writes `<out>/telemetry.json`.
2. **`cogain-browser.cjs cdp-perf`**: records a `.webm` video and captures Chrome DevTools Protocol metrics + resource waterfall.
3. **Custom script fallback (`run.js`)**: must pass `recordVideo: { dir: '.agent/scratch/playwright-videos', size: { width: 1440, height: 900 } }` to `browser.newContext(...)`, keep `const video = page.video()`, call `await context.close()` before `await video.path()`, and cite the saved `.webm` path + SHA-256 in the report.

## 1A. Seed dữ liệu dev để test chức năng thật

- Khi DB dev chưa có dữ liệu đáp ứng chức năng cần test (ví dụ chưa có bản đồng bộ Vân tay): agent ĐƯỢC seed đủ dữ liệu trên dev để test chức năng thật; không dừng, không hỏi lại, không chỉ test trên dữ liệu hiện có rồi báo `blocked`.
- Ưu tiên seed qua UI/API của app; chỉ dùng SQL khi app không có đường tương ứng, chạy bằng `cogain-fast run sql-dev`.
- Tuân thủ `.agent/rules/dev-data-seed.md`: người tạo là tài khoản E2E, không dùng tên/mã mang dấu hiệu test, ghi manifest vào `.agent/reports/dev-seed/`, không ghi ra ngoài DB dev.
- Trước khi ghi: sao lưu và chụp checksum các bảng sẽ đổi.
- Sau test: GIỮ LẠI hay ROLLBACK do người dùng nói rõ từng trường hợp; chưa nói thì giữ nguyên, ghi manifest và báo lại để người dùng chọn.
- Khi được yêu cầu rollback mà boundary-guard chặn lệnh xóa/restore: soạn script rollback và nêu lệnh cho người dùng tự chạy; không lách guard.

## 2. Reusable CLIs (Prefer These First)

### A. Unified UI Probe (`ui-probe.cjs`)
```bash
# Full authenticated UI + behavioral probe on a Cogain route (--ensure-stack starts missing safe-mode BE + FE)
node .agent/skills/playwright-skill/ui-probe.cjs --app bizdoc --url /sales-order --out .agent/scratch/ui-probe/sales-order --ensure-stack

# Probe static/local URL without auth, or selective probes / custom flow
node .agent/skills/playwright-skill/ui-probe.cjs --url http://127.0.0.1:4173/preview --out /tmp/probe-out --no-auth --probes keyboard,invalid-submit,filter-f5
```

### B. Server Discovery & Chrome DevTools Performance (`scripts/cogain-browser.cjs`)
```bash
# Detect running frontend (3001-3007) + backend (/health, /health/ready, freshness)
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs detect-servers --all --json

# Chrome DevTools Protocol (CDP) metrics + resource waterfall; --start starts FE only
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app bizdoc --route /sales-order --start --ready-selector main --video .agent/scratch/perf.webm --json
```

`--start` / `--start-backend` / `--ensure-stack` are opt-in: FE starts via `pnpm dev --host localhost --port <port> --strictPort`, and BE starts via Aspire `LocalOrchestrator` in `COGAIN_E2E_SAFE_MODE=1`. The runner never kills user-owned Aspire or Vite servers and cleans up only its own process groups afterward.

### C. Custom Script Fallback (`run.js`)
Only when `ui-probe.cjs` (`--flow`) and `cogain-browser.cjs` cannot express a custom multi-step interaction. Không tự gọi `chromium.launch` hay tự đăng nhập: luật R10-raw-browser-launch chặn mọi script `/tmp/playwright-*.js`, `frontend/*/e2e/**`, `.agent/e2e/**`, `.agent/scratch/**` có lệnh mở trình duyệt thô. Dùng `openAuthed` từ `lib/session.cjs` (một phiên có cache) hoặc `ui-probe.cjs --scenario <file> --only <bước>`. Ngoại lệ có chủ đích: dòng `// cogain-allow-raw-browser: <lý do>` ngay trên hoặc cùng dòng gọi, lần dùng được ghi vào báo cáo.
Không dùng mục này để đo thời gian API (`performance.now`, `process.hrtime`, `Date.now()` quanh `fetch`): đo API dùng `cogain-fast run measure` qua `with-auth`, xem [performance-profiling §1](../performance-profiling/SKILL.md).

## 3. References & Modules
- Deterministic UX metrics & 7 behavioral probes: `./lib/ux-metrics.js`
- Cogain login & monitor details: `./sub-skills/cogain-authenticated-e2e.md`
- User-POV Feature Maps: `./features/`
- E2E coverage strategy & anti-patterns: [E2E Strategy](./references/e2e-strategy.md)

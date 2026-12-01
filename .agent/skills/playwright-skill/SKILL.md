---
name: playwright-skill
description: 'Use when testing or automating browser behavior with Playwright, including authenticated Cogain screens, forms, screenshots, responsive checks, CDP performance profiling, and UI visual gates.'
metadata:
  version: '5.0.0'
---

# Playwright Browser & UI Gate

Prefer the reusable Cogain CLIs over writing ad-hoc temporary scripts. Execute only when the user explicitly authorizes browser checks (`AI_RULES.md` §2).

## 1. Reusable CLIs (Prefer These First)

### A. Quick Probe, Server Discovery & Chrome DevTools Performance (`scripts/cogain-browser.cjs`)
```bash
# Detect running dev servers (ports 3001-3007)
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs detect-servers --json

# Authenticated probe + DOM audit + console/HTTP capture + optional screenshot
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs probe --app bizdoc --route /sales-order --out .agent/scratch/probe.png --json

# Chrome DevTools Protocol (CDP) metrics + resource waterfall
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app bizdoc --route /sales-order --json

# Generate a schema-valid UI gate plan.json skeleton
node .agent/skills/playwright-skill/scripts/cogain-browser.cjs draft-plan --app bizdoc --route /sales-order --source frontend/bizdoc/src/routes/_app/sales-order/index.tsx --out .agent/reports/ui-evidence/my-task/plan.json
```

### B. Formal UI Evidence Gate (`run-ui-gate.cjs`)
Follow [UI Visual Gate](./sub-skills/ui-visual-gate.md) for formal evidence capture and independent review:
```bash
node .agent/skills/playwright-skill/run-ui-gate.cjs capture --plan .agent/reports/ui-evidence/<task>/plan.json --out .agent/reports/ui-evidence/<task>
node .agent/skills/playwright-skill/run-ui-gate.cjs review --evidence ... --output ... --reviewer <name> --decision PASS --image <sha256> --signal ...
```

### C. Custom Script Fallback (`run.js`)
Only when `cogain-browser.cjs` and `run-ui-gate.cjs` cannot express a custom multi-step interaction: write to `/tmp/playwright-test-*.js` and execute via `node .agent/skills/playwright-skill/run.js /tmp/playwright-test-*.js` (runs in `os.tmpdir()` and cleans up automatically; never writes temp files into `.agent/` and never auto-installs packages).

## 2. References & Modules
- Cogain login & monitor details: tệp nội bộ cogain-authenticated-e2e.md (nằm trong thư mục con của kỹ năng này tại repo dự án, không đồng bộ ra kit chung).
- E2E coverage strategy & anti-patterns: [E2E Strategy](./references/e2e-strategy.md)
- Visual gate contract: [UI Visual Gate](./sub-skills/ui-visual-gate.md)
- Helper modules: [How It Works](./sub-skills/how-it-works.md), [Configuration](./sub-skills/configuration.md), [Responsive](./sub-skills/test-responsive-design.md), [Forms](./sub-skills/fill-and-submit-form.md), [Screenshots](./sub-skills/take-screenshot-with-error-handling.md)

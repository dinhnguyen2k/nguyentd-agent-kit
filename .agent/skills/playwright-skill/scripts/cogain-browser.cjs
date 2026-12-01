#!/usr/bin/env node
/**
 * Cogain Reusable Playwright + Chrome DevTools (CDP) CLI.
 * - Dùng chung driver Authentik (`../drivers/cogain-auth-driver.cjs`) & DOM audit (`../lib/ui-visual-audit.js`).
 * - Lazy-require driver & playwright để `--help` và `detect-servers` chạy không cần Chromium/auth driver.
 * - Chỉ chạy trên loopback dev URL, không đụng Chrome profile cá nhân, redact mọi secret.
 */
'use strict';

const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

const SCHEMA_VERSION = 1;
const SKILL_DIR = path.resolve(__dirname, '..');
const APP_PORTS = Object.freeze({
  interactive: 3001,
  helpdesk: 3002,
  bizdoc: 3003,
  hrm: 3004,
  erp: 3005,
  crm: 3006,
  workflow: 3007,
});

const EXIT = {
  OK: 0,
  FAIL: 1,
  POLICY_DENY: 2,
  DEGRADED: 3,
  INVALID_ARGS: 4,
};

function printHelp() {
  console.log(`Cogain Playwright + CDP Browser CLI

Cách dùng:
  node .agent/skills/playwright-skill/scripts/cogain-browser.cjs <subcommand> [options]

Subcommands:
  detect-servers   Dò các dev server frontend Cogain đang chạy (3001..3007)
  probe            Đăng nhập nếu có auth driver cục bộ, mở route, chạy auditUiSurface + console/HTTP + optional screenshot
  cdp-perf         Mở route qua Playwright + Chrome DevTools Protocol (Performance.getMetrics + Resource Timing)
  draft-plan       Sinh khung plan.json chuẩn .agent/contracts/ui-evidence.schema.json cho run-ui-gate.cjs

Options:
  --app <name>           bizdoc | erp | hrm | crm | helpdesk | interactive | workflow
  --route </path>        Đường dẫn route bắt đầu bằng '/' (vd: /sales-order)
  --viewport <WxH>       Kích thước viewport (mặc định: 1440x900)
  --out <file>           Đường dẫn lưu PNG (probe) hoặc plan.json (draft-plan)
  --video <file.webm>    Đường dẫn lưu video đối soát (.webm; probe tự động ghi nếu bỏ trống)
  --source <csv>         Danh sách source_paths (cho draft-plan)
  --implementer <name>   Tên implementer (mặc định: frontend-specialist, cho draft-plan)
  --root <dir>           Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json                 Xuất đúng 1 JSON document ra stdout
  -h, --help             Hiển thị trợ giúp và thoát 0`);
}

function resolveTargetRoot(explicitRoot) {
  if (explicitRoot) {
    const abs = path.resolve(process.cwd(), explicitRoot);
    if (!fs.existsSync(abs)) return { error: `Thư mục --root không tồn tại: ${explicitRoot}`, code: EXIT.INVALID_ARGS };
    return { root: fs.realpathSync(abs) };
  }
  try {
    const top = execFileSync('git', ['rev-parse', '--show-toplevel'], {
      cwd: process.cwd(),
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    }).trim();
    if (top && fs.existsSync(top)) return { root: fs.realpathSync(top) };
  } catch {
    /* fallback */
  }
  return { root: fs.realpathSync(process.cwd()) };
}

function redactText(val) {
  return String(val ?? '')
    .replace(/(https?:\/\/[^\s"'<>?#]+)\?[^\s"'<>#]*/gi, '$1?[REDACTED]')
    .replace(/([?&](?:code|state|access_token|id_token|refresh_token|token|client_secret)=)[^&#\s"'<>]*/gi, '$1[REDACTED]')
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, 'Bearer [REDACTED]')
    .replace(/(["']?(?:password|secret|token|authorization|access_token|refresh_token|id_token)["']?\s*[:=]\s*["']?)[^"'\s,;]+/gi, '$1[REDACTED]');
}

function parseArgs(argv) {
  if (argv.includes('--help') || argv.includes('-h')) return { help: true };
  const command = argv[0];
  if (!['detect-servers', 'probe', 'cdp-perf', 'draft-plan'].includes(command)) {
    return {
      error: `Subcommand không hợp lệ '${command || ''}'. Cần: detect-servers | probe | cdp-perf | draft-plan`,
      code: EXIT.INVALID_ARGS,
    };
  }
  const opts = {
    command,
    app: null,
    route: '/',
    viewport: '1440x900',
    out: null,
    video: null,
    source: [],
    implementer: 'frontend-specialist',
    root: null,
    json: false,
  };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--json') opts.json = true;
    else if (arg === '--app' && argv[i + 1]) opts.app = argv[++i];
    else if (arg === '--route' && argv[i + 1]) opts.route = argv[++i];
    else if (arg === '--viewport' && argv[i + 1]) opts.viewport = argv[++i];
    else if (arg === '--out' && argv[i + 1]) opts.out = argv[++i];
    else if (arg === '--video' && argv[i + 1]) opts.video = argv[++i];
    else if (arg === '--implementer' && argv[i + 1]) opts.implementer = argv[++i];
    else if (arg === '--root' && argv[i + 1]) opts.root = argv[++i];
    else if (arg === '--source' && argv[i + 1]) {
      opts.source.push(...argv[++i].split(',').map((s) => s.trim()).filter(Boolean));
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }
  if (command !== 'detect-servers') {
    if (!opts.app || !APP_PORTS[opts.app]) {
      return { error: `--app phải thuộc: ${Object.keys(APP_PORTS).join(', ')}`, code: EXIT.INVALID_ARGS };
    }
    if (!opts.route.startsWith('/')) {
      return { error: '--route phải bắt đầu bằng /', code: EXIT.INVALID_ARGS };
    }
  }
  const vm = opts.viewport.match(/^(\d+)x(\d+)$/);
  if (!vm || Number(vm[1]) < 320 || Number(vm[2]) < 240) {
    return { error: '--viewport phải có dạng <width>x<height> (>= 320x240)', code: EXIT.INVALID_ARGS };
  }
  opts.vp = { width: Number(vm[1]), height: Number(vm[2]) };
  return { opts };
}

function probePort(port, host = '127.0.0.1', timeoutMs = 350) {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    let settled = false;
    const finish = (open) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(open);
    };
    socket.setTimeout(timeoutMs);
    socket.once('connect', () => finish(true));
    socket.once('timeout', () => finish(false));
    socket.once('error', () => finish(false));
    socket.connect(port, host);
  });
}

async function detectServers() {
  const checks = await Promise.all(
    Object.entries(APP_PORTS).map(async ([app, port]) => {
      const up = await probePort(port);
      return up ? { app, port, url: `http://127.0.0.1:${port}`, status: 'listening' } : null;
    }),
  );
  return checks.filter(Boolean);
}

function emit(opts, payload, exitCode) {
  if (opts?.json) {
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
  } else if (payload.error) {
    process.stderr.write(`✖ ${redactText(payload.error)}\n`);
  } else {
    console.log(JSON.stringify(payload, null, 2));
  }
  process.exit(exitCode);
}

function loadPlaywright() {
  try {
    const pwPath = require.resolve('playwright', { paths: [SKILL_DIR] });
    return require(pwPath);
  } catch {
    return null;
  }
}

function loadAuthDriver() {
  const driverPath = path.join(SKILL_DIR, 'drivers', 'cogain-auth-driver.cjs');
  if (!fs.existsSync(driverPath)) return null;
  return require(driverPath);
}

async function runProbeOrPerf(opts, targetRoot) {
  const pw = loadPlaywright();
  const driver = loadAuthDriver();
  if (!pw || !driver) {
    return {
      code: EXIT.DEGRADED,
      payload: {
        schema_version: SCHEMA_VERSION,
        status: 'degraded',
        error: !pw ? 'Thiếu playwright trong skill node_modules.' : 'Thiếu cogain-auth-driver.cjs.',
        scope: { command: opts.command, app: opts.app, route: opts.route },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: 'blocked' },
      },
    };
  }

  const baseUrl = `http://127.0.0.1:${APP_PORTS[opts.app]}`;
  const isListening = await probePort(APP_PORTS[opts.app]);
  if (!isListening) {
    return {
      code: EXIT.DEGRADED,
      payload: {
        schema_version: SCHEMA_VERSION,
        status: 'degraded',
        error: `Dev server cho '${opts.app}' chưa chạy ở cổng ${APP_PORTS[opts.app]}.`,
        scope: { command: opts.command, app: opts.app, base_url: baseUrl },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: 'blocked' },
      },
    };
  }

  const { auditUiSurface } = require(path.join(SKILL_DIR, 'lib', 'ui-visual-audit.js'));
  const crypto = require('node:crypto');
  const shouldRecordVideo = opts.command === 'probe' || Boolean(opts.video);
  let videoOutAbs = null;
  if (shouldRecordVideo) {
    const defaultRel = opts.out
      ? opts.out.replace(/\.[a-z0-9]+$/i, '.webm')
      : path.join('.agent', 'scratch', 'playwright-videos', `${opts.app}-${Date.now()}.webm`);
    videoOutAbs = path.resolve(targetRoot, opts.video || defaultRel);
    fs.mkdirSync(path.dirname(videoOutAbs), { recursive: true });
    const realParent = fs.realpathSync(path.dirname(videoOutAbs));
    if (realParent !== targetRoot && !realParent.startsWith(`${targetRoot}${path.sep}`)) {
      return {
        code: EXIT.POLICY_DENY,
        payload: {
          schema_version: SCHEMA_VERSION,
          status: 'blocked',
          error: 'Đường dẫn --video thoát ra ngoài checkout đích.',
          scope: { command: opts.command },
          findings: [],
          changes: [],
          skipped: [],
          verification: { status: 'blocked' },
        },
      };
    }
  }
  const videoTempDir = shouldRecordVideo ? fs.mkdtempSync(path.join(os.tmpdir(), 'cogain-browser-video-')) : null;
  let browser;
  let context;
  let monitors;
  try {
    browser = await pw.chromium.launch({ headless: true });
    context = await browser.newContext({
      viewport: opts.vp,
      ...(shouldRecordVideo ? { recordVideo: { dir: videoTempDir, size: opts.vp } } : {}),
    });
    const page = await context.newPage();
    const pageVideo = shouldRecordVideo ? page.video() : null;
    let cdp = null;
    if (opts.command === 'cdp-perf') {
      cdp = await context.newCDPSession(page);
      await cdp.send('Performance.enable');
    }

    await driver.loginCogain(page, baseUrl, opts.route);
    monitors = driver.attachMonitors(page);
    const targetUrl = new URL(opts.route, baseUrl).href;
    const t0 = Date.now();
    await page.goto(targetUrl, { waitUntil: 'networkidle', timeout: 30000 }).catch(() =>
      page.goto(targetUrl, { waitUntil: 'domcontentloaded', timeout: 30000 }),
    );
    const navElapsedMs = Date.now() - t0;

    if (opts.command === 'probe') {
      const audit = await auditUiSurface(page);
      let savedShot = null;
      if (opts.out) {
        const outAbs = path.resolve(targetRoot, opts.out);
        const realParent = fs.realpathSync(path.dirname(outAbs));
        if (!realParent.startsWith(targetRoot)) {
          return {
            code: EXIT.POLICY_DENY,
            payload: {
              schema_version: SCHEMA_VERSION,
              status: 'blocked',
              error: 'Đường dẫn --out thoát ra ngoài checkout đích.',
              scope: { command: opts.command },
              findings: [],
              changes: [],
              skipped: [],
              verification: { status: 'blocked' },
            },
          };
        }
        fs.mkdirSync(path.dirname(outAbs), { recursive: true });
        await page.screenshot({ path: outAbs, fullPage: false });
        savedShot = path.relative(targetRoot, outAbs);
      }
      let savedVideo = null;
      monitors?.detach();
      await page.close().catch(() => {});
      await context.close().catch(() => {});
      await browser.close().catch(() => {});
      browser = null;
      if (shouldRecordVideo && pageVideo && videoOutAbs) {
        const rawVid = await pageVideo.path().catch(() => null);
        if (rawVid && fs.existsSync(rawVid)) {
          const vbuf = fs.readFileSync(rawVid);
          if (vbuf.length >= 4 && vbuf[0] === 0x1a && vbuf[1] === 0x45 && vbuf[2] === 0xdf && vbuf[3] === 0xa3) {
            fs.writeFileSync(videoOutAbs, vbuf);
            savedVideo = {
              path: path.relative(targetRoot, videoOutAbs),
              sha256: crypto.createHash('sha256').update(vbuf).digest('hex'),
              bytes: vbuf.length,
            };
          }
        }
      }
      if (!savedVideo) {
        return {
          code: EXIT.FAIL,
          payload: {
            schema_version: SCHEMA_VERSION,
            status: 'failed',
            error: 'Playwright probe bắt buộc quay video đối soát (.webm) nhưng không ghi được video hợp lệ.',
            scope: { command: 'probe', app: opts.app, route: opts.route },
            findings: [],
            changes: [],
            skipped: [],
            verification: { status: 'failed' },
          },
        };
      }
      return {
        code: EXIT.OK,
        payload: {
          schema_version: SCHEMA_VERSION,
          status: 'ok',
          scope: { command: 'probe', app: opts.app, route: opts.route, viewport: opts.vp, elapsed_ms: navElapsedMs },
          findings: [
            {
              final_url: driver.safeUrl(page.url()),
              screenshot: savedShot,
              video: savedVideo,
              confirmed_errors: audit.confirmed_errors,
              review_signals: audit.review_signals,
              console_errors: monitors.consoleErrors.map((e) => ({ type: e.type, text: redactText(e.text) })),
              http_errors: monitors.httpErrors,
            },
          ],
          changes: [],
          skipped: [],
          verification: { status: 'verified_probe' },
        },
      };
    }

    // cdp-perf
    const perfMetrics = await cdp.send('Performance.getMetrics');
    const metricsMap = {};
    for (const m of perfMetrics.metrics || []) metricsMap[m.name] = m.value;
    const timing = await page.evaluate(() => {
      const nav = performance.getEntriesByType('navigation')[0];
      const resources = performance
        .getEntriesByType('resource')
        .map((r) => ({
          name: r.name.split('?')[0],
          initiatorType: r.initiatorType,
          durationMs: Math.round(r.duration),
          transferSize: r.transferSize || 0,
        }))
        .sort((a, b) => b.durationMs - a.durationMs);
      return {
        domContentLoadedMs: nav ? Math.round(nav.domContentLoadedEventEnd) : null,
        loadEventMs: nav ? Math.round(nav.loadEventEnd) : null,
        resourceCount: resources.length,
        topSlowResources: resources.slice(0, 15),
      };
    });

    return {
      code: EXIT.OK,
      payload: {
        schema_version: SCHEMA_VERSION,
        status: 'ok',
        scope: { command: 'cdp-perf', app: opts.app, route: opts.route, viewport: opts.vp, wall_ms: navElapsedMs },
        findings: [
          {
            cdp_metrics: {
              JSHeapUsedSize: metricsMap.JSHeapUsedSize ?? null,
              JSHeapTotalSize: metricsMap.JSHeapTotalSize ?? null,
              LayoutCount: metricsMap.LayoutCount ?? null,
              LayoutDuration: metricsMap.LayoutDuration ?? null,
              RecalcStyleCount: metricsMap.RecalcStyleCount ?? null,
              ScriptDuration: metricsMap.ScriptDuration ?? null,
              TaskDuration: metricsMap.TaskDuration ?? null,
            },
            navigation_timing: timing,
            console_errors: monitors.consoleErrors.length,
            http_errors: monitors.httpErrors.length,
          },
        ],
        changes: [],
        skipped: [],
        verification: { status: 'verified_cdp_perf' },
      },
    };
  } catch (err) {
    return {
      code: EXIT.FAIL,
      payload: {
        schema_version: SCHEMA_VERSION,
        status: 'failed',
        error: redactText(err.message),
        scope: { command: opts.command, app: opts.app, route: opts.route },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: 'failed' },
      },
    };
  } finally {
    monitors?.detach();
    await browser?.close().catch(() => {});
    if (videoTempDir) fs.rmSync(videoTempDir, { recursive: true, force: true });
  }
}

function buildDraftPlan(opts, targetRoot) {
  const plan = {
    kind: 'plan',
    version: 2,
    app: opts.app,
    base_url: `http://127.0.0.1:${APP_PORTS[opts.app]}`,
    routes: [
      {
        path: opts.route,
        state: 'populated',
        ready_selector: 'main',
        dataset_confirmation: 'table tbody tr',
      },
    ],
    viewports: [opts.vp],
    data: {
      mode: 'existing',
      provenance: `Existing dev data on ${opts.app} (${opts.route})`,
    },
    source_paths: opts.source.length > 0 ? opts.source : [`frontend/${opts.app}/src/routes/_app`],
    implementer: opts.implementer,
  };
  let saved = null;
  if (opts.out) {
    const outAbs = path.resolve(targetRoot, opts.out);
    const evidenceRoot = path.resolve(targetRoot, '.agent', 'reports', 'ui-evidence');
    if (!outAbs.startsWith(`${evidenceRoot}${path.sep}`)) {
      return {
        code: EXIT.POLICY_DENY,
        payload: {
          schema_version: SCHEMA_VERSION,
          status: 'blocked',
          error: 'draft-plan --out phải nằm trong .agent/reports/ui-evidence/',
          scope: { command: 'draft-plan' },
          findings: [],
          changes: [],
          skipped: [],
          verification: { status: 'blocked' },
        },
      };
    }
    fs.mkdirSync(path.dirname(outAbs), { recursive: true, mode: 0o700 });
    fs.writeFileSync(outAbs, `${JSON.stringify(plan, null, 2)}\n`, { encoding: 'utf8', mode: 0o600 });
    saved = path.relative(targetRoot, outAbs);
  }
  return {
    code: EXIT.OK,
    payload: {
      schema_version: SCHEMA_VERSION,
      status: saved ? 'applied' : 'planned',
      scope: { command: 'draft-plan', app: opts.app, route: opts.route },
      findings: [{ plan, saved_path: saved }],
      changes: saved ? [{ file: saved, applied: true }] : [],
      skipped: [],
      verification: { status: 'schema_template' },
    },
  };
}

async function main() {
  if (process.argv[2] === 'detect-servers' && process.env.COGAIN_DISABLE_RUST !== '1') {
    const explicit = process.env.COGAIN_FAST_BIN ? process.env.COGAIN_FAST_BIN.trim() : '';
    const rustBin = explicit
      ? path.resolve(explicit)
      : path.join(os.homedir(), '.local', 'share', 'cogain-agent', 'bin', 'cogain-fast');
    if (fs.existsSync(rustBin)) {
      const res = spawnSync(rustBin, ['detect-servers', ...process.argv.slice(3)], {
        cwd: process.cwd(),
        stdio: 'inherit',
        env: process.env,
      });
      if (!res.error) process.exit(res.status ?? 1);
    }
  }
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(EXIT.OK);
  }
  if (parsed.error) {
    emit(
      { json: process.argv.includes('--json') },
      {
        schema_version: SCHEMA_VERSION,
        status: 'invalid_args',
        error: parsed.error,
        scope: {},
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: 'not_run' },
      },
      parsed.code,
    );
  }
  const { opts } = parsed;
  if (opts.command === 'detect-servers') {
    const servers = await detectServers();
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: 'ok',
        scope: { command: 'detect-servers', ports: Object.values(APP_PORTS) },
        findings: servers,
        changes: [],
        skipped: [],
        verification: { status: 'verified_port_probe' },
      },
      EXIT.OK,
    );
  }
  const rootRes = resolveTargetRoot(opts.root);
  if (rootRes.error) {
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: 'invalid_args',
        error: rootRes.error,
        scope: {},
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: 'not_run' },
      },
      rootRes.code,
    );
  }
  if (opts.command === 'draft-plan') {
    const res = buildDraftPlan(opts, rootRes.root);
    emit(opts, res.payload, res.code);
  }
  const res = await runProbeOrPerf(opts, rootRes.root);
  emit(opts, res.payload, res.code);
}

main();

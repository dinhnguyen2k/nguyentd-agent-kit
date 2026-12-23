#!/usr/bin/env node
'use strict';

const { execFileSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { APP_PORTS, ensureFrontend, stopOwnedProcess, installSignalCleanup } = require('./lib/fe-server.cjs');
const { ensureBackend, stopOwnedBackend } = require('./lib/be-server.cjs');
const { resolveCogainFastBin } = require('./lib/lease-client.cjs');
const { collectUxMetrics, injectSomOverlay, removeSomOverlay, runBehavioralProbes } = require('./lib/ux-metrics.js');
const driver = require('./drivers/cogain-auth-driver.cjs');

const DEFAULT_FATAL_CONSOLE_PATTERNS = [
  'Maximum update depth exceeded',
  'Hydration failed',
  'Cannot update a component',
  'Invalid hook call',
  'ErrorBoundary',
  'DialogTitle',
  'Uncaught',
];

function loadUiProbePolicy(root) {
  try {
    const policyPath = path.join(root, '.agent', 'contracts', 'ui-probe-policy.json');
    if (fs.existsSync(policyPath)) {
      const parsed = JSON.parse(fs.readFileSync(policyPath, 'utf8'));
      const fatal = Array.isArray(parsed.fatalConsolePatterns) && parsed.fatalConsolePatterns.length
        ? parsed.fatalConsolePatterns.map((s) => String(s))
        : DEFAULT_FATAL_CONSOLE_PATTERNS;
      const allowed = Array.isArray(parsed.allowedConsolePatterns)
        ? parsed.allowedConsolePatterns.map((s) => String(s))
        : [];
      return { fatalConsolePatterns: fatal, allowedConsolePatterns: allowed };
    }
  } catch { /* fallback default */ }
  return { fatalConsolePatterns: DEFAULT_FATAL_CONSOLE_PATTERNS, allowedConsolePatterns: [] };
}

function recordUiProofSafe(root, telemetryPath) {
  try {
    const bin = resolveCogainFastBin();
    execFileSync(bin, ['proof', 'record-ui', '--telemetry', telemetryPath, '--root', root], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
      timeout: 15000,
    });
  } catch (err) {
    const msg = driver.redactSensitiveText(err?.stderr?.toString?.() || err?.message || String(err)).trim().slice(0, 240);
    if (msg) console.warn(`[ui-probe-proof-warn] ${msg}`);
  }
}

const VIEWPORTS = [
  { key: '1440x900', width: 1440, height: 900 },
  { key: '1280x720', width: 1280, height: 720 },
];
const ALL_PROBES = ['keyboard', 'invalid-submit', 'error-500', 'double-submit', 'pending-lock', 'dirty-guard', 'filter-f5'];
const DEFAULT_READY_SELECTOR = 'main, [role="main"], table, form, h1';

function printHelp() {
  console.log(`Cogain Unified UI Probe (12 UX Metrics + SoM + Video + 7 Behavioral Probes)

Usage:
  Single URL (flat output):
    node .agent/skills/playwright-skill/ui-probe.cjs --url <url-or-route> --out <dir> [--app <app>] [--ensure-stack] [--probes <all|none|axe|csv>] [--perf] [--flow <js-file>] [--no-auth] [--timeout <ms>]

  Batch mode (2..8 URLs, 1 Chromium, 1 lease, 1 in-memory login, default --concurrency 2):
    node .agent/skills/playwright-skill/ui-probe.cjs --url <url1> --url <url2> [...] --out <dir> [--app <app>] [--concurrency <1..3>] [--ensure-stack] [--probes <all|none|axe|csv>] [--perf] [--flow <js-file>] [--no-auth] [--timeout <ms>]

Notes:
  - Batch auth extracts storageState in RAM only (never written to disk).
  - --probes axe runs @axe-core/playwright (wcag2a/2aa/21aa) and logs to signals (never hardFails).
  - --perf disables recordVideo, forces --concurrency 1, and records Long Tasks (>50ms) + .vite/deps/ count in signals.
  - If --flow is passed in batch mode, concurrency is automatically clamped to 1.`);
}

function parseIntRange(raw, min, max, flag) {
  if (!/^\d+$/.test(raw)) throw new Error(`${flag} không hợp lệ: ${raw}`);
  const val = Number(raw);
  if (val < min || val > max) throw new Error(`${flag} phải nằm trong [${min}, ${max}]`);
  return val;
}

function parseArgs(argv) {
  if (argv.includes('--help') || argv.includes('-h')) return { help: true };
  const opts = { urls: [], out: null, app: null, ensureStack: false, probes: 'all', perf: false, flow: null, noAuth: false, root: null, concurrency: 2, timeoutMs: 30000 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--ensure-stack') opts.ensureStack = true;
    else if (a === '--no-auth') opts.noAuth = true;
    else if (a === '--perf') opts.perf = true;
    else if (a === '--url' && argv[i + 1]) opts.urls.push(argv[++i]);
    else if (a === '--out' && argv[i + 1]) opts.out = argv[++i];
    else if (a === '--app' && argv[i + 1]) opts.app = argv[++i];
    else if (a === '--probes' && argv[i + 1]) opts.probes = argv[++i];
    else if (a === '--flow' && argv[i + 1]) opts.flow = argv[++i];
    else if (a === '--root' && argv[i + 1]) opts.root = argv[++i];
    else if (a === '--concurrency' && argv[i + 1]) opts.concurrency = parseIntRange(argv[++i], 1, 3, '--concurrency');
    else if (a === '--timeout' && argv[i + 1]) opts.timeoutMs = parseIntRange(argv[++i], 3000, 120000, '--timeout');
    else throw new Error(`Tham số không hợp lệ: ${a}`);
  }
  if (!opts.urls.length || !opts.out) throw new Error('Thiếu --url <url-or-route> hoặc --out <dir>');
  if (opts.urls.length > 8) throw new Error(`Tối đa 8 URL mỗi lượt, nhận được: ${opts.urls.length}`);
  if (opts.app && !APP_PORTS[opts.app]) throw new Error(`--app không hợp lệ: ${opts.app}`);
  opts.url = opts.urls[0];
  return opts;
}

function resolveRoot(explicit) {
  if (explicit) return fs.realpathSync(path.resolve(explicit));
  try {
    const { execFileSync } = require('node:child_process');
    const top = execFileSync('git', ['rev-parse', '--show-toplevel'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
    if (top) return fs.realpathSync(top);
  } catch { /* fallback */ }
  return fs.realpathSync(process.cwd());
}

function resolveTarget(rawUrl, explicitApp) {
  if (/^(?:https?|file|data):/i.test(rawUrl)) {
    const u = new URL(rawUrl);
    const port = Number(u.port) || 0;
    const inferredApp = explicitApp || Object.entries(APP_PORTS).find(([, p]) => p === port)?.[0] || null;
    return { fullUrl: u.href, origin: u.origin, routePath: `${u.pathname}${u.search}${u.hash}`, app: inferredApp, isHttp: u.protocol.startsWith('http') };
  }
  if (!explicitApp) throw new Error(`Route tương đối yêu cầu --app <app>: ${rawUrl}`);
  const base = driver.resolveBaseUrl({ app: explicitApp });
  const rel = rawUrl.startsWith('/') ? rawUrl : `/${rawUrl}`;
  return { fullUrl: `${base}${rel}`, origin: base, routePath: rel, app: explicitApp, isHttp: true };
}

function urlToSlug(target) {
  const raw = `${target.routePath || target.fullUrl}`.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
  return (raw || 'home').slice(0, 48).replace(/-+$/g, '') || 'home';
}

function parseProbeList(spec) {
  if (!spec || spec === 'all') return ALL_PROBES;
  if (spec === 'none') return [];
  const out = [];
  for (const raw of spec.split(',').map((s) => s.trim()).filter(Boolean)) {
    if (raw === 'all') {
      for (const p of ALL_PROBES) if (!out.includes(p)) out.push(p);
    } else if ((ALL_PROBES.includes(raw) || raw === 'axe') && !out.includes(raw)) {
      out.push(raw);
    }
  }
  return out;
}

function attachRuntimeMonitors(page) {
  const httpErrors = [];
  const consoleErrors = [];
  const pageErrors = [];
  const requestFailures = [];
  const slowApis = [];
  let viteDepsRequests = 0;

  const onConsole = (msg) => {
    if (msg.type() === 'error') consoleErrors.push(driver.redactSensitiveText(msg.text()).slice(0, 400));
  };
  const onPageError = (err) => pageErrors.push(driver.redactSensitiveText(err.message).slice(0, 400));
  const onReqFailed = (req) => {
    const errText = req.failure()?.errorText || 'Request failed';
    if (errText === 'net::ERR_ABORTED') return;
    requestFailures.push({ method: req.method(), url: driver.safeUrl(req.url()), error: driver.redactSensitiveText(errText).slice(0, 250) });
  };
  const onResponse = (res) => {
    if (res.url().includes('/.vite/deps/')) viteDepsRequests++;
    if (res.headers()['x-cogain-probe-stub'] === '1') return;
    if (res.status() >= 400) {
      httpErrors.push({ status: res.status(), method: res.request().method(), url: driver.safeUrl(res.url()) });
    }
  };
  const onReqFinished = async (req) => {
    if (!['fetch', 'xhr'].includes(req.resourceType())) return;
    const timing = req.timing();
    if (!(timing.responseEnd > 0)) return;
    const res = await req.response().catch(() => null);
    if (res?.headers()['x-cogain-probe-stub'] === '1') return;
    const method = req.method();
    const ms = Math.round(timing.responseEnd);
    const limit = method === 'GET' || method === 'HEAD' ? 1000 : 2000;
    if (ms > limit) slowApis.push({ method, url: driver.safeUrl(req.url()), ms, limitMs: limit, status: res?.status() ?? null });
  };

  page.on('console', onConsole);
  page.on('pageerror', onPageError);
  page.on('requestfailed', onReqFailed);
  page.on('response', onResponse);
  page.on('requestfinished', onReqFinished);
  return {
    httpErrors, consoleErrors, pageErrors, requestFailures, slowApis,
    getViteDepsRequests: () => viteDepsRequests,
    detach() {
      page.off('console', onConsole);
      page.off('pageerror', onPageError);
      page.off('requestfailed', onReqFailed);
      page.off('response', onResponse);
      page.off('requestfinished', onReqFinished);
    },
  };
}

async function waitForUiSettled(page, timeoutMs = 4000) {
  let settled = true;
  try {
    await page.waitForFunction(() => {
      const vis = (el) => {
        if (!el || el.closest('[inert], [data-ghost]')) return false;
        const r = el.getBoundingClientRect(); if (r.width <= 1 || r.height <= 1) return false;
        for (let c = el; c && c.nodeType === 1; c = c.parentElement) {
          const cs = getComputedStyle(c);
          if (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse' || +cs.opacity === 0) return false;
        }
        return true;
      };
      for (const sc of document.querySelectorAll('main, [role="dialog"]')) {
        if ([...sc.querySelectorAll('[data-slot="skeleton"], [aria-busy="true"], .animate-pulse, .animate-shimmer')].some(vis)) return false;
        const w = document.createTreeWalker(sc, NodeFilter.SHOW_TEXT);
        for (let n = w.nextNode(); n; n = w.nextNode()) if (/^\s*(đang tải|loading)\b/i.test(n.textContent || '') && n.parentElement && !n.parentElement.closest('script,style,noscript') && vis(n.parentElement)) return false;
      }
      return true;
    }, { timeout: timeoutMs, polling: 100 });
  } catch { settled = false; }
  await page.evaluate(async () => {
    const anims = (document.getAnimations?.() || []).filter((a) => a.playState === 'running' && Number.isFinite(a.effect?.getComputedTiming?.().iterations));
    if (anims.length) await Promise.race([Promise.allSettled(anims.map((a) => a.finished)), new Promise((r) => setTimeout(r, 400))]);
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  }).catch(() => {});
  return { settled };
}

async function runSingleProbe({ browser, root, uiPolicy, target, itemOutDir, parsed, probeList, authState, flowFn }) {
  const t0 = Date.now();
  fs.mkdirSync(itemOutDir, { recursive: true });
  const recordVideo = !parsed.perf;
  const videoTempDir = recordVideo ? fs.mkdtempSync(path.join(os.tmpdir(), 'cogain-ui-probe-')) : null;
  let context = null;
  let page = null;
  let monitors = null;

  try {
    context = await browser.newContext({
      viewport: { width: VIEWPORTS[0].width, height: VIEWPORTS[0].height },
      ...(recordVideo ? { recordVideo: { dir: videoTempDir, size: { width: VIEWPORTS[0].width, height: VIEWPORTS[0].height } } } : {}),
      ...(authState ? { storageState: authState } : {}),
    });
    if (parsed.perf) {
      await context.addInitScript(() => {
        window.__cogainLongTasks = [];
        try {
          new PerformanceObserver((list) => {
            for (const entry of list.getEntries()) {
              if (entry.duration > 50) window.__cogainLongTasks.push({ startTime: Math.round(entry.startTime), duration: Math.round(entry.duration) });
            }
          }).observe({ type: 'longtask', buffered: true });
        } catch { /* unsupported browser */ }
      });
    }
    page = await context.newPage();
    const video = recordVideo ? page.video() : null;
    monitors = attachRuntimeMonitors(page);

    if (authState) {
      await page.goto(target.fullUrl, { waitUntil: 'domcontentloaded', timeout: parsed.timeoutMs });
      await page.waitForSelector(DEFAULT_READY_SELECTOR, { timeout: Math.min(parsed.timeoutMs, 15000) }).catch(() => {});
      const landedPath = new URL(page.url()).pathname.replace(/\/+$/, '') || '/';
      if (landedPath === '/login') {
        throw new Error(`Phiên đăng nhập RAM bị chuyển về /login: ${driver.safeUrl(page.url())}`);
      }
    } else if (!parsed.noAuth && target.isHttp && (parsed.app || target.app)) {
      await driver.loginCogain(page, target.origin, target.routePath, {
        readySelector: DEFAULT_READY_SELECTOR,
      });
      const landedPath = new URL(page.url()).pathname.replace(/\/+$/, '') || '/';
      if (landedPath === '/login') {
        throw new Error(`Trang vẫn đang ở /login (chưa hoàn tất đăng nhập): ${driver.safeUrl(page.url())}`);
      }
    } else {
      await page.goto(target.fullUrl, { waitUntil: 'domcontentloaded', timeout: parsed.timeoutMs });
    }
    await page.waitForLoadState('networkidle', { timeout: 2500 }).catch(() => {});

    if (flowFn) {
      await flowFn(page, { url: target.fullUrl, outDir: itemOutDir });
      await page.waitForLoadState('networkidle', { timeout: 2500 }).catch(() => {});
    }

    const viewports = {};
    const hardFails = [];
    const signals = [];

    for (const vp of VIEWPORTS) {
      await page.setViewportSize({ width: vp.width, height: vp.height });
      const { settled } = await waitForUiSettled(page);
      const ux = await collectUxMetrics(page);
      const cleanShot = `${vp.key}.png`;
      const somShot = `${vp.key}-som.png`;
      await page.screenshot({ path: path.join(itemOutDir, cleanShot), fullPage: false });
      await injectSomOverlay(page, ux.somElements);
      await page.screenshot({ path: path.join(itemOutDir, somShot), fullPage: false });
      await removeSomOverlay(page);

      viewports[vp.key] = { screenshot: cleanShot, somScreenshot: somShot, settled, durationMs: ux.durationMs, metrics: ux.metrics, somElements: ux.somElements, hardFails: ux.hardFails, signals: ux.signals };
      for (const hf of ux.hardFails) hardFails.push({ source: 'ux', viewport: vp.key, ...hf });
      for (const sg of ux.signals) signals.push({ source: 'ux', viewport: vp.key, ...sg });
    }

    const behavioralProbes = probeList.filter((p) => p !== 'axe');
    const probes = behavioralProbes.length ? await runBehavioralProbes(page, { probes: behavioralProbes }) : { results: {}, hardFails: [], signals: [] };
    for (const hf of probes.hardFails) hardFails.push({ source: 'probe', ...hf });
    for (const sg of probes.signals) signals.push({ source: 'probe', ...sg });

    if (probeList.includes('axe')) {
      try {
        const AxeBuilder = require(require.resolve('@axe-core/playwright', { paths: [__dirname] })).default;
        const axeRes = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21aa']).analyze();
        const ruleSummary = (axeRes.violations || []).map((v) => ({ id: v.id, impact: v.impact, nodes: v.nodes.length, help: v.help }));
        probes.results.axe = { status: ruleSummary.length ? 'SIGNAL' : 'PASS', count: ruleSummary.length, rules: ruleSummary };
        if (ruleSummary.length) {
          signals.push({ source: 'axe', code: 'axe_violations', message: `${ruleSummary.length} vi phạm WCAG (axe-core)`, detail: ruleSummary });
        }
      } catch (err) {
        const msg = driver.redactSensitiveText(err?.message || String(err)).slice(0, 200);
        probes.results.axe = { status: 'ERROR', error: msg };
        signals.push({ source: 'axe', code: 'axe_error', message: `Lỗi chạy axe-core: ${msg}` });
      }
    }

    const longTasks = parsed.perf ? await page.evaluate(() => window.__cogainLongTasks || []).catch(() => []) : [];
    const viteDepsRequests = monitors.getViteDepsRequests();
    if (parsed.perf) {
      signals.push({
        source: 'perf',
        code: 'perf_metrics',
        message: `LongTask(>50ms)=${longTasks.length}, viteDeps=${viteDepsRequests}`,
        detail: { longTaskCount: longTasks.length, longTasks: longTasks.slice(0, 20), viteDepsRequests },
      });
    }

    monitors.detach();
    const { httpErrors, consoleErrors, pageErrors, requestFailures, slowApis } = monitors;
    monitors = null;
    await page.close().catch(() => {});
    page = null;
    await context.close().catch(() => {});
    context = null;

    let videoInfo = null;
    if (recordVideo) {
      const rawVideo = video ? await video.path().catch(() => null) : null;
      if (!rawVideo || !fs.existsSync(rawVideo)) throw new Error('Không ghi được video session.webm');
      const vBuf = fs.readFileSync(rawVideo);
      if (vBuf.length < 4 || vBuf[0] !== 0x1a || vBuf[1] !== 0x45 || vBuf[2] !== 0xdf || vBuf[3] !== 0xa3) {
        throw new Error('Video session.webm không hợp lệ (sai header EBML)');
      }
      const videoDest = path.join(itemOutDir, 'session.webm');
      fs.writeFileSync(videoDest, vBuf);
      videoInfo = {
        path: 'session.webm',
        sha256: crypto.createHash('sha256').update(vBuf).digest('hex'),
        bytes: vBuf.length,
      };
    }

    if (httpErrors.length) hardFails.push({ source: 'runtime', code: 'http_errors', message: `${httpErrors.length} lỗi HTTP >= 400`, detail: httpErrors });
    if (pageErrors.length) hardFails.push({ source: 'runtime', code: 'page_errors', message: `${pageErrors.length} lỗi runtime JS`, detail: pageErrors });
    if (slowApis.length) hardFails.push({ source: 'runtime', code: 'slow_apis', message: `${slowApis.length} API vượt ngưỡng latency`, detail: slowApis });
    const fatalConsoleErrors = consoleErrors.filter((msg) => {
      const lower = msg.toLowerCase();
      if (uiPolicy.allowedConsolePatterns.some((pat) => lower.includes(pat.toLowerCase()))) return false;
      return uiPolicy.fatalConsolePatterns.some((pat) => lower.includes(pat.toLowerCase()));
    });
    if (fatalConsoleErrors.length) {
      hardFails.push({ source: 'runtime', code: 'fatal_console_error', message: `${fatalConsoleErrors.length} console.error nghiêm trọng (React/Radix)`, detail: fatalConsoleErrors });
    }
    if (consoleErrors.length) signals.push({ source: 'runtime', code: 'console_errors', message: `${consoleErrors.length} console.error`, detail: consoleErrors });
    if (requestFailures.length) signals.push({ source: 'runtime', code: 'request_failures', message: `${requestFailures.length} request thất bại`, detail: requestFailures });

    const telemetry = {
      session_id: process.env.COGAIN_SESSION_ID || null,
      mode: parsed.perf ? 'perf' : 'probe',
      url: driver.safeUrl(target.fullUrl),
      captured_at: new Date().toISOString(),
      video: videoInfo,
      viewports,
      runtime: { httpErrors, consoleErrors, pageErrors, requestFailures, slowApis, ...(parsed.perf ? { longTasks, viteDepsRequests } : {}) },
      probes: probes.results,
      hardFails,
      signals,
      verdict: hardFails.length === 0 ? 'PASS' : 'FAIL',
    };

    const telemetryPath = path.join(itemOutDir, 'telemetry.json');
    fs.writeFileSync(telemetryPath, `${JSON.stringify(telemetry, null, 2)}\n`, 'utf8');
    if (recordVideo) recordUiProofSafe(root, telemetryPath);
    return {
      telemetryPath,
      telemetry,
      videoInfo,
      durationMs: Date.now() - t0,
    };
  } finally {
    monitors?.detach();
    await page?.close().catch(() => {});
    await context?.close().catch(() => {});
    if (videoTempDir) fs.rmSync(videoTempDir, { recursive: true, force: true });
  }
}

async function main() {
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) { printHelp(); return 0; }
  installSignalCleanup();

  const root = resolveRoot(parsed.root);
  const uiPolicy = loadUiProbePolicy(root);
  const targets = parsed.urls.map((u) => resolveTarget(u, parsed.app));
  const outDir = path.resolve(process.cwd(), parsed.out);
  fs.mkdirSync(outDir, { recursive: true });
  const probeList = parseProbeList(parsed.probes);

  let flowFn = null;
  if (parsed.flow) {
    const flowMod = require(path.resolve(process.cwd(), parsed.flow));
    flowFn = typeof flowMod === 'function' ? flowMod : flowMod.run;
    if (typeof flowFn !== 'function') throw new Error(`--flow phải export function hoặc { run }: ${parsed.flow}`);
  }

  let ownedBackend = null;
  let ownedServer = null;
  let browser = null;

  try {
    if (parsed.ensureStack) {
      // DAG lock ordering: ALWAYS acquire be-stack first, then fe-<app>
      const beRes = await ensureBackend(root, { e2eSafeMode: true, redactText: driver.redactSensitiveText });
      if (beRes.status === 'started' || beRes.status === 'attached' || beRes.status === 'reused_user') {
        ownedBackend = beRes.owned;
      } else {
        throw new Error(`Backend chưa sẵn sàng (${beRes.status}): ${beRes.error || ''}`);
      }

      const appName = parsed.app || targets[0].app;
      if (appName) {
        const feRes = await ensureFrontend(appName, root, { redactText: driver.redactSensitiveText });
        ownedServer = feRes.owned;
      }
    }

    const { chromium } = require(require.resolve('playwright', { paths: [__dirname] }));
    browser = await chromium.launch({ headless: true });

    // Single-URL mode: 100% backward compatible flat layout
    if (targets.length === 1) {
      const { telemetryPath, telemetry, videoInfo } = await runSingleProbe({
        browser,
        root,
        uiPolicy,
        target: targets[0],
        itemOutDir: outDir,
        parsed,
        probeList,
        authState: null,
        flowFn,
      });
      console.log(telemetryPath);
      const vidLabel = videoInfo ? `${videoInfo.path} (${videoInfo.bytes} bytes, sha256=${videoInfo.sha256.slice(0, 12)})` : 'none (--perf)';
      console.log(`VERDICT: ${telemetry.verdict} | hardFails=${telemetry.hardFails.length} | signals=${telemetry.signals.length} | video=${vidLabel}`);
      return telemetry.verdict === 'PASS' ? 0 : 1;
    }

    // Batch mode: 1 Chromium, 1 lease, 1 in-memory login (never written to disk!)
    const batchStart = Date.now();
    const effectiveConcurrency = (flowFn || parsed.perf) ? 1 : parsed.concurrency;
    const concurrencyNote = parsed.perf && parsed.concurrency > 1 ? 'clamped-to-1-for-perf' : (flowFn && parsed.concurrency > 1 ? 'clamped-to-1-for-flow' : null);
    const firstTarget = targets[0];
    let authState = null;
    let authMode = 'no-auth';

    if (!parsed.noAuth && firstTarget.isHttp && (parsed.app || firstTarget.app)) {
      const bootCtx = await browser.newContext({ viewport: { width: VIEWPORTS[0].width, height: VIEWPORTS[0].height } });
      try {
        const bootPage = await bootCtx.newPage();
        await driver.loginCogain(bootPage, firstTarget.origin, firstTarget.routePath, {
          readySelector: DEFAULT_READY_SELECTOR,
        });
        const landedPath = new URL(bootPage.url()).pathname.replace(/\/+$/, '') || '/';
        if (landedPath === '/login') {
          throw new Error(`Đăng nhập batch thất bại (vẫn ở /login): ${driver.safeUrl(bootPage.url())}`);
        }
        // Strictly kept in RAM — never persisted to disk
        authState = await bootCtx.storageState();
        authMode = 'in-memory-storage-state';
      } finally {
        await bootCtx.close().catch(() => {});
      }
    }

    const items = new Array(targets.length);
    let cursor = 0;
    const workerCount = Math.min(effectiveConcurrency, targets.length);
    const workers = Array.from({ length: workerCount }, async () => {
      while (cursor < targets.length) {
        const idx = cursor++;
        const index = idx + 1;
        const target = targets[idx];
        const slug = urlToSlug(target);
        const relDir = `${String(index).padStart(2, '0')}-${slug}`;
        const itemOutDir = path.join(outDir, relDir);
        const itemStart = Date.now();
        try {
          const { telemetry, videoInfo, durationMs } = await runSingleProbe({
            browser,
            root,
            uiPolicy,
            target,
            itemOutDir,
            parsed,
            probeList,
            authState,
            flowFn,
          });
          items[idx] = {
            index,
            slug,
            url: driver.safeUrl(target.fullUrl),
            dir: relDir,
            verdict: telemetry.verdict,
            hardFailsCount: telemetry.hardFails.length,
            signalsCount: telemetry.signals.length,
            durationMs,
            telemetryPath: path.join(relDir, 'telemetry.json'),
            videoPath: videoInfo ? path.join(relDir, videoInfo.path) : null,
            videoSha256: videoInfo ? videoInfo.sha256 : null,
            error: null,
          };
        } catch (err) {
          items[idx] = {
            index,
            slug,
            url: driver.safeUrl(target.fullUrl),
            dir: relDir,
            verdict: 'ERROR',
            hardFailsCount: 0,
            signalsCount: 0,
            durationMs: Date.now() - itemStart,
            telemetryPath: null,
            videoPath: null,
            videoSha256: null,
            error: driver.redactSensitiveText(err?.message || String(err)).slice(0, 400),
          };
        }
      }
    });
    await Promise.all(workers);

    const passed = items.filter((it) => it && it.verdict === 'PASS').length;
    const failed = items.length - passed;
    const summary = {
      mode: 'batch',
      app: parsed.app || firstTarget.app || null,
      concurrency: effectiveConcurrency,
      ...(concurrencyNote ? { concurrencyNote } : {}),
      total: items.length,
      passed,
      failed,
      totalMs: Date.now() - batchStart,
      authMode,
      items,
    };
    const summaryPath = path.join(outDir, 'batch-summary.json');
    fs.writeFileSync(summaryPath, `${JSON.stringify(summary, null, 2)}\n`, 'utf8');
    console.log(summaryPath);
    console.log(`BATCH VERDICT: ${failed === 0 ? 'PASS' : 'FAIL'} | total=${summary.total} | passed=${passed} | failed=${failed} | concurrency=${effectiveConcurrency} | auth=${authMode} | totalMs=${summary.totalMs}`);
    return failed === 0 ? 0 : 1;
  } finally {
    await browser?.close().catch(() => {});
    // Reverse DAG release order: fe-<app> first, then be-stack
    await stopOwnedProcess(ownedServer);
    await stopOwnedBackend(ownedBackend);
  }
}

if (require.main === module) {
  main()
    .then((code) => { process.exitCode = code; })
    .catch((err) => {
      console.error(`✖ ${driver.redactSensitiveText(err?.message || err)}`);
      process.exitCode = 1;
    });
}

module.exports = { parseArgs, parseProbeList, waitForUiSettled, DEFAULT_READY_SELECTOR };

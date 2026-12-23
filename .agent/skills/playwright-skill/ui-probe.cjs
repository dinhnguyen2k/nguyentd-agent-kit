#!/usr/bin/env node
'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { APP_PORTS, isFrontendListening, ensureFrontend, stopOwnedProcess, installSignalCleanup } = require('./lib/fe-server.cjs');
const { ensureBackend, stopOwnedBackend } = require('./lib/be-server.cjs');
const { collectUxMetrics, injectSomOverlay, removeSomOverlay, runBehavioralProbes } = require('./lib/ux-metrics.js');
const driver = require('./drivers/cogain-auth-driver.cjs');

const VIEWPORTS = [
  { key: '1440x900', width: 1440, height: 900 },
  { key: '1280x720', width: 1280, height: 720 },
];
const ALL_PROBES = ['keyboard', 'invalid-submit', 'error-500', 'double-submit', 'pending-lock', 'dirty-guard', 'filter-f5'];
const DEFAULT_READY_SELECTOR = 'main, [role="main"], table, form, h1';

function printHelp() {
  console.log(`Cogain Unified UI Probe (12 UX Metrics + SoM + Video + 7 Behavioral Probes)

Usage:
  node .agent/skills/playwright-skill/ui-probe.cjs --url <url-or-route> --out <dir> [--app <app>] [--ensure-stack] [--probes <all|none|csv>] [--flow <js-file>] [--no-auth]`);
}

function parseArgs(argv) {
  if (argv.includes('--help') || argv.includes('-h')) return { help: true };
  const opts = { url: null, out: null, app: null, ensureStack: false, probes: 'all', flow: null, noAuth: false, root: null };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--ensure-stack') opts.ensureStack = true;
    else if (a === '--no-auth') opts.noAuth = true;
    else if (a === '--url' && argv[i + 1]) opts.url = argv[++i];
    else if (a === '--out' && argv[i + 1]) opts.out = argv[++i];
    else if (a === '--app' && argv[i + 1]) opts.app = argv[++i];
    else if (a === '--probes' && argv[i + 1]) opts.probes = argv[++i];
    else if (a === '--flow' && argv[i + 1]) opts.flow = argv[++i];
    else if (a === '--root' && argv[i + 1]) opts.root = argv[++i];
    else throw new Error(`Tham số không hợp lệ: ${a}`);
  }
  if (!opts.url || !opts.out) throw new Error('Thiếu --url <url-or-route> hoặc --out <dir>');
  if (opts.app && !APP_PORTS[opts.app]) throw new Error(`--app không hợp lệ: ${opts.app}`);
  return opts;
}

function resolveRoot(explicit) {
  if (explicit) return fs.realpathSync(path.resolve(explicit));
  try {
    const top = execFileSync('git', ['rev-parse', '--show-toplevel'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
    if (top) return fs.realpathSync(top);
  } catch { /* fallback */ }
  return fs.realpathSync(process.cwd());
}

function resolveTarget(opts) {
  if (/^(?:https?|file|data):/i.test(opts.url)) {
    const u = new URL(opts.url);
    const port = Number(u.port) || 0;
    const inferredApp = opts.app || Object.entries(APP_PORTS).find(([, p]) => p === port)?.[0] || null;
    return { fullUrl: u.href, origin: u.origin, routePath: `${u.pathname}${u.search}${u.hash}`, app: inferredApp, isHttp: u.protocol.startsWith('http') };
  }
  if (!opts.app) throw new Error('Route tương đối yêu cầu --app <app>');
  const base = driver.resolveBaseUrl({ app: opts.app });
  const rel = opts.url.startsWith('/') ? opts.url : `/${opts.url}`;
  return { fullUrl: `${base}${rel}`, origin: base, routePath: rel, app: opts.app, isHttp: true };
}

function parseProbeList(spec) {
  if (!spec || spec === 'all') return ALL_PROBES;
  if (spec === 'none') return [];
  return spec.split(',').map((s) => s.trim()).filter((s) => ALL_PROBES.includes(s));
}

function attachRuntimeMonitors(page) {
  const httpErrors = [];
  const consoleErrors = [];
  const pageErrors = [];
  const requestFailures = [];
  const slowApis = [];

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

async function main() {
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) { printHelp(); return 0; }
  installSignalCleanup();

  const root = resolveRoot(parsed.root);
  const target = resolveTarget(parsed);
  const outDir = path.resolve(process.cwd(), parsed.out);
  fs.mkdirSync(outDir, { recursive: true });
  const probeList = parseProbeList(parsed.probes);

  let ownedBackend = null;
  let ownedServer = null;
  let browser = null;
  let context = null;
  let page = null;
  let monitors = null;
  const videoTempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cogain-ui-probe-'));

  try {
    if (parsed.ensureStack) {
      // DAG lock ordering: ALWAYS acquire be-stack first, then fe-<app>
      const beRes = await ensureBackend(root, { e2eSafeMode: true, redactText: driver.redactSensitiveText });
      if (beRes.status === 'started' || beRes.status === 'attached' || beRes.status === 'reused_user') {
        ownedBackend = beRes.owned;
      } else {
        throw new Error(`Backend chưa sẵn sàng (${beRes.status}): ${beRes.error || ''}`);
      }

      if (target.app) {
        const feRes = await ensureFrontend(target.app, root, { redactText: driver.redactSensitiveText });
        ownedServer = feRes.owned;
      }
    }

    const { chromium } = require(require.resolve('playwright', { paths: [__dirname] }));
    browser = await chromium.launch({ headless: true });
    context = await browser.newContext({
      viewport: { width: VIEWPORTS[0].width, height: VIEWPORTS[0].height },
      recordVideo: { dir: videoTempDir, size: { width: VIEWPORTS[0].width, height: VIEWPORTS[0].height } },
    });
    page = await context.newPage();
    const video = page.video();
    monitors = attachRuntimeMonitors(page);

    if (!parsed.noAuth && target.isHttp && (parsed.app || target.app)) {
      await driver.loginCogain(page, target.origin, target.routePath, {
        readySelector: DEFAULT_READY_SELECTOR,
      });
      const landedPath = new URL(page.url()).pathname.replace(/\/+$/, '') || '/';
      if (landedPath === '/login') {
        throw new Error(`Trang vẫn đang ở /login (chưa hoàn tất đăng nhập): ${driver.safeUrl(page.url())}`);
      }
    } else {
      await page.goto(target.fullUrl, { waitUntil: 'domcontentloaded', timeout: 30000 });
    }
    await page.waitForLoadState('networkidle', { timeout: 2500 }).catch(() => {});

    if (parsed.flow) {
      const flowMod = require(path.resolve(process.cwd(), parsed.flow));
      const flowFn = typeof flowMod === 'function' ? flowMod : flowMod.run;
      if (typeof flowFn !== 'function') throw new Error(`--flow phải export function hoặc { run }: ${parsed.flow}`);
      await flowFn(page, { url: target.fullUrl, outDir });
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
      await page.screenshot({ path: path.join(outDir, cleanShot), fullPage: false });
      await injectSomOverlay(page, ux.somElements);
      await page.screenshot({ path: path.join(outDir, somShot), fullPage: false });
      await removeSomOverlay(page);

      viewports[vp.key] = { screenshot: cleanShot, somScreenshot: somShot, settled, durationMs: ux.durationMs, metrics: ux.metrics, somElements: ux.somElements, hardFails: ux.hardFails, signals: ux.signals };
      for (const hf of ux.hardFails) hardFails.push({ source: 'ux', viewport: vp.key, ...hf });
      for (const sg of ux.signals) signals.push({ source: 'ux', viewport: vp.key, ...sg });
    }

    const probes = probeList.length ? await runBehavioralProbes(page, { probes: probeList }) : { results: {}, hardFails: [], signals: [] };
    for (const hf of probes.hardFails) hardFails.push({ source: 'probe', ...hf });
    for (const sg of probes.signals) signals.push({ source: 'probe', ...sg });

    monitors.detach();
    await page.close().catch(() => {});
    await context.close().catch(() => {});
    await browser.close().catch(() => {});
    browser = null;

    const rawVideo = video ? await video.path().catch(() => null) : null;
    if (!rawVideo || !fs.existsSync(rawVideo)) throw new Error('Không ghi được video session.webm');
    const vBuf = fs.readFileSync(rawVideo);
    if (vBuf.length < 4 || vBuf[0] !== 0x1a || vBuf[1] !== 0x45 || vBuf[2] !== 0xdf || vBuf[3] !== 0xa3) {
      throw new Error('Video session.webm không hợp lệ (sai header EBML)');
    }
    const videoDest = path.join(outDir, 'session.webm');
    fs.writeFileSync(videoDest, vBuf);
    const videoInfo = {
      path: 'session.webm',
      sha256: crypto.createHash('sha256').update(vBuf).digest('hex'),
      bytes: vBuf.length,
    };

    if (monitors.httpErrors.length) hardFails.push({ source: 'runtime', code: 'http_errors', message: `${monitors.httpErrors.length} lỗi HTTP >= 400`, detail: monitors.httpErrors });
    if (monitors.pageErrors.length) hardFails.push({ source: 'runtime', code: 'page_errors', message: `${monitors.pageErrors.length} lỗi runtime JS`, detail: monitors.pageErrors });
    if (monitors.slowApis.length) hardFails.push({ source: 'runtime', code: 'slow_apis', message: `${monitors.slowApis.length} API vượt ngưỡng latency`, detail: monitors.slowApis });
    if (monitors.consoleErrors.length) signals.push({ source: 'runtime', code: 'console_errors', message: `${monitors.consoleErrors.length} console.error`, detail: monitors.consoleErrors });
    if (monitors.requestFailures.length) signals.push({ source: 'runtime', code: 'request_failures', message: `${monitors.requestFailures.length} request thất bại`, detail: monitors.requestFailures });

    const telemetry = {
      session_id: process.env.COGAIN_SESSION_ID || null,
      url: driver.safeUrl(target.fullUrl),
      captured_at: new Date().toISOString(),
      video: videoInfo,
      viewports,
      runtime: {
        httpErrors: monitors.httpErrors,
        consoleErrors: monitors.consoleErrors,
        pageErrors: monitors.pageErrors,
        requestFailures: monitors.requestFailures,
        slowApis: monitors.slowApis,
      },
      probes: probes.results,
      hardFails,
      signals,
      verdict: hardFails.length === 0 ? 'PASS' : 'FAIL',
    };

    const telemetryPath = path.join(outDir, 'telemetry.json');
    fs.writeFileSync(telemetryPath, `${JSON.stringify(telemetry, null, 2)}\n`, 'utf8');
    console.log(telemetryPath);
    console.log(`VERDICT: ${telemetry.verdict} | hardFails=${hardFails.length} | signals=${signals.length} | video=${videoInfo.path} (${videoInfo.bytes} bytes, sha256=${videoInfo.sha256.slice(0, 12)})`);
    return telemetry.verdict === 'PASS' ? 0 : 1;
  } finally {
    monitors?.detach();
    await browser?.close().catch(() => {});
    fs.rmSync(videoTempDir, { recursive: true, force: true });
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

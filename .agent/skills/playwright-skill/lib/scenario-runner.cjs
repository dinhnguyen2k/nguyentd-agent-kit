'use strict';
/**
 * Bộ chạy kịch bản UI: một phiên đăng nhập (session.cjs), một trang, các bước chạy tuần tự, có ngân sách thời gian.
 * Tester khai bước trong tệp kịch bản rồi chạy qua `ui-probe.cjs --scenario <file> --only|--all`; không tự viết chromium.launch/đăng nhập.
 * Kết quả: <out>/results.jsonl (ghi thêm sau mỗi mẫu), <out>/summary.json (ghi lại sau mỗi mẫu), <label>.measure.json khi --perf.
 * Mã thoát: 0 đạt; 1 có mẫu lỗi; 2 tham số sai; 3 hết ngân sách còn mẫu chờ; 4 môi trường (phiên, reset, FE không chạy); 75 khóa test-ui-perf đang giữ.
 *
 * Chạy test: node --test .agent/skills/playwright-skill/lib/scenario-runner.test.cjs
 */

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { openAuthed, redactSensitiveText, resolveBaseUrl, DEFAULT_READY_SELECTOR } = require('./session.cjs');

const SKILL_DIR = path.resolve(__dirname, '..');
const ROOT = path.resolve(__dirname, '..', '..', '..', '..');
const DEFAULT_BUDGET_S = 180;
const MAX_BUDGET_S = 270;
const WAIT_CAP_MS = 15000;
const NAV_TIMEOUT_MS = 30000;
const SETTLE_MS = 300;
const NOISE_THRESHOLD = 0.7;
const DEFAULT_VIEWPORTS = { desktop: { width: 1440, height: 900 } };
const BUDGET = Symbol('budget');

class ArgError extends Error {
  constructor(message) {
    super(message);
    this.exitCode = 2;
  }
}

class EnvError extends Error {
  constructor(message) {
    super(message);
    this.exitCode = 4;
  }
}

/** Tải nền: load1 chia số CPU; vượt ngưỡng chỉ gắn nhãn noisy, mẫu vẫn vào số liệu. */
function noiseLabel(load1, cpus, threshold = NOISE_THRESHOLD) {
  const ratio = cpus > 0 ? load1 / cpus : Infinity;
  return { load1: Math.round(load1 * 100) / 100, cpus, ratio: Math.round(ratio * 1000) / 1000, noisy: ratio > threshold };
}

function parseRunArgs(argv) {
  const o = { scenario: null, only: null, all: false, list: false, budgetS: DEFAULT_BUDGET_S, out: null, viewport: null, n: 1, perf: false, label: null, fresh: false, noiseLoad: NOISE_THRESHOLD };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = () => {
      const v = argv[i + 1];
      if (v === undefined || v.startsWith('--')) throw new ArgError(`Thiếu giá trị cho ${arg}`);
      i += 1;
      return v;
    };
    switch (arg) {
      case '--scenario': o.scenario = value(); break;
      case '--only': o.only = value().split(',').map((s) => s.trim()).filter(Boolean); break;
      case '--all': o.all = true; break;
      case '--list': o.list = true; break;
      case '--budget-s': o.budgetS = Number(value()); break;
      case '--out': o.out = value(); break;
      case '--viewport': o.viewport = value(); break;
      case '--n': o.n = Number(value()); break;
      case '--perf': o.perf = true; break;
      case '--noise-load': o.noiseLoad = Number(value()); break;
      case '--label': o.label = value(); break;
      case '--fresh': o.fresh = true; break;
      case '--scenario-only-ignore': break;
      default: throw new ArgError(`Tham số không hợp lệ: ${arg}`);
    }
  }
  return o;
}

/** Kiểm tra toàn bộ tham số và kịch bản trước khi mở trình duyệt; lỗi ném ArgError (exit 2). */
function prepare(o, scenario) {
  if (!scenario || typeof scenario !== 'object' || !scenario.steps || typeof scenario.steps !== 'object') {
    throw new ArgError('Tệp kịch bản phải export object có `steps`');
  }
  const names = Object.keys(scenario.steps);
  const hint = `Bước hợp lệ: ${names.join(', ')}`;
  if (o.all && o.only) throw new ArgError(`Không dùng --only và --all cùng lúc. ${hint}`);
  if (!o.all && !(o.only && o.only.length)) throw new ArgError(`Thiếu --only <bước,...> hoặc --all (chạy toàn bộ phải khai rõ). ${hint}`);
  const selected = o.all ? names : o.only;
  const unknown = selected.filter((n) => !Object.prototype.hasOwnProperty.call(scenario.steps, n));
  if (unknown.length) throw new ArgError(`Bước không tồn tại: ${unknown.join(', ')}. ${hint}`);
  if (!Number.isFinite(o.budgetS) || o.budgetS <= 0) throw new ArgError('--budget-s phải là số dương');
  if (o.budgetS > MAX_BUDGET_S) throw new ArgError(`--budget-s ${o.budgetS} vượt trần ${MAX_BUDGET_S} s`);
  if (!Number.isInteger(o.n) || o.n < 1 || o.n > 50) throw new ArgError('--n phải là số nguyên 1..50');
  if (!Number.isFinite(o.noiseLoad) || o.noiseLoad <= 0) throw new ArgError('--noise-load phải là số dương (tỉ lệ load1/CPU)');
  for (const name of selected) {
    const step = scenario.steps[name];
    if (step.timeoutMs !== undefined && step.timeoutMs > WAIT_CAP_MS) {
      throw new ArgError(`Bước ${name}: timeoutMs ${step.timeoutMs} vượt trần ${WAIT_CAP_MS} ms`);
    }
    if (o.perf) {
      if (typeof step.until !== 'function') throw new ArgError(`Bước ${name} chạy --perf phải có until (hàm trả true khi đích đạt)`);
      if (step.routes) throw new ArgError(`Bước ${name}: không dùng routes (page.route) khi đo --perf`);
    }
  }
  const viewports = scenario.viewports ?? DEFAULT_VIEWPORTS;
  const viewportName = o.viewport ?? Object.keys(viewports)[0];
  if (!viewports[viewportName]) throw new ArgError(`Không có viewport ${viewportName}. Viewport hợp lệ: ${Object.keys(viewports).join(', ')}`);
  let baseUrl;
  try {
    baseUrl = scenario.baseUrl ?? resolveBaseUrl({ app: scenario.app });
  } catch (error) {
    throw new ArgError(`Kịch bản thiếu app/baseUrl hợp lệ: ${error.message}`);
  }
  const name = path.basename(String(o.scenario ?? 'scenario'), '.cjs');
  const outDir = path.resolve(ROOT, o.out ?? path.join('.agent', 'scratch', 'ui-scenario', name));
  const plan = selected.flatMap((stepName) => Array.from({ length: o.n }, (_, i) => ({ step: stepName, i })));
  return {
    name,
    selected,
    plan,
    viewportName,
    viewport: viewports[viewportName],
    baseUrl,
    route: scenario.route ?? '/',
    outDir,
    label: o.label ?? name,
  };
}

/** Chặn điều hướng trong bước (given/act/check) trừ khi bước khai navigates. Trả hàm khôi phục. */
function guardNavigation(page, allowed) {
  if (allowed) return () => {};
  const names = ['goto', 'reload', 'goBack', 'goForward'];
  const saved = names.map((n) => [n, Object.getOwnPropertyDescriptor(page, n)]);
  for (const n of names) {
    page[n] = async () => {
      const error = new Error(`navigation_blocked: page.${n} bị chặn trong bước (khai navigates: true nếu cố ý)`);
      error.code = 'navigation_blocked';
      throw error;
    };
  }
  return () => {
    for (const [n, desc] of saved) {
      if (desc) Object.defineProperty(page, n, desc);
      else delete page[n];
    }
  };
}

/** Đăng ký trong trang một lần: longtask (TBT, long task max) và mốc đầu vào (INP). Chạy trong trang, không tham chiếu biến ngoài. */
function installObserversInPage() {
  if (window.__cg) return;
  const cg = { longtasks: [], inputs: [] };
  window.__cg = cg;
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) cg.longtasks.push({ start: e.startTime, dur: e.duration });
    }).observe({ type: 'longtask' });
  } catch { /* trình duyệt không hỗ trợ */ }
  // Mốc lấy ở capture phase (trước handler app); paint = rAF kép sau khi xử lý.
  for (const type of ['pointerdown', 'keydown', 'click', 'input']) {
    window.addEventListener(type, (e) => {
      const input = { start: e.timeStamp, paint: null };
      cg.inputs.push(input);
      requestAnimationFrame(() => requestAnimationFrame(() => { input.paint = performance.now(); }));
    }, true);
  }
}

/** Thu số đo từ đầu vào đầu tiên sau actStart tới lúc until đạt; thời gian locator của Playwright trước đầu vào bị loại. Chạy trong trang, tự chứa. */
async function collectInPage(actStart) {
  // rAF kép đăng ký sau rAF của mốc đầu vào nên chạy sau khi các mốc đó đã có paint.
  await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  const done = performance.now();
  const cg = window.__cg || { longtasks: [], inputs: [] };
  const first = cg.inputs.find((x) => x.start >= actStart);
  const from = first ? first.start : actStart;
  const lts = cg.longtasks.filter((e) => e.start >= from && e.start <= done);
  const tbt = lts.reduce((sum, e) => sum + Math.max(0, e.dur - 50), 0);
  const ltMax = lts.reduce((m, e) => Math.max(m, e.dur), 0);
  const inps = cg.inputs.filter((x) => x.start >= from && x.paint !== null).map((x) => x.paint - x.start);
  return {
    elapsedMs: Math.round(done - from),
    locatorMs: Math.round(from - actStart),
    tbtMs: Math.round(tbt),
    longtaskMaxMs: Math.round(ltMax),
    inpMs: inps.length ? Math.round(Math.max(...inps)) : null,
  };
}

async function timedAct(page, step, ctx) {
  await page.evaluate(installObserversInPage);
  const actStart = await page.evaluate(() => performance.now());
  if (step.act) await step.act(page, ctx);
  await page.waitForFunction(step.until, null, { timeout: Math.min(step.timeoutMs ?? 10000, WAIT_CAP_MS) });
  return page.evaluate(collectInPage, actStart);
}

async function settle(page) {
  await page.waitForFunction(() => document.readyState === 'complete', null, { timeout: WAIT_CAP_MS });
  await new Promise((resolve) => setTimeout(resolve, SETTLE_MS));
}

/**
 * Chạy một mẫu của một bước trên trang đã mở. Lỗi nghiệp vụ ghi vào rec.error; EnvError (reset, môi trường) ném ra để dừng.
 */
async function runSample(page, scenario, step, ctx, { perf, load1, noiseLoad }) {
  const rec = { type: 'sample', step: ctx.step, i: ctx.i, ok: false, error: null };
  const noise = noiseLabel(load1(), os.cpus().length, noiseLoad);
  rec.load1 = noise.load1;
  const pageErrors = [];
  const onPageError = (err) => pageErrors.push(err.message);
  page.on('pageerror', onPageError);
  try {
    if (scenario.reset) {
      try {
        await scenario.reset(ctx);
      } catch (error) {
        throw new EnvError(`reset thất bại trước mẫu ${ctx.step}#${ctx.i}: ${redactSensitiveText(error.message)}`);
      }
    }
    const t0 = Date.now();
    await page.goto(ctx.url, { waitUntil: 'domcontentloaded', timeout: NAV_TIMEOUT_MS });
    await page.waitForSelector(scenario.ready ?? DEFAULT_READY_SELECTOR, { state: 'visible', timeout: WAIT_CAP_MS });
    rec.readyMs = Date.now() - t0;
    await settle(page);
    if (scenario.snapshot) rec.before = await scenario.snapshot(ctx);

    const restore = guardNavigation(page, step.navigates);
    try {
      if (step.given) await step.given(page, ctx);
      if (perf) {
        Object.assign(rec, await timedAct(page, step, ctx));
      } else {
        if (step.act) await step.act(page, ctx);
        if (step.until) await page.waitForFunction(step.until, null, { timeout: Math.min(step.timeoutMs ?? 10000, WAIT_CAP_MS) });
      }
      if (step.check) await step.check(page, ctx);
    } finally {
      restore();
    }
    if (scenario.snapshot) rec.after = await scenario.snapshot(ctx);
    if (!perf) {
      const allowed = (step.allows ?? []).map((p) => (p instanceof RegExp ? p : new RegExp(p)));
      const unexpected = pageErrors.filter((m) => !allowed.some((rx) => rx.test(m)));
      if (unexpected.length) throw new Error(`pageerror không được phép: ${redactSensitiveText(unexpected[0]).slice(0, 200)}`);
    }
    rec.ok = true;
    rec.noisy = perf && noise.noisy;
  } catch (error) {
    if (error instanceof EnvError) throw error;
    rec.error = redactSensitiveText(`${error.code ? `${error.code}: ` : ''}${error.message}`).slice(0, 500);
  } finally {
    page.off('pageerror', onPageError);
  }
  return rec;
}

function writeSummary(outDir, body) {
  fs.writeFileSync(path.join(outDir, 'summary.json'), `${JSON.stringify(body, null, 2)}\n`);
}

function writeMeasure(outDir, label, scenarioName, viewportName, samples) {
  const cases = {};
  let excludedError = 0;
  for (const s of samples) {
    if (!s.ok) { excludedError += 1; continue; }
    (cases[s.step] ??= []).push({ elapsedMs: s.elapsedMs, locatorMs: s.locatorMs, inpMs: s.inpMs, tbtMs: s.tbtMs, longtaskMaxMs: s.longtaskMaxMs, load1: s.load1, noisy: s.noisy === true });
  }
  const noisy = samples.filter((s) => s.ok && s.noisy).length;
  const doc = { label, scenario: scenarioName, viewport: viewportName, cases, noisy, excluded: { error: excludedError } };
  fs.writeFileSync(path.join(outDir, `${label}.measure.json`), `${JSON.stringify(doc, null, 2)}\n`);
}

async function defaultLease() {
  const { acquireBootLock } = require('./lease-client.cjs');
  return acquireBootLock('test-ui-perf', 5000);
}

async function checkReachable(baseUrl) {
  try {
    await fetch(baseUrl, { signal: AbortSignal.timeout(3000) });
  } catch (error) {
    throw new EnvError(`Frontend không chạy tại ${baseUrl}: ${error.message}`);
  }
}

/**
 * Chạy kịch bản. Trả { exitCode, message, summary }; không gọi process.exit.
 * deps (để test): { scenario, openSession, chromium, acquireLease, load1 }.
 */
async function runScenario(o, deps = {}) {
  let prep;
  let scenario;
  try {
    scenario = deps.scenario ?? loadScenarioFile(o.scenario);
    prep = prepare(o, scenario);
  } catch (error) {
    return { exitCode: error.exitCode ?? 2, message: error.message };
  }
  const { name, plan, viewportName, viewport, baseUrl, route, outDir, label } = prep;
  const budgetS = o.budgetS;
  const perf = o.perf;
  const load1 = deps.load1 ?? (() => os.loadavg()[0]);

  let lease = null;
  if (perf) {
    try {
      lease = await (deps.acquireLease ?? defaultLease)();
    } catch (error) {
      return { exitCode: 75, message: `Khóa test-ui-perf đang được giữ: ${error.message}` };
    }
  }

  const state = { stop: false, done: new Set(), samples: [], session: null, sessionMs: null, error: null };
  const startedAt = new Date().toISOString();
  const jsonlPath = path.join(outDir, 'results.jsonl');
  const pending = () => plan.filter((p) => !state.done.has(`${p.step}#${p.i}`)).map((p) => `${p.step}#${p.i}`);
  const summaryBody = (extra) => ({
    scenario: name,
    label,
    viewport: viewportName,
    perf,
    startedAt,
    budgetS,
    session: state.session,
    sessionMs: state.sessionMs,
    counts: { total: plan.length, ok: state.samples.filter((s) => s.ok).length, failed: state.samples.filter((s) => !s.ok).length, noisy: state.samples.filter((s) => s.noisy).length },
    pending: pending(),
    ...extra,
  });

  let browser = null;
  let outcome = 'done';
  let exitCode = 0;
  try {
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(jsonlPath, `${JSON.stringify({ type: 'start', at: startedAt, scenario: name, budgetS, perf, plan: plan.length })}\n`);
    await checkReachable(baseUrl);
    const { chromium } = deps.chromium ?? require(require.resolve('playwright', { paths: [SKILL_DIR] }));
    browser = await chromium.launch({ headless: true });

    // Ngân sách tính từ khi phiên sẵn sàng; thời gian đăng nhập ghi riêng ở sessionMs.
    const timer = { id: null };
    const budget = new Promise((resolve) => {
      timer.start = () => { timer.id = setTimeout(() => resolve(BUDGET), budgetS * 1000); };
    });
    const work = (async () => {
      const contextOptions = { viewport, ...(scenario.i18n ? { locale: scenario.i18n } : {}) };
      const t0 = Date.now();
      const opened = await (deps.openSession ?? ((b, opts) => openAuthed(b, opts)))(browser, {
        baseUrl,
        route,
        readySelector: scenario.ready ?? DEFAULT_READY_SELECTOR,
        contextOptions,
        fresh: o.fresh || scenario.fresh === true,
      }).catch((error) => {
        throw new EnvError(`Không mở được phiên đăng nhập: ${redactSensitiveText(error.message)}`);
      });
      state.sessionMs = Date.now() - t0;
      state.session = opened.session;
      timer.start();
      const { page } = opened;
      for (const item of plan) {
        if (state.stop) return 'stopped';
        const step = scenario.steps[item.step];
        const ctx = { baseUrl, route, url: new URL(route, baseUrl).href, outDir, step: item.step, i: item.i, viewportName };
        const rec = await runSample(page, scenario, step, ctx, { perf, load1, noiseLoad: o.noiseLoad });
        if (state.stop) return 'stopped';
        state.done.add(`${item.step}#${item.i}`);
        state.samples.push(rec);
        fs.appendFileSync(jsonlPath, `${JSON.stringify(rec)}\n`);
        writeSummary(outDir, summaryBody({ truncated: false, complete: false }));
        if (perf) writeMeasure(outDir, label, name, viewportName, state.samples);
      }
      return 'done';
    })();
    work.catch(() => {});
    try {
      outcome = await Promise.race([work, budget]);
    } finally {
      clearTimeout(timer.id);
      state.stop = true;
    }
    const truncated = outcome === BUDGET && pending().length > 0;
    const failed = state.samples.some((s) => !s.ok);
    exitCode = truncated ? 3 : failed ? 1 : 0;
    const summary = summaryBody({ truncated, complete: true, exitCode });
    writeSummary(outDir, summary);
    fs.appendFileSync(jsonlPath, `${JSON.stringify({ type: 'end', truncated, exitCode })}\n`);
    if (perf) writeMeasure(outDir, label, name, viewportName, state.samples);
    return { exitCode, message: truncated ? `Hết ngân sách ${budgetS} s: còn ${pending().length} mẫu chờ` : 'ok', summary };
  } catch (error) {
    if (outDir && fs.existsSync(outDir)) {
      writeSummary(outDir, summaryBody({ truncated: false, complete: true, exitCode: error.exitCode ?? 4, error: redactSensitiveText(error.message) }));
    }
    return { exitCode: error.exitCode ?? 4, message: redactSensitiveText(error.message) };
  } finally {
    state.stop = true;
    if (browser) await browser.close().catch(() => {});
    if (lease && typeof lease.release === 'function') lease.release();
  }
}

function loadScenarioFile(file) {
  if (!file) throw new ArgError('Thiếu --scenario <tệp kịch bản>');
  const resolved = path.resolve(process.cwd(), file);
  try {
    return require(resolved);
  } catch (error) {
    throw new ArgError(`Không đọc được kịch bản ${file}: ${error.message}`);
  }
}

/** Điểm vào CLI của ui-probe `--scenario`. Trả mã thoát. */
async function runScenarioCli(argv, io = { stdout: process.stdout, stderr: process.stderr }) {
  let o;
  try {
    o = parseRunArgs(argv);
  } catch (error) {
    io.stderr.write(`✖ ${error.message}\n`);
    return 2;
  }
  if (o.list) {
    let scenario;
    try {
      scenario = loadScenarioFile(o.scenario);
    } catch (error) {
      io.stderr.write(`✖ ${error.message}\n`);
      return 2;
    }
    for (const [name, step] of Object.entries(scenario.steps ?? {})) io.stdout.write(`${name}\t${step.desc ?? ''}\n`);
    return 0;
  }
  const result = await runScenario(o);
  io.stdout.write(`${result.message}\n`);
  if (result.summary) io.stdout.write(`${path.relative(ROOT, path.join(path.resolve(ROOT, o.out ?? path.join('.agent', 'scratch', 'ui-scenario', path.basename(String(o.scenario ?? 'scenario'), '.cjs'))), 'summary.json'))}\n`);
  return result.exitCode;
}

module.exports = { runScenario, runScenarioCli, parseRunArgs, prepare, guardNavigation, noiseLabel, EXIT_BUDGET: BUDGET, MAX_BUDGET_S, WAIT_CAP_MS };

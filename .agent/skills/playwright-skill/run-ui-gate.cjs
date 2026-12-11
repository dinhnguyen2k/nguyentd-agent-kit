'use strict';

const { execFileSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { auditUiSurface } = require('./lib/ui-visual-audit.js');
const {
  APP_PORTS,
  isFrontendListening,
  startFrontend,
  stopOwnedProcess,
  installSignalCleanup,
} = require('./lib/fe-server.cjs');
const { ensureBackend, stopOwnedBackend } = require('./lib/be-server.cjs');
let cachedDriver = null;
function getDriver() {
  return cachedDriver || (cachedDriver = require('./drivers/cogain-auth-driver.cjs'));
}
function redactFallback(text) {
  if (cachedDriver?.redactSensitiveText) return cachedDriver.redactSensitiveText(text);
  return String(text || '').replace(/(?:password|secret|token|bearer)\s*[:=]\s*\S+/gi, '[REDACTED]');
}
const EVIDENCE_ROOT = '.agent/reports/ui-evidence';
const loopbackHosts = new Set(['127.0.0.1', 'localhost', '[::1]']);
const SOURCE_EXCLUDED_DIRS = new Set(['.git', 'node_modules', 'dist', 'bin', 'obj', '.next', '.turbo']);

function canonicalJson(value) {
  if (Array.isArray(value)) return `[${value.map((item) => canonicalJson(item)).join(',')}]`;
  if (value && typeof value === 'object') {
    return `{${Object.keys(value).sort().map((key) => `${JSON.stringify(key)}:${canonicalJson(value[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

function digestUiEvidence(payload) {
  if (Buffer.isBuffer(payload)) return sha(payload);
  if (payload && typeof payload === 'object' && !Array.isArray(payload)) {
    const copy = { ...payload };
    delete copy.digest;
    delete copy.signature;
    return sha(canonicalJson(copy));
  }
  return sha(canonicalJson(payload));
}

function gitRepoAndWorktreeIds(root) {
  let rootCanon = root;
  try {
    rootCanon = fs.realpathSync(root);
  } catch {
    rootCanon = path.resolve(root);
  }
  let commonRaw = '.git';
  try {
    const out = execFileSync('git', ['-C', rootCanon, 'rev-parse', '--git-common-dir'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim();
    if (out) commonRaw = out;
  } catch {
    /* fallback */
  }
  const commonAbs = path.isAbsolute(commonRaw) ? commonRaw : path.resolve(rootCanon, commonRaw);
  let commonCanon = commonAbs;
  try {
    commonCanon = fs.realpathSync(commonAbs);
  } catch {
    /* keep unresolved path */
  }
  let wtCanon = rootCanon;
  try {
    const wtOut = execFileSync('git', ['-C', rootCanon, 'rev-parse', '--show-toplevel'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim();
    if (wtOut) wtCanon = fs.realpathSync(wtOut);
  } catch {
    /* fallback */
  }
  return {
    repo_id: sha(commonCanon),
    worktree_id: sha(wtCanon),
  };
}

function collectSourceFiles(root, absDir, relFiles) {
  let entries;
  try {
    entries = fs.readdirSync(absDir, { withFileTypes: true });
  } catch {
    return;
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    if (entry.isDirectory() && SOURCE_EXCLUDED_DIRS.has(entry.name)) continue;
    if (!entry.isDirectory() && entry.name.endsWith('.d.ts')) continue;
    const abs = path.join(absDir, entry.name);
    if (entry.isDirectory() && !entry.isSymbolicLink()) {
      collectSourceFiles(root, abs, relFiles);
    } else {
      relFiles.add(path.relative(root, abs).replace(/\\/g, '/'));
    }
  }
}

function hashFileEntry(root, rel) {
  const abs = path.resolve(root, rel);
  let stat;
  try {
    stat = fs.lstatSync(abs);
  } catch {
    return { path: rel, kind: 'deleted' };
  }
  if (stat.isSymbolicLink()) {
    let target = '';
    try {
      target = fs.readlinkSync(abs);
    } catch {
      target = '';
    }
    return { path: rel, kind: 'symlink', target };
  }
  if (stat.isFile()) {
    const executable = (stat.mode & 0o111) !== 0;
    const hash = sha(fs.readFileSync(abs));
    return { path: rel, kind: 'file', executable, hash };
  }
  return { path: rel, kind: 'other' };
}

function computeUiSourceIdentity(root, sourcePaths) {
  const spSorted = [...new Set((sourcePaths || []).map((p) => String(p || '').replace(/\\/g, '/').trim().replace(/^\.\//, '')).filter(Boolean))].sort();
  const files = new Set();
  for (const sp of spSorted) {
    const abs = path.resolve(root, sp);
    if (fs.existsSync(abs) && fs.lstatSync(abs).isDirectory()) {
      collectSourceFiles(root, abs, files);
    } else {
      files.add(sp);
    }
  }
  const entries = [...files].sort().map((rel) => hashFileEntry(root, rel));
  const source_fingerprint = sha(canonicalJson({ source_paths: spSorted, entries }));
  const { repo_id, worktree_id } = gitRepoAndWorktreeIds(root);
  return {
    repo_id,
    worktree_id,
    source_fingerprint,
    source_paths: spSorted,
  };
}

function validateUiEvidencePlan(plan, root) {
  const errors = [];
  if (!plan || typeof plan !== 'object') errors.push('ui-evidence plan phải là JSON object');
  else {
    if (!Array.isArray(plan.routes) || plan.routes.length === 0) errors.push('ui-evidence plan thiếu routes');
    if (Array.isArray(plan.source_paths)) {
      for (const rel of plan.source_paths) {
        if (!fs.existsSync(path.resolve(root, String(rel || '')))) errors.push(`Plan source_path không tồn tại: ${rel}`);
      }
    }
    if (Array.isArray(plan.viewports) && plan.viewports.length === 0) errors.push('ui-evidence plan viewports rỗng');
  }
  return { status: errors.length === 0 ? 'PASS' : 'FAIL', errors };
}

const api = () => Promise.resolve({ computeUiSourceIdentity, digestUiEvidence, validateUiEvidencePlan });
const fail = (status, message, diagnostics = null) => Object.assign(new Error(message), { status, ...(diagnostics ? { diagnostics } : {}) });
const inside = (root, candidate) => candidate === root || candidate.startsWith(`${root}${path.sep}`);
const sha = (value) => crypto.createHash('sha256').update(value).digest('hex');
const localSourceIdentity = async (root, sourcePaths) => computeUiSourceIdentity(root, sourcePaths);
const normalizePathname = (pathname) => String(pathname || '/').replace(/\/+$/, '') || '/';

function safeLocal(root, value, label) {
  if (typeof value !== 'string' || path.isAbsolute(value) || value.includes('\\') || value.split(/[\\/]/).includes('..')) throw fail('BLOCKED', `Unsafe ${label} path`);
  const full = path.resolve(root, value);
  const evidenceRoot = path.resolve(root, EVIDENCE_ROOT);
  if (!inside(evidenceRoot, full)) throw fail('BLOCKED', `${label} must stay under ${EVIDENCE_ROOT}`);
  let current = root;
  for (const component of path.relative(root, full).split(path.sep).filter(Boolean)) {
    current = path.resolve(current, component);
    let stat;
    try { stat = fs.lstatSync(current); }
    catch (error) {
      if (error.code === 'ENOENT') break;
      throw fail('BLOCKED', `${label} artifact path cannot be inspected`);
    }
    if (stat.isSymbolicLink()) throw fail('BLOCKED', `${label} artifact path contains a symbolic link`);
  }
  return full;
}

function ensureLoopback(baseUrl) {
  let url;
  try { url = new URL(baseUrl); } catch { throw fail('BLOCKED', 'A valid development server URL is required'); }
  if (url.protocol !== 'http:' || !loopbackHosts.has(url.hostname) || url.username || url.password) throw fail('BLOCKED', 'Development server must be an HTTP loopback URL without credentials');
  url.pathname = '/';
  url.search = '';
  url.hash = '';
  return url;
}

function writeOnce(root, filePath, contents) {
  safeLocal(root, path.relative(root, filePath), 'artifact');
  fs.mkdirSync(path.dirname(filePath), { recursive: true, mode: 0o700 });
  safeLocal(root, path.relative(root, filePath), 'artifact');
  fs.chmodSync(path.dirname(filePath), 0o700);
  safeLocal(root, path.relative(root, filePath), 'artifact');
  fs.writeFileSync(filePath, contents, { flag: 'wx', mode: 0o600 });
}

function verifyBaseline(root, artifactDir, baseline) {
  if (!baseline) return;
  if (path.isAbsolute(baseline.path) || baseline.path.includes('\\') || baseline.path.split('/').includes('..')) throw fail('BLOCKED', 'Baseline path is unsafe');
  const imagePath = path.resolve(artifactDir, baseline.path);
  safeLocal(root, path.relative(root, imagePath), 'baseline');
  if (!inside(artifactDir, imagePath) || !fs.existsSync(imagePath) || !inside(fs.realpathSync(artifactDir), fs.realpathSync(imagePath))) throw fail('BLOCKED', 'Baseline must already exist inside the artifact directory');
  const bytes = fs.readFileSync(imagePath);
  if (bytes.length < 24 || !bytes.subarray(0, 8).equals(Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])) ||
      bytes.toString('ascii', 12, 16) !== 'IHDR' || sha(bytes) !== baseline.sha256) {
    throw fail('BLOCKED', 'Baseline PNG does not match its plan digest');
  }
}

function isLoopbackApiGateway(url) {
  return loopbackHosts.has(url.hostname) && (url.port === '5000' || (!url.port && url.protocol === 'http:'));
}

function fixturePathAllowed(fixture) {
  const url = new URL(fixture.path, 'http://fixture.invalid');
  return (
    url.origin === 'http://fixture.invalid' &&
    (url.pathname.startsWith('/api/') || url.pathname.startsWith('/v1/')) &&
    !/auth|login|token|session/i.test(url.pathname)
  );
}

async function installFixtures(page, plan, baseUrl) {
  if (!['mock', 'mixed'].includes(plan.data.mode)) return { count: 0 };
  if (!Array.isArray(plan.fixtures) || !plan.fixtures.length || plan.fixtures.some((fixture) => !fixturePathAllowed(fixture))) {
    throw fail('BLOCKED', 'Mock mode requires explicit, permitted API fixtures');
  }
  const stats = { count: 0 };
  await page.route('**/*', async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const fixture = plan.fixtures.find((item) => item.method === request.method() && item.path === `${url.pathname}${url.search}`);
    const allowedOrigin =
      (url.origin === baseUrl.origin && url.pathname.startsWith('/api/')) ||
      (isLoopbackApiGateway(url) && url.pathname.startsWith('/v1/'));
    if (!fixture || !allowedOrigin || /auth|login|token|session/i.test(url.pathname)) return route.continue();
    stats.count += 1;
    return route.fulfill({ status: fixture.status, contentType: 'application/json', body: JSON.stringify(fixture.body) });
  });
  return stats;
}

function safeMonitorResult(monitors) {
  const consoleCounts = monitors.consoleErrors.reduce((counts, item) => {
    counts[item.type] = (counts[item.type] || 0) + 1;
    return counts;
  }, {});
  const serverErrors = monitors.httpErrors
    .filter((item) => item.status >= 500)
    .map((item) => ({ code: 'http_5xx', status: item.status, method: item.method }));
  return { consoleCounts, serverErrors };
}

function buildDiagnostics(monitors, page = null) {
  const driver = cachedDriver;
  return {
    ...(page ? { final_url: driver?.safeUrl ? driver.safeUrl(page.url()) : String(page.url()).split('?')[0] } : {}),
    console_errors: (monitors?.consoleErrors || []).slice(0, 20).map((e) => ({
      type: e.type,
      text: redactFallback(e.text).slice(0, 500),
    })),
    http_errors: (monitors?.httpErrors || []).slice(0, 20),
    request_failures: (monitors?.requestFailures || []).slice(0, 20),
  };
}

function parseCaptureArguments(args) {
  const opts = { plan: null, out: null, start: false, startBackend: false };
  for (let index = 0; index < args.length; index += 1) {
    const option = args[index];
    if (option === '--start') opts.start = true;
    else if (option === '--start-backend') opts.startBackend = true;
    else if (option === '--ensure-stack') {
      opts.start = true;
      opts.startBackend = true;
    } else if (option === '--plan' && args[index + 1] && !args[index + 1].startsWith('--')) {
      opts.plan = args[++index];
    } else if (option === '--out' && args[index + 1] && !args[index + 1].startsWith('--')) {
      opts.out = args[++index];
    } else {
      throw fail('NOT_RUN', `Unsupported or incomplete capture option: ${option}`);
    }
  }
  if (!opts.plan || !opts.out) {
    throw fail('NOT_RUN', 'Capture requires --plan <plan.json> --out <directory> [--start] [--start-backend] [--ensure-stack]');
  }
  return opts;
}

async function capture(root, captureOpts) {
  installSignalCleanup();
  const files = await api();
  const planFile = safeLocal(root, captureOpts.plan, 'plan');
  const plan = JSON.parse(fs.readFileSync(planFile, 'utf8'));
  const planCheck = files.validateUiEvidencePlan(plan, root);
  if (planCheck.status !== 'PASS') throw fail('FAIL', planCheck.errors.join('; '));
  const artifactDir = safeLocal(root, captureOpts.out, 'artifact directory');
  const evidenceFile = safeLocal(root, path.relative(root, path.join(artifactDir, 'evidence.json')), 'evidence');
  if (fs.existsSync(evidenceFile)) throw fail('BLOCKED', 'Evidence artifacts are write-once');
  fs.mkdirSync(artifactDir, { recursive: true, mode: 0o700 });
  safeLocal(root, captureOpts.out, 'artifact directory');
  fs.chmodSync(artifactDir, 0o700);
  safeLocal(root, captureOpts.out, 'artifact directory');
  verifyBaseline(root, artifactDir, plan.baseline);
  const baseUrl = ensureLoopback(plan.base_url);
  const before = await localSourceIdentity(root, plan.source_paths);
  const { chromium } = require('playwright');
  let browser;
  let context;
  let page;
  let monitors;
  let video;
  let videoInfo;
  let ownedServer = null;
  let ownedBackend = null;
  let fixtureStats = { count: 0 };
  const captures = [];
  const startedAt = new Date().toISOString();
  const os = require('node:os');
  const videoTempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cogain-ui-video-'));
  try {
    if (captureOpts.startBackend) {
      const beRes = await ensureBackend(root, { e2eSafeMode: true, redactText: redactFallback });
      if (beRes.status === 'started') {
        ownedBackend = beRes.owned;
      } else if (beRes.status !== 'reused') {
        const reasonMap = {
          needs_build: `Backend chưa build hoặc DLL cũ (${[...(beRes.missingDlls || []), ...(beRes.staleDlls || [])].map((x) => x.name).join(', ') || 'LocalOrchestrator'})`,
          stale_user_backend: `Backend người dùng đang chạy bản cũ (${(beRes.staleServices || beRes.staleDlls || []).map((x) => x.name).join(', ')}); không tự tắt phiên đang mở`,
          partial_user_backend: 'Một phần Backend đang chạy sẵn; không tự khởi chạy đè',
          unready_user_backend: 'Backend đang lắng nghe nhưng /health/ready chưa sẵn sàng',
          failed: beRes.error || 'Không thể khởi chạy Backend E2E',
        };
        throw fail('BLOCKED', redactFallback(reasonMap[beRes.status] || `Backend chưa sẵn sàng (${beRes.status})`), { backend: beRes });
      }
    }

    const portFromUrl = Number(baseUrl.port) || 80;
    const appName = plan.app && APP_PORTS[plan.app] ? plan.app : Object.entries(APP_PORTS).find(([, p]) => p === portFromUrl)?.[0] || null;
    const targetPort = appName ? APP_PORTS[appName] : portFromUrl;
    const feListening = await isFrontendListening(targetPort);
    if (!feListening) {
      if (!captureOpts.start || !appName) {
        throw fail(
          'BLOCKED',
          appName
            ? `Frontend '${appName}' chưa chạy ở cổng ${targetPort}. Dùng --start hoặc --ensure-stack để tự khởi chạy.`
            : `Frontend tại ${baseUrl.origin} chưa chạy.`,
        );
      }
      ownedServer = await startFrontend(appName, root, { redactText: redactFallback });
    }

    try {
      browser = await chromium.launch({ headless: true });
      context = await browser.newContext({
        viewport: plan.viewports[0],
        recordVideo: { dir: videoTempDir, size: plan.viewports[0] },
      });
      page = await context.newPage();
      video = page.video();
    } catch {
      throw fail('BLOCKED', 'Browser executable or page context is unavailable');
    }
    fixtureStats = await installFixtures(page, plan, baseUrl);
    const driver = getDriver();
    monitors = driver.attachMonitors(page);
    try {
      const firstReadySelector = plan.routes[0].readySelector || plan.readySelector || 'main, [role="main"], table, form, h1, h2';
      await driver.loginCogain(page, baseUrl.href, plan.routes[0].path, { readySelector: firstReadySelector });
    } catch (error) {
      throw fail(
        'BLOCKED',
        `Authentication precondition failed: ${redactFallback(error.message)}`,
        buildDiagnostics(monitors, page),
      );
    }
    for (const route of plan.routes) for (const viewport of plan.viewports) {
      await page.setViewportSize(viewport);
      const expected = new URL(route.path, baseUrl);
      const caseIndex = { console: monitors.consoleErrors.length, http: monitors.httpErrors.length };
      let response;
      try { response = await page.goto(expected.href, { waitUntil: 'domcontentloaded', timeout: 30000 }); }
      catch (error) {
        throw fail('BLOCKED', `Navigation could not reach the planned route ${route.path}: ${redactFallback(error.message)}`, buildDiagnostics(monitors, page));
      }
      if (!response || response.status() >= 400) {
        throw fail('BLOCKED', `Route unavailable (${response?.status() ?? 'no response'}): ${route.path}`, buildDiagnostics(monitors, page));
      }
      const actual = new URL(page.url());
      if (/authentik|login|sign-in/i.test(`${actual.hostname}${actual.pathname}`)) {
        throw fail('BLOCKED', 'Navigation redirected to authentication', buildDiagnostics(monitors, page));
      }
      if (actual.origin !== expected.origin || normalizePathname(actual.pathname) !== normalizePathname(expected.pathname) || actual.search !== expected.search) {
        throw fail('FAIL', `Navigation did not reach the planned route: ${route.path}`, buildDiagnostics(monitors, page));
      }
      for (const action of route.actions || []) {
        const control = page.locator(action.selector);
        await control.waitFor({ state: 'visible', timeout: 10000 }).catch(() => { throw fail('BLOCKED', 'Planned UI action precondition was not met', buildDiagnostics(monitors, page)); });
        if (await control.count() !== 1 || !await control.isVisible()) throw fail('BLOCKED', 'Planned UI action precondition was not met', buildDiagnostics(monitors, page));
        if (action.type === 'click') await control.click();
        else if (action.type === 'fill' && typeof action.value === 'string') await control.fill(action.value);
        else if (action.type === 'select' && typeof action.value === 'string') await control.selectOption(action.value);
        else throw fail('FAIL', 'Unsupported planned UI action', buildDiagnostics(monitors, page));
      }
      const ready = page.locator(route.ready_selector);
      await ready.waitFor({ state: 'visible', timeout: 10000 }).catch(() => { throw fail('BLOCKED', `UI ready condition was not met (${route.ready_selector})`, buildDiagnostics(monitors, page)); });
      if (await ready.count() !== 1) throw fail('BLOCKED', `UI ready selector must identify exactly one element (${route.ready_selector})`, buildDiagnostics(monitors, page));
      if (route.state === 'empty' && !route.empty_state_selector) throw fail('BLOCKED', 'Empty-state route requires an empty-state selector', buildDiagnostics(monitors, page));
      if (route.empty_state_selector) {
        const empty = page.locator(route.empty_state_selector);
        await empty.waitFor({ state: route.state === 'empty' ? 'visible' : 'hidden', timeout: 10000 }).catch(() => { throw fail('BLOCKED', 'Planned UI state precondition was not met', buildDiagnostics(monitors, page)); });
      }
      if (route.state !== 'empty') {
        const confirmation = page.locator(route.dataset_confirmation);
        await confirmation.waitFor({ state: 'visible', timeout: 10000 }).catch(() => { throw fail('BLOCKED', `Dataset confirmation was not visible (${route.dataset_confirmation})`, buildDiagnostics(monitors, page)); });
        if (await confirmation.count() !== 1) throw fail('BLOCKED', `Dataset confirmation selector must identify exactly one element (${route.dataset_confirmation})`, buildDiagnostics(monitors, page));
        await confirmation.scrollIntoViewIfNeeded();
        const box = await confirmation.boundingBox();
        const size = page.viewportSize();
        if (!box || !size || box.x >= size.width || box.y >= size.height || box.x + box.width <= 0 || box.y + box.height <= 0) {
          throw fail('BLOCKED', 'Dataset confirmation is outside the captured viewport', buildDiagnostics(monitors, page));
        }
      }
      const finalUrl = new URL(page.url());
      if (finalUrl.origin !== expected.origin || normalizePathname(finalUrl.pathname) !== normalizePathname(expected.pathname) || finalUrl.search !== expected.search) {
        throw fail('FAIL', 'Planned actions changed the route or query before capture', buildDiagnostics(monitors, page));
      }
      const audit = await auditUiSurface(page);
      const captureTime = new Date().toISOString();
      const filename = `${sha(`${route.path}:${route.state}:${viewport.width}x${viewport.height}`).slice(0, 20)}.png`;
      const image = path.join(artifactDir, filename);
      const safeImage = safeLocal(root, path.relative(root, image), 'image');
      if (fs.existsSync(safeImage)) throw fail('BLOCKED', 'Image artifact already exists');
      const buffer = await page.screenshot({ type: 'png', fullPage: false });
      const capturedUrl = new URL(page.url());
      if (capturedUrl.origin !== expected.origin || normalizePathname(capturedUrl.pathname) !== normalizePathname(expected.pathname) || capturedUrl.search !== expected.search ||
          /authentik|login|sign-in/i.test(`${capturedUrl.hostname}${capturedUrl.pathname}`)) {
        throw fail('FAIL', 'Navigation changed during screenshot capture', buildDiagnostics(monitors, page));
      }
      if (route.state !== 'empty') {
        const confirmation = page.locator(route.dataset_confirmation);
        if (await confirmation.count() !== 1 || !await confirmation.isVisible()) throw fail('BLOCKED', 'Dataset confirmation changed during screenshot capture');
        if (route.empty_state_selector) {
          const empty = page.locator(route.empty_state_selector);
          if (await empty.count() > 0 && await empty.isVisible()) throw fail('BLOCKED', 'Empty-state marker appeared during screenshot capture');
        }
      } else {
        const empty = page.locator(route.empty_state_selector);
        if (await empty.count() !== 1 || !await empty.isVisible()) throw fail('BLOCKED', 'Empty-state marker changed during screenshot capture');
      }
      writeOnce(root, image, buffer);
      const dimensions = {
        width: buffer.readUInt32BE(16),
        height: buffer.readUInt32BE(20),
      };
      const monitorsResult = safeMonitorResult({
        consoleErrors: monitors.consoleErrors.slice(caseIndex.console),
        httpErrors: monitors.httpErrors.slice(caseIndex.http),
      });
      const runtimeReviewSignals = Object.entries(monitorsResult.consoleCounts)
        .filter(([, count]) => count > 0)
        .map(([type]) => ({ code: `runtime_${type}_error`, message: 'Runtime errors require independent review.', assessment: 'needs_follow_up' }));
      captures.push({
        route: route.path, state: route.state, viewport, actual_url: finalUrl.href, captured_at: captureTime,
        image: filename, image_digest: files.digestUiEvidence(buffer), image_width: dimensions.width, image_height: dimensions.height,
        confirmed_errors: [...audit.confirmed_errors, ...monitorsResult.serverErrors],
        ...(plan.baseline ? { baseline: plan.baseline } : {}),
        review_signals: [
          ...audit.review_signals.map(({ code, message, category }) => ({ code, message, category, assessment: 'needs_follow_up' })),
          ...runtimeReviewSignals.map((signal) => ({ ...signal, category: 'system_drift' })),
        ],
        ...(audit.dom_metrics ? { dom_metrics: audit.dom_metrics } : {}),
        unmet_preconditions: audit.unmet_preconditions,
      });
    }
    monitors?.detach();
    await page?.close().catch(() => {});
    await context?.close().catch(() => {});
    await browser?.close().catch(() => {});
    browser = null;
    const rawVideoPath = video ? await video.path().catch(() => null) : null;
    if (!rawVideoPath || !fs.existsSync(rawVideoPath)) {
      throw fail('BLOCKED', 'Playwright verification video recording (.webm) was not produced');
    }
    const videoBuf = fs.readFileSync(rawVideoPath);
    if (videoBuf.length < 4 || videoBuf[0] !== 0x1a || videoBuf[1] !== 0x45 || videoBuf[2] !== 0xdf || videoBuf[3] !== 0xa3) {
      throw fail('BLOCKED', 'Playwright verification video recording is not a valid WebM/EBML file');
    }
    const videoFilename = 'session.webm';
    const videoDest = path.join(artifactDir, videoFilename);
    writeOnce(root, videoDest, videoBuf);
    videoInfo = {
      path: videoFilename,
      sha256: sha(videoBuf),
      bytes: videoBuf.length,
    };
  } finally {
    monitors?.detach();
    await browser?.close().catch(() => {});
    fs.rmSync(videoTempDir, { recursive: true, force: true });
    await stopOwnedProcess(ownedServer);
    await stopOwnedBackend(ownedBackend);
  }
  if (['mock', 'mixed'].includes(plan.data.mode) && fixtureStats.count === 0) throw fail('BLOCKED', 'Mock mode did not fulfill any planned fixture request');
  const after = await localSourceIdentity(root, plan.source_paths);
  const evidence = {
    kind: 'capture', version: 2, plan_digest: files.digestUiEvidence(plan),
    source_before: before, source_after: after, base_url: baseUrl.origin, data_mode: plan.data.mode, fixture_fulfillments: fixtureStats.count, captured_at: startedAt, captures,
    video: videoInfo,
    runtime_errors: safeMonitorResult(monitors),
    unmet_preconditions: JSON.stringify(before) !== JSON.stringify(after) ? ['Local UI source changed during capture'] : [],
  };
  writeOnce(root, evidenceFile, `${JSON.stringify(evidence, null, 2)}\n`);
  console.log(path.relative(root, path.join(artifactDir, 'evidence.json')));
}

function parseReviewArguments(args) {
  const values = { images: [], findings: [], signals: [] };
  for (let index = 0; index < args.length; index += 2) {
    const option = args[index];
    const value = args[index + 1];
    if (!value || !option.startsWith('--')) throw fail('NOT_RUN', 'Review arguments require option/value pairs');
    if (option === '--image') values.images.push(value);
    else if (option === '--finding') values.findings.push(value);
    else if (option === '--signal') values.signals.push(value);
    else if (['--evidence', '--output', '--reviewer', '--decision', '--video'].includes(option) && values[option.slice(2)] === undefined) values[option.slice(2)] = value;
    else throw fail('NOT_RUN', `Unsupported review option: ${option}`);
  }
  return values;
}

function recordReview(root, args) {
  const values = parseReviewArguments(args);
  if (!values.evidence || !values.output || !values.reviewer || !['PASS', 'FAIL'].includes(values.decision) || !values.images.length || !values.video) {
    throw fail('NOT_RUN', 'Review requires evidence, output, reviewer, decision, --video <sha256>, and at least one explicit --image digest');
  }
  const evidencePath = safeLocal(root, values.evidence, 'evidence');
  const evidence = JSON.parse(fs.readFileSync(evidencePath, 'utf8'));
  const outputPath = safeLocal(root, values.output, 'review');
  const findings = values.findings.map((item) => {
    const separator = item.indexOf(':');
    const secondSeparator = item.indexOf(':', separator + 1);
    if (separator < 1 || secondSeparator < 0) throw fail('FAIL', 'Finding must use <category>:<severity>:<message>');
    const category = item.slice(0, separator);
    if (!['broken', 'system_drift', 'taste'].includes(category)) throw fail('FAIL', 'Finding category is invalid');
    const severity = item.slice(separator + 1, secondSeparator);
    const message = item.slice(secondSeparator + 1);
    if (!['critical', 'major', 'minor', 'observation'].includes(severity) || !message.trim() || /[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}|\b(?:\+?\d[\d ()-]{7,}\d)\b|(?:password|secret|token|bearer)\s*[:=]/i.test(message)) {
      throw fail('BLOCKED', 'Finding is invalid or contains sensitive text');
    }
    return { category, severity, message };
  });
  const signalAssessments = values.signals.map((item) => {
    const separator = item.indexOf('=');
    const categorySeparator = item.indexOf(':', separator + 1);
    const code = item.slice(0, separator);
    const category = item.slice(separator + 1, categorySeparator);
    const assessment = item.slice(categorySeparator + 1);
    if (separator < 1 || categorySeparator < 0 || !['broken', 'system_drift', 'taste'].includes(category) || !['confirmed', 'dismissed', 'needs_follow_up'].includes(assessment)) throw fail('FAIL', 'Signal must use <code>=<category>:<assessment>');
    return { code, category, assessment, message: `Reviewer assessment: ${assessment}` };
  });
  if (values.decision === 'PASS' && findings.some((item) => item.category !== 'taste' && ['critical', 'major'].includes(item.severity))) throw fail('FAIL', 'PASS review cannot include critical or major broken/system-drift findings');
  if (values.decision === 'PASS' && signalAssessments.some((item) => item.assessment === 'needs_follow_up')) throw fail('BLOCKED', 'PASS review cannot leave signals unresolved');
  if (values.decision === 'PASS' && signalAssessments.some((item) => item.assessment === 'confirmed' && item.category !== 'taste')) throw fail('FAIL', 'PASS review cannot confirm broken/system-drift signals');
  const review = {
    kind: 'review', version: 2, plan_digest: evidence.plan_digest,
    reviewer: values.reviewer, reviewed_images: values.images, reviewed_video: values.video, findings, signal_assessments: signalAssessments,
    decision: values.decision,
  };
  if (!evidence.video?.sha256 || values.video !== evidence.video.sha256) {
    throw fail('FAIL', 'Review must reference the recorded capture video digest via --video <sha256>');
  }
  return api().then(({ digestUiEvidence }) => {
    review.evidence_digest = digestUiEvidence(evidence);
    const expectedSignals = new Set((evidence.captures || []).flatMap((capture) => capture.review_signals.map((signal) => signal.code)));
    const assessedCodes = signalAssessments.map((signal) => signal.code);
    if (new Set(assessedCodes).size !== assessedCodes.length || expectedSignals.size !== assessedCodes.length || assessedCodes.some((code) => !expectedSignals.has(code))) throw fail('FAIL', 'Review must explicitly assess every evidence signal exactly once');
    if (review.reviewed_images.length !== evidence.captures.length || [...review.reviewed_images].sort().some((image, index) => image !== evidence.captures.map((capture) => capture.image_digest).sort()[index])) {
      throw fail('FAIL', 'Review must list every captured image digest, including repeated identical images');
    }
    writeOnce(root, outputPath, `${JSON.stringify(review, null, 2)}\n`);
    console.log(path.relative(root, outputPath));
  });
}

function printHelp() {
  console.log(`Cogain UI Visual Evidence Gate

Usage:
  node .agent/skills/playwright-skill/run-ui-gate.cjs capture --plan <plan.json> --out <directory> [--start] [--start-backend] [--ensure-stack]
  node .agent/skills/playwright-skill/run-ui-gate.cjs review --evidence <capture.json> --output <review.json> --reviewer <name> --decision <PASS|FAIL> --image <sha256> --video <sha256> [--finding <category:severity:message>] [--signal <code=category:assessment>]
  node .agent/skills/playwright-skill/run-ui-gate.cjs --help`);
}

async function main() {
  const argv = process.argv.slice(2);
  if (argv.includes('--help') || argv.includes('-h')) {
    printHelp();
    return;
  }
  const [command, ...args] = argv;
  const root = fs.realpathSync(process.cwd());
  if (command === 'capture') return capture(root, parseCaptureArguments(args));
  if (command === 'review') return recordReview(root, args);
  throw fail('NOT_RUN', 'Usage: run-ui-gate.cjs capture --plan <plan.json> --out <directory> [--start] [--start-backend] [--ensure-stack] | review --evidence <capture.json> --output <review.json> --reviewer <name> --decision <PASS|FAIL> --image <sha256> --video <sha256> [--finding <category:severity:message>] [--signal <code=category:assessment>]');
}

if (require.main === module) {
  main().catch((error) => {
    const status = error.status || (['MODULE_NOT_FOUND', 'ENOENT'].includes(error.code) ? 'NOT_RUN' : 'FAIL');
    console.log(JSON.stringify({
      status,
      errors: [redactFallback(error.message)],
      ...(error.diagnostics ? { diagnostics: error.diagnostics } : {}),
    }));
    process.exitCode = status === 'PASS' ? 0 : 1;
  });
} else {
  module.exports = { computeUiSourceIdentity, collectSourceFiles, digestUiEvidence, validateUiEvidencePlan };
}

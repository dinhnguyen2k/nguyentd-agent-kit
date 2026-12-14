#!/usr/bin/env node
/**
 * Cogain Reusable Playwright + Chrome DevTools (CDP) CLI.
 * - Dùng chung driver Authentik (`../drivers/cogain-auth-driver.cjs`) & DOM audit (`../lib/ui-visual-audit.js`).
 * - Lazy-require driver & playwright để `--help` và `detect-servers` chạy không cần Chromium/auth driver.
 * - Chỉ chạy trên loopback dev URL, không đụng Chrome profile cá nhân, redact mọi secret.
 */
'use strict';

const http = require('node:http');
const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  APP_PORTS,
  isFrontendListening,
  detectFrontendServers,
  startFrontend,
  stopOwnedProcess,
  installSignalCleanup,
} = require('../lib/fe-server.cjs');
const {
  probeBackendServers,
  checkBackendFreshness,
  ensureBackend,
  stopOwnedBackend,
} = require('../lib/be-server.cjs');

const SCHEMA_VERSION = 1;
const SKILL_DIR = path.resolve(__dirname, '..');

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
  detect-servers   Dò các dev server frontend (3001..3007), thêm --all để kiểm luôn 7 backend hosts + freshness
  probe            Đăng nhập nếu có auth driver cục bộ, mở route, chạy auditUiSurface + console/HTTP + optional screenshot
  cdp-perf         Mở route qua Playwright + Chrome DevTools Protocol (Performance.getMetrics + Resource Timing)
  draft-plan       Sinh khung plan.json chuẩn .agent/contracts/ui-evidence.schema.json cho run-ui-gate.cjs

Options:
  --app <name>           bizdoc | erp | hrm | crm | helpdesk | interactive | workflow
  --route </path>        Đường dẫn route bắt đầu bằng '/' (vd: /sales-order)
  --viewport <WxH>       Kích thước viewport (mặc định: 1440x900)
  --out <file>           Đường dẫn lưu PNG (probe) hoặc plan.json (draft-plan)
  --video <file.webm>    Đường dẫn lưu video đối soát (.webm; probe tự động ghi nếu bỏ trống)
  --start                Tự khởi chạy frontend bằng pnpm dev nếu cổng đích chưa có server (probe/cdp-perf)
  --start-backend        Tự khởi chạy backend Aspire ở chế độ an toàn E2E nếu chưa chạy (probe/cdp-perf)
  --ensure-stack         Bật cả --start và --start-backend để tự chuẩn bị trọn stack local (probe/cdp-perf)
  --all                  Dò cả frontend, backend (/health, /health/ready) và freshness (detect-servers)
  --doctor               Kiểm tra thêm HTTP Vite overlay và sẵn sàng auth (không lộ bí mật; tự bật --all)
  --ready-selector <css> Chờ phần tử này hiển thị trước khi xác nhận route (probe/cdp-perf)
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
    .replace(/(["']?(?:password|secret|token|authorization|access_token|refresh_token|id_token|code)["']?\s*[:=]\s*["']?)[^"'\s,;]+/gi, '$1[REDACTED]');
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
    start: false,
    startBackend: false,
    all: false,
    doctor: false,
    readySelector: null,
    json: false,
  };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--json') opts.json = true;
    else if (arg === '--start') opts.start = true;
    else if (arg === '--start-backend') opts.startBackend = true;
    else if (arg === '--ensure-stack') {
      opts.start = true;
      opts.startBackend = true;
    } else if (arg === '--all') opts.all = true;
    else if (arg === '--doctor') {
      opts.doctor = true;
      opts.all = true;
    }
    else if (arg === '--app' && argv[i + 1]) opts.app = argv[++i];
    else if (arg === '--route' && argv[i + 1]) opts.route = argv[++i];
    else if (arg === '--viewport' && argv[i + 1]) opts.viewport = argv[++i];
    else if (arg === '--out' && argv[i + 1]) opts.out = argv[++i];
    else if (arg === '--video' && argv[i + 1]) opts.video = argv[++i];
    else if (arg === '--implementer' && argv[i + 1]) opts.implementer = argv[++i];
    else if (arg === '--root' && argv[i + 1]) opts.root = argv[++i];
    else if (arg === '--ready-selector' && argv[i + 1]) opts.readySelector = argv[++i];
    else if (arg === '--source' && argv[i + 1]) {
      opts.source.push(...argv[++i].split(',').map((s) => s.trim()).filter(Boolean));
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }
  if ((opts.start || opts.startBackend) && !['probe', 'cdp-perf'].includes(command)) {
    return { error: '--start / --start-backend / --ensure-stack chỉ dùng với probe hoặc cdp-perf.', code: EXIT.INVALID_ARGS };
  }
  if (opts.all && command !== 'detect-servers') {
    return { error: '--all chỉ dùng với detect-servers.', code: EXIT.INVALID_ARGS };
  }
  if (opts.doctor && command !== 'detect-servers') {
    return { error: '--doctor chỉ dùng với detect-servers.', code: EXIT.INVALID_ARGS };
  }
  if (opts.readySelector && !['probe', 'cdp-perf'].includes(command)) {
    return { error: '--ready-selector chỉ dùng với probe hoặc cdp-perf.', code: EXIT.INVALID_ARGS };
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

function probeHttpGet(host, port, urlPath = '/', timeoutMs = 1500) {
  return new Promise((resolve) => {
    const req = http.request({ host, port, path: urlPath, method: 'GET', timeout: timeoutMs }, (res) => {
      const chunks = [];
      let total = 0;
      res.on('data', (chunk) => {
        if (total < 16384) {
          chunks.push(chunk);
          total += chunk.length;
        }
      });
      res.on('end', () => {
        resolve({
          statusCode: res.statusCode ?? null,
          body: Buffer.concat(chunks).toString('utf8').slice(0, 16384),
          error: null,
        });
      });
    });
    req.on('timeout', () => req.destroy(new Error(`Timeout ${timeoutMs}ms`)));
    req.on('error', (error) => resolve({ statusCode: null, body: '', error: error.code || error.message }));
    req.end();
  });
}

async function runDoctorChecks(frontend, targetRoot) {
  const viteChecks = await Promise.all(
    (frontend || []).map(async (srv) => {
      const res = await probeHttpGet('127.0.0.1', srv.port, '/', 1500);
      const hasOverlay = /vite-error-overlay|__vite_error__|Internal server error/i.test(res.body || '');
      const ok = !res.error && (res.statusCode ?? 0) >= 200 && (res.statusCode ?? 0) < 400 && !hasOverlay;
      return {
        app: srv.app,
        port: srv.port,
        statusCode: res.statusCode,
        hasViteOverlay: hasOverlay,
        ok,
        error: res.error,
      };
    }),
  );
  const driverPresent = fs.existsSync(path.join(SKILL_DIR, 'drivers', 'cogain-auth-driver.cjs'));
  const hasAuthEnv = Boolean(process.env.COGAIN_E2E_USERNAME || process.env.COGAIN_E2E_PASSWORD || process.env.COGAIN_AUTH_COOKIE);
  let hasLocalAuthFile = false;
  if (targetRoot) {
    try {
      hasLocalAuthFile = fs.existsSync(path.join(targetRoot, '.agent', '.config')) &&
        fs.readdirSync(path.join(targetRoot, '.agent', '.config')).some((n) => n.includes('e2e') || n.includes('auth'));
    } catch {
      hasLocalAuthFile = false;
    }
  }
  const viteOk = viteChecks.every((c) => c.ok);
  const authReady = driverPresent && (hasAuthEnv || hasLocalAuthFile);
  return {
    vite_checks: viteChecks,
    auth_ready: {
      driver_present: driverPresent,
      env_or_local_config_present: hasAuthEnv || hasLocalAuthFile,
      ready: authReady,
    },
    overall_ok: viteOk && driverPresent,
  };
}

async function detectServers(allMode = false, targetRoot = null, doctorMode = false) {
  const frontend = await detectFrontendServers();
  if (!allMode) return frontend;
  const backend = await probeBackendServers();
  const freshness = targetRoot ? checkBackendFreshness(targetRoot) : null;
  if (!doctorMode) return { frontend, backend, freshness };
  const doctor = await runDoctorChecks(frontend, targetRoot);
  return { frontend, backend, freshness, doctor };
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

  installSignalCleanup();
  const baseUrl = driver.resolveBaseUrl({ app: opts.app });
  let ownedServer = null;
  let ownedBackend = null;
  let videoTempDir = null;
  try {
    if (opts.startBackend) {
      const beRes = await ensureBackend(targetRoot, { e2eSafeMode: true, redactText });
      if (beRes.status === 'started') {
        ownedBackend = beRes.owned;
      } else if (beRes.status !== 'reused') {
        const reasonMap = {
          needs_build: `Backend chưa build hoặc DLL đang cũ (${[...(beRes.missingDlls || []), ...(beRes.staleDlls || [])].map((x) => x.name).join(', ') || 'LocalOrchestrator'}). Cần build targeted qua verifier trước khi chạy E2E.`,
          stale_user_backend: `Backend người dùng đang chạy nhưng mã nguồn đã thay đổi (${(beRes.staleServices || beRes.staleDlls || []).map((x) => x.name).join(', ')}). Không tự tắt phiên dev của bạn; hãy restart hoặc cho phép restart.`,
          partial_user_backend: 'Một phần Backend đang chạy sẵn; không tự khởi chạy đè lên phiên dev đang mở.',
          unready_user_backend: 'Backend đang lắng nghe nhưng /health/ready chưa sẵn sàng (kiểm tra kết nối PostgreSQL/VPN).',
          failed: beRes.error || 'Không thể khởi chạy Backend E2E.',
        };
        return {
          code: EXIT.DEGRADED,
          payload: {
            schema_version: SCHEMA_VERSION,
            status: 'degraded',
            error: redactText(reasonMap[beRes.status] || `Backend chưa sẵn sàng (${beRes.status}).`),
            scope: { command: opts.command, app: opts.app, base_url: baseUrl },
            findings: [beRes],
            changes: [],
            skipped: [],
            verification: { status: 'blocked' },
          },
        };
      }
    }

    let isListening = await isFrontendListening(APP_PORTS[opts.app]);
    if (!isListening && !opts.start) {
      return {
        code: EXIT.DEGRADED,
        payload: {
          schema_version: SCHEMA_VERSION,
          status: 'degraded',
          error: `Dev server cho '${opts.app}' chưa chạy ở cổng ${APP_PORTS[opts.app]}. Dùng --start (hoặc --ensure-stack) để runner tự chạy pnpm dev.`,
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
    const shouldRecordVideo = opts.command === 'probe' || opts.command === 'cdp-perf';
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
    videoTempDir = shouldRecordVideo ? fs.mkdtempSync(path.join(os.tmpdir(), 'cogain-browser-video-')) : null;
    if (!isListening) {
      try {
        ownedServer = await startFrontend(opts.app, targetRoot, { redactText });
        isListening = true;
      } catch (error) {
        return {
          code: EXIT.DEGRADED,
          payload: {
            schema_version: SCHEMA_VERSION,
            status: 'degraded',
            error: redactText(error.message),
            scope: { command: opts.command, app: opts.app, base_url: baseUrl },
            findings: [],
            changes: [],
            skipped: [],
            verification: { status: 'blocked' },
          },
        };
      }
    }
  let browser;
  let context;
  let page;
  let monitors;
  let pageVideo = null;
  let failureResult = null;
  const saveVideo = async () => {
    if (!shouldRecordVideo || !pageVideo || !videoOutAbs) return null;
    const rawVid = await pageVideo.path().catch(() => null);
    if (!rawVid || !fs.existsSync(rawVid)) return null;
    const vbuf = fs.readFileSync(rawVid);
    if (vbuf.length < 4 || vbuf[0] !== 0x1a || vbuf[1] !== 0x45 || vbuf[2] !== 0xdf || vbuf[3] !== 0xa3) return null;
    fs.writeFileSync(videoOutAbs, vbuf);
    return {
      path: path.relative(targetRoot, videoOutAbs),
      sha256: crypto.createHash('sha256').update(vbuf).digest('hex'),
      bytes: vbuf.length,
    };
  };
  try {
    browser = await pw.chromium.launch({ headless: true });
    context = await browser.newContext({
      viewport: opts.vp,
      ...(shouldRecordVideo ? { recordVideo: { dir: videoTempDir, size: opts.vp } } : {}),
    });
    page = await context.newPage();
    pageVideo = shouldRecordVideo ? page.video() : null;
    monitors = driver.attachMonitors(page);
    const runStartedAt = Date.now();
    const authResult = await driver.loginCogain(page, baseUrl, opts.route, {
      readySelector: opts.readySelector,
      readyTimeoutMs: opts.readySelector ? 60000 : undefined,
    });
    if (!authResult.authenticated) throw new Error('Không xác nhận được trạng thái đăng nhập hoặc trang công khai.');
    const routeStartedAt = Date.now();
    let cdp = null;
    if (opts.command === 'cdp-perf') {
      cdp = await context.newCDPSession(page);
      await cdp.send('Performance.enable');
    }

    const targetUrl = new URL(opts.route, baseUrl).href;
    let response = null;
    if (opts.command === 'cdp-perf') {
      response = await page.goto(targetUrl, { waitUntil: 'domcontentloaded', timeout: 30000 });
      await page.waitForLoadState('networkidle', { timeout: 10000 }).catch(() => {});
    }
    const navElapsedMs = Date.now() - (opts.command === 'probe' ? runStartedAt : routeStartedAt);
    const expected = new URL(targetUrl);
    const actual = new URL(page.url());
    const normalizePath = (pathname) => pathname.replace(/\/+$/, '') || '/';
    let routeFailure = null;
    if (actual.origin !== expected.origin || normalizePath(actual.pathname) !== normalizePath(expected.pathname) || actual.search !== expected.search) {
      routeFailure = `Điều hướng sai đích: mong đợi ${driver.safeUrl(targetUrl)}, nhận ${driver.safeUrl(page.url())}.`;
    } else if (response && response.status() >= 400) {
      routeFailure = `Route trả HTTP ${response.status()}.`;
    }
    let selectorFailure = null;
    if (!routeFailure && opts.readySelector) {
      try {
        await page.locator(opts.readySelector).first().waitFor({ state: 'visible', timeout: 60000 });
      } catch {
        selectorFailure = `Không thấy phần tử sẵn sàng --ready-selector '${redactText(opts.readySelector)}'.`;
      }
    }
    const visibleAppError = await page.evaluate(() => {
      const visible = (element) => {
        const style = window.getComputedStyle(element);
        const rect = element.getBoundingClientRect();
        return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
      };
      const errorPattern = /error|failed|failure|cannot|unable|unauthorized|forbidden|denied|unavailable|lỗi|không thể|thất bại|không kết nối|đã xảy ra lỗi|timeout/i;
      const alerts = [...document.querySelectorAll('[role="alert"], [aria-live="assertive"]')]
        .filter(visible)
        .map((element) => element.innerText || element.textContent || '')
        .filter((text) => errorPattern.test(text));
      const body = document.body?.innerText || '';
      const knownErrorMatch = body.match(/không thể vào hệ thống|network error|application error|something went wrong|internal server error|unable to connect|failed to fetch/i);
      return {
        detected: Boolean(knownErrorMatch) || alerts.some((text) => text.trim().length > 0),
        text: alerts.filter((text) => text.trim()).join(' ').slice(0, 1000) || knownErrorMatch?.[0] || '',
      };
    });
    if (!routeFailure && visibleAppError.detected) routeFailure = 'Trang hiển thị lỗi ứng dụng hoặc xác thực.';
    if (!routeFailure && monitors.httpErrors.length > 0) routeFailure = 'Có yêu cầu HTTP lỗi trong quá trình tải route.';
    if (!routeFailure && selectorFailure) routeFailure = selectorFailure;
    if (routeFailure) {
      monitors?.detach();
      await context.close().catch(() => {});
      context = null;
      await browser.close().catch(() => {});
      browser = null;
      const savedVideo = await saveVideo();
      const result = {
        code: EXIT.FAIL,
        payload: {
          schema_version: SCHEMA_VERSION,
          status: 'failed',
          error: routeFailure,
          scope: { command: opts.command, app: opts.app, route: opts.route, viewport: opts.vp },
          findings: [{
            final_url: driver.safeUrl(page.url()),
            ...(savedVideo ? { video: savedVideo } : {}),
            visible_app_error: redactText(visibleAppError.text),
            console_errors: monitors.consoleErrors.map((e) => ({ type: e.type, text: redactText(e.text) })),
            http_errors: monitors.httpErrors,
            request_failures: (monitors.requestFailures || []).slice(0, 20),
          }],
          changes: [],
          skipped: [],
          verification: { status: 'failed' },
        },
      };
      return result;
    }

    if (opts.command === 'probe') {
      const audit = await auditUiSurface(page);
      if (audit.confirmed_errors?.length) {
        monitors?.detach();
        await context.close().catch(() => {});
        context = null;
        await browser.close().catch(() => {});
        browser = null;
        const savedVideo = await saveVideo();
        return {
          code: EXIT.FAIL,
          payload: {
            schema_version: SCHEMA_VERSION,
            status: 'failed',
            error: 'DOM audit xác nhận trang có lỗi ứng dụng.',
            scope: { command: opts.command, app: opts.app, route: opts.route, viewport: opts.vp },
            findings: [{
              final_url: driver.safeUrl(page.url()),
              ...(savedVideo ? { video: savedVideo } : {}),
              confirmed_errors: audit.confirmed_errors,
              console_errors: monitors.consoleErrors.map((e) => ({ type: e.type, text: redactText(e.text) })),
              http_errors: monitors.httpErrors,
              request_failures: (monitors.requestFailures || []).slice(0, 20),
            }],
            changes: [],
            skipped: [],
            verification: { status: 'failed' },
          },
        };
      }
      let savedShot = null;
      if (opts.out) {
        const outAbs = path.resolve(targetRoot, opts.out);
        const realParent = fs.realpathSync(path.dirname(outAbs));
        if (realParent !== targetRoot && !realParent.startsWith(`${targetRoot}${path.sep}`)) {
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
      monitors?.detach();
      await page.close().catch(() => {});
      await context.close().catch(() => {});
      await browser.close().catch(() => {});
      browser = null;
      const savedVideo = await saveVideo();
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
      const result = {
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
              api_timings: driver.summarizeApiTimings(monitors.apiTimings),
            },
          ],
          changes: [],
          skipped: [],
          verification: { status: 'verified_probe' },
        },
      };
      return result;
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

    monitors?.detach();
    await page.close().catch(() => {});
    await context.close().catch(() => {});
    context = null;
    await browser.close().catch(() => {});
    browser = null;
    const savedVideo = await saveVideo();
    if (!savedVideo) {
      return {
        code: EXIT.FAIL,
        payload: {
          schema_version: SCHEMA_VERSION,
          status: 'failed',
          error: 'CDP benchmark bắt buộc quay video đối soát (.webm) nhưng không ghi được video hợp lệ.',
          scope: { command: 'cdp-perf', app: opts.app, route: opts.route },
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
            video: savedVideo,
            console_errors: monitors.consoleErrors.length,
            http_errors: monitors.httpErrors.length,
            api_timings: driver.summarizeApiTimings(monitors.apiTimings),
          },
        ],
        changes: [],
        skipped: [],
        verification: { status: 'verified_cdp_perf' },
      },
    };
  } catch (err) {
    let diagnostics = null;
    if (shouldRecordVideo && browser) {
      monitors?.detach();
      await context?.close().catch(() => {});
      context = null;
      await browser.close().catch(() => {});
      browser = null;
      const savedVideo = await saveVideo();
      failureResult = savedVideo;
    }
    if (page) {
      diagnostics = {
        final_url: driver.safeUrl(page.url()),
        console_errors: (monitors?.consoleErrors || []).slice(0, 20).map((entry) => ({
          type: entry.type,
          text: redactText(entry.text).slice(0, 500),
        })),
        http_errors: (monitors?.httpErrors || []).slice(0, 20),
        request_failures: (monitors?.requestFailures || []).slice(0, 20),
      };
    }
    const payload = {
      code: EXIT.FAIL,
      payload: {
        schema_version: SCHEMA_VERSION,
        status: 'failed',
        error: redactText(err.message).slice(0, 1000),
        scope: { command: opts.command, app: opts.app, route: opts.route },
        findings: [{
          ...(diagnostics || {}),
          ...(failureResult ? { video: failureResult } : {}),
        }],
        changes: [],
        skipped: [],
        verification: { status: 'failed' },
      },
    };
    return payload;
  } finally {
    monitors?.detach();
    await browser?.close().catch(() => {});
    if (videoTempDir) fs.rmSync(videoTempDir, { recursive: true, force: true });
    await stopOwnedProcess(ownedServer);
    await stopOwnedBackend(ownedBackend);
  }
  } finally {
    if (videoTempDir) fs.rmSync(videoTempDir, { recursive: true, force: true });
    await stopOwnedProcess(ownedServer);
    await stopOwnedBackend(ownedBackend);
  }
}

function buildDraftPlan(opts, targetRoot) {
  const plan = {
    kind: 'plan',
    version: 2,
    app: opts.app,
    base_url: require(path.join(SKILL_DIR, 'drivers', 'cogain-auth-driver.cjs')).resolveBaseUrl({ app: opts.app }),
    routes: [
      {
        path: opts.route,
        state: 'populated',
        ready_selector: 'main',
        dataset_confirmation: 'table tbody tr >> nth=0',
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
  if (
    process.argv[2] === 'detect-servers' &&
    !process.argv.includes('--all') &&
    !process.argv.includes('--doctor') &&
    process.env.COGAIN_DISABLE_RUST !== '1'
  ) {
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
  if (opts.command === 'detect-servers') {
    const result = await detectServers(opts.all, rootRes.root, opts.doctor);
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: 'ok',
        scope: {
          command: 'detect-servers',
          all: opts.all,
          doctor: opts.doctor,
          ports: Object.values(APP_PORTS),
        },
        findings: Array.isArray(result) ? result : [result],
        changes: [],
        skipped: [],
        verification: { status: 'verified_port_probe' },
      },
      EXIT.OK,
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

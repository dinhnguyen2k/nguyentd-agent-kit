#!/usr/bin/env node
/**
 * Đăng nhập E2E một lần rồi tái dùng storageState. Cache nằm ở /tmp/playwright-cogain-<uid>/ (thư mục 0700, tệp 0600).
 * Đăng nhập thật do lib/auth-driver.cjs thực hiện (gọi, không sao chép); tệp này chỉ quản lý cache, khóa và hạn token.
 *
 * Chạy test: node --test .agent/skills/playwright-skill/lib/session.test.cjs
 * CLI thử nghiệm: node .agent/skills/playwright-skill/lib/session.cjs --app interactive [--route /] [--fresh]
 */
'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

const SKILL_DIR = path.resolve(__dirname, '..');
const DRIVER_PATH = path.join(__dirname, 'auth-driver.cjs');
const DEFAULT_READY_SELECTOR = 'main, [role="main"], table, form, h1';
// Cookie hết hạn sớm hơn ngưỡng này thì không dùng lại. Access token (~280 s) KHÔNG là tiêu chí: FE tự làm mới qua SSO.
const DEFAULT_MIN_COOKIE_S = 60;
// Kiểm sống khi dùng lại phiên đã lưu: vào được trạng thái đăng nhập trong thời gian này, không thì đăng nhập lại đúng một lần.
const LIVENESS_MS = 10000;
const LOCAL_HOSTS = new Set(['localhost', '127.0.0.1']);
// Khóa quyền và refresh token không được lưu vào cache (app nạp lại quyền từ máy chủ; cache không giữ refresh token).
const DROPPED_KEYS = new Set(['auth_permissions', 'auth_resources', 'auth_perm_token_hash', 'auth_permissions_refreshed_at', 'refreshToken']);
const LOCK_WAIT_MS = 150000;
const LOCK_STALE_MS = 240000;

class SessionError extends Error {
  constructor(code, message) {
    super(message);
    this.name = 'SessionError';
    this.code = code;
  }
}

let driverModule = null;
function loadDriver() {
  if (!driverModule) {
    if (!fs.existsSync(DRIVER_PATH)) throw new SessionError('SESSION_NO_DRIVER', `Thiếu auth driver dùng chung: ${DRIVER_PATH}`);
    driverModule = require(DRIVER_PATH);
  }
  return driverModule;
}

/** Số giây còn lại của cookie hết hạn sớm nhất thuộc hostname của origin (cookie phiên không có hạn bị bỏ qua). Không có thì null. */
function cookieTtlS(state, origin, nowS) {
  const host = new URL(origin).hostname;
  const expiries = (state?.cookies ?? [])
    .filter((c) => c.expires > 0 && host === c.domain.replace(/^\./, ''))
    .map((c) => c.expires);
  if (expiries.length === 0) return null;
  return Math.min(...expiries) - nowS;
}

/** Bỏ khóa quyền và refresh token khỏi localStorage; cookie giữ nguyên để phiên không mất. */
function stripState(state) {
  return {
    ...state,
    origins: (state.origins ?? []).map((o) => ({
      ...o,
      localStorage: (o.localStorage ?? []).filter((kv) => !DROPPED_KEYS.has(kv.name)),
    })),
  };
}

function cacheDirPath() {
  return path.join('/tmp', `playwright-cogain-${process.getuid()}`);
}

function cacheFileFor(dir, origin, account) {
  const key = crypto.createHash('sha256').update(`${origin}\n${account}`).digest('hex').slice(0, 16);
  return path.join(dir, `${key}.json`);
}

function prepareCacheDir(dir) {
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const st = fs.lstatSync(dir);
  if (!st.isDirectory() || st.isSymbolicLink() || st.uid !== process.getuid()) {
    throw new SessionError('SESSION_CACHE_DIR', `Thư mục cache không hợp lệ (symlink hoặc khác chủ sở hữu): ${dir}`);
  }
  if ((st.mode & 0o777) !== 0o700) fs.chmodSync(dir, 0o700);
}

/** Đọc cache; tệp không phải file thường, symlink, khác chủ hoặc không phải 0600 thì xóa (không đọc nội dung) và trả null. */
function readCache(file) {
  let st;
  try {
    st = fs.lstatSync(file);
  } catch {
    return null;
  }
  const safe = st.isFile() && st.uid === process.getuid() && (st.mode & 0o777) === 0o600;
  if (!safe) {
    fs.rmSync(file, { force: true });
    return null;
  }
  try {
    return JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch {
    fs.rmSync(file, { force: true });
    return null;
  }
}

function writeCache(file, state) {
  const tmp = `${file}.${process.pid}.tmp`;
  fs.rmSync(tmp, { force: true });
  fs.writeFileSync(tmp, JSON.stringify(stripState(state)), { mode: 0o600, flag: 'wx' });
  fs.chmodSync(tmp, 0o600);
  fs.renameSync(tmp, file);
}

/** Khóa tệp theo cơ chế wx; khóa quá cũ (tiến trình đã chết) được lấy lại. Trả hàm nhả khóa. */
async function acquireLock(lockFile, { waitMs = LOCK_WAIT_MS, staleMs = LOCK_STALE_MS } = {}) {
  const deadline = Date.now() + waitMs;
  for (;;) {
    try {
      const fd = fs.openSync(lockFile, 'wx', 0o600);
      fs.writeSync(fd, String(process.pid));
      fs.closeSync(fd);
      return () => fs.rmSync(lockFile, { force: true });
    } catch (error) {
      if (error.code !== 'EEXIST') throw error;
    }
    const st = fs.statSync(lockFile, { throwIfNoEntry: false });
    if (st && Date.now() - st.mtimeMs > staleMs) {
      fs.rmSync(lockFile, { force: true });
      continue;
    }
    if (Date.now() >= deadline) throw new SessionError('SESSION_LOCK_TIMEOUT', `Hết ${waitMs} ms chờ khóa đăng nhập: ${path.basename(lockFile)}`);
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
}

function accountOf(credentials) {
  if (credentials?.E2E_USERNAME) return credentials.E2E_USERNAME;
  try {
    return loadDriver().readE2eEnv().E2E_USERNAME || 'default';
  } catch {
    return 'default';
  }
}

/**
 * Mở context + page đã đăng nhập vào `baseUrl`/`route`.
 * Thứ tự: cache đủ hạn -> thử một lần (đăng nhập lại đúng một lần nếu cache hỏng); còn lại đăng nhập thật rồi ghi cache.
 * Cache chỉ đọc/ghi khi origin là localhost. `fresh: true` bỏ qua cache (kịch bản đăng nhập/đăng xuất).
 * Trả { context, page, session: { source: 'cache'|'login', loginMs, openMs, ttlS, origin } }; không trả mật khẩu hay token.
 * deps (chỉ để test): { login, now, cacheDir }.
 */
async function openAuthed(browser, opts = {}, deps = {}) {
  const {
    baseUrl,
    route = '/',
    readySelector = DEFAULT_READY_SELECTOR,
    contextOptions = {},
    minCookieS = DEFAULT_MIN_COOKIE_S,
    fresh = false,
    credentials,
    onContext,
    onPage,
    loginOptions = {},
  } = opts;
  if (!baseUrl) throw new SessionError('SESSION_BAD_ARGS', 'openAuthed cần baseUrl');
  const origin = new URL(baseUrl).origin;
  const hostname = new URL(baseUrl).hostname;
  const cacheable = LOCAL_HOSTS.has(hostname);
  const login = deps.login ?? ((...args) => loadDriver().loginCogain(...args));
  const nowS = () => Math.floor((deps.now ?? Date.now)() / 1000);
  const dir = deps.cacheDir ?? cacheDirPath();
  const account = accountOf(credentials);
  const cacheFile = cacheFileFor(dir, origin, account);

  const attemptOnce = async (storageState, extraLoginOptions = {}) => {
    const context = await browser.newContext({ ...contextOptions, ...(storageState ? { storageState } : {}) });
    try {
      await onContext?.(context);
      const page = await context.newPage();
      onPage?.(page);
      const t0 = Date.now();
      const result = await login(page, origin, route, { readySelector, credentials, ...loginOptions, ...extraLoginOptions });
      const ms = Date.now() - t0;
      if (!result?.authenticated) throw new SessionError('SESSION_LOGIN_FAILED', 'Đăng nhập không xác nhận được phiên');
      return { context, page, skipped: result.skippedLogin === true, ms };
    } catch (error) {
      await context.close().catch(() => {});
      throw error;
    }
  };

  if (cacheable) prepareCacheDir(dir);
  const release = await acquireLock(cacheFile.replace(/\.json$/, '.lock'));
  try {
    if (cacheable && !fresh) {
      const state = readCache(cacheFile);
      const cookieS = state ? cookieTtlS(state, origin, nowS()) : null;
      if (state && (cookieS === null || cookieS >= minCookieS)) {
        try {
          const r = await attemptOnce(cacheFile, { readyTimeoutMs: LIVENESS_MS });
          return await finish(r, r.skipped ? 'cache' : 'login', cookieS);
        } catch {
          fs.rmSync(cacheFile, { force: true });
        }
      } else if (state) {
        fs.rmSync(cacheFile, { force: true });
      }
    }
    const r = await attemptOnce(undefined);
    return await finish(r, 'login', null);
  } finally {
    release();
  }

  async function finish(r, source, knownTtlS) {
    let ttlS = knownTtlS;
    if (cacheable && source === 'login') {
      const state = await r.context.storageState();
      writeCache(cacheFile, state);
      ttlS = cookieTtlS(state, origin, nowS());
    }
    return {
      context: r.context,
      page: r.page,
      session: { source, loginMs: source === 'login' ? r.ms : null, openMs: r.ms, ttlS, origin },
    };
  }
}

function parseCli(argv) {
  const out = { app: null, baseUrl: null, route: '/', readySelector: DEFAULT_READY_SELECTOR, minCookieS: DEFAULT_MIN_COOKIE_S, fresh: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = () => {
      const v = argv[i + 1];
      if (v === undefined) throw new SessionError('SESSION_BAD_ARGS', `Thiếu giá trị cho ${arg}`);
      i += 1;
      return v;
    };
    if (arg === '--app') out.app = value();
    else if (arg === '--base-url') out.baseUrl = value();
    else if (arg === '--route') out.route = value();
    else if (arg === '--ready-selector') out.readySelector = value();
    else if (arg === '--min-cookie-s') out.minCookieS = Number(value());
    else if (arg === '--fresh') out.fresh = true;
    else throw new SessionError('SESSION_BAD_ARGS', `Tham số không hợp lệ: ${arg}`);
  }
  if (!out.app && !out.baseUrl) throw new SessionError('SESSION_BAD_ARGS', 'Cần --app <tên> hoặc --base-url <url>');
  return out;
}

async function cli(argv) {
  let opts;
  try {
    opts = parseCli(argv);
  } catch (error) {
    process.stderr.write(`✖ session: ${error.message}\n`);
    return 2;
  }
  const { chromium } = require(require.resolve('playwright', { paths: [SKILL_DIR] }));
  const baseUrl = opts.baseUrl ?? loadDriver().resolveBaseUrl({ app: opts.app });
  const browser = await chromium.launch({ headless: true });
  try {
    const { context, session } = await openAuthed(browser, { ...opts, baseUrl });
    await context.close();
    process.stdout.write(`${JSON.stringify({ ...session, route: opts.route })}\n`);
    return 0;
  } catch (error) {
    process.stderr.write(`✖ session: ${loadDriver().redactSensitiveText(error.message)}\n`);
    return 4;
  } finally {
    await browser.close().catch(() => {});
  }
}

if (require.main === module) {
  cli(process.argv.slice(2)).then((code) => {
    process.exitCode = code;
  });
}

module.exports = {
  openAuthed,
  SessionError,
  stripState,
  cookieTtlS,
  cacheFileFor,
  cacheDirPath,
  readCache,
  DEFAULT_MIN_COOKIE_S,
  LIVENESS_MS,
  DEFAULT_READY_SELECTOR,
  DROPPED_KEYS,
  resolveBaseUrl: (opts) => loadDriver().resolveBaseUrl(opts),
  redactSensitiveText: (text) => loadDriver().redactSensitiveText(text),
};

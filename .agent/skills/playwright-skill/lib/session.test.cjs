/**
 * Test session.cjs: không đăng nhập thật, không cần stack. Trình duyệt và login được giả lập theo đúng hợp đồng loginCogain
 * (skippedLogin = true khi phiên còn hiệu lực). Chạy: node --test .agent/skills/playwright-skill/lib/session.test.cjs
 */
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { openAuthed, cacheFileFor, stripState, cookieTtlS, DROPPED_KEYS } = require('./session.cjs');

const BASE = 'http://localhost:3001';
const CREDS = { E2E_USERNAME: 'tester-a' };

function b64(obj) {
  return Buffer.from(JSON.stringify(obj)).toString('base64url');
}

function jwt(exp) {
  return `${b64({ alg: 'none' })}.${b64({ sub: 'u', exp })}.sig`;
}

/** Context giả: nhận storageState (đường dẫn tệp) như Playwright; `state` là trạng thái ghi ra khi đăng nhập. */
class FakeContext {
  constructor(opts) {
    this.loaded = opts.storageState ? JSON.parse(fs.readFileSync(opts.storageState, 'utf8')) : null;
    this.state = null;
  }
  async newPage() {
    return { context: this };
  }
  async storageState() {
    return this.state;
  }
  async close() {}
}

function fakeBrowser() {
  const contexts = [];
  return {
    contexts,
    async newContext(opts) {
      const ctx = new FakeContext(opts);
      contexts.push(ctx);
      return ctx;
    },
  };
}

/** Login giả: đếm lần đăng nhập thật; phiên có sẵn (đã nạp cache) thì trả skippedLogin, trừ khi breakCache làm cache hỏng. */
function fakeLogin(clock, { expiresIn = 3600 } = {}) {
  const calls = { login: 0, breakCache: false };
  const login = async (page, origin) => {
    const ctx = page.context;
    if (ctx.loaded) {
      if (calls.breakCache) throw new Error('Trang chưa sẵn sàng; không thấy --ready-selector');
      return { authenticated: true, skippedLogin: true };
    }
    calls.login += 1;
    ctx.state = {
      cookies: [
        { name: 'cogain_browser_alive', value: '1', domain: 'localhost', path: '/', expires: -1, httpOnly: false, secure: false, sameSite: 'Lax' },
        { name: 'authentik_session', value: 's', domain: 'localhost', path: '/', expires: Math.floor(clock.ms / 1000) + expiresIn, httpOnly: true, secure: false, sameSite: 'Lax' },
      ],
      origins: [
        {
          origin,
          localStorage: [
            { name: 'accessToken', value: jwt(Math.floor(clock.ms / 1000) + expiresIn) },
            { name: 'refreshToken', value: 'rt-secret' },
            { name: 'auth_permissions', value: '["x"]' },
            { name: 'auth_resources', value: '[]' },
            { name: 'auth_perm_token_hash', value: 'h' },
            { name: 'auth_permissions_refreshed_at', value: '1' },
          ],
        },
      ],
    };
    return { authenticated: true, skippedLogin: false };
  };
  return { login, calls };
}

function setup(t) {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'session-test-'));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const cacheDir = path.join(base, 'cache');
  const clock = { ms: Date.UTC(2026, 0, 1) };
  const deps = (login) => ({ login, cacheDir, now: () => clock.ms });
  return { base, cacheDir, clock, deps };
}

test('session_lan_hai_khong_dang_nhap: lần hai dùng cache, không gọi đăng nhập thật', async (t) => {
  const { clock, deps, cacheDir } = setup(t);
  const { login, calls } = fakeLogin(clock);
  const browser = fakeBrowser();
  const first = await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  const second = await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  assert.equal(calls.login, 1);
  assert.equal(first.session.source, 'login');
  assert.equal(second.session.source, 'cache');
  assert.equal(second.session.loginMs, null);
  assert.deepEqual(fs.readdirSync(cacheDir).filter((f) => f.endsWith('.lock')), [], 'khóa phải được nhả sau khi mở');
});

test('session_sap_het_han_dang_nhap_lai: cookie còn dưới ngưỡng minCookieS thì đăng nhập lại', async (t) => {
  const { clock, deps } = setup(t);
  const { login, calls } = fakeLogin(clock, { expiresIn: 3600 });
  const browser = fakeBrowser();
  await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  clock.ms += (3600 - 30) * 1000;
  const second = await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  assert.equal(calls.login, 2);
  assert.equal(second.session.source, 'login');
});

test('session_khong_luu_khoa_quyen: cache không chứa khóa quyền hay refresh token, vẫn giữ accessToken', async (t) => {
  const { clock, deps, cacheDir } = setup(t);
  const { login } = fakeLogin(clock);
  await openAuthed(fakeBrowser(), { baseUrl: BASE, credentials: CREDS }, deps(login));
  const file = cacheFileFor(cacheDir, new URL(BASE).origin, CREDS.E2E_USERNAME);
  const saved = JSON.parse(fs.readFileSync(file, 'utf8'));
  const names = saved.origins[0].localStorage.map((kv) => kv.name);
  for (const key of DROPPED_KEYS) assert.ok(!names.includes(key), `không được lưu khóa ${key}`);
  assert.ok(names.includes('accessToken'));
  assert.deepEqual(stripState({ origins: [{ origin: 'o', localStorage: [{ name: 'refreshToken', value: 'x' }] }] }).origins[0].localStorage, []);
});

test('session_0600_chi_localhost_bo_symlink: tệp 0600 trong thư mục 0700; origin không localhost không ghi; symlink bị bỏ', async (t) => {
  const { base, clock, deps, cacheDir } = setup(t);
  const { login, calls } = fakeLogin(clock);
  await openAuthed(fakeBrowser(), { baseUrl: BASE, credentials: CREDS }, deps(login));
  const file = cacheFileFor(cacheDir, new URL(BASE).origin, CREDS.E2E_USERNAME);
  assert.equal(fs.statSync(file).mode & 0o777, 0o600);
  assert.equal(fs.statSync(cacheDir).mode & 0o777, 0o700);

  await openAuthed(fakeBrowser(), { baseUrl: 'http://app.example.test:3001', credentials: CREDS }, deps(login));
  assert.equal(fs.readdirSync(cacheDir).filter((f) => f.endsWith('.json') && f !== path.basename(file)).length, 0, 'origin không localhost không được ghi cache');

  const target = path.join(base, 'victim.txt');
  fs.writeFileSync(target, 'KHONG-DOI');
  fs.rmSync(file);
  fs.symlinkSync(target, file);
  const before = calls.login;
  await openAuthed(fakeBrowser(), { baseUrl: BASE, credentials: CREDS }, deps(login));
  assert.equal(calls.login, before + 1, 'symlink không được đọc như cache');
  assert.equal(fs.readFileSync(target, 'utf8'), 'KHONG-DOI');
  assert.ok(fs.lstatSync(file).isFile() && !fs.lstatSync(file).isSymbolicLink());
});

test('session_giu_cookie_phien: cookie phiên có trong cache và được nạp lại ở lần sau', async (t) => {
  const { clock, deps } = setup(t);
  const { login } = fakeLogin(clock);
  const browser = fakeBrowser();
  await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  const reused = browser.contexts[1].loaded;
  assert.ok(reused.cookies.some((c) => c.name === 'cogain_browser_alive' && c.value === '1'));
});

test('session_cache_hong_dang_nhap_lai_dung_mot_lan: cache hỏng thì đăng nhập thật đúng một lần rồi ghi cache mới', async (t) => {
  const { clock, deps, cacheDir } = setup(t);
  const { login, calls } = fakeLogin(clock);
  const browser = fakeBrowser();
  await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  calls.breakCache = true;
  const again = await openAuthed(browser, { baseUrl: BASE, credentials: CREDS }, deps(login));
  assert.equal(calls.login, 2, 'đúng một lần đăng nhập thêm');
  assert.equal(again.session.source, 'login');
  const file = cacheFileFor(cacheDir, new URL(BASE).origin, CREDS.E2E_USERNAME);
  assert.ok(fs.existsSync(file), 'cache mới được ghi lại sau khi đăng nhập');
});

test('cookieTtlS: lấy hạn cookie sớm nhất của đúng hostname; cookie phiên không hạn và domain khác bị bỏ qua', () => {
  const state = {
    cookies: [
      { name: 'a', domain: 'localhost', expires: 1000 },
      { name: 'b', domain: 'localhost', expires: 400 },
      { name: 'c', domain: 'localhost', expires: -1 },
      { name: 'd', domain: 'other.test', expires: 100 },
    ],
  };
  assert.equal(cookieTtlS(state, BASE, 300), 100);
  assert.equal(cookieTtlS({ cookies: [{ name: 'c', domain: 'localhost', expires: -1 }] }, BASE, 0), null);
});

test('sigkill_van_con_luot_da_xong: khóa của tiến trình đã chết (quá cũ) được lấy lại ngay, không chờ hết hạn', async (t) => {
  const { cacheDir, clock, deps } = setup(t);
  const { login, calls } = fakeLogin(clock);
  fs.mkdirSync(cacheDir, { recursive: true, mode: 0o700 });
  const lock = cacheFileFor(cacheDir, new URL(BASE).origin, CREDS.E2E_USERNAME).replace(/\.json$/, '.lock');
  fs.writeFileSync(lock, 'pid-da-chet');
  const old = new Date(Date.now() - 300000);
  fs.utimesSync(lock, old, old);
  const t0 = Date.now();
  const r = await openAuthed(fakeBrowser(), { baseUrl: BASE, credentials: CREDS }, deps(login));
  assert.equal(r.session.source, 'login');
  assert.equal(calls.login, 1);
  assert.ok(Date.now() - t0 < 5000, 'không được chờ khóa cũ');
  assert.equal(fs.existsSync(lock), false, 'khóa phải được nhả');
});

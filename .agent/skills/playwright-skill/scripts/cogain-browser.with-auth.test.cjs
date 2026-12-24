#!/usr/bin/env node
/**
 * Test `with-auth` của cogain-browser.cjs: không đăng nhập thật, không cần stack.
 * Chạy: node --test .agent/skills/playwright-skill/scripts/cogain-browser.with-auth.test.cjs
 */
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { PassThrough } = require('node:stream');
const { spawnSync } = require('node:child_process');
const path = require('node:path');
const { parseWithAuthArgs, captureMeasureHeaders, runWithAuth, WITH_AUTH_TIMEOUT_MS } = require('./cogain-browser.cjs');

const TOKEN = 'secretTOKENvalue123';
const HEADERS = { Authorization: `Bearer ${TOKEN}`, 'X-Employee-Id': 'emp-0001' };

/** Trình duyệt giả: `emit` đẩy một request API vào listener `request` đã đăng ký. */
function fakeBrowser() {
  const listeners = [];
  const page = {
    on(event, cb) {
      if (event === 'request') listeners.push(cb);
    },
    emit(url, headers) {
      for (const cb of listeners) cb({ url: () => url, headers: () => headers });
    },
  };
  const browser = {
    closed: false,
    async newPage() {
      return page;
    },
    async close() {
      this.closed = true;
    },
  };
  return { page, browser, launch: async () => browser };
}

function collector() {
  const chunks = [];
  return { chunks, write: (text) => chunks.push(String(text)), text: () => chunks.join('') };
}

/** Spawn giả: ghi lại tham số gọi và phát đầu ra theo từng chunk đã cho. */
function fakeSpawn(calls, { code = 0, stdout = [], stderr = [] } = {}) {
  return (command, args, options) => {
    calls.push({ command, args, options });
    const child = new EventEmitter();
    child.stdout = new PassThrough();
    child.stderr = new PassThrough();
    setImmediate(() => {
      for (const chunk of stdout) child.stdout.write(chunk);
      for (const chunk of stderr) child.stderr.write(chunk);
      child.stdout.end();
      child.stderr.end();
      child.emit('close', code, null);
    });
    return child;
  };
}

test('lệnh con nhận COGAIN_MEASURE_HEADERS đúng header đã bắt, không lọt vào process cha', async () => {
  const { page, launch } = fakeBrowser();
  const open = async (_browser, _url, onPage) => {
    onPage(page);
    page.emit('https://api.example.test/api/v1/payroll/x', {
      authorization: `Bearer ${TOKEN}`,
      'x-employee-id': 'emp-0001',
      'user-agent': 'not-measured',
    });
    return { authenticated: true };
  };
  const calls = [];
  const code = await runWithAuth(
    { baseUrl: 'http://localhost:3003', timeoutMs: 1000, child: ['cogain-fast', 'run', 'measure'] },
    {
      acquire: (opts) => captureMeasureHeaders({ ...opts, launch, open }),
      spawnChild: fakeSpawn(calls),
      stdout: collector(),
      stderr: collector(),
    },
  );
  assert.equal(code, 0);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].command, 'cogain-fast');
  assert.deepEqual(calls[0].args, ['run', 'measure']);
  assert.deepEqual(JSON.parse(calls[0].options.env.COGAIN_MEASURE_HEADERS), HEADERS);
  assert.equal(process.env.COGAIN_MEASURE_HEADERS, undefined);
});

test('exit code của lệnh con được trả nguyên, kể cả khác 0', async () => {
  const script = 'process.exit(7)';
  const deps = {
    acquire: async () => HEADERS,
    stdout: collector(),
    stderr: collector(),
  };
  const code = await runWithAuth({ baseUrl: 'x', timeoutMs: 1000, child: [process.execPath, '-e', script] }, deps);
  assert.equal(code, 7);
  const ok = await runWithAuth(
    { baseUrl: 'x', timeoutMs: 1000, child: [process.execPath, '-e', '0'] },
    deps,
  );
  assert.equal(ok, 0);
});

test('token không xuất hiện trong stdout/stderr của lệnh ngoài, kể cả khi lệnh con in ra và chunk bị cắt', async () => {
  const script = `
    const v = JSON.parse(process.env.COGAIN_MEASURE_HEADERS).Authorization;
    process.stdout.write(v.slice(0, 9));
    setTimeout(() => {
      process.stdout.write(v.slice(9) + '\\n');
      process.stderr.write('lỗi ' + v + '\\n');
      process.exit(3);
    }, 30);
  `;
  const stdout = collector();
  const stderr = collector();
  const code = await runWithAuth(
    { baseUrl: 'x', timeoutMs: 1000, child: [process.execPath, '-e', script] },
    { acquire: async () => HEADERS, stdout, stderr },
  );
  assert.equal(code, 3);
  const all = stdout.text() + stderr.text();
  assert.ok(!all.includes(TOKEN), 'token lọt ra đầu ra');
  assert.ok(!all.includes(TOKEN.slice(0, 9)), 'nửa đầu token lọt ra đầu ra');
  assert.match(stdout.text(), /\*\*\*/);
  assert.match(stderr.text(), /\*\*\*/);
});

test('lỗi đăng nhập sau khi đã bắt header không làm lộ token', async () => {
  const { page, launch } = fakeBrowser();
  const open = async (_browser, _url, onPage) => {
    onPage(page);
    page.emit('https://api.example.test/v1/x', { authorization: `Bearer ${TOKEN}` });
    throw new Error(`Ứng dụng báo lỗi với Bearer ${TOKEN}`);
  };
  const stderr = collector();
  const spawned = [];
  const code = await runWithAuth(
    { baseUrl: 'x', timeoutMs: 1000, child: ['never-run'] },
    {
      acquire: (opts) => captureMeasureHeaders({ ...opts, launch, open }),
      spawnChild: fakeSpawn(spawned),
      stdout: collector(),
      stderr,
    },
  );
  assert.equal(code, 1);
  assert.equal(spawned.length, 0);
  assert.ok(!stderr.text().includes(TOKEN));
  assert.match(stderr.text(), /\*\*\*/);
});

test('hết thời hạn mà không bắt được header thì lỗi rõ ràng, không treo, không chạy lệnh con', async () => {
  const { browser, launch } = fakeBrowser();
  const open = () => new Promise(() => {});
  const stderr = collector();
  const spawned = [];
  const code = await runWithAuth(
    { baseUrl: 'x', timeoutMs: 50, child: ['never-run'] },
    {
      acquire: (opts) => captureMeasureHeaders({ ...opts, launch, open }),
      spawnChild: fakeSpawn(spawned),
      stdout: collector(),
      stderr,
    },
  );
  assert.equal(code, 1);
  assert.equal(spawned.length, 0);
  assert.match(stderr.text(), /Hết 50 ms/);
  assert.equal(browser.closed, true);
});

test('đăng nhập xong nhưng không có request API có Authorization thì cũng hết thời hạn', async () => {
  const { page, launch } = fakeBrowser();
  const open = async (_browser, _url, onPage) => {
    onPage(page);
    page.emit('https://api.example.test/static/app.js', { authorization: `Bearer ${TOKEN}` });
    return { authenticated: true };
  };
  await assert.rejects(
    captureMeasureHeaders({ baseUrl: 'x', timeoutMs: 50, launch, open }),
    (error) => /Hết 50 ms/.test(error.message) && !error.message.includes(TOKEN),
  );
});

test('mặc định thời hạn đăng nhập là 60 giây, và help hiển thị đúng giá trị đó', () => {
  assert.equal(WITH_AUTH_TIMEOUT_MS, 60000);
  const parsed = parseWithAuthArgs(['--app', 'bizdoc', '--', 'node']);
  assert.equal(parsed.opts.timeoutMs, 60000);
  const help = spawnSync(process.execPath, [path.join(__dirname, 'cogain-browser.cjs'), 'with-auth', '--help'], {
    encoding: 'utf8',
  });
  assert.equal(help.status, 0);
  assert.match(help.stdout, /--auth-timeout <giây>, mặc định 60\)/);
});

test('parse: --app suy ra baseUrl, --auth-timeout đổi sang ms, lệnh con giữ nguyên', () => {
  const parsed = parseWithAuthArgs(['--app', 'bizdoc', '--auth-timeout', '12', '--', 'node', 'x.cjs', '--flag']);
  assert.equal(parsed.opts.baseUrl, 'http://localhost:3003');
  assert.equal(parsed.opts.timeoutMs, 12000);
  assert.deepEqual(parsed.opts.child, ['node', 'x.cjs', '--flag']);
});

test('parse: thiếu --, thiếu lệnh con, cờ lạ hoặc thiếu nguồn URL đều là lỗi', () => {
  assert.ok(parseWithAuthArgs(['--app', 'bizdoc', 'node', 'x']).error);
  assert.ok(parseWithAuthArgs(['--app', 'bizdoc', '--']).error);
  assert.ok(parseWithAuthArgs(['--app', 'bizdoc', '--bogus', 'v', '--', 'node']).error);
  assert.ok(parseWithAuthArgs(['--', 'node']).error);
  assert.ok(parseWithAuthArgs(['--app', 'bizdoc', '--auth-timeout', '0', '--', 'node']).error);
});

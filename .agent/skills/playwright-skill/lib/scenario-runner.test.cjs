'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { chromium } = require('playwright');
const { runScenario, runScenarioCli, parseRunArgs, noiseLabel, MAX_BUDGET_S } = require('./scenario-runner.cjs');

const PAGE = `<!doctype html><html><body><main><h1>Trang</h1><button id="go">Go</button></main></body></html>`;
const OTHER = `<!doctype html><html><body><main><h1>Khác</h1></main></body></html>`;

function startFixture() {
  const server = http.createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end(req.url === '/other' ? OTHER : PAGE);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)));
}

/** Mở phiên giả: trình duyệt thật, không đăng nhập. Đếm số lần được gọi để kiểm tra ràng buộc. */
function fakeSession(counter = { calls: 0 }) {
  const openSession = async (browser, opts) => {
    counter.calls += 1;
    const context = await browser.newContext(opts.contextOptions);
    const page = await context.newPage();
    return { context, page, session: { source: 'test', loginMs: 0, openMs: 0, ttlS: null, origin: opts.baseUrl } };
  };
  return { openSession, counter };
}

function tmpOut(label) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `scn-${label}-`));
}

function argsFor(extra, out) {
  return parseRunArgs(['--scenario', 'fixture.cjs', '--out', out, ...extra]);
}

test('only_sai_ten_thoat_2_va_liet_ke', async () => {
  const scenario = { baseUrl: 'http://127.0.0.1:1', route: '/', steps: { mo: { desc: 'a' }, dong: { desc: 'b' } } };
  const counter = { calls: 0 };
  const result = await runScenario(argsFor(['--only', 'mo,sai'], tmpOut('sai')), { scenario, ...fakeSession(counter) });
  assert.equal(result.exitCode, 2);
  assert.match(result.message, /sai/);
  assert.match(result.message, /mo, dong/);
  assert.equal(counter.calls, 0, 'không được mở trình duyệt khi tham số sai');
});

test('khong_only_khong_all_thoat_2', async () => {
  const scenario = { baseUrl: 'http://127.0.0.1:1', route: '/', steps: { mo: {} } };
  const result = await runScenario(argsFor([], tmpOut('thieu')), { scenario });
  assert.equal(result.exitCode, 2);
  assert.match(result.message, /--only|--all/);
});

test('budget_qua_270_bi_tu_choi', async () => {
  const scenario = { baseUrl: 'http://127.0.0.1:1', route: '/', steps: { mo: {} } };
  const result = await runScenario(argsFor(['--only', 'mo', '--budget-s', String(MAX_BUDGET_S + 30)], tmpOut('budget')), { scenario });
  assert.equal(result.exitCode, 2);
  assert.match(result.message, /270/);
});

test('until_qua_han_la_invalid_khong_vao_cases', async () => {
  const server = await startFixture();
  const scenario = {
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    route: '/',
    steps: { cham: { timeoutMs: 20000, until: () => true } },
  };
  const counter = { calls: 0 };
  try {
    const result = await runScenario(argsFor(['--only', 'cham'], tmpOut('until')), { scenario, ...fakeSession(counter) });
    assert.equal(result.exitCode, 2);
    assert.equal(counter.calls, 0, 'không mở phiên khi kịch bản invalid');
  } finally {
    server.close();
  }
});

test('goto_trong_buoc_bi_chan_tru_khi_navigates', async () => {
  const server = await startFixture();
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  const out = tmpOut('goto');
  try {
    const blocked = {
      baseUrl,
      route: '/',
      steps: { di: { act: (page, ctx) => page.goto(`${ctx.baseUrl}/other`), check: () => {} } },
    };
    const r1 = await runScenario(argsFor(['--only', 'di'], out), { scenario: blocked, ...fakeSession() });
    assert.equal(r1.exitCode, 1);
    const rec1 = JSON.parse(fs.readFileSync(path.join(out, 'results.jsonl'), 'utf8').split('\n').find((l) => l.includes('"sample"')));
    assert.match(rec1.error, /navigation_blocked/);

    const allowed = { ...blocked, steps: { di: { ...blocked.steps.di, navigates: true } } };
    const out2 = tmpOut('goto2');
    const r2 = await runScenario(argsFor(['--only', 'di'], out2), { scenario: allowed, ...fakeSession() });
    assert.equal(r2.exitCode, 0, JSON.stringify(r2));
  } finally {
    server.close();
  }
});

test('het_ngan_sach_giu_luot_da_xong_va_pending', async () => {
  const server = await startFixture();
  const out = tmpOut('het');
  const slow = {
    act: (page) => page.evaluate(() => setTimeout(() => {
      const d = document.createElement('div');
      d.id = 'xong';
      document.body.appendChild(d);
    }, 2000)),
    until: () => document.getElementById('xong') !== null,
  };
  const scenario = { baseUrl: `http://127.0.0.1:${server.address().port}`, route: '/', steps: { a: slow, b: slow, c: slow, d: slow } };
  try {
    const result = await runScenario(argsFor(['--all', '--budget-s', '5'], out), { scenario, ...fakeSession() });
    assert.equal(result.exitCode, 3, result.message);
    assert.equal(result.summary.truncated, true);
    assert.ok(result.summary.pending.length >= 1);
    const done = result.summary.counts.ok;
    assert.ok(done >= 1, 'phải giữ ít nhất một mẫu đã xong');
    const summary = JSON.parse(fs.readFileSync(path.join(out, 'summary.json'), 'utf8'));
    assert.equal(summary.truncated, true);
  } finally {
    server.close();
  }
});

test('ready_ms_khong_gom_thoi_gian_do_phan_tu', async () => {
  const server = await startFixture();
  const out = tmpOut('ready');
  const scenario = {
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    route: '/',
    snapshot: () => new Promise((resolve) => setTimeout(() => resolve({}), 800)),
    steps: { kiem: { check: () => {} } },
  };
  try {
    const result = await runScenario(argsFor(['--only', 'kiem'], out), { scenario, ...fakeSession() });
    assert.equal(result.exitCode, 0, result.message);
    const rec = JSON.parse(fs.readFileSync(path.join(out, 'results.jsonl'), 'utf8').split('\n').find((l) => l.includes('"sample"')));
    assert.ok(rec.readyMs < 800, `readyMs=${rec.readyMs} không được gồm snapshot 800 ms`);
  } finally {
    server.close();
  }
});

test('noisy_van_vao_cases_co_co_noisy', async () => {
  const server = await startFixture();
  const out = tmpOut('noisy');
  const scenario = {
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    route: '/',
    steps: { bam: { act: (page) => page.click('#go'), until: () => true } },
  };
  try {
    const noise = noiseLabel(50, 4);
    assert.equal(noise.noisy, true);
    const result = await runScenario(argsFor(['--only', 'bam', '--perf', '--n', '2', '--label', 'bam'], out), {
      scenario,
      ...fakeSession(),
      acquireLease: async () => ({ release() {} }),
      load1: () => 50,
    });
    assert.equal(result.exitCode, 0, result.message);
    const lines = fs.readFileSync(path.join(out, 'results.jsonl'), 'utf8').split('\n').filter((l) => l.includes('"sample"')).map((l) => JSON.parse(l));
    assert.equal(lines.length, 2);
    assert.ok(lines.every((s) => s.noisy === true));
    const measure = JSON.parse(fs.readFileSync(path.join(out, 'bam.measure.json'), 'utf8'));
    assert.equal(measure.cases.bam.length, 2, 'mẫu noisy vẫn nằm trong cases');
    assert.ok(measure.cases.bam.every((e) => e.noisy === true));
    assert.equal(measure.noisy, 2);
    assert.equal(measure.excluded.error, 0);
  } finally {
    server.close();
  }
});

test('measure_json_doc_duoc_boi_compare', async () => {
  const server = await startFixture();
  const out = tmpOut('measure');
  const scenario = {
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    route: '/',
    steps: { bam: { act: (page) => page.click('#go'), until: () => true } },
  };
  try {
    const result = await runScenario(argsFor(['--only', 'bam', '--perf', '--n', '2', '--label', 'nhan'], out), {
      scenario,
      ...fakeSession(),
      acquireLease: async () => ({ release() {} }),
      load1: () => 0,
    });
    assert.equal(result.exitCode, 0, result.message);
    const measure = JSON.parse(fs.readFileSync(path.join(out, 'nhan.measure.json'), 'utf8'));
    assert.equal(measure.cases.bam.length, 2);
    for (const entry of measure.cases.bam) assert.equal(typeof entry.elapsedMs, 'number');
  } finally {
    server.close();
  }
});

test('noise_load_cau_hinh_duoc_va_tu_choi_so_khong_duong', async () => {
  assert.equal(noiseLabel(50, 4, 100).noisy, false);
  assert.equal(noiseLabel(50, 4).noisy, true);
  assert.equal(parseRunArgs(['--only', 'a', '--noise-load', '3']).noiseLoad, 3);
  const server = await startFixture();
  const scenario = { baseUrl: `http://127.0.0.1:${server.address().port}`, route: '/', steps: { mo: {} } };
  try {
    const result = await runScenario(argsFor(['--only', 'mo', '--noise-load', '0'], tmpOut('nl')), { scenario });
    assert.equal(result.exitCode, 2);
    assert.match(result.message, /noise-load/);
  } finally {
    server.close();
  }
});

test('budget_bat_dau_sau_phien_san_sang', async () => {
  const server = await startFixture();
  const out = tmpOut('budgetsession');
  const inner = fakeSession();
  // Đăng nhập giả mất 2.5 s, lâu hơn --budget-s 2: nếu ngân sách tính từ đầu thì sẽ hết giờ.
  const openSession = async (browser, opts) => {
    await new Promise((resolve) => setTimeout(resolve, 2500));
    return inner.openSession(browser, opts);
  };
  const scenario = { baseUrl: `http://127.0.0.1:${server.address().port}`, route: '/', steps: { kiem: { check: () => {} } } };
  try {
    const result = await runScenario(argsFor(['--only', 'kiem', '--budget-s', '2'], out), { scenario, openSession });
    assert.equal(result.exitCode, 0, result.message);
    assert.ok(result.summary.sessionMs >= 2400, `sessionMs=${result.summary.sessionMs}`);
  } finally {
    server.close();
  }
});

test('perf_tbt_inp_longtask_do_trong_cua_so_buoc', async () => {
  const BUSY = `<!doctype html><html><body><main><button id="go">Go</button><script>
    document.getElementById('go').addEventListener('click', () => {
      const t = performance.now();
      while (performance.now() - t < 150) {}
      document.body.dataset.done = '1';
    });
  </script></main></body></html>`;
  const server = http.createServer((_req, res) => {
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
    res.end(BUSY);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const out = tmpOut('tbt');
  const scenario = {
    baseUrl: `http://127.0.0.1:${server.address().port}`,
    route: '/',
    steps: { bam: { act: (page) => page.click('#go'), until: () => document.body.dataset.done === '1' } },
  };
  try {
    const result = await runScenario(argsFor(['--only', 'bam', '--perf', '--label', 'tbt'], out), {
      scenario,
      ...fakeSession(),
      acquireLease: async () => ({ release() {} }),
      load1: () => 0,
    });
    assert.equal(result.exitCode, 0, result.message);
    const rec = JSON.parse(fs.readFileSync(path.join(out, 'results.jsonl'), 'utf8').split('\n').find((l) => l.includes('"sample"')));
    assert.ok(rec.tbtMs >= 80, `tbtMs=${rec.tbtMs} phải gần 150-50`);
    assert.ok(rec.longtaskMaxMs >= 130, `longtaskMaxMs=${rec.longtaskMaxMs}`);
    assert.ok(rec.inpMs >= 120, `inpMs=${rec.inpMs}`);
    const measure = JSON.parse(fs.readFileSync(path.join(out, 'tbt.measure.json'), 'utf8'));
    assert.equal(measure.cases.bam[0].tbtMs, rec.tbtMs);
    assert.equal(measure.cases.bam[0].longtaskMs, undefined, 'longtaskMs tổng đã bỏ');
  } finally {
    server.close();
  }
});

test('cli_thieu_only_thoat_2', async () => {
  const io = { stdout: { write() {} }, stderr: { write() {} } };
  const code = await runScenarioCli(['--scenario', path.join(__dirname, 'missing-scenario.cjs')], io);
  assert.equal(code, 2);
});

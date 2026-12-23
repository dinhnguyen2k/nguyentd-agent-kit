#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const dns = require('node:dns');
const net = require('node:net');
const os = require('node:os');

const PLAYWRIGHT_PATH = () => require.resolve('playwright', { paths: [__dirname] });
const RAM_THRESHOLD_BYTES = 32 * 1024 * 1024 * 1024;

function resolveDefaultConcurrency(totalMemBytes = os.totalmem()) {
  return totalMemBytes > RAM_THRESHOLD_BYTES ? 5 : 3;
}

function printHelp() {
  const currentDefault = resolveDefaultConcurrency();
  const totalGib = (os.totalmem() / (1024 * 1024 * 1024)).toFixed(1);
  console.log(`Cogain Read-Only Web Crawl (Public UI Reference Snapshot)

Usage:
  Single URL (flat output):
    node .agent/skills/playwright-skill/web-crawl.cjs --url <http(s)://...> --out <.agent/scratch/...|/tmp/ui-crawl-...> [options]

  Batch mode (2..8 URLs in 1 shared Chromium, default --concurrency: 5 if RAM > 32GB else 3; this host ${totalGib}GB -> ${currentDefault}):
    node .agent/skills/playwright-skill/web-crawl.cjs --url <url1> --url <url2> [...] --out <.agent/scratch/...|/tmp/ui-crawl-...> [options]

Options:
  --url <url>             Public http:// or https:// URL to capture (repeatable, 1..8 URLs, required)
  --out <dir>             Output directory under .agent/scratch/ (not .runtime) or /tmp/ui-crawl-* (required)
  --concurrency <1..8>    Max parallel browser contexts in batch mode (auto: 5 if RAM > 32GB, 3 if <= 32GB; current: ${currentDefault})
  --viewports <csv>       Comma-separated viewports, default: 1440x900
  --full-page             Also save full-page screenshots (*-full.png)
  --wait-ms <0..10000>    Post-load settle delay in ms, default: 1500
  --timeout-ms <ms>       Navigation timeout (5000..45000), default: 30000
  --help, -h              Show this help`);
}

function parseArgs(argv) {
  if (argv.includes('--help') || argv.includes('-h')) return { help: true };
  const opts = {
    urls: [],
    out: null,
    concurrency: resolveDefaultConcurrency(),
    viewports: [{ width: 1440, height: 900 }],
    fullPage: false,
    waitMs: 1500,
    timeoutMs: 30000,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--full-page') opts.fullPage = true;
    else if (a === '--url' && argv[i + 1]) opts.urls.push(argv[++i]);
    else if (a === '--out' && argv[i + 1]) opts.out = argv[++i];
    else if (a === '--concurrency' && argv[i + 1]) opts.concurrency = parseIntRange(argv[++i], 1, 8, '--concurrency');
    else if (a === '--viewports' && argv[i + 1]) opts.viewports = parseViewports(argv[++i]);
    else if (a === '--wait-ms' && argv[i + 1]) opts.waitMs = parseIntRange(argv[++i], 0, 10000, '--wait-ms');
    else if (a === '--timeout-ms' && argv[i + 1]) opts.timeoutMs = parseIntRange(argv[++i], 5000, 45000, '--timeout-ms');
    else throw new Error(`Tham số không hợp lệ: ${a}`);
  }
  if (!opts.urls.length || !opts.out) throw new Error('Thiếu --url hoặc --out');
  if (opts.urls.length > 8) throw new Error(`Tối đa 8 URL mỗi lượt, nhận được: ${opts.urls.length}`);
  return opts;
}

function parseIntRange(raw, min, max, flag) {
  if (!/^\d+$/.test(raw)) throw new Error(`${flag} không hợp lệ: ${raw}`);
  const val = Number(raw);
  if (val < min || val > max) throw new Error(`${flag} phải nằm trong [${min}, ${max}]`);
  return val;
}

function parseViewports(csv) {
  const parts = csv.split(',').map((s) => s.trim()).filter(Boolean);
  if (!parts.length || parts.length > 6) throw new Error(`--viewports không hợp lệ: ${csv}`);
  return parts.map((p) => {
    const m = /^(\d{3,4})x(\d{3,4})$/.exec(p);
    if (!m) throw new Error(`Viewport không hợp lệ: ${p}`);
    const width = Number(m[1]);
    const height = Number(m[2]);
    if (width < 320 || width > 2560 || height < 320 || height > 2560) {
      throw new Error(`Kích thước viewport ngoài phạm vi: ${p}`);
    }
    return { width, height };
  });
}

function findRepoRoot() {
  let cur = __dirname;
  for (let i = 0; i < 6; i++) {
    if (fs.existsSync(path.join(cur, '.git'))) return fs.realpathSync(cur);
    const parent = path.dirname(cur);
    if (parent === cur) break;
    cur = parent;
  }
  return fs.realpathSync(path.resolve(__dirname, '..', '..', '..'));
}

function isPrivateIp(rawIp) {
  const ip = rawIp.toLowerCase();
  if (net.isIPv4(ip)) {
    const [a, b] = ip.split('.').map(Number);
    return (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      (a === 100 && b >= 64 && b <= 127)
    );
  }
  if (!net.isIPv6(ip)) return true;
  if (ip === '::' || ip === '::1') return true;
  const mappedDotted = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/.exec(ip);
  if (mappedDotted) return isPrivateIp(mappedDotted[1]);
  const mappedHex = /^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(ip);
  if (mappedHex) {
    const hi = parseInt(mappedHex[1], 16);
    const lo = parseInt(mappedHex[2], 16);
    return isPrivateIp(`${(hi >> 8) & 255}.${hi & 255}.${(lo >> 8) & 255}.${lo & 255}`);
  }
  const first = ip.split(':')[0] || '0';
  const head = parseInt(first, 16);
  if ((head & 0xfe00) === 0xfc00) return true; // fc00::/7
  if ((head & 0xffc0) === 0xfe80) return true; // fe80::/10
  return false;
}

const dnsCache = new Map();

async function validatePublicHttpUrl(rawUrl) {
  let u;
  try {
    u = new URL(rawUrl);
  } catch {
    throw new Error(`URL không hợp lệ: ${rawUrl}`);
  }
  if (u.protocol !== 'http:' && u.protocol !== 'https:') {
    throw new Error(`Chỉ cho phép http:/https:, từ chối: ${u.protocol}`);
  }
  const host = u.hostname.replace(/^\[|\]$/g, '').toLowerCase();
  if (!host || host === 'localhost' || host.endsWith('.localhost')) {
    throw new Error(`Chặn SSRF tới host nội bộ: ${host}`);
  }
  if (net.isIP(host)) {
    if (isPrivateIp(host)) throw new Error(`Chặn SSRF tới IP nội bộ: ${host}`);
    return u;
  }
  let addrs = dnsCache.get(host);
  if (!addrs) {
    addrs = await dns.promises.lookup(host, { all: true, verbatim: true });
    dnsCache.set(host, addrs);
  }
  if (!addrs.length) throw new Error(`Không phân giải được DNS: ${host}`);
  for (const entry of addrs) {
    if (isPrivateIp(entry.address)) {
      throw new Error(`Chặn SSRF: ${host} phân giải về IP nội bộ ${entry.address}`);
    }
  }
  return u;
}

function resolveWithNearestRealpath(targetPath) {
  const abs = path.resolve(targetPath);
  const missing = [];
  let probe = abs;
  while (!fs.existsSync(probe)) {
    const parent = path.dirname(probe);
    if (parent === probe) break;
    missing.unshift(path.basename(probe));
    probe = parent;
  }
  const realBase = fs.realpathSync(probe);
  return missing.length ? path.join(realBase, ...missing) : realBase;
}

function validateSafeOutDir(outArg, repoRoot) {
  if (outArg.includes('\0') || outArg.split(/[\\/]/).includes('..')) {
    throw new Error(`Từ chối đường dẫn chứa '..': ${outArg}`);
  }
  const resolved = resolveWithNearestRealpath(outArg);
  const scratchRoot = path.join(repoRoot, '.agent', 'scratch');
  const runtimeRoot = path.join(scratchRoot, '.runtime');
  const tmpReal = fs.realpathSync('/tmp');
  const inScratch =
    (resolved === scratchRoot || resolved.startsWith(scratchRoot + path.sep)) &&
    resolved !== runtimeRoot &&
    !resolved.startsWith(runtimeRoot + path.sep);
  const inTmpCrawl = resolved.startsWith(path.join(tmpReal, 'ui-crawl-'));
  if (!inScratch && !inTmpCrawl) {
    throw new Error(`--out ngoài sandbox cho phép (.agent/scratch/ hoặc /tmp/ui-crawl-*): ${outArg}`);
  }
  return resolved;
}

function viewportFileStem(vp) {
  if (vp.width === 1440 && vp.height === 900) return 'desktop-1440';
  if (vp.width === 1280 && vp.height === 720) return 'desktop-1280';
  if (vp.width === 390 && vp.height === 844) return 'mobile-390';
  return `viewport-${vp.width}x${vp.height}`;
}

async function extractDesignSnapshot(page, meta) {
  return page.evaluate((m) => {
    const rectObj = (el) => {
      const r = el.getBoundingClientRect();
      return { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) };
    };
    const stylePick = (el) => {
      const cs = getComputedStyle(el);
      return { fontFamily: cs.fontFamily, fontSize: cs.fontSize, fontWeight: cs.fontWeight, lineHeight: cs.lineHeight, color: cs.color };
    };
    const landmarks = Array.from(document.querySelectorAll('header,nav,main,aside,footer,[role="banner"],[role="navigation"],[role="main"],[role="complementary"],[role="contentinfo"]'))
      .slice(0, 20)
      .map((el) => ({ tag: el.tagName.toLowerCase(), role: el.getAttribute('role') || undefined, box: rectObj(el) }));
    const typography = {};
    for (const sel of ['h1', 'h2', 'h3', 'body']) {
      const el = document.querySelector(sel);
      if (el) typography[sel] = stylePick(el);
    }
    const bgCounts = new Map();
    const fgCounts = new Map();
    const borderCounts = new Map();
    for (const el of Array.from(document.querySelectorAll('*')).slice(0, 400)) {
      const cs = getComputedStyle(el);
      if (cs.backgroundColor && cs.backgroundColor !== 'rgba(0, 0, 0, 0)' && cs.backgroundColor !== 'transparent') {
        bgCounts.set(cs.backgroundColor, (bgCounts.get(cs.backgroundColor) || 0) + 1);
      }
      if (cs.color) fgCounts.set(cs.color, (fgCounts.get(cs.color) || 0) + 1);
      if (cs.borderTopWidth !== '0px' && cs.borderTopColor && cs.borderTopColor !== 'rgba(0, 0, 0, 0)') {
        borderCounts.set(cs.borderTopColor, (borderCounts.get(cs.borderTopColor) || 0) + 1);
      }
    }
    const topColors = (map) => Array.from(map.entries()).sort((a, b) => b[1] - a[1]).slice(0, 8).map(([color, count]) => ({ color, count }));
    const ctas = Array.from(document.querySelectorAll('a,button,[role="button"]'))
      .map((el) => {
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        return {
          tag: el.tagName.toLowerCase(),
          text: (el.innerText || el.getAttribute('aria-label') || '').trim().replace(/\s+/g, ' ').slice(0, 60),
          role: el.getAttribute('role') || el.tagName.toLowerCase(),
          box: { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) },
          bg: cs.backgroundColor,
          fg: cs.color,
        };
      })
      .filter((c) => c.box.w >= 24 && c.box.h >= 20 && c.text)
      .slice(0, 16);
    const allEls = Array.from(document.querySelectorAll('body,body *')).slice(0, 300);
    let gridCount = 0;
    let flexCount = 0;
    let stickyCount = 0;
    for (const el of allEls) {
      const cs = getComputedStyle(el);
      if (cs.display.includes('grid')) gridCount++;
      if (cs.display.includes('flex')) flexCount++;
      if (cs.position === 'sticky' || cs.position === 'fixed') stickyCount++;
    }
    const headings = Array.from(document.querySelectorAll('h1,h2,h3,h4')).slice(0, 24).map((h) => ({
      level: h.tagName.toLowerCase(),
      text: (h.innerText || '').trim().replace(/\s+/g, ' ').slice(0, 80),
    }));
    const labels = Array.from(document.querySelectorAll('label')).slice(0, 20).map((l) => (l.innerText || '').trim().slice(0, 50)).filter(Boolean);
    return {
      url: m.inputUrl,
      finalUrl: location.href,
      title: document.title,
      viewport: m.viewport,
      viewports: m.viewports,
      landmarks,
      typography,
      palette: { backgrounds: topColors(bgCounts), text: topColors(fgCounts), borders: topColors(borderCounts) },
      ctas,
      layout: { gridCount, flexCount, stickyCount, scrollWidth: document.documentElement.scrollWidth, scrollHeight: document.documentElement.scrollHeight },
      a11yOutline: { headings, labels },
      meta: m.stats,
    };
  }, meta);
}

function urlToSlug(rawUrl) {
  try {
    const u = new URL(rawUrl);
    const raw = `${u.hostname}${u.pathname}`.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
    return (raw || 'page').slice(0, 48).replace(/-+$/g, '') || 'page';
  } catch {
    return 'invalid-url';
  }
}

async function captureInContext(browser, startUrl, targetDir, opts) {
  let consoleErrorCount = 0;
  let httpErrorCount = 0;
  let blockedRequestCount = 0;
  let status = null;
  const t0 = Date.now();
  fs.mkdirSync(targetDir, { recursive: true });
  const context = await browser.newContext({
    viewport: opts.viewports[0],
    ignoreHTTPSErrors: false,
  });
  try {
    await context.route('**/*', async (route) => {
      try {
        await validatePublicHttpUrl(route.request().url());
        await route.continue();
      } catch {
        blockedRequestCount++;
        await route.abort('blockedbyclient');
      }
    });
    const page = await context.newPage();
    page.on('console', (msg) => {
      if (msg.type() === 'error') consoleErrorCount++;
    });
    page.on('response', (res) => {
      if (res.status() >= 400) httpErrorCount++;
    });

    const resp = await page.goto(startUrl.href, { waitUntil: 'domcontentloaded', timeout: opts.timeoutMs });
    status = resp ? resp.status() : null;
    if (opts.waitMs > 0) await page.waitForTimeout(opts.waitMs);

    const saved = [];
    for (const vp of opts.viewports) {
      await page.setViewportSize(vp);
      await page.waitForLoadState('networkidle', { timeout: 2500 }).catch(() => {});
      await page.evaluate(() => document.fonts?.ready).catch(() => {});
      if (opts.waitMs > 0) await page.waitForTimeout(Math.min(opts.waitMs, 500));
      const stem = viewportFileStem(vp);
      const pngPath = path.join(targetDir, `${stem}.png`);
      await page.screenshot({ path: pngPath, fullPage: false });
      saved.push(path.basename(pngPath));
      if (opts.fullPage) {
        const fullPath = path.join(targetDir, `${stem}-full.png`);
        await page.screenshot({ path: fullPath, fullPage: true });
        saved.push(path.basename(fullPath));
      }
    }

    await page.setViewportSize(opts.viewports[0]);
    const loadMs = Date.now() - t0;
    const snapshot = await extractDesignSnapshot(page, {
      inputUrl: startUrl.href,
      viewport: opts.viewports[0],
      viewports: opts.viewports,
      stats: { loadMs, status, consoleErrorCount, httpErrorCount, blockedRequestCount, files: saved },
    });
    fs.writeFileSync(path.join(targetDir, 'design-snapshot.json'), JSON.stringify(snapshot, null, 2) + '\n', 'utf8');
    return {
      finalUrl: snapshot.finalUrl,
      status,
      loadMs,
      files: [...saved, 'design-snapshot.json'],
      meta: snapshot.meta,
    };
  } finally {
    await context.close().catch(() => {});
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    return;
  }
  const repoRoot = findRepoRoot();
  const outDir = validateSafeOutDir(opts.out, repoRoot);

  // Single-URL mode: 100% backward compatible flat output; fail fast before launching browser on SSRF.
  if (opts.urls.length === 1) {
    const startUrl = await validatePublicHttpUrl(opts.urls[0]);
    fs.mkdirSync(outDir, { recursive: true });
    const { chromium } = require(PLAYWRIGHT_PATH());
    const browser = await chromium.launch({ headless: true });
    let closing = false;
    const closeBrowser = async () => {
      if (closing) return;
      closing = true;
      await browser.close().catch(() => {});
    };
    const onSignal = (sig) => {
      closeBrowser().finally(() => process.exit(sig === 'SIGINT' ? 130 : 143));
    };
    process.once('SIGINT', onSignal);
    process.once('SIGTERM', onSignal);
    try {
      const res = await captureInContext(browser, startUrl, outDir, opts);
      console.log(JSON.stringify({ ok: true, outDir, files: res.files, finalUrl: res.finalUrl, meta: res.meta }));
    } finally {
      process.off('SIGINT', onSignal);
      process.off('SIGTERM', onSignal);
      await closeBrowser();
    }
    return;
  }

  // Batch mode: 1 shared Chromium, isolated BrowserContext per URL, fault-isolated items.
  fs.mkdirSync(outDir, { recursive: true });
  const batchStart = Date.now();
  const { chromium } = require(PLAYWRIGHT_PATH());
  const browser = await chromium.launch({ headless: true });
  let closing = false;
  const closeBrowser = async () => {
    if (closing) return;
    closing = true;
    await browser.close().catch(() => {});
  };
  const onSignal = (sig) => {
    closeBrowser().finally(() => process.exit(sig === 'SIGINT' ? 130 : 143));
  };
  process.once('SIGINT', onSignal);
  process.once('SIGTERM', onSignal);

  const items = new Array(opts.urls.length);
  try {
    let cursor = 0;
    const workerCount = Math.min(opts.concurrency, opts.urls.length);
    const workers = Array.from({ length: workerCount }, async () => {
      while (cursor < opts.urls.length) {
        const idx = cursor++;
        const rawUrl = opts.urls[idx];
        const index = idx + 1;
        const slug = urlToSlug(rawUrl);
        const relDir = `${String(index).padStart(2, '0')}-${slug}`;
        const targetDir = path.join(outDir, relDir);
        let startUrl;
        try {
          startUrl = await validatePublicHttpUrl(rawUrl);
        } catch (err) {
          items[idx] = {
            index,
            slug,
            url: rawUrl,
            finalUrl: null,
            dir: relDir,
            ok: false,
            status: null,
            loadMs: 0,
            files: [],
            error: err && err.message ? err.message : String(err),
          };
          continue;
        }
        try {
          const res = await captureInContext(browser, startUrl, targetDir, opts);
          items[idx] = {
            index,
            slug,
            url: rawUrl,
            finalUrl: res.finalUrl,
            dir: relDir,
            ok: true,
            status: res.status,
            loadMs: res.loadMs,
            files: res.files,
            error: null,
          };
        } catch (err) {
          items[idx] = {
            index,
            slug,
            url: rawUrl,
            finalUrl: null,
            dir: relDir,
            ok: false,
            status: null,
            loadMs: 0,
            files: [],
            error: err && err.message ? err.message : String(err),
          };
        }
      }
    });
    await Promise.all(workers);
  } finally {
    process.off('SIGINT', onSignal);
    process.off('SIGTERM', onSignal);
    await closeBrowser();
  }

  const succeeded = items.filter((it) => it && it.ok).length;
  const failed = items.length - succeeded;
  const summary = {
    mode: 'batch',
    concurrency: opts.concurrency,
    total: items.length,
    succeeded,
    failed,
    totalMs: Date.now() - batchStart,
    items,
  };
  fs.writeFileSync(path.join(outDir, 'batch-summary.json'), JSON.stringify(summary, null, 2) + '\n', 'utf8');
  console.log(JSON.stringify(summary));
  if (succeeded === 0) process.exit(1);
}

main().catch((err) => {
  console.error(`web-crawl error: ${err && err.message ? err.message : String(err)}`);
  process.exit(1);
});

#!/usr/bin/env node
// Persistent Native TypeScript Session Daemon (Phase 2 — @typescript/native-preview/unstable/async)
// Giữ nóng compiler snapshot trong RAM theo từng repo root (Unix socket) để giảm chi phí
// typecheck lặp từ ~2-25s xuống ~12-50ms mà vẫn giữ đủ 6 nhóm chẩn đoán chuẩn compiler.

import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const ROOT_DIR = path.resolve(process.env.COGAIN_TS_DAEMON_ROOT || process.cwd());
const SOCK_PATH =
  process.env.COGAIN_TS_DAEMON_SOCK ||
  path.join(ROOT_DIR, '.agent', 'scratch', '.runtime', 'ts-native-daemon.sock');
const IDLE_TTL_MS = Number(process.env.COGAIN_TS_DAEMON_IDLE_MS || 15 * 60 * 1000);
const MAX_OPEN_PROJECTS = Number(process.env.COGAIN_TS_DAEMON_MAX_PROJECTS || 6);
const MAX_RSS_MB = Number(process.env.COGAIN_TS_DAEMON_MAX_RSS_MB || 5120);
const EXPECTED_VERSION = process.env.COGAIN_TSGO_VERSION || '';
const STRICT_VERSION = process.env.COGAIN_TSGO_STRICT_VERSION === '1';
const TSGO_BIN = process.env.COGAIN_TSGO_BIN || '';

const WATCHED_EXTS = new Set(['.ts', '.tsx', '.mts', '.cts']);
const IGNORED_DIRS = new Set(['node_modules', 'dist', '.git', 'coverage', '.vite', '.turbo']);

function readPidVmRssKb(pid) {
  try {
    const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
    const m = /^VmRSS:\s+(\d+)\s+kB/m.exec(status);
    return m ? Number(m[1]) : 0;
  } catch {
    return 0;
  }
}

function collectDescendantPids(rootPid) {
  const seen = new Set([rootPid]);
  const stack = [rootPid];
  while (stack.length > 0) {
    const pid = stack.pop();
    const taskDir = `/proc/${pid}/task`;
    let tids = [];
    try {
      tids = fs.readdirSync(taskDir);
    } catch {
      continue;
    }
    for (const tid of tids) {
      try {
        const raw = fs.readFileSync(`${taskDir}/${tid}/children`, 'utf8').trim();
        if (!raw) continue;
        for (const tok of raw.split(/\s+/)) {
          const child = Number(tok);
          if (Number.isInteger(child) && child > 0 && !seen.has(child)) {
            seen.add(child);
            stack.push(child);
          }
        }
      } catch {
        // Tiến trình con đã thoát
      }
    }
  }
  return [...seen];
}

function measureProcessTreeRssMb(rootPid = process.pid) {
  let totalKb = 0;
  const pids = collectDescendantPids(rootPid);
  for (const pid of pids) {
    totalKb += readPidVmRssKb(pid);
  }
  if (totalKb > 0) {
    return Math.round(totalKb / 1024);
  }
  return Math.round(process.memoryUsage().rss / (1024 * 1024));
}

function isTrackableTsFile(name) {
  if (name === 'package.json' || /^tsconfig(\.[^/]+)?\.json$/.test(name)) return true;
  if (name.endsWith('.d.ts')) return true;
  const ext = path.extname(name);
  return WATCHED_EXTS.has(ext);
}

function scanDirForNewFiles(dir, trackedMap, createdOut) {
  let entries;
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const ent of entries) {
    if (IGNORED_DIRS.has(ent.name)) continue;
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      scanDirForNewFiles(full, trackedMap, createdOut);
    } else if (ent.isFile() && isTrackableTsFile(ent.name) && !trackedMap.has(full)) {
      const st = statFile(full);
      if (st) {
        trackedMap.set(full, { ...st, sha1: sha1File(full) });
        createdOut.push(full);
      }
    }
  }
}

function resolveProjectScanDirs(configPath, rootDir) {
  const projDir = path.dirname(configPath);
  const dirs = [];
  const srcDir = path.join(projDir, 'src');
  if (fs.existsSync(srcDir)) {
    dirs.push(srcDir);
  } else {
    dirs.push(projDir);
  }
  const sharedDir = path.join(rootDir, 'frontend', 'shared');
  if (projDir !== sharedDir && fs.existsSync(sharedDir)) {
    dirs.push(sharedDir);
  }
  return dirs;
}

function findNativePreviewEntry(rootDir) {
  const candidates = [
    path.join(rootDir, 'node_modules', '@typescript', 'native-preview'),
    path.join(rootDir, 'frontend', 'node_modules', '@typescript', 'native-preview'),
  ];
  const feDir = path.join(rootDir, 'frontend');
  if (fs.existsSync(feDir)) {
    for (const ent of fs.readdirSync(feDir, { withFileTypes: true })) {
      if (ent.isDirectory()) {
        candidates.push(path.join(feDir, ent.name, 'node_modules', '@typescript', 'native-preview'));
      }
    }
  }
  for (const pkgDir of candidates) {
    const pkgJson = path.join(pkgDir, 'package.json');
    const apiEntry = path.join(pkgDir, 'dist', 'api', 'async', 'api.js');
    if (fs.existsSync(pkgJson) && fs.existsSync(apiEntry)) {
      const meta = JSON.parse(fs.readFileSync(pkgJson, 'utf8'));
      return { apiEntry, version: String(meta.version || '') };
    }
  }
  return null;
}

function sha1File(absPath) {
  try {
    const buf = fs.readFileSync(absPath);
    return crypto.createHash('sha1').update(buf).digest('hex');
  } catch {
    return null;
  }
}

function statFile(absPath) {
  try {
    const st = fs.statSync(absPath);
    return { mtimeMs: st.mtimeMs, size: st.size };
  } catch {
    return null;
  }
}

function formatDiagnostic(d, rootDir) {
  const file = d.file?.fileName ? path.relative(rootDir, d.file.fileName).replace(/\\/g, '/') : '';
  const code = d.code ?? 0;
  const msg = typeof d.message === 'string' ? d.message : d.text || String(d.messageText || '');
  const line = d.start != null && d.file?.text ? countLine(d.file.text, d.start) : null;
  const loc = file ? (line ? `${file}(${line})` : file) : 'tsconfig';
  return {
    file,
    line,
    code,
    category: d.category,
    message: msg,
    formatted: `${loc}: error TS${code}: ${msg}`,
  };
}

function countLine(text, offset) {
  let line = 1;
  const end = Math.min(offset, text.length);
  for (let i = 0; i < end; i++) {
    if (text.charCodeAt(i) === 10) line++;
  }
  return line;
}

async function main() {
  const located = findNativePreviewEntry(ROOT_DIR);
  if (!located) {
    console.error('[ts-native-daemon] Không tìm thấy @typescript/native-preview/dist/api/async/api.js');
    process.exit(2);
  }
  if (EXPECTED_VERSION && located.version !== EXPECTED_VERSION) {
    const msg = `[ts-native-daemon] Cảnh báo lệch phiên bản @typescript/native-preview: có ${located.version}, mặc định ${EXPECTED_VERSION}`;
    if (STRICT_VERSION) {
      console.error(msg);
      process.exit(3);
    }
    console.error(`${msg} (tiếp tục với version thực tế để digest tự phân tách)`);
  }

  const mod = await import(pathToFileURL(located.apiEntry).href);
  const { API, DiagnosticCategory } = mod;
  if (!API || !DiagnosticCategory) {
    console.error('[ts-native-daemon] Module @typescript/native-preview thiếu API hoặc DiagnosticCategory');
    process.exit(4);
  }

  const apiOpts = { cwd: ROOT_DIR };
  if (TSGO_BIN && fs.existsSync(TSGO_BIN)) {
    apiOpts.tsserverPath = TSGO_BIN;
  }

  let api = new API(apiOpts);
  let snapshot = null;
  // configPath -> { lastUsed: number, fileStats: Map<absPath, { mtimeMs, size, sha1 }> }
  const openProjects = new Map();
  let lastActivityAt = Date.now();
  let queue = Promise.resolve();

  function enqueue(fn) {
    const next = queue.then(fn, fn);
    queue = next.catch(() => {});
    return next;
  }

  async function resetApi() {
    if (snapshot) {
      try {
        await snapshot.dispose();
      } catch {
        // Bỏ qua lỗi dispose khi reset
      }
      snapshot = null;
    }
    try {
      await api.close();
    } catch {
      // Bỏ qua lỗi close khi reset
    }
    openProjects.clear();
    api = new API(apiOpts);
  }

  function detectProjectDiskChanges(configPath, trackedMap) {
    const changed = [];
    const created = [];
    const deleted = [];
    let configTouched = false;

    const cfgSt = statFile(configPath);
    const prevCfg = trackedMap.get(configPath);
    if (!cfgSt) {
      configTouched = true;
    } else if (!prevCfg || prevCfg.mtimeMs !== cfgSt.mtimeMs || prevCfg.size !== cfgSt.size) {
      const h = sha1File(configPath);
      if (!prevCfg || prevCfg.sha1 !== h) {
        configTouched = true;
        trackedMap.set(configPath, { ...cfgSt, sha1: h });
      } else {
        trackedMap.set(configPath, { ...cfgSt, sha1: h });
      }
    }

    for (const [absPath, prev] of trackedMap.entries()) {
      if (absPath === configPath) continue;
      const st = statFile(absPath);
      if (!st) {
        deleted.push(absPath);
        trackedMap.delete(absPath);
        continue;
      }
      if (st.mtimeMs !== prev.mtimeMs || st.size !== prev.size) {
        const h = sha1File(absPath);
        if (h !== prev.sha1) {
          changed.push(absPath);
        }
        trackedMap.set(absPath, { ...st, sha1: h });
      }
    }

    // Quét thư mục nguồn của project để phát hiện tệp MỚI tạo trên đĩa (tránh False Green khi tạo file .ts/.tsx/.d.ts mới)
    for (const scanDir of resolveProjectScanDirs(configPath, ROOT_DIR)) {
      scanDirForNewFiles(scanDir, trackedMap, created);
    }
    return { changed, created, deleted, configTouched };
  }

  async function captureProjectFileStats(project, configPath) {
    const map = new Map();
    const cfgSt = statFile(configPath);
    if (cfgSt) map.set(configPath, { ...cfgSt, sha1: sha1File(configPath) });
    const names = await project.program.getSourceFileNames();
    for (const absPath of names) {
      if (absPath.includes('/node_modules/')) continue;
      const st = statFile(absPath);
      if (st) {
        map.set(absPath, { ...st, sha1: sha1File(absPath) });
      }
    }
    return map;
  }

  async function ensureProjectsAndSnapshot(configPaths, explicitChanges, forceInvalidate) {
    const rssMb = measureProcessTreeRssMb(process.pid);
    if (rssMb > MAX_RSS_MB) {
      await resetApi();
    }

    const normalizedConfigs = configPaths.map((p) => path.resolve(ROOT_DIR, p));
    const toOpen = [];
    const toClose = [];
    const changedSet = new Set((explicitChanges?.changed || []).map((p) => path.resolve(ROOT_DIR, p)));
    const createdSet = new Set((explicitChanges?.created || []).map((p) => path.resolve(ROOT_DIR, p)));
    const deletedSet = new Set((explicitChanges?.deleted || []).map((p) => path.resolve(ROOT_DIR, p)));
    let needInvalidateAll = Boolean(forceInvalidate);

    for (const cfg of normalizedConfigs) {
      const entry = openProjects.get(cfg);
      if (!entry) {
        toOpen.push(cfg);
      } else {
        entry.lastUsed = Date.now();
        const diskDiff = detectProjectDiskChanges(cfg, entry.fileStats);
        if (diskDiff.configTouched) needInvalidateAll = true;
        for (const f of diskDiff.changed) changedSet.add(f);
        for (const f of diskDiff.created) createdSet.add(f);
        for (const f of diskDiff.deleted) deletedSet.add(f);
      }
    }

    // Kiểm tra xem có file mới/xóa/config trong explicitChanges buộc invalidate hay không
    for (const f of [...changedSet, ...createdSet, ...deletedSet]) {
      if (
        f.endsWith('tsconfig.json') ||
        f.endsWith('tsconfig.app.json') ||
        f.endsWith('tsconfig.node.json') ||
        f.endsWith('package.json') ||
        f.endsWith('.d.ts') ||
        f.endsWith('routeTree.gen.ts')
      ) {
        needInvalidateAll = true;
      }
    }

    // Giải phóng project idle theo LRU nếu vượt ngưỡng MAX_OPEN_PROJECTS
    const projectedCount = openProjects.size + toOpen.length;
    if (projectedCount > MAX_OPEN_PROJECTS) {
      const protectedSet = new Set(normalizedConfigs);
      const candidates = [...openProjects.entries()]
        .filter(([cfg]) => !protectedSet.has(cfg))
        .sort((a, b) => a[1].lastUsed - b[1].lastUsed);
      let excess = projectedCount - MAX_OPEN_PROJECTS;
      for (const [cfg] of candidates) {
        if (excess <= 0) break;
        toClose.push(cfg);
        openProjects.delete(cfg);
        excess--;
      }
    }

    const hasFileDiff = changedSet.size > 0 || createdSet.size > 0 || deletedSet.size > 0;
    const mustUpdate = !snapshot || toOpen.length > 0 || toClose.length > 0 || needInvalidateAll || hasFileDiff;

    if (mustUpdate) {
      const params = {};
      if (toOpen.length > 0) params.openProjects = toOpen;
      if (toClose.length > 0) params.closeProjects = toClose;
      if (needInvalidateAll) {
        params.fileChanges = { invalidateAll: true };
      } else if (hasFileDiff) {
        params.fileChanges = {
          changed: [...changedSet],
          created: [...createdSet],
          deleted: [...deletedSet],
        };
      }
      const prev = snapshot;
      snapshot = await api.updateSnapshot(params);
      if (prev) {
        try {
          await prev.dispose();
        } catch {
          // Bỏ qua lỗi dispose snapshot cũ
        }
      }

      for (const cfg of normalizedConfigs) {
        const proj = snapshot.getProject(cfg);
        if (!proj) continue;
        if (!openProjects.has(cfg) || needInvalidateAll || createdSet.size > 0 || deletedSet.size > 0) {
          const stats = await captureProjectFileStats(proj, cfg);
          openProjects.set(cfg, { lastUsed: Date.now(), fileStats: stats });
        } else {
          // Cập nhật nhanh stat cho các file vừa đổi
          const entry = openProjects.get(cfg);
          for (const f of changedSet) {
            const st = statFile(f);
            if (st) entry.fileStats.set(f, { ...st, sha1: sha1File(f) });
          }
          entry.lastUsed = Date.now();
        }
      }
    }

    return { normalizedConfigs, reusedSnapshot: !mustUpdate };
  }

  async function collectProjectErrors(project) {
    const [cfgD, synD, bindD, semD, progD, globD] = await Promise.all([
      project.program.getConfigFileParsingDiagnostics(),
      project.program.getSyntacticDiagnostics(),
      project.program.getBindDiagnostics(),
      project.program.getSemanticDiagnostics(),
      project.program.getProgramDiagnostics(),
      project.program.getGlobalDiagnostics(),
    ]);
    const all = [...cfgD, ...synD, ...bindD, ...semD, ...progD, ...globD];
    return all
      .filter((d) => d.category === DiagnosticCategory.Error)
      .map((d) => formatDiagnostic(d, ROOT_DIR));
  }

  async function collectFileErrors(project, absFiles) {
    const errors = [];
    for (const abs of absFiles) {
      const [synD, bindD, semD] = await Promise.all([
        project.program.getSyntacticDiagnostics(abs),
        project.program.getBindDiagnostics(abs),
        project.program.getSemanticDiagnostics(abs),
      ]);
      for (const d of [...synD, ...bindD, ...semD]) {
        if (d.category === DiagnosticCategory.Error) {
          errors.push(formatDiagnostic(d, ROOT_DIR));
        }
      }
    }
    return errors;
  }

  fs.mkdirSync(path.dirname(SOCK_PATH), { recursive: true });
  if (fs.existsSync(SOCK_PATH)) {
    try {
      fs.unlinkSync(SOCK_PATH);
    } catch {
      // Bỏ qua nếu socket cũ đã bị xóa
    }
  }

  const server = http.createServer((req, res) => {
    lastActivityAt = Date.now();
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const bodyStr = Buffer.concat(chunks).toString('utf8');
      let body = {};
      function sendJson(status, obj) {
        const payload = JSON.stringify(obj);
        res.writeHead(status, {
          'Content-Type': 'application/json',
          'Content-Length': Buffer.byteLength(payload),
          Connection: 'close',
        });
        res.end(payload);
      }

      if (bodyStr.trim()) {
        try {
          body = JSON.parse(bodyStr);
        } catch (err) {
          sendJson(400, { ok: false, error: `Invalid JSON: ${err.message}` });
          return;
        }
      }

      if (req.url === '/health') {
        sendJson(200, {
          ok: true,
          pid: process.pid,
          root: ROOT_DIR,
          version: located.version,
          openProjects: [...openProjects.keys()],
          snapshotId: snapshot?.id ?? null,
          wrapperRssMb: Math.round(process.memoryUsage().rss / (1024 * 1024)),
          rssMb: measureProcessTreeRssMb(process.pid),
        });
        return;
      }

      if (req.url === '/shutdown') {
        sendJson(200, { ok: true, stopping: true });
        setImmediate(() => shutdown(0));
        return;
      }

      if (req.url === '/check-project' || req.url === '/check-files') {
        enqueue(async () => {
          const t0 = performance.now();
          try {
            const configPaths = Array.isArray(body.configPaths)
              ? body.configPaths
              : body.configPath
                ? [body.configPath]
                : [];
            if (configPaths.length === 0) {
              sendJson(400, { ok: false, error: 'Thiếu configPaths' });
              return;
            }
            const { normalizedConfigs, reusedSnapshot } = await ensureProjectsAndSnapshot(
              configPaths,
              body.fileChanges || null,
              Boolean(body.cold || body.invalidateAll),
            );

            const results = [];
            let totalErrors = 0;

            if (req.url === '/check-files') {
              const absFiles = (body.files || []).map((f) => path.resolve(ROOT_DIR, f));
              const cfg = normalizedConfigs[0];
              const proj = snapshot?.getProject(cfg);
              if (!proj) {
                throw new Error(`Không mở được project cho ${cfg}`);
              }
              const errs = await collectFileErrors(proj, absFiles);
              totalErrors += errs.length;
              results.push({
                configPath: path.relative(ROOT_DIR, cfg).replace(/\\/g, '/'),
                checkKind: 'FileDiagnostics',
                errorCount: errs.length,
                errors: errs.slice(0, 60),
              });
            } else {
              for (const cfg of normalizedConfigs) {
                const proj = snapshot?.getProject(cfg);
                if (!proj) {
                  throw new Error(`Không mở được project cho ${cfg}`);
                }
                const errs = await collectProjectErrors(proj);
                totalErrors += errs.length;
                results.push({
                  configPath: path.relative(ROOT_DIR, cfg).replace(/\\/g, '/'),
                  checkKind: 'ProjectTypes',
                  errorCount: errs.length,
                  errors: errs.slice(0, 60),
                });
              }
            }

            const elapsedMs = Math.round((performance.now() - t0) * 100) / 100;
            sendJson(200, {
              ok: totalErrors === 0,
              elapsedMs,
              reusedSnapshot,
              snapshotId: snapshot?.id ?? null,
              version: located.version,
              checkKind: req.url === '/check-files' ? 'FileDiagnostics' : 'ProjectTypes',
              projects: results,
            });
          } catch (err) {
            await resetApi();
            sendJson(500, { ok: false, error: String(err?.stack || err) });
          }
        });
        return;
      }

      sendJson(404, { ok: false, error: 'Not found' });
    });
  });

  async function shutdown(code) {
    try {
      server.close();
    } catch {}
    await resetApi();
    try {
      if (fs.existsSync(SOCK_PATH)) fs.unlinkSync(SOCK_PATH);
    } catch {}
    process.exit(code);
  }

  process.on('SIGINT', () => shutdown(0));
  process.on('SIGTERM', () => shutdown(0));

  const idleTimer = setInterval(() => {
    if (Date.now() - lastActivityAt > IDLE_TTL_MS) {
      clearInterval(idleTimer);
      shutdown(0);
    }
  }, 30_000);
  idleTimer.unref();

  server.listen(SOCK_PATH, () => {
    console.log(
      JSON.stringify({
        ready: true,
        pid: process.pid,
        socket: SOCK_PATH,
        version: located.version,
      }),
    );
  });
}

main().catch((err) => {
  console.error('[ts-native-daemon] Fatal:', err);
  process.exit(1);
});

'use strict';

const { execFileSync, spawn } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

function resolveCogainFastBin() {
  const explicit = process.env.COGAIN_FAST_BIN && process.env.COGAIN_FAST_BIN.trim();
  if (explicit) return path.resolve(explicit);
  const installed = path.join(os.homedir(), '.local', 'share', 'cogain-agent', 'bin', 'cogain-fast');
  if (fs.existsSync(installed)) return installed;
  return 'cogain-fast';
}

function leaseRoot() {
  const explicit = process.env.COGAIN_E2E_LEASE_DIR && process.env.COGAIN_E2E_LEASE_DIR.trim();
  if (explicit) return explicit;
  const xdg = process.env.XDG_RUNTIME_DIR && process.env.XDG_RUNTIME_DIR.trim();
  if (xdg && fs.existsSync(xdg)) return path.join(xdg, 'cogain-e2e-leases');
  const uid = typeof process.getuid === 'function' ? process.getuid() : 0;
  return path.join('/tmp', `cogain-e2e-leases-${uid}`);
}

function readProcStatStartTicks(pid = process.pid) {
  if (process.platform !== 'linux') return null;
  try {
    const raw = fs.readFileSync(`/proc/${pid}/stat`, 'utf8');
    const rparen = raw.lastIndexOf(')');
    if (rparen < 0) return null;
    const fields = raw.slice(rparen + 2).trim().split(/\s+/);
    const ticks = Number(fields[19]);
    return Number.isFinite(ticks) && ticks >= 0 ? ticks : null;
  } catch {
    return null;
  }
}

function runLeaseCli(args, options = {}) {
  const bin = resolveCogainFastBin();
  const stdout = execFileSync(bin, ['e2e-lease', ...args], {
    encoding: 'utf8',
    input: options.input,
    timeout: options.timeoutMs || 30000,
    stdio: [options.input !== undefined ? 'pipe' : 'ignore', 'pipe', 'pipe'],
    env: process.env,
  }).trim();
  return stdout;
}

function parseJsonSafe(raw) {
  try {
    return JSON.parse(raw);
  } catch {
    return null;
  }
}

function acquireBootLock(resource, timeoutMs = 150000) {
  return new Promise((resolve, reject) => {
    const bin = resolveCogainFastBin();
    const child = spawn(bin, ['e2e-lease', 'hold-lock', '--resource', resource, '--timeout-ms', String(timeoutMs)], {
      stdio: ['pipe', 'pipe', 'pipe'],
      env: process.env,
    });
    let settled = false;
    let buf = '';
    let errBuf = '';
    const finishErr = (err) => {
      if (settled) return;
      settled = true;
      try { child.stdin.end(); } catch { /* ignore */ }
      try { child.kill('SIGTERM'); } catch { /* ignore */ }
      reject(err);
    };
    const timer = setTimeout(() => finishErr(new Error(`Timeout acquiring boot.lock for '${resource}' after ${timeoutMs}ms`)), timeoutMs + 5000);
    child.stdout.on('data', (chunk) => {
      buf += chunk.toString('utf8');
      if (!settled && buf.includes('LOCKED')) {
        settled = true;
        clearTimeout(timer);
        let released = false;
        resolve({
          release() {
            if (released) return;
            released = true;
            try { child.stdin.end(); } catch { /* ignore */ }
          },
          releaseAndWait() {
            if (released) return Promise.resolve();
            released = true;
            return new Promise((res) => {
              const t = setTimeout(() => {
                try { child.kill('SIGTERM'); } catch { /* ignore */ }
                res();
              }, 2000);
              child.once('exit', () => { clearTimeout(t); res(); });
              try { child.stdin.end(); } catch { clearTimeout(t); res(); }
            });
          },
        });
      }
    });
    child.stderr.on('data', (chunk) => { errBuf = `${errBuf}${chunk}`.slice(-1000); });
    child.once('error', (err) => { clearTimeout(timer); finishErr(err); });
    child.once('exit', (code) => {
      clearTimeout(timer);
      if (!settled) finishErr(new Error(`hold-lock exited (${code}) for '${resource}': ${errBuf.trim()}`));
    });
  });
}

function status(resource) {
  const args = ['status', '--json'];
  if (resource) args.push('--resource', resource);
  return parseJsonSafe(runLeaseCli(args)) || { resource, owner: null, activeLeases: [], activeCount: 0, prunedDeadCount: 0 };
}

function prune(resource) {
  return parseJsonSafe(runLeaseCli(['prune', '--resource', resource, '--json'])) || { resource, prunedDeadCount: 0, activeCount: 0, activeLeases: [] };
}

function writeOwner(resource, ownerObj) {
  return parseJsonSafe(runLeaseCli(['write-owner', '--resource', resource], { input: JSON.stringify(ownerObj) })) || ownerObj;
}

function clearOwner(resource) {
  try {
    runLeaseCli(['clear-owner', '--resource', resource]);
  } catch {
    /* best effort */
  }
}

function writeLease(resource, { mode = 'managed', pid = process.pid, startTicks = readProcStatStartTicks(pid), worktree = '', fingerprint = '', sessionId = process.env.COGAIN_SESSION_ID || '' } = {}) {
  const ticks = startTicks ?? 0;
  const args = [
    'write-lease',
    '--resource', resource,
    '--mode', mode,
    '--pid', String(pid),
    '--start-ticks', String(ticks),
    '--worktree', worktree,
    '--fingerprint', fingerprint,
  ];
  if (sessionId) args.push('--session-id', sessionId);
  return parseJsonSafe(runLeaseCli(args));
}

function releaseSync(resource, leaseId, gracefulMs = 8000, skipLock = false) {
  if (!resource || !leaseId) return null;
  try {
    const args = ['release', '--resource', resource, '--lease', leaseId, '--graceful-ms', String(gracefulMs)];
    if (skipLock) args.push('--skip-lock');
    return parseJsonSafe(runLeaseCli(args, { timeoutMs: gracefulMs + 15000 }));
  } catch {
    return null;
  }
}

function fingerprint(resource, targetRoot) {
  return runLeaseCli(['fingerprint', '--resource', resource, '--root', targetRoot], { timeoutMs: 15000 });
}

function recordAnomaly({ kind, resource = 'be-stack', symptom, recurrenceKey = '', autoHealed = false, targetRoot = '' }) {
  try {
    const args = ['record-anomaly', '--kind', kind, '--resource', resource, '--symptom', String(symptom).slice(0, 240)];
    if (recurrenceKey) args.push('--recurrence-key', recurrenceKey);
    if (autoHealed) args.push('--auto-healed');
    if (targetRoot) args.push('--root', targetRoot);
    runLeaseCli(args, { timeoutMs: 10000 });
  } catch {
    /* non-fatal */
  }
}

function ensureLogsDir(resource) {
  const dir = path.join(leaseRoot(), resource, 'logs');
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}

function readLogTail(logFile, maxBytes = 4000) {
  try {
    if (!logFile || !fs.existsSync(logFile)) return '';
    const stat = fs.statSync(logFile);
    const start = Math.max(0, stat.size - maxBytes);
    const fd = fs.openSync(logFile, 'r');
    try {
      const len = stat.size - start;
      const buf = Buffer.alloc(len);
      fs.readSync(fd, buf, 0, len, start);
      return buf.toString('utf8');
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    return '';
  }
}

module.exports = {
  resolveCogainFastBin,
  leaseRoot,
  readProcStatStartTicks,
  acquireBootLock,
  status,
  prune,
  writeOwner,
  clearOwner,
  writeLease,
  releaseSync,
  fingerprint,
  recordAnomaly,
  ensureLogsDir,
  readLogTail,
};

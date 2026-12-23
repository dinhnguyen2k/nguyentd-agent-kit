'use strict';

const { spawn } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const leaseClient = require('./lease-client.cjs');

const APP_PORTS = Object.freeze({
  interactive: 3001,
  helpdesk: 3002,
  bizdoc: 3003,
  hrm: 3004,
  erp: 3005,
  crm: 3006,
  workflow: 3007,
});

const syncCleanupCallbacks = [];
let signalCleanupInstalled = false;
let handlingSignal = false;

function defaultRedact(text) {
  return String(text ?? '')
    .replace(/(https?:\/\/[^\s"'<>?#]+)\?[^\s"'<>#]*/gi, '$1?[REDACTED]')
    .replace(/([?&](?:code|state|access_token|id_token|refresh_token|token|client_secret)=)[^&#\s"'<>]*/gi, '$1[REDACTED]')
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, 'Bearer [REDACTED]')
    .replace(/(["']?(?:password|secret|token|authorization|access_token|refresh_token|id_token|code)["']?\s*[:=]\s*["']?)[^"'\s,;]+/gi, '$1[REDACTED]');
}

function probePort(port, host = '127.0.0.1', timeoutMs = 350) {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    let settled = false;
    const finish = (open) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(open);
    };
    socket.setTimeout(timeoutMs);
    socket.once('connect', () => finish(true));
    socket.once('timeout', () => finish(false));
    socket.once('error', () => finish(false));
    socket.connect(port, host);
  });
}

async function isFrontendListening(port, timeoutMs = 350) {
  if (await probePort(port, '127.0.0.1', timeoutMs)) return true;
  return probePort(port, '::1', timeoutMs);
}

async function detectFrontendServers() {
  const checks = await Promise.all(
    Object.entries(APP_PORTS).map(async ([app, port]) => {
      const up = await isFrontendListening(port);
      return up
        ? {
            app,
            port,
            url: `http://localhost:${port}`,
            probe_url: `http://127.0.0.1:${port}`,
            status: 'listening',
          }
        : null;
    }),
  );
  return checks.filter(Boolean);
}

function registerSyncCleanup(fn) {
  if (typeof fn !== 'function') return () => {};
  syncCleanupCallbacks.push(fn);
  return () => {
    const idx = syncCleanupCallbacks.indexOf(fn);
    if (idx >= 0) syncCleanupCallbacks.splice(idx, 1);
  };
}

function installSignalCleanup() {
  if (signalCleanupInstalled) return;
  signalCleanupInstalled = true;
  const signals = { SIGINT: 130, SIGTERM: 143, SIGHUP: 129 };
  for (const [sig, code] of Object.entries(signals)) {
    process.on(sig, () => {
      if (handlingSignal) return;
      handlingSignal = true;
      // Release in reverse registration order (DAG: fe -> be)
      for (let i = syncCleanupCallbacks.length - 1; i >= 0; i--) {
        try {
          syncCleanupCallbacks[i]();
        } catch {
          /* ignore cleanup failure on signal */
        }
      }
      process.exit(code);
    });
  }
}

function sameWorktree(a, b) {
  if (!a || !b) return false;
  try {
    return fs.realpathSync(a) === fs.realpathSync(b);
  } catch {
    return path.resolve(a) === path.resolve(b);
  }
}

function isOwnerAlive(owner) {
  if (!owner || !owner.pid || owner.startTicks === null || owner.startTicks === undefined) return false;
  const actual = leaseClient.readProcStatStartTicks(owner.pid);
  return actual !== null && actual === owner.startTicks;
}

async function stopOwnedProcess(owned) {
  if (!owned) return;
  if (typeof owned.unregisterCleanup === 'function') owned.unregisterCleanup();
  if (owned.resource && owned.leaseId) {
    leaseClient.releaseSync(owned.resource, owned.leaseId, 4000);
    return;
  }
  // Legacy ChildProcess fallback (should not happen under lease mode)
  if (owned.pid) {
    try { process.kill(process.platform !== 'win32' ? -owned.pid : owned.pid, 'SIGTERM'); } catch { /* ignore */ }
  }
}

async function ensureFrontend(app, targetRoot, options = {}) {
  if (!targetRoot) throw new Error('ensureFrontend yêu cầu targetRoot tường minh.');
  const redactText = typeof options.redactText === 'function' ? options.redactText : defaultRedact;
  const port = APP_PORTS[app];
  if (!port) throw new Error(`Ứng dụng frontend không hợp lệ: '${app}'.`);
  const resource = `fe-${app}`;
  const waitPeerMs = Number(process.env.COGAIN_E2E_WAIT_PEER_MS) > 0
    ? Number(process.env.COGAIN_E2E_WAIT_PEER_MS)
    : Number(options.waitPeerMs) > 0 ? Number(options.waitPeerMs) : 90000;
  const appDir = path.join(targetRoot, 'frontend', app);
  const startWait = Date.now();
  let lastProgressLog = 0;

  installSignalCleanup();

  while (Date.now() - startWait < waitPeerMs) {
    const lock = await leaseClient.acquireBootLock(resource, 150000);
    try {
      const st = leaseClient.status(resource);
      let owner = st.owner;
      const aliveLeases = st.activeLeases || [];

      if (owner && (!isOwnerAlive(owner) || owner.state === 'booting')) {
        if (owner.pid && isOwnerAlive(owner)) {
          try { process.kill(process.platform !== 'win32' ? -owner.pid : owner.pid, 'SIGTERM'); } catch { /* ignore */ }
        }
        leaseClient.clearOwner(resource);
        leaseClient.recordAnomaly({
          kind: 'aborted_boot_cleaned',
          resource,
          symptom: `Dọn owner FE đang boot/chết trên ${resource}`,
          autoHealed: true,
          targetRoot,
        });
        owner = null;
      }

      const listening = await isFrontendListening(port);

      // Branch 1: Managed & listening
      if (listening && owner && owner.managedBy === 'cogain-e2e' && owner.state === 'ready') {
        if (sameWorktree(owner.worktreeRoot, targetRoot)) {
          const lease = leaseClient.writeLease(resource, {
            mode: 'managed',
            worktree: targetRoot,
            fingerprint: targetRoot,
          });
          const handle = { resource, leaseId: lease.leaseId, mode: 'managed', unregisterCleanup: null };
          handle.unregisterCleanup = registerSyncCleanup(() => leaseClient.releaseSync(resource, lease.leaseId, 2500));
          return { status: 'attached', owned: handle, lease };
        }
        if (aliveLeases.length > 0) {
          // Incompatible worktree & peer alive -> release lock and wait cooperatively
          await lock.releaseAndWait();
          if (Date.now() - lastProgressLog >= 10000) {
            lastProgressLog = Date.now();
            process.stderr.write(`[e2e-lease] Chờ phiên E2E khác trên ${resource} (owner=${owner.worktreeRoot}, peers=${aliveLeases.length})...\n`);
          }
          await new Promise((r) => setTimeout(r, 1500));
          continue;
        }
        // Incompatible & 0 peers -> clean swap
        leaseClient.releaseSync(resource, '__swap__', 4000, true);
      } else if (listening && !owner) {
        // Branch 2: User-owned server -> attach user-reused lease (NEVER kill!)
        const lease = leaseClient.writeLease(resource, {
          mode: 'user-reused',
          worktree: targetRoot,
          fingerprint: 'user-owned',
        });
        const handle = { resource, leaseId: lease.leaseId, mode: 'user-reused', unregisterCleanup: null };
        handle.unregisterCleanup = registerSyncCleanup(() => leaseClient.releaseSync(resource, lease.leaseId, 2500));
        return { status: 'reused_user', owned: handle, lease };
      }

      // Branch 4: Clean boot under boot.lock with detached + logFd + unref
      if (!fs.existsSync(path.join(appDir, 'package.json'))) {
        throw new Error(`Không thể tự khởi chạy '${app}': thiếu frontend/${app}/package.json trong checkout đích.`);
      }
      const logsDir = leaseClient.ensureLogsDir(resource);
      const logFile = path.join(logsDir, `owner-${Date.now()}-${process.pid}.log`);
      const logFd = fs.openSync(logFile, 'a', 0o600);
      let child;
      try {
        child = spawn('pnpm', ['dev', '--host', 'localhost', '--port', String(port), '--strictPort'], {
          cwd: appDir,
          detached: process.platform !== 'win32',
          stdio: ['ignore', logFd, logFd],
          env: process.env,
        });
      } finally {
        try { fs.closeSync(logFd); } catch { /* ignore */ }
      }
      child.unref();

      const startTicks = leaseClient.readProcStatStartTicks(child.pid);
      const ownerObj = {
        schemaVersion: 1,
        resource,
        managedBy: 'cogain-e2e',
        state: 'booting',
        mode: 'vite',
        pid: child.pid,
        pgid: child.pid,
        startTicks,
        worktreeRoot: targetRoot,
        fingerprint: targetRoot,
        ports: [port],
        controlPorts: [],
        logFile,
        startedAt: new Date().toISOString(),
      };
      leaseClient.writeOwner(resource, ownerObj);

      const spawnError = new Promise((resolve) => child.once('error', resolve));
      const bootStarted = Date.now();
      let ready = false;
      try {
        while (Date.now() - bootStarted < 60000) {
          const err = await Promise.race([spawnError, new Promise((r) => setTimeout(() => r(null), 250))]);
          if (err) throw new Error(`Không thể chạy pnpm dev cho '${app}': ${err.message}`);
          if (child.exitCode !== null || child.signalCode !== null) {
            throw new Error(`pnpm dev của '${app}' đã thoát sớm: ${redactText(leaseClient.readLogTail(logFile)) || `exit ${child.exitCode ?? child.signalCode}`}`);
          }
          if (await isFrontendListening(port)) {
            ready = true;
            break;
          }
        }
        if (!ready) {
          throw new Error(`Frontend '${app}' chưa sẵn sàng sau 60 giây: ${redactText(leaseClient.readLogTail(logFile)) || `cổng ${port} chưa mở`}`);
        }
      } catch (err) {
        leaseClient.releaseSync(resource, '__boot_fail__', 4000, true);
        throw err;
      }

      ownerObj.state = 'ready';
      leaseClient.writeOwner(resource, ownerObj);
      const lease = leaseClient.writeLease(resource, {
        mode: 'managed',
        worktree: targetRoot,
        fingerprint: targetRoot,
      });
      const handle = { resource, leaseId: lease.leaseId, mode: 'managed', pid: child.pid, logFile, unregisterCleanup: null };
      handle.unregisterCleanup = registerSyncCleanup(() => leaseClient.releaseSync(resource, lease.leaseId, 2500));
      return { status: 'started', owned: handle, lease };
    } finally {
      await lock.releaseAndWait();
    }
  }

  leaseClient.recordAnomaly({
    kind: 'peer_busy_timeout',
    resource,
    symptom: `Hết hạn chờ ${waitPeerMs}ms phiên E2E khác trên ${resource}`,
    autoHealed: false,
    targetRoot,
  });
  throw new Error(`peer_busy_timeout: Hết hạn chờ ${Math.round(waitPeerMs / 1000)}s phiên E2E khác trên '${resource}'.`);
}

async function startFrontend(app, targetRoot, options = {}) {
  const res = await ensureFrontend(app, targetRoot, options);
  return res.owned;
}

module.exports = {
  APP_PORTS,
  probePort,
  isFrontendListening,
  detectFrontendServers,
  ensureFrontend,
  startFrontend,
  stopOwnedProcess,
  installSignalCleanup,
  registerSyncCleanup,
};

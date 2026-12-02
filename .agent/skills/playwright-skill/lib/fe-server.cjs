'use strict';

const { spawn } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');

const APP_PORTS = Object.freeze({
  interactive: 3001,
  helpdesk: 3002,
  bizdoc: 3003,
  hrm: 3004,
  erp: 3005,
  crm: 3006,
  workflow: 3007,
});

const ownedChildren = new Set();
const syncCleanupCallbacks = new Set();
let signalCleanupInstalled = false;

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
  if (typeof fn === 'function') syncCleanupCallbacks.add(fn);
  return () => syncCleanupCallbacks.delete(fn);
}

function forceKillProcessSync(child) {
  if (!child || !child.pid) return;
  try {
    if (process.platform !== 'win32') process.kill(-child.pid, 'SIGTERM');
    else child.kill('SIGTERM');
  } catch {
    return;
  }
  try {
    if (process.platform !== 'win32') process.kill(-child.pid, 'SIGKILL');
    else child.kill('SIGKILL');
  } catch {
    /* process exited */
  }
}

function installSignalCleanup() {
  if (signalCleanupInstalled) return;
  signalCleanupInstalled = true;
  const signals = { SIGINT: 130, SIGTERM: 143, SIGHUP: 129 };
  for (const [sig, code] of Object.entries(signals)) {
    process.on(sig, () => {
      for (const child of [...ownedChildren]) {
        forceKillProcessSync(child);
        ownedChildren.delete(child);
      }
      for (const cb of [...syncCleanupCallbacks]) {
        try {
          cb();
        } catch {
          /* ignore cleanup failure on signal */
        }
      }
      process.exit(code);
    });
  }
}

async function stopOwnedProcess(child) {
  if (!child) return;
  ownedChildren.delete(child);
  if (process.platform === 'win32' && (child.exitCode !== null || child.signalCode !== null)) return;
  try {
    if (process.platform !== 'win32' && child.pid) process.kill(-child.pid, 'SIGTERM');
    else child.kill('SIGTERM');
  } catch {
    return;
  }
  if (child.exitCode === null && child.signalCode === null) {
    await Promise.race([
      new Promise((resolve) => child.once('exit', resolve)),
      new Promise((resolve) => setTimeout(resolve, 3000)),
    ]);
  } else {
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  if (process.platform !== 'win32') {
    try {
      if (child.pid) process.kill(-child.pid, 'SIGKILL');
    } catch {
      /* process exited between check and signal */
    }
    if (child.pid) {
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        try {
          process.kill(-child.pid, 0);
          await new Promise((resolve) => setTimeout(resolve, 100));
        } catch (error) {
          if (error.code === 'ESRCH') return;
          throw error;
        }
      }
      throw new Error('Tiến trình frontend do runner khởi chạy chưa dừng sau khi gửi tín hiệu kết thúc.');
    }
  } else if (child.exitCode === null && child.signalCode === null) {
    try {
      child.kill('SIGKILL');
    } catch {
      /* process exited between check and signal */
    }
  }
}

async function startFrontend(app, targetRoot, options = {}) {
  const redactText = typeof options.redactText === 'function' ? options.redactText : defaultRedact;
  const port = APP_PORTS[app];
  if (!port) {
    throw new Error(`Ứng dụng frontend không hợp lệ: '${app}'.`);
  }
  const appDir = path.join(targetRoot, 'frontend', app);
  if (!fs.existsSync(path.join(appDir, 'package.json'))) {
    throw new Error(`Không thể tự khởi chạy '${app}': thiếu frontend/${app}/package.json trong checkout đích.`);
  }
  installSignalCleanup();
  let child;
  try {
    child = spawn('pnpm', ['dev', '--host', 'localhost', '--port', String(port), '--strictPort'], {
      cwd: appDir,
      detached: process.platform !== 'win32',
      stdio: ['ignore', 'pipe', 'pipe'],
      env: process.env,
    });
  } catch (error) {
    throw new Error(`Không thể chạy pnpm dev cho '${app}': ${error.message}`);
  }
  ownedChildren.add(child);
  child.once('exit', () => ownedChildren.delete(child));

  let output = '';
  const appendOutput = (chunk) => {
    output = `${output}${chunk}`.slice(-4000);
  };
  child.stdout?.on('data', appendOutput);
  child.stderr?.on('data', appendOutput);
  const spawnError = new Promise((resolve) => child.once('error', resolve));
  const startedAt = Date.now();
  try {
    while (Date.now() - startedAt < 60000) {
      const error = await Promise.race([spawnError, new Promise((resolve) => setTimeout(() => resolve(null), 250))]);
      if (error) throw new Error(`Không thể chạy pnpm dev cho '${app}': ${error.message}`);
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new Error(`pnpm dev của '${app}' đã thoát sớm: ${redactText(output) || `exit ${child.exitCode ?? child.signalCode}`}`);
      }
      if (await isFrontendListening(port)) return child;
    }
    throw new Error(`Frontend '${app}' chưa sẵn sàng sau 60 giây: ${redactText(output) || `cổng ${port} chưa mở`}`);
  } catch (error) {
    await stopOwnedProcess(child);
    throw error;
  }
}

module.exports = {
  APP_PORTS,
  probePort,
  isFrontendListening,
  detectFrontendServers,
  startFrontend,
  stopOwnedProcess,
  installSignalCleanup,
  registerSyncCleanup,
};

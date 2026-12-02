'use strict';

const { execFileSync, spawn } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { installSignalCleanup, registerSyncCleanup } = require('./fe-server.cjs');

const BACKEND_HOSTS = Object.freeze([
  {
    name: 'OcelotApiGw',
    assembly: 'OcelotApiGw',
    host: '127.0.0.1',
    port: 5000,
    dllRel: 'backend/src/ApiGateways/OcelotApiGw/bin/Debug/net8.0/OcelotApiGw.dll',
    csprojRel: 'backend/src/ApiGateways/OcelotApiGw/OcelotApiGw.csproj',
    sourceDirRel: 'backend/src/ApiGateways/OcelotApiGw',
  },
  {
    name: 'HR.API',
    assembly: 'HR.API',
    host: '127.0.0.1',
    port: 5001,
    dllRel: 'backend/src/Services/HR/HR.API/bin/Debug/net8.0/HR.API.dll',
    csprojRel: 'backend/src/Services/HR/HR.API/HR.API.csproj',
    sourceDirRel: 'backend/src/Services/HR',
  },
  {
    name: 'WorkFlow.API',
    assembly: 'WorkFlow.API',
    host: '127.0.0.1',
    port: 5002,
    dllRel: 'backend/src/Services/WorkFlow/WorkFlow.API/bin/Debug/net8.0/WorkFlow.API.dll',
    csprojRel: 'backend/src/Services/WorkFlow/WorkFlow.API/WorkFlow.API.csproj',
    sourceDirRel: 'backend/src/Services/WorkFlow',
  },
  {
    name: 'MasterData.API',
    assembly: 'MasterData.API',
    host: '127.0.0.1',
    port: 5003,
    dllRel: 'backend/src/Services/MasterData/MasterData.API/bin/Debug/net8.0/MasterData.API.dll',
    csprojRel: 'backend/src/Services/MasterData/MasterData.API/MasterData.API.csproj',
    sourceDirRel: 'backend/src/Services/MasterData',
  },
  {
    name: 'ServiceDesk.API',
    assembly: 'ServiceDesk.API',
    host: '127.0.0.2',
    port: 5004,
    dllRel: 'backend/src/Services/ServiceDesk/ServiceDesk.API/bin/Debug/net8.0/ServiceDesk.API.dll',
    csprojRel: 'backend/src/Services/ServiceDesk/ServiceDesk.API/ServiceDesk.API.csproj',
    sourceDirRel: 'backend/src/Services/ServiceDesk',
  },
  {
    name: 'ERP.API',
    assembly: 'ERP.API',
    host: '127.0.0.1',
    port: 5006,
    dllRel: 'backend/src/Services/ERP/ERP.API/bin/Debug/net8.0/ERP.API.dll',
    csprojRel: 'backend/src/Services/ERP/ERP.API/ERP.API.csproj',
    sourceDirRel: 'backend/src/Services/ERP',
  },
  {
    name: 'CRM.API',
    assembly: 'CRM.API',
    host: '127.0.0.1',
    port: 5007,
    dllRel: 'backend/src/Services/CRM/CRM.API/bin/Debug/net8.0/CRM.API.dll',
    csprojRel: 'backend/src/Services/CRM/CRM.API/CRM.API.csproj',
    sourceDirRel: 'backend/src/Services/CRM',
  },
]);

const ORCHESTRATOR_DLL_REL = 'backend/.local-aspire/LocalOrchestrator/bin/Debug/net8.0/LocalOrchestrator.dll';
const ORCHESTRATOR_CSPROJ_REL = 'backend/.local-aspire/LocalOrchestrator/LocalOrchestrator.csproj';
const ORCHESTRATOR_DIR_REL = 'backend/.local-aspire/LocalOrchestrator';

let cachedClkTck = null;
function getClkTck() {
  if (cachedClkTck) return cachedClkTck;
  try {
    const raw = execFileSync('getconf', ['CLK_TCK'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }).trim();
    const parsed = Number(raw);
    if (Number.isFinite(parsed) && parsed > 0) {
      cachedClkTck = parsed;
      return cachedClkTck;
    }
  } catch {
    /* fallback to Linux standard USER_HZ */
  }
  cachedClkTck = 100;
  return cachedClkTck;
}

function getBootTimeMs() {
  try {
    const stat = fs.readFileSync('/proc/stat', 'utf8');
    const match = stat.match(/^btime\s+(\d+)/m);
    if (match) return Number(match[1]) * 1000;
  } catch {
    /* non-Linux */
  }
  return null;
}

function readProcStatStartTicks(pid) {
  try {
    const raw = fs.readFileSync(`/proc/${pid}/stat`, 'utf8');
    const rparen = raw.lastIndexOf(')');
    if (rparen < 0) return null;
    const fields = raw.slice(rparen + 2).trim().split(/\s+/);
    // Field 22 in /proc/<pid>/stat is index 19 after "(comm) "
    const ticks = Number(fields[19]);
    return Number.isFinite(ticks) ? ticks : null;
  } catch {
    return null;
  }
}

function findRunningBackendProcesses() {
  const result = new Map();
  if (process.platform !== 'linux' || !fs.existsSync('/proc')) return result;
  const bootMs = getBootTimeMs();
  const clkTck = getClkTck();
  let entries = [];
  try {
    entries = fs.readdirSync('/proc');
  } catch {
    return result;
  }
  for (const entry of entries) {
    if (!/^\d+$/.test(entry)) continue;
    const pid = Number(entry);
    let cmdline = '';
    try {
      cmdline = fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').replace(/\0+/g, ' ').trim();
    } catch {
      continue;
    }
    if (!cmdline) continue;
    for (const host of BACKEND_HOSTS) {
      if (cmdline.includes(`${host.assembly}.dll`)) {
        const startTicks = readProcStatStartTicks(pid);
        const startEpochMs = bootMs !== null && startTicks !== null ? bootMs + (startTicks / clkTck) * 1000 : null;
        const prev = result.get(host.name);
        if (!prev || (startEpochMs !== null && (prev.startEpochMs === null || startEpochMs > prev.startEpochMs))) {
          result.set(host.name, { pid, startTicks, startEpochMs });
        }
      }
    }
  }
  return result;
}

function probeHttpEndpoint(host, port, urlPath, timeoutMs = 1500) {
  return new Promise((resolve) => {
    const req = http.request(
      {
        host,
        port,
        path: urlPath,
        method: 'GET',
        timeout: timeoutMs,
      },
      (res) => {
        const chunks = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('end', () => {
          const body = Buffer.concat(chunks).toString('utf8').slice(0, 1000);
          resolve({
            statusCode: res.statusCode ?? null,
            ok: (res.statusCode ?? 0) >= 200 && (res.statusCode ?? 0) < 300,
            body,
            error: null,
          });
        });
      },
    );
    req.on('timeout', () => {
      req.destroy(new Error(`Timeout ${timeoutMs}ms`));
    });
    req.on('error', (error) => {
      resolve({
        statusCode: null,
        ok: false,
        body: '',
        error: error.code || error.message,
      });
    });
    req.end();
  });
}

async function probeBackendServers({ timeoutMs = 1500 } = {}) {
  const hosts = await Promise.all(
    BACKEND_HOSTS.map(async (item) => {
      const [health, ready] = await Promise.all([
        probeHttpEndpoint(item.host, item.port, '/health', timeoutMs),
        probeHttpEndpoint(item.host, item.port, '/health/ready', timeoutMs),
      ]);
      const listening = health.statusCode !== null || ready.statusCode !== null;
      return {
        name: item.name,
        host: item.host,
        port: item.port,
        url: `http://${item.host}:${item.port}`,
        listening,
        healthy: health.ok,
        ready: ready.ok,
        healthStatus: health.statusCode,
        readyStatus: ready.statusCode,
        error: !listening ? health.error || ready.error : !ready.ok ? ready.body || `HTTP ${ready.statusCode}` : null,
      };
    }),
  );
  const listeningCount = hosts.filter((h) => h.listening).length;
  return {
    allHealthy: hosts.every((h) => h.healthy),
    allReady: hosts.every((h) => h.ready),
    anyListening: listeningCount > 0,
    listeningCount,
    totalCount: hosts.length,
    hosts,
  };
}

function maxSourceMtimeMs(dirAbs, extensions, excludeDirs = new Set(['bin', 'obj', 'node_modules', '.git', 'Logs', 'logs'])) {
  if (!fs.existsSync(dirAbs)) return 0;
  let maxMtime = 0;
  const stack = [dirAbs];
  while (stack.length > 0) {
    const current = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(current, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      if (entry.isSymbolicLink()) continue;
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) {
        if (!excludeDirs.has(entry.name)) stack.push(full);
      } else if (entry.isFile()) {
        const ext = path.extname(entry.name).toLowerCase();
        if (extensions.has(ext)) {
          try {
            const mtime = fs.statSync(full).mtimeMs;
            if (mtime > maxMtime) maxMtime = mtime;
          } catch {
            /* ignore vanished file */
          }
        }
      }
    }
  }
  return maxMtime;
}

function checkBackendFreshness(targetRoot) {
  const codeExts = new Set(['.cs', '.csproj']);
  const hostSourceExts = new Set(['.cs', '.csproj', '.json', '.jsonc', '.proto']);
  const buildingBlocksMtime = maxSourceMtimeMs(path.join(targetRoot, 'backend/src/BuildingBlocks'), codeExts);
  const propsPath = path.join(targetRoot, 'backend/Directory.Build.props');
  const propsMtime = fs.existsSync(propsPath) ? fs.statSync(propsPath).mtimeMs : 0;
  const sharedMtime = Math.max(buildingBlocksMtime, propsMtime);

  const orchDllAbs = path.join(targetRoot, ORCHESTRATOR_DLL_REL);
  const orchSourceMtime = maxSourceMtimeMs(path.join(targetRoot, ORCHESTRATOR_DIR_REL), hostSourceExts);
  const orchestratorNeedsBuild =
    !fs.existsSync(orchDllAbs) || orchSourceMtime > fs.statSync(orchDllAbs).mtimeMs + 500;

  const running = findRunningBackendProcesses();
  const missingDlls = [];
  const staleDlls = [];
  const staleRunningServices = [];

  for (const host of BACKEND_HOSTS) {
    const dllAbs = path.join(targetRoot, host.dllRel);
    const dirMtime = maxSourceMtimeMs(path.join(targetRoot, host.sourceDirRel), hostSourceExts);
    const newestSourceMtimeMs = Math.max(sharedMtime, dirMtime);
    if (!fs.existsSync(dllAbs)) {
      missingDlls.push({ name: host.name, dllRel: host.dllRel, csprojRel: host.csprojRel });
      continue;
    }
    const dllMtimeMs = fs.statSync(dllAbs).mtimeMs;
    if (newestSourceMtimeMs > dllMtimeMs + 500) {
      staleDlls.push({
        name: host.name,
        csprojRel: host.csprojRel,
        dllRel: host.dllRel,
        dllMtimeMs: Math.round(dllMtimeMs),
        newestSourceMtimeMs: Math.round(newestSourceMtimeMs),
      });
    }
    const proc = running.get(host.name);
    if (proc && proc.startEpochMs !== null) {
      const targetFreshMs = Math.max(dllMtimeMs, newestSourceMtimeMs);
      if (proc.startEpochMs + 1500 < targetFreshMs) {
        staleRunningServices.push({
          name: host.name,
          pid: proc.pid,
          processStartMs: Math.round(proc.startEpochMs),
          newestArtifactMs: Math.round(targetFreshMs),
        });
      }
    }
  }

  return {
    missingDlls,
    staleDlls,
    staleRunningServices,
    orchestratorNeedsBuild,
  };
}

function defaultRedact(text) {
  return String(text ?? '')
    .replace(/(https?:\/\/[^\s"'<>?#]+)\?[^\s"'<>#]*/gi, '$1?[REDACTED]')
    .replace(/([?&](?:code|state|access_token|id_token|refresh_token|token|client_secret)=)[^&#\s"'<>]*/gi, '$1[REDACTED]')
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, 'Bearer [REDACTED]')
    .replace(/(["']?(?:password|secret|token|authorization|access_token|refresh_token|id_token|code|pwd|username)["']?\s*[:=]\s*["']?)[^"'\s,;]+/gi, '$1[REDACTED]');
}

function verifyOwnedProcessMatches(owned) {
  if (!owned || !owned.pid) return false;
  if (process.platform === 'linux' && owned.startTicks !== null) {
    const currentTicks = readProcStatStartTicks(owned.pid);
    if (currentTicks === null || currentTicks !== owned.startTicks) return false;
  }
  return true;
}

function removeStateFile(stateFile) {
  if (!stateFile) return;
  try {
    if (fs.existsSync(stateFile)) fs.unlinkSync(stateFile);
  } catch {
    /* ignore */
  }
}

async function stopOwnedBackend(owned) {
  if (!owned || !owned.pid) return;
  if (typeof owned.unregisterCleanup === 'function') owned.unregisterCleanup();
  if (!verifyOwnedProcessMatches(owned)) {
    removeStateFile(owned.stateFile);
    return;
  }
  const pgid = owned.pgid || owned.pid;
  const child = owned.child;
  try {
    if (process.platform !== 'win32') process.kill(-pgid, 'SIGTERM');
    else child?.kill('SIGTERM');
  } catch {
    removeStateFile(owned.stateFile);
    return;
  }
  if (child && child.exitCode === null && child.signalCode === null) {
    await Promise.race([
      new Promise((resolve) => child.once('exit', resolve)),
      new Promise((resolve) => setTimeout(resolve, 5000)),
    ]);
  } else {
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  if (process.platform !== 'win32') {
    if (verifyOwnedProcessMatches(owned)) {
      try {
        process.kill(-pgid, 'SIGKILL');
      } catch {
        /* process exited */
      }
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        try {
          process.kill(-pgid, 0);
          await new Promise((resolve) => setTimeout(resolve, 100));
        } catch (error) {
          if (error.code === 'ESRCH') break;
          throw error;
        }
      }
    }
  } else if (child && child.exitCode === null && child.signalCode === null) {
    try {
      child.kill('SIGKILL');
    } catch {
      /* process exited */
    }
  }
  removeStateFile(owned.stateFile);
}

async function ensureBackend(targetRoot, options = {}) {
  const e2eSafeMode = options.e2eSafeMode !== false;
  const timeoutMs = Number(options.timeoutMs) > 0 ? Number(options.timeoutMs) : 120000;
  const redactText = typeof options.redactText === 'function' ? options.redactText : defaultRedact;

  const initialProbe = await probeBackendServers();
  if (initialProbe.allReady) {
    const freshness = checkBackendFreshness(targetRoot);
    if (freshness.staleRunningServices.length > 0 || freshness.staleDlls.length > 0) {
      return {
        status: 'stale_user_backend',
        owned: null,
        staleServices: freshness.staleRunningServices,
        staleDlls: freshness.staleDlls,
        probe: initialProbe,
      };
    }
    return { status: 'reused', owned: null, probe: initialProbe };
  }

  if (initialProbe.anyListening) {
    if (initialProbe.listeningCount === initialProbe.totalCount) {
      return { status: 'unready_user_backend', owned: null, probe: initialProbe };
    }
    return { status: 'partial_user_backend', owned: null, probe: initialProbe };
  }

  const freshness = checkBackendFreshness(targetRoot);
  if (
    freshness.missingDlls.length > 0 ||
    freshness.staleDlls.length > 0 ||
    freshness.orchestratorNeedsBuild
  ) {
    return {
      status: 'needs_build',
      owned: null,
      missingDlls: freshness.missingDlls,
      staleDlls: freshness.staleDlls,
      orchestratorNeedsBuild: freshness.orchestratorNeedsBuild,
      probe: initialProbe,
    };
  }

  const orchDir = path.join(targetRoot, ORCHESTRATOR_DIR_REL);
  const runId = `${Date.now()}-${crypto.randomBytes(4).toString('hex')}`;
  const stateDir = path.join(targetRoot, '.agent', 'scratch', 'e2e-runtime');
  fs.mkdirSync(stateDir, { recursive: true, mode: 0o700 });
  const stateFile = path.join(stateDir, `${runId}.json`);

  installSignalCleanup();
  const child = spawn('dotnet', ['bin/Debug/net8.0/LocalOrchestrator.dll'], {
    cwd: orchDir,
    detached: process.platform !== 'win32',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      ...process.env,
      ASPNETCORE_URLS: 'https://localhost:17091;http://localhost:15236',
      ASPNETCORE_ENVIRONMENT: 'Development',
      DOTNET_ENVIRONMENT: 'Development',
      ASPIRE_DASHBOARD_OTLP_ENDPOINT_URL: 'https://localhost:21080',
      ASPIRE_RESOURCE_SERVICE_ENDPOINT_URL: 'https://localhost:22194',
      DOTNET_DASHBOARD_UNSECURED_ALLOW_ANONYMOUS: 'true',
      DOTNET_SYSTEM_NET_HTTP_SOCKETSHTTPHANDLER_HTTP2UNENCRYPTEDSUPPORT: 'true',
      DOTNET_WATCH_SUPPRESS_LAUNCH_BROWSER: '1',
      COGAIN_E2E_SAFE_MODE: e2eSafeMode ? '1' : '0',
    },
  });

  const startTicks = process.platform === 'linux' && child.pid ? readProcStatStartTicks(child.pid) : null;
  const owned = {
    runId,
    pid: child.pid,
    pgid: child.pid,
    startTicks,
    startedAt: new Date().toISOString(),
    stateFile,
    child,
    unregisterCleanup: null,
  };
  fs.writeFileSync(
    stateFile,
    `${JSON.stringify({ runId, pid: owned.pid, pgid: owned.pgid, startTicks: owned.startTicks, startedAt: owned.startedAt }, null, 2)}\n`,
    { encoding: 'utf8', mode: 0o600 },
  );
  owned.unregisterCleanup = registerSyncCleanup(() => {
    if (!verifyOwnedProcessMatches(owned)) {
      removeStateFile(owned.stateFile);
      return;
    }
    try {
      if (process.platform !== 'win32') process.kill(-owned.pgid, 'SIGTERM');
      else child.kill('SIGTERM');
    } catch {
      /* ignore */
    }
    try {
      if (process.platform !== 'win32') process.kill(-owned.pgid, 'SIGKILL');
      else child.kill('SIGKILL');
    } catch {
      /* ignore */
    }
    removeStateFile(owned.stateFile);
  });

  let output = '';
  const appendOutput = (chunk) => {
    output = `${output}${chunk}`.slice(-4000);
  };
  child.stdout?.on('data', appendOutput);
  child.stderr?.on('data', appendOutput);

  const spawnError = new Promise((resolve) => child.once('error', resolve));
  const startedAt = Date.now();
  let lastProbe = initialProbe;
  try {
    while (Date.now() - startedAt < timeoutMs) {
      const err = await Promise.race([spawnError, new Promise((resolve) => setTimeout(() => resolve(null), 1000))]);
      if (err) {
        throw new Error(`Không thể khởi chạy LocalOrchestrator: ${redactText(err.message)}`);
      }
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new Error(`LocalOrchestrator thoát sớm (${child.exitCode ?? child.signalCode}): ${redactText(output)}`);
      }
      lastProbe = await probeBackendServers();
      if (lastProbe.allReady) {
        return { status: 'started', owned, probe: lastProbe };
      }
    }
    const unready = lastProbe.hosts
      .filter((h) => !h.ready)
      .map((h) => `${h.name}(${h.host}:${h.port}, health=${h.healthStatus ?? 'down'}, ready=${h.readyStatus ?? 'down'}${h.error ? `, err=${redactText(h.error)}` : ''})`);
    throw new Error(`Backend chưa sẵn sàng sau ${Math.round(timeoutMs / 1000)}s: ${unready.join('; ')}`);
  } catch (error) {
    await stopOwnedBackend(owned);
    return {
      status: 'failed',
      owned: null,
      error: redactText(error.message),
      probe: lastProbe,
    };
  }
}

module.exports = {
  BACKEND_HOSTS,
  ORCHESTRATOR_DLL_REL,
  ORCHESTRATOR_CSPROJ_REL,
  probeBackendServers,
  checkBackendFreshness,
  ensureBackend,
  stopOwnedBackend,
};

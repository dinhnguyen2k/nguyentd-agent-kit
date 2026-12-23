'use strict';

const { execFileSync, spawn } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const path = require('node:path');
const { installSignalCleanup, registerSyncCleanup } = require('./fe-server.cjs');
const leaseClient = require('./lease-client.cjs');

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
const RESOURCE = 'be-stack';

function inferProjectDirFromDll(dllAbs) {
  const marker = `${path.sep}bin${path.sep}`;
  const idx = dllAbs.indexOf(marker);
  return idx > 0 ? dllAbs.slice(0, idx) : path.dirname(dllAbs);
}

function resolveOrchestratorConfig(targetRoot) {
  const rawDll = process.env.COGAIN_ORCHESTRATOR_DLL?.trim() || '';
  const rawDir = process.env.COGAIN_ORCHESTRATOR_DIR?.trim() || '';
  if (!rawDll && !rawDir) return null;

  let dirAbs = rawDir ? (path.isAbsolute(rawDir) ? rawDir : path.resolve(targetRoot, rawDir)) : null;
  let dllAbs = rawDll ? (path.isAbsolute(rawDll) ? rawDll : path.resolve(targetRoot, rawDll)) : null;

  if (dllAbs && !dirAbs) {
    dirAbs = inferProjectDirFromDll(dllAbs);
  } else if (dirAbs && !dllAbs) {
    const projectStem = path.basename(dirAbs);
    dllAbs = path.join(dirAbs, 'bin', 'Debug', 'net8.0', `${projectStem}.dll`);
    if (!fs.existsSync(dllAbs) && fs.existsSync(dirAbs)) {
      const csproj = fs.readdirSync(dirAbs).find((entry) => entry.endsWith('.csproj'));
      if (csproj) {
        dllAbs = path.join(dirAbs, 'bin', 'Debug', 'net8.0', `${path.basename(csproj, '.csproj')}.dll`);
      }
    }
  }
  return { dirAbs, dllAbs };
}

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
    /* fallback */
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
    let rawCmd;
    try {
      rawCmd = fs.readFileSync(`/proc/${pid}/cmdline`);
    } catch {
      continue;
    }
    const argv = rawCmd.toString('utf8').split('\0').filter(Boolean);
    if (argv.length < 2) continue;
    if (path.basename(argv[0]) !== 'dotnet') continue;
    for (const host of BACKEND_HOSTS) {
      const suffix = `/${host.assembly}.dll`;
      const matched = argv.slice(1).some((arg) => arg === `${host.assembly}.dll` || arg.replace(/\\/g, '/').endsWith(suffix));
      if (!matched) continue;
      const startTicks = leaseClient.readProcStatStartTicks(pid);
      const startEpochMs = bootMs !== null && startTicks !== null ? bootMs + (startTicks / clkTck) * 1000 : null;
      const prev = result.get(host.name);
      if (!prev || (startEpochMs !== null && (prev.startEpochMs === null || startEpochMs > prev.startEpochMs))) {
        result.set(host.name, { pid, startTicks, startEpochMs });
      }
    }
  }
  return result;
}

function probeTcpPort(port, host = '127.0.0.1', timeoutMs = 250) {
  return new Promise((resolve) => {
    const socket = new net.Socket();
    let settled = false;
    const finish = (open) => { if (settled) return; settled = true; socket.destroy(); resolve(open); };
    socket.setTimeout(timeoutMs);
    socket.once('connect', () => finish(true));
    socket.once('timeout', () => finish(false));
    socket.once('error', () => finish(false));
    socket.connect(port, host);
  });
}

function probeHttpEndpoint(host, port, urlPath, timeoutMs = 1500) {
  return new Promise((resolve) => {
    const req = http.request({ host, port, path: urlPath, method: 'GET', timeout: timeoutMs }, (res) => {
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
    });
    req.on('timeout', () => req.destroy(new Error(`Timeout ${timeoutMs}ms`)));
    req.on('error', (error) => resolve({ statusCode: null, ok: false, body: '', error: error.code || error.message }));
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
    try { entries = fs.readdirSync(current, { withFileTypes: true }); } catch { continue; }
    for (const entry of entries) {
      if (entry.isSymbolicLink()) continue;
      const full = path.join(current, entry.name);
      if (entry.isDirectory()) {
        if (!excludeDirs.has(entry.name)) stack.push(full);
      } else if (entry.isFile() && extensions.has(path.extname(entry.name).toLowerCase())) {
        try {
          const mtime = fs.statSync(full).mtimeMs;
          if (mtime > maxMtime) maxMtime = mtime;
        } catch { /* vanished */ }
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

  const orchCfg = resolveOrchestratorConfig(targetRoot);
  const orchDllAbs = orchCfg ? orchCfg.dllAbs : path.join(targetRoot, ORCHESTRATOR_DLL_REL);
  const orchDirAbs = orchCfg ? orchCfg.dirAbs : path.join(targetRoot, ORCHESTRATOR_DIR_REL);
  const orchSourceMtime = maxSourceMtimeMs(orchDirAbs, hostSourceExts);
  const orchestratorNeedsBuild = !fs.existsSync(orchDllAbs) || orchSourceMtime > fs.statSync(orchDllAbs).mtimeMs + 500;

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
  return { missingDlls, staleDlls, staleRunningServices, orchestratorNeedsBuild };
}

function defaultRedact(text) {
  return String(text ?? '')
    .replace(/(https?:\/\/[^\s"'<>?#]+)\?[^\s"'<>#]*/gi, '$1?[REDACTED]')
    .replace(/([?&](?:code|state|access_token|id_token|refresh_token|token|client_secret)=)[^&#\s"'<>]*/gi, '$1[REDACTED]')
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, 'Bearer [REDACTED]')
    .replace(/(["']?(?:password|secret|token|authorization|access_token|refresh_token|id_token|code|pwd|username)["']?\s*[:=]\s*["']?)[^"'\s,;]+/gi, '$1[REDACTED]');
}

function isOwnerAlive(owner) {
  if (!owner || !owner.pid || owner.startTicks === null || owner.startTicks === undefined) return false;
  const actual = leaseClient.readProcStatStartTicks(owner.pid);
  return actual !== null && actual === owner.startTicks;
}

async function stopOwnedBackend(owned, gracefulMs = 8000) {
  if (!owned) return;
  if (typeof owned.unregisterCleanup === 'function') owned.unregisterCleanup();
  if (owned.leaseId) {
    leaseClient.releaseSync(RESOURCE, owned.leaseId, gracefulMs);
  }
}

async function ensureBackend(targetRoot, options = {}) {
  if (!targetRoot) throw new Error('ensureBackend yêu cầu targetRoot tường minh.');
  const e2eSafeMode = options.e2eSafeMode !== false;
  const timeoutMs = Number(options.timeoutMs) > 0 ? Number(options.timeoutMs) : 120000;
  const waitPeerMs = Number(process.env.COGAIN_E2E_WAIT_PEER_MS) > 0
    ? Number(process.env.COGAIN_E2E_WAIT_PEER_MS)
    : Number(options.waitPeerMs) > 0 ? Number(options.waitPeerMs) : 90000;
  const redactText = typeof options.redactText === 'function' ? options.redactText : defaultRedact;
  const myFingerprint = leaseClient.fingerprint(RESOURCE, targetRoot);

  installSignalCleanup();
  const waitStart = Date.now();
  let lastProgressLog = 0;

  while (Date.now() - waitStart < waitPeerMs) {
    const lock = await leaseClient.acquireBootLock(RESOURCE, 150000);
    try {
      const st = leaseClient.status(RESOURCE);
      let owner = st.owner;
      const aliveLeases = st.activeLeases || [];

      if (owner && (!isOwnerAlive(owner) || owner.state === 'booting')) {
        leaseClient.releaseSync(RESOURCE, '__aborted_boot__', 8000, true);
        leaseClient.recordAnomaly({
          kind: 'aborted_boot_cleaned',
          resource: RESOURCE,
          symptom: `Dọn owner BE đang boot/chết trên ${RESOURCE}`,
          autoHealed: true,
          targetRoot,
        });
        owner = null;
      }

      const initialProbe = await probeBackendServers();

      // Branch 1: Managed & ready
      if (initialProbe.allReady && owner && owner.managedBy === 'cogain-e2e' && owner.state === 'ready') {
        if (owner.fingerprint === myFingerprint) {
          const lease = leaseClient.writeLease(RESOURCE, {
            mode: 'managed',
            worktree: targetRoot,
            fingerprint: myFingerprint,
          });
          const handle = { resource: RESOURCE, leaseId: lease.leaseId, mode: 'managed', unregisterCleanup: null };
          handle.unregisterCleanup = registerSyncCleanup(() => leaseClient.releaseSync(RESOURCE, lease.leaseId, 2500));
          return { status: 'attached', owned: handle, lease, probe: initialProbe };
        }
        if (aliveLeases.length > 0) {
          await lock.releaseAndWait();
          if (Date.now() - lastProgressLog >= 10000) {
            lastProgressLog = Date.now();
            process.stderr.write(`[e2e-lease] Chờ phiên E2E khác trên be-stack (owner=${owner.worktreeRoot}, peers=${aliveLeases.length})...\n`);
          }
          await new Promise((r) => setTimeout(r, 1500));
          continue;
        }
        // Incompatible & 0 peers -> clean swap
        leaseClient.releaseSync(RESOURCE, '__swap__', 8000, true);
      } else if (initialProbe.allReady && !owner) {
        // Branch 2: User-owned backend
        const freshness = checkBackendFreshness(targetRoot);
        if (freshness.staleRunningServices.length > 0 || freshness.staleDlls.length > 0) {
          leaseClient.recordAnomaly({
            kind: 'stale_user_backend',
            resource: RESOURCE,
            symptom: `User backend cũ: ${(freshness.staleRunningServices || freshness.staleDlls).map((x) => x.name).join(', ')}`,
            autoHealed: false,
            targetRoot,
          });
          return {
            status: 'stale_user_backend',
            owned: null,
            otherLiveLeases: aliveLeases,
            staleServices: freshness.staleRunningServices,
            staleDlls: freshness.staleDlls,
            probe: initialProbe,
          };
        }
        const lease = leaseClient.writeLease(RESOURCE, {
          mode: 'user-reused',
          worktree: targetRoot,
          fingerprint: myFingerprint,
        });
        const handle = { resource: RESOURCE, leaseId: lease.leaseId, mode: 'user-reused', unregisterCleanup: null };
        handle.unregisterCleanup = registerSyncCleanup(() => leaseClient.releaseSync(RESOURCE, lease.leaseId, 2500));
        return { status: 'reused_user', owned: handle, lease, probe: initialProbe };
      } else if (initialProbe.anyListening) {
        // Branch 3: Partially listening or unready
        if (owner && owner.managedBy === 'cogain-e2e' && aliveLeases.length === 0) {
          leaseClient.releaseSync(RESOURCE, '__recover__', 8000, true);
          owner = null;
        } else {
          const kind = initialProbe.listeningCount === initialProbe.totalCount ? 'unready_user_backend' : 'partial_user_backend';
          leaseClient.recordAnomaly({
            kind,
            resource: RESOURCE,
            symptom: `${initialProbe.listeningCount}/${initialProbe.totalCount} host backend đang lắng nghe ngoài registry`,
            autoHealed: false,
            targetRoot,
          });
          return { status: kind, owned: null, otherLiveLeases: aliveLeases, probe: initialProbe };
        }
      }

      // Check Aspire orphan control port 22194 when 0 app ports are open
      if (await probeTcpPort(22194, '127.0.0.1', 200)) {
        leaseClient.recordAnomaly({
          kind: 'orphan_aspire_22194',
          resource: RESOURCE,
          symptom: 'Cổng Aspire 22194 đang mở trong khi 0/7 host backend lắng nghe',
          autoHealed: false,
          targetRoot,
        });
        return {
          status: 'failed',
          owned: null,
          error: 'orphan_aspire_22194: Cổng Aspire 22194 đang bị chiếm ngoài registry. Hãy kiểm tra tiến trình Aspire/dcp trước khi boot mới.',
          probe: initialProbe,
        };
      }

      // Branch 4: Clean boot under boot.lock
      const freshness = checkBackendFreshness(targetRoot);
      if (freshness.missingDlls.length > 0 || freshness.staleDlls.length > 0 || freshness.orchestratorNeedsBuild) {
        return {
          status: 'needs_build',
          owned: null,
          missingDlls: freshness.missingDlls,
          staleDlls: freshness.staleDlls,
          orchestratorNeedsBuild: freshness.orchestratorNeedsBuild,
          probe: initialProbe,
        };
      }

      const orchCfg = resolveOrchestratorConfig(targetRoot);
      const orchDir = orchCfg ? orchCfg.dirAbs : path.join(targetRoot, ORCHESTRATOR_DIR_REL);
      const orchDllArg = orchCfg ? orchCfg.dllAbs : 'bin/Debug/net8.0/LocalOrchestrator.dll';
      const logsDir = leaseClient.ensureLogsDir(RESOURCE);
      const logFile = path.join(logsDir, `owner-${Date.now()}-${process.pid}.log`);
      const logFd = fs.openSync(logFile, 'a', 0o600);

      let child;
      try {
        child = spawn('dotnet', [orchDllArg], {
          cwd: orchDir,
          detached: process.platform !== 'win32',
          stdio: ['ignore', logFd, logFd],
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
      } finally {
        try { fs.closeSync(logFd); } catch { /* ignore */ }
      }
      child.unref();

      const startTicks = leaseClient.readProcStatStartTicks(child.pid);
      const ownerObj = {
        schemaVersion: 1,
        resource: RESOURCE,
        managedBy: 'cogain-e2e',
        state: 'booting',
        mode: 'aspire',
        pid: child.pid,
        pgid: child.pid,
        startTicks,
        worktreeRoot: targetRoot,
        fingerprint: myFingerprint,
        ports: [5000, 5001, 5002, 5003, 5004, 5006, 5007],
        controlPorts: [17091, 15236, 21080, 22194],
        logFile,
        startedAt: new Date().toISOString(),
      };
      leaseClient.writeOwner(RESOURCE, ownerObj);

      const spawnError = new Promise((resolve) => child.once('error', resolve));
      const startedAt = Date.now();
      let lastProbe = initialProbe;
      try {
        while (Date.now() - startedAt < timeoutMs) {
          const err = await Promise.race([spawnError, new Promise((resolve) => setTimeout(() => resolve(null), 1000))]);
          if (err) throw new Error(`Không thể khởi chạy LocalOrchestrator: ${redactText(err.message)}`);
          if (child.exitCode !== null || child.signalCode !== null) {
            throw new Error(`LocalOrchestrator thoát sớm (${child.exitCode ?? child.signalCode}): ${redactText(leaseClient.readLogTail(logFile))}`);
          }
          lastProbe = await probeBackendServers();
          if (lastProbe.allReady) {
            ownerObj.state = 'ready';
            leaseClient.writeOwner(RESOURCE, ownerObj);
            const lease = leaseClient.writeLease(RESOURCE, {
              mode: 'managed',
              worktree: targetRoot,
              fingerprint: myFingerprint,
            });
            const handle = { resource: RESOURCE, leaseId: lease.leaseId, mode: 'managed', pid: child.pid, logFile, unregisterCleanup: null };
            handle.unregisterCleanup = registerSyncCleanup(() => leaseClient.releaseSync(RESOURCE, lease.leaseId, 2500));
            return { status: 'started', owned: handle, lease, probe: lastProbe };
          }
        }
        const unready = lastProbe.hosts
          .filter((h) => !h.ready)
          .map((h) => `${h.name}(${h.host}:${h.port}, health=${h.healthStatus ?? 'down'}, ready=${h.readyStatus ?? 'down'}${h.error ? `, err=${redactText(h.error)}` : ''})`);
        throw new Error(`Backend chưa sẵn sàng sau ${Math.round(timeoutMs / 1000)}s: ${unready.join('; ')}`);
      } catch (error) {
        leaseClient.releaseSync(RESOURCE, '__boot_fail__', 8000, true);
        return {
          status: 'failed',
          owned: null,
          error: redactText(error.message),
          probe: lastProbe,
        };
      }
    } finally {
      await lock.releaseAndWait();
    }
  }

  leaseClient.recordAnomaly({
    kind: 'peer_busy_timeout',
    resource: RESOURCE,
    symptom: `Hết hạn chờ ${waitPeerMs}ms phiên E2E khác trên be-stack`,
    autoHealed: false,
    targetRoot,
  });
  return {
    status: 'failed',
    owned: null,
    error: `peer_busy_timeout: Hết hạn chờ ${Math.round(waitPeerMs / 1000)}s phiên E2E khác trên 'be-stack'.`,
    probe: await probeBackendServers(),
  };
}

module.exports = {
  BACKEND_HOSTS,
  ORCHESTRATOR_DLL_REL,
  ORCHESTRATOR_CSPROJ_REL,
  resolveOrchestratorConfig,
  probeBackendServers,
  checkBackendFreshness,
  ensureBackend,
  stopOwnedBackend,
};

#!/usr/bin/env node
/**
 * Cogain Runtime Freshness & Benchmark Stats CLI (chỉ đọc).
 * - `check`: so thời điểm commit HEAD với mtime DLL biên dịch & start time của Vite dev server (tránh đo nhầm bản cũ).
 * - `bench-stats`: kiểm n >= 7 lượt, tính median/min/max/p95/delta% và cảnh báo drift > 15%.
 */

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { isAbsolute, join, relative, resolve } from "node:path";

const SCHEMA_VERSION = 1;
const EXIT = { OK: 0, FAIL: 1, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain Runtime Freshness & Benchmark Stats CLI (chỉ đọc)

Cách dùng:
  node .agent/skills/performance-profiling/scripts/runtime-freshness.mjs check [--service <Name>] [--port <3001..3007>] [--json]
  node .agent/skills/performance-profiling/scripts/runtime-freshness.mjs bench-stats --input <metrics.json> [--json]

Options:
  --service <Name>  Service backend (vd: ServiceDesk, HR, MasterData, ERP)
  --port <port>     Kiểm tra tiến trình dev server đang nghe cổng (vd: 3003)
  --input <file>    JSON chứa { "before": [n...], "after": [n...] } hoặc { "runs": [n...] }
  --root <dir>      Thư mục gốc checkout đích
  --json            Xuất đúng 1 JSON document ra stdout
  -h, --help        Hiển thị trợ giúp và thoát 0`);
}

function resolveTargetRoot(explicitRoot) {
  if (explicitRoot) {
    const abs = resolve(process.cwd(), explicitRoot);
    if (!existsSync(abs)) return { error: `Thư mục --root không tồn tại: ${explicitRoot}`, code: EXIT.INVALID_ARGS };
    return { root: realpathSync(abs) };
  }
  try {
    const top = execFileSync("git", ["rev-parse", "--show-toplevel"], {
      cwd: process.cwd(),
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    }).trim();
    if (top && existsSync(top)) return { root: realpathSync(top) };
  } catch {
    /* fallback */
  }
  return { root: realpathSync(process.cwd()) };
}

function parseArgs(argv) {
  if (argv.includes("--help") || argv.includes("-h")) return { help: true };
  const command = argv[0];
  if (!command || !["check", "bench-stats"].includes(command)) {
    return { error: `Subcommand không hợp lệ '${command || ""}'. Cần: check | bench-stats`, code: EXIT.INVALID_ARGS };
  }
  const opts = { command, service: null, port: null, input: null, root: null, json: false };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--service" && argv[i + 1]) opts.service = argv[++i];
    else if (arg === "--port" && argv[i + 1]) opts.port = Number.parseInt(argv[++i], 10);
    else if (arg === "--input" && argv[i + 1]) opts.input = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
  }
  if (command === "bench-stats" && !opts.input) {
    return { error: "Subcommand 'bench-stats' yêu cầu --input <file.json>.", code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function findLatestDll(dir) {
  let latest = null;
  if (!existsSync(dir)) return null;
  const walk = (p) => {
    for (const e of readdirSync(p, { withFileTypes: true })) {
      if (e.name === "ref" || e.name === "node_modules") continue;
      const full = join(p, e.name);
      if (e.isDirectory()) walk(full);
      else if (e.isFile() && e.name.endsWith(".dll") && /\\bin\/|\/bin\//.test(full)) {
        const st = statSync(full);
        if (!latest || st.mtimeMs > latest.mtimeMs) {
          latest = { path: full, mtimeMs: st.mtimeMs, mtimeIso: new Date(st.mtimeMs).toISOString() };
        }
      }
    }
  };
  walk(dir);
  return latest;
}

function summarizeSeries(nums) {
  const valid = nums.filter((n) => typeof n === "number" && Number.isFinite(n)).sort((a, b) => a - b);
  if (valid.length === 0) return null;
  const mid = Math.floor(valid.length / 2);
  const median = valid.length % 2 === 0 ? (valid[mid - 1] + valid[mid]) / 2 : valid[mid];
  const min = valid[0];
  const max = valid[valid.length - 1];
  const p95 = valid[Math.min(valid.length - 1, Math.ceil(valid.length * 0.95) - 1)];
  const spreadPct = median > 0 ? Number((((max - min) / median) * 100).toFixed(2)) : 0;
  return { n: valid.length, min, median, p95, max, spread_pct: spreadPct, compliant_min_7_runs: valid.length >= 7 };
}

function runCheck(opts, targetRoot) {
  let headEpochSec = null;
  let headSha = null;
  try {
    const out = execFileSync("git", ["log", "-1", "--format=%H|%ct"], { cwd: targetRoot, encoding: "utf8" }).trim();
    const [sha, sec] = out.split("|");
    headSha = sha;
    headEpochSec = Number.parseInt(sec, 10);
  } catch {
    /* ignore */
  }

  let backendStatus = { status: "unknown", note: "Chưa truyền --service" };
  if (opts.service) {
    const svcDir = join(targetRoot, "backend", "src", "Services", opts.service);
    if (!existsSync(svcDir)) {
      backendStatus = { status: "unknown", reason: `Không tìm thấy thư mục ${opts.service}` };
    } else {
      const dll = findLatestDll(svcDir);
      if (!dll) {
        backendStatus = { status: "unknown", reason: "Chưa tìm thấy DLL biên dịch trong bin/" };
      } else {
        const dllSec = Math.floor(dll.mtimeMs / 1000);
        const state = headEpochSec && dllSec < headEpochSec ? "stale" : "fresh_against_head";
        backendStatus = {
          status: state,
          latest_dll: relative(targetRoot, dll.path).replace(/\\/g, "/"),
          dll_mtime: dll.mtimeIso,
          head_epoch: headEpochSec,
        };
      }
    }
  }

  let frontendStatus = { status: "unknown", note: "Chưa kiểm chứng PID dev server" };
  try {
    const psOut = execFileSync("ps", ["-eo", "pid,etimes,args"], { encoding: "utf8" });
    const viteLines = psOut
      .split(/\r?\n/)
      .filter((l) => /\bvite\b/.test(l) && (!opts.port || l.includes(String(opts.port))));
    if (viteLines.length > 0) {
      frontendStatus = {
        status: "running_unknown_bundle_freshness",
        processes: viteLines.slice(0, 5).map((l) => l.trim()),
        note: "Tiến trình Vite đang chạy; kiểm tra thêm thời điểm chỉnh sửa code gần nhất với uptime.",
      };
    } else {
      frontendStatus = { status: "not_running" };
    }
  } catch {
    /* ignore */
  }

  return {
    schema_version: SCHEMA_VERSION,
    status: "ok",
    scope: { mode: "check", head_sha: headSha, service: opts.service, port: opts.port },
    findings: [{ backend: backendStatus, frontend: frontendStatus }],
    changes: [],
    skipped: [],
    verification: { status: "runtime_freshness_probe" },
  };
}

function runBenchStats(opts, targetRoot) {
  const abs = isAbsolute(opts.input) ? resolve(opts.input) : resolve(targetRoot, opts.input);
  if (!existsSync(abs)) {
    return { error: `Không tìm thấy file --input: ${opts.input}`, code: EXIT.INVALID_ARGS };
  }
  const raw = JSON.parse(readFileSync(abs, "utf8"));
  const beforeStats = Array.isArray(raw.before) ? summarizeSeries(raw.before) : null;
  const afterStats = Array.isArray(raw.after) ? summarizeSeries(raw.after) : null;
  const singleStats = Array.isArray(raw.runs) ? summarizeSeries(raw.runs) : null;

  let deltaPct = null;
  if (beforeStats && afterStats && beforeStats.median > 0) {
    deltaPct = Number((((afterStats.median - beforeStats.median) / beforeStats.median) * 100).toFixed(2));
  }
  const warnings = [];
  for (const [label, s] of [
    ["before", beforeStats],
    ["after", afterStats],
    ["runs", singleStats],
  ]) {
    if (!s) continue;
    if (!s.compliant_min_7_runs) warnings.push(`${label}: n=${s.n} < 7 lượt tối thiểu theo giao thức benchmark`);
    if (s.spread_pct > 15) warnings.push(`${label}: biên độ trôi ${s.spread_pct}% > 15% (cần loại nhiễu/đo lại)`);
  }

  return {
    schema_version: SCHEMA_VERSION,
    status: "ok",
    scope: { mode: "bench-stats", input: opts.input },
    findings: [{ before: beforeStats, after: afterStats, runs: singleStats, delta_median_pct: deltaPct, warnings }],
    changes: [],
    skipped: [],
    verification: { status: "computed_stats" },
  };
}

function main() {
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(EXIT.OK);
  }
  if (parsed.error) {
    if (process.argv.includes("--json")) {
      console.log(JSON.stringify({ schema_version: SCHEMA_VERSION, status: "invalid_args", error: parsed.error, scope: {}, findings: [], changes: [], skipped: [], verification: { status: "not_run" } }, null, 2));
    } else {
      process.stderr.write(`✖ ${parsed.error}\n`);
    }
    process.exit(parsed.code);
  }
  const { opts } = parsed;
  const rootRes = resolveTargetRoot(opts.root);
  if (rootRes.error) {
    console.error(`✖ ${rootRes.error}`);
    process.exit(rootRes.code);
  }
  const res = opts.command === "check" ? runCheck(opts, rootRes.root) : runBenchStats(opts, rootRes.root);
  if (res.error) {
    console.error(`✖ ${res.error}`);
    process.exit(res.code || EXIT.FAIL);
  }
  console.log(JSON.stringify(res, null, 2));
}

main();

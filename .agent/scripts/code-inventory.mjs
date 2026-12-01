#!/usr/bin/env node
/**
 * Công cụ kiểm kê mã nguồn và lịch sử Git định lượng toàn cục (chỉ đọc, 0 phụ thuộc ngoài).
 * Dùng cho bước kiểm kê ban đầu (Baseline Structural Census) của research/plan/audit/debug
 * nhằm tránh bỏ sót tệp lõi lớn, cơ chế xuyên phân hệ hoặc lịch sử ngoài tầm đọc gần nhất.
 *
 * Cách dùng:
 *   node .agent/scripts/code-inventory.mjs --mode hotspots [--path <relDir>] [--top 40]
 *   node .agent/scripts/code-inventory.mjs --mode mechanisms [--path <relDir>]
 *   node .agent/scripts/code-inventory.mjs --mode git-author --since 2026-01-01 [--until 2026-12-31] --author "ten1" [--author "ten2"]
 *   node .agent/scripts/code-inventory.mjs --mode callers --symbol <Identifier> [--path <relDir>]
 *   node .agent/scripts/code-inventory.mjs --mode agent-system
 *   node .agent/scripts/code-inventory.mjs --mode frontend-ux-drift [--path <relDir>]
 *   node .agent/scripts/code-inventory.mjs --mode candidates [--path <relDir>] [--limit 50] [--json]
 *   node .agent/scripts/code-inventory.mjs --mode health [--json]
 */
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { extname, join, relative, resolve } from "node:path";
import { tryRunRustFast } from "./lib/rust-fast-runner.mjs";

function resolveTargetRoot(explicitRoot = null) {
  if (explicitRoot) {
    return realpathSync(resolve(process.cwd(), explicitRoot));
  }
  try {
    const top = execFileSync("git", ["rev-parse", "--show-toplevel"], {
      cwd: process.cwd(),
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    }).trim();
    if (top && existsSync(top)) return realpathSync(top);
  } catch {
    /* fallback to cwd */
  }
  return realpathSync(process.cwd());
}

let REPO_ROOT = resolveTargetRoot();
const MAX_BUF = 64 * 1024 * 1024;

const EXCLUDE_GLOBS = [
  "!**/Migrations/**",
  "!**/node_modules/**",
  "!**/bin/**",
  "!**/obj/**",
  "!**/*.Designer.cs",
  "!**/*ModelSnapshot.cs",
  "!**/routeTree.gen.ts",
  "!**/pnpm-lock.yaml",
  "!**/package-lock.json",
  "!**/.git/**",
];

const SOURCE_EXTS = new Set([
  ".cs", ".proto", ".sql", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".sh", ".py", ".md", ".yml", ".yaml", ".json",
]);

const PURE_CODE_EXT_RE = /\.(?:cs|proto|sql|ts|tsx|mjs|cjs|js|jsx|sh|py)$/i;
const GENERATED_PATH_RE =
  /(?:\/Migrations\/|\.Designer\.cs$|ModelSnapshot\.cs$|routeTree\.gen\.ts$|pnpm-lock\.yaml$|package-lock\.json$)/i;

function parseArgs(argv) {
  const opts = {
    mode: null,
    path: null,
    root: null,
    top: 40,
    limit: 50,
    since: null,
    until: null,
    authors: [],
    symbol: null,
    json: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--mode" && argv[i + 1]) opts.mode = argv[++i];
    else if (arg === "--path" && argv[i + 1]) opts.path = argv[++i].replace(/^\/+/, "");
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else if (arg === "--top" && argv[i + 1]) opts.top = Math.max(1, Number.parseInt(argv[++i], 10) || 40);
    else if (arg === "--limit" && argv[i + 1]) opts.limit = Math.max(1, Number.parseInt(argv[++i], 10) || 50);
    else if (arg === "--since" && argv[i + 1]) opts.since = argv[++i];
    else if (arg === "--until" && argv[i + 1]) opts.until = argv[++i];
    else if (arg === "--author" && argv[i + 1]) opts.authors.push(argv[++i]);
    else if (arg === "--symbol" && argv[i + 1]) opts.symbol = argv[++i];
    else if (arg === "--json") opts.json = true;
    else if (arg === "--help" || arg === "-h") {
      printUsage();
      process.exit(0);
    } else {
      throw new Error(`Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`);
    }
  }
  return opts;
}

function printUsage() {
  console.log(
    [
      "Cách dùng:",
      "  node .agent/scripts/code-inventory.mjs --mode hotspots [--path <relDir>] [--top 40] [--root <dir>]",
      "  node .agent/scripts/code-inventory.mjs --mode mechanisms [--path <relDir>] [--root <dir>]",
      "  node .agent/scripts/code-inventory.mjs --mode git-author --since <YYYY-MM-DD> [--until <YYYY-MM-DD>] --author <pattern> [...]",
      "  node .agent/scripts/code-inventory.mjs --mode callers --symbol <Identifier> [--path <relDir>]",
      "  node .agent/scripts/code-inventory.mjs --mode agent-system",
      "  node .agent/scripts/code-inventory.mjs --mode frontend-ux-drift [--path <relDir>]",
      "  node .agent/scripts/code-inventory.mjs --mode candidates [--path <relDir>] [--limit 50] [--json]",
      "  node .agent/scripts/code-inventory.mjs --mode health [--json]",
    ].join("\n")
  );
}

function runExec(bin, args, allowFail = false) {
  try {
    return execFileSync(bin, args, {
      cwd: REPO_ROOT,
      encoding: "utf8",
      maxBuffer: MAX_BUF,
    });
  } catch (err) {
    if (allowFail && typeof err.stdout === "string") return err.stdout;
    throw err;
  }
}

function listFilesRg(relDir = null) {
  const args = ["--files", "--hidden", "--no-ignore-vcs"];
  for (const g of EXCLUDE_GLOBS) args.push("-g", g);
  const roots = relDir ? [relDir] : ["backend/src", "frontend", "docs", ".agent", ".planning"].filter((d) => existsSync(join(REPO_ROOT, d)));
  if (roots.length === 0) return [];
  const out = runExec("rg", [...args, ...roots], true);
  return out
    .split(/\r?\n/)
    .map((l) => l.trim().replace(/\\/g, "/"))
    .filter((l) => l && !GENERATED_PATH_RE.test(l));
}

function countLinesFast(relPath) {
  const full = join(REPO_ROOT, relPath);
  const buf = readFileSync(full);
  if (buf.length === 0) return 0;
  let lines = 1;
  for (let i = 0; i < buf.length; i++) {
    if (buf[i] === 10) lines++;
  }
  if (buf[buf.length - 1] === 10) lines--;
  return lines;
}

function classifySubsystem(relPath) {
  const p = relPath.replace(/\\/g, "/");
  let m;
  if ((m = p.match(/^backend\/src\/Services\/([^/]+)/))) return `BE:${m[1]}`;
  if ((m = p.match(/^backend\/src\/BuildingBlocks\/([^/]+)/))) return `BE:BuildingBlocks/${m[1]}`;
  if ((m = p.match(/^backend\/src\/ApiGateways\/([^/]+)/))) return `BE:ApiGateways/${m[1]}`;
  if ((m = p.match(/^backend\/tests\/([^/]+)/))) return `BE-Test:${m[1]}`;
  if ((m = p.match(/^frontend\/([^/]+)/))) return `FE:${m[1]}`;
  if (p.startsWith("docs/")) return "Docs";
  if (p.startsWith(".agent/")) return "AgentSystem";
  if (p.startsWith(".planning/")) return "Planning";
  return p.split("/")[0] || "Root";
}

function countMatchingFiles(pattern, searchRoots, { isFileName = false } = {}) {
  const existing = searchRoots.filter((r) => existsSync(join(REPO_ROOT, r)));
  if (existing.length === 0) return { files: [], matches: 0 };
  if (isFileName) {
    const all = listFilesRg();
    const re = new RegExp(pattern, "i");
    const matched = all.filter((f) => existing.some((r) => f.startsWith(`${r}/`) || f === r) && re.test(f));
    return { files: matched.sort(), matches: matched.length };
  }
  const args = ["-l", "--no-messages"];
  for (const g of EXCLUDE_GLOBS) args.push("-g", g);
  args.push(pattern, ...existing);
  const out = runExec("rg", args, true);
  const files = out.split(/\r?\n/).map((s) => s.trim()).filter(Boolean).sort();
  return { files, matches: files.length };
}

function countDirStats(relDir) {
  const full = join(REPO_ROOT, relDir);
  if (!existsSync(full)) return null;
  let files = 0;
  let totalBytes = 0;
  const stack = [full];
  while (stack.length > 0) {
    const cur = stack.pop();
    for (const entry of readdirSync(cur, { withFileTypes: true })) {
      if (entry.name === "node_modules" || entry.name === ".git" || entry.name === "bin" || entry.name === "obj") continue;
      const p = join(cur, entry.name);
      if (entry.isDirectory()) stack.push(p);
      else if (entry.isFile()) {
        files++;
        totalBytes += statSync(p).size;
      }
    }
  }
  return { files, totalBytes };
}

function modeHotspots(opts) {
  const files = listFilesRg(opts.path).filter((f) => SOURCE_EXTS.has(extname(f).toLowerCase()));
  const scored = [];
  const bySub = new Map();

  for (const f of files) {
    let lines = 0;
    try {
      lines = countLinesFast(f);
    } catch {
      continue;
    }
    const sub = classifySubsystem(f);
    const cur = bySub.get(sub) || { files: 0, lines: 0 };
    cur.files++;
    cur.lines += lines;
    bySub.set(sub, cur);
    if (PURE_CODE_EXT_RE.test(f)) {
      scored.push({ file: f, lines, subsystem: sub });
    }
  }

  scored.sort((a, b) => b.lines - a.lines);

  console.log(`=== KIỂM KÊ TỆP MÃ NGUỒN LỚN NHẤT (${opts.path || "toàn repo"}) ===`);
  console.log(`Tổng tệp đã quét (đã lọc file tự sinh): ${files.length}`);
  console.log(`\nTop ${Math.min(opts.top, scored.length)} tệp mã nguồn thuần lớn nhất:`);
  for (const item of scored.slice(0, opts.top)) {
    console.log(`  ${String(item.lines).padStart(6)} dòng | [${item.subsystem}] ${item.file}`);
  }

  console.log("\nTổng hợp quy mô theo phân hệ:");
  for (const [sub, st] of [...bySub.entries()].sort((a, b) => b[1].lines - a[1].lines)) {
    console.log(`  ${sub.padEnd(28)} | ${String(st.files).padStart(5)} tệp | ${String(st.lines).padStart(8)} dòng`);
  }

  console.log("\nThư mục đặc biệt / ngoài nhánh code chính (cần kiểm tra để không bỏ sót):");
  for (const special of [".agent", ".planning", "docs/adr", ".gitlab"]) {
    const info = countDirStats(special);
    if (info) {
      console.log(`  ${special.padEnd(16)} | ${String(info.files).padStart(5)} tệp | ${(info.totalBytes / 1024).toFixed(1)} KB`);
    }
  }
}

function modeMechanisms(opts) {
  const rootScope = opts.path ? [opts.path] : ["backend/src", "frontend"];
  const axes = [
    {
      name: "1. Saga, Vòng đời Chứng từ & Bù trừ Liên dịch vụ",
      items: [
        { label: "WorkItemLifecycleService / IWorkItemLifecycleService", pattern: "IWorkItemLifecycleService", roots: rootScope },
        { label: "CompensationScope / TrackCompensation", pattern: "IWorkItemCompensationScope|TrackCompensation\\(|ExecuteCompensatedTransactionAsync", roots: rootScope },
        { label: "RevertWorkItemTransition / RevertToken", pattern: "RevertWorkItemTransition|RevertToken", roots: rootScope },
        { label: "CodeReservationScope (giữ mã chống cháy khi retry)", pattern: "CodeReservationScope", roots: rootScope },
        { label: "UnitOfWorkBase (chuẩn giao dịch đa service)", pattern: "UnitOfWorkBase", roots: rootScope },
        { label: "File tên chứa Saga/Lifecycle/Compensation/Orchestrat", pattern: "(?:saga|lifecycle|compensat|orchestrat)", roots: [...rootScope, "docs"], isFileName: true },
      ],
    },
    {
      name: "2. Aggregate Write Pipeline, Snapshot Lịch sử & Import Excel",
      items: [
        { label: "AggregateShape / IAggregateRoot", pattern: "AggregateShape<|IAggregateRoot<", roots: rootScope },
        { label: "AggregateSnapshotService / SnapshotResolver", pattern: "AggregateSnapshotService|SnapshotResolver|ISnapshot", roots: rootScope },
        { label: "ExcelWorkbookStreamReader / WorkItemImportExecution", pattern: "ExcelWorkbookStreamReader|WorkItemImportExecution", roots: rootScope },
        { label: "BulkInsertEntitiesAsync / ExcelReportWriter", pattern: "BulkInsertEntitiesAsync|ExcelReportWriter", roots: rootScope },
      ],
    },
    {
      name: "3. Messaging, Hàng đợi Sự kiện & Tác vụ Nền",
      items: [
        { label: "MassTransit Consumers (IConsumer<...>)", pattern: "IConsumer<", roots: rootScope },
        { label: "Scheduled Tasks / Hangfire (AddScheduledTask)", pattern: "AddScheduledTask|ScheduledTask", roots: rootScope },
        { label: "LogoutCacheInvalidation (Pub/Sub thu hồi phiên)", pattern: "LogoutCacheInvalidation", roots: rootScope },
      ],
    },
    {
      name: "4. Bảo mật, Phân quyền, Khóa đồng thời & Auth Frontend",
      items: [
        { label: "PermissionResolver / DistributedLock / AdvisoryLock", pattern: "PermissionResolver|pg_advisory_xact_lock|DistributedLock", roots: rootScope },
        { label: "AuditingInterceptor dùng chung", pattern: "AuditingInterceptor", roots: rootScope },
        { label: "Frontend Token Manager & Auth Store", pattern: "token-manager|auth-store|auth-diagnostics", roots: rootScope, isFileName: true },
      ],
    },
    {
      name: "5. Hạ tầng Lõi Dùng chung (BuildingBlocks, Shared FE, Vite Plugins)",
      items: [
        { label: "BaseService kế thừa tại Services", pattern: ": BaseService<", roots: rootScope },
        { label: "Frontend Vite Shared Plugins (vite-*.ts)", pattern: "frontend/shared/vite-.*\\.ts$", roots: ["frontend"], isFileName: true },
        { label: "Tài liệu ADR chính thức (docs/adr)", pattern: "docs/adr/.*\\.md$", roots: ["docs"], isFileName: true },
      ],
    },
  ];

  console.log(`=== KIỂM KÊ 5 TRỤC KIẾN TRÚC XUYÊN PHÂN HỆ (${opts.path || "toàn repo"}) ===`);
  for (const axis of axes) {
    console.log(`\n## ${axis.name}`);
    for (const item of axis.items) {
      const res = countMatchingFiles(item.pattern, item.roots, { isFileName: Boolean(item.isFileName) });
      console.log(`  - ${item.label}: ${res.matches} tệp`);
      for (const sample of res.files.slice(0, 8)) {
        console.log(`      * ${sample}`);
      }
      if (res.files.length > 8) {
        console.log(`      * ... (+${res.files.length - 8} tệp khác)`);
      }
    }
  }
}

function modeGitAuthor(opts) {
  if (!opts.since || opts.authors.length === 0) {
    throw new Error("--mode git-author bắt buộc truyền --since <YYYY-MM-DD> và ít nhất một --author <pattern>.");
  }
  const gitArgs = ["log", `--since=${opts.since}`];
  if (opts.until) gitArgs.push(`--until=${opts.until}`);
  gitArgs.push("--all", "--no-merges", "-M");
  for (const a of opts.authors) gitArgs.push(`--author=${a}`);
  gitArgs.push("--numstat", "--pretty=format:@@@%H|%ad|%s", "--date=short");

  const raw = runExec("git", gitArgs);
  const byMonth = new Map();
  const bySubsystem = new Map();
  const byFile = new Map();
  let commits = 0;
  let pureIns = 0;
  let pureDel = 0;
  let genIns = 0;
  let genDel = 0;

  let curMonth = "unknown";
  for (const line of raw.split(/\r?\n/)) {
    if (line.startsWith("@@@")) {
      commits++;
      const parts = line.slice(3).split("|");
      const dateStr = parts[1] || "";
      curMonth = dateStr.slice(0, 7) || "unknown";
      byMonth.set(curMonth, (byMonth.get(curMonth) || 0) + 1);
      continue;
    }
    const m = line.match(/^(\d+|-)\t(\d+|-)\t(.+)$/);
    if (!m) continue;
    const ins = m[1] === "-" ? 0 : Number.parseInt(m[1], 10);
    const del = m[2] === "-" ? 0 : Number.parseInt(m[2], 10);
    let file = m[3].trim();
    if (file.includes(" => ")) {
      file = file.replace(/\{[^}]* => ([^}]*)\}/g, "$1").split(" => ").pop().trim();
    }
    if (GENERATED_PATH_RE.test(file) || !PURE_CODE_EXT_RE.test(file)) {
      genIns += ins;
      genDel += del;
      continue;
    }
    pureIns += ins;
    pureDel += del;
    const sub = classifySubsystem(file);
    const s = bySubsystem.get(sub) || { touches: 0, ins: 0, del: 0 };
    s.touches++;
    s.ins += ins;
    s.del += del;
    bySubsystem.set(sub, s);

    const fStat = byFile.get(file) || { touches: 0, ins: 0, del: 0 };
    fStat.touches++;
    fStat.ins += ins;
    fStat.del += del;
    byFile.set(file, fStat);
  }

  const mergeArgs = ["log", `--since=${opts.since}`];
  if (opts.until) mergeArgs.push(`--until=${opts.until}`);
  mergeArgs.push("--all", "--merges");
  for (const a of opts.authors) mergeArgs.push(`--author=${a}`);
  mergeArgs.push("--oneline");
  const mergeOut = runExec("git", mergeArgs, true);
  const merges = mergeOut ? mergeOut.split(/\r?\n/).filter(Boolean).length : 0;

  console.log(`=== KIỂM KÊ ĐÓNG GÓP GIT (Tác giả: ${opts.authors.join(", ")}, từ ${opts.since}${opts.until ? ` đến ${opts.until}` : ""}) ===`);
  console.log(`Commit trực tiếp (--no-merges): ${commits} | Merge commit: ${merges}`);
  console.log(`Mã nguồn thuần (.cs/.proto/.sql/.ts/.tsx/.mjs/.sh): +${pureIns} / -${pureDel} (ròng +${pureIns - pureDel})`);
  console.log(`Tệp tự sinh/khác (Migrations, lockfile, json, md): +${genIns} / -${genDel}`);

  console.log("\nPhân bố theo tháng (kiểm tra đều cả năm, tránh lệch tháng cuối):");
  for (const [mKey, cnt] of [...byMonth.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    console.log(`  ${mKey}: ${cnt} commits`);
  }

  console.log("\nPhân bố mã nguồn thuần theo phân hệ:");
  for (const [sub, st] of [...bySubsystem.entries()].sort((a, b) => b[1].ins + b[1].del - (a[1].ins + a[1].del))) {
    console.log(`  ${sub.padEnd(28)} | ${String(st.touches).padStart(5)} lượt | +${String(st.ins).padStart(7)} / -${String(st.del).padStart(7)}`);
  }

  console.log("\nTop 30 tệp mã nguồn thuần được tác giả chạm/viết nhiều nhất:");
  for (const [f, st] of [...byFile.entries()].sort((a, b) => b[1].ins + b[1].del - (a[1].ins + a[1].del)).slice(0, 30)) {
    console.log(`  ${String(st.touches).padStart(3)} lượt (+${String(st.ins).padStart(5)}/-${String(st.del).padStart(5)}) | ${f}`);
  }
}

function modeCallers(opts) {
  if (!opts.symbol) {
    throw new Error("--mode callers bắt buộc truyền --symbol <Identifier>.");
  }
  const roots = opts.path ? [opts.path] : ["backend/src", "backend/tests", "frontend"].filter((d) => existsSync(join(REPO_ROOT, d)));
  const args = ["-n", "--no-heading"];
  for (const g of EXCLUDE_GLOBS) args.push("-g", g);
  args.push(`\\b${opts.symbol.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\b`, ...roots);

  const out = runExec("rg", args, true);
  const lines = out.split(/\r?\n/).filter(Boolean);
  const bySub = new Map();
  for (const line of lines) {
    const file = line.split(":")[0];
    const sub = classifySubsystem(file);
    if (!bySub.has(sub)) bySub.set(sub, []);
    bySub.get(sub).push(line);
  }

  console.log(`=== CALLERS & REFERENCES CỦA '${opts.symbol}' (${lines.length} dòng khớp) ===`);
  for (const [sub, items] of [...bySub.entries()].sort((a, b) => b[1].length - a[1].length)) {
    console.log(`\n[${sub}] (${items.length} khớp):`);
    for (const item of items) {
      console.log(`  ${item}`);
    }
  }
}

function modeAgentSystem() {
  const dirs = ["rules", "workflows", "agents", "skills", "contracts", "scripts", "harness", "evals"];
  console.log("=== KIỂM KÊ HỆ THỐNG .agent/ ===");
  const over40Kb = [];
  for (const d of dirs) {
    const rel = join(".agent", d);
    const info = countDirStats(rel);
    if (!info) continue;
    console.log(`  ${rel.padEnd(20)} | ${String(info.files).padStart(4)} tệp | ${(info.totalBytes / 1024).toFixed(1)} KB`);
    const stack = [join(REPO_ROOT, rel)];
    while (stack.length > 0) {
      const cur = stack.pop();
      for (const entry of readdirSync(cur, { withFileTypes: true })) {
        if (entry.name === "node_modules") continue;
        const full = join(cur, entry.name);
        if (entry.isDirectory()) stack.push(full);
        else if (entry.isFile()) {
          const st = statSync(full);
          if (st.size > 40 * 1024) over40Kb.push({ file: relative(REPO_ROOT, full), bytes: st.size });
        }
      }
    }
  }
  console.log("\nTệp vượt ngưỡng 40 KB (nguy cơ bị cắt khi đọc):");
  if (over40Kb.length === 0) console.log("  Không có.");
  for (const item of over40Kb.sort((a, b) => b.bytes - a.bytes)) {
    console.log(`  ${String(item.bytes).padStart(7)} B | ${item.file}`);
  }
}

function modeFrontendUxDrift(opts) {
  const roots = opts.path ? [opts.path] : ["frontend"];
  const checks = [
    { label: "loading={*.isFetching}", pattern: "loading=\\{[^}]*\\.isFetching", globs: ["*.tsx", "!**/shared/**"] },
    { label: "ResizableWrapTable footer=", pattern: "<ResizableWrapTable[\\s\\S]{0,400}footer=", globs: ["*.tsx"] },
    { label: "raw Tailwind palette (tsx)", pattern: "(?:bg|text|border)-(?:slate|gray|zinc|red|amber|blue|emerald|teal|green|indigo)-\\d{2,3}", globs: ["*.tsx", "!**/shared/**"] },
    { label: "literal hex colors (tsx)", pattern: "#[0-9a-fA-F]{3,8}\\b", globs: ["*.tsx", "!**/shared/**", "!*-pdf.tsx"] },
  ];
  console.log(`=== KIỂM KÊ NỢ UI-UX FRONTEND (${roots.join(", ")}) ===`);
  for (const ch of checks) {
    const args = ["-l", "--no-messages", "-U"];
    for (const g of EXCLUDE_GLOBS) args.push("-g", g);
    for (const g of ch.globs) args.push("-g", g);
    args.push(ch.pattern, ...roots);
    const out = runExec("rg", args, true);
    const files = out ? out.split(/\r?\n/).filter(Boolean) : [];
    console.log(`  ${ch.label.padEnd(32)} | ${files.length} tệp`);
  }
}

function collectCandidates(opts) {
  const checks = [
    { id: "loading-isfetching", roots: ["frontend"], globs: ["*.tsx", "!**/shared/**"], pattern: "loading=\\{[^}]*\\.isFetching" },
    { id: "double-cast-unknown", roots: ["frontend"], globs: ["*.ts", "*.tsx"], pattern: "\\bas\\s+unknown\\s+as\\b" },
    { id: "zod-uuid", roots: ["frontend"], globs: ["*.ts", "*.tsx"], pattern: "\\.\\s*uuid\\s*\\(" },
    { id: "empty-catch-cs", roots: ["backend/src"], globs: ["*.cs"], pattern: "\\bcatch\\s*(?:\\([^)]{0,120}\\))?\\s*\\{\\s*\\}" },
  ];
  const results = [];
  for (const ch of checks) {
    const roots = opts.path ? [opts.path] : ch.roots.filter((r) => existsSync(join(REPO_ROOT, r)));
    if (roots.length === 0) continue;
    const args = ["-n", "--no-heading", "--no-messages"];
    for (const g of EXCLUDE_GLOBS) args.push("-g", g);
    for (const g of ch.globs) args.push("-g", g);
    args.push(ch.pattern, ...roots);
    const out = runExec("rg", args, true);
    const lines = out ? out.split(/\r?\n/).filter(Boolean) : [];
    const samples = lines.slice(0, opts.limit).map((line) => {
      const m = line.match(/^([^:]+):(\d+):(.*)$/);
      return m
        ? { file: m[1], line: Number.parseInt(m[2], 10), snippet: m[3].trim().slice(0, 140) }
        : { raw: line.slice(0, 140) };
    });
    results.push({ id: ch.id, total_matches: lines.length, samples });
  }
  return results;
}

function modeCandidates(opts) {
  const results = collectCandidates(opts);
  if (opts.json) {
    console.log(JSON.stringify({ schema_version: 1, mode: "candidates", root: REPO_ROOT, categories: results }, null, 2));
    return;
  }
  console.log(`=== ỨNG VIÊN NỢ KỸ THUẬT (${opts.path || "toàn repo"}, limit=${opts.limit}) ===`);
  for (const cat of results) {
    console.log(`\n[${cat.id}] ${cat.total_matches} vị trí:`);
    for (const s of cat.samples) {
      console.log(s.file ? `  ${s.file}:${s.line} | ${s.snippet}` : `  ${s.raw}`);
    }
  }
}

function collectHealthSummary() {
  const gitOut = runExec("git", ["log", "--since=90.days", "--name-only", "--pretty=format:"], true);
  const churn = new Map();
  for (const raw of gitOut.split(/\r?\n/)) {
    const f = raw.trim();
    if (!f || GENERATED_PATH_RE.test(f) || !PURE_CODE_EXT_RE.test(f)) continue;
    if (!existsSync(join(REPO_ROOT, f))) continue;
    churn.set(f, (churn.get(f) || 0) + 1);
  }
  const hotspots = [];
  for (const [f, touches] of churn.entries()) {
    try {
      const lines = countLinesFast(f);
      hotspots.push({ file: f, touches_90d: touches, lines, score: touches * lines });
    } catch {
      /* ignore */
    }
  }
  hotspots.sort((a, b) => b.score - a.score);

  const exemplarPath = join(REPO_ROOT, ".agent", "contracts", "archetype-exemplars.json");
  let missingExemplars = [];
  if (existsSync(exemplarPath)) {
    try {
      const txt = readFileSync(exemplarPath, "utf8");
      const pathMatches = txt.match(/(?:backend|frontend)\/[A-Za-z0-9_./-]+\.(?:cs|ts|tsx)/g) || [];
      for (const p of new Set(pathMatches)) {
        if (!existsSync(join(REPO_ROOT, p))) missingExemplars.push(p);
      }
    } catch {
      /* ignore */
    }
  }

  let frictionCount = 0;
  const frictionPath = join(REPO_ROOT, ".agent", "reports", "agent-friction.jsonl");
  if (existsSync(frictionPath)) {
    frictionCount = readFileSync(frictionPath, "utf8").split(/\r?\n/).filter((l) => l.trim()).length;
  }

  return {
    schema_version: 1,
    mode: "health",
    root: REPO_ROOT,
    top_churn_loc_hotspots: hotspots.slice(0, 20),
    missing_exemplar_paths: missingExemplars,
    friction_entries: frictionCount,
  };
}

function modeHealth(opts) {
  const summary = collectHealthSummary();
  if (opts.json) {
    console.log(JSON.stringify(summary, null, 2));
    return;
  }
  console.log("=== HEALTH CENSUS (90d churn × LOC & Exemplars) ===");
  console.log(`Friction entries: ${summary.friction_entries} | Missing exemplars: ${summary.missing_exemplar_paths.length}`);
  for (const h of summary.top_churn_loc_hotspots) {
    console.log(`  score=${String(h.score).padStart(7)} (${h.touches_90d}x${h.lines}L) | ${h.file}`);
  }
}

const RUST_SUPPORTED_MODES = new Set([
  "hotspots",
  "mechanisms",
  "git-author",
  "callers",
  "agent-system",
  "frontend-ux-drift",
  "candidates",
  "health",
]);

try {
  const modeIdx = process.argv.indexOf("--mode");
  const requestedMode = modeIdx !== -1 ? process.argv[modeIdx + 1] : null;
  if (!requestedMode || RUST_SUPPORTED_MODES.has(requestedMode) || process.argv.includes("--help") || process.argv.includes("-h")) {
    tryRunRustFast("inventory", process.argv.slice(2));
  }
  const opts = parseArgs(process.argv.slice(2));
  if (opts.root) REPO_ROOT = resolveTargetRoot(opts.root);
  if (opts.mode === "hotspots") modeHotspots(opts);
  else if (opts.mode === "mechanisms") modeMechanisms(opts);
  else if (opts.mode === "git-author") modeGitAuthor(opts);
  else if (opts.mode === "callers") modeCallers(opts);
  else if (opts.mode === "agent-system") modeAgentSystem();
  else if (opts.mode === "frontend-ux-drift") modeFrontendUxDrift(opts);
  else if (opts.mode === "candidates") modeCandidates(opts);
  else if (opts.mode === "health") modeHealth(opts);
  else {
    printUsage();
    process.exit(1);
  }
} catch (err) {
  console.error(`Lỗi: ${err.message}`);
  process.exit(1);
}

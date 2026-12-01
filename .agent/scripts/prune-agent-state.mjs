#!/usr/bin/env node
/**
 * Thu gọn và thống nhất các tệp phân tích, kế hoạch, báo cáo và bản nháp cũ quá N ngày (mặc định 10 ngày).
 * Bảo vệ cứng:
 *   - `.planning/codebase/**` và `.planning/errors/**` (kiến trúc sống & sổ lỗi sống)
 *   - `.agent/scratch/.runtime/**` (trạng thái phiên đang chạy)
 *   - Toàn bộ cấu hình nguồn của `.agent/` (`agents`, `contracts`, `evals`, `harness`, `knowledge`, `quarantine`, `rules`, `scripts`, `skills`, `workflows`)
 *
 * Cách dùng:
 *   node .agent/scripts/prune-agent-state.mjs [--days 10] [--check] [--no-treehouse] [--json]
 */
import { execFileSync } from "node:child_process";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const DEFAULT_ROOT = resolve(HERE, "..", "..");
const MS_PER_DAY = 86_400_000;

function parseArgs(argv) {
  const opts = {
    root: DEFAULT_ROOT,
    days: 10,
    checkOnly: false,
    includeTreehouse: true,
    json: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--check" || a === "--dry-run") {
      opts.checkOnly = true;
    } else if (a === "--no-treehouse") {
      opts.includeTreehouse = false;
    } else if (a === "--json") {
      opts.json = true;
    } else if (a === "--days" && argv[i + 1]) {
      const val = Number(argv[++i]);
      if (!Number.isFinite(val) || val < 1) {
        throw new Error(`Số ngày không hợp lệ: ${val}`);
      }
      opts.days = val;
    } else if (a.startsWith("--days=")) {
      const val = Number(a.slice("--days=".length));
      if (!Number.isFinite(val) || val < 1) {
        throw new Error(`Số ngày không hợp lệ: ${val}`);
      }
      opts.days = val;
    } else if (a === "--root" && argv[i + 1]) {
      opts.root = resolve(argv[++i]);
    } else {
      throw new Error(`Tham số không hợp lệ: ${a}`);
    }
  }
  return opts;
}

function safeLstat(p) {
  try {
    return lstatSync(p);
  } catch {
    return null;
  }
}

function measureTree(targetPath) {
  const st = safeLstat(targetPath);
  if (!st || st.isSymbolicLink()) return { files: 0, bytes: 0, newestMtimeMs: 0 };
  if (st.isFile()) return { files: 1, bytes: st.size, newestMtimeMs: st.mtimeMs };
  if (!st.isDirectory()) return { files: 0, bytes: 0, newestMtimeMs: 0 };

  let files = 0;
  let bytes = 0;
  let newestMtimeMs = 0;
  for (const name of readdirSync(targetPath)) {
    const sub = measureTree(join(targetPath, name));
    files += sub.files;
    bytes += sub.bytes;
    if (sub.newestMtimeMs > newestMtimeMs) newestMtimeMs = sub.newestMtimeMs;
  }
  return { files, bytes, newestMtimeMs };
}

function removePath(targetPath, checkOnly, stats, bucket) {
  const st = safeLstat(targetPath);
  if (!st || st.isSymbolicLink()) return false;
  const info = measureTree(targetPath);
  if (!checkOnly) {
    rmSync(targetPath, { recursive: true, force: true });
  }
  stats.deletedFiles += info.files;
  stats.deletedBytes += info.bytes;
  stats.deletedEntries += 1;
  if (bucket) {
    bucket.deletedFiles += info.files;
    bucket.deletedBytes += info.bytes;
    bucket.deletedEntries += 1;
  }
  return true;
}

function pruneOldFilesRecursively(dirPath, cutoffMs, checkOnly, stats, bucket, protectedNames = new Set()) {
  const st = safeLstat(dirPath);
  if (!st || st.isSymbolicLink() || !st.isDirectory()) return;

  for (const name of readdirSync(dirPath)) {
    if (protectedNames.has(name)) continue;
    const full = join(dirPath, name);
    const childSt = safeLstat(full);
    if (!childSt || childSt.isSymbolicLink()) continue;

    if (childSt.isDirectory()) {
      pruneOldFilesRecursively(full, cutoffMs, checkOnly, stats, bucket);
      const after = readdirSync(full);
      if (after.length === 0) {
        if (!checkOnly) rmSync(full, { recursive: true, force: true });
        stats.deletedEntries += 1;
        if (bucket) bucket.deletedEntries += 1;
      }
    } else if (childSt.isFile()) {
      if (childSt.mtimeMs < cutoffMs) {
        removePath(full, checkOnly, stats, bucket);
      } else {
        stats.keptFiles += 1;
        if (bucket) bucket.keptFiles += 1;
      }
    }
  }
}

function pruneDirByNewest(containerDir, cutoffMs, checkOnly, stats, bucket, skipNames = new Set()) {
  const st = safeLstat(containerDir);
  if (!st || st.isSymbolicLink() || !st.isDirectory()) return;

  for (const name of readdirSync(containerDir)) {
    if (skipNames.has(name)) continue;
    const full = join(containerDir, name);
    const childSt = safeLstat(full);
    if (!childSt || childSt.isSymbolicLink()) continue;

    const info = measureTree(full);
    if (info.files === 0 || info.newestMtimeMs < cutoffMs) {
      removePath(full, checkOnly, stats, bucket);
    } else {
      stats.keptFiles += info.files;
      if (bucket) bucket.keptFiles += info.files;
    }
  }
}

function atomicWriteText(filePath, content, prevRawBytes = null) {
  let finalContent = content;
  if (Number.isFinite(prevRawBytes)) {
    try {
      const diskRaw = readFileSync(filePath);
      if (diskRaw.length > prevRawBytes) {
        finalContent = `${finalContent}${diskRaw.subarray(prevRawBytes).toString("utf8")}`;
      }
    } catch {
      /* file removed concurrently */
    }
  }
  const tmpPath = join(dirname(filePath), `.${basename(filePath)}.prune.${process.pid}.tmp`);
  writeFileSync(tmpPath, finalContent, "utf8");
  renameSync(tmpPath, filePath);
}

const LOG_MAX_LINES = 500;

function pruneTimestampedLog(filePath, cutoffMs, mode, checkOnly) {
  const st = safeLstat(filePath);
  if (!st || st.isSymbolicLink() || !st.isFile()) {
    return { trimmedLines: 0, remainingLines: 0, freedBytes: 0 };
  }
  const rawBuf = readFileSync(filePath);
  const raw = rawBuf.toString("utf8");
  const lines = raw.split(/\r?\n/);
  const nonEmpty = [];
  let trimmedLines = 0;

  for (const line of lines) {
    if (!line.trim()) continue;
    let tsMs = NaN;
    if (mode === "guard-log") {
      const m = line.match(/^(\d{4}-\d{2}-\d{2}T\S+)/);
      if (m) tsMs = Date.parse(m[1]);
    } else if (mode === "friction-jsonl") {
      try {
        const obj = JSON.parse(line);
        const stamp = obj?.at || obj?.ts;
        if (stamp) tsMs = Date.parse(stamp);
      } catch {
        tsMs = NaN;
      }
    }
    if (Number.isFinite(tsMs) && tsMs < cutoffMs) {
      trimmedLines += 1;
    } else {
      nonEmpty.push(line);
    }
  }

  let kept = nonEmpty;
  if (kept.length > LOG_MAX_LINES) {
    trimmedLines += kept.length - LOG_MAX_LINES;
    kept = kept.slice(-LOG_MAX_LINES);
  }

  let freedBytes = 0;
  if (trimmedLines > 0) {
    const nextText = kept.length > 0 ? `${kept.join("\n")}\n` : "";
    freedBytes = Math.max(0, rawBuf.length - Buffer.byteLength(nextText, "utf8"));
    if (!checkOnly) {
      atomicWriteText(filePath, nextText, rawBuf.length);
    }
  }
  return { trimmedLines, remainingLines: kept.length, freedBytes };
}

function readPlanLifecycle(repoRoot, planDir) {
  const ovPath = join(planDir, "00-OVERVIEW.md");
  const out = { hasOverview: false, isActive: false, status: "unknown", legacyPins: [] };
  if (!existsSync(ovPath)) return out;
  out.hasOverview = true;
  try {
    const text = readFileSync(ovPath, "utf8");
    const m = text.match(/^```(?:json[ \t]+)?task-lifecycle[ \t]*\r?\n([\s\S]*?)^```[ \t]*\r?$/m);
    if (m) {
      const parsed = JSON.parse(m[1]);
      out.status = String(parsed.status || "unknown").toLowerCase();
      const archived = parsed.archived === true;
      const superseded = parsed.superseded_by !== null && parsed.superseded_by !== undefined;
      out.isActive = out.status === "active" && !archived && !superseded;
      if (Array.isArray(parsed.legacy_evidence)) {
        for (const ev of parsed.legacy_evidence) {
          if (typeof ev?.path === "string" && ev.path.trim()) {
            try {
              out.legacyPins.push(realpathSync(resolve(repoRoot, ev.path)));
            } catch {
              /* ignore missing pin */
            }
          }
        }
      }
      return out;
    }
    const statusMatch = text.match(/\b(?:status|trạng\s+thái)\s*:\s*(active|closed|completed|archived|paused|superseded)\b/i);
    if (statusMatch) {
      out.status = statusMatch[1].toLowerCase();
      out.isActive = out.status === "active";
    }
  } catch {
    /* keep conservative false on parse error? Better protect if unreadable */
  }
  return out;
}

function pruneUiEvidenceSlug(slugDir, isActivePlan, cutoffMs, checkOnly, stats, bucket) {
  const info = measureTree(slugDir);
  if (info.files === 0) {
    removePath(slugDir, checkOnly, stats, bucket);
    return;
  }
  if (!isActivePlan && info.newestMtimeMs < cutoffMs) {
    removePath(slugDir, checkOnly, stats, bucket);
    return;
  }
  const entries = readdirSync(slugDir);
  const runDirs = [];
  const afterDirs = [];
  for (const name of entries) {
    const sub = join(slugDir, name);
    const st = safeLstat(sub);
    if (!st || st.isSymbolicLink() || !st.isDirectory()) continue;
    const rMatch = name.match(/^r(\d+)$/);
    if (rMatch) runDirs.push({ name, full: sub, num: Number(rMatch[1]), info: measureTree(sub) });
    const afterMatch = name.match(/^after(\d*)$/);
    if (afterMatch) {
      afterDirs.push({
        name,
        full: sub,
        num: afterMatch[1] ? Number(afterMatch[1]) : 1,
        info: measureTree(sub),
      });
    }
  }
  runDirs.sort((a, b) => a.num - b.num);
  afterDirs.sort((a, b) => a.num - b.num);

  // Giữ vòng mới nhất (hoặc giữ hết với plan đang active chưa cũ), dọn các vòng nháp trung gian khi plan đã đóng.
  const obsoleteNames = new Set();
  if (!isActivePlan) {
    for (const r of runDirs.slice(0, -1)) obsoleteNames.add(r.name);
    for (const a of afterDirs.slice(0, -1)) obsoleteNames.add(a.name);
  }
  for (const name of entries) {
    const sub = join(slugDir, name);
    const st = safeLstat(sub);
    if (!st || st.isSymbolicLink()) continue;
    if (obsoleteNames.has(name)) {
      removePath(sub, checkOnly, stats, bucket);
    } else if (st.isDirectory()) {
      const subInfo = measureTree(sub);
      if (subInfo.files === 0 || (!isActivePlan && subInfo.newestMtimeMs < cutoffMs)) {
        removePath(sub, checkOnly, stats, bucket);
      } else {
        stats.keptFiles += subInfo.files;
        if (bucket) bucket.keptFiles += subInfo.files;
      }
    } else if (st.isFile()) {
      stats.keptFiles += 1;
      if (bucket) bucket.keptFiles += 1;
    }
  }
}

function hasTrackedFilesUnder(repoRoot, relDir) {
  try {
    const out = execFileSync("git", ["-C", repoRoot, "ls-files", relDir], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout: 5000,
    }).trim();
    return out.length > 0;
  } catch {
    // Fail-safe: nếu không kiểm tra được git thì xem như được theo dõi để không xóa nhầm.
    return true;
  }
}

function pruneSingleRoot(targetRoot, cutoffMs, checkOnly, isPrimaryRoot) {
  const stats = {
    root: targetRoot,
    deletedFiles: 0,
    deletedBytes: 0,
    deletedEntries: 0,
    keptFiles: 0,
    trimmedGuardLines: 0,
    remainingGuardLines: 0,
    trimmedFrictionLines: 0,
    remainingFrictionLines: 0,
    categories: {},
  };

  const bucket = (name) => {
    if (!stats.categories[name]) {
      stats.categories[name] = { deletedFiles: 0, deletedBytes: 0, deletedEntries: 0, keptFiles: 0 };
    }
    return stats.categories[name];
  };

  // 1. .agent/archive: bỏ hẳn kho lưu trữ cũ
  const archiveDir = join(targetRoot, ".agent", "archive");
  const archiveSt = safeLstat(archiveDir);
  if (archiveSt && !archiveSt.isSymbolicLink()) {
    removePath(archiveDir, checkOnly, stats, bucket("archive"));
  }

  // 2. .github: chỉ dọn khi hoàn toàn không được Git theo dõi
  const githubDir = join(targetRoot, ".github");
  const githubSt = safeLstat(githubDir);
  if (githubSt && !githubSt.isSymbolicLink() && githubSt.isDirectory() && !hasTrackedFilesUnder(targetRoot, ".github")) {
    pruneOldFilesRecursively(githubDir, cutoffMs, checkOnly, stats, bucket("github"));
    const remaining = readdirSync(githubDir);
    if (remaining.length === 0) {
      if (!checkOnly) rmSync(githubDir, { recursive: true, force: true });
      stats.deletedEntries += 1;
      bucket("github").deletedEntries += 1;
    }
  }

  // 3. .planning: BẢO VỆ TUYỆT ĐỐI `codebase` và `errors`; dọn phần còn lại quá hạn
  const planningDir = join(targetRoot, ".planning");
  const planningSt = safeLstat(planningDir);
  if (planningSt && !planningSt.isSymbolicLink() && planningSt.isDirectory()) {
    pruneDirByNewest(planningDir, cutoffMs, checkOnly, stats, bucket("planning"), new Set(["codebase", "errors"]));
  }

  // 4. .agent/planning/<slug>: BẢO VỆ TUYỆT ĐỐI kế hoạch đang `active`; chỉ dọn closed/superseded/không overview quá hạn
  const agentPlanningDir = join(targetRoot, ".agent", "planning");
  const activePlanSlugs = new Set();
  const keptLegacyPins = new Set();
  const prunedPlanDirs = new Set();
  const apSt = safeLstat(agentPlanningDir);
  if (apSt && !apSt.isSymbolicLink() && apSt.isDirectory()) {
    const apBucket = bucket("agent-planning");
    for (const slug of readdirSync(agentPlanningDir)) {
      const full = join(agentPlanningDir, slug);
      const childSt = safeLstat(full);
      if (!childSt || childSt.isSymbolicLink()) continue;
      if (childSt.isDirectory()) {
        const lc = readPlanLifecycle(targetRoot, full);
        const info = measureTree(full);
        if (lc.isActive) {
          activePlanSlugs.add(slug);
          for (const pin of lc.legacyPins) keptLegacyPins.add(pin);
          stats.keptFiles += info.files;
          apBucket.keptFiles += info.files;
        } else if (info.files === 0 || info.newestMtimeMs < cutoffMs) {
          removePath(full, checkOnly, stats, apBucket);
          prunedPlanDirs.add(resolve(full));
        } else {
          for (const pin of lc.legacyPins) keptLegacyPins.add(pin);
          stats.keptFiles += info.files;
          apBucket.keptFiles += info.files;
        }
      } else if (childSt.isFile()) {
        if (childSt.mtimeMs < cutoffMs) removePath(full, checkOnly, stats, apBucket);
        else {
          stats.keptFiles += 1;
          apBucket.keptFiles += 1;
        }
      }
    }
  }

  // 5. .agent/artifacts
  const artifactsDir = join(targetRoot, ".agent", "artifacts");
  pruneDirByNewest(artifactsDir, cutoffMs, checkOnly, stats, bucket("artifacts"));

  // 6. .agent/task-manifests: bảo vệ manifest được ghim hoặc thuộc kế hoạch còn sống; dọn manifest mồ côi/đã đóng quá hạn
  const manifestsDir = join(targetRoot, ".agent", "task-manifests");
  const mfSt = safeLstat(manifestsDir);
  if (mfSt && !mfSt.isSymbolicLink() && mfSt.isDirectory()) {
    const mfBucket = bucket("task-manifests");
    for (const name of readdirSync(manifestsDir)) {
      const full = join(manifestsDir, name);
      const childSt = safeLstat(full);
      if (!childSt || childSt.isSymbolicLink()) continue;
      if (!childSt.isFile()) continue;
      let resolvedMf = null;
      try {
        resolvedMf = realpathSync(full);
      } catch {
        resolvedMf = resolve(full);
      }
      if (keptLegacyPins.has(resolvedMf)) {
        stats.keptFiles += 1;
        mfBucket.keptFiles += 1;
        continue;
      }
      let belongsToActive = false;
      let contractMissingOrPruned = false;
      try {
        const mf = JSON.parse(readFileSync(full, "utf8"));
        if (mf?.contract_ref) {
          const contractPath = resolve(targetRoot, mf.contract_ref);
          const planDir = dirname(contractPath);
          if (prunedPlanDirs.has(planDir) || !existsSync(contractPath)) {
            contractMissingOrPruned = true;
          } else {
            belongsToActive = readPlanLifecycle(targetRoot, planDir).isActive;
          }
        } else {
          contractMissingOrPruned = true;
        }
      } catch {
        contractMissingOrPruned = childSt.mtimeMs < cutoffMs;
      }
      if (!belongsToActive && (contractMissingOrPruned || childSt.mtimeMs < cutoffMs)) {
        removePath(full, checkOnly, stats, mfBucket);
      } else {
        stats.keptFiles += 1;
        mfBucket.keptFiles += 1;
      }
    }
  }

  // 7. .agent/reports (KHÔNG BAO GIỜ chạm ci-parity/ — giao quyền dọn duy nhất cho ci-parity.sh)
  const reportsDir = join(targetRoot, ".agent", "reports");
  const reportsSt = safeLstat(reportsDir);
  if (reportsSt && !reportsSt.isSymbolicLink() && reportsSt.isDirectory()) {
    const repBucket = bucket("reports");
    const guardLog = join(reportsDir, "boundary-guard.log");
    const frictionLog = join(reportsDir, "agent-friction.jsonl");

    const guardTrim = pruneTimestampedLog(guardLog, cutoffMs, "guard-log", checkOnly);
    const frictionTrim = pruneTimestampedLog(frictionLog, cutoffMs, "friction-jsonl", checkOnly);
    if (isPrimaryRoot) {
      stats.trimmedGuardLines = guardTrim.trimmedLines;
      stats.remainingGuardLines = guardTrim.remainingLines;
      stats.trimmedFrictionLines = frictionTrim.trimmedLines;
      stats.remainingFrictionLines = frictionTrim.remainingLines;
    }
    stats.deletedBytes += guardTrim.freedBytes + frictionTrim.freedBytes;
    repBucket.deletedBytes += guardTrim.freedBytes + frictionTrim.freedBytes;

    const uiEvidenceDir = join(reportsDir, "ui-evidence");
    const uiSt = safeLstat(uiEvidenceDir);
    if (uiSt && !uiSt.isSymbolicLink() && uiSt.isDirectory()) {
      for (const slug of readdirSync(uiEvidenceDir)) {
        const slugDir = join(uiEvidenceDir, slug);
        const sSt = safeLstat(slugDir);
        if (!sSt || sSt.isSymbolicLink()) continue;
        if (sSt.isDirectory()) {
          pruneUiEvidenceSlug(slugDir, activePlanSlugs.has(slug), cutoffMs, checkOnly, stats, repBucket);
        } else if (sSt.isFile() && sSt.mtimeMs < cutoffMs) {
          removePath(slugDir, checkOnly, stats, repBucket);
        }
      }
    }

    pruneDirByNewest(
      reportsDir,
      cutoffMs,
      checkOnly,
      stats,
      repBucket,
      new Set(["boundary-guard.log", "agent-friction.jsonl", "ci-parity", "ui-evidence"])
    );
  }

  // 8. .agent/scratch: BẢO VỆ CỨNG `.runtime` và `build-speed-upgrade`; chỉ dọn workflow-state/mr-compile-gate quá hạn trong `.runtime`
  const scratchDir = join(targetRoot, ".agent", "scratch");
  pruneOldFilesRecursively(
    scratchDir,
    cutoffMs,
    checkOnly,
    stats,
    bucket("scratch"),
    new Set([".runtime", "build-speed-upgrade"])
  );
  for (const rtSub of ["workflow-state", "mr-compile-gate"]) {
    const rtDir = join(scratchDir, ".runtime", rtSub);
    pruneOldFilesRecursively(rtDir, cutoffMs, checkOnly, stats, bucket("runtime-temp"));
  }

  return stats;
}

function discoverTreehouseWorktrees(primaryRoot) {
  const base = join(homedir(), ".treehouse");
  if (!existsSync(base)) return [];

  const found = new Set();
  const skipWalk = new Set([".git", "node_modules", ".agent", ".planning", "backend", "frontend", ".omp", ".agents", ".claude"]);

  function walk(dir, depth) {
    if (depth > 6) return;
    const st = safeLstat(dir);
    if (!st || st.isSymbolicLink() || !st.isDirectory()) return;

    const dotAgent = safeLstat(join(dir, ".agent"));
    const dotPlanning = safeLstat(join(dir, ".planning"));
    if ((dotAgent && !dotAgent.isSymbolicLink() && dotAgent.isDirectory()) ||
        (dotPlanning && !dotPlanning.isSymbolicLink() && dotPlanning.isDirectory())) {
      const resolved = resolve(dir);
      if (resolved !== resolve(primaryRoot)) {
        found.add(resolved);
      }
      return;
    }

    for (const name of readdirSync(dir)) {
      if (skipWalk.has(name)) continue;
      if (name.startsWith("harness-shared-backup.") || name.startsWith("harness-sync-backup.")) continue;
      walk(join(dir, name), depth + 1);
    }
  }

  walk(base, 0);
  return [...found].sort();
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const cutoffMs = Date.now() - opts.days * MS_PER_DAY;
  const targets = [opts.root];
  if (opts.includeTreehouse) {
    targets.push(...discoverTreehouseWorktrees(opts.root));
  }

  const perRoot = targets.map((t, idx) => pruneSingleRoot(t, cutoffMs, opts.checkOnly, idx === 0));
  const summary = {
    ok: true,
    mode: opts.checkOnly ? "check" : "apply",
    days: opts.days,
    totalDeletedFiles: perRoot.reduce((acc, r) => acc + r.deletedFiles, 0),
    totalDeletedBytes: perRoot.reduce((acc, r) => acc + r.deletedBytes, 0),
    totalDeletedEntries: perRoot.reduce((acc, r) => acc + r.deletedEntries, 0),
    totalKeptFiles: perRoot.reduce((acc, r) => acc + r.keptFiles, 0),
    trimmedGuardLines: perRoot[0]?.trimmedGuardLines || 0,
    remainingGuardLines: perRoot[0]?.remainingGuardLines || 0,
    trimmedFrictionLines: perRoot[0]?.trimmedFrictionLines || 0,
    remainingFrictionLines: perRoot[0]?.remainingFrictionLines || 0,
    roots: perRoot,
  };

  if (opts.json) {
    console.log(JSON.stringify(summary, null, 2));
    return;
  }

  console.log(
    `=== Dọn trạng thái & tài liệu quá ${opts.days} ngày (${opts.checkOnly ? "KIỂM TRA" : "ĐÃ DỌN"}) ===`
  );
  for (const r of perRoot) {
    const mb = (r.deletedBytes / (1024 * 1024)).toFixed(2);
    console.log(
      `- ${r.root}: xóa ${r.deletedFiles} tệp (${mb} MB, ${r.deletedEntries} mục) | giữ ${r.keptFiles} tệp`
    );
    if (r.trimmedGuardLines > 0 || r.trimmedFrictionLines > 0) {
      console.log(
        `  log cắt >${opts.days} ngày: guard -${r.trimmedGuardLines} dòng (còn ${r.remainingGuardLines}), friction -${r.trimmedFrictionLines} dòng (còn ${r.remainingFrictionLines})`
      );
    }
  }
}

try {
  main();
} catch (err) {
  console.error(`✖ ${err instanceof Error ? err.message : String(err)}`);
  process.exit(1);
}

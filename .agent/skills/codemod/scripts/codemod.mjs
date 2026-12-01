#!/usr/bin/env node
/**
 * Cogain AST Codemod Runner (0 dependency ngoài, dry-run mặc định, fail-closed khi --apply).
 *
 * Dùng:
 *   node .agent/skills/codemod/scripts/codemod.mjs list [--json]
 *   node .agent/skills/codemod/scripts/codemod.mjs preview --transform <id> --paths <p1,p2> [--root <dir>] [--mapping <file>] [--diff] [--json]
 *   node .agent/skills/codemod/scripts/codemod.mjs apply   --transform <id> --paths <p1,p2> [--root <dir>] [--mapping <file>] [--json]
 */

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  lstatSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { tryRunRustFast } from "../../../scripts/lib/rust-fast-runner.mjs";
import { evaluateBoundaryChecks } from "../../../scripts/agent-boundary-guard.mjs";
import { applyTextEdits, loadTypeScriptForTarget, transform as queryInitialLoading } from "./transforms/query-initial-loading.mjs";
import { transform as zodGuid } from "./transforms/zod-guid.mjs";
import { transform as lucideNamedImport } from "./transforms/lucide-named-import.mjs";
import { transform as routeSearchOptional } from "./transforms/route-search-optional.mjs";
import { transform as applySortkeyMapping } from "./transforms/apply-sortkey-mapping.mjs";

const SCHEMA_VERSION = 1;
const HERE = dirname(fileURLToPath(import.meta.url));

const TRANSFORMS = new Map([
  [queryInitialLoading.id, queryInitialLoading],
  [zodGuid.id, zodGuid],
  [lucideNamedImport.id, lucideNamedImport],
  [routeSearchOptional.id, routeSearchOptional],
  [applySortkeyMapping.id, applySortkeyMapping],
]);

const EXIT = {
  OK: 0,
  FAIL: 1,
  POLICY_DENY: 2,
  DEGRADED: 3,
  INVALID_ARGS: 4,
  STALE: 5,
};

function printHelp() {
  console.log(`Cogain AST Codemod Runner (dry-run mặc định, span-based TextChange)

Cách dùng:
  node .agent/skills/codemod/scripts/codemod.mjs list [--json]
  node .agent/skills/codemod/scripts/codemod.mjs preview --transform <id> --paths <p1,p2> [options]
  node .agent/skills/codemod/scripts/codemod.mjs apply   --transform <id> --paths <p1,p2> [options]

Tùy chọn:
  --transform <id>   Tên transform (xem 'list')
  --paths <csv>      Danh sách tệp/thư mục mục tiêu (bắt buộc cho preview/apply)
  --root <dir>       Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --mapping <file>   JSON phê duyệt mục tiêu & sha256 ({ schema_version: 1, entries: [...] })
  --diff             In unified diff khi preview
  --json             Xuất đúng 1 JSON document ra stdout
  -h, --help         Hiển thị trợ giúp và thoát 0

Exit codes: 0 ok/preview | 1 error | 2 policy/guard denied | 3 missing ts/prereq | 4 invalid args | 5 stale source/mapping`);
}

function sha256(text) {
  return createHash("sha256").update(text, "utf8").digest("hex");
}

function resolveTargetRoot(explicitRoot) {
  if (explicitRoot) {
    const abs = resolve(process.cwd(), explicitRoot);
    if (!existsSync(abs)) {
      return { error: `Thư mục --root không tồn tại: ${explicitRoot}`, code: EXIT.INVALID_ARGS };
    }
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
    /* fallback to cwd */
  }
  return { root: realpathSync(process.cwd()) };
}

function parseCliArgs(argv) {
  if (argv.includes("--help") || argv.includes("-h")) {
    return { help: true };
  }
  const command = argv[0];
  if (!command || !["list", "preview", "apply"].includes(command)) {
    return {
      error: `Lệnh không hợp lệ '${command || ""}'. Cần: list | preview | apply`,
      code: EXIT.INVALID_ARGS,
    };
  }
  const opts = {
    command,
    transform: null,
    paths: [],
    root: null,
    mapping: null,
    diff: false,
    json: false,
  };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--diff") opts.diff = true;
    else if (arg === "--transform" && argv[i + 1] && !argv[i + 1].startsWith("-")) {
      opts.transform = argv[++i];
    } else if (arg === "--paths" && argv[i + 1] && !argv[i + 1].startsWith("-")) {
      opts.paths.push(
        ...argv[++i]
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      );
    } else if (arg === "--root" && argv[i + 1] && !argv[i + 1].startsWith("-")) {
      opts.root = argv[++i];
    } else if (arg === "--mapping" && argv[i + 1] && !argv[i + 1].startsWith("-")) {
      opts.mapping = argv[++i];
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }
  if (command !== "list") {
    if (!opts.transform) {
      return { error: "Thiếu --transform <id>.", code: EXIT.INVALID_ARGS };
    }
    if (!TRANSFORMS.has(opts.transform)) {
      return { error: `Không tìm thấy transform '${opts.transform}'.`, code: EXIT.INVALID_ARGS };
    }
    if (opts.paths.length === 0) {
      return { error: "Bắt buộc truyền --paths <p1,p2,...> tường minh.", code: EXIT.INVALID_ARGS };
    }
  }
  return { opts };
}

function isInside(baseReal, candidateReal) {
  return candidateReal === baseReal || candidateReal.startsWith(`${baseReal}/`);
}

function toPosixRel(baseReal, targetPath) {
  return relative(baseReal, targetPath).replace(/\\/g, "/");
}

function isExcludedSegmentOrFile(relPath) {
  const parts = relPath.split("/");
  if (parts.some((p) => p === "node_modules" || p === "dist" || p === "bin" || p === "obj" || p === ".git")) {
    return true;
  }
  const base = parts[parts.length - 1];
  if (base === "routeTree.gen.ts" || base === "CHANGELOG.md" || relPath === ".agent/SKILLS.md") {
    return true;
  }
  if (
    relPath.startsWith("backend/tests/") ||
    relPath.includes("/__tests__/") ||
    /\.(?:test|spec)\.(?:ts|tsx|js|jsx|mjs)$/.test(base) ||
    relPath.includes("/Migrations/")
  ) {
    return true;
  }
  return false;
}

function collectScopedFiles(targetRoot, rawPaths, extensions) {
  const files = [];
  const seen = new Set();
  const scopeErrors = [];

  function walkDir(dirAbs) {
    let entries;
    try {
      entries = readdirSync(dirAbs, { withFileTypes: true });
    } catch (err) {
      scopeErrors.push({ path: dirAbs, reason: `read_dir_failed: ${err.message}`, code: EXIT.FAIL });
      return;
    }
    for (const entry of entries) {
      const childAbs = join(dirAbs, entry.name);
      let lstat;
      try {
        lstat = lstatSync(childAbs);
      } catch {
        continue;
      }
      if (lstat.isSymbolicLink()) {
        let real;
        try {
          real = realpathSync(childAbs);
        } catch {
          scopeErrors.push({ path: childAbs, reason: "broken_symlink", code: EXIT.POLICY_DENY });
          continue;
        }
        if (!isInside(targetRoot, real)) {
          scopeErrors.push({ path: childAbs, reason: "symlink_escape_outside_root", code: EXIT.POLICY_DENY });
          continue;
        }
      }
      if (entry.isDirectory()) {
        if (["node_modules", "dist", "bin", "obj", ".git"].includes(entry.name)) continue;
        walkDir(childAbs);
      } else if (entry.isFile()) {
        if (!extensions.some((ext) => entry.name.endsWith(ext))) continue;
        const real = realpathSync(childAbs);
        if (!isInside(targetRoot, real)) {
          scopeErrors.push({ path: childAbs, reason: "real_path_outside_root", code: EXIT.POLICY_DENY });
          continue;
        }
        const rel = toPosixRel(targetRoot, real);
        if (isExcludedSegmentOrFile(rel) || seen.has(real)) continue;
        seen.add(real);
        files.push({ abs: real, rel });
      }
    }
  }

  for (const raw of rawPaths) {
    const resolved = isAbsolute(raw) ? resolve(raw) : resolve(targetRoot, raw);
    if (!isInside(targetRoot, resolved)) {
      scopeErrors.push({ path: raw, reason: "path_outside_target_root", code: EXIT.POLICY_DENY });
      continue;
    }
    if (!existsSync(resolved)) {
      scopeErrors.push({ path: raw, reason: "path_not_found", code: EXIT.INVALID_ARGS });
      continue;
    }
    const lstat = lstatSync(resolved);
    const real = realpathSync(resolved);
    if (lstat.isSymbolicLink() && !isInside(targetRoot, real)) {
      scopeErrors.push({ path: raw, reason: "symlink_escape_outside_root", code: EXIT.POLICY_DENY });
      continue;
    }
    if (!isInside(targetRoot, real)) {
      scopeErrors.push({ path: raw, reason: "path_outside_target_root", code: EXIT.POLICY_DENY });
      continue;
    }
    const st = lstatSync(real);
    if (st.isDirectory()) {
      walkDir(real);
    } else if (st.isFile()) {
      const rel = toPosixRel(targetRoot, real);
      if (isExcludedSegmentOrFile(rel)) {
        scopeErrors.push({ path: rel, reason: "excluded_protected_or_test_path", code: EXIT.POLICY_DENY });
        continue;
      }
      if (!extensions.some((ext) => real.endsWith(ext))) continue;
      if (!seen.has(real)) {
        seen.add(real);
        files.push({ abs: real, rel });
      }
    }
  }

  files.sort((a, b) => a.rel.localeCompare(b.rel));
  return { files, scopeErrors };
}

function buildUnifiedDiff(relPath, beforeText, afterText) {
  const beforeLines = beforeText.split(/\r?\n/);
  const afterLines = afterText.split(/\r?\n/);
  const out = [`--- a/${relPath}`, `+++ b/${relPath}`];
  let i = 0;
  while (i < Math.max(beforeLines.length, afterLines.length)) {
    if (beforeLines[i] === afterLines[i]) {
      i += 1;
      continue;
    }
    const ctxStart = Math.max(0, i - 2);
    let end = i;
    while (end < Math.max(beforeLines.length, afterLines.length) && beforeLines[end] !== afterLines[end]) {
      end += 1;
    }
    const ctxEnd = Math.min(Math.max(beforeLines.length, afterLines.length), end + 2);
    out.push(`@@ -${ctxStart + 1},${ctxEnd - ctxStart} +${ctxStart + 1},${ctxEnd - ctxStart} @@`);
    for (let k = ctxStart; k < ctxEnd; k += 1) {
      if (beforeLines[k] === afterLines[k]) {
        if (beforeLines[k] !== undefined) out.push(` ${beforeLines[k]}`);
      } else {
        if (beforeLines[k] !== undefined) out.push(`-${beforeLines[k]}`);
        if (afterLines[k] !== undefined) out.push(`+${afterLines[k]}`);
      }
    }
    i = ctxEnd;
  }
  return out.join("\n");
}

function loadStrictRegistry(targetRoot) {
  const regPath = join(targetRoot, ".agent", "contracts", "agent-registry.json");
  if (!existsSync(regPath)) {
    return { error: `Fail-closed: thiếu ${regPath}` };
  }
  try {
    const data = JSON.parse(readFileSync(regPath, "utf8"));
    if (!data || !Array.isArray(data.protected_config_paths) || !data.enforcement?.rules) {
      return { error: "Fail-closed: agent-registry.json sai cấu trúc" };
    }
    return { data };
  } catch (err) {
    return { error: `Fail-closed: không đọc được agent-registry.json (${err.message})` };
  }
}

function loadMappingFile(mappingPath, targetRoot) {
  const abs = isAbsolute(mappingPath) ? resolve(mappingPath) : resolve(targetRoot, mappingPath);
  if (!existsSync(abs)) {
    return { error: `Không tìm thấy tệp --mapping: ${mappingPath}`, code: EXIT.INVALID_ARGS };
  }
  try {
    const raw = JSON.parse(readFileSync(abs, "utf8"));
    if (!raw || raw.schema_version !== 1 || !Array.isArray(raw.entries)) {
      return { error: "Tệp --mapping phải có { schema_version: 1, entries: [...] }", code: EXIT.INVALID_ARGS };
    }
    const byFile = new Map();
    for (const entry of raw.entries) {
      if (!entry || typeof entry.file !== "string") continue;
      byFile.set(entry.file.replace(/\\/g, "/"), entry);
    }
    return { byFile };
  } catch (err) {
    return { error: `Lỗi đọc --mapping: ${err.message}`, code: EXIT.INVALID_ARGS };
  }
}

function emitOutput(opts, payload, diffs, exitCode) {
  if (opts?.json) {
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
  } else {
    if (payload.error) {
      process.stderr.write(`✖ ${payload.error}\n`);
    } else {
      console.log(
        `[${payload.status}] transform=${payload.scope?.transform || "-"} files=${payload.scope?.files_scanned ?? 0} changes=${payload.changes.length} skipped=${payload.skipped.length}`,
      );
      for (const c of payload.changes) {
        console.log(`  ${c.file}: ${c.edits_count} edit(s)${c.applied ? " [APPLIED]" : " [PREVIEW]"}`);
      }
      for (const s of payload.skipped) {
        console.log(`  [skip] ${s.file}:${s.line ?? "-"} (${s.reason})`);
      }
      if (opts?.diff && diffs.length > 0) {
        console.log("\n" + diffs.join("\n\n"));
      }
    }
  }
  process.exit(exitCode);
}

function main() {
  tryRunRustFast("codemod", process.argv.slice(2));
  const parsed = parseCliArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(EXIT.OK);
  }
  if (parsed.error) {
    const wantsJson = process.argv.includes("--json");
    emitOutput(
      { json: wantsJson },
      {
        schema_version: SCHEMA_VERSION,
        status: "invalid_args",
        error: parsed.error,
        scope: {},
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "not_run" },
      },
      [],
      parsed.code,
    );
  }

  const { opts } = parsed;
  if (opts.command === "list") {
    const items = [...TRANSFORMS.values()].map((t) => ({
      id: t.id,
      extensions: t.extensions,
      description: t.description,
    }));
    if (opts.json) {
      process.stdout.write(
        `${JSON.stringify(
          {
            schema_version: SCHEMA_VERSION,
            status: "ok",
            scope: { mode: "list" },
            findings: items,
            changes: [],
            skipped: [],
            verification: { status: "not_applicable" },
          },
          null,
          2,
        )}\n`,
      );
    } else {
      for (const item of items) {
        console.log(`${item.id} (${item.extensions.join(", ")}): ${item.description}`);
      }
    }
    process.exit(EXIT.OK);
  }

  const rootRes = resolveTargetRoot(opts.root);
  if (rootRes.error) {
    emitOutput(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: "invalid_args",
        error: rootRes.error,
        scope: {},
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "not_run" },
      },
      [],
      rootRes.code,
    );
  }
  const targetRoot = rootRes.root;
  const transform = TRANSFORMS.get(opts.transform);
  const { files, scopeErrors } = collectScopedFiles(targetRoot, opts.paths, transform.extensions);
  if (scopeErrors.length > 0) {
    const denyErr = scopeErrors.find((e) => e.code === EXIT.POLICY_DENY) || scopeErrors[0];
    emitOutput(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: denyErr.code === EXIT.POLICY_DENY ? "blocked" : "failed",
        error: `${denyErr.reason}: ${denyErr.path}`,
        scope: { target_root: targetRoot, transform: transform.id, paths: opts.paths },
        findings: [],
        changes: [],
        skipped: scopeErrors,
        verification: { status: "not_run" },
      },
      [],
      denyErr.code,
    );
  }

  let mappingByFile = null;
  if (opts.mapping) {
    const mRes = loadMappingFile(opts.mapping, targetRoot);
    if (mRes.error) {
      emitOutput(
        opts,
        {
          schema_version: SCHEMA_VERSION,
          status: "invalid_args",
          error: mRes.error,
          scope: { target_root: targetRoot, transform: transform.id },
          findings: [],
          changes: [],
          skipped: [],
          verification: { status: "not_run" },
        },
        [],
        mRes.code,
      );
    }
    mappingByFile = mRes.byFile;
  }

  // Lazy-load TypeScript từ workspace đích (hoặc repo chứa tool nếu target là /tmp fixture)
  const ts =
    loadTypeScriptForTarget(targetRoot, files.map((f) => f.abs)) ||
    loadTypeScriptForTarget(resolve(HERE, "..", "..", "..", ".."), []);
  if (!ts) {
    emitOutput(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: "degraded",
        error: "Không nạp được gói 'typescript' từ workspace frontend.",
        scope: { target_root: targetRoot, transform: transform.id, files_scanned: files.length },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "blocked" },
      },
      [],
      EXIT.DEGRADED,
    );
  }

  // Fail-closed: kiểm tra registry tồn tại và đọc được nếu --apply
  if (opts.command === "apply") {
    const regCheck = loadStrictRegistry(targetRoot);
    if (regCheck.error) {
      emitOutput(
        opts,
        {
          schema_version: SCHEMA_VERSION,
          status: "blocked",
          error: regCheck.error,
          scope: { target_root: targetRoot, transform: transform.id },
          findings: [],
          changes: [],
          skipped: [],
          verification: { status: "blocked" },
        },
        [],
        EXIT.POLICY_DENY,
      );
    }
  }

  const allFindings = [];
  const allSkipped = [];
  const plannedWrites = [];
  const diffs = [];

  for (const file of files) {
    const sourceText = readFileSync(file.abs, "utf8");
    const sourceHash = sha256(sourceText);

    let mappingEntry = null;
    if (mappingByFile) {
      mappingEntry = mappingByFile.get(file.rel);
      if (!mappingEntry || mappingEntry.allow === false) {
        allSkipped.push({ file: file.rel, line: 1, reason: "excluded_by_mapping" });
        continue;
      }
      if (mappingEntry.sha256 && mappingEntry.sha256 !== sourceHash) {
        emitOutput(
          opts,
          {
            schema_version: SCHEMA_VERSION,
            status: "stale",
            error: `Source hash lệch --mapping tại ${file.rel} (expected ${mappingEntry.sha256}, actual ${sourceHash})`,
            scope: { target_root: targetRoot, transform: transform.id, files_scanned: files.length },
            findings: allFindings,
            changes: [],
            skipped: allSkipped,
            verification: { status: "stale" },
          },
          [],
          EXIT.STALE,
        );
      }
    }

    const res = transform.plan({ ts, filePath: file.abs, relPath: file.rel, sourceText, mappingEntry });
    allFindings.push(...res.findings);
    allSkipped.push(...res.skipped);
    if (res.edits.length === 0) continue;

    const nextText = applyTextEdits(sourceText, res.edits);
    if (!transform.verifySyntax({ ts, filePath: file.abs, nextText })) {
      allSkipped.push({ file: file.rel, line: 1, reason: "post_transform_syntax_error" });
      continue;
    }

    // Kiểm tra idempotency trong RAM: T(T(source)) === T(source)
    const secondPass = transform.plan({ ts, filePath: file.abs, relPath: file.rel, sourceText: nextText, mappingEntry });
    if (secondPass.edits.length > 0) {
      allSkipped.push({ file: file.rel, line: 1, reason: "non_idempotent_transform" });
      continue;
    }

    // Kiểm tra boundary-guard trong RAM trước cả khi apply (sandbox: true chỉ để không ghi audit trace khi chạy test; root = targetRoot)
    const guardDeny = evaluateBoundaryChecks(
      [{ tool_name: "Write", tool_input: { file_path: file.abs, new_content: nextText } }],
      { root: targetRoot, sandbox: false },
    );
    if (guardDeny) {
      if (opts.command === "apply") {
        emitOutput(
          opts,
          {
            schema_version: SCHEMA_VERSION,
            status: "blocked",
            error: guardDeny,
            scope: { target_root: targetRoot, transform: transform.id, files_scanned: files.length },
            findings: allFindings,
            changes: [],
            skipped: allSkipped,
            verification: { status: "blocked" },
          },
          [],
          EXIT.POLICY_DENY,
        );
      }
      allSkipped.push({ file: file.rel, line: 1, reason: `boundary_guard_preview_deny: ${guardDeny}` });
      continue;
    }

    const diffText = buildUnifiedDiff(file.rel, sourceText, nextText);
    if (opts.diff) diffs.push(diffText);
    plannedWrites.push({
      abs: file.abs,
      rel: file.rel,
      beforeHash: sourceHash,
      afterHash: sha256(nextText),
      editsCount: res.edits.length,
      nextText,
      diff: diffText,
    });
  }

  const changes = [];
  if (opts.command === "apply") {
    for (const item of plannedWrites) {
      const tmp = join(dirname(item.abs), `.codemod-${process.pid}-${Date.now()}.tmp`);
      try {
        const prevMode = statSync(item.abs).mode & 0o777;
        writeFileSync(tmp, item.nextText, "utf8");
        chmodSync(tmp, prevMode);
        renameSync(tmp, item.abs);
        changes.push({
          file: item.rel,
          edits_count: item.editsCount,
          before_sha256: item.beforeHash,
          after_sha256: item.afterHash,
          applied: true,
        });
      } catch (err) {
        try {
          if (existsSync(tmp)) unlinkSync(tmp);
        } catch {
          /* ignore */
        }
        emitOutput(
          opts,
          {
            schema_version: SCHEMA_VERSION,
            status: "failed",
            error: `Ghi tệp thất bại tại ${item.rel}: ${err.message}`,
            scope: { target_root: targetRoot, transform: transform.id, files_scanned: files.length },
            findings: allFindings,
            changes,
            skipped: allSkipped,
            verification: { status: "partial_failure" },
          },
          diffs,
          EXIT.FAIL,
        );
      }
    }
  } else {
    for (const item of plannedWrites) {
      changes.push({
        file: item.rel,
        edits_count: item.editsCount,
        before_sha256: item.beforeHash,
        after_sha256: item.afterHash,
        applied: false,
        diff: item.diff,
      });
    }
  }

  emitOutput(
    opts,
    {
      schema_version: SCHEMA_VERSION,
      status: opts.command === "apply" ? "applied" : "planned",
      scope: {
        target_root: targetRoot,
        transform: transform.id,
        paths: opts.paths,
        files_scanned: files.length,
        ts_version: ts.version,
      },
      findings: allFindings,
      changes,
      skipped: allSkipped,
      verification:
        opts.command === "apply"
          ? {
              status: "applied_not_verified",
              note: "Đã kiểm syntax + idempotency + boundary-guard; build/typecheck vẫn là ON-DEMAND ONLY theo AI_RULES.md §2.",
            }
          : { status: "preview_only" },
    },
    diffs,
    EXIT.OK,
  );
}

main();

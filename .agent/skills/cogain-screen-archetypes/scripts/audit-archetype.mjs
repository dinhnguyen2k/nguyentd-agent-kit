#!/usr/bin/env node
/**
 * Cogain Screen Archetype Exemplar & Static Invariant Auditor CLI (chỉ đọc).
 *
 * Dùng:
 *   node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs list [--json]
 *   node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs info --archetype crud-list [--json]
 *   node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs audit --paths frontend/bizdoc/src/routes/_app/foo/ [--json]
 */

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { isAbsolute, join, relative, resolve } from "node:path";
import { tryRunRustFast } from "../../../scripts/lib/rust-fast-runner.mjs";

const SCHEMA_VERSION = 1;
const EXIT = { OK: 0, FAIL: 1, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain Screen Archetype & Invariant Auditor CLI (chỉ đọc)

Cách dùng:
  node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs list [--json]
  node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs info --archetype <name> [--json]
  node .agent/skills/cogain-screen-archetypes/scripts/audit-archetype.mjs audit --paths <p1,p2> [--root <dir>] [--json]

Options:
  --archetype <name>  crud-list | document-child-sync-form | payroll-period-report | hr-confirm
  --paths <csv>       Danh sách tệp/thư mục cần rà 5 bất biến Cogain
  --root <dir>        Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json              Xuất đúng 1 JSON document ra stdout
  -h, --help          Hiển thị trợ giúp và thoát 0`);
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
  if (!command || !["list", "info", "audit"].includes(command)) {
    return { error: `Subcommand không hợp lệ '${command || ""}'. Cần: list | info | audit`, code: EXIT.INVALID_ARGS };
  }
  const opts = { command, archetype: null, paths: [], root: null, json: false };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--archetype" && argv[i + 1]) opts.archetype = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else if (arg === "--paths" && argv[i + 1]) {
      opts.paths.push(...argv[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }
  if (command === "info" && !opts.archetype) return { error: "Thiếu --archetype <name>.", code: EXIT.INVALID_ARGS };
  if (command === "audit" && opts.paths.length === 0) return { error: "Thiếu --paths <p1,p2>.", code: EXIT.INVALID_ARGS };
  return { opts };
}

function collectFiles(targetRoot, rawPaths) {
  const files = [];
  const walk = (p) => {
    for (const e of readdirSync(p, { withFileTypes: true })) {
      if (["node_modules", "dist", "bin", "obj", ".git"].includes(e.name)) continue;
      const full = join(p, e.name);
      if (e.isDirectory()) walk(full);
      else if (e.isFile() && /\.(?:ts|tsx|cs)$/.test(e.name)) files.push(full);
    }
  };
  for (const raw of rawPaths) {
    const abs = isAbsolute(raw) ? resolve(raw) : resolve(targetRoot, raw);
    if (!existsSync(abs)) continue;
    if (statSync(abs).isDirectory()) walk(abs);
    else files.push(abs);
  }
  return files.sort();
}

function auditFileInvariants(rel, text) {
  const findings = [];
  if (/\.(?:ts|tsx)$/.test(rel)) {
    if (/(?:CreatorSelector|useRefDocSelector)/.test(text) && (!text.includes("createdById") || !text.includes("createdOrganizationId"))) {
      findings.push({
        file: rel,
        rule: "creator-signature-parity",
        severity: "major",
        message: "Dùng CreatorSelector/useRefDocSelector nhưng thiếu createdById hoặc createdOrganizationId.",
      });
    }
    if (/CustomTable/.test(text) && /id\s*:\s*['"]actions['"]/.test(text) && !/rowActions\s*=/.test(text)) {
      findings.push({
        file: rel,
        rule: "crud-row-actions",
        severity: "minor",
        message: "CustomTable đang dựng cột id: 'actions' thủ công thay vì prop rowActions.",
      });
    }
    if (/CustomTable|ReportDetailTable/.test(text) && /loading=\{[^}]*\.isFetching/.test(text)) {
      findings.push({
        file: rel,
        rule: "table-loading-uses-isfetching",
        severity: "major",
        message: "Truyền .isFetching vào prop loading (nên tách loading={q.isLoading} fetching={q.isFetching} hoặc dùng skill:codemod).",
      });
    }
    if (/ResizableWrapTable/.test(text) && /\.replace\s*\(\s*[a-zA-Z0-9_]+/.test(text) && !/\.replace\s*\(\s*\[\s*\]\s*\)/.test(text)) {
      findings.push({
        file: rel,
        rule: "field-array-replace-warning",
        severity: "minor",
        message: "Phát hiện replace(...) gần ResizableWrapTable; dùng insert/remove cho thao tác hàng để giữ field.id.",
      });
    }
  } else if (rel.endsWith(".cs")) {
    if (/HrConfirmedDate\s*=/.test(text) && !/EWorkItemStatus\.Closed/.test(text)) {
      findings.push({
        file: rel,
        rule: "hr-confirm-closed-guard",
        severity: "blocker",
        message: "Gán HrConfirmedDate nhưng thiếu kiểm tra EWorkItemStatus.Closed.",
      });
    }
    if (/PayrollReport/i.test(rel) && /Service\.cs$/.test(rel) && !/GetClosedWorkItemIdsAsync|TryResolvePayrollPeriod/.test(text)) {
      findings.push({
        file: rel,
        rule: "payroll-period-helper",
        severity: "major",
        message: "PayrollReportService chưa tham chiếu PayrollReportQueryHelper (TryResolvePayrollPeriod / GetClosedWorkItemIdsAsync).",
      });
    }
  }
  return findings;
}

function main() {
  tryRunRustFast("audit-archetype", process.argv.slice(2));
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
  const targetRoot = rootRes.root;
  const exPath = join(targetRoot, ".agent", "contracts", "archetype-exemplars.json");

  if (opts.command === "list" || opts.command === "info") {
    if (!existsSync(exPath)) {
      console.error(`✖ Thiếu ${exPath}`);
      process.exit(EXIT.DEGRADED);
    }
    const data = JSON.parse(readFileSync(exPath, "utf8"));
    if (opts.command === "list") {
      const names = Object.keys(data.archetypes || {});
      const payload = {
        schema_version: SCHEMA_VERSION,
        status: "ok",
        scope: { mode: "list" },
        findings: [{ archetypes: names, global_invariants: data.global_invariants || [] }],
        changes: [],
        skipped: [],
        verification: { status: "contract_read" },
      };
      console.log(JSON.stringify(payload, null, 2));
      return;
    }
    const item = data.archetypes?.[opts.archetype];
    if (!item) {
      console.error(`✖ Không có archetype '${opts.archetype}'. Hợp lệ: ${Object.keys(data.archetypes || {}).join(", ")}`);
      process.exit(EXIT.INVALID_ARGS);
    }
    console.log(
      JSON.stringify(
        {
          schema_version: SCHEMA_VERSION,
          status: "ok",
          scope: { mode: "info", archetype: opts.archetype },
          findings: [{ archetype: item, global_invariants: data.global_invariants || [] }],
          changes: [],
          skipped: [],
          verification: { status: "contract_read" },
        },
        null,
        2,
      ),
    );
    return;
  }

  const files = collectFiles(targetRoot, opts.paths);
  const findings = [];
  for (const f of files) {
    const rel = relative(targetRoot, f).replace(/\\/g, "/");
    findings.push(...auditFileInvariants(rel, readFileSync(f, "utf8")));
  }
  const payload = {
    schema_version: SCHEMA_VERSION,
    status: "ok",
    scope: { mode: "audit", paths: opts.paths, files_scanned: files.length },
    findings,
    changes: [],
    skipped: [],
    verification: { status: "static_invariant_audit" },
  };
  console.log(JSON.stringify(payload, null, 2));
}

main();

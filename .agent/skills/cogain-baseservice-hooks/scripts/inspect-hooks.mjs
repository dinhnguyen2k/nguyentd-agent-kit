#!/usr/bin/env node
/**
 * Cogain BaseService Hook Inspector CLI (chỉ đọc).
 *
 * Dùng:
 *   node .agent/skills/cogain-baseservice-hooks/scripts/inspect-hooks.mjs --list [--json]
 *   node .agent/skills/cogain-baseservice-hooks/scripts/inspect-hooks.mjs --hook BeforeApplyAutoFilterCoreAsync [--service HR] [--json]
 */

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { tryRunRustFast } from "../../../scripts/lib/rust-fast-runner.mjs";

const SCHEMA_VERSION = 1;
const EXIT = { OK: 0, FAIL: 1, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain BaseService Hook Inspector CLI (chỉ đọc)

Cách dùng:
  node .agent/skills/cogain-baseservice-hooks/scripts/inspect-hooks.mjs --list [--json]
  node .agent/skills/cogain-baseservice-hooks/scripts/inspect-hooks.mjs --hook <HookName> [--service <Svc>] [--json]

Options:
  --list            Liệt kê toàn bộ protected virtual hooks từ BaseService*.cs
  --hook <name>     Tìm chữ ký chính xác của hook + các service đang override nó
  --service <name>  Giới hạn tìm override trong 1 microservice (vd: HR, ERP, ServiceDesk)
  --root <dir>      Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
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
  const opts = { list: false, hook: null, service: null, root: null, json: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--list") opts.list = true;
    else if (arg === "--json") opts.json = true;
    else if (arg === "--hook" && argv[i + 1]) opts.hook = argv[++i];
    else if (arg === "--service" && argv[i + 1]) opts.service = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
  }
  if (!opts.list && !opts.hook) {
    return { error: "Cần truyền --list hoặc --hook <HookName>.", code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function collectFiles(dir, predicate, out = []) {
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (["bin", "obj", ".git", "node_modules"].includes(entry.name)) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) collectFiles(full, predicate, out);
    else if (entry.isFile() && predicate(entry.name)) out.push(full);
  }
  return out;
}

function parseBaseServiceHooks(targetRoot) {
  const svcDir = join(targetRoot, "backend", "src", "BuildingBlocks", "Infrastructure", "Services");
  if (!existsSync(svcDir)) return { error: `Không tìm thấy ${svcDir}` };
  const files = collectFiles(svcDir, (n) => /^BaseService.*\.cs$/.test(n)).sort();
  const hooks = [];
  const sigRe = /\bprotected\s+virtual\s+([^\n{;]+?\b([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\))/g;
  for (const file of files) {
    const text = readFileSync(file, "utf8");
    const rel = relative(targetRoot, file).replace(/\\/g, "/");
    for (const m of text.matchAll(sigRe)) {
      const line = text.slice(0, m.index).split(/\r?\n/).length;
      hooks.push({
        name: m[2],
        signature: m[1].replace(/\s+/g, " ").trim(),
        file: rel,
        line,
      });
    }
  }
  return { hooks };
}

function findOverrides(targetRoot, hookName, serviceFilter) {
  const servicesRoot = join(targetRoot, "backend", "src", "Services");
  const searchDir = serviceFilter ? join(servicesRoot, serviceFilter) : servicesRoot;
  if (!existsSync(searchDir)) return [];
  const csFiles = collectFiles(searchDir, (n) => n.endsWith(".cs")).sort();
  const matches = [];
  const escaped = hookName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const re = new RegExp(`\\boverride\\b[^\\n{;]*\\b${escaped}\\s*\\(`);
  for (const file of csFiles) {
    const text = readFileSync(file, "utf8");
    const m = re.exec(text);
    if (!m) continue;
    const line = text.slice(0, m.index).split(/\r?\n/).length;
    matches.push({
      file: relative(targetRoot, file).replace(/\\/g, "/"),
      line,
      signature: text.split(/\r?\n/)[line - 1]?.trim(),
    });
  }
  return matches;
}

function main() {
  tryRunRustFast("inspect-hooks", process.argv.slice(2));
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
  const parsedHooks = parseBaseServiceHooks(rootRes.root);
  if (parsedHooks.error) {
    const payload = { schema_version: SCHEMA_VERSION, status: "degraded", error: parsedHooks.error, scope: {}, findings: [], changes: [], skipped: [], verification: { status: "blocked" } };
    if (opts.json) console.log(JSON.stringify(payload, null, 2));
    else process.stderr.write(`✖ ${parsedHooks.error}\n`);
    process.exit(EXIT.DEGRADED);
  }

  if (opts.list) {
    const payload = {
      schema_version: SCHEMA_VERSION,
      status: "ok",
      scope: { mode: "list", total_hooks: parsedHooks.hooks.length },
      findings: parsedHooks.hooks,
      changes: [],
      skipped: [],
      verification: { status: "static_source_read" },
    };
    if (opts.json) console.log(JSON.stringify(payload, null, 2));
    else {
      console.log(`=== BaseService Protected Virtual Hooks (${parsedHooks.hooks.length}) ===`);
      for (const h of parsedHooks.hooks) console.log(`  ${h.file}:${h.line} | ${h.signature}`);
    }
    return;
  }

  const matchedHooks = parsedHooks.hooks.filter((h) => h.name.toLowerCase().includes(opts.hook.toLowerCase()));
  const overrides = findOverrides(rootRes.root, opts.hook, opts.service);
  const payload = {
    schema_version: SCHEMA_VERSION,
    status: "ok",
    scope: { mode: "hook", hook: opts.hook, service: opts.service || "all" },
    findings: [{ hooks: matchedHooks, overrides }],
    changes: [],
    skipped: [],
    verification: { status: "static_source_read" },
  };
  if (opts.json) console.log(JSON.stringify(payload, null, 2));
  else {
    console.log(`=== Hook '${opts.hook}' (${matchedHooks.length} declarations, ${overrides.length} overrides) ===`);
    for (const h of matchedHooks) console.log(`  [decl] ${h.file}:${h.line} | ${h.signature}`);
    for (const o of overrides.slice(0, 15)) console.log(`  [override] ${o.file}:${o.line} | ${o.signature}`);
  }
}

main();

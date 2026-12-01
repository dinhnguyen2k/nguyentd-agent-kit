#!/usr/bin/env node
/**
 * Cogain Query Key Family Graph CLI (TS AST, chỉ đọc).
 *
 * Dùng:
 *   node .agent/skills/cogain-query-cache/scripts/query-key-graph.mjs --path frontend/bizdoc [--key sales-order] [--json]
 */

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { tryRunRustFast } from "../../../scripts/lib/rust-fast-runner.mjs";
import { loadTypeScriptForTarget } from "../../codemod/scripts/transforms/query-initial-loading.mjs";

const SCHEMA_VERSION = 1;
const HERE = dirname(fileURLToPath(import.meta.url));
const PRODUCER_HOOKS = new Set(["useQuery", "useInfiniteQuery", "useSuspenseQuery", "queryOptions", "infiniteQueryOptions"]);
const CONSUMER_METHODS = new Set(["invalidateQueries", "setQueryData", "getQueryData", "removeQueries", "refetchQueries", "cancelQueries"]);

const EXIT = { OK: 0, FAIL: 1, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain Query Key Family Graph CLI (AST chỉ đọc)

Cách dùng:
  node .agent/skills/cogain-query-cache/scripts/query-key-graph.mjs --path <dir-or-file> [--key <substr>] [--root <dir>] [--json]

Options:
  --path <rel>   Thư mục hoặc tệp frontend cần quét (mặc định: frontend/shared/hooks)
  --key <substr> Lọc các queryKey chứa chuỗi khóa (không phân biệt hoa thường)
  --root <dir>   Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json         Xuất đúng 1 JSON document ra stdout
  -h, --help     Hiển thị trợ giúp và thoát 0`);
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
  const opts = { path: "frontend/shared/hooks", key: null, root: null, json: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--path" && argv[i + 1]) opts.path = argv[++i];
    else if (arg === "--key" && argv[i + 1]) opts.key = argv[++i].toLowerCase();
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function collectTsFiles(absTarget) {
  const out = [];
  if (!existsSync(absTarget)) return out;
  const walk = (p) => {
    for (const entry of readdirSync(p, { withFileTypes: true })) {
      if (["node_modules", "dist", ".git"].includes(entry.name)) continue;
      const full = join(p, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (entry.isFile() && /\.(?:ts|tsx)$/.test(entry.name) && !entry.name.endsWith(".d.ts")) {
        out.push(full);
      }
    }
  };
  if (readdirSyncSafeIsDir(absTarget)) walk(absTarget);
  else out.push(absTarget);
  return out.sort();
}

function readdirSyncSafeIsDir(p) {
  try {
    readdirSync(p);
    return true;
  } catch {
    return false;
  }
}

function extractQueryKeyText(ts, sf, objLiteral) {
  for (const prop of objLiteral.properties) {
    if (!ts.isPropertyAssignment(prop)) continue;
    const name = ts.isIdentifier(prop.name) || ts.isStringLiteral(prop.name) ? prop.name.text : null;
    if (name === "queryKey") return prop.initializer.getText(sf).replace(/\s+/g, " ");
  }
  return null;
}

function main() {
  tryRunRustFast("query-key-graph", process.argv.slice(2));
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(EXIT.OK);
  }
  if (parsed.error) {
    const p = { schema_version: SCHEMA_VERSION, status: "invalid_args", error: parsed.error, scope: {}, findings: [], changes: [], skipped: [], verification: { status: "not_run" } };
    if (process.argv.includes("--json")) console.log(JSON.stringify(p, null, 2));
    else process.stderr.write(`✖ ${parsed.error}\n`);
    process.exit(parsed.code);
  }
  const { opts } = parsed;
  const rootRes = resolveTargetRoot(opts.root);
  if (rootRes.error) {
    console.error(`✖ ${rootRes.error}`);
    process.exit(rootRes.code);
  }
  const targetRoot = rootRes.root;
  const scanTarget = isAbsolute(opts.path) ? resolve(opts.path) : resolve(targetRoot, opts.path);
  if (!existsSync(scanTarget)) {
    const p = { schema_version: SCHEMA_VERSION, status: "invalid_args", error: `Không tìm thấy đường dẫn: ${opts.path}`, scope: { path: opts.path }, findings: [], changes: [], skipped: [], verification: { status: "not_run" } };
    if (opts.json) console.log(JSON.stringify(p, null, 2));
    else process.stderr.write(`✖ ${p.error}\n`);
    process.exit(EXIT.INVALID_ARGS);
  }

  const ts = loadTypeScriptForTarget(targetRoot, [scanTarget]) || loadTypeScriptForTarget(resolve(HERE, "..", "..", "..", ".."), []);
  if (!ts) {
    const p = { schema_version: SCHEMA_VERSION, status: "degraded", error: "Không nạp được typescript từ workspace frontend.", scope: { path: opts.path }, findings: [], changes: [], skipped: [], verification: { status: "blocked" } };
    if (opts.json) console.log(JSON.stringify(p, null, 2));
    else process.stderr.write(`✖ ${p.error}\n`);
    process.exit(EXIT.DEGRADED);
  }

  const files = collectTsFiles(scanTarget);
  const producers = [];
  const consumers = [];

  for (const file of files) {
    const rel = relative(targetRoot, file).replace(/\\/g, "/");
    const text = readFileSync(file, "utf8");
    const sf = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, file.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);

    function walk(node) {
      if (ts.isCallExpression(node)) {
        let callee = null;
        if (ts.isIdentifier(node.expression)) callee = node.expression.text;
        else if (ts.isPropertyAccessExpression(node.expression)) callee = node.expression.name.text;

        const line = sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1;
        if (callee && PRODUCER_HOOKS.has(callee)) {
          const arg0 = node.arguments[0];
          let keyExpr = null;
          if (arg0 && ts.isObjectLiteralExpression(arg0)) keyExpr = extractQueryKeyText(ts, sf, arg0);
          else if (arg0) keyExpr = arg0.getText(sf).replace(/\s+/g, " ");
          if (keyExpr && (!opts.key || keyExpr.toLowerCase().includes(opts.key))) {
            producers.push({ file: rel, line, call: callee, queryKey: keyExpr });
          }
        } else if (callee && CONSUMER_METHODS.has(callee)) {
          const arg0 = node.arguments[0];
          let keyExpr = null;
          if (arg0 && ts.isObjectLiteralExpression(arg0)) keyExpr = extractQueryKeyText(ts, sf, arg0);
          else if (arg0) keyExpr = arg0.getText(sf).replace(/\s+/g, " ");
          if (keyExpr && (!opts.key || keyExpr.toLowerCase().includes(opts.key))) {
            consumers.push({ file: rel, line, call: callee, queryKey: keyExpr });
          }
        }
      }
      ts.forEachChild(node, walk);
    }
    walk(sf);
  }

  const payload = {
    schema_version: SCHEMA_VERSION,
    status: "ok",
    scope: { path: opts.path, key_filter: opts.key, files_scanned: files.length },
    findings: [{ producers, consumers }],
    changes: [],
    skipped: [],
    verification: { status: "static_ast_read" },
  };
  if (opts.json) {
    console.log(JSON.stringify(payload, null, 2));
  } else {
    console.log(`=== Query Key Graph (${opts.path}, ${files.length} files) ===`);
    console.log(`Producers (${producers.length}):`);
    for (const p of producers) console.log(`  ${p.file}:${p.line} [${p.call}] ${p.queryKey}`);
    console.log(`Consumers (${consumers.length}):`);
    for (const c of consumers) console.log(`  ${c.file}:${c.line} [${c.call}] ${c.queryKey}`);
  }
}

main();

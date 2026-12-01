#!/usr/bin/env node
/**
 * Cogain BE <-> FE Contract Parity & Proto Compatibility Checker (chỉ đọc).
 *
 * Dùng:
 *   node .agent/skills/api-patterns/scripts/check-parity.mjs enums [--json]
 *   node .agent/skills/api-patterns/scripts/check-parity.mjs proto [--base origin/develop] [--json]
 */

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { basename, join, relative, resolve } from "node:path";
import { tryRunRustFast } from "../../../scripts/lib/rust-fast-runner.mjs";

const SCHEMA_VERSION = 1;
const EXIT = { OK: 0, FAIL: 1, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain BE <-> FE Contract Parity & Proto Compatibility CLI (chỉ đọc)

Cách dùng:
  node .agent/skills/api-patterns/scripts/check-parity.mjs enums [--root <dir>] [--json]
  node .agent/skills/api-patterns/scripts/check-parity.mjs proto [--base <git-ref>] [--root <dir>] [--json]

Subcommands:
  enums    Quét BuildingBlocks/Shared/Enums/*.cs vs frontend/shared/enums/*.enum.ts
           và phát hiện enum thiếu [Description], lệch số nguyên, hoặc enum copy-paste trong app FE.
  proto    Phân tích git diff <base>...HEAD -- '*.proto' để phân loại backward-compatible vs breaking.

Options:
  --base <ref>   Nhánh/commit gốc để so proto (mặc định: origin/develop, fallback develop)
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
  const command = argv[0];
  if (!command || !["enums", "proto"].includes(command)) {
    return { error: `Subcommand không hợp lệ '${command || ""}'. Cần: enums | proto`, code: EXIT.INVALID_ARGS };
  }
  const opts = { command, base: null, root: null, json: false };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--base" && argv[i + 1]) opts.base = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function walkFiles(dir, predicate, out = []) {
  if (!existsSync(dir)) return out;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (["node_modules", "dist", "bin", "obj", ".git"].includes(entry.name)) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) walkFiles(full, predicate, out);
    else if (entry.isFile() && predicate(entry.name)) out.push(full);
  }
  return out;
}

function parseCsEnums(text) {
  const enums = [];
  const enumRe = /public\s+enum\s+([A-Za-z_][A-Za-z0-9_]*)[^{]*\{([\s\S]*?)\}/g;
  for (const m of text.matchAll(enumRe)) {
    const name = m[1];
    const body = m[2];
    const members = [];
    const lines = body.split(/\r?\n/);
    let nextVal = 0;
    let hasDesc = false;
    for (const line of lines) {
      const clean = line.replace(/\/\/.*$/, "").trim();
      if (!clean) continue;
      if (/\[Description\s*\(/.test(clean)) hasDesc = true;
      const mem = clean.match(/^([A-Za-z_][A-Za-z0-9_]*)(?:\s*=\s*(-?\d+))?\s*,?$/);
      if (mem) {
        const val = mem[2] !== undefined ? Number.parseInt(mem[2], 10) : nextVal;
        nextVal = val + 1;
        members.push({ name: mem[1], value: val, hasDescription: hasDesc });
        hasDesc = false;
      }
    }
    enums.push({ name, members });
  }
  return enums;
}

function parseTsEnums(text) {
  const enums = [];
  const enumRe = /export\s+enum\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{([\s\S]*?)\}/g;
  for (const m of text.matchAll(enumRe)) {
    const name = m[1];
    const body = m[2];
    const members = [];
    let nextVal = 0;
    for (const line of body.split(/\r?\n/)) {
      const clean = line.replace(/\/\/.*$/, "").trim();
      if (!clean) continue;
      const mem = clean.match(/^([A-Za-z_][A-Za-z0-9_]*)(?:\s*=\s*(-?\d+))?\s*,?$/);
      if (mem) {
        const val = mem[2] !== undefined ? Number.parseInt(mem[2], 10) : nextVal;
        nextVal = val + 1;
        members.push({ name: mem[1], value: val });
      }
    }
    enums.push({ name, members });
  }
  return enums;
}

function checkEnumsParity(targetRoot) {
  const beDir = join(targetRoot, "backend", "src", "BuildingBlocks", "Shared", "Enums");
  const feSharedDir = join(targetRoot, "frontend", "shared", "enums");
  if (!existsSync(beDir)) {
    return { error: `Không tìm thấy thư mục BE enums: ${beDir}`, code: EXIT.DEGRADED };
  }

  const beByName = new Map();
  const missingDescription = [];
  for (const f of walkFiles(beDir, (n) => n.endsWith(".cs")).sort()) {
    const rel = relative(targetRoot, f).replace(/\\/g, "/");
    for (const en of parseCsEnums(readFileSync(f, "utf8"))) {
      beByName.set(en.name, { file: rel, members: en.members });
      const withoutDesc = en.members.filter((m) => !m.hasDescription).map((m) => m.name);
      if (withoutDesc.length > 0) {
        missingDescription.push({ enum: en.name, file: rel, members: withoutDesc });
      }
    }
  }

  const feSharedByName = new Map();
  for (const f of walkFiles(feSharedDir, (n) => n.endsWith(".ts")).sort()) {
    const rel = relative(targetRoot, f).replace(/\\/g, "/");
    for (const en of parseTsEnums(readFileSync(f, "utf8"))) {
      feSharedByName.set(en.name, { file: rel, members: en.members });
    }
  }

  const valueMismatches = [];
  for (const [name, fe] of feSharedByName.entries()) {
    const be = beByName.get(name);
    if (!be) continue;
    const beMap = new Map(be.members.map((m) => [m.name, m.value]));
    for (const fm of fe.members) {
      if (beMap.has(fm.name) && beMap.get(fm.name) !== fm.value) {
        valueMismatches.push({
          enum: name,
          member: fm.name,
          be_value: beMap.get(fm.name),
          fe_value: fm.value,
          be_file: be.file,
          fe_file: fe.file,
        });
      }
    }
  }

  // Phát hiện enum copy-paste giữa nhiều app FE hoặc trùng tên với shared
  const appEnumOccurrences = new Map();
  const feRoot = join(targetRoot, "frontend");
  if (existsSync(feRoot)) {
    for (const f of walkFiles(feRoot, (n) => n.endsWith(".enum.ts")).sort()) {
      const rel = relative(targetRoot, f).replace(/\\/g, "/");
      if (rel.startsWith("frontend/shared/")) continue;
      const base = basename(f);
      if (!appEnumOccurrences.has(base)) appEnumOccurrences.set(base, []);
      appEnumOccurrences.get(base).push(rel);
    }
  }
  const duplicatedAppEnums = [...appEnumOccurrences.entries()]
    .filter(([, files]) => files.length > 1)
    .map(([fileName, files]) => ({ fileName, files }));

  return {
    scope: { be_enums: beByName.size, fe_shared_enums: feSharedByName.size },
    findings: [
      {
        missing_description: missingDescription,
        value_mismatches: valueMismatches,
        duplicated_app_enums: duplicatedAppEnums,
      },
    ],
  };
}

function checkProtoCompat(targetRoot, explicitBase) {
  let base = explicitBase;
  if (!base) {
    for (const candidate of ["origin/develop", "develop", "HEAD~1"]) {
      try {
        execFileSync("git", ["rev-parse", "--verify", "--quiet", candidate], { cwd: targetRoot, stdio: "ignore" });
        base = candidate;
        break;
      } catch {
        /* try next */
      }
    }
  }
  if (!base) {
    return { error: "Không tìm thấy nhánh base để so .proto.", code: EXIT.DEGRADED };
  }
  const diffOut = execFileSync("git", ["diff", "--unified=0", `${base}...HEAD`, "--", "*.proto"], {
    cwd: targetRoot,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });

  if (!diffOut.trim()) {
    return {
      scope: { base, proto_files_changed: 0 },
      findings: [{ classification: "no_proto_changes", breaking: [], backward_compatible: [] }],
    };
  }

  const breaking = [];
  const compatible = [];
  let currentFile = "";
  const removedFields = new Map();
  const addedFields = new Map();

  for (const line of diffOut.split(/\r?\n/)) {
    if (line.startsWith("+++ b/")) {
      currentFile = line.slice(6).trim();
      continue;
    }
    if (line.startsWith("--- ") || line.startsWith("@@")) continue;
    const isMinus = line.startsWith("-");
    const isPlus = line.startsWith("+");
    if (!isMinus && !isPlus) continue;
    const body = line.slice(1).trim();
    if (!body || body.startsWith("//")) continue;

    const rpcMatch = body.match(/\brpc\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(([^)]+)\)\s*returns\s*\(([^)]+)\)/);
    if (rpcMatch) {
      if (isMinus) breaking.push({ file: currentFile, kind: "rpc_removed_or_changed", detail: body });
      else compatible.push({ file: currentFile, kind: "rpc_added_or_updated", detail: body });
      continue;
    }

    const fieldMatch = body.match(/^(?:repeated\s+|optional\s+)?([A-Za-z0-9_.]+)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(\d+)\s*;/);
    if (fieldMatch) {
      const key = `${currentFile}:${fieldMatch[3]}`;
      const info = { file: currentFile, type: fieldMatch[1], name: fieldMatch[2], number: fieldMatch[3] };
      if (isMinus) removedFields.set(key, info);
      else addedFields.set(key, info);
    }
  }

  for (const [key, rem] of removedFields.entries()) {
    const add = addedFields.get(key);
    if (!add) {
      breaking.push({ file: rem.file, kind: "field_deleted_or_renumbered", detail: `${rem.type} ${rem.name} = ${rem.number}` });
    } else if (add.type !== rem.type) {
      breaking.push({ file: rem.file, kind: "field_type_changed", detail: `#${rem.number}: ${rem.type} -> ${add.type}` });
    } else {
      compatible.push({ file: rem.file, kind: "field_renamed_same_type_tag", detail: `#${rem.number}: ${rem.name} -> ${add.name}` });
    }
  }
  for (const [key, add] of addedFields.entries()) {
    if (!removedFields.has(key)) {
      compatible.push({ file: add.file, kind: "field_added", detail: `${add.type} ${add.name} = ${add.number}` });
    }
  }

  return {
    scope: { base, proto_diff_bytes: Buffer.byteLength(diffOut, "utf8") },
    findings: [
      {
        classification: breaking.length > 0 ? "breaking" : "backward_compatible",
        breaking,
        backward_compatible: compatible,
      },
    ],
  };
}

function main() {
  tryRunRustFast("check-parity", process.argv.slice(2));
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

  const res =
    opts.command === "enums" ? checkEnumsParity(rootRes.root) : checkProtoCompat(rootRes.root, opts.base);
  if (res.error) {
    const payload = { schema_version: SCHEMA_VERSION, status: "degraded", error: res.error, scope: {}, findings: [], changes: [], skipped: [], verification: { status: "blocked" } };
    if (opts.json) console.log(JSON.stringify(payload, null, 2));
    else process.stderr.write(`✖ ${res.error}\n`);
    process.exit(res.code);
  }

  const payload = {
    schema_version: SCHEMA_VERSION,
    status: "ok",
    scope: res.scope,
    findings: res.findings,
    changes: [],
    skipped: [],
    verification: { status: "static_parity_check" },
  };
  if (opts.json) console.log(JSON.stringify(payload, null, 2));
  else console.log(JSON.stringify(payload, null, 2));
}

main();

#!/usr/bin/env node
/**
 * Cogain Error Log Search & Safe Append CLI (.planning/errors/ERRORS.md).
 * - `search` cho phép tra cứu lỗi cũ không cần đọc toàn bộ tệp >46KB vào context.
 * - `append` mặc định --dry-run; tự redact secret/token/password, kiểm tra trùng lặp (>=2 lần đề xuất lên R10).
 */

import { execFileSync } from "node:child_process";
import { chmodSync, existsSync, readFileSync, realpathSync, renameSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const SCHEMA_VERSION = 1;
const EXIT = { OK: 0, FAIL: 1, POLICY_DENY: 2, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain Error Log CLI (.planning/errors/ERRORS.md)

Cách dùng:
  node .agent/skills/log-error/scripts/append-error.mjs search --query <kw> [--limit 10] [--json]
  node .agent/skills/log-error/scripts/append-error.mjs append --title <t> --type <type> --severity <sev> --file <file> --agent <agent> --root-cause <rc> --fix <fix> --prevention <prev> [--error-message <msg>] [--status Investigating|Fixed|Deferred] [--apply] [--json]

Options:
  --query <kw>        Từ khóa tìm trong ERRORS.md (hỗ trợ tìm nhanh không tốn token)
  --limit <n>         Số kết quả tối đa (mặc định 10)
  --error-message <m> Thông điệp lỗi / stack snippet tùy chọn
  --status <s>        Investigating (mặc định) | Fixed | Deferred
  --dry-run           Mặc định cho append: xem trước entry và kiểm trùng lặp, không ghi đĩa
  --apply             Ghi thật vào .planning/errors/ERRORS.md (chỉ dùng khi user yêu cầu /log-error)
  --root <dir>        Thư mục gốc checkout đích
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

function redactSecrets(text) {
  return String(text ?? "")
    .replace(/\b(Password=)[^\s;"']+/gi, (m, prefix) => (m.slice(prefix.length).startsWith("[REDACTED") ? m : `${prefix}[REDACTED]`))
    .replace(
      /("[A-Za-z0-9_.-]*(?:password|passwd|pwd|secret|token|api[-_]?key|private[-_]?key|credential)[A-Za-z0-9_.-]*"\s*:\s*)"(?:\\.|[^"\\])*"?/gi,
      '$1"[REDACTED]"',
    )
    .replace(
      /\b((?:password|passwd|pwd|api[-_]?key|client[-_]?secret|secret|token|access[-_]?token|refresh[-_]?token)\s*[:=]\s*)[^\s"'&,;}\]]+/gi,
      (m, prefix) => {
        const val = m.slice(prefix.length);
        return val.startsWith("[REDACTED") || val.startsWith('"[REDACTED') ? m : `${prefix}[REDACTED]`;
      },
    )
    .replace(/\bpostgres(?:ql)?:\/\/[^\s"'<>]+/gi, "postgresql://[REDACTED]")
    .replace(/\b(?:glpat-[A-Za-z0-9_-]{10,}|ghp_[A-Za-z0-9]{10,}|github_pat_[A-Za-z0-9_]{10,}|sk-[A-Za-z0-9]{10,}|AKIA[0-9A-Z]{16})\b/g, "[REDACTED]")
    .replace(/\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{6,}\b/g, "[REDACTED_JWT]")
    .replace(/\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+/gi, "$1 [REDACTED]");
}

function sanitizeInlineField(text) {
  return redactSecrets(text).replace(/[\r\n]+/g, " ").replace(/^#+\s+/gm, "").trim();
}

function parseArgs(argv) {
  if (argv.includes("--help") || argv.includes("-h")) return { help: true };
  const command = argv[0];
  if (!command || !["search", "append"].includes(command)) {
    return { error: `Subcommand không hợp lệ '${command || ""}'. Cần: search | append`, code: EXIT.INVALID_ARGS };
  }
  const opts = {
    command,
    query: null,
    limit: 10,
    title: null,
    type: "Runtime",
    severity: "Medium",
    file: null,
    agent: "implementer",
    rootCause: null,
    errorMessage: null,
    fix: null,
    prevention: null,
    status: "Investigating",
    apply: false,
    root: null,
    json: false,
  };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--apply") opts.apply = true;
    else if (arg === "--dry-run") opts.apply = false;
    else if (arg === "--query" && argv[i + 1]) opts.query = argv[++i];
    else if (arg === "--limit" && argv[i + 1]) opts.limit = Math.max(1, Number.parseInt(argv[++i], 10) || 10);
    else if (arg === "--title" && argv[i + 1]) opts.title = argv[++i];
    else if (arg === "--type" && argv[i + 1]) opts.type = argv[++i];
    else if (arg === "--severity" && argv[i + 1]) opts.severity = argv[++i];
    else if (arg === "--file" && argv[i + 1]) opts.file = argv[++i];
    else if (arg === "--agent" && argv[i + 1]) opts.agent = argv[++i];
    else if (arg === "--root-cause" && argv[i + 1]) opts.rootCause = argv[++i];
    else if (arg === "--error-message" && argv[i + 1]) opts.errorMessage = argv[++i];
    else if (arg === "--fix" && argv[i + 1]) opts.fix = argv[++i];
    else if (arg === "--prevention" && argv[i + 1]) opts.prevention = argv[++i];
    else if (arg === "--status" && argv[i + 1]) opts.status = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
  }
  if (command === "search" && (!opts.query || !opts.query.trim())) {
    return { error: "Subcommand 'search' yêu cầu --query <keyword>.", code: EXIT.INVALID_ARGS };
  }
  if (command === "append" && (!opts.title || !opts.file || !opts.rootCause || !opts.fix || !opts.prevention)) {
    return { error: "Subcommand 'append' yêu cầu --title, --file, --root-cause, --fix, --prevention.", code: EXIT.INVALID_ARGS };
  }
  if (command === "append" && !["Investigating", "Fixed", "Deferred"].includes(opts.status)) {
    return { error: `Giá trị --status không hợp lệ '${opts.status}'. Chỉ nhận: Investigating | Fixed | Deferred`, code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function splitSections(text) {
  const sections = [];
  const lines = text.split(/\r?\n/);
  let current = null;
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (/^##\s+/.test(line)) {
      if (current) sections.push(current);
      current = { heading: line.replace(/^##\s+/, "").trim(), line: i + 1, body: [] };
    } else if (current) {
      current.body.push(line);
    }
  }
  if (current) sections.push(current);
  return sections;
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
  const errorsPath = join(rootRes.root, ".planning", "errors", "ERRORS.md");
  if (!existsSync(errorsPath)) {
    console.error(`✖ Không tìm thấy ${errorsPath}`);
    process.exit(EXIT.DEGRADED);
  }

  const rawText = readFileSync(errorsPath, "utf8");
  const sections = splitSections(rawText);

  if (opts.command === "search") {
    const q = opts.query.toLowerCase();
    const matched = sections
      .filter((s) => s.heading.toLowerCase().includes(q) || s.body.join("\n").toLowerCase().includes(q))
      .slice(0, opts.limit)
      .map((s) => ({
        line: s.line,
        heading: s.heading,
        excerpt: s.body.join("\n").trim().slice(0, 500),
      }));
    const payload = {
      schema_version: SCHEMA_VERSION,
      status: "ok",
      scope: { mode: "search", query: opts.query, total_sections: sections.length },
      findings: matched,
      changes: [],
      skipped: [],
      verification: { status: "read_only_search" },
    };
    console.log(JSON.stringify(payload, null, 2));
    return;
  }

  // append (dry-run by default)
  const fileKey = opts.file.toLowerCase();
  const titleKey = opts.title.toLowerCase();
  const related = sections.filter(
    (s) => s.heading.toLowerCase().includes(titleKey) || s.body.join("\n").toLowerCase().includes(fileKey),
  );

  const now = new Date();
  const ts = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")} ${String(now.getHours()).padStart(2, "0")}:${String(now.getMinutes()).padStart(2, "0")}`;
  const entryLines = [
    "",
    `## [${ts}] - ${sanitizeInlineField(opts.title)}`,
    `- **Type**: ${sanitizeInlineField(opts.type)} | **Severity**: ${sanitizeInlineField(opts.severity)}`,
    `- **File**: \`${sanitizeInlineField(opts.file)}\` | **Agent**: \`${sanitizeInlineField(opts.agent)}\``,
    `- **Root Cause**: ${sanitizeInlineField(opts.rootCause)}`,
  ];
  if (opts.errorMessage) {
    entryLines.push(`- **Error Message**: \`${sanitizeInlineField(opts.errorMessage)}\``);
  }
  entryLines.push(
    `- **Fix Applied**: ${sanitizeInlineField(opts.fix)}`,
    `- **Prevention**: ${sanitizeInlineField(opts.prevention)}`,
    `- **Status**: ${sanitizeInlineField(opts.status)}`,
    "",
  );
  const entry = entryLines.join("\n");

  const promoteSuggestion =
    related.length >= 1
      ? `Phát hiện ${related.length} entry trùng file/tiêu đề trước đó -> cân nhắc đề xuất nâng lên R10 hoặc skill trong phiên /upgrade-agent.`
      : null;

  if (opts.apply) {
    const tmp = join(dirname(errorsPath), `.errors-${process.pid}-${Date.now()}.tmp`);
    const prevMode = statSync(errorsPath).mode & 0o777;
    writeFileSync(tmp, `${rawText.trimEnd()}\n${entry}`, "utf8");
    chmodSync(tmp, prevMode);
    renameSync(tmp, errorsPath);
  }

  const payload = {
    schema_version: SCHEMA_VERSION,
    status: opts.apply ? "applied" : "planned",
    scope: { mode: "append", apply: opts.apply, target: ".planning/errors/ERRORS.md" },
    findings: [
      {
        duplicate_candidates: related.map((r) => ({ line: r.line, heading: r.heading })),
        promote_to_r10_suggestion: promoteSuggestion,
        rendered_markdown: entry.trim(),
      },
    ],
    changes: opts.apply ? [{ file: ".planning/errors/ERRORS.md", applied: true }] : [],
    skipped: [],
    verification: { status: opts.apply ? "appended" : "preview_only" },
  };
  console.log(JSON.stringify(payload, null, 2));
}

main();

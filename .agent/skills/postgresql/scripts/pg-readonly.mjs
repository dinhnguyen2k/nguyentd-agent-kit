#!/usr/bin/env node
/**
 * Cogain PostgreSQL Read-Only Inspector CLI (không lộ password ra argv/shell/log).
 *
 * Dùng:
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs tables --service <Service> [--schema public] [--json]
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs columns --service <Service> --table <tbl> [--json]
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs indexes --service <Service> --table <tbl> [--json]
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs constraints --service <Service> --table <tbl> [--json]
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs sample --service <Service> --table <tbl> [--limit 20] [--json]
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs explain --service <Service> --sql "SELECT ..." [--analyze] [--json]
 *   node .agent/skills/postgresql/scripts/pg-readonly.mjs query --service <Service> --sql "SELECT ..." [--limit 20] [--json]
 */

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { join, resolve } from "node:path";

const SCHEMA_VERSION = 1;
const MAX_LIMIT = 100;
const DEFAULT_LIMIT = 20;
const MAX_OUTPUT_BYTES = 64 * 1024;
const DEFAULT_TIMEOUT_MS = 5000;
const SENSITIVE_COL_RE = /(?:password|passwd|pwd|secret|token|hash|salt|apikey|api_key|credential|private_key|refresh_token)/i;
const IDENTIFIER_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;
const FORBIDDEN_SQL_KW_RE =
  /\b(?:INSERT|UPDATE|DELETE|MERGE|CREATE|ALTER|DROP|TRUNCATE|GRANT|REVOKE|COPY|CALL|DO|SET|COMMIT|ROLLBACK|BEGIN|ABORT|START|TRANSACTION|WORK|ISOLATION|SAVEPOINT|RELEASE|SECURITY|EXPLAIN|VACUUM|REINDEX|CLUSTER|LOCK|PREPARE|EXECUTE|DEALLOCATE|LISTEN|NOTIFY|UNLISTEN|DISCARD|RESET)\b/i;
const FORBIDDEN_SQL_FN_RE =
  /\b(?:pg_sleep|pg_read_file|pg_read_binary_file|pg_ls_dir|pg_ls_logdir|pg_ls_waldir|pg_ls_tmpdir|pg_ls_archive_statusdir|pg_stat_file|pg_stat_reset(?:_shared|_single_table_counters|_single_function_counters)?|pg_notify|lo_import|lo_export|lo_open|lo_creat|lo_create|lo_unlink|loread|lowrite|lo_get|lo_put|dblink(?:_[a-z0-9_]+)?|pg_terminate_backend|pg_cancel_backend|pg_reload_conf|pg_rotate_logfile|set_config|pg_advisory_lock(?:_shared)?|pg_advisory_xact_lock(?:_shared)?|pg_try_advisory_lock(?:_shared)?|pg_try_advisory_xact_lock(?:_shared)?|query_to_xml|query_to_json|query_to_xmlschema|table_to_xml(?:schema|andxmlschema)?|cursor_to_xml(?:schema)?|database_to_xml(?:schema|andxmlschema)?)\b/i;

const EXIT = {
  OK: 0,
  FAIL: 1,
  POLICY_DENY: 2,
  DEGRADED: 3,
  INVALID_ARGS: 4,
};

function printHelp() {
  console.log(`Cogain PostgreSQL Read-Only Inspector CLI (chống R5-secret-inline)

Cách dùng:
  node .agent/skills/postgresql/scripts/pg-readonly.mjs <subcommand> [options]

Subcommands:
  tables       Liệt kê bảng trong schema (mặc định public)
  columns      Liệt kê cột, kiểu dữ liệu, nullable của --table
  indexes      Liệt kê index của --table
  constraints  Liệt kê PK/UK/FK/CHECK của --table
  sample       Xem tối đa --limit dòng (<=100) của --table (tự redact cột nhạy cảm)
  explain      Chạy EXPLAIN (FORMAT JSON) cho câu SELECT/WITH an toàn
  query        Chạy câu SELECT/WITH/VALUES/SHOW đơn lẻ trong giao dịch READ ONLY (timeout 5s)

Options:
  --service <Name>   Service BE (vd: ServiceDesk, MasterData, HR, ERP, CRM, WorkFlow)
                     Đọc appsettings.Development.json (chỉ dev/local; không nhận password qua argv)
  --env-pg           Dùng PGHOST/PGPORT/PGDATABASE/PGUSER/PGSERVICE/.pgpass sẵn có
  --schema <name>    Schema PostgreSQL (mặc định: public)
  --table <name>     Tên bảng (bắt buộc cho columns/indexes/constraints/sample)
  --sql "<SELECT>"   Câu truy vấn đơn lẻ (cấm ';', lệnh '\\', DML/DDL)
  --analyze          Chỉ cho explain: chạy EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
  --limit <1..100>   Giới hạn số dòng trả về (mặc định 20, tối đa 100)
  --root <dir>       Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json             Xuất đúng 1 JSON document ra stdout
  -h, --help         Hiển thị trợ giúp và thoát 0

Lưu ý bảo mật:
  - Dùng 'psql -1 -X --no-psqlrc' + 'SET TRANSACTION READ ONLY' + 'SET LOCAL statement_timeout = 5000ms' + PGOPTIONS read-only.
  - Khuyến nghị dùng tài khoản PostgreSQL least-privilege chỉ đọc thực sự; transaction read-only không thay thế phân quyền DB.
  - Cấm tuyệt đối truyền password, PGPASSWORD hoặc postgres:// URL trên dòng lệnh (exit 2).`);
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

  // Từ chối sớm mọi credential trên argv (R5)
  for (const raw of argv) {
    if (
      /^--?(?:password|pass|pwd|conn|connection|connection-string|uri|url)(?:=|$)/i.test(raw) ||
      /\bpostgres(?:ql)?:\/\/[^/\s]+:[^/\s]+@/i.test(raw) ||
      /\bPGPASSWORD\s*=/i.test(raw)
    ) {
      return {
        error: "Permission Denied (R5): cấm truyền credential/connection string qua argv. Hãy dùng --service hoặc ~/.pgpass.",
        code: EXIT.POLICY_DENY,
      };
    }
  }

  const command = argv[0];
  const validCmds = new Set(["tables", "columns", "indexes", "constraints", "sample", "explain", "query"]);
  if (!command || !validCmds.has(command)) {
    return {
      error: `Subcommand không hợp lệ '${command || ""}'. Hợp lệ: ${[...validCmds].join(", ")}`,
      code: EXIT.INVALID_ARGS,
    };
  }

  const opts = {
    command,
    service: process.env.COGAIN_PG_SERVICE || null,
    envPg: false,
    schema: "public",
    table: null,
    sql: null,
    analyze: false,
    limit: DEFAULT_LIMIT,
    root: null,
    json: false,
  };

  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--env-pg") opts.envPg = true;
    else if (arg === "--analyze") opts.analyze = true;
    else if (arg === "--service" && argv[i + 1]) opts.service = argv[++i];
    else if (arg === "--schema" && argv[i + 1]) opts.schema = argv[++i];
    else if (arg === "--table" && argv[i + 1]) opts.table = argv[++i];
    else if (arg === "--sql" && argv[i + 1]) opts.sql = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else if (arg === "--limit" && argv[i + 1]) {
      const n = Number.parseInt(argv[++i], 10);
      if (!Number.isFinite(n) || n < 1 || n > MAX_LIMIT) {
        return { error: `--limit phải là số nguyên 1..${MAX_LIMIT}.`, code: EXIT.INVALID_ARGS };
      }
      opts.limit = n;
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }

  if (!IDENTIFIER_RE.test(opts.schema)) {
    return { error: `Tên schema không hợp lệ: ${opts.schema}`, code: EXIT.INVALID_ARGS };
  }
  if (["columns", "indexes", "constraints", "sample"].includes(command)) {
    if (!opts.table || !IDENTIFIER_RE.test(opts.table)) {
      return { error: `Subcommand '${command}' yêu cầu --table <identifier hợp lệ>.`, code: EXIT.INVALID_ARGS };
    }
  }
  if (["explain", "query"].includes(command) && (!opts.sql || !opts.sql.trim())) {
    return { error: `Subcommand '${command}' yêu cầu --sql "<SELECT ...>".`, code: EXIT.INVALID_ARGS };
  }
  if (!opts.envPg && !opts.service) {
    return { error: "Cần truyền --service <Service> hoặc --env-pg.", code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function stripQuotedAndComments(sql) {
  // Chỉ chấp nhận chuỗi chuẩn ANSI ('...' escape bằng '', "..." escape bằng "", comment -- / /* */).
  // Fail-closed với \r / ký tự điều khiển, E'...', U&'...', U&"...", ký tự $ ngoài quote/comment, và chuỗi/comment chưa đóng.
  if (/[\x00-\x08\x0b\x0c\x0d\x0e-\x1f\x7f]/.test(sql)) {
    return { error: "Policy Denied: cấm \\r hoặc ký tự điều khiển trong SQL." };
  }
  if (/(?:^|[^A-Za-z0-9_$])[eE]'/.test(sql)) {
    return { error: "Policy Denied: cấm chuỗi escape E'...' trong pg-readonly." };
  }
  if (/(?:^|[^A-Za-z0-9_$])[uU]&['"]/.test(sql)) {
    return { error: "Policy Denied: cấm chuỗi/định danh Unicode U&'...' / U&\"...\" trong pg-readonly." };
  }
  let out = "";
  let i = 0;
  while (i < sql.length) {
    const ch = sql[i];
    if (ch === "-" && sql[i + 1] === "-") {
      while (i < sql.length && sql[i] !== "\n" && sql[i] !== "\r") i += 1;
      out += " ";
      continue;
    }
    if (ch === "/" && sql[i + 1] === "*") {
      let depth = 1;
      i += 2;
      while (i < sql.length && depth > 0) {
        if (sql[i] === "/" && sql[i + 1] === "*") {
          depth += 1;
          i += 2;
        } else if (sql[i] === "*" && sql[i + 1] === "/") {
          depth -= 1;
          i += 2;
        } else {
          i += 1;
        }
      }
      if (depth > 0) return { error: "Policy Denied: block comment /* ... */ chưa đóng." };
      out += " ";
      continue;
    }
    if (ch === "'") {
      i += 1;
      let closed = false;
      while (i < sql.length) {
        if (sql[i] === "'" && sql[i + 1] === "'") {
          i += 2;
        } else if (sql[i] === "'") {
          i += 1;
          closed = true;
          break;
        } else {
          i += 1;
        }
      }
      if (!closed) return { error: "Policy Denied: chuỗi '...' chưa đóng." };
      out += " '' ";
      continue;
    }
    if (ch === '"') {
      i += 1;
      let closed = false;
      while (i < sql.length) {
        if (sql[i] === '"' && sql[i + 1] === '"') {
          i += 2;
        } else if (sql[i] === '"') {
          i += 1;
          closed = true;
          break;
        } else {
          i += 1;
        }
      }
      if (!closed) return { error: 'Policy Denied: định danh "..." chưa đóng.' };
      out += ' "" ';
      continue;
    }
    if (ch === "$") {
      return { error: "Policy Denied: cấm ký tự '$' (dollar-quoting / $tag$) trong pg-readonly." };
    }
    out += ch;
    i += 1;
  }
  return { stripped: out };
}

function hasBalancedParens(stripped) {
  let depth = 0;
  for (const ch of stripped) {
    if (ch === "(") depth += 1;
    else if (ch === ")") {
      depth -= 1;
      if (depth < 0) return false;
    }
  }
  return depth === 0;
}

function validateSafeSql(sqlText, allowExplainOnly = false) {
  const trimmed = sqlText.trim();
  if (!trimmed) return { error: "SQL rỗng.", code: EXIT.INVALID_ARGS };
  const stripRes = stripQuotedAndComments(trimmed);
  if (stripRes.error) {
    return { error: stripRes.error, code: EXIT.POLICY_DENY };
  }
  const stripped = stripRes.stripped;
  if (stripped.includes(";")) {
    return { error: "Policy Denied: cấm dấu ';' hoặc nhiều câu SQL trong một lệnh.", code: EXIT.POLICY_DENY };
  }
  if (stripped.includes("\\") || /^\s*\\/m.test(trimmed)) {
    return { error: "Policy Denied: cấm backslash / meta-command '\\...' của psql.", code: EXIT.POLICY_DENY };
  }
  if (!hasBalancedParens(stripped)) {
    return { error: "Policy Denied: dấu ngoặc () trong SQL không cân bằng.", code: EXIT.POLICY_DENY };
  }
  if (FORBIDDEN_SQL_FN_RE.test(stripped) || FORBIDDEN_SQL_FN_RE.test(trimmed)) {
    return { error: "Policy Denied: hàm hệ thống nhạy cảm không được phép.", code: EXIT.POLICY_DENY };
  }
  if (FORBIDDEN_SQL_KW_RE.test(stripped)) {
    return { error: "Policy Denied: chỉ cho phép truy vấn đọc (cấm DML/DDL/SET/DO/COPY).", code: EXIT.POLICY_DENY };
  }
  const lead = stripped.trim();
  if (allowExplainOnly) {
    if (!/^(?:SELECT|WITH|VALUES)\b/i.test(lead)) {
      return { error: "Policy Denied: explain chỉ nhận câu SELECT, WITH hoặc VALUES.", code: EXIT.POLICY_DENY };
    }
  } else if (!/^(?:SELECT|WITH|VALUES|SHOW)\b/i.test(lead)) {
    return { error: "Policy Denied: query chỉ nhận câu SELECT, WITH, VALUES hoặc SHOW.", code: EXIT.POLICY_DENY };
  }
  return { sql: trimmed, lead };
}

function parseConnectionString(connStr) {
  const parts = {};
  for (const segment of String(connStr || "").split(";")) {
    const idx = segment.indexOf("=");
    if (idx <= 0) continue;
    const k = segment.slice(0, idx).trim().toLowerCase();
    const v = segment.slice(idx + 1).trim();
    parts[k] = v;
  }
  return {
    host: parts.host || parts.server || parts["data source"] || "localhost",
    port: parts.port || "5432",
    database: parts.database || parts["initial catalog"] || "",
    user: parts.username || parts["user id"] || parts.uid || "",
    password: parts.password || parts.pwd || "",
  };
}

function findDevConnectionConfig(targetRoot, serviceName) {
  const servicesRoot = join(targetRoot, "backend", "src", "Services");
  if (!existsSync(servicesRoot)) {
    return { error: `Không tìm thấy thư mục ${servicesRoot}`, code: EXIT.DEGRADED };
  }
  const normalizedTarget = serviceName.toLowerCase().replace(/[^a-z0-9]/g, "");
  const dirs = readdirSync(servicesRoot, { withFileTypes: true }).filter((d) => d.isDirectory());
  const matched = dirs.find((d) => d.name.toLowerCase().replace(/[^a-z0-9]/g, "") === normalizedTarget);
  if (!matched) {
    return {
      error: `Service '${serviceName}' không khớp thư mục nào trong backend/src/Services (${dirs.map((d) => d.name).join(", ")})`,
      code: EXIT.INVALID_ARGS,
    };
  }
  const svcDir = join(servicesRoot, matched.name);
  const apiDir = readdirSync(svcDir, { withFileTypes: true }).find(
    (d) => d.isDirectory() && d.name.endsWith(".API"),
  );
  if (!apiDir) {
    return { error: `Không tìm thấy dự án *.API trong ${svcDir}`, code: EXIT.DEGRADED };
  }
  const devJson = join(svcDir, apiDir.name, "appsettings.Development.json");
  if (!existsSync(devJson)) {
    return { error: `Không tìm thấy ${devJson}`, code: EXIT.DEGRADED };
  }
  try {
    const raw = JSON.parse(readFileSync(devJson, "utf8"));
    const connStrings = raw?.ConnectionStrings || {};
    const connValue =
      connStrings.DefaultConnection ||
      connStrings.Default ||
      Object.values(connStrings).find((v) => typeof v === "string" && /host=|server=/i.test(v));
    if (!connValue) {
      return { error: `Không thấy ConnectionStrings trong ${devJson}`, code: EXIT.DEGRADED };
    }
    const parsed = parseConnectionString(connValue);
    const hostLower = parsed.host.toLowerCase();
    if (/prod|production|rds\.amazonaws|azure\.com/i.test(hostLower)) {
      return {
        error: `Policy Denied: từ chối host có dấu hiệu production ('${parsed.host}')`,
        code: EXIT.POLICY_DENY,
      };
    }
    return { conn: parsed, source: devJson };
  } catch (err) {
    return { error: `Không đọc được ${devJson}: ${err.message}`, code: EXIT.DEGRADED };
  }
}

function buildSqlForCommand(opts) {
  const schemaLit = `'${opts.schema}'`;
  const tableLit = opts.table ? `'${opts.table}'` : "''";

  switch (opts.command) {
    case "tables":
      return `SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = ${schemaLit} ORDER BY table_name LIMIT ${opts.limit}`;
    case "columns":
      return `SELECT ordinal_position, column_name, data_type, is_nullable, column_default FROM information_schema.columns WHERE table_schema = ${schemaLit} AND table_name = ${tableLit} ORDER BY ordinal_position LIMIT ${MAX_LIMIT}`;
    case "indexes":
      return `SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = ${schemaLit} AND tablename = ${tableLit} ORDER BY indexname LIMIT ${MAX_LIMIT}`;
    case "constraints":
      return `SELECT con.conname AS constraint_name, con.contype AS constraint_type, pg_get_constraintdef(con.oid) AS definition FROM pg_constraint con JOIN pg_class rel ON rel.oid = con.conrelid JOIN pg_namespace nsp ON nsp.oid = rel.relnamespace WHERE nsp.nspname = ${schemaLit} AND rel.relname = ${tableLit} ORDER BY con.conname LIMIT ${MAX_LIMIT}`;
    case "sample":
      return `SELECT * FROM "${opts.schema}"."${opts.table}" LIMIT ${opts.limit}`;
    case "explain": {
      const check = validateSafeSql(opts.sql, true);
      if (check.error) return check;
      const mode = opts.analyze ? "ANALYZE, BUFFERS, FORMAT JSON" : "FORMAT JSON";
      return `EXPLAIN (${mode}) ${check.sql}`;
    }
    case "query": {
      const check = validateSafeSql(opts.sql, false);
      if (check.error) return check;
      if (/^SHOW\b/i.test(check.lead)) return check.lead;
      return `SELECT * FROM (\n${check.sql}\n) AS _cogain_ro LIMIT ${opts.limit}`;
    }
    default:
      return { error: `Không hỗ trợ lệnh ${opts.command}`, code: EXIT.INVALID_ARGS };
  }
}

function redactRows(columns, rows) {
  const sensitiveIdx = new Set();
  columns.forEach((c, idx) => {
    if (SENSITIVE_COL_RE.test(c)) sensitiveIdx.add(idx);
  });
  return rows.map((row) =>
    row.map((val, idx) => (sensitiveIdx.has(idx) && val !== "" ? "[REDACTED]" : val)),
  );
}

function redactJsonValue(val) {
  if (Array.isArray(val)) return val.map(redactJsonValue);
  if (val && typeof val === "object") {
    const out = {};
    for (const [k, v] of Object.entries(val)) {
      out[k] = SENSITIVE_COL_RE.test(k) && v !== null ? "[REDACTED]" : redactJsonValue(v);
    }
    return out;
  }
  return val;
}

function buildReadOnlyEnv(conn) {
  const env = { ...process.env };
  const roOpts = `-c standard_conforming_strings=on -c default_transaction_read_only=on -c statement_timeout=${DEFAULT_TIMEOUT_MS}`;
  env.PGOPTIONS = env.PGOPTIONS ? `${env.PGOPTIONS} ${roOpts}` : roOpts;
  if (conn) {
    if (conn.host) env.PGHOST = conn.host;
    if (conn.port) env.PGPORT = conn.port;
    if (conn.database) env.PGDATABASE = conn.database;
    if (conn.user) env.PGUSER = conn.user;
    if (conn.password) env.PGPASSWORD = conn.password;
  }
  return env;
}

function runPsqlJson(sqlText, conn) {
  // Dùng -1 (--single-transaction) + SET TRANSACTION READ ONLY + -c (PQexec, không scan '\') + newline trước ') t' tránh '-- comment' nuốt ngoặc đóng.
  const wrapped = `SELECT COALESCE(json_agg(t), '[]'::json) FROM (\n${sqlText}\n) t`;
  const env = buildReadOnlyEnv(conn);
  const args = [
    "-1",
    "-X",
    "--no-psqlrc",
    "-v",
    "ON_ERROR_STOP=1",
    "-q",
    "-t",
    "-A",
    "-c",
    "SET TRANSACTION READ ONLY",
    "-c",
    `SET LOCAL statement_timeout = '${DEFAULT_TIMEOUT_MS}ms'`,
    "-c",
    wrapped,
  ];

  let stdout;
  try {
    stdout = execFileSync("psql", args, {
      env,
      encoding: "utf8",
      timeout: DEFAULT_TIMEOUT_MS + 3000,
      maxBuffer: MAX_OUTPUT_BYTES * 2,
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (err) {
    const code = err.code === "ENOENT" ? EXIT.DEGRADED : EXIT.FAIL;
    const msg = err.code === "ENOENT" ? "Không tìm thấy lệnh 'psql' trong PATH." : (err.stderr || err.message || "psql failed").trim();
    return { error: msg.slice(0, 800), code };
  }

  const trimmed = stdout.trim();
  const truncated = Buffer.byteLength(trimmed, "utf8") > MAX_OUTPUT_BYTES;
  if (truncated) {
    return {
      error: `Kết quả vượt quá giới hạn ${MAX_OUTPUT_BYTES} bytes. Hãy thu hẹp --limit hoặc cột SELECT.`,
      code: EXIT.FAIL,
    };
  }
  try {
    const rows = JSON.parse(trimmed || "[]");
    const redacted = Array.isArray(rows) ? rows.map(redactJsonValue) : rows;
    return { rows: redacted };
  } catch {
    return { raw: trimmed };
  }
}

function emit(opts, payload, exitCode) {
  if (opts?.json) {
    process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
  } else if (payload.error) {
    process.stderr.write(`✖ ${payload.error}\n`);
  } else {
    console.log(JSON.stringify(payload, null, 2));
  }
  process.exit(exitCode);
}

function main() {
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(EXIT.OK);
  }
  if (parsed.error) {
    const wantsJson = process.argv.includes("--json");
    emit(
      { json: wantsJson },
      {
        schema_version: SCHEMA_VERSION,
        status: parsed.code === EXIT.POLICY_DENY ? "blocked" : "invalid_args",
        error: parsed.error,
        scope: {},
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "not_run" },
      },
      parsed.code,
    );
  }

  const { opts } = parsed;
  const rootRes = resolveTargetRoot(opts.root);
  if (rootRes.error) {
    emit(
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
      rootRes.code,
    );
  }

  const sqlOrErr = buildSqlForCommand(opts);
  if (typeof sqlOrErr === "object" && sqlOrErr.error) {
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: sqlOrErr.code === EXIT.POLICY_DENY ? "blocked" : "invalid_args",
        error: sqlOrErr.error,
        scope: { command: opts.command, service: opts.service || "env-pg" },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "blocked" },
      },
      sqlOrErr.code,
    );
  }

  let conn = null;
  let sourceLabel = "env-pg";
  if (!opts.envPg) {
    const cfg = findDevConnectionConfig(rootRes.root, opts.service);
    if (cfg.error) {
      emit(
        opts,
        {
          schema_version: SCHEMA_VERSION,
          status: cfg.code === EXIT.POLICY_DENY ? "blocked" : "degraded",
          error: cfg.error,
          scope: { command: opts.command, service: opts.service },
          findings: [],
          changes: [],
          skipped: [],
          verification: { status: "blocked" },
        },
        cfg.code,
      );
    }
    conn = cfg.conn;
    sourceLabel = cfg.source;
  }

  // Không hỗ trợ json_agg cho EXPLAIN/SHOW trực tiếp -> dùng psql -1 với SET TRANSACTION READ ONLY
  if (opts.command === "explain" || /^SHOW\b/i.test(sqlOrErr)) {
    const env = buildReadOnlyEnv(conn);
    try {
      const out = execFileSync(
        "psql",
        [
          "-1",
          "-X",
          "--no-psqlrc",
          "-v",
          "ON_ERROR_STOP=1",
          "-q",
          "-t",
          "-A",
          "-c",
          "SET TRANSACTION READ ONLY",
          "-c",
          `SET LOCAL statement_timeout = '${DEFAULT_TIMEOUT_MS}ms'`,
          "-c",
          sqlOrErr,
        ],
        {
          env,
          encoding: "utf8",
          timeout: DEFAULT_TIMEOUT_MS + 3000,
          maxBuffer: MAX_OUTPUT_BYTES,
          stdio: ["ignore", "pipe", "pipe"],
        },
      ).trim();
      let parsedOut = out;
      if (opts.command === "explain") {
        try {
          parsedOut = JSON.parse(out);
        } catch {
          /* keep string */
        }
      }
      emit(
        opts,
        {
          schema_version: SCHEMA_VERSION,
          status: "ok",
          scope: { command: opts.command, service: opts.service || "env-pg", config_source: sourceLabel },
          findings: Array.isArray(parsedOut) ? parsedOut : [{ result: parsedOut }],
          changes: [],
          skipped: [],
          verification: { status: "read_only_transaction", note: "Đã thực thi qua psql -1 + SET TRANSACTION READ ONLY + PGOPTIONS read-only" },
        },
        EXIT.OK,
      );
    } catch (err) {
      const code = err.code === "ENOENT" ? EXIT.DEGRADED : EXIT.FAIL;
      emit(
        opts,
        {
          schema_version: SCHEMA_VERSION,
          status: code === EXIT.DEGRADED ? "degraded" : "failed",
          error: (err.stderr || err.message || "psql error").toString().slice(0, 800),
          scope: { command: opts.command, service: opts.service || "env-pg" },
          findings: [],
          changes: [],
          skipped: [],
          verification: { status: "failed" },
        },
        code,
      );
    }
  }

  const res = runPsqlJson(sqlOrErr, conn);
  if (res.error) {
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: res.code === EXIT.DEGRADED ? "degraded" : "failed",
        error: res.error,
        scope: { command: opts.command, service: opts.service || "env-pg", config_source: sourceLabel },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "failed" },
      },
      res.code,
    );
  }

  emit(
    opts,
    {
      schema_version: SCHEMA_VERSION,
      status: "ok",
      scope: {
        command: opts.command,
        service: opts.service || "env-pg",
        schema: opts.schema,
        table: opts.table || undefined,
        limit: opts.limit,
        config_source: sourceLabel,
      },
      findings: res.rows || [],
      changes: [],
      skipped: [],
      verification: {
        status: "read_only_transaction",
        note: "Đã thực thi qua psql -1 + SET TRANSACTION READ ONLY với timeout 5s và redact cột nhạy cảm.",
      },
    },
    EXIT.OK,
  );
}

main();

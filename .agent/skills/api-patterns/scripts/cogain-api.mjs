#!/usr/bin/env node
/**
 * Cogain GET-only API Probe CLI (loopback dev only, no-redirect, secret redaction).
 *
 * Dùng:
 *   node .agent/skills/api-patterns/scripts/cogain-api.mjs get --url http://localhost:5000/api/... [--check-autofilter] [--json]
 */

import { existsSync, readFileSync } from "node:fs";

const SCHEMA_VERSION = 1;
const DEFAULT_TIMEOUT_MS = 10_000;
const MAX_TIMEOUT_MS = 30_000;
const MAX_BODY_BYTES = 64 * 1024;
const ALLOWED_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]"]);
const ALLOWED_PORT_RANGES = [
  [3001, 3007],
  [5000, 5999],
  [7000, 7999],
  [8000, 8999],
];
const AUTOFILTER_KEYS = new Set(["Filters", "Sorts", "Page", "PageSize"]);
const SENSITIVE_HEADER_RE =
  /^(?:authorization|cookie|set-cookie|proxy-authorization|.*(?:token|secret|key|auth|session|credential).*)$/i;
const SENSITIVE_FIELD_RE = /(?:password|passwd|pwd|secret|token|api[-_]?key|private[-_]?key|credential|salt)/i;

const EXIT = {
  OK: 0,
  FAIL: 1,
  POLICY_DENY: 2,
  DEGRADED: 3,
  INVALID_ARGS: 4,
};

function printHelp() {
  console.log(`Cogain GET-only API Probe CLI (loopback dev only, không theo redirect, redact secret)

Cách dùng:
  node .agent/skills/api-patterns/scripts/cogain-api.mjs get --url <http://localhost:PORT/path> [options]

Options:
  --url <url>          URL đích (chỉ HTTP loopback và port dev cho phép; cấm user:pass@ trong URL)
  --employee-id <id>   Tùy chọn header X-Employee-Id cho kiểm thử phạm vi
  --timeout-ms <ms>    Timeout HTTP (mặc định 10000, tối đa 30000)
  --check-autofilter   Kiểm tra query params có tuân chuẩn AutoFilter (Filters/Sorts/Page/PageSize)
  --json               Xuất đúng 1 JSON document ra stdout
  -h, --help           Hiển thị trợ giúp và thoát 0

Xác thực (tùy chọn):
  - Đọc Bearer token từ env COGAIN_API_TOKEN hoặc file trong COGAIN_API_TOKEN_FILE (không bao giờ nhận token qua argv).
  - Tự động đặt redirect: 'error' và giới hạn body <= 64 KiB.`);
}

function isAllowedPort(portNum) {
  return ALLOWED_PORT_RANGES.some(([min, max]) => portNum >= min && portNum <= max);
}

function validateUrl(rawUrl) {
  let u;
  try {
    u = new URL(rawUrl);
  } catch {
    return { error: `URL không hợp lệ: ${rawUrl}`, code: EXIT.INVALID_ARGS };
  }
  if (u.username || u.password) {
    return { error: "Policy Denied (R5): cấm nhúng credential trong URL.", code: EXIT.POLICY_DENY };
  }
  if (u.protocol !== "http:") {
    return { error: `Policy Denied: chỉ cho phép HTTP loopback cục bộ (nhận '${u.protocol}').`, code: EXIT.POLICY_DENY };
  }
  if (!ALLOWED_HOSTS.has(u.hostname)) {
    return {
      error: `Policy Denied: host '${u.hostname}' không nằm trong danh sách loopback được phép (localhost, 127.0.0.1, [::1]).`,
      code: EXIT.POLICY_DENY,
    };
  }
  const port = Number(u.port || 80);
  if (!isAllowedPort(port)) {
    return {
      error: `Policy Denied: port ${port} ngoài dải dev Cogain được phép (3001-3007, 5000-5999, 7000-7999, 8000-8999).`,
      code: EXIT.POLICY_DENY,
    };
  }
  return { url: u };
}

function skipJsonValueSpan(text, startIdx) {
  let i = startIdx;
  while (i < text.length && /\s/.test(text[i])) i += 1;
  if (i >= text.length) return text.length;
  const ch = text[i];
  if (ch === '"') {
    i += 1;
    while (i < text.length) {
      if (text[i] === "\\") {
        i += 2;
      } else if (text[i] === '"') {
        return i + 1;
      } else {
        i += 1;
      }
    }
    return text.length;
  }
  if (ch === "{" || ch === "[") {
    let depth = 0;
    let inString = false;
    while (i < text.length) {
      const c = text[i];
      if (inString) {
        if (c === "\\") {
          i += 2;
          continue;
        }
        if (c === '"') inString = false;
        i += 1;
        continue;
      }
      if (c === '"') inString = true;
      else if (c === "{" || c === "[") depth += 1;
      else if (c === "}" || c === "]") {
        depth -= 1;
        if (depth === 0) return i + 1;
      }
      i += 1;
    }
    return text.length;
  }
  const scalar = text.slice(i).match(/^[-+0-9A-Za-z._]+/);
  return scalar ? i + scalar[0].length : i + 1;
}

function redactJsonLikeKeyValues(text) {
  let out = "";
  let pos = 0;
  const keyColonRe = /"((?:\\.|[^"\\])*)"\s*:\s*/g;
  keyColonRe.lastIndex = 0;
  while (pos < text.length) {
    keyColonRe.lastIndex = pos;
    const m = keyColonRe.exec(text);
    if (!m) {
      out += text.slice(pos);
      break;
    }
    const keyName = m[1];
    const colonEnd = m.index + m[0].length;
    if (!SENSITIVE_FIELD_RE.test(keyName)) {
      out += text.slice(pos, colonEnd);
      pos = colonEnd;
      continue;
    }
    const valEnd = skipJsonValueSpan(text, colonEnd);
    out += text.slice(pos, colonEnd) + '"[REDACTED]"';
    pos = valEnd;
  }
  return out;
}

function redactPlainText(text) {
  return redactJsonLikeKeyValues(String(text ?? ""))
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, "Bearer [REDACTED]")
    .replace(/\bBasic\s+[A-Za-z0-9+/=]+/gi, "Basic [REDACTED]")
    .replace(/\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{6,}\b/g, "[REDACTED_JWT]")
    .replace(/\b(?:glpat-[A-Za-z0-9_-]{10,}|ghp_[A-Za-z0-9]{10,}|github_pat_[A-Za-z0-9_]{10,}|sk-[A-Za-z0-9]{10,}|AKIA[0-9A-Z]{16})\b/g, "[REDACTED]")
    .replace(/\b((?:password|passwd|pwd|secret|token|api[-_]?key|access[-_]?token|refresh[-_]?token)\s*=\s*)[^\s&;"']+/gi, "$1[REDACTED]");
}

function redactObject(val, depth = 0) {
  if (val === null || val === undefined) return val;
  if (typeof val === "string") return redactPlainText(val);
  if (typeof val !== "object") return val;
  if (depth > 8) return "[REDACTED_MAX_DEPTH]";
  if (Array.isArray(val)) return val.map((item) => redactObject(item, depth + 1));
  const out = {};
  for (const [k, v] of Object.entries(val)) {
    out[k] = SENSITIVE_FIELD_RE.test(k) && v !== null ? "[REDACTED]" : redactObject(v, depth + 1);
  }
  return out;
}

function redactHeaders(headers) {
  const out = {};
  for (const [k, v] of headers.entries()) {
    out[k] = SENSITIVE_HEADER_RE.test(k) ? "[REDACTED]" : v;
  }
  return out;
}

function parseArgs(argv) {
  if (argv.includes("--help") || argv.includes("-h")) return { help: true };

  for (const raw of argv) {
    if (/^--?(?:token|bearer|password|secret|auth|cookie)(?:=|$)/i.test(raw)) {
      return {
        error: "Policy Denied (R5): cấm truyền token/secret qua argv. Dùng COGAIN_API_TOKEN hoặc COGAIN_API_TOKEN_FILE.",
        code: EXIT.POLICY_DENY,
      };
    }
  }

  const command = argv[0];
  if (command !== "get") {
    return { error: `Subcommand không hợp lệ '${command || ""}'. Chỉ hỗ trợ: get`, code: EXIT.INVALID_ARGS };
  }

  const opts = {
    command,
    url: null,
    employeeId: null,
    timeoutMs: DEFAULT_TIMEOUT_MS,
    checkAutoFilter: false,
    json: false,
  };

  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--check-autofilter") opts.checkAutoFilter = true;
    else if (arg === "--url" && argv[i + 1]) opts.url = argv[++i];
    else if (arg === "--employee-id" && argv[i + 1]) opts.employeeId = argv[++i];
    else if (arg === "--timeout-ms" && argv[i + 1]) {
      const ms = Number.parseInt(argv[++i], 10);
      if (!Number.isFinite(ms) || ms < 500 || ms > MAX_TIMEOUT_MS) {
        return { error: `--timeout-ms phải nằm trong 500..${MAX_TIMEOUT_MS}.`, code: EXIT.INVALID_ARGS };
      }
      opts.timeoutMs = ms;
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }

  if (!opts.url) {
    return { error: "Thiếu --url <http://localhost:PORT/path>.", code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function checkAutoFilterParams(url) {
  const warnings = [];
  for (const key of url.searchParams.keys()) {
    if (!AUTOFILTER_KEYS.has(key)) {
      warnings.push({
        param: key,
        reason: `Tham số '${key}' nằm ngoài chuẩn AutoFilter (Filters, Sorts, Page, PageSize); dễ bị backend bỏ qua nếu controller dùng AutoFilter mặc định.`,
      });
    }
  }
  return warnings;
}

function loadOptionalToken() {
  if (process.env.COGAIN_API_TOKEN) return process.env.COGAIN_API_TOKEN.trim();
  const file = process.env.COGAIN_API_TOKEN_FILE;
  if (file && existsSync(file)) {
    return readFileSync(file, "utf8").trim() || null;
  }
  return null;
}

function emit(opts, payload, exitCode) {
  const flushAndExit = (stream, text) => {
    stream.write(text, () => process.exit(exitCode));
  };
  if (opts?.json) {
    flushAndExit(process.stdout, `${JSON.stringify(payload, null, 2)}\n`);
    return;
  }
  if (payload.error) {
    flushAndExit(process.stderr, `✖ ${payload.error}\n`);
    return;
  }
  flushAndExit(process.stdout, `${JSON.stringify(payload, null, 2)}\n`);
}

async function main() {
  const parsed = parseArgs(process.argv.slice(2));
  if (parsed.help) {
    printHelp();
    process.exit(EXIT.OK);
  }
  if (parsed.error) {
    emit(
      { json: process.argv.includes("--json") },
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
  const urlCheck = validateUrl(opts.url);
  if (urlCheck.error) {
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: urlCheck.code === EXIT.POLICY_DENY ? "blocked" : "invalid_args",
        error: urlCheck.error,
        scope: { url: opts.url },
        findings: [],
        changes: [],
        skipped: [],
        verification: { status: "blocked" },
      },
      urlCheck.code,
    );
  }

  const autoFilterWarnings = opts.checkAutoFilter ? checkAutoFilterParams(urlCheck.url) : [];
  const headers = { Accept: "application/json" };
  const token = loadOptionalToken();
  if (token) headers.Authorization = `Bearer ${token}`;
  if (opts.employeeId) headers["X-Employee-Id"] = opts.employeeId;

  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), opts.timeoutMs);
  const startMs = Date.now();
  try {
    const res = await fetch(urlCheck.url.href, {
      method: "GET",
      headers,
      redirect: "error",
      signal: controller.signal,
    });
    const chunks = [];
    let totalBytes = 0;
    let truncated = false;
    if (res.body) {
      const reader = res.body.getReader();
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        const remaining = MAX_BODY_BYTES - totalBytes;
        if (value.byteLength > remaining) {
          chunks.push(Buffer.from(value.subarray(0, Math.max(0, remaining))));
          totalBytes += value.byteLength;
          truncated = true;
          try {
            await reader.cancel();
          } catch {
            /* Node undici có thể ném AbortError khi đóng stream sớm sau khi đủ MAX_BODY_BYTES */
          }
          break;
        }
        chunks.push(Buffer.from(value));
        totalBytes += value.byteLength;
      }
    }
    const sliced = Buffer.concat(chunks);
    const rawText = sliced.toString("utf8");
    let body = redactPlainText(rawText);
    try {
      body = redactObject(JSON.parse(rawText));
    } catch {
      /* plain text or truncated JSON body redacted above */
    }
    const elapsedMs = Date.now() - startMs;
    const exitCode = res.ok ? EXIT.OK : EXIT.FAIL;
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: res.ok ? "ok" : "http_error",
        scope: {
          method: "GET",
          origin: urlCheck.url.origin,
          pathname: urlCheck.url.pathname,
          elapsed_ms: elapsedMs,
        },
        findings: [
          {
            http_status: res.status,
            headers: redactHeaders(res.headers),
            truncated,
            bytes: sliced.byteLength,
            body,
            autofilter_warnings: autoFilterWarnings,
          },
        ],
        changes: [],
        skipped: [],
        verification: { status: res.ok ? "verified_get" : "failed" },
      },
      exitCode,
    );
  } catch (err) {
    const isRedirectOrAbort = err?.name === "AbortError" || /redirect/i.test(String(err?.message));
    emit(
      opts,
      {
        schema_version: SCHEMA_VERSION,
        status: isRedirectOrAbort ? "blocked" : "failed",
        error: `GET thất bại: ${err.message}`,
        scope: { origin: urlCheck.url.origin, pathname: urlCheck.url.pathname },
        findings: [{ autofilter_warnings: autoFilterWarnings }],
        changes: [],
        skipped: [],
        verification: { status: "failed" },
      },
      EXIT.FAIL,
    );
  } finally {
    clearTimeout(timer);
  }
}

await main();

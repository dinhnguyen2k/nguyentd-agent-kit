#!/usr/bin/env node
/**
 * Cogain Dispatch Pre-Flight & Disjoint Slice Checker CLI (chỉ đọc).
 * - Kiểm đủ allowed_paths + acceptance trước khi giao việc specialist (chống dispatch-gate-deny).
 * - Đối chiếu write_paths / deny_write_paths trong .agent/contracts/agent-registry.json.
 * - Kiểm toán học 0 chồng lấn giữa các slice song song + cảnh báo shared registration hotfiles.
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync } from "node:fs";
import { isAbsolute, join, posix, resolve } from "node:path";

const SCHEMA_VERSION = 1;
const HOTFILE_RE = /(?:DbContext\.cs$|Program\.cs$|ServiceExtensions\.cs$|ConfigureServices\.cs$)/;
const EXIT = { OK: 0, FAIL: 1, POLICY_DENY: 2, DEGRADED: 3, INVALID_ARGS: 4 };

function printHelp() {
  console.log(`Cogain Dispatch Pre-Flight & Disjoint Slice Checker CLI (chỉ đọc)

Cách dùng:
  node .agent/skills/orchestrate/scripts/check-dispatch.mjs validate --role <backend-specialist|frontend-specialist> --paths-a <csv> [--paths-b <csv>] [--acceptance "..."] [--json]
  node .agent/skills/orchestrate/scripts/check-dispatch.mjs validate --brief <file.md> [--role <role>] [--json]

Options:
  --role <name>        Role specialist dự kiến giao (mặc định tự suy từ brief hoặc bắt buộc nếu dùng --paths-a)
  --paths-a <csv>      Danh sách allowed_paths của slice A
  --paths-b <csv>      Danh sách allowed_paths của slice B (kiểm giao nhau song song)
  --acceptance <text>  Tiêu chí nghiệm thu (kiểm đầy đủ trước dispatch)
  --brief <file>       Đọc brief từ file (trích allowed_paths & acceptance)
  --root <dir>         Thư mục gốc checkout đích
  --json               Xuất đúng 1 JSON document ra stdout
  -h, --help           Hiển thị trợ giúp và thoát 0`);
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
  if (command !== "validate") {
    return { error: `Subcommand không hợp lệ '${command || ""}'. Chỉ hỗ trợ: validate`, code: EXIT.INVALID_ARGS };
  }
  const opts = { command, role: null, pathsA: [], pathsB: [], acceptance: null, brief: null, root: null, json: false };
  for (let i = 1; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--json") opts.json = true;
    else if (arg === "--role" && argv[i + 1]) opts.role = argv[++i];
    else if (arg === "--brief" && argv[i + 1]) opts.brief = argv[++i];
    else if (arg === "--acceptance" && argv[i + 1]) opts.acceptance = argv[++i];
    else if (arg === "--root" && argv[i + 1]) opts.root = argv[++i];
    else if (arg === "--paths-a" && argv[i + 1]) {
      opts.pathsA.push(...argv[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else if (arg === "--paths-b" && argv[i + 1]) {
      opts.pathsB.push(...argv[++i].split(",").map((s) => s.trim()).filter(Boolean));
    } else {
      return { error: `Tham số không hợp lệ hoặc thiếu giá trị: ${arg}`, code: EXIT.INVALID_ARGS };
    }
  }
  if (!opts.brief && opts.pathsA.length === 0) {
    return { error: "Cần truyền --brief <file> hoặc --paths-a <csv>.", code: EXIT.INVALID_ARGS };
  }
  if (opts.pathsA.length > 0 && !opts.role) {
    return { error: "Khi truyền --paths-a bắt buộc phải truyền --role <agent-name>.", code: EXIT.INVALID_ARGS };
  }
  return { opts };
}

function globToRegExp(glob) {
  let out = "";
  for (let i = 0; i < glob.length; i += 1) {
    const ch = glob[i];
    if (ch === "*") {
      if (glob[i + 1] === "*" && glob[i + 2] === "/") {
        out += "(?:.+/)?";
        i += 2;
      } else if (glob[i + 1] === "*") {
        out += ".*";
        i += 1;
      } else {
        out += "[^/]*";
      }
    } else if (ch === "?") {
      out += "[^/]";
    } else {
      out += ch.replace(/[.+^${}()|[\]\\]/g, "\\$&");
    }
  }
  return new RegExp(`^${out}$`);
}

function normalizePathPattern(p) {
  const cleaned = String(p || "").trim().replace(/\\/g, "/").replace(/\/+/g, "/");
  if (!cleaned) return "";
  return posix.normalize(cleaned).replace(/^\.\//, "").replace(/\/+$/, "");
}

function getStaticPrefix(p) {
  const parts = p.split("/");
  const staticParts = [];
  for (const part of parts) {
    if (/[*?]/.test(part)) break;
    staticParts.push(part);
  }
  return staticParts.join("/");
}

function getWildcardFileExtension(p) {
  // Chỉ trích phần mở rộng khi tên file thật sự là bộ lọc wildcard (vd *.tsx, **/*.cs), tránh nhận nhầm thư mục như ServiceDesk.API
  const base = p.split("/").pop() || "";
  const m = base.match(/^\*\.([A-Za-z0-9]+)$/);
  return m ? `.${m[1].toLowerCase()}` : null;
}

function segmentIntersects(segA, segB) {
  const reA = globToRegExp(segA);
  const reB = globToRegExp(segB);
  if (!/[*?]/.test(segB)) return reA.test(segB);
  if (!/[*?]/.test(segA)) return reB.test(segA);
  return true;
}

function explicitPatternHitsDeny(p, denyGlob) {
  // Kiểm các mẫu rõ ràng đánh trúng đường dẫn deny: bare dir, parent glob phủ lên static prefix của deny, hoặc mid-segment wildcard trùng tên deny token (vd *igrations, backend/*/Services).
  const pParts = p.split("/");
  const dParts = denyGlob.split("/");
  const checkSegs = (pi, di) => {
    while (pi < pParts.length && di < dParts.length) {
      const ps = pParts[pi];
      const ds = dParts[di];
      if (ds === "**") {
        // Bỏ qua trailing /** cuối cùng của deny nếu các token cố định trước đó đã khớp; nếu sau ** còn segment deny cố định (vd Migrations), kiểm xem p có segment trùng không
        if (di === dParts.length - 1) return true;
        for (let k = pi; k < pParts.length; k += 1) {
          if (pParts[k] === "**") continue;
          if (checkSegs(k, di + 1)) return true;
        }
        return false;
      }
      if (ps === "**") {
        // Trailing /** trên thư mục tính năng không tự bị coi là chạm wildcard deny; chỉ chặn khi static prefix của p phủ lên static prefix của deny (xử lý riêng)
        return false;
      }
      if (!segmentIntersects(ps, ds)) return false;
      pi += 1;
      di += 1;
    }
    return di >= dParts.length || (di === dParts.length - 1 && dParts[di] === "**");
  };
  return checkSegs(0, 0);
}

function matchesAny(p, globs) {
  return (globs || []).some((g) => globToRegExp(g).test(p));
}

function pathsOverlap(rawA, rawB) {
  const a = normalizePathPattern(rawA);
  const b = normalizePathPattern(rawB);
  if (!a || !b) return false;
  const wExtA = getWildcardFileExtension(a);
  const wExtB = getWildcardFileExtension(b);
  if (wExtA && wExtB && wExtA !== wExtB) return false;

  const aWild = /[*?]/.test(a);
  const bWild = /[*?]/.test(b);
  if (!aWild && !bWild) {
    return a === b || a.startsWith(`${b}/`) || b.startsWith(`${a}/`);
  }
  if (aWild && !bWild) {
    if (globToRegExp(a).test(b) || globToRegExp(a).test(`${b}/__probe__`)) return true;
    // Nếu b có extension cụ thể (file) mà glob a không khớp trực tiếp, kiểm xem b có nằm là file cố định bị a phủ qua thư mục không
    const bLooksFile = /\.[A-Za-z0-9]{1,8}$/.test(b.split("/").pop() || "") && !/\.API$/i.test(b);
    if (bLooksFile) return false;
  }
  if (bWild && !aWild) {
    if (globToRegExp(b).test(a) || globToRegExp(b).test(`${a}/__probe__`)) return true;
    const aLooksFile = /\.[A-Za-z0-9]{1,8}$/.test(a.split("/").pop() || "") && !/\.API$/i.test(a);
    if (aLooksFile) return false;
  }
  const prefA = getStaticPrefix(a);
  const prefB = getStaticPrefix(b);
  return (
    prefA === "" ||
    prefB === "" ||
    prefA === prefB ||
    prefA.startsWith(`${prefB}/`) ||
    prefB.startsWith(`${prefA}/`)
  );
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
  const targetRoot = rootRes.root;
  const regPath = join(targetRoot, ".agent", "contracts", "agent-registry.json");
  if (!existsSync(regPath)) {
    console.error(`✖ Thiếu ${regPath}`);
    process.exit(EXIT.DEGRADED);
  }
  const registry = JSON.parse(readFileSync(regPath, "utf8"));

  let role = opts.role;
  let pathsA = [...opts.pathsA];
  let hasAcceptance = Boolean(opts.acceptance && opts.acceptance.trim());
  if (opts.brief) {
    const absBrief = isAbsolute(opts.brief) ? resolve(opts.brief) : resolve(targetRoot, opts.brief);
    if (!existsSync(absBrief)) {
      console.error(`✖ Không tìm thấy --brief: ${opts.brief}`);
      process.exit(EXIT.INVALID_ARGS);
    }
    const briefText = readFileSync(absBrief, "utf8");
    if (!role) {
      const mRole = briefText.match(/(?:^|\n)\s*role\s*:\s*([a-z0-9_-]+)/i);
      if (mRole) role = mRole[1].trim();
    }
    const allowedLines = briefText.match(/(?:^|\n)\s*(?:[-*]\s*)?\*{0,2}allowed_paths\*{0,2}\s*:\s*([^\n]*(?:\n[ \t]+-\s+[^\n]+)*)/i);
    if (allowedLines && pathsA.length === 0) {
      const rawBlock = allowedLines[1];
      const bulletItems = [...rawBlock.matchAll(/^\s*-\s+([^\n]+)/gm)].map((m) => m[1].replace(/[`"']/g, "").trim());
      if (bulletItems.length > 0) {
        pathsA = bulletItems.filter(Boolean);
      } else {
        pathsA = rawBlock
          .replace(/[\[\]`"']/g, "")
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean);
      }
    }
    const acceptInline = briefText.match(/(?:^|\n)[ \t]*(?:[-*][ \t]*)?\*{0,2}acceptance\*{0,2}[ \t]*:[ \t]*\*{0,2}[ \t]*([^\n]*)/i);
    if (acceptInline) {
      const cleanedInline = acceptInline[1].replace(/\*{1,2}[ \t]*$/, "").trim();
      if (cleanedInline.length > 0) {
        hasAcceptance = true;
      } else {
        const afterMatch = briefText.slice(acceptInline.index + acceptInline[0].length);
        const nextLineMatch = afterMatch.match(/^\n([ \t]+(?:-[ \t]*|[A-Za-z0-9_*`\[][^\n]*))/);
        if (nextLineMatch && nextLineMatch[1].trim().length > 0) {
          hasAcceptance = true;
        }
      }
    }
  }

  const issues = [];
  if (!role) issues.push({ level: "error", rule: "dispatch-role", message: "Thiếu role specialist (--role hoặc role: trong brief)." });
  if (pathsA.length === 0) issues.push({ level: "error", rule: "dispatch-allowed-paths", message: "Thiếu allowed_paths." });
  if (!hasAcceptance) issues.push({ level: "error", rule: "dispatch-acceptance", message: "Thiếu tiêu chí nghiệm thu (acceptance)." });

  const normalizedPathsA = pathsA.map(normalizePathPattern);
  const normalizedPathsB = opts.pathsB.map(normalizePathPattern);
  for (const np of [...normalizedPathsA, ...normalizedPathsB]) {
    if (np.startsWith("..") || np.startsWith("/") || /^[A-Za-z]:/.test(np) || np.startsWith("~")) {
      issues.push({ level: "error", rule: "path-traversal-outside-repo", message: `Đường dẫn ngoài repo root không hợp lệ: '${np}'.` });
    }
  }

  if (role) {
    const agent = (registry.agents || []).find((a) => a.name === role);
    if (!agent) {
      issues.push({ level: "error", rule: "unknown-role", message: `Role '${role}' không có trong agent-registry.json.` });
    } else if (agent.write_paths.length === 0) {
      issues.push({ level: "error", rule: "R4-zero-write-paths", message: `Role '${role}' không có quyền ghi vào mã nguồn (write_paths rỗng).` });
    } else {
      for (const p of normalizedPathsA) {
        const bareDir = p.replace(/\/+\*\*?$/, "").replace(/\/+$/, "");
        const clean = p.replace(/\/+\*\*?$/, "/dummy");
        if (!matchesAny(clean, agent.write_paths)) {
          issues.push({ level: "error", rule: "R4-outside-write-path", message: `'${p}' nằm ngoài write_paths của '${role}'.` });
        }
        const denyGlobs = agent.deny_write_paths || [];
        const pReg = /[*?]/.test(p) ? globToRegExp(p) : null;
        const hitsDeny =
          matchesAny(clean, denyGlobs) ||
          matchesAny(`${bareDir}/__probe__.cs`, denyGlobs) ||
          denyGlobs.some((dg) => {
            const dPref = getStaticPrefix(dg);
            if (pReg && dPref && (pReg.test(dPref) || pReg.test(`${dPref}/__probe__.cs`))) return true;
            return explicitPatternHitsDeny(p, dg);
          });
        if (hitsDeny) {
          issues.push({ level: "error", rule: "R4-deny-write-path", message: `'${p}' nằm trong hoặc phủ vào deny_write_paths của '${role}'.` });
        }
      }
    }
  }

  const overlaps = [];
  for (const pa of normalizedPathsA) {
    for (const pb of normalizedPathsB) {
      if (pathsOverlap(pa, pb)) overlaps.push({ a: pa, b: pb });
    }
    if (HOTFILE_RE.test(pa)) {
      issues.push({ level: "warning", rule: "shared-registration-hotfile", message: `'${pa}' là file đăng ký dùng chung, tránh chia nhiều slice ghi đồng thời.` });
    }
  }
  for (const ov of overlaps) {
    issues.push({ level: "error", rule: "non-disjoint-parallel-paths", message: `Chồng lấn phạm vi song song: '${ov.a}' <-> '${ov.b}'.` });
  }

  const hasErrors = issues.some((i) => i.level === "error");
  const payload = {
    schema_version: SCHEMA_VERSION,
    status: hasErrors ? "blocked" : "ok",
    scope: { role, paths_a: normalizedPathsA, paths_b: normalizedPathsB, has_acceptance: hasAcceptance },
    findings: issues,
    changes: [],
    skipped: [],
    verification: { status: hasErrors ? "dispatch_blocked" : "dispatch_ready" },
  };
  console.log(JSON.stringify(payload, null, 2));
  process.exit(hasErrors ? EXIT.POLICY_DENY : EXIT.OK);
}

main();

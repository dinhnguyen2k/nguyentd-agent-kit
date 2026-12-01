#!/usr/bin/env node
/**
 * Cogain Agent Boundary Guard - In-process engine + PreToolUse hook + CLI.
 *
 * Chặn ở tầng tool-calling, không phụ thuộc lời dặn trong prompt.
 * Nguồn sự thật duy nhất: `.agent/contracts/agent-registry.json`.
 *
 * Các luật được thực thi:
 *   R1 test-runner      - lệnh chạy test suite chỉ dành cho `verifier` / `test-author`.
 *   R2 test-write       - ghi vào cây test (qua Edit/Write hoặc shell) chỉ dành cho `test-author`.
 *   R3 self-protect     - sửa chính file cấu hình enforcement chỉ dành cho `maintainer`.
 *   R4 write-boundary   - giới hạn đường dẫn ghi theo danh tính subagent/env.
 *   R5 secret-inline    - credential viết literal trên dòng lệnh, chặn mọi role.
 *   R6 db-destructive   - drop/truncate/delete không WHERE trên DB, chặn mọi role.
 *   R7 migration-write  - cấm tự viết/sửa file migration/snapshot EF Core.
 *   R8 build-runner     - build/typecheck chỉ khi user yêu cầu; role được phép theo registry.
 *   R9 migration-runner - cấm chạy trực tiếp dotnet ef migrations add/remove, database update, update-db; sinh migration chỉ qua ./dev.sh add-migration.
 *   R10 code-conventions - chặn mẫu code frontend bị cấm (@shared barrel, .uuid(), .catch('')).
 *
 * Fail-open có chủ đích: lỗi nội bộ của guard không làm hỏng tool call.
 * Mọi lần deny đều ghi `.agent/reports/boundary-guard.log`.
 */

import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const DEFAULT_ROOT = resolve(HERE, "..", "..");
const ROLE_TTL_MS = 14 * 60 * 60 * 1000;
const DEFAULT_ROLE = "implementer";
const PRIVILEGED_INLINE_ROLES = new Set(["verifier", "test-author", "maintainer"]);
const NON_SERVICE_BACKEND_NAMESPACES = new Set([
  "Infrastructure",
  "BuildingBlocks",
  "Contracts",
  "Shared",
  "Common",
  "System",
  "Microsoft",
  "Cogain",
]);
const SHELL_QUOTE_RE = /"(?:[^"\\]|\\.)*"|'[^']*'/g;
const EXEC_WRAPPER_BEFORE_QUOTE_RE =
  /(?:(?:^|[;&|(`])\s*(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*(?:bash|sh|zsh)\s+(?:-[a-zA-Z]+\s+)*-[a-zA-Z]*c\s*|\b(?:eval|execSync|spawnSync|exec|system)\s*\(?\s*)$/;
const READONLY_INTERPRETER_MUTATION_RE =
  /\b(?:open\s*\([^)]*,\s*['"][wax+]|write_text\s*\(|write_bytes\s*\(|writeFileSync\s*\(|writeFile\s*\(|appendFileSync\s*\(|appendFile\s*\(|unlinkSync\s*\(|unlink\s*\(|rmSync\s*\(|rmdirSync\s*\(|mkdirSync\s*\(|renameSync\s*\(|copyFileSync\s*\(|shutil\s*\.|os\s*\.\s*(?:remove|unlink|rmdir|rename|replace|system|popen)|subprocess\b|child_process\b)/;
const registryCache = new Map();
const expiredRoleLogged = new Set();

const HEREDOC_BODY_RE = /(<<-?[ \t]*(['"])([A-Za-z_]\w*)\2)([^\n]*)\n[\s\S]*?\n[ \t]*\3[ \t]*(?=\n|$)/g;
const HEREDOC_INTERPRETER_RE =
  /^\s*(?:(?:env|sudo|nohup|time)\s+|[A-Za-z_]\w*=\S+\s+)*(?:(?:\S*\/)?(?:bash|sh|zsh|dash|ksh)\b|source\b|\.\s|eval\b|python3?\b|perl\b|ruby\b|xargs\b|ssh\b|node\s*$|node\s+-(?:\s|e\b|-eval\b|p\b))/;
const HEREDOC_PIPE_INTERPRETER_RE = /\|\s*(?:\S*\/)?(?:bash|sh|zsh|dash|python3?|node|perl|ruby)\b/;

/** Bỏ thân heredoc delimiter có nháy (`<<'EOF'`) là dữ liệu thuần (mô tả MR, commit body) để chữ `dotnet build` trong văn bản không bị tính là lệnh; giữ nguyên khi heredoc nạp vào shell/interpreter. */
function stripHeredocDataBodies(raw) {
  return raw.replace(HEREDOC_BODY_RE, (match, head, _quote, _id, rest, offset) => {
    const prefix = raw.slice(0, offset).replace(SHELL_QUOTE_RE, " ");
    let start = 0;
    for (let i = prefix.length - 1; i >= 0; i -= 1) {
      const ch = prefix[i];
      if (";&|(`".includes(ch) || (ch === "\n" && prefix[i - 1] !== "\\")) {
        start = i + 1;
        break;
      }
    }
    const commandHead = prefix.slice(start);
    if (HEREDOC_INTERPRETER_RE.test(commandHead) || HEREDOC_PIPE_INTERPRETER_RE.test(rest)) return match;
    return `${head}${rest}`;
  });
}

function stripQuotesForCommandMatch(cmd) {
  return cmd.replace(SHELL_QUOTE_RE, (match, offset) => {
    const prefix = cmd.slice(Math.max(0, offset - 80), offset);
    if (EXEC_WRAPPER_BEFORE_QUOTE_RE.test(prefix)) {
      return ` ; ${match.slice(1, -1)} ; `;
    }
    return " ";
  });
}

function appendLog(logFile, line) {
  if (!logFile) return;
  try {
    mkdirSync(dirname(logFile), { recursive: true });
    appendFileSync(logFile, `${new Date().toISOString()} ${line}\n`);
  } catch {
    /* logging không bao giờ được làm hỏng tool call */
  }
}

function loadRegistry(registryPath, logFile) {
  try {
    const mtimeMs = statSync(registryPath).mtimeMs;
    const cached = registryCache.get(registryPath);
    if (cached && cached.mtimeMs === mtimeMs) return cached.data;
    const data = JSON.parse(readFileSync(registryPath, "utf8"));
    registryCache.set(registryPath, { mtimeMs, data });
    return data;
  } catch (err) {
    appendLog(logFile, `GUARD-ERROR không đọc được registry: ${err.message}`);
    return null;
  }
}

/** Glob rút gọn: `**` vượt thư mục, `*` trong một segment. */
function globToRegExp(glob, { anchored = true } = {}) {
  let out = "";
  for (let i = 0; i < glob.length; i++) {
    const ch = glob[i];
    if (ch === "*") {
      if (glob[i + 1] === "*") {
        out += "[^\\s\"']*";
        i++;
        if (glob[i + 1] === "/") i++;
      } else {
        out += "[^/\\s\"']*";
      }
    } else if (ch === "?") {
      out += "[^/]";
    } else {
      out += ch.replace(/[.+^${}()|[\]\\]/g, "\\$&");
    }
  }
  return new RegExp(anchored ? `^${out}$` : out);
}

function matchesAny(value, globs) {
  return (globs || []).some((g) => globToRegExp(g).test(value));
}

function toRepoRelative(p, rootDir) {
  if (!p) return null;
  let normalized = String(p).replace(/\\/g, "/");
  const root = rootDir.replace(/\\/g, "/");
  if (normalized === root) return "";
  if (normalized.startsWith(`${root}/`)) normalized = normalized.slice(root.length + 1);
  return normalized.replace(/^\/+/, "").replace(/^\.\//, "");
}

function isRecognizedCheckoutDir(dir) {
  return (
    existsSync(join(dir, ".git")) ||
    existsSync(join(dir, ".jj")) ||
    existsSync(join(dir, ".hg")) ||
    existsSync(join(dir, ".agent", "contracts", "agent-registry.json"))
  );
}

/**
 * Gốc checkout (thư mục chứa `.git`/worktree hoặc registry Cogain) gần nhất của đường dẫn tuyệt đối nằm ngoài root.
 * Sandbox truyền `knownRoots` để fixture không phụ thuộc đĩa thật.
 */
function findCheckoutRoot(absPath, knownRoots) {
  if (knownRoots) {
    const roots = knownRoots.map((r) => String(r).replace(/\\/g, "/").replace(/\/+$/, ""));
    return roots.filter((r) => absPath.startsWith(`${r}/`)).sort((a, b) => b.length - a.length)[0] ?? null;
  }
  for (let dir = dirname(absPath); dir !== dirname(dir); dir = dirname(dir)) {
    if (isRecognizedCheckoutDir(dir)) return dir;
  }
  return null;
}

/**
 * Quy đường dẫn ghi về dạng tương đối theo đúng checkout chứa nó (repo gốc, git worktree hoặc Treehouse),
 * giữ nguyên đường dẫn tuyệt đối ngoài checkout để không cắt `/` làm mờ lỗi ranh giới.
 */
function resolveWriteTarget(p, rootDir, knownRoots) {
  const normalized = String(p || "").replace(/\\/g, "/");
  const root = rootDir.replace(/\\/g, "/");
  if (/^(?:home|Users|srv)\//.test(normalized)) {
    const slashCandidate = `/${normalized}`;
    if (slashCandidate.startsWith(`${root}/`)) {
      return { base: rootDir, rel: toRepoRelative(slashCandidate, rootDir) };
    }
    const worktree = findCheckoutRoot(slashCandidate, knownRoots);
    if (worktree) return { base: worktree, rel: toRepoRelative(slashCandidate, worktree) };
  }
  if (/^(?:\/|[A-Za-z]:\/)/.test(normalized) && normalized !== root && !normalized.startsWith(`${root}/`)) {
    const checkout = findCheckoutRoot(normalized, knownRoots);
    if (checkout) return { base: checkout, rel: toRepoRelative(normalized, checkout) };
    return { base: null, rel: normalized };
  }
  return { base: rootDir, rel: toRepoRelative(normalized, rootDir) };
}

function knownRoles(registry) {
  return new Set([...(registry.agents || []).map((a) => a.name), DEFAULT_ROLE, "maintainer"]);
}

function readStateFileRole(roleFile, logFile, known, sandbox, stateRoleOverride = null) {
  if (sandbox) {
    return stateRoleOverride && known.has(stateRoleOverride) ? stateRoleOverride : null;
  }
  try {
    if (existsSync(roleFile)) {
      const st = statSync(roleFile);
      const age = Date.now() - st.mtimeMs;
      const value = readFileSync(roleFile, "utf8").trim();
      if (age <= ROLE_TTL_MS && known.has(value)) return value;
      if (age > ROLE_TTL_MS) {
        const logKey = `${roleFile}:${Math.trunc(st.mtimeMs)}`;
        if (!expiredRoleLogged.has(logKey)) {
          expiredRoleLogged.add(logKey);
          appendLog(logFile, `ROLE-EXPIRED value=${value} age_h=${(age / 3.6e6).toFixed(1)}`);
        }
        try {
          unlinkSync(roleFile);
        } catch (err) {
          const errKey = `${logKey}:unlink`;
          if (!expiredRoleLogged.has(errKey)) {
            expiredRoleLogged.add(errKey);
            appendLog(logFile, `ROLE-EXPIRED-UNLINK-FAILED code=${err?.code || "ERR"}`);
          }
        }
      }
    }
  } catch {
    /* ignore */
  }
  return null;
}

function resolveRole(payload, registry, { roleFile, logFile, agentName, envRole, stateRole, sandbox }) {
  const known = knownRoles(registry);
  const stateFileRole = readStateFileRole(roleFile, logFile, known, sandbox, stateRole);

  const fromPayload =
    agentName || payload.agent_type || payload.agentType || payload.subagent_type || payload.agent_name;
  if (fromPayload && known.has(fromPayload)) return { role: fromPayload, source: "subagent", stateFileRole: null };

  const fromEnv = sandbox ? envRole : envRole ?? process.env.COGAIN_AGENT_ROLE;
  if (fromEnv && known.has(fromEnv)) return { role: fromEnv, source: "env", stateFileRole: null };

  if (stateFileRole) return { role: stateFileRole, source: "state-file", stateFileRole };

  return { role: DEFAULT_ROLE, source: "default", stateFileRole };
}

function isAllowlisted(allowlist, ruleId, target, now) {
  return (allowlist || []).some((entry) => {
    if (!entry || entry.rule_id !== ruleId) return false;
    if (!matchesAny(target, entry.path_globs)) return false;
    const expiresMs = Date.parse(entry.expires_at);
    return Number.isFinite(expiresMs) && expiresMs >= now;
  });
}

/**
 * Đánh giá một payload chuẩn hoá (`Bash` / `Edit` / `Write` / `MultiEdit` / `NotebookEdit`) ngay trong bộ nhớ.
 */
export function evaluateBoundaryPayload(payload, options = {}) {
  const sandbox = options.sandbox === true;
  const cliMode = options.cliMode === true;
  const checkFs = !sandbox || options.checkFs === true;
  const now = options.now ?? Date.now();
  const root = options.root ? resolve(options.root) : DEFAULT_ROOT;
  const registryPath = join(root, ".agent", "contracts", "agent-registry.json");
  const runtimeDir = join(root, ".agent", "scratch", ".runtime");
  const roleFile = join(runtimeDir, "agent-role");
  const traceFile = join(runtimeDir, "last-hook-payload.json");
  const logFile = sandbox ? null : join(root, ".agent", "reports", "boundary-guard.log");
  const frictionFile = sandbox || cliMode ? null : join(root, ".agent", "reports", "agent-friction.jsonl");

  const registry = loadRegistry(registryPath, logFile);
  if (!registry) return { decision: "allow" };

  if (!sandbox && process.env.COGAIN_GUARD_TRACE === "1") {
    try {
      mkdirSync(runtimeDir, { recursive: true });
      writeFileSync(
        traceFile,
        JSON.stringify({ at: new Date().toISOString(), keys: Object.keys(payload || {}), tool: payload?.tool_name }, null, 2)
      );
    } catch {
      /* ignore */
    }
  }

  const denyResult = (rule, role, reason) => {
    const compact = reason.replace(/\s+/g, " ").slice(0, 400);
    appendLog(logFile, `DENY rule=${rule} role=${role} :: ${compact}`);
    if (frictionFile) {
      try {
        mkdirSync(dirname(frictionFile), { recursive: true });
        appendFileSync(
          frictionFile,
          `${JSON.stringify({ at: new Date().toISOString(), type: "guard-deny", rule_id: rule, role, message: compact.slice(0, 240) })}\n`
        );
      } catch {
        /* fail-open */
      }
    }
    return { decision: "deny", rule, role, reason };
  };

  try {
    let { role, source, stateFileRole } = resolveRole(payload || {}, registry, {
      roleFile,
      logFile,
      agentName: options.agentName,
      envRole: options.envRole,
      stateRole: options.stateRole,
      sandbox,
    });
    const tool = payload?.tool_name || "";
    const input = payload?.tool_input || {};
    const rules = registry.enforcement?.rules || {};
    let agentEntry = (registry.agents || []).find((a) => a.name === role) || null;

    if (tool === "Bash") {
      const raw = String(input.command || "");
      const cmd = raw.replace(/\s+/g, " ").trim();

      const inline = cmd.match(/^COGAIN_(?:AGENT_)?ROLE=([a-z-]+)\s+/);
      if (inline && knownRoles(registry).has(inline[1])) {
        const requestedRole = inline[1];
        if ((source === "subagent" || source === "env") && !cliMode) {
          if (requestedRole === role) {
            appendLog(logFile, `ROLE-INLINE role=${requestedRole} preserved_source=${source} cmd=${cmd.slice(0, 120)}`);
          } else {
            appendLog(logFile, `ROLE-INLINE-BLOCKED requested=${requestedRole} current=${role} source=${source} cmd=${cmd.slice(0, 120)}`);
          }
        } else {
          const canElevate =
            !PRIVILEGED_INLINE_ROLES.has(requestedRole) ||
            requestedRole === role ||
            cliMode ||
            stateFileRole === "maintainer";
          if (canElevate) {
            appendLog(logFile, `ROLE-INLINE role=${requestedRole} cmd=${cmd.slice(0, 120)}`);
            role = requestedRole;
            source = "inline";
            agentEntry = (registry.agents || []).find((a) => a.name === role) || null;
          } else {
            appendLog(logFile, `ROLE-INLINE-BLOCKED requested=${requestedRole} current=${role} source=${source} cmd=${cmd.slice(0, 120)}`);
          }
        }
      }

      const cmdForVerbMatch = stripQuotesForCommandMatch(stripHeredocDataBodies(raw).replace(/\s+/g, " ").trim());

      for (const key of ["secret_inline", "db_destructive", "build_runner", "migration_runner"]) {
        const r = rules[key];
        const targetCmd = key === "build_runner" || key === "migration_runner" ? cmdForVerbMatch : cmd;
        if (!r || !(r.patterns || []).some((p) => new RegExp(p, "i").test(targetCmd))) continue;
        if ((r.allowed_roles || []).includes(role)) continue;
        const shown = r.echo_command ? `\n\nLệnh bị chặn: ${cmd.slice(0, 200)}` : "";
        return denyResult(`${r.id}-${key.replace("_", "-")}`, role, `${r.deny_message}${shown}`);
      }

      const r1 = rules.test_runner || {};
      const hitsRunner = (r1.patterns || []).some((p) => new RegExp(p, "i").test(cmdForVerbMatch));
      if (hitsRunner && !(r1.allowed_roles || []).includes(role)) {
        return denyResult(
          "R1-test-runner",
          role,
          `${r1.deny_message}\n\n` +
            `Lệnh bị chặn: ${cmd.slice(0, 200)}\n` +
            `Role hiện tại: ${role} (nguồn: ${source}).\n\n` +
            `Agent triển khai không tự build hay chạy test; CI parity qua verifier/maintainer chỉ khi user yêu cầu CI/build. Dừng riêng lệnh chạy test này (tiếp tục các nhánh độc lập khác nếu còn).\n` +
            `Nếu người dùng đã yêu cầu chạy test: giao subagent \`verifier\` (hoặc \`test-author\` trong phạm vi test được cấp) chạy, không lặp lại lệnh ở phiên hiện tại; role \`maintainer\` KHÔNG mở được R1.\n` +
            `Muốn chạy ngay tại phiên này, người dùng tự mở cổng: ! .agent/scripts/agent-role.sh verifier\n` +
            `Không tự ý mở cổng rồi chạy tiếp.`
        );
      }

      const r2 = rules.test_write || {};
      const stripQuotes = (s) => s.replace(SHELL_QUOTE_RE, " ");
      const unquoted = stripQuotes(cmd);
      const allowEphemeralLogRedirect = true;
      const baseStripped = unquoted
        .replace(/(^|[^\\])(\\\\)*\\[><]/g, "$1$2  ")
        .replace(/\d?>\s*&\s*\d/g, " ")
        .replace(/(?:&|\d?)>>?\s*\/dev\/null\b/g, " ");
      const stripped = (
        allowEphemeralLogRedirect
          ? baseStripped
              .replace(
                /(?:&|\d?)>>?\s*(?:\/tmp\/(?:(?!\.\.)[^\s;&|)'"`])+|(?:\.\/)?\.agent\/scratch\/(?!\.runtime(?:\/|$))(?:(?!\.\.)[^\s;&|)'"`])+)/g,
                " "
              )
              .replace(
                /\|\s*tee\s+(?:-a\s+)?(?:\/tmp\/(?:(?!\.\.)[^\s;&|)'"`])+|(?:\.\/)?\.agent\/scratch\/(?!\.runtime(?:\/|$))(?:(?!\.\.)[^\s;&|)'"`])+)(?=\s*(?:$|[;&|)]))/g,
                " "
              )
          : baseStripped
      )
        .replace(/[=-]>/g, "  ")
        .replace(/[<>!]=(?!=)/g, "  ");

      const cmdPrefix = "(?:^|[;&|(`]|\\b(?:sudo|xargs|env)\\s+)\\s*(?:[A-Za-z_][A-Za-z0-9_]*=(?:'[^']*'|\"[^\"]*\"|\\S+)\\s+)*";
      const mutatingCmdRe = new RegExp(cmdPrefix + "(?:rm|cp|mv|truncate|tee|ln|patch)\\b", "i");
      const sedMutatingRe = new RegExp(cmdPrefix + "sed\\b[^;&|]*(?:^|\\s)-[a-zA-Z]*i", "i");
      const gitMutatingCmdRe = new RegExp(cmdPrefix + "git\\s+(?:checkout|restore|apply)\\b", "i");
      const interpreterCmdRe = new RegExp(cmdPrefix + "(?:python3?|node|perl|ruby)\\b", "i");
      const hasInterpreterMutation = interpreterCmdRe.test(stripped) && READONLY_INTERPRETER_MUTATION_RE.test(cmd);
      const redirectionRe = /(?:>>?|(?<![<>=!])>)(?![&=])/;

      const isMutating =
        mutatingCmdRe.test(stripped) ||
        sedMutatingRe.test(stripped) ||
        gitMutatingCmdRe.test(stripped) ||
        hasInterpreterMutation ||
        redirectionRe.test(stripped);

      let firstMut = -1;
      if (isMutating) {
        const matches = [];
        const m1 = stripped.match(mutatingCmdRe);
        if (m1 && m1.index !== undefined) matches.push(m1.index);
        const m2 = stripped.match(sedMutatingRe);
        if (m2 && m2.index !== undefined) matches.push(m2.index);
        const m3 = stripped.match(gitMutatingCmdRe);
        if (m3 && m3.index !== undefined) matches.push(m3.index);
        const m4 = stripped.match(redirectionRe);
        if (m4 && m4.index !== undefined) matches.push(m4.index);
        if (hasInterpreterMutation) {
          const m5 = stripped.match(interpreterCmdRe);
          if (m5 && m5.index !== undefined) matches.push(m5.index);
        }
        firstMut = matches.length > 0 ? Math.min(...matches) : 0;
      }

      const r3shell = rules.self_protect || {};
      const protectedHit = (registry.protected_config_paths || []).find(
        (p) => isMutating && cmd.indexOf(p, firstMut) !== -1
      );
      if (isMutating && protectedHit && !(r3shell.allowed_roles || []).includes(role)) {
        return denyResult(
          "R3-self-protect-shell",
          role,
          `Permission Denied: lệnh này ghi vào file cấu hình enforcement.\n\n` +
            `Lệnh bị chặn: ${cmd.slice(0, 200)}\n` +
            `Chỉ role 'maintainer' được sửa. Nới ranh giới là quyết định của người dùng.`
        );
      }

      const touchesTestPath = (r2.shell_path_markers || []).some(
        (m) => isMutating && cmd.indexOf(m, firstMut) !== -1
      );
      if (touchesTestPath && isMutating && !(r2.allowed_roles || []).includes(role)) {
        return denyResult(
          "R2-test-write-shell",
          role,
          `Permission Denied: writing to the test tree is reserved for 'test-author'.\n\n` +
            `Lệnh bị chặn: ${cmd.slice(0, 200)}\n` +
            `Role hiện tại: ${role} (nguồn: ${source}).\n\n` +
            `Test biên dịch lỗi hay đỏ do đổi contract thì báo \`test-spec-conflict\` kèm tên test, không tự sửa test.`
        );
      }

      const touchesMigrationPath =
        isMutating &&
        (cmd.indexOf("Migrations/", firstMut) !== -1 ||
          (registry.migration_paths || []).some((m) => cmd.indexOf(m.replace(/\/\*\*$/, "/"), firstMut) !== -1));
      const r7shell = rules.migration_write || {};
      if (touchesMigrationPath && isMutating && !(r7shell.allowed_roles || []).includes(role)) {
        return denyResult(
          "R7-migration-write-shell",
          role,
          `Permission Denied: CẤM TUYỆT ĐỐI Agent tự viết tay hoặc chỉnh sửa file migration/snapshot EF Core bằng shell.\n\n` +
            `Lệnh bị chặn: ${cmd.slice(0, 200)}\n` +
            `Role hiện tại: ${role} (nguồn: ${source}).`
        );
      }

      if (
        agentEntry &&
        agentEntry.kind === "gate" &&
        role !== DEFAULT_ROLE &&
        (source === "subagent" || source === "env" || source === "inline")
      ) {
        const gitMutatingRe =
          role === "verifier"
            ? /\bgit\s+(?:commit|push|reset|clean|checkout|restore|apply|merge|rebase|cherry-pick)(?![\w-])/i
            : /\bgit\s+(?:commit|push|reset|clean|checkout|restore|apply|merge|rebase|cherry-pick|stash)(?![\w-])/i;
        const nonReadOnlyExecRe =
          role === "researcher" || role === "reviewer"
            ? /(?:^|[;&|(`])\s*(?:env\s+)?(?:dotnet|npm|pnpm|yarn|npx|pnpx|bunx|bun|psql|pg_restore|sqlite3|docker)\b/i
            : null;
        const interpreterMutating =
          (role === "researcher" || role === "reviewer") &&
          /(?:^|[;&|(`])\s*(?:env\s+)?(?:python3?|node|perl|ruby)\b/i.test(stripped) &&
          READONLY_INTERPRETER_MUTATION_RE.test(cmd);
        if (
          isMutating ||
          gitMutatingRe.test(stripped) ||
          (nonReadOnlyExecRe && nonReadOnlyExecRe.test(stripped)) ||
          interpreterMutating
        ) {
          return denyResult(
            "R4-gate-readonly-shell",
            role,
            `Permission Denied: '${role}' là cổng chỉ đọc, không được chạy lệnh ghi/sửa tệp hoặc lệnh thực thi nặng qua shell.\n\n` +
              `Lệnh bị chặn: ${cmd.slice(0, 200)}`
          );
        }
      }

      return { decision: "allow" };
    }

    if (["Edit", "Write", "MultiEdit", "NotebookEdit"].includes(tool)) {
      const { base: targetRoot, rel: target } = resolveWriteTarget(
        input.file_path || input.notebook_path || "",
        root,
        sandbox ? options.checkoutRoots || [] : undefined
      );
      if (!target) return { decision: "allow" };

      const r3 = rules.self_protect || {};
      if (matchesAny(target, registry.protected_config_paths) && !(r3.allowed_roles || []).includes(role)) {
        return denyResult(
          "R3-self-protect",
          role,
          `Permission Denied: ${target} là file cấu hình enforcement.\n\n` +
            `Chỉ role 'maintainer' được sửa (COGAIN_AGENT_ROLE=maintainer hoặc \`! .agent/scripts/agent-role.sh maintainer\`).\n` +
            `Nới ranh giới là quyết định của người dùng, không phải cách xử lý khi bị chặn.`
        );
      }

      const r2 = rules.test_write || {};
      if (matchesAny(target, registry.test_paths) && !(r2.allowed_roles || []).includes(role)) {
        return denyResult(
          "R2-test-write",
          role,
          `Permission Denied: writing to the test tree is reserved for 'test-author'.\n\n` +
            `File bị chặn: ${target}\n` +
            `Role hiện tại: ${role} (nguồn: ${source}).\n\n` +
            `Không sửa/xoá assertion, thêm Skip, hay chỉnh expected value để build xanh.\n` +
            `Test mâu thuẫn spec là \`test-spec-conflict\`: dừng, báo tên test và mâu thuẫn, để người dùng quyết.`
        );
      }

      const r7 = rules.migration_write || {};
      if (matchesAny(target, registry.migration_paths || []) && !(r7.allowed_roles || []).includes(role)) {
        return denyResult(
          "R7-migration-write",
          role,
          `Permission Denied: ${target} là file migration/snapshot EF Core.\n\n` +
            `CẤM TUYỆT ĐỐI Agent tự viết tay hoặc chỉnh sửa file migration/snapshot.\n` +
            `Sai sót phải sửa từ Entity hoặc Fluent API Configuration, ./dev.sh remove-migration rồi sinh lại bằng ./dev.sh add-migration (Main chạy khi task có đổi schema, theo backend.md §4.6).`
        );
      }

      if (agentEntry && role !== DEFAULT_ROLE && (source === "subagent" || source === "env" || source === "inline")) {
        if (matchesAny(target, agentEntry.deny_write_paths)) {
          return denyResult(
            "R4-deny-write-path",
            role,
            `Permission Denied: ${target} nằm trong deny_write_paths của '${role}'.\n` +
              `Ranh giới khai báo tại .agent/contracts/agent-registry.json.`
          );
        }
        const scoped = agentEntry.write_paths || [];
        if (scoped.length > 0 && !matchesAny(target, scoped) && !matchesAny(target, registry.shared_write_paths || [])) {
          return denyResult(
            "R4-outside-write-path",
            role,
            `Permission Denied: ${target} nằm ngoài write_paths của '${role}' (${scoped.join(", ")}).\n` +
              `Cần đổi file ngoài ranh giới thì báo lại cho orchestrator/người dùng, không tự mở rộng phạm vi.`
          );
        }
        if (agentEntry.kind === "gate" && scoped.length === 0) {
          return denyResult(
            "R4-gate-readonly",
            role,
            `Permission Denied: '${role}' là cổng kiểm định read-only, không được sửa file.\n` +
              `Gate đỏ thì trả về cho implementer, không tự vá.`
          );
        }
      }

      const r10 = rules.code_conventions || {};
      const allowlist =
        sandbox && Array.isArray(options.allowlist) ? options.allowlist : (registry.enforcement?.allowlist || []);
      const writtenText =
        input.new_content ??
        input.new_string ??
        (Array.isArray(input.edits) ? input.edits.map((e) => e?.new_string || "").join("\n") : null) ??
        input.content ??
        "";
      if (!(r10.allowed_roles || []).includes(role)) {
        for (const chk of r10.checks || []) {
          if (
            matchesAny(target, chk.path_globs) &&
            !matchesAny(target, chk.exclude_globs) &&
            !isAllowlisted(allowlist, chk.id, target, now) &&
            new RegExp(chk.pattern).test(writtenText)
          ) {
            return denyResult(`R10-${chk.id}`, role, `Permission Denied: ${chk.message}\n\nFile: ${target}`);
          }
        }

        const csServiceMatch = target.match(/^backend\/src\/Services\/([^/]+)\/.*\.cs$/);
        if (csServiceMatch && writtenText && !isAllowlisted(allowlist, "no-cross-service-data-using", target, now)) {
          const currentService = csServiceMatch[1];
          const usingRe =
            /(?:^|[;\n])[ \t]*using\s+(?:static\s+)?(?:Cogain\.)?(?:Services\.)?([A-Za-z0-9_]+)\.(?:Data|Repositories|Persistence)\b/g;
          for (const m of writtenText.matchAll(usingRe)) {
            const targetService = m[1];
            if (targetService === currentService || NON_SERVICE_BACKEND_NAMESPACES.has(targetService)) continue;
            if (checkFs) {
              const servicesDir = join(targetRoot, "backend", "src", "Services");
              if (existsSync(servicesDir) && !existsSync(join(servicesDir, targetService))) continue;
            }
            return denyResult(
              "R10-no-cross-service-data-using",
              role,
              `Permission Denied: Service '${currentService}' không được 'using' trực tiếp tầng ${m[0].split(".").at(-1)} của service khác ('${targetService}'). Hãy giao tiếp qua Contracts/API/gRPC.\n\nFile: ${target}`
            );
          }
        }

        const feSrcMatch = target.match(/^frontend\/([^/]+)\/src\/.*\.(?:ts|tsx)$/);
        if (checkFs && feSrcMatch && writtenText && !isAllowlisted(allowlist, "missing-static-asset", target, now)) {
          const appName = feSrcMatch[1];
          const assetRe = /\bimport\s+(?:[^'";]+\s+from\s+)?['"]([^'"]+\.(?:css|svg|png|jpg|jpeg|webp))['"]/g;
          for (const m of writtenText.matchAll(assetRe)) {
            const spec = m[1];
            let resolvedAsset = null;
            if (spec.startsWith("./") || spec.startsWith("../")) {
              resolvedAsset = resolve(dirname(join(targetRoot, target)), spec);
            } else if (spec.startsWith("@/")) {
              resolvedAsset = resolve(targetRoot, "frontend", appName, "src", spec.slice(2));
            } else if (spec.startsWith("@shared/")) {
              resolvedAsset = resolve(targetRoot, "frontend", "shared", spec.slice("@shared/".length));
            }
            if (resolvedAsset && !existsSync(resolvedAsset)) {
              const relResolved = toRepoRelative(resolvedAsset, targetRoot) || resolvedAsset;
              return denyResult(
                "R10-missing-static-asset",
                role,
                `Permission Denied: Tệp asset/CSS được import không tồn tại trên đĩa ('${spec}' -> '${relResolved}'). Kiểm tra lại đường dẫn trước khi bàn giao.\n\nFile: ${target}`
              );
            }
          }
        }
      }

      return { decision: "allow" };
    }
  } catch (err) {
    appendLog(logFile, `GUARD-ERROR ${err.stack?.split("\n")[0] || err.message}`);
  }

  return { decision: "allow" };
}

/**
 * Đánh giá danh sách checks trong bộ nhớ, trả về lý do chặn đầu tiên hoặc `null` nếu hợp lệ.
 */
export function evaluateBoundaryChecks(checks, options = {}) {
  for (const check of checks || []) {
    const res = evaluateBoundaryPayload(check, options);
    if (res.decision === "deny") return res.reason;
  }
  return null;
}

function runMain() {
  const argv = process.argv.slice(2);
  let cliMode = false;
  const sandbox = argv.includes("--sandbox");
  let payload = {};
  let envRole;

  if (argv.length > 0) {
    cliMode = true;
    const flag = (name) => {
      const i = argv.indexOf(name);
      return i >= 0 && argv[i + 1] ? argv[i + 1] : null;
    };
    const roleArg = flag("--role");
    if (roleArg) envRole = roleArg;
    const command = flag("--check-command");
    const writePath = flag("--check-write");
    const contentArg = flag("--content");
    if (command) {
      payload = { tool_name: "Bash", tool_input: { command } };
    } else if (writePath) {
      payload = {
        tool_name: "Write",
        tool_input: { file_path: writePath, ...(contentArg ? { new_content: contentArg } : {}) },
      };
    } else {
      process.stderr.write(
        "usage: agent-boundary-guard.mjs [--sandbox] --check-command <cmd> | --check-write <path> [--content <text>] [--role <role>]\n"
      );
      process.exit(1);
    }
  } else {
    try {
      payload = JSON.parse(readFileSync(0, "utf8") || "{}");
    } catch {
      process.exit(0);
    }
  }

  const res = evaluateBoundaryPayload(payload, { envRole, cliMode, sandbox });
  if (res.decision === "deny") {
    if (cliMode) {
      process.stderr.write(`[${res.rule}] ${res.reason}\n`);
      process.exit(2);
    }
    process.stdout.write(
      JSON.stringify({
        hookSpecificOutput: {
          hookEventName: "PreToolUse",
          permissionDecision: "deny",
          permissionDecisionReason: res.reason,
        },
        systemMessage: `[boundary-guard] ${res.rule} bị chặn cho role '${res.role}'. Xem .agent/reports/boundary-guard.log`,
      })
    );
  }
  process.exit(0);
}

let isMain = false;
if (process.argv[1]) {
  try {
    isMain = realpathSync(resolve(process.argv[1])) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    isMain = resolve(process.argv[1]) === fileURLToPath(import.meta.url);
  }
}
if (isMain) {
  runMain();
}

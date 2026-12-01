use crate::common::{
    resolve_target_root, sha256_hex, smart_regex_is_match, to_posix_rel, EXIT_FAIL, EXIT_OK,
    EXIT_POLICY_DENY,
};
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const ROLE_TTL_MS: u128 = 14 * 60 * 60 * 1000;
const ALLOWLIST_REL: &str = ".agent/contracts/guard-allowlist.json";
const STATE_ROLE_REL: &str = ".agent/scratch/.runtime/agent-role";
const REGISTRY_REL: &str = ".agent/contracts/agent-registry.json";

const DEFAULT_PROTECTED_SELF_PATHS: &[&str] = &[
    ".agent/contracts/agent-registry.json",
    ".agent/contracts/guard-allowlist.json",
    ".agent/scripts/cogain-fast.sh",
    ".agent/scripts/ensure-rust-tools.sh",
    ".agent/tools/cogain-fast/",
    ".agent/harness/agy/hooks.json",
    ".agent/harness/claude/settings.json",
    ".agent/harness/codex/hooks.json",
    ".agent/harness/omp/hooks/pre/boundary-guard.ts",
    ".agent/harness/omp/hooks/pre/dispatch-contract.ts",
    ".agent/harness/omp/hooks/pre/workflow-context.ts",
    ".agent/harness/lsp/install-warm-lsp.sh",
    ".agent/harness/lsp/run-lsp-mcp.sh",
    ".agent/harness/ui-ux/install-ui-ux-mcp.sh",
    ".agent/harness/ui-ux/run-ui-ux-mcp.sh",
    ".agents/hooks.json",
    ".claude/settings.json",
    ".codex/hooks.json",
    ".agent/scratch/.runtime/agent-role",
];

#[derive(Clone, Debug, Default)]
pub struct GuardOptions {
    pub root: Option<PathBuf>,
    pub sandbox: bool,
    pub agent_name: Option<String>,
    pub role_override: Option<String>,
    pub env_role: Option<String>,
    pub state_role: Option<String>,
    #[allow(dead_code)]
    pub cli_mode: bool,
    pub check_fs: bool,
    pub allowlist: Option<Value>,
    pub checkout_roots: Vec<String>,
}

#[derive(Clone, Debug)]
struct R10Rule {
    id: String,
    path_globs: Vec<String>,
    exclude_globs: Vec<String>,
    message: String,
    pattern: String,
    flags: String,
}

#[derive(Clone, Debug)]
struct CompiledGroup {
    plain_set: Option<RegexSet>,
    smart_patterns: Vec<String>,
    deny_message: String,
}

#[derive(Clone, Debug)]
struct RegistryCache {
    mtime_ms: u128,
    raw: Value,
    groups: HashMap<String, CompiledGroup>,
}

static REGISTRY_CACHE: OnceLock<Mutex<HashMap<PathBuf, RegistryCache>>> = OnceLock::new();

fn build_compiled_group(val: &Value, group: &str) -> CompiledGroup {
    let deny_message = val
        .pointer(&format!("/enforcement/rules/{group}/deny_message"))
        .and_then(|v| v.as_str())
        .unwrap_or(group)
        .to_string();
    let pats = string_list_at(val, &format!("/enforcement/rules/{group}/patterns"));
    let mut plain = Vec::new();
    let mut smart = Vec::new();
    for p in pats {
        if p.contains("(?!") || p.contains("(?=") || p.contains("(?<") || p.contains("\\2") {
            smart.push(p);
        } else {
            plain.push(p);
        }
    }
    let plain_set = if plain.is_empty() {
        None
    } else {
        match RegexSetBuilder::new(&plain).case_insensitive(true).build() {
            Ok(s) => Some(s),
            Err(_) => {
                smart.extend(plain);
                None
            }
        }
    };
    CompiledGroup {
        plain_set,
        smart_patterns: smart,
        deny_message,
    }
}

fn load_registry_cached(root: &Path) -> Option<RegistryCache> {
    let reg_path = root.join(REGISTRY_REL);
    let mtime = file_mtime_ms(&reg_path)?;
    let mutex = REGISTRY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = mutex.lock() {
        if let Some(hit) = guard.get(&reg_path) {
            if hit.mtime_ms == mtime {
                return Some(hit.clone());
            }
        }
    }
    let text = fs::read_to_string(&reg_path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let mut groups = HashMap::new();
    for g in [
        "test_runner",
        "build_runner",
        "secret_inline",
        "db_destructive",
        "migration_runner",
    ] {
        groups.insert(g.to_string(), build_compiled_group(&val, g));
    }
    let entry = RegistryCache {
        mtime_ms: mtime,
        raw: val,
        groups,
    };
    if let Ok(mut guard) = mutex.lock() {
        guard.insert(reg_path, entry.clone());
    }
    Some(entry)
}

fn group_matches(cache: &RegistryCache, group: &str, text: &str) -> bool {
    let Some(cg) = cache.groups.get(group) else {
        return false;
    };
    if let Some(ref set) = cg.plain_set {
        if set.is_match(text) {
            return true;
        }
    }
    cg.smart_patterns
        .iter()
        .any(|pat| smart_regex_is_match(pat, text, true))
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn file_mtime_ms(path: &Path) -> Option<u128> {
    let md = fs::metadata(path).ok()?;
    let modified = md.modified().ok()?;
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis())
}

fn normalize_slash(s: &str) -> String {
    s.replace('\\', "/").trim().to_string()
}

fn glob_to_regex(glob: &str) -> Result<Regex, regex::Error> {
    let clean = glob.replace('\\', "/");
    let chars: Vec<char> = clean.chars().collect();
    let mut out = String::from("^");
    let mut i = 0;
    while i < chars.len() {
        if i + 2 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' && chars[i + 2] == '/' {
            out.push_str("(?:.*/)?");
            i += 3;
        } else if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            out.push_str(".*");
            i += 2;
        } else if chars[i] == '*' {
            out.push_str("[^/]*");
            i += 1;
        } else if chars[i] == '?' {
            out.push_str("[^/]");
            i += 1;
        } else {
            let mut buf = [0u8; 4];
            let s = chars[i].encode_utf8(&mut buf);
            out.push_str(&regex::escape(s));
            i += 1;
        }
    }
    out.push('$');
    Regex::new(&out)
}

fn glob_matches(glob: &str, rel_path: &str) -> bool {
    let rel = normalize_slash(rel_path).trim_start_matches("./").to_string();
    let clean_glob = glob.trim_start_matches("./");
    if let (Some(l), Some(r)) = (clean_glob.find('{'), clean_glob.find('}')) {
        if l < r {
            let prefix = &clean_glob[..l];
            let suffix = &clean_glob[r + 1..];
            for opt in clean_glob[l + 1..r].split(',') {
                let expanded = format!("{prefix}{opt}{suffix}");
                if glob_matches(&expanded, &rel) {
                    return true;
                }
            }
            return false;
        }
    }
    let Ok(re) = glob_to_regex(clean_glob) else {
        return false;
    };
    re.is_match(&rel)
}

fn canonicalize_with_nonexistent(p: &Path) -> PathBuf {
    let mut existing = p.to_path_buf();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        if let Some(name) = existing.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        if !existing.pop() {
            break;
        }
    }
    let mut base = fs::canonicalize(&existing).unwrap_or(existing);
    for seg in suffix.into_iter().rev() {
        base.push(seg);
    }
    base
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn resolve_write_target(
    raw_path: &str,
    target_root: &Path,
    checkout_roots: &[String],
    check_fs: bool,
) -> Option<String> {
    let trimmed = raw_path
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '`');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("agent://")
        || trimmed.starts_with("xd://")
    {
        return None;
    }

    let p_norm = normalize_slash(trimmed);
    let mut candidate_roots: Vec<String> = vec![normalize_slash(&target_root.to_string_lossy())
        .trim_end_matches('/')
        .to_string()];
    for cr in checkout_roots {
        let c_norm = normalize_slash(cr).trim_end_matches('/').to_string();
        if !c_norm.is_empty() {
            candidate_roots.push(c_norm);
        }
    }

    if !check_fs {
        let p_no_slash = p_norm.trim_start_matches('/');
        for r_norm in &candidate_roots {
            if p_norm.starts_with(&format!("{r_norm}/")) {
                return Some(p_norm[r_norm.len() + 1..].to_string());
            }
            let r_no_slash = r_norm.trim_start_matches('/');
            if !r_no_slash.is_empty() && p_no_slash.starts_with(&format!("{r_no_slash}/")) {
                return Some(p_no_slash[r_no_slash.len() + 1..].to_string());
            }
        }
        if !Path::new(&p_norm).is_absolute() {
            return Some(
                normalize_slash(&lexical_clean(Path::new(&p_norm)).to_string_lossy())
                    .trim_start_matches("./")
                    .to_string(),
            );
        }
        // Preserve leading slash for out-of-repo absolute paths!
        return Some(p_norm);
    }

    let root_canon = canonicalize_with_nonexistent(target_root);
    let p = Path::new(trimmed);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        root_canon.join(p)
    };
    let abs_canon = canonicalize_with_nonexistent(&lexical_clean(&joined));
    let rel = to_posix_rel(&root_canon, &abs_canon);
    if rel.starts_with("..") {
        Some(normalize_slash(&abs_canon.to_string_lossy()))
    } else {
        Some(rel)
    }
}

fn expand_tilde_and_env(raw: &str) -> String {
    let mut s = raw.to_string();
    if let Ok(home) = std::env::var("HOME") {
        if s == "~" || s.starts_with("~/") {
            s = format!("{home}{}", &s[1..]);
        }
        s = s.replace("$HOME", &home).replace("${HOME}", &home);
    }
    s
}

fn header_executes_shell(before_heredoc: &str) -> bool {
    let last_line = before_heredoc.rsplit('\n').next().unwrap_or(before_heredoc);
    let re = Regex::new(r"(?i)(?:^|[;&|`(]|\|\s*)\s*(?:env\s+)?(?:bash|sh|zsh|dash)\b").unwrap();
    re.is_match(last_line)
}

pub fn strip_heredoc_data_bodies(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let bytes = command.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if let Some(rel_idx) = command[pos..].find("<<") {
            let start = pos + rel_idx;
            if bytes.get(start + 2) == Some(&b'<') {
                out.push_str(&command[pos..start + 3]);
                pos = start + 3;
                continue;
            }
            let mut cur = start + 2;
            if bytes.get(cur) == Some(&b'-') {
                cur += 1;
            }
            while matches!(bytes.get(cur), Some(b' ' | b'\t')) {
                cur += 1;
            }
            let quote_char = match bytes.get(cur) {
                Some(&b'\'') => {
                    cur += 1;
                    Some(b'\'')
                }
                Some(&b'"') => {
                    cur += 1;
                    Some(b'"')
                }
                _ => None,
            };
            let delim_start = cur;
            if matches!(bytes.get(cur), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_')) {
                cur += 1;
                while matches!(
                    bytes.get(cur),
                    Some(b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_')
                ) {
                    cur += 1;
                }
                let delim = &command[delim_start..cur];
                let quote_ok = match quote_char {
                    Some(q) => {
                        if bytes.get(cur) == Some(&q) {
                            cur += 1;
                            true
                        } else {
                            false
                        }
                    }
                    None => !delim.is_empty(),
                };
                if quote_ok && !delim.is_empty() {
                    if let Some(nl_rel) = command[cur..].find('\n') {
                        let line_end = cur + nl_rel;
                        let header_segment = &command[pos..line_end];
                        let piped_to_shell = Regex::new(r"(?i)\|\s*(?:bash|sh|zsh|dash)\b")
                            .unwrap()
                            .is_match(&command[cur..line_end]);
                        if header_executes_shell(header_segment) || piped_to_shell {
                            // Keep executable shell heredoc body intact so R1/R8 inspect it!
                            out.push_str(&command[pos..start + 2]);
                            pos = start + 2;
                            continue;
                        }
                        let mut scan = line_end + 1;
                        let mut found_end: Option<usize> = None;
                        while scan <= command.len() {
                            let next_nl = command[scan..]
                                .find('\n')
                                .map(|n| scan + n)
                                .unwrap_or(command.len());
                            let line = command[scan..next_nl].trim_end_matches('\r');
                            if line.trim_matches(|c| c == ' ' || c == '\t') == delim {
                                found_end = Some(next_nl);
                                break;
                            }
                            if next_nl == command.len() {
                                break;
                            }
                            scan = next_nl + 1;
                        }
                        if let Some(end_pos) = found_end {
                            out.push_str(&command[pos..start]);
                            out.push_str(" [HEREDOC_STRIPPED]");
                            pos = end_pos;
                            continue;
                        }
                    }
                }
            }
            out.push_str(&command[pos..start + 2]);
            pos = start + 2;
        } else {
            out.push_str(&command[pos..]);
            break;
        }
    }
    out
}

pub fn strip_quotes_for_command_match(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            out.push(if in_single || in_double || in_backtick {
                if ch.is_whitespace() {
                    ch
                } else {
                    ' '
                }
            } else {
                ch
            });
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            out.push(if in_double || in_backtick { ' ' } else { ch });
            continue;
        }
        if !in_double && !in_backtick && ch == '\'' {
            in_single = !in_single;
            out.push(ch);
            continue;
        }
        if !in_single && !in_backtick && ch == '"' {
            in_double = !in_double;
            out.push(ch);
            continue;
        }
        if !in_single && !in_double && ch == '`' {
            in_backtick = !in_backtick;
            out.push(ch);
            continue;
        }
        if in_single || in_double || in_backtick {
            out.push(if ch.is_whitespace() { ch } else { ' ' });
        } else {
            out.push(ch);
        }
    }
    out
}

fn read_state_file_role(target_root: &Path) -> Option<String> {
    let p = target_root.join(STATE_ROLE_REL);
    let raw = fs::read_to_string(&p).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mtime = file_mtime_ms(&p).unwrap_or(0);
    let now = now_ms();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed).ok()?;
        let role = val.get("role").and_then(|v| v.as_str())?.trim().to_string();
        if let Some(exp) = val.get("expiresAt").and_then(|v| v.as_u64()) {
            if now > exp as u128 {
                return None;
            }
        } else {
            let ts = val
                .get("updatedAt")
                .or_else(|| val.get("timestamp"))
                .and_then(|v| v.as_u64())
                .map(|v| v as u128)
                .unwrap_or(mtime);
            if now.saturating_sub(ts) > ROLE_TTL_MS {
                return None;
            }
        }
        return Some(role);
    }
    if now.saturating_sub(mtime) > ROLE_TTL_MS {
        return None;
    }
    Some(trimmed.to_string())
}

fn valid_known_role_or_agent(role: &str) -> bool {
    matches!(
        role,
        "implementer"
            | "test-author"
            | "verifier"
            | "researcher"
            | "reviewer"
            | "code-reviewer"
            | "maintainer"
            | "backend-specialist"
            | "frontend-specialist"
            | "orchestrator"
    )
}

#[derive(Debug, Clone)]
struct AgentEntry {
    name: String,
    kind: String,
    write_paths: Vec<String>,
    deny_write_paths: Vec<String>,
}

fn find_agent_in_registry(registry: &Value, agent_name: &str) -> Option<AgentEntry> {
    let norm = if agent_name == "code-reviewer" {
        "reviewer"
    } else {
        agent_name
    };
    let arr = registry.get("agents")?.as_array()?;
    for item in arr {
        if item.get("name").and_then(|v| v.as_str()) == Some(norm) {
            let to_vec = |k: &str| -> Vec<String> {
                item.get(k)
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            return Some(AgentEntry {
                name: norm.to_string(),
                kind: item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                write_paths: to_vec("write_paths"),
                deny_write_paths: to_vec("deny_write_paths"),
            });
        }
    }
    None
}

fn map_agent_name_to_role(name: &str) -> &'static str {
    match name {
        "verifier" => "verifier",
        "researcher" => "researcher",
        "reviewer" | "code-reviewer" => "reviewer",
        "test-author" => "test-author",
        "maintainer" => "maintainer",
        _ => "implementer",
    }
}

#[derive(Debug, Clone)]
struct ResolvedRole {
    role: String,
    agent_entry: Option<AgentEntry>,
    base_role: String,
    inline_role: Option<String>,
    inline_clamped: bool,
}

fn extract_inline_role(command_str: &str) -> Option<String> {
    if !command_str.contains("COGAIN_AGENT_ROLE=") {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?:^|[;&|(`])\s*(?:env\s+)?COGAIN_AGENT_ROLE=([A-Za-z0-9_-]+)").unwrap()
    });
    let caps = re.captures(command_str)?;
    Some(caps.get(1)?.as_str().to_string())
}

fn resolve_role(
    options: &GuardOptions,
    command_str: &str,
    target_root: &Path,
    registry: &Value,
) -> ResolvedRole {
    let mut is_subagent = false;
    let mut agent_entry: Option<AgentEntry> = None;
    let mut base_role = "implementer".to_string();

    if let Some(ref an) = options.agent_name {
        let trimmed = an.trim();
        if !trimmed.is_empty() && trimmed != "main" && trimmed != "sub" {
            is_subagent = true;
            agent_entry = find_agent_in_registry(registry, trimmed);
            base_role = map_agent_name_to_role(trimmed).to_string();
        }
    }

    if !is_subagent {
        let state_r = options.state_role.clone().or_else(|| {
            if options.sandbox {
                None
            } else {
                read_state_file_role(target_root)
            }
        });
        let env_r = options.env_role.clone().or_else(|| {
            if options.sandbox {
                None
            } else {
                std::env::var("COGAIN_AGENT_ROLE").ok()
            }
        });
        let candidate = options
            .role_override
            .as_deref()
            .or(env_r.as_deref())
            .or(state_r.as_deref())
            .unwrap_or("implementer");
        if valid_known_role_or_agent(candidate) {
            agent_entry = find_agent_in_registry(registry, candidate);
            base_role = map_agent_name_to_role(candidate).to_string();
        }
    }

    let inline_role = if !command_str.is_empty() {
        extract_inline_role(command_str)
    } else {
        None
    };

    let mut effective_role = base_role.clone();
    let mut inline_clamped = false;

    if let Some(ref inl) = inline_role {
        let mapped_inl = map_agent_name_to_role(inl);
        if is_subagent {
            if base_role == mapped_inl {
                effective_role = mapped_inl.to_string();
            } else {
                inline_clamped = true;
            }
        } else if options.cli_mode {
            if mapped_inl == "maintainer" && base_role != "maintainer" {
                inline_clamped = true;
            } else if valid_known_role_or_agent(inl) {
                effective_role = mapped_inl.to_string();
            } else {
                inline_clamped = true;
            }
        } else if base_role == "implementer" && mapped_inl != "implementer" {
            inline_clamped = true;
        } else if mapped_inl == "maintainer" && base_role != "maintainer" {
            inline_clamped = true;
        } else if valid_known_role_or_agent(inl) {
            effective_role = mapped_inl.to_string();
        } else {
            inline_clamped = true;
        }
    }

    ResolvedRole {
        role: effective_role,
        agent_entry,
        base_role,
        inline_role,
        inline_clamped,
    }
}

fn parse_ymd_end_secs(ymd: &str) -> Option<u64> {
    let parts: Vec<&str> = ymd.trim().split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days + 1) as u64).saturating_mul(86400).saturating_sub(1))
}

fn check_allowlist_entries(
    entries: &[Value],
    rule_id: &str,
    rel_path: &str,
    content_str: Option<&str>,
) -> bool {
    let today_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let rel_norm = normalize_slash(rel_path);
    for entry in entries {
        let matched_rule = entry
            .get("rule_id")
            .or_else(|| entry.get("rule"))
            .and_then(|v| v.as_str());
        let short_rule = rule_id.strip_prefix("R10-").unwrap_or(rule_id);
        let entry_rule_short = matched_rule.map(|r| r.strip_prefix("R10-").unwrap_or(r));
        if matched_rule != Some(rule_id) && entry_rule_short != Some(short_rule) {
            continue;
        }
        if let Some(exp) = entry.get("expires_at").and_then(|v| v.as_str()) {
            if let Some(exp_secs) = parse_ymd_end_secs(exp) {
                if today_secs > exp_secs {
                    continue;
                }
            }
        }
        let path_match = if let Some(globs) = entry.get("path_globs").and_then(|v| v.as_array()) {
            globs
                .iter()
                .filter_map(|v| v.as_str())
                .any(|g| glob_matches(g, &rel_norm) || g == rel_norm)
        } else {
            entry
                .get("path_glob")
                .or_else(|| entry.get("path"))
                .and_then(|v| v.as_str())
                .map(|g| glob_matches(g, &rel_norm) || g == rel_norm)
                .unwrap_or(true)
        };
        if !path_match {
            continue;
        }
        if let Some(expected_hash) = entry.get("content_sha256").and_then(|v| v.as_str()) {
            if let Some(c) = content_str {
                if sha256_hex(c.as_bytes()) != expected_hash {
                    continue;
                }
            } else {
                continue;
            }
        }
        return true;
    }
    false
}

fn is_allowlisted(
    target_root: &Path,
    registry: &Value,
    options: &GuardOptions,
    rule_id: &str,
    rel_path: &str,
    content_str: Option<&str>,
) -> bool {
    if let Some(ref ov) = options.allowlist {
        let arr = ov
            .get("entries")
            .and_then(|v| v.as_array())
            .or_else(|| ov.as_array());
        if let Some(entries) = arr {
            if check_allowlist_entries(entries, rule_id, rel_path, content_str) {
                return true;
            }
        }
    }
    if let Some(entries) = registry
        .pointer("/enforcement/allowlist")
        .and_then(|v| v.as_array())
    {
        if check_allowlist_entries(entries, rule_id, rel_path, content_str) {
            return true;
        }
    }
    if let Ok(raw) = fs::read_to_string(target_root.join(ALLOWLIST_REL)) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(entries) = val.get("entries").and_then(|v| v.as_array()) {
                if check_allowlist_entries(entries, rule_id, rel_path, content_str) {
                    return true;
                }
            }
        }
    }
    false
}

fn collect_protected_paths(registry: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(arr) = registry
        .pointer("/protected_config_paths")
        .and_then(|v| v.as_array())
    {
        for v in arr {
            if let Some(s) = v.as_str() {
                out.push(normalize_slash(s).trim_start_matches("./").to_string());
            }
        }
    }
    for s in DEFAULT_PROTECTED_SELF_PATHS {
        let norm = s.to_string();
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn is_protected_self_path(rel_path: &str, protected: &[String]) -> bool {
    let norm = normalize_slash(rel_path)
        .trim_start_matches("./")
        .to_string();
    for p in protected {
        let p_clean = p.trim_end_matches('/');
        if norm == p_clean || norm.starts_with(&format!("{p_clean}/")) {
            return true;
        }
        if p.contains('*') && glob_matches(p, &norm) {
            return true;
        }
    }
    false
}

fn string_list_at(registry: &Value, ptr: &str) -> Vec<String> {
    registry
        .pointer(ptr)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn strip_ephemeral_log_redirects(command: &str) -> String {
    if !command.contains('>') && !command.contains("tee") {
        return command.to_string();
    }
    static RE1: OnceLock<Regex> = OnceLock::new();
    static RE2: OnceLock<Regex> = OnceLock::new();
    static RE3: OnceLock<Regex> = OnceLock::new();
    let re1 = RE1.get_or_init(|| {
        Regex::new(r#"(?:&|\d?)>>?\s*(?:/dev/null|/tmp/[^\s;&|)'"`]+|(?:\./)?\.agent/scratch/[^\s;&|)'"`]+)"#).unwrap()
    });
    let mut cleaned = re1
        .replace_all(command, |caps: &regex::Captures| {
            let m = caps.get(0).map(|x| x.as_str()).unwrap_or("");
            if m.contains("..") || m.contains(".agent/scratch/.runtime") {
                m.to_string()
            } else {
                " ".to_string()
            }
        })
        .to_string();
    if cleaned.contains("tee") {
        let re2 = RE2.get_or_init(|| {
            Regex::new(r#"\|\s*tee\s+(?:-a\s+)?(?:/tmp/[^\s;&|)'"`]+|(?:\./)?\.agent/scratch/[^\s;&|)'"`]+)"#).unwrap()
        });
        cleaned = re2
            .replace_all(&cleaned, |caps: &regex::Captures| {
                let m = caps.get(0).map(|x| x.as_str()).unwrap_or("");
                if m.contains("..") || m.contains(".agent/scratch/.runtime") {
                    m.to_string()
                } else {
                    " ".to_string()
                }
            })
            .to_string();
    }
    if cleaned.contains(">&") {
        let re3 = RE3.get_or_init(|| Regex::new(r"\b\d>&\d\b").unwrap());
        cleaned = re3.replace_all(&cleaned, " ").to_string();
    }
    cleaned
}

fn has_shell_redirection_outside_quotes(command: &str) -> bool {
    let stripped = strip_ephemeral_log_redirects(&strip_quotes_for_command_match(command));
    let bytes = stripped.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'>' {
            let prev = if i > 0 { bytes[i - 1] } else { 0 };
            let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
            if prev == b'\\' {
                i += 1;
                continue;
            }
            if next == b'>' {
                return true;
            }
            if !matches!(prev, b'<' | b'>' | b'=' | b'!') && !matches!(next, b'&' | b'=') {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn check_git_mutation(command: &str, allow_stash: bool) -> bool {
    let re = if allow_stash {
        RegexBuilder::new(
            r"\bgit\s+(?:commit|push|reset|clean|checkout|restore|apply|merge|rebase|cherry-pick)\b",
        )
        .case_insensitive(true)
        .build()
    } else {
        RegexBuilder::new(
            r"\bgit\s+(?:commit|push|reset|clean|checkout|restore|apply|merge|rebase|cherry-pick|stash)\b",
        )
        .case_insensitive(true)
        .build()
    };
    let Ok(re) = re else { return false };
    for m in re.find_iter(command) {
        if !command[m.end()..].starts_with('-') {
            return true;
        }
    }
    false
}

fn shell_mutating_token_hits(lower_quote: &str, token: &str) -> bool {
    let t = token.to_lowercase();
    let trimmed = t.trim_end();
    if trimmed == ">" {
        return lower_quote.contains('>');
    }
    let pat = if t.ends_with(' ') {
        format!(r"(?:^|[\s;&|(]){}(?:\s|$)", regex::escape(trimmed))
    } else {
        format!(r"(?:^|[\s;&|(]){}", regex::escape(trimmed))
    };
    Regex::new(&pat)
        .map(|re| re.is_match(lower_quote))
        .unwrap_or(false)
}

fn check_r10_code_conventions(
    rel_path: &str,
    content: &str,
    target_root: &Path,
    registry: &Value,
    options: &GuardOptions,
) -> Option<(String, String)> {
    let norm_rel = normalize_slash(rel_path);
    let mut rules: Vec<R10Rule> = Vec::new();
    if let Some(arr) = registry
        .pointer("/enforcement/rules/code_conventions/checks")
        .and_then(|v| v.as_array())
    {
        for item in arr {
            let raw_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let pattern = item.get("pattern").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if raw_id.is_empty() || pattern.is_empty() {
                continue;
            }
            let id = if raw_id.starts_with("R10-") {
                raw_id.to_string()
            } else {
                format!("R10-{raw_id}")
            };
            let to_globs = |k: &str| -> Vec<String> {
                item.get(k)
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                    .unwrap_or_default()
            };
            let mut path_globs = to_globs("path_globs");
            if path_globs.is_empty() {
                path_globs = to_globs("applies_to");
            }
            rules.push(R10Rule {
                id,
                path_globs,
                exclude_globs: to_globs("exclude_globs"),
                message: item.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                pattern,
                flags: item.get("flags").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            });
        }
    }

    for rule in rules {
        if rule.exclude_globs.iter().any(|g| glob_matches(g, &norm_rel)) {
            continue;
        }
        if !rule.path_globs.iter().any(|g| glob_matches(g, &norm_rel)) {
            continue;
        }
        let ci = rule.flags.contains('i');
        if !smart_regex_is_match(&rule.pattern, content, ci) {
            continue;
        }
        if is_allowlisted(target_root, registry, options, &rule.id, &norm_rel, Some(content)) {
            continue;
        }
        return Some((rule.id, rule.message));
    }

    // Semantic R10: no-cross-service-data-using (`Cogain.Services.<X>.Data`, `<X>.Data`, `Cogain.<X>.Infrastructure.Data`)
    if glob_matches("backend/src/Services/**/*.cs", &norm_rel) {
        if let Some(own_service) = extract_backend_service_name(&norm_rel) {
            if let Ok(re) = Regex::new(
                r"(?m)^\s*using\s+(?:static\s+)?(?:Cogain\.(?:Services\.)?)?([A-Za-z0-9_]+)\.(?:Infrastructure\.)?Data\b",
            ) {
                for cap in re.captures_iter(content) {
                    if let Some(used_svc) = cap.get(1).map(|m| m.as_str()) {
                        if used_svc != own_service
                            && !matches!(used_svc, "BuildingBlocks" | "Shared" | "Common" | "System" | "Microsoft")
                            && !is_allowlisted(
                                target_root,
                                registry,
                                options,
                                "R10-no-cross-service-data-using",
                                &norm_rel,
                                Some(content),
                            )
                        {
                            return Some((
                                "R10-no-cross-service-data-using".to_string(),
                                format!(
                                    "Service `{own_service}` không được `using` trực tiếp tầng Data của `{used_svc}` (dùng gRPC/MassTransit hoặc contract)."
                                ),
                            ));
                        }
                    }
                }
            }
        }
    }

    // Semantic R10: missing-static-asset (relative imports + `public/` assets when check_fs=true)
    if glob_matches("frontend/**/*.{ts,tsx,js,jsx,css}", &norm_rel) {
        if options.check_fs {
            let file_dir = target_root.join(&norm_rel).parent().unwrap_or(target_root).to_path_buf();
            if let Ok(re_rel) = Regex::new(r#"(?:import\s+(?:[^'"]*\s+from\s+)?|from\s+|require\(\s*)['"](\.\.?/[^'"]+)['"]"#) {
                for cap in re_rel.captures_iter(content) {
                    if let Some(rel_imp) = cap.get(1).map(|m| m.as_str()) {
                        let cand = file_dir.join(rel_imp);
                        let has_ext = Path::new(rel_imp).extension().is_some();
                        let exists = if has_ext {
                            cand.exists()
                        } else {
                            [".ts", ".tsx", ".js", ".jsx", ".css", "/index.ts", "/index.tsx"]
                                .iter()
                                .any(|ext| PathBuf::from(format!("{}{ext}", cand.display())).exists())
                        };
                        if !exists
                            && !is_allowlisted(
                                target_root,
                                registry,
                                options,
                                "R10-missing-static-asset",
                                &norm_rel,
                                Some(content),
                            )
                        {
                            return Some((
                                "R10-missing-static-asset".to_string(),
                                format!("Asset/module import `{rel_imp}` không tồn tại trên đĩa."),
                            ));
                        }
                    }
                }
            }
        }
        if let Some(app_name) = extract_frontend_app_name(&norm_rel) {
            let public_dir = target_root.join("frontend/apps").join(app_name).join("public");
            if public_dir.is_dir() {
                if let Ok(re) = Regex::new(r#"(?:src\s*=\s*["']|url\(\s*["']?)(/[^"')\s?#]+)"#) {
                    for cap in re.captures_iter(content) {
                        if let Some(asset) = cap.get(1).map(|m| m.as_str()) {
                            if asset.starts_with("/api/")
                                || asset.starts_with("//")
                                || asset.starts_with("/assets/")
                            {
                                continue;
                            }
                            let rel_asset = asset.trim_start_matches('/');
                            if !rel_asset.contains('.') {
                                continue;
                            }
                            if !public_dir.join(rel_asset).exists()
                                && !is_allowlisted(
                                    target_root,
                                    registry,
                                    options,
                                    "R10-missing-static-asset",
                                    &norm_rel,
                                    Some(content),
                                )
                            {
                                return Some((
                                    "R10-missing-static-asset".to_string(),
                                    format!(
                                        "Static asset `{asset}` không tồn tại trong `frontend/apps/{app_name}/public/`."
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

fn extract_backend_service_name(rel: &str) -> Option<&str> {
    let rest = rel.strip_prefix("backend/src/Services/")?;
    rest.split('/').next()
}

fn extract_frontend_app_name(rel: &str) -> Option<&str> {
    let rest = rel.strip_prefix("frontend/apps/")?;
    rest.split('/').next()
}

fn command_looks_like_writing_path(cmd_after_ephemeral_strip: &str, target: &str) -> bool {
    let low_cmd = cmd_after_ephemeral_strip.to_lowercase();
    let low_target = target.to_lowercase();
    if !low_cmd.contains(&low_target) {
        return false;
    }
    let escaped_t = regex::escape(&low_target);
    let redirect_pat = format!(r#"(?:>>?|tee\s+(?:-a\s+)?)\s*['"]?{escaped_t}"#);
    if Regex::new(&redirect_pat).map(|r| r.is_match(&low_cmd)).unwrap_or(false) {
        return true;
    }
    let mut_pat = format!(
        r"(?:^|[\s;&|(])(?:rm|mv|cp|sed\s+-i|perl\s+-i|touch|truncate|chmod|chown|ln)\b[^;\n|]*{escaped_t}"
    );
    if Regex::new(&mut_pat).map(|r| r.is_match(&low_cmd)).unwrap_or(false) {
        return true;
    }
    let inline_pat = format!(r"(?:writefile|writealltext|open\([^)]*)[^\n]*{escaped_t}");
    Regex::new(&inline_pat).map(|r| r.is_match(&low_cmd)).unwrap_or(false)
}

fn extract_shell_c_bodies(cmd: &str) -> Vec<String> {
    if !cmd.contains(" -") {
        return Vec::new();
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:^|[;&|`(])\s*(?:env\s+)?(?:bash|sh|zsh|dash)(?:\s+--?[A-Za-z0-9_-]+)*\s+-[A-Za-z]*c\s+(?:"([^"]*)"|'([^']*)')"#,
        )
        .unwrap()
    });
    let mut out = Vec::new();
    for cap in re.captures_iter(cmd) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
            out.push(m.as_str().to_string());
        }
    }
    out
}

fn command_has_any_write_hint(low_cmd: &str) -> bool {
    low_cmd.contains('>')
        || [
            "tee",
            "rm",
            "mv",
            "cp",
            "sed",
            "perl",
            "touch",
            "truncate",
            "chmod",
            "chown",
            "ln",
            "writefile",
            "writealltext",
            "open(",
        ]
        .iter()
        .any(|k| low_cmd.contains(k))
}

#[derive(Debug, Clone)]
pub struct GuardDecision {
    pub blocked: bool,
    pub rule_id: Option<String>,
    pub reason: Option<String>,
}

pub fn evaluate_boundary_payload(payload: &Value, options: &GuardOptions) -> GuardDecision {
    let root = match &options.root {
        Some(r) => r.clone(),
        None => match resolve_target_root(None) {
            Ok(r) => r,
            Err(_) => {
                return GuardDecision {
                    blocked: false,
                    rule_id: None,
                    reason: None,
                }
            }
        },
    };
    let Some(reg_cache) = load_registry_cached(&root) else {
        return GuardDecision {
            blocked: false,
            rule_id: None,
            reason: None,
        };
    };
    let registry = &reg_cache.raw;

    let tool_name = payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let tool_input = payload
        .get("tool_input")
        .or_else(|| payload.get("input"))
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    let raw_command = tool_input
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_bash = matches!(
        tool_name,
        "Bash" | "bash" | "RunCommand" | "run_command" | "shell"
    ) || (!raw_command.is_empty() && tool_input.get("file_path").is_none());

    let resolved = resolve_role(options, raw_command, &root, registry);
    let protected_paths = collect_protected_paths(registry);
    let test_paths = string_list_at(&registry, "/test_paths");
    let mig_paths = string_list_at(&registry, "/migration_paths");

    // 1. Write target checks
    let mut candidate_paths: Vec<String> = Vec::new();
    for key in ["file_path", "TargetFile", "path", "AbsolutePath"] {
        if let Some(s) = tool_input.get(key).and_then(|v| v.as_str()) {
            candidate_paths.push(s.to_string());
        }
    }
    if let Some(arr) = tool_input.get("paths").and_then(|v| v.as_array()) {
        for v in arr {
            if let Some(s) = v.as_str() {
                candidate_paths.push(s.to_string());
            }
        }
    }

    let new_content = tool_input
        .get("new_content")
        .or_else(|| tool_input.get("content"))
        .or_else(|| tool_input.get("new_string"))
        .or_else(|| tool_input.get("CodeContent"))
        .or_else(|| tool_input.get("Replacement"))
        .and_then(|v| v.as_str());

    for raw_p in candidate_paths {
        let Some(rel) = resolve_write_target(
            &raw_p,
            &root,
            &options.checkout_roots,
            options.check_fs,
        ) else {
            continue;
        };

        // R3 self-protect
        if is_protected_self_path(&rel, &protected_paths) && resolved.role != "maintainer" {
            return GuardDecision {
                blocked: true,
                rule_id: Some("R3-self-protect".to_string()),
                reason: Some(format!(
                    "R3-self-protect: `{rel}` thuộc vùng cấu hình/guard được bảo vệ; chỉ `maintainer` được phép chỉnh sửa."
                )),
            };
        }

        // R7 migration-write
        if mig_paths.iter().any(|g| glob_matches(g, &rel)) && resolved.role != "maintainer" {
            return GuardDecision {
                blocked: true,
                rule_id: Some("R7-migration-write".to_string()),
                reason: Some(format!(
                    "R7-migration-write: CẤM agent sửa tay file migration/snapshot `{rel}`."
                )),
            };
        }

        // R2 test-write ownership
        let is_test_file = test_paths.iter().any(|g| glob_matches(g, &rel));
        if is_test_file && !matches!(resolved.role.as_str(), "test-author" | "maintainer") {
            return GuardDecision {
                blocked: true,
                rule_id: Some("R2-test-write".to_string()),
                reason: Some(format!(
                    "R2-test-write: tệp test `{rel}` thuộc quyền `test-author` (role hiện tại: `{}`).",
                    resolved.role
                )),
            };
        }

        // R4 write boundaries (`write_paths` & `deny_write_paths`)
        if let Some(ref entry) = resolved.agent_entry {
            if entry.kind == "gate" {
                return GuardDecision {
                    blocked: true,
                    rule_id: Some("R4-outside-write-path".to_string()),
                    reason: Some(format!(
                        "R4-outside-write-path: agent `{}` chỉ đọc, không được ghi `{rel}`.",
                        entry.name
                    )),
                };
            }
            if entry.deny_write_paths.iter().any(|g| glob_matches(g, &rel)) {
                return GuardDecision {
                    blocked: true,
                    rule_id: Some("R4-outside-write-path".to_string()),
                    reason: Some(format!(
                        "R4-outside-write-path: `{rel}` nằm trong deny_write_paths của `{}`.",
                        entry.name
                    )),
                };
            }
            let shared = string_list_at(&registry, "/shared_write_paths");
            let in_shared = shared.iter().any(|g| glob_matches(g, &rel));
            if !in_shared
                && !entry.write_paths.is_empty()
                && !entry.write_paths.iter().any(|g| glob_matches(g, &rel))
            {
                return GuardDecision {
                    blocked: true,
                    rule_id: Some("R4-outside-write-path".to_string()),
                    reason: Some(format!(
                        "R4-outside-write-path: `{rel}` nằm ngoài write_paths của `{}`.",
                        entry.name
                    )),
                };
            }
        }

        // R10 code conventions (maintainer allowed!)
        if resolved.role != "maintainer" {
            if let Some(txt) = new_content {
                if let Some((rule_id, msg)) =
                    check_r10_code_conventions(&rel, txt, &root, &registry, options)
                {
                    return GuardDecision {
                        blocked: true,
                        rule_id: Some(rule_id),
                        reason: Some(msg),
                    };
                }
            }
        }
    }

    if !is_bash || raw_command.trim().is_empty() {
        return GuardDecision {
            blocked: false,
            rule_id: None,
            reason: None,
        };
    }

    // 2. Bash command analysis
    let body_stripped = strip_heredoc_data_bodies(raw_command);
    let quote_stripped = strip_quotes_for_command_match(&body_stripped);
    let eph_stripped_body = strip_ephemeral_log_redirects(&body_stripped);
    let eph_stripped_quote = strip_ephemeral_log_redirects(&quote_stripped);
    let lower_eph_body = eph_stripped_body.to_lowercase();
    let lower_eph_quote = eph_stripped_quote.to_lowercase();

    if resolved.inline_clamped
        && matches!(resolved.base_role.as_str(), "verifier" | "researcher" | "reviewer")
    {
        return GuardDecision {
            blocked: true,
            rule_id: Some("R4-gate-readonly-shell".to_string()),
            reason: Some(format!(
                "R4-gate-readonly-shell: agent readonly `{}` không được đổi role inline sang `{}`.",
                resolved.base_role,
                resolved.inline_role.as_deref().unwrap_or("")
            )),
        };
    }

    // R3 self-protect shell (short-circuit if no write verb in command!)
    if resolved.role != "maintainer" && command_has_any_write_hint(&lower_eph_body) {
        for p in &protected_paths {
            let p_clean = expand_tilde_and_env(p.trim_end_matches('/'));
            if command_looks_like_writing_path(&eph_stripped_body, &p_clean) {
                return GuardDecision {
                    blocked: true,
                    rule_id: Some("R3-self-protect-shell".to_string()),
                    reason: Some(format!(
                        "R3-self-protect-shell: lệnh shell chạm vùng được bảo vệ `{p_clean}` (cần `maintainer`)."
                    )),
                };
            }
        }
        if command_looks_like_writing_path(&eph_stripped_body, ".agent/scratch/.runtime/agent-role")
        {
            return GuardDecision {
                blocked: true,
                rule_id: Some("R3-self-protect-shell".to_string()),
                reason: Some(
                    "R3-self-protect-shell: không được tự ghi `.agent/scratch/.runtime/agent-role`."
                        .to_string(),
                ),
            };
        }
    }

    // Unwrap quoted shell -c "..." so R1/R8 inspect actual shell sub-commands without triggering on rg/grep literals
    let shell_c_inner = extract_shell_c_bodies(&eph_stripped_body);

    // R1 test-runner BEFORE R2 test-write-shell (RegexSet + smart patterns)
    if !matches!(resolved.role.as_str(), "verifier" | "test-author" | "maintainer") {
        let hit = group_matches(&reg_cache, "test_runner", &eph_stripped_quote)
            || shell_c_inner
                .iter()
                .any(|s| group_matches(&reg_cache, "test_runner", s));
        if hit {
            let deny_msg = reg_cache
                .groups
                .get("test_runner")
                .map(|g| g.deny_message.as_str())
                .unwrap_or("Chỉ verifier/test-author được chạy test runner");
            return GuardDecision {
                blocked: true,
                rule_id: Some("R1-test-runner".to_string()),
                reason: Some(deny_msg.to_string()),
            };
        }
    }

    // R8 build-runner (RegexSet + smart patterns)
    if !matches!(resolved.role.as_str(), "verifier" | "test-author" | "maintainer") {
        let hit = group_matches(&reg_cache, "build_runner", &eph_stripped_quote)
            || shell_c_inner
                .iter()
                .any(|s| group_matches(&reg_cache, "build_runner", s));
        if hit {
            let deny_msg = reg_cache
                .groups
                .get("build_runner")
                .map(|g| g.deny_message.as_str())
                .unwrap_or("Chỉ verifier/maintainer được chạy build/typecheck");
            return GuardDecision {
                blocked: true,
                rule_id: Some("R8-build-runner".to_string()),
                reason: Some(deny_msg.to_string()),
            };
        }
    }

    // R2 test-write-shell (only evaluate mutating tokens when test marker is actually present!)
    if !matches!(resolved.role.as_str(), "test-author" | "maintainer") {
        let markers = string_list_at(registry, "/enforcement/rules/test_write/shell_path_markers");
        let hits_marker = markers.iter().any(|m| lower_eph_body.contains(&m.to_lowercase()));
        if hits_marker {
            let tokens = string_list_at(registry, "/enforcement/rules/test_write/shell_mutating_tokens");
            let hits_mut = tokens.iter().any(|t| shell_mutating_token_hits(&lower_eph_quote, t));
            if hits_mut {
                return GuardDecision {
                    blocked: true,
                    rule_id: Some("R2-test-write-shell".to_string()),
                    reason: Some(
                        "R2-test-write-shell: lệnh shell sửa/xóa tệp test phải do `test-author` thực hiện."
                            .to_string(),
                    ),
                };
            }
        }
    }

    // R7 migration-write-shell (only evaluate mutating tokens when migration marker is actually present!)
    if resolved.role != "maintainer" {
        let hits_mig = lower_eph_body.contains("/migrations/")
            || lower_eph_body.contains(".designer.cs")
            || lower_eph_body.contains("modelsnapshot.cs");
        if hits_mig {
            let tokens = string_list_at(registry, "/enforcement/rules/test_write/shell_mutating_tokens");
            let hits_mut = tokens.iter().any(|t| shell_mutating_token_hits(&lower_eph_quote, t));
            if hits_mut {
                return GuardDecision {
                    blocked: true,
                    rule_id: Some("R7-migration-write-shell".to_string()),
                    reason: Some(
                        "R7-migration-write-shell: cấm sửa/xóa tay file migration EF Core qua shell."
                            .to_string(),
                    ),
                };
            }
        }
    }

    // R5 secret_inline, R6 db_destructive, R9 migration_runner (RegexSet + smart patterns)
    for (group, rule_id) in [
        ("secret_inline", "R5-secret-inline"),
        ("db_destructive", "R6-db-destructive"),
        ("migration_runner", "R9-migration-runner"),
    ] {
        if group == "migration_runner" && resolved.role == "maintainer" {
            continue;
        }
        let matched = if group == "secret_inline" {
            group_matches(&reg_cache, group, &eph_stripped_body)
        } else {
            group_matches(&reg_cache, group, &eph_stripped_quote)
                || group_matches(&reg_cache, group, &eph_stripped_body)
        };
        if matched && !is_allowlisted(&root, registry, options, rule_id, "", Some(&body_stripped)) {
            let deny_msg = reg_cache
                .groups
                .get(group)
                .map(|g| g.deny_message.as_str())
                .unwrap_or(rule_id);
            return GuardDecision {
                blocked: true,
                rule_id: Some(rule_id.to_string()),
                reason: Some(deny_msg.to_string()),
            };
        }
    }

    // R4 readonly shell gate
    if matches!(resolved.role.as_str(), "verifier" | "researcher" | "reviewer") {
        let allow_stash = resolved.role == "verifier";
        let has_inline_write = resolved.role != "maintainer"
            && Regex::new(
                r#"(?i)\b(?:python[23]?|node|perl|ruby)\b[^\n]*(?:open\s*\([^)]*,\s*['"][wa]['"]|writeFile|\.write\s*\(|unlink|rmtree|rename\s*\()"#,
            )
            .map(|r| r.is_match(&eph_stripped_body))
            .unwrap_or(false);
        let is_bad = has_shell_redirection_outside_quotes(&body_stripped)
            || check_git_mutation(&eph_stripped_quote, allow_stash)
            || has_inline_write
            || smart_regex_is_match(
                r"(?:^|[;&|(`])\s*(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*(?:rm|rmdir|mv|cp|chmod|chown|sed\s+-i|perl\s+-i|truncate|mktemp|dd|touch|mkdir|tee)\b",
                &eph_stripped_quote,
                true,
            );
        if is_bad {
            return GuardDecision {
                blocked: true,
                rule_id: Some("R4-gate-readonly-shell".to_string()),
                reason: Some(format!(
                    "R4-gate-readonly-shell: role `{}` chỉ được chạy lệnh read-only.",
                    resolved.role
                )),
            };
        }
    }

    GuardDecision {
        blocked: false,
        rule_id: None,
        reason: None,
    }
}

pub fn evaluate_boundary_checks(checks: &[Value], options: &GuardOptions) -> Option<String> {
    for chk in checks {
        let d = evaluate_boundary_payload(chk, options);
        if d.blocked {
            return d.reason;
        }
    }
    None
}

pub fn evaluate_boundary_checks_detailed(checks: &[Value], options: &GuardOptions) -> GuardDecision {
    for chk in checks {
        let d = evaluate_boundary_payload(chk, options);
        if d.blocked {
            return d;
        }
    }
    GuardDecision {
        blocked: false,
        rule_id: None,
        reason: None,
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast guard - Kiểm tra ranh giới R1-R10 cho Write/Bash/ApplyPatch\n\nDùng:\n  cogain-fast guard [--sandbox] [--root <dir>] [--agent <name>] [--role <role>] [--check-command <cmd> | --check-write <path>]"
        );
        return EXIT_OK;
    }

    let mut sandbox = false;
    let mut root_arg: Option<String> = None;
    let mut agent_name: Option<String> = None;
    let mut role_override: Option<String> = None;
    let mut check_cmd: Option<String> = None;
    let mut check_write: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--sandbox" => sandbox = true,
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--agent" if i + 1 < args.len() => {
                i += 1;
                agent_name = Some(args[i].clone());
            }
            "--role" if i + 1 < args.len() => {
                i += 1;
                role_override = Some(args[i].clone());
            }
            "--check-command" if i + 1 < args.len() => {
                i += 1;
                check_cmd = Some(args[i].clone());
            }
            "--check-write" if i + 1 < args.len() => {
                i += 1;
                check_write = Some(args[i].clone());
            }
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("{msg}");
            return EXIT_FAIL;
        }
    };

    let options = GuardOptions {
        root: Some(root),
        sandbox,
        agent_name,
        role_override,
        env_role: if sandbox {
            Some("implementer".to_string())
        } else {
            None
        },
        state_role: if sandbox { Some(String::new()) } else { None },
        ..Default::default()
    };

    let payload: Value = if let Some(cmd) = check_cmd {
        json!({ "tool_name": "Bash", "tool_input": { "command": cmd } })
    } else if let Some(path) = check_write {
        json!({ "tool_name": "Write", "tool_input": { "file_path": path } })
    } else {
        let mut stdin_buf = String::new();
        if std::io::stdin().read_to_string(&mut stdin_buf).is_err() || stdin_buf.trim().is_empty() {
            return EXIT_OK;
        }
        match serde_json::from_str(&stdin_buf) {
            Ok(v) => v,
            Err(_) => return EXIT_OK,
        }
    };

    let decision = evaluate_boundary_payload(&payload, &options);
    if decision.blocked {
        eprintln!("{}", decision.reason.unwrap_or_default());
        return EXIT_POLICY_DENY;
    }
    EXIT_OK
}

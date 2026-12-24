use crate::common::{
    append_with_rotation, now_iso_utc, redact_secrets, resolve_target_root, sha256_hex,
    smart_regex_is_match, EXIT_FAIL, EXIT_OK, EXIT_POLICY_DENY,
};
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const ROLE_TTL_MS: u128 = 14 * 60 * 60 * 1000;
const ALLOWLIST_REL: &str = ".agent/contracts/guard-allowlist.json";
const STATE_ROLE_REL: &str = ".agent/scratch/.runtime/agent-role";
const REGISTRY_REL: &str = ".agent/contracts/agent-registry.json";

const STATIC_ASSET_EXTS: &[&str] = &[
    "css", "scss", "sass", "less", "svg", "png", "jpg", "jpeg", "gif", "webp", "ico", "woff",
    "woff2", "ttf", "eot", "json", "wasm", "mp4", "webm", "pdf", "html", "txt",
];

const DEFAULT_PROTECTED_SELF_PATHS: &[&str] = &[
    ".agent/contracts/agent-registry.json",
    ".agent/contracts/ast-ratchets.json",
    ".agent/contracts/guard-allowlist.json",
    ".agent/scripts/cogain-fast.sh",
    ".agent/scripts/ensure-rust-tools.sh",
    ".agent/tools/cogain-fast/",
    ".agent/harness/agy/hooks.json",
    ".agent/harness/claude/settings.json",
    ".agent/harness/codex/hooks.json",
    ".agent/harness/omp/hooks/pre/boundary-guard.ts",
    ".agent/harness/omp/hooks/pre/workflow-context.ts",
    ".agent/harness/lsp/install-warm-lsp.sh",
    ".agent/harness/lsp/run-lsp-mcp.sh",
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
    pub conversation_id: Option<String>,
    pub slice_allowed_paths: Vec<String>,
}

#[derive(Clone, Debug)]
struct R10Rule {
    id: String,
    path_globs: Vec<String>,
    exclude_globs: Vec<String>,
    message: String,
    pattern: String,
    flags: String,
    mode: String,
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
    allowlist_mtime_ms: u128,
    raw: Value,
    groups: HashMap<String, CompiledGroup>,
    r10_rules: Vec<R10Rule>,
    disk_allowlist: Vec<Value>,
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

fn parse_r10_rules_from_registry(registry: &Value) -> Vec<R10Rule> {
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
            let mode = item
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("deny")
                .to_ascii_lowercase();
            rules.push(R10Rule {
                id,
                path_globs,
                exclude_globs: to_globs("exclude_globs"),
                message: item.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                pattern,
                flags: item.get("flags").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                mode,
            });
        }
    }
    rules
}

fn load_registry_cached(root: &Path) -> Option<RegistryCache> {
    let reg_path = root.join(REGISTRY_REL);
    let mtime = file_mtime_ms(&reg_path)?;
    let allow_path = root.join(ALLOWLIST_REL);
    let allow_mtime = file_mtime_ms(&allow_path).unwrap_or(0);
    let mutex = REGISTRY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = mutex.lock() {
        if let Some(hit) = guard.get(&reg_path) {
            if hit.mtime_ms == mtime && hit.allowlist_mtime_ms == allow_mtime {
                return Some(hit.clone());
            }
        }
    }
    let text = fs::read_to_string(&reg_path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    let mut groups = HashMap::new();
    for g in [
        "test_runner",
        "secret_inline",
        "secret_source",
        "secret_reader",
        "db_direct_client",
        "db_destructive",
        "migration_runner",
        "raw_browser_launch",
        "raw_browser_playwright_import",
        "raw_browser_login",
    ] {
        groups.insert(g.to_string(), build_compiled_group(&val, g));
    }
    let r10_rules = parse_r10_rules_from_registry(&val);
    let disk_allowlist = fs::read_to_string(&allow_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("entries").and_then(|e| e.as_array()).cloned())
        .unwrap_or_default();
    let entry = RegistryCache {
        mtime_ms: mtime,
        allowlist_mtime_ms: allow_mtime,
        raw: val,
        groups,
        r10_rules,
        disk_allowlist,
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
/// Đường dẫn có nằm trong phạm vi luật R10-raw-browser-launch không (đã trừ exclude_globs).
fn raw_browser_path_restricted(cache: &RegistryCache, rel: &str) -> bool {
    let norm = normalize_slash(rel);
    let globs = |key: &str| {
        string_list_at(
            &cache.raw,
            &format!("/enforcement/rules/raw_browser_launch/{key}"),
        )
    };
    globs("path_globs").iter().any(|g| glob_matches(g, &norm))
        && !globs("exclude_globs").iter().any(|g| glob_matches(g, &norm))
}

/// Quét script tìm lệnh mở trình duyệt thô. `Err(chi tiết)` là vi phạm;
/// `Ok(true)` là có ngoại lệ `cogain-allow-raw-browser: <lý do>` ngay trên hoặc cùng dòng.
fn raw_browser_scan(cache: &RegistryCache, text: &str) -> Result<bool, String> {
    let marker = cache
        .raw
        .pointer("/enforcement/rules/raw_browser_launch/allow_marker")
        .and_then(|v| v.as_str())
        .unwrap_or("cogain-allow-raw-browser:");
    let has_marker = |line: &str| {
        line.find(marker)
            .is_some_and(|p| !line[p + marker.len()..].trim().is_empty())
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut escaped = false;
    for (i, line) in lines.iter().enumerate() {
        if !group_matches(cache, "raw_browser_launch", line) {
            continue;
        }
        if has_marker(line) || (i > 0 && has_marker(lines[i - 1])) {
            escaped = true;
            continue;
        }
        return Err(format!("dòng {}: `{}`", i + 1, line.trim()));
    }
    if group_matches(cache, "raw_browser_playwright_import", text)
        && group_matches(cache, "raw_browser_login", text)
    {
        if lines.iter().any(|l| has_marker(l)) {
            return Ok(true);
        }
        return Err("import `playwright` kèm đăng nhập riêng".to_string());
    }
    Ok(escaped)
}

fn raw_browser_deny(cache: &RegistryCache, rel: &str, detail: &str) -> GuardDecision {
    let base = cache
        .raw
        .pointer("/enforcement/rules/raw_browser_launch/deny_message")
        .and_then(|v| v.as_str())
        .unwrap_or("R10-raw-browser-launch");
    GuardDecision::deny(
        "R10-raw-browser-launch",
        format!("{base}\nTệp: `{rel}` ({detail})"),
    )
}

fn raw_browser_escape_warn(rel: &str) -> GuardDecision {
    GuardDecision::warn(
        "R10-raw-browser-launch",
        format!("R10-raw-browser-launch: `{rel}` dùng ngoại lệ cogain-allow-raw-browser; lần dùng đã được ghi vào agent-friction.jsonl."),
    )
}

/// Các đích ghi (`>`, `>>`, `tee`) của lệnh Bash: (đường dẫn tương đối, đường dẫn tuyệt đối).
fn bash_redirect_targets(root: &Path, options: &GuardOptions, raw_command: &str) -> Vec<(String, PathBuf)> {
    static REDIRECT_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?:\d?>>?|\btee(?:\s+-a)?)\s*['"]?([^\s'"<>|&;()`]+)"#).unwrap()
    });
    REDIRECT_RE
        .captures_iter(raw_command)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .filter_map(|target| {
            let (rel, effective_root) = resolve_write_target_with_root(
                target,
                root,
                &options.checkout_roots,
                options.check_fs,
            )?;
            let abs = effective_root.join(&rel);
            Some((rel, abs))
        })
        .collect()
}

/// Tìm đích ghi Bash nằm trong phạm vi luật raw-browser.
fn raw_browser_bash_redirect_target(
    cache: &RegistryCache,
    root: &Path,
    options: &GuardOptions,
    raw_command: &str,
) -> Option<String> {
    bash_redirect_targets(root, options, raw_command)
        .into_iter()
        .map(|(rel, _)| rel)
        .find(|rel| raw_browser_path_restricted(cache, rel))
}

/// R10-e2e-new-file: tệp script e2e dưới `frontend/<app>/e2e/` chưa có trên đĩa thì không được tạo mới; tệp có sẵn vẫn sửa được.
fn e2e_new_file_violation(cache: &RegistryCache, rel: &str, abs: &Path) -> bool {
    let norm = normalize_slash(rel);
    string_list_at(&cache.raw, "/enforcement/rules/e2e_new_file/path_globs")
        .iter()
        .any(|g| glob_matches(g, &norm))
        && !abs.exists()
}

fn e2e_new_file_deny(cache: &RegistryCache, rel: &str) -> GuardDecision {
    let base = cache
        .raw
        .pointer("/enforcement/rules/e2e_new_file/deny_message")
        .and_then(|v| v.as_str())
        .unwrap_or("R10-e2e-new-file");
    GuardDecision::deny("R10-e2e-new-file", format!("{base}\nTệp: `{rel}`"))
}

/// Liệt kê tệp vi phạm luật raw-browser, gồm cả tệp bị ignore (vd. `frontend/**/e2e/` nằm trong .git/info/exclude); chỉ báo cáo, không sửa.
fn scan_raw_browser_violations(root: &Path, cache: &RegistryCache) -> Vec<String> {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-co", "--", "frontend", ".agent/e2e", ".agent/scratch", ".agent/reports", ":(exclude)**/node_modules/**"])
        .output()
    else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for rel in String::from_utf8_lossy(&out.stdout).lines() {
        if ![".cjs", ".js", ".mjs", ".ts"].iter().any(|ext| rel.ends_with(ext)) {
            continue;
        }
        let Ok(text) = fs::read_to_string(root.join(rel)) else {
            continue;
        };
        let Err(detail) = raw_browser_scan(cache, &text) else {
            continue;
        };
        if raw_browser_path_restricted(cache, rel) {
            hits.push(format!("{rel}: {detail}"));
        }
    }
    hits.sort();
    hits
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

pub(crate) fn glob_matches(glob: &str, rel_path: &str) -> bool {
    glob_matches_bounded(glob, rel_path, 0)
}

fn glob_matches_bounded(glob: &str, rel_path: &str, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let rel = normalize_slash(rel_path).trim_start_matches("./").to_string();
    let clean_glob = glob.trim_start_matches("./");
    if let (Some(l), Some(r)) = (clean_glob.find('{'), clean_glob.find('}')) {
        if l < r {
            let prefix = &clean_glob[..l];
            let suffix = &clean_glob[r + 1..];
            let opts: Vec<&str> = clean_glob[l + 1..r].split(',').collect();
            if opts.len() > 24 {
                return false;
            }
            for opt in opts {
                let expanded = format!("{prefix}{opt}{suffix}");
                if glob_matches_bounded(&expanded, &rel, depth + 1) {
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

fn resolve_common_git_dir(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    if dot_git.is_dir() {
        return Some(canonicalize_with_nonexistent(&dot_git));
    }
    if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let line = content.lines().find(|l| l.trim_start().starts_with("gitdir:"))?;
        let raw_gitdir = line.trim_start().strip_prefix("gitdir:")?.trim();
        let gitdir = if Path::new(raw_gitdir).is_absolute() {
            PathBuf::from(raw_gitdir)
        } else {
            repo_root.join(raw_gitdir)
        };
        let gitdir_canon = canonicalize_with_nonexistent(&lexical_clean(&gitdir));
        let commondir_file = gitdir_canon.join("commondir");
        if commondir_file.is_file() {
            if let Ok(common_rel) = fs::read_to_string(&commondir_file) {
                let common = gitdir_canon.join(common_rel.trim());
                return Some(canonicalize_with_nonexistent(&lexical_clean(&common)));
            }
        }
        return gitdir_canon.parent().and_then(|p| p.parent()).map(canonicalize_with_nonexistent);
    }
    None
}

fn find_linked_worktree_root(abs_canon: &Path, root_canon: &Path) -> Option<PathBuf> {
    let main_common = resolve_common_git_dir(root_canon);
    let mut cur = if abs_canon.is_dir() {
        abs_canon.to_path_buf()
    } else {
        abs_canon.parent()?.to_path_buf()
    };
    for _ in 0..16 {
        if cur.join(".git").exists() {
            let cand_canon = canonicalize_with_nonexistent(&cur);
            if cand_canon == *root_canon {
                return Some(cand_canon);
            }
            if let (Some(mc), Some(cc)) = (&main_common, resolve_common_git_dir(&cand_canon)) {
                if *mc == cc {
                    return Some(cand_canon);
                }
            }
            return None;
        }
        if !cur.pop() {
            break;
        }
    }
    None
}

fn resolve_write_target_with_root(
    raw_path: &str,
    target_root: &Path,
    checkout_roots: &[String],
    check_fs: bool,
) -> Option<(String, PathBuf)> {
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
                return Some((p_norm[r_norm.len() + 1..].to_string(), PathBuf::from(r_norm)));
            }
            let r_no_slash = r_norm.trim_start_matches('/');
            if !r_no_slash.is_empty() && p_no_slash.starts_with(&format!("{r_no_slash}/")) {
                return Some((
                    p_no_slash[r_no_slash.len() + 1..].to_string(),
                    PathBuf::from(r_norm),
                ));
            }
        }
        if !Path::new(&p_norm).is_absolute() {
            return Some((
                normalize_slash(&lexical_clean(Path::new(&p_norm)).to_string_lossy())
                    .trim_start_matches("./")
                    .to_string(),
                target_root.to_path_buf(),
            ));
        }
        // Preserve leading slash for out-of-repo absolute paths!
        return Some((p_norm, target_root.to_path_buf()));
    }

    let root_canon = canonicalize_with_nonexistent(target_root);
    let p = Path::new(trimmed);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else if trimmed.starts_with("home/") || trimmed.starts_with("Users/") || trimmed.starts_with("mnt/") {
        let recovered = PathBuf::from(format!("/{trimmed}"));
        let recovered_canon = canonicalize_with_nonexistent(&lexical_clean(&recovered));
        if recovered.exists() || find_linked_worktree_root(&recovered_canon, &root_canon).is_some() {
            recovered
        } else {
            root_canon.join(p)
        }
    } else {
        root_canon.join(p)
    };
    let abs_canon = canonicalize_with_nonexistent(&lexical_clean(&joined));
    if let Ok(rel_path) = abs_canon.strip_prefix(&root_canon) {
        return Some((
            normalize_slash(&rel_path.to_string_lossy()),
            root_canon,
        ));
    }
    for cr in checkout_roots {
        let cr_canon = canonicalize_with_nonexistent(Path::new(cr));
        if let Ok(rel_path) = abs_canon.strip_prefix(&cr_canon) {
            return Some((
                normalize_slash(&rel_path.to_string_lossy()),
                cr_canon,
            ));
        }
    }
    if let Some(wt_root) = find_linked_worktree_root(&abs_canon, &root_canon) {
        if let Ok(rel_path) = abs_canon.strip_prefix(&wt_root) {
            return Some((
                normalize_slash(&rel_path.to_string_lossy()),
                wt_root,
            ));
        }
    }
    Some((
        normalize_slash(&abs_canon.to_string_lossy()),
        root_canon,
    ))
}

#[allow(dead_code)]
pub fn resolve_write_target(
    raw_path: &str,
    target_root: &Path,
    checkout_roots: &[String],
    check_fs: bool,
) -> Option<String> {
    resolve_write_target_with_root(raw_path, target_root, checkout_roots, check_fs)
        .map(|(rel, _)| rel)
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
    static RE: OnceLock<Regex> = OnceLock::new();
    let last_line = before_heredoc.rsplit('\n').next().unwrap_or(before_heredoc);
    let re = RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[;&|`(]|\|\s*)\s*(?:env\s+)?(?:bash|sh|zsh|dash|python[23]?|node|perl|ruby|pwsh)\b",
        )
        .unwrap()
    });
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
                        static PIPED_SHELL_RE: OnceLock<Regex> = OnceLock::new();
                        let piped_to_shell = PIPED_SHELL_RE
                            .get_or_init(|| {
                                Regex::new(
                                    r"(?i)\|\s*(?:bash|sh|zsh|dash|python[23]?|node|perl|ruby|pwsh)\b",
                                )
                                .unwrap()
                            })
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
    let mut in_comment = false;
    let mut prev_ws_or_start = true;
    for ch in command.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                prev_ws_or_start = true;
                out.push(ch);
            } else {
                out.push(' ');
            }
            continue;
        }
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
            prev_ws_or_start = ch.is_whitespace();
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            out.push(if in_double || in_backtick { ' ' } else { ch });
            prev_ws_or_start = false;
            continue;
        }
        if !in_double && !in_backtick && ch == '\'' {
            in_single = !in_single;
            out.push(ch);
            prev_ws_or_start = false;
            continue;
        }
        if !in_single && !in_backtick && ch == '"' {
            in_double = !in_double;
            out.push(ch);
            prev_ws_or_start = false;
            continue;
        }
        if !in_single && !in_double && ch == '`' {
            in_backtick = !in_backtick;
            out.push(ch);
            prev_ws_or_start = false;
            continue;
        }
        if !in_single && !in_double && !in_backtick && ch == '#' && prev_ws_or_start {
            in_comment = true;
            out.push(' ');
            continue;
        }
        if in_single || in_double || in_backtick {
            out.push(if ch.is_whitespace() { ch } else { ' ' });
        } else {
            out.push(ch);
        }
        prev_ws_or_start = ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '(');
    }
    out
}

fn is_safe_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn log_role_expired(target_root: &Path, role: &str, age_h: f64) {
    if std::env::var_os("COGAIN_GUARD_NO_LOG").is_some()
        || (cfg!(test) && !target_root.starts_with(std::env::temp_dir()))
    {
        return;
    }
    let reports_dir = target_root.join(".agent/reports");
    let _ = fs::create_dir_all(&reports_dir);
    let log_path = reports_dir.join("boundary-guard.log");
    let keep_ok = fs::metadata(&log_path)
        .map(|m| m.len() < 2 * 1024 * 1024)
        .unwrap_or(true);
    if keep_ok {
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&log_path) {
            let _ = writeln!(f, "{} ROLE-EXPIRED value={role} age_h={age_h:.1}", now_iso_utc());
        }
    }
}

fn read_single_state_role_file(target_root: &Path, p: &Path, log_expired: bool) -> Option<String> {
    let raw = fs::read_to_string(p).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mtime = file_mtime_ms(p).unwrap_or(0);
    let now = now_ms();
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed).ok()?;
        let role = val.get("role").and_then(|v| v.as_str())?.trim().to_string();
        if let Some(exp) = val.get("expiresAt").and_then(|v| v.as_u64()) {
            if now > exp as u128 {
                if log_expired {
                    let age_h = (now.saturating_sub(mtime) as f64) / 3_600_000.0;
                    log_role_expired(target_root, &role, age_h);
                }
                let _ = fs::remove_file(p);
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
                if log_expired {
                    let age_h = (now.saturating_sub(ts) as f64) / 3_600_000.0;
                    log_role_expired(target_root, &role, age_h);
                }
                let _ = fs::remove_file(p);
                return None;
            }
        }
        return Some(role);
    }
    if now.saturating_sub(mtime) > ROLE_TTL_MS {
        if log_expired {
            let age_h = (now.saturating_sub(mtime) as f64) / 3_600_000.0;
            log_role_expired(target_root, trimmed, age_h);
        }
        let _ = fs::remove_file(p);
        return None;
    }
    Some(trimmed.to_string())
}

fn read_state_file_role(
    target_root: &Path,
    conversation_id: Option<&str>,
    log_expired: bool,
) -> Option<String> {
    if let Some(cid) = conversation_id.filter(|s| is_safe_session_id(s)) {
        let sess_path = target_root.join(format!("{STATE_ROLE_REL}.{cid}"));
        if sess_path.exists() {
            if let Some(role) = read_single_state_role_file(target_root, &sess_path, log_expired) {
                return Some(role);
            }
        }
    }
    let global_path = target_root.join(STATE_ROLE_REL);
    read_single_state_role_file(target_root, &global_path, log_expired)
}

fn valid_known_role_or_agent(role: &str) -> bool {
    matches!(
        role,
        "implementer"
            | "tester"
            | "test-author"
            | "verifier"
            | "researcher"
            | "scout"
            | "reviewer"
            | "code-reviewer"
            | "maintainer"
            | "architect"
            | "ui-designer"
            | "harness-maintainer"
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
    let norm = match agent_name {
        "code-reviewer" => "reviewer",
        "test-author" | "verifier" => "tester",
        other => other,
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
        "tester" | "test-author" | "verifier" => "tester",
        "researcher" | "scout" => "researcher",
        "reviewer" | "code-reviewer" => "reviewer",
        "ui-designer" => "ui-designer",
        "maintainer" => "maintainer",
        _ => "implementer",
    }
}

fn is_readonly_role(role: &str) -> bool {
    matches!(role, "tester" | "researcher" | "reviewer" | "ui-designer")
}

fn is_strict_readonly_role(role: &str) -> bool {
    matches!(role, "researcher" | "reviewer" | "ui-designer")
}

#[derive(Debug, Clone)]
struct ResolvedRole {
    role: String,
    agent_entry: Option<AgentEntry>,
    /// Subagent bất kỳ (kể cả `task`/`sonic` không có trong registry) - không bao giờ bị coi là Main.
    is_subagent: bool,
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
        Regex::new(r"(?m)(?:^|[;&|(`\n])\s*(?:env\s+)?COGAIN_AGENT_ROLE=([A-Za-z0-9_-]+)").unwrap()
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
            // `harness-maintainer` chỉ nhận quyền `maintainer` khi người dùng đã mở cổng (`agent-role.sh maintainer`);
            // cổng đóng thì là `implementer` bị giới hạn bởi `write_paths` của registry.
            if trimmed == "harness-maintainer" {
                let state_r = options.state_role.clone().or_else(|| {
                    if options.sandbox {
                        None
                    } else {
                        read_state_file_role(target_root, options.conversation_id.as_deref(), true)
                    }
                });
                if state_r.as_deref() == Some("maintainer") {
                    base_role = "maintainer".to_string();
                }
            }
        }
    }

    if !is_subagent {
        let state_r = options.state_role.clone().or_else(|| {
            if options.sandbox {
                None
            } else {
                read_state_file_role(target_root, options.conversation_id.as_deref(), true)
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
        let readonly_base = is_readonly_role(base_role.as_str());
        if is_subagent || readonly_base {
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
        is_subagent,
        base_role,
        inline_role,
        inline_clamped,
    }
}

fn parse_ymd_end_secs(ymd: &str) -> Option<u64> {
    let parts: Vec<&str> = ymd.trim().split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    let is_leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if is_leap { 29 } else { 28 },
        _ => return None,
    };
    if !(1..=max_day).contains(&d) {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    if days < 0 {
        return None;
    }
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
        if let Some(exp_val) = entry.get("expires_at") {
            if !exp_val.is_null() {
                let Some(exp_secs) = exp_val.as_str().and_then(parse_ymd_end_secs) else {
                    // Fail-closed: expires_at sai định dạng/trước 1970/ngày không tồn tại (2026-02-31) -> từ chối miễn trừ
                    continue;
                };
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
    reg_cache: &RegistryCache,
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
    if let Some(entries) = reg_cache
        .raw
        .pointer("/enforcement/allowlist")
        .and_then(|v| v.as_array())
    {
        if check_allowlist_entries(entries, rule_id, rel_path, content_str) {
            return true;
        }
    }
    if !reg_cache.disk_allowlist.is_empty()
        && check_allowlist_entries(&reg_cache.disk_allowlist, rule_id, rel_path, content_str)
    {
        return true;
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
    static RE_NO_STASH: OnceLock<Regex> = OnceLock::new();
    static RE_WITH_STASH: OnceLock<Regex> = OnceLock::new();
    let re = if allow_stash {
        RE_NO_STASH.get_or_init(|| {
            RegexBuilder::new(
                r"\bgit\s+(?:(?:-[Cc]\s+\S+|--git-dir(?:=\S+|\s+\S+)|--work-tree(?:=\S+|\s+\S+)|--no-pager|-P)\s+)*(?:commit|push|reset|clean|checkout|restore|apply|merge|rebase|cherry-pick|add|rm|mv|switch|revert|am|pull)\b",
            )
            .case_insensitive(true)
            .build()
            .unwrap()
        })
    } else {
        RE_WITH_STASH.get_or_init(|| {
            RegexBuilder::new(
                r"\bgit\s+(?:(?:-[Cc]\s+\S+|--git-dir(?:=\S+|\s+\S+)|--work-tree(?:=\S+|\s+\S+)|--no-pager|-P)\s+)*(?:commit|push|reset|clean|checkout|restore|apply|merge|rebase|cherry-pick|add|rm|mv|switch|revert|am|pull|stash)\b",
            )
            .case_insensitive(true)
            .build()
            .unwrap()
        })
    };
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
        static HARMLESS_REDIR_RE: OnceLock<Regex> = OnceLock::new();
        static REAL_REDIR_RE: OnceLock<Regex> = OnceLock::new();
        let harmless = HARMLESS_REDIR_RE.get_or_init(|| {
            Regex::new(r"(?:\d*>>?\s*/dev/null(?:\s|[;&|)]|$)|&>>?\s*/dev/null(?:\s|[;&|)]|$)|\d*>&\d-?)").unwrap()
        });
        let real = REAL_REDIR_RE.get_or_init(|| Regex::new(r"(?:^|[^-=<>])>{1,2}").unwrap());
        let cleaned = harmless.replace_all(lower_quote, " ");
        return real.is_match(&cleaned);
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
    reg_cache: &RegistryCache,
    options: &GuardOptions,
    is_new_file_write: bool,
) -> Option<(String, String, String)> {
    let norm_rel = normalize_slash(rel_path);

    for rule in &reg_cache.r10_rules {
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
        if is_allowlisted(reg_cache, options, &rule.id, &norm_rel, Some(content)) {
            continue;
        }
        return Some((rule.id.clone(), rule.message.clone(), rule.mode.clone()));
    }

    // Semantic R10: bộ phân loại đường dẫn Service BE (ADR-0006)
    if is_new_file_write {
        match crate::service_paths::classify_new_service_path(&norm_rel) {
            Some(crate::service_paths::BackendPathViolation::MicroPartialService { suffix }) => {
                if !is_allowlisted(
                    reg_cache,
                    options,
                    "R10-no-micro-partial-service",
                    &norm_rel,
                    Some(content),
                ) {
                    return Some((
                        "R10-no-micro-partial-service".to_string(),
                        format!(
                            "Cấm tạo file partial Service mới trong `/Implement/` với hậu tố '.{suffix}.cs'. Giữ nghiệp vụ chính trong <Entity>Service.cs và chia `#region`; chỉ tách partial cho hậu tố chuẩn (.Method.cs, .Import.cs, .Export.cs, .Excel.cs, .Print.cs)."
                        ),
                        "deny".to_string(),
                    ));
                }
            }
            Some(crate::service_paths::BackendPathViolation::SeparatePrintService) => {
                if !is_allowlisted(
                    reg_cache,
                    options,
                    "R10-no-separate-print-service",
                    &norm_rel,
                    Some(content),
                ) {
                    return Some((
                        "R10-no-separate-print-service".to_string(),
                        "Không tách interface/service in riêng lẻ (*PrintService.cs / I*PrintService.cs) chỉ cho 1 method. Đặt Print*Async vào <Entity>Service.Print.cs và khai báo trên I<Entity>Service (ADR-0006)."
                            .to_string(),
                        "deny".to_string(),
                    ));
                }
            }
            None => {}
        }
    }

    // Semantic R10: no-cross-service-data-using (`Cogain.Services.<X>.Data`, `<X>.Data`, `Cogain.<X>.Infrastructure.Data`)
    if glob_matches("backend/src/Services/**/*.cs", &norm_rel) {
        if let Some(own_service) = extract_backend_service_name(&norm_rel) {
            static CROSS_DATA_RE: OnceLock<Regex> = OnceLock::new();
            let re = CROSS_DATA_RE.get_or_init(|| {
                Regex::new(
                    r"(?m)^\s*using\s+(?:static\s+)?(?:Cogain\.(?:Services\.)?)?([A-Za-z0-9_]+)\.(?:Infrastructure\.)?Data\b",
                )
                .unwrap()
            });
            for cap in re.captures_iter(content) {
                if let Some(used_svc) = cap.get(1).map(|m| m.as_str()) {
                    if used_svc != own_service
                        && !matches!(used_svc, "BuildingBlocks" | "Shared" | "Common" | "System" | "Microsoft")
                        && !is_allowlisted(
                            reg_cache,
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
                            "deny".to_string(),
                        ));
                    }
                }
            }
        }
    }

    // Semantic R10: missing-static-asset (relative imports + `public/` assets when check_fs=true, non-blocking warn)
    if options.check_fs && glob_matches("frontend/**/*.{ts,tsx,js,jsx,css}", &norm_rel) {
        let non_comment_content: String = content
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let file_dir = target_root.join(&norm_rel).parent().unwrap_or(target_root).to_path_buf();
        static REL_IMPORT_RE: OnceLock<Regex> = OnceLock::new();
        let re_rel = REL_IMPORT_RE.get_or_init(|| {
            Regex::new(r#"(?:import\s+(?:[^'"]*\s+from\s+)?|from\s+|require\(\s*)['"](\.\.?/[^'"]+)['"]"#)
                .unwrap()
        });
        for cap in re_rel.captures_iter(&non_comment_content) {
            if let Some(rel_imp) = cap.get(1).map(|m| m.as_str()) {
                let cand = file_dir.join(rel_imp);
                let ext_lower = Path::new(rel_imp)
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let exists = if !ext_lower.is_empty()
                    && STATIC_ASSET_EXTS.contains(&ext_lower.as_str())
                {
                    cand.exists()
                } else {
                    cand.exists()
                        || [
                            ".ts",
                            ".tsx",
                            ".js",
                            ".jsx",
                            ".d.ts",
                            ".mjs",
                            ".cjs",
                            "/index.ts",
                            "/index.tsx",
                            "/index.js",
                            "/index.jsx",
                        ]
                        .iter()
                        .any(|ext| {
                            PathBuf::from(format!("{}{ext}", cand.display())).exists()
                        })
                };
                if !exists
                    && !is_allowlisted(
                        reg_cache,
                        options,
                        "R10-missing-static-asset",
                        &norm_rel,
                        Some(content),
                    )
                {
                    return Some((
                        "R10-missing-static-asset".to_string(),
                        format!("Asset/module import `{rel_imp}` chưa tồn tại trên đĩa."),
                        "warn".to_string(),
                    ));
                }
            }
        }
        if let Some(app_name) = extract_frontend_app_name(&norm_rel) {
            let public_dir = target_root.join("frontend").join(app_name).join("public");
            if public_dir.is_dir() {
                static PUBLIC_ASSET_RE: OnceLock<Regex> = OnceLock::new();
                let re = PUBLIC_ASSET_RE.get_or_init(|| {
                    Regex::new(r#"(?:src\s*=\s*["']|url\(\s*["']?)(/[^"')\s?#]+)"#).unwrap()
                });
                for cap in re.captures_iter(&non_comment_content) {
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
                                reg_cache,
                                options,
                                "R10-missing-static-asset",
                                &norm_rel,
                                Some(content),
                            )
                        {
                            return Some((
                                "R10-missing-static-asset".to_string(),
                                format!(
                                    "Static asset `{asset}` chưa tồn tại trong `frontend/{app_name}/public/`."
                                ),
                                "warn".to_string(),
                            ));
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
    let rest = rel.strip_prefix("frontend/")?;
    let (seg, tail) = rest.split_once('/')?;
    if seg.is_empty() || seg == "shared" || tail.is_empty() {
        None
    } else {
        Some(seg)
    }
}

fn has_dynamic_shell_eval(cmd: &str) -> bool {
    static EVAL_RE: OnceLock<Regex> = OnceLock::new();
    static SRC_RE: OnceLock<Regex> = OnceLock::new();
    static B64_RE: OnceLock<Regex> = OnceLock::new();
    let eval_re = EVAL_RE.get_or_init(|| Regex::new(r"(?i)(?:^|[;&|\n(\s])eval\b").unwrap());
    let src_re = SRC_RE.get_or_init(|| Regex::new(r"(?i)(?:^|[;&|\n(\s])(?:source|\.)\s*<\(").unwrap());
    let b64_re = B64_RE.get_or_init(|| Regex::new(r"(?i)\bbase64\b[^\n]*\|\s*(?:ba|z|da)?sh\b").unwrap());
    eval_re.is_match(cmd) || src_re.is_match(cmd) || b64_re.is_match(cmd)
}

fn split_shell_clauses(cmd: &str) -> Result<Vec<String>, ()> {
    split_shell_clauses_inner(cmd, true)
}

fn split_shell_pipelines(cmd: &str) -> Result<Vec<String>, ()> {
    split_shell_clauses_inner(cmd, false)
}

fn split_shell_clauses_inner(cmd: &str, split_single_pipe: bool) -> Result<Vec<String>, ()> {
    if has_dynamic_shell_eval(cmd) {
        return Err(());
    }
    let mut clauses = Vec::new();
    let chars: Vec<(usize, char)> = cmd.char_indices().collect();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut escaped = false;
    let mut paren_depth: usize = 0;

    while i < chars.len() {
        let (byte_idx, ch) = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '`' {
                in_backtick = !in_backtick;
            } else if ch == '$' && i + 1 < chars.len() && chars[i + 1].1 == '(' {
                paren_depth += 1;
                i += 1;
            } else if ch == '(' && paren_depth > 0 {
                paren_depth += 1;
            } else if ch == ')' && paren_depth > 0 {
                paren_depth -= 1;
            }
            i += 1;
            continue;
        }
        if ch == '\'' && paren_depth == 0 && !in_backtick {
            in_single = true;
            i += 1;
            continue;
        }
        if ch == '"' {
            in_double = true;
            i += 1;
            continue;
        }
        if ch == '`' {
            in_backtick = !in_backtick;
            i += 1;
            continue;
        }
        if ch == '(' {
            paren_depth += 1;
            i += 1;
            continue;
        }
        if ch == ')' {
            if paren_depth == 0 {
                return Err(());
            }
            paren_depth -= 1;
            i += 1;
            continue;
        }

        if !in_backtick && paren_depth == 0 {
            let prev_ch = if i > 0 { Some(chars[i - 1].1) } else { None };
            let next_ch = chars.get(i + 1).map(|x| x.1);
            let sep_step = if (ch == '&' && next_ch == Some('&')) || (ch == '|' && next_ch == Some('|')) {
                Some((2usize, chars.get(i + 2).map(|x| x.0).unwrap_or(cmd.len())))
            } else if matches!(ch, ';' | '\n')
                || (split_single_pipe && ch == '|' && prev_ch != Some('>'))
                || (ch == '&' && next_ch != Some('>') && prev_ch != Some('>'))
            {
                Some((1usize, chars.get(i + 1).map(|x| x.0).unwrap_or(cmd.len())))
            } else {
                None
            };
            if let Some((step, next_start)) = sep_step {
                let part = cmd[start..byte_idx].trim();
                if !part.is_empty() {
                    clauses.push(part.to_string());
                }
                i += step;
                start = next_start;
                continue;
            }
        }
        i += 1;
    }

    if in_single || in_double || in_backtick || escaped || paren_depth != 0 {
        return Err(());
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        clauses.push(tail.to_string());
    }
    Ok(clauses)
}

fn command_looks_like_writing_path(cmd_after_ephemeral_strip: &str, target: &str) -> bool {
    let low_cmd = cmd_after_ephemeral_strip.to_lowercase();
    let low_target = target.to_lowercase();
    if !low_cmd.contains(&low_target) {
        return false;
    }
    let escaped_t = regex::escape(&low_target);
    let redirect_pat = format!(r#"(?:>>?|tee\s+(?:-a\s+)?)\s*['"]?{escaped_t}"#);
    let mut_pat = format!(
        r"(?:^|[\s(])(?:rm|mv|cp|sed\s+-i|perl\s+-i|touch|truncate|chmod|chown|ln)\b.*{escaped_t}"
    );
    let inline_pat = format!(
        r#"(?:(?:writefile|appendfile|writealltext|write_text|write_bytes)[^\n]*{escaped_t}|open\s*\([^)\n]*{escaped_t}[^)\n]*,\s*(?:mode\s*=\s*)?['"][^'"]*[wax+])"#
    );
    let re_redir = Regex::new(&redirect_pat).ok();
    let re_mut = Regex::new(&mut_pat).ok();
    let re_inline = Regex::new(&inline_pat).ok();

    let clauses = split_shell_clauses(&low_cmd).unwrap_or_else(|_| vec![low_cmd.clone()]);
    for clause in clauses {
        if !clause.contains(&low_target) {
            continue;
        }
        if re_redir.as_ref().map(|r| r.is_match(&clause)).unwrap_or(false)
            || re_mut.as_ref().map(|r| r.is_match(&clause)).unwrap_or(false)
            || re_inline.as_ref().map(|r| r.is_match(&clause)).unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn extract_shell_c_bodies_once(cmd: &str) -> Vec<String> {
    static SHELL_C_RE: OnceLock<Regex> = OnceLock::new();
    static EVAL_RE: OnceLock<Regex> = OnceLock::new();
    let shell_re = SHELL_C_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:^|[;&|`(])\s*(?:env\s+)?(?:bash|sh|zsh|dash)(?:\s+--?[A-Za-z0-9_-]+)*\s+-[A-Za-z]*c\s+(?:"([^"]*)"|'([^']*)')"#,
        )
        .unwrap()
    });
    let eval_re = EVAL_RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:^|[;&|`(])\s*(?:env\s+)?eval\s+(?:"([^"]*)"|'([^']*)')"#).unwrap()
    });
    let mut out = Vec::new();
    if cmd.contains(" -") {
        for cap in shell_re.captures_iter(cmd) {
            if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                out.push(m.as_str().to_string());
            }
        }
    }
    if cmd.to_ascii_lowercase().contains("eval") {
        for cap in eval_re.captures_iter(cmd) {
            if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
                out.push(m.as_str().to_string());
            }
        }
    }
    out
}

fn extract_shell_c_bodies(cmd: &str) -> Vec<String> {
    let mut out = extract_shell_c_bodies_once(cmd);
    let nested: Vec<String> = out
        .iter()
        .flat_map(|s| extract_shell_c_bodies_once(s))
        .collect();
    out.extend(nested);
    out
}

fn is_readonly_shell_violation(
    role: &str,
    body_stripped: &str,
    eph_stripped_body: &str,
    eph_stripped_quote: &str,
    raw_shell_c: &[String],
    shell_c_inner: &[String],
) -> bool {
    let allow_stash = role == "tester";
    let strict_readonly = is_strict_readonly_role(role);

    if has_shell_redirection_outside_quotes(body_stripped)
        || raw_shell_c
            .iter()
            .any(|s| has_shell_redirection_outside_quotes(s))
    {
        return true;
    }

    let inner_eph_bodies: Vec<String> = raw_shell_c
        .iter()
        .map(|s| strip_ephemeral_log_redirects(s))
        .collect();
    let inner_eph_quotes: Vec<String> = shell_c_inner
        .iter()
        .map(|s| strip_ephemeral_log_redirects(s))
        .collect();

    if check_git_mutation(eph_stripped_quote, allow_stash)
        || inner_eph_quotes
            .iter()
            .any(|q| check_git_mutation(q, allow_stash))
    {
        return true;
    }

    static INLINE_WRITE_RE: OnceLock<Regex> = OnceLock::new();
    let inline_write_re = INLINE_WRITE_RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:python[23]?|node|perl|ruby|bun)\b[^\n]*(?:open\s*\([^)]*,\s*['"][wa]['"]|writeFile|\.write(?:_text|_bytes)?\s*\(|Bun\.write\s*\(|unlink|rmtree|os\.(?:remove|rmdir|rename|makedirs|mkdir|chmod|chown|system|popen)|shutil\.(?:move|copy|copy2|copytree)|fs\.(?:rm|rmdir|rename|mkdir|copyFile|appendFile|truncate)|subprocess|child_process)"#,
        )
        .unwrap()
    });
    if inline_write_re.is_match(eph_stripped_body)
        || inner_eph_bodies.iter().any(|b| inline_write_re.is_match(b))
    {
        return true;
    }

    static MUT_UNIX_RE: OnceLock<Regex> = OnceLock::new();
    static FIND_MUT_RE: OnceLock<Regex> = OnceLock::new();
    static TAR_MUT_RE: OnceLock<Regex> = OnceLock::new();
    static CURL_MUT_RE: OnceLock<Regex> = OnceLock::new();
    static WGET_RE: OnceLock<Regex> = OnceLock::new();
    static WGET_SAFE_RE: OnceLock<Regex> = OnceLock::new();
    static WGET_MUT_RE: OnceLock<Regex> = OnceLock::new();
    static UNZIP_RE: OnceLock<Regex> = OnceLock::new();
    static UNZIP_SAFE_RE: OnceLock<Regex> = OnceLock::new();
    static XARGS_MUT_RE: OnceLock<Regex> = OnceLock::new();

    let mut_unix_re = MUT_UNIX_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[;&|(`])\s*(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*(?:rm|rmdir|mv|cp|chmod|chown|sed\s+-i|perl\s+-i|awk\s+[^\n;|&]*-i\s+inplace|truncate|mktemp|dd|touch|mkdir|tee|patch|ln|install)\b",
        )
        .unwrap()
    });
    let find_mut_re = FIND_MUT_RE.get_or_init(|| {
        Regex::new(r"(?i)\bfind\b[^\n;|&]*\s-(?:delete|exec|execdir|ok|okdir|fls|fprint|fprint0|fprintf)\b").unwrap()
    });
    let tar_mut_re = TAR_MUT_RE.get_or_init(|| {
        Regex::new(r"(?i)\btar\b[^\n;|&]*(?:\s-[A-Za-z]*[xcrzu]|\s--(?:extract|create|delete|append|update)\b)").unwrap()
    });
    let curl_mut_re = CURL_MUT_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\bcurl\b[^\n;|&]*(?:\s(?:-X|--request)\s*(?:POST|PUT|PATCH|DELETE)\b|\s(?:-d|--data|--data-\w+|--json|-F|--form|-T|--upload-file|-o|--output|-O|--remote-name|-K|--config)\b|\s-[A-Za-z]*[oOdFTXK]|\bfile://)",
        )
        .unwrap()
    });
    let wget_re = WGET_RE.get_or_init(|| Regex::new(r"(?i)\bwget\b").unwrap());
    let wget_safe_re = WGET_SAFE_RE
        .get_or_init(|| Regex::new(r"(?i)\bwget\b[^\n;|&]*(?:-O\s*-|-qO-|--help|--version)").unwrap());
    let wget_mut_re = WGET_MUT_RE
        .get_or_init(|| Regex::new(r"(?i)\bwget\b[^\n;|&]*--(?:post-data|post-file|method)\b").unwrap());
    let unzip_re = UNZIP_RE.get_or_init(|| Regex::new(r"(?i)(?:^|[;&|(`])\s*unzip\b").unwrap());
    let unzip_safe_re = UNZIP_SAFE_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[;&|(`])\s*unzip\s+-(?:p|l|t|v|Z|-help|-version)[A-Za-z0-9-]*\b").unwrap()
    });
    let xargs_mut_re = XARGS_MUT_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\bxargs\b[^\n;|&]*\b(?:rm|rmdir|mv|cp|chmod|chown|sed|perl|touch|mkdir|tee|patch|ln|truncate)\b",
        )
        .unwrap()
    });

    let hits_universal_mut = |q: &str| {
        mut_unix_re.is_match(q)
            || find_mut_re.is_match(q)
            || tar_mut_re.is_match(q)
            || curl_mut_re.is_match(q)
            || (wget_re.is_match(q) && (!wget_safe_re.is_match(q) || wget_mut_re.is_match(q)))
            || (unzip_re.is_match(q) && !unzip_safe_re.is_match(q))
            || xargs_mut_re.is_match(q)
    };
    if hits_universal_mut(eph_stripped_quote) || inner_eph_quotes.iter().any(|q| hits_universal_mut(q)) {
        return true;
    }

    if !strict_readonly {
        return false;
    }

    // Ràng buộc chặt cho vai trò chỉ đọc thuần (`researcher`, `reviewer`, `panel`):
    // chặn lệnh con cogain-fast/script có ghi đĩa/DB/remote, build runner và đệ quy omp/panel.
    static STRICT_MUT_RE: OnceLock<Regex> = OnceLock::new();
    static AGENT_ROLE_RE: OnceLock<Regex> = OnceLock::new();
    static AGENT_ROLE_SAFE_RE: OnceLock<Regex> = OnceLock::new();
    static INSTALL_WIRING_RE: OnceLock<Regex> = OnceLock::new();
    static INSTALL_WIRING_SAFE_RE: OnceLock<Regex> = OnceLock::new();
    static OMP_CMD_RE: OnceLock<Regex> = OnceLock::new();
    static OMP_SAFE_RE: OnceLock<Regex> = OnceLock::new();

    let strict_mut_re = STRICT_MUT_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:",
            r"\bcogain-fast(?:\.sh)?\s+(?:run\s+)?(?:pg-dev-exec|sql-dev|gitlab-tag|friction|prune-state|prune|sync-kit|treehouse|local-pre-commit|sh-accel|panel|lsp-daemon|ship)\b",
            r"|\bcogain-fast(?:\.sh)?\s+(?:codemod\s+apply|gitlab-mr\s+(?:submit|merge)|ocelot-keys\s+add|service-versions\s+set|feedback\s+(?:add|triage)|spec\s+(?:init|install-tlc)|lsp-cli\s+(?:restart|stop))\b",
            r"|\bcogain-fast(?:\.sh)?\s+validate-system\b[^\n;|&]*--write-catalog\b",
            r"|\bcogain-fast(?:\.sh)?\s+append-error\b[^\n;|&]*--apply\b",
            r"|\bcogain-fast(?:\.sh)?\s+xform\b[^\n;|&]*--apply\b",
            r"|\bcogain-fast(?:\.sh)?\s+contract-gen\b[^\n;|&]*--out\b",
            r"|\bcogain-fast(?:\.sh)?\s+docs-sync\b[^\n;|&]*(?:--write|--apply|--fix|\bupdate\b)",
            r"|\bcogain-fast(?:\.sh)?\s+hook-debt\b[^\n;|&]*(?:\bprune\b|--prune\b)",
            r"|\bcogain-lsp\s+(?:restart|stop)\b",
            r"|\b(?:ui-probe\.cjs|web-crawl\.cjs|playwright-skill/run\.js|run-ui-gate\.cjs)\b",
            r"|(?:ensure-rust-tools|warm-build-cache|fast-build|ci-parity)\.sh\b",
            r"|\bdotnet\s+(?:build|restore|clean|publish|run|watch|format|ef|add|remove|new|pack|nuget|tool)\b",
            r"|\bcargo\s+(?:build|run|install|clean|fix|fmt|add|remove|publish|update|test|check|clippy)\b",
            r"|\b(?:npm|pnpm|yarn|bun)\s+(?:install|i|add|remove|rm|uninstall|ci|update|upgrade|publish)\b",
            r"|\b(?:npm|pnpm|yarn|bun)\s+(?:run\s+)?(?:build|dev|start|format|lint:fix)\b",
            r")",
        ))
        .unwrap()
    });
    let agent_role_re = AGENT_ROLE_RE.get_or_init(|| Regex::new(r"(?i)\bagent-role\.sh\b").unwrap());
    let agent_role_safe_re =
        AGENT_ROLE_SAFE_RE.get_or_init(|| Regex::new(r"(?i)\bagent-role\.sh\s+(?:status|--help|-h)\b").unwrap());
    let install_wiring_re =
        INSTALL_WIRING_RE.get_or_init(|| Regex::new(r"(?i)\binstall-harness-wiring\.sh\b").unwrap());
    let install_wiring_safe_re = INSTALL_WIRING_SAFE_RE
        .get_or_init(|| Regex::new(r"(?i)\binstall-harness-wiring\.sh\s+(?:--check|--help|-h)\b").unwrap());
    let omp_cmd_re = OMP_CMD_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[;&|(`])\s*(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*omp\b").unwrap()
    });
    let omp_safe_re = OMP_SAFE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[;&|(`])\s*(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*omp\s+(?:--help|-h|--version|models\b|config\s+(?:list|get|path)\b)",
        )
        .unwrap()
    });

    let hits_strict_mut = |q: &str| {
        if strict_mut_re.is_match(q) {
            return true;
        }
        let clauses = split_shell_clauses(q).unwrap_or_else(|_| vec![q.to_string()]);
        clauses.iter().any(|c| {
            let unq = strip_quotes_for_command_match(c);
            let is_rg_or_grep = smart_regex_is_match(
                r"^\s*(?:rg|grep|git\s+grep)\b",
                &unq,
                true,
            );
            if is_rg_or_grep {
                return false;
            }
            (agent_role_re.is_match(&unq) && !agent_role_safe_re.is_match(&unq))
                || (install_wiring_re.is_match(&unq) && !install_wiring_safe_re.is_match(&unq))
                || (omp_cmd_re.is_match(&unq) && !omp_safe_re.is_match(&unq))
        })
    };

    hits_strict_mut(eph_stripped_quote) || inner_eph_quotes.iter().any(|q| hits_strict_mut(q))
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

fn strip_safe_sample_secret_names(raw: &str) -> String {
    static SAFE_SAMPLE_RE: OnceLock<Regex> = OnceLock::new();
    let re = SAFE_SAMPLE_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:appsettings|ocelot)[^/\s`'\x22]*\.(?:example|sample|template)\.json|\.env\.(?:example|sample|template)(?:\b|$)").unwrap()
    });
    re.replace_all(raw, "SAFE_SAMPLE_TEMPLATE").into_owned()
}

fn is_safe_sample_secret_path(path: &str) -> bool {
    let low = path.trim().to_ascii_lowercase();
    let base = low.rsplit('/').next().unwrap_or(&low);
    base.ends_with(".example")
        || base.ends_with(".sample")
        || base.ends_with(".template")
        || base.ends_with(".example.json")
        || base.ends_with(".sample.json")
        || base.ends_with(".template.json")
}

fn is_metadata_or_mr_clause(cache: &RegistryCache, clause: &str) -> bool {
    let trimmed = clause.trim();
    if trimmed.is_empty() {
        return true;
    }
    let first_pipe = trimmed.split('|').next().unwrap_or(trimmed).trim();
    static META_RE: OnceLock<Regex> = OnceLock::new();
    let re = META_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*(?:(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=\S+\s+)*)?(?:cogain-fast\s+gitlab-mr\b|git\s+(?:status|ls-files|check-ignore|branch|tag)\b|git\s+(?:diff|log|show)\s+[^|;&]*(?:--stat|--name-only|--name-status)\b|(?:ls|find|stat|test|\[)\b)",
        )
        .unwrap()
    });
    if !re.is_match(first_pipe) {
        return false;
    }
    // Nếu có pipe sang stage lọc (grep/rg/awk/head/tail...), chỉ cho phép khi stage sau không trỏ đường dẫn secret unquoted
    for stage in trimmed.split('|').skip(1) {
        let unquoted = strip_quotes_for_command_match(stage);
        if group_matches(cache, "secret_source", &unquoted) {
            return false;
        }
    }
    true
}

fn is_verifier_temp_playwright_path(rel: &str) -> bool {
    let norm = rel.trim().replace('\\', "/");
    if norm.contains("..") {
        return false;
    }
    let low = norm.to_ascii_lowercase();
    let is_tmp_prefix = low.starts_with("/tmp/playwright-")
        || low.starts_with("tmp/playwright-")
        || low.starts_with("/tmp/probe-")
        || low.starts_with("tmp/probe-")
        || low.starts_with("/tmp/e2e-")
        || low.starts_with("tmp/e2e-")
        || low.starts_with("/tmp/cleanup-")
        || low.starts_with("tmp/cleanup-");
    let has_allowed_ext = low.ends_with(".js")
        || low.ends_with(".cjs")
        || low.ends_with(".mjs")
        || low.ends_with(".json")
        || low.ends_with(".xlsx");
    is_tmp_prefix && has_allowed_ext
}

fn strip_any_heredoc_body(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut skip_until: Option<String> = None;
    for line in command.split_inclusive('\n') {
        if let Some(ref delim) = skip_until {
            let trimmed = line.trim_end_matches(['\r', '\n']).trim_matches([' ', '\t']);
            if trimmed == delim {
                skip_until = None;
            }
            continue;
        }
        out.push_str(line);
        if let Some(idx) = line.find("<<") {
            let rest = &line[idx + 2..];
            if !rest.starts_with('<') {
                let d = rest
                    .trim_start_matches('-')
                    .trim_start_matches([' ', '\t'])
                    .trim_start_matches(['\'', '"'])
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("");
                if !d.is_empty() && line.ends_with('\n') {
                    skip_until = Some(d.to_string());
                }
            }
        }
    }
    out
}

/// Vòng lặp (`while|until|for ... do ... done`) vừa `sleep` vừa `dotnet build|test`: kiểu poll trạng thái build trên workspace.
fn is_workspace_build_poll(command: &str) -> bool {
    let loop_re = Regex::new(r"(?is)\b(?:while|until|for)\b.*?\bdo\b.*?\bdone\b").unwrap();
    let sleep_re = Regex::new(r"(?is)\bsleep\b").unwrap();
    let build_re = Regex::new(r"(?is)\bdotnet\s+(?:build|test)\b").unwrap();
    let hit = loop_re
        .find_iter(command)
        .any(|m| sleep_re.is_match(m.as_str()) && build_re.is_match(m.as_str()));
    hit
}

/// Mệnh đề đầu của lệnh là `node|nodejs|bun -e|--eval|-p|--print|-` hoặc `python|python3 -c|-` (bỏ qua tiền tố `VAR=x`, `env`, `timeout N`, `npx`) VÀ mã nhúng có dấu hiệu đọc/duyệt tệp.
/// Script tính toán thuần (`print(3>=2)`, `re.sub` trên chuỗi) không bị chặn; `rg "node -e"` hay `echo python3 -c` cũng không vì chỉ xét lệnh thực thi ở đầu mệnh đề.
/// `raw_command` dùng để soi cả thân heredoc (`python3 - <<EOF`) mà `command` đã bị cắt.
fn is_inline_script_command(command: &str, raw_command: &str) -> bool {
    static FILE_IO_RE: OnceLock<Regex> = OnceLock::new();
    let file_io = FILE_IO_RE.get_or_init(|| {
        Regex::new(r#"(?i)(readFileSync|readFile|readdirSync|createReadStream|require\(\s*['"](?:node:)?fs|\bfs\.|\bopen\s*\(|pathlib|\bPath\s*\(|os\.(?:listdir|walk|scandir)|\bglob|json\.load\(|csv\.|subprocess|child_process|process\.stdin|sys\.stdin|\.read\s*\()"#).unwrap()
    });
    let Ok(clauses) = split_shell_clauses(command) else {
        return false;
    };
    clauses.iter().any(|clause| {
        let toks: Vec<&str> = clause.split_whitespace().collect();
        let mut i = 0;
        while i < toks.len() {
            let t = toks[i];
            let base = t.rsplit('/').next().unwrap_or(t);
            if (t.contains('=') && !t.starts_with('-') && !t.contains('/')) || matches!(base, "env" | "npx" | "pnpx" | "bunx") {
                i += 1;
            } else if base == "timeout" {
                i += 1;
                if i < toks.len() && toks[i].starts_with('-') {
                    i += 1;
                }
                i += 1;
            } else {
                break;
            }
        }
        let Some(first) = toks.get(i) else {
            return false;
        };
        let bin = first.rsplit('/').next().unwrap_or(first);
        let flags = &toks[i + 1..];
        let is_script = match bin {
            "node" | "nodejs" | "bun" => flags.iter().any(|f| matches!(*f, "-e" | "--eval" | "-p" | "--print" | "-")),
            "python" | "python3" => flags.iter().any(|f| matches!(*f, "-c" | "-")),
            _ => false,
        };
        is_script && (file_io.is_match(clause) || file_io.is_match(raw_command))
    })
}

/// Lệnh con sau ` -- ` của mỗi mệnh đề `cogain-browser.cjs with-auth` (vỏ bọc đăng nhập E2E).
/// Lệnh con được chấm lại như khi chạy trực tiếp, nên with-auth không được dùng làm đường vòng guard.
fn with_auth_inner_commands(raw_command: &str) -> Vec<String> {
    let Ok(clauses) = split_shell_clauses(raw_command) else {
        return Vec::new();
    };
    clauses
        .iter()
        .filter(|cl| {
            let low = cl.to_ascii_lowercase();
            low.contains("cogain-browser.cjs") && low.contains("with-auth")
        })
        .filter_map(|cl| cl.find(" -- ").map(|pos| cl[pos + 4..].trim().to_string()))
        .filter(|inner| !inner.is_empty())
        .collect()
}

/// Role chỉ đọc chỉ được bọc with-auth quanh đo hiệu năng và EXPLAIN chỉ đọc; mọi lệnh con khác bị chặn.
fn is_with_auth_readonly_inner(inner: &str) -> bool {
    if inner.contains("$(") || inner.contains('`') || inner.contains('>') || inner.contains('<') {
        return false;
    }
    let toks: Vec<&str> = inner.split_whitespace().collect();
    matches!(
        toks.as_slice(),
        ["cogain-fast", "run", "measure", ..]
            | ["cogain-fast", "run", "db", "explain", ..]
            | ["cogain-fast", "pg-readonly", "explain", ..]
    )
}

fn is_verifier_e2e_shell_command(raw_command: &str, eph_stripped_body: &str) -> bool {
    let low_all = raw_command.to_ascii_lowercase();
    let touches_app_mut_raw = (low_all.contains("backend/") || low_all.contains("frontend/"))
        && smart_regex_is_match(
            r"(?:>|>>|\b(?:rm|mv|cp|tee|touch|sed\s+-i|perl\s+-i|truncate|chmod|chown|writeFile|unlink|rmtree)\b)",
            &low_all,
            true,
        );
    if touches_app_mut_raw {
        return false;
    }
    let body_no_heredoc = strip_any_heredoc_body(raw_command);
    let clauses = match split_shell_clauses(&body_no_heredoc) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut saw_e2e = false;
    for cl in clauses {
        let trim = cl.trim();
        if trim.is_empty() {
            continue;
        }
        let low = trim.to_ascii_lowercase();
        if low.contains(".agent/skills/playwright-skill/run.js")
            || low.contains("ui-probe.cjs")
            || low.contains("cogain-browser.cjs")
            || low.contains("run-ui-gate.cjs")
        {
            saw_e2e = true;
            continue;
        }
        if !low.contains("..")
            && smart_regex_is_match(
                r"^\s*mkdir(?:\s+-p)?\s+(?:\S*(?:\.agent/reports|\.agent/scratch|/tmp/|\.planning/test-plans)|\S*e2e-evidence\b)",
                &low,
                true,
            )
        {
            saw_e2e = true;
            continue;
        }
        if smart_regex_is_match(
            r"^\s*rm\s+(?:-[fr]+\s+)+(?:/tmp/(?:playwright|probe|e2e|cleanup|old-template)-[A-Za-z0-9_.-]+\s*)+$",
            &low,
            true,
        ) && !low.contains("..")
        {
            saw_e2e = true;
            continue;
        }
        let is_ro_companion = smart_regex_is_match(
            r"^\s*(?:ss|lsof|ps|pgrep|curl|grep|rg|ls|cat|head|tail|echo|printf|sleep|true|cd|pwd|unzip\s+-(?:p|l|t)|cogain-fast\s+(?:detect-servers|api-probe))\b",
            &low,
            true,
        );
        if !is_ro_companion || is_readonly_shell_violation("tester", &low, &low, &low, &[], &[]) {
            return false;
        }
    }
    let _ = eph_stripped_body;
    saw_e2e
}

fn split_simple_shell_tokens(input: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    for ch in input.chars() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            c => {
                cur.push(c);
                in_token = true;
            }
        }
    }
    if in_single || in_double {
        return None;
    }
    if in_token {
        tokens.push(cur);
    }
    Some(tokens)
}

fn is_safe_ui_designer_out_path(raw: &str) -> bool {
    let p = raw.trim().replace('\\', "/");
    if p.is_empty() || p.contains('\0') || p.contains("..") {
        return false;
    }
    let clean = p.strip_prefix("./").unwrap_or(&p);
    if let Some(rest) = clean.strip_prefix(".agent/scratch/") {
        return !rest.is_empty()
            && rest != ".runtime"
            && !rest.starts_with(".runtime/")
            && !rest.contains("/.runtime");
    }
    if let Some(rest) = p.strip_prefix("/tmp/ui-crawl-") {
        return !rest.is_empty();
    }
    false
}

fn is_dev_protected_port(port: u16) -> bool {
    matches!(port, 3001..=3007 | 5000..=5007 | 15236 | 17091 | 21080 | 22194)
}

fn extract_ports_from_text(text: &str) -> Vec<u16> {
    static PORT_RE: OnceLock<Regex> = OnceLock::new();
    let re = PORT_RE.get_or_init(|| Regex::new(r"(?:^|[:\s/=,])(\d{4,5})(?:/tcp|/udp|\b)").unwrap());
    re.captures_iter(text)
        .filter_map(|c| c[1].parse::<u16>().ok())
        .filter(|&p| is_dev_protected_port(p))
        .collect()
}

fn strip_command_wrappers<'a>(mut toks: &'a [String]) -> &'a [String] {
    while let Some(first) = toks.first() {
        // Skip leading VAR=val assignments
        if first.contains('=') && !first.starts_with('-') && !first.starts_with('/') {
            toks = &toks[1..];
            continue;
        }
        let base = Path::new(first)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(first.as_str());
        match base {
            "env" | "command" | "exec" | "nohup" | "sudo" => {
                toks = &toks[1..];
            }
            "timeout" => {
                toks = &toks[1..];
                while let Some(t) = toks.first() {
                    if t.starts_with('-') {
                        toks = &toks[1..];
                    } else {
                        toks = &toks[1..];
                        break;
                    }
                }
            }
            _ => break,
        }
    }
    toks
}

fn expand_shell_segments_for_kill(raw: &str) -> Vec<String> {
    // Replace subshell delimiters `$(`, `` ` ``, `(`, `)` with `;` so nested commands are inspected at command-head
    let normalized = raw
        .replace("$(", " ; ")
        .replace('`', " ; ")
        .replace('(', " ; ")
        .replace(')', " ; ")
        .replace("&&", " ; ")
        .replace("||", " ; ")
        .replace('\n', " ; ");
    normalized
        .split([';', '|'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn check_e2e_kill_violation(raw_command: &str) -> Option<String> {
    let low_all = raw_command.to_ascii_lowercase();
    if !low_all.contains("kill") && !low_all.contains("fuser") {
        return None;
    }
    let segments = expand_shell_segments_for_kill(raw_command);
    let active_owners = crate::e2e_lease::active_owners_with_live_leases();
    let has_live_lease = !active_owners.is_empty();
    let pipeline_targets_dev_port = segments
        .iter()
        .any(|seg| seg.to_ascii_lowercase().contains("lsof") && !extract_ports_from_text(seg).is_empty());

    for seg in &segments {
        let Some(raw_toks) = split_simple_shell_tokens(seg) else {
            continue;
        };
        let mut toks = strip_command_wrappers(&raw_toks);
        if toks.is_empty() {
            continue;
        }
        // Unwrap `xargs [flags] <cmd>`
        let head_base = Path::new(&toks[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(toks[0].as_str());
        if head_base == "xargs" {
            let mut idx = 1usize;
            while idx < toks.len() && toks[idx].starts_with('-') {
                let flag = &toks[idx];
                idx += if matches!(flag.as_str(), "-I" | "-d" | "-n" | "-L" | "-P" | "-E" | "-s") {
                    2
                } else {
                    1
                };
            }
            if idx < toks.len() {
                toks = strip_command_wrappers(&toks[idx..]);
            }
        }
        if toks.is_empty() {
            continue;
        }
        let cmd = Path::new(&toks[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(toks[0].as_str());
        let args = &toks[1..];
        let args_joined = args.join(" ").to_ascii_lowercase();

        match cmd {
            "kill" => {
                // Exempt `kill -0 <pid>` liveness probe
                let is_probe_only = args.iter().any(|a| a == "-0")
                    || args.windows(2).any(|w| (w[0] == "-s" || w[0] == "--signal") && w[1] == "0");
                if is_probe_only {
                    continue;
                }
                if pipeline_targets_dev_port {
                    let ports = extract_ports_from_text(raw_command);
                    return Some(format!(
                        "R4-e2e-kill-guard: cấm pipeline `lsof | xargs kill` nhắm cổng dev {:?}. Dùng `cogain-fast e2e-lease status` / `cogain-fast e2e-lease stop --resource <R>`.",
                        ports
                    ));
                }
                for a in args {
                    if let Ok(num) = a.trim_start_matches('-').parse::<u32>() {
                        if num == 0 || num == 9 || num == 15 {
                            continue;
                        }
                        if let Some((res, _pid, _pgid, cnt, wt)) = active_owners
                            .iter()
                            .find(|(_, opid, opgid, _, _)| *opid == num || *opgid == num)
                        {
                            return Some(format!(
                                "R4-e2e-kill-guard: PID/PGID `{num}` thuộc owner đang sống của `{res}` ({cnt} phiên lease, worktree `{wt}`). Dùng `cogain-fast e2e-lease stop --resource {res}` thay vì kill tay."
                            ));
                        }
                    }
                }
            }
            "pkill" | "killall" => {
                if args.iter().any(|a| a == "-0") {
                    continue;
                }
                let specific_hit = [
                    "localorchestrator",
                    "ocelotapigw",
                    "hr.api",
                    "workflow.api",
                    "masterdata.api",
                    "servicedesk.api",
                    "erp.api",
                    "crm.api",
                    "vite",
                    "dcp",
                ]
                .iter()
                .any(|p| args_joined.contains(p))
                    || args_joined.contains(".api");
                let generic_hit = has_live_lease
                    && ["dotnet", "node"].iter().any(|p| args_joined.contains(p));
                if specific_hit || generic_hit {
                    return Some(format!(
                        "R4-e2e-kill-guard: cấm `{cmd}` nhắm tiến trình dev/E2E dùng chung (`{args_joined}`). Dùng `cogain-fast e2e-lease stop --resource <R>` để chỉ dừng khi không còn phiên khác."
                    ));
                }
            }
            "fuser" => {
                let has_kill_flag = args.iter().any(|a| {
                    a == "--kill"
                        || (a.starts_with('-')
                            && !a.starts_with("--")
                            && a.chars().skip(1).any(|c| c == 'k'))
                });
                if !has_kill_flag {
                    continue;
                }
                let ports = extract_ports_from_text(&args_joined);
                if !ports.is_empty() {
                    return Some(format!(
                        "R4-e2e-kill-guard: cấm `fuser -k` nhắm cổng dev {:?}. Dùng `cogain-fast e2e-lease status` / `cogain-fast e2e-lease stop --resource <R>`.",
                        ports
                    ));
                }
            }
            _ => {}
        }
    }
    None
}

fn is_ui_designer_crawl_shell_command(raw_command: &str) -> bool {
    if raw_command.contains("$(")
        || raw_command.contains('`')
        || raw_command.contains('\n')
        || raw_command.contains('\r')
        || raw_command.contains('<')
        || raw_command.contains('>')
        || raw_command.contains('|')
        || raw_command.contains("..")
    {
        return false;
    }
    let low_all = raw_command.to_ascii_lowercase();
    let touches_app_mut_raw = (low_all.contains("backend/") || low_all.contains("frontend/"))
        && smart_regex_is_match(
            r"(?:>|>>|\b(?:rm|mv|cp|tee|touch|sed\s+-i|perl\s+-i|truncate|chmod|chown|writeFile|unlink|rmtree)\b)",
            &low_all,
            true,
        );
    if touches_app_mut_raw {
        return false;
    }
    let clauses = match split_shell_clauses(raw_command) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut saw_crawl = false;
    for cl in clauses {
        let trim = cl.trim();
        if trim.is_empty() {
            continue;
        }
        let Some(toks) = split_simple_shell_tokens(trim) else {
            return false;
        };
        if toks.is_empty() {
            continue;
        }
        // (a) node .agent/skills/playwright-skill/web-crawl.cjs ...
        if toks.len() >= 2
            && toks[0] == "node"
            && matches!(
                toks[1].as_str(),
                ".agent/skills/playwright-skill/web-crawl.cjs"
                    | "./.agent/skills/playwright-skill/web-crawl.cjs"
            )
        {
            let mut i = 2usize;
            let mut has_help = false;
            let mut url_count = 0usize;
            let mut has_out = false;
            while i < toks.len() {
                match toks[i].as_str() {
                    "--help" | "-h" => {
                        has_help = true;
                        i += 1;
                    }
                    "--full-page" => {
                        i += 1;
                    }
                    "--url" => {
                        let Some(val) = toks.get(i + 1) else {
                            return false;
                        };
                        let vlow = val.to_ascii_lowercase();
                        if !(vlow.starts_with("http://") || vlow.starts_with("https://")) {
                            return false;
                        }
                        url_count += 1;
                        if url_count > 8 {
                            return false;
                        }
                        i += 2;
                    }
                    "--concurrency" => {
                        let Some(val) = toks.get(i + 1) else {
                            return false;
                        };
                        if val.is_empty()
                            || !val.bytes().all(|b| b.is_ascii_digit())
                            || !val.parse::<u32>().ok().is_some_and(|n| (1..=8).contains(&n))
                        {
                            return false;
                        }
                        i += 2;
                    }
                    "--out" => {
                        let Some(val) = toks.get(i + 1) else {
                            return false;
                        };
                        if !is_safe_ui_designer_out_path(val) {
                            return false;
                        }
                        has_out = true;
                        i += 2;
                    }
                    "--viewports" | "--wait-ms" | "--timeout-ms" => {
                        let Some(val) = toks.get(i + 1) else {
                            return false;
                        };
                        if val.is_empty()
                            || !val
                                .bytes()
                                .all(|b| b.is_ascii_digit() || b == b'x' || b == b',')
                        {
                            return false;
                        }
                        i += 2;
                    }
                    _ => return false,
                }
            }
            if !(has_help || ((1..=8).contains(&url_count) && has_out)) {
                return false;
            }
            saw_crawl = true;
            continue;
        }
        // (b) mkdir [-p] <safe scratch or /tmp/ui-crawl- dir>
        if toks[0] == "mkdir" {
            let dir = match toks.as_slice() {
                [_, d] => d.as_str(),
                [_, flag, d] if flag == "-p" => d.as_str(),
                _ => return false,
            };
            if !is_safe_ui_designer_out_path(dir) {
                return false;
            }
            continue;
        }
        // (c) rm -rf /tmp/ui-crawl-<name>
        if smart_regex_is_match(
            r"^\s*rm\s+-rf\s+/tmp/ui-crawl-[A-Za-z0-9_.-]+\s*$",
            trim,
            true,
        ) {
            continue;
        }
        // (d) Read-only companion command that also passes strict readonly check
        let is_ro_companion = smart_regex_is_match(
            r"^\s*(?:ls|cat|head|tail|rg|grep|jq|curl|wget|echo|printf|pwd|cogain-fast\s+(?:ui-audit|ui-ux)|cogain-lsp\s+symbols)\b",
            trim,
            true,
        );
        let q = strip_quotes_for_command_match(trim);
        if !is_ro_companion || is_readonly_shell_violation("ui-designer", trim, trim, &q, &[], &[])
        {
            return false;
        }
    }
    saw_crawl
}

fn is_narrow_pure_unit_test_clause(clause: &str) -> bool {
    let lcq = strip_quotes_for_command_match(clause).to_ascii_lowercase();
    if lcq.contains("integrationtests") || lcq.contains("masterdataimport") || lcq.contains("playwright") {
        return false;
    }
    // Backend: dotnet test nhắm *Architecture.Tests* (không cần --filter) hoặc *UnitTests* kèm --filter
    if lcq.contains("dotnet") && lcq.contains("test") {
        let is_arch = lcq.contains("architecture.tests");
        let has_filter = lcq.contains("--filter");
        return is_arch || (has_filter && lcq.contains("unittests"));
    }
    // Frontend: vitest run|--run <1 file test HOẶC 1 thư mục unit test hẹp cụ thể, không chạy toàn app/e2e>
    if lcq.contains("vitest") && (lcq.contains(" run ") || lcq.contains(" --run ")) {
        static TEST_FILE_END_RE: OnceLock<Regex> = OnceLock::new();
        let re = TEST_FILE_END_RE.get_or_init(|| {
            Regex::new(r"(?i)\.(?:test|spec)\.(?:ts|tsx|js|jsx)$").unwrap()
        });
        let tokens: Vec<&str> = clause.split_whitespace().collect();
        let Some(v_idx) = tokens.iter().position(|t| {
            let clean = t.trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
            clean == "vitest" || clean.ends_with("/vitest")
        }) else {
            return false;
        };
        let mut saw_run = false;
        let mut skip_next = false;
        let mut positional: Vec<&str> = Vec::new();
        for tok in &tokens[v_idx + 1..] {
            let clean = tok.trim_matches(|c| c == '"' || c == '\'');
            let low = clean.to_ascii_lowercase();
            if skip_next {
                skip_next = false;
                continue;
            }
            if low == "run" || low == "--run" {
                saw_run = true;
                continue;
            }
            if matches!(
                low.as_str(),
                "-c" | "--config" | "-r" | "--root" | "--dir" | "-t" | "--testnamepattern"
                    | "--reporter" | "--pool" | "--environment" | "--outputfile" | "--project"
            ) {
                skip_next = true;
                continue;
            }
            if clean.starts_with('-') {
                continue;
            }
            positional.push(clean);
        }
        if !saw_run || positional.is_empty() {
            return false;
        }
        // Nhiều đích vẫn hẹp nếu từng đích đều hẹp (AI_RULES §2 cho phép test unit hẹp cùng miền).
        return positional.iter().all(|t| is_narrow_vitest_target(t, re));
    }
    false
}

fn is_narrow_vitest_target(raw: &str, test_file_re: &Regex) -> bool {
    {
        let target = raw.trim_matches('/');
        if test_file_re.is_match(target) {
            return true;
        }
        // Cho phép thư mục unit test hẹp (ít nhất 2 tầng đường dẫn như `src/routes/kiosk/_lib` hoặc `src/lib/__tests__`),
        // vẫn chặn chạy toàn bộ app (`.`, `src`, `tests`, `e2e`, `playwright`, wildcard `*`).
        let low_t = target.to_ascii_lowercase();
        let is_broad = target.is_empty()
            || matches!(low_t.as_str(), "." | "./" | "src" | "tests" | "test" | "frontend")
            || low_t.contains('*')
            || low_t.contains("e2e")
            || low_t.contains("playwright")
            || low_t.contains("integration");
        !is_broad && target.contains('/')
    }
}

fn is_narrow_pure_unit_test_command(eph_stripped_quote: &str, shell_c_inner: &[String]) -> bool {
    let clauses = match split_shell_clauses(eph_stripped_quote) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let mut checked_any = false;
    for cl in clauses.iter().chain(shell_c_inner.iter()) {
        let trim = cl.trim();
        if trim.is_empty() {
            continue;
        }
        let hits_test_runner = smart_regex_is_match(
            r"\b(?:dotnet\s+(?:[^;&|\x22']+\s+)?test|vitest|jest|playwright\s+test|(?:npm|pnpm|yarn|npx)\s+(?:run\s+)?test(?::\S+)?)\b",
            trim,
            true,
        );
        if hits_test_runner {
            checked_any = true;
            if !is_narrow_pure_unit_test_clause(trim) {
                return false;
            }
        }
    }
    checked_any
}

// Chỉ nhận diện đầu vào tĩnh, không mở tệp bí mật để quyết định quyền.
fn credential_read_decision(
    cache: &RegistryCache,
    tool_name: &str,
    input: &serde_json::Map<String, Value>,
) -> Option<GuardDecision> {
    let lower = tool_name.to_ascii_lowercase();
    let is_read = matches!(lower.as_str(), "read" | "grep");
    let is_eval = lower == "eval";
    if !is_read && !is_eval {
        return None;
    }
    if is_eval {
        let code = input.get("code").and_then(Value::as_str).unwrap_or("");
        return Some(credential_shell_decision(cache, code).unwrap_or_else(GuardDecision::allow));
    }
    let matches_secret_path = |raw_path: &str| {
        let norm = normalize_slash(raw_path);
        !is_safe_sample_secret_path(&norm) && group_matches(cache, "secret_source", &norm)
    };
    let blocked = [
        "file_path", "path", "Path", "AbsolutePath", "TargetFile", "SearchPath", "search_path", "glob",
    ]
    .iter()
    .filter_map(|key| input.get(*key).and_then(Value::as_str))
    .any(matches_secret_path)
        || input.get("paths").and_then(Value::as_array).is_some_and(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .any(matches_secret_path)
        });
    let matched_gitlab_token = [
        "file_path", "path", "Path", "AbsolutePath", "TargetFile", "SearchPath", "search_path", "glob",
    ]
    .iter()
    .filter_map(|key| input.get(*key).and_then(Value::as_str))
    .any(|p| {
        let l = p.to_ascii_lowercase();
        l.contains("gitlabtoken") || l.contains("gitlab-token")
    });
    Some(if blocked {
        let mut msg = cache.groups["secret_source"].deny_message.clone();
        if matched_gitlab_token {
            msg.push_str(" Dùng `cogain-fast gitlab-mr` / `cogain-fast gitlab-tag` / `cogain-fast ship` (tự nạp token nội bộ) thay vì đọc file token trực tiếp.");
        }
        GuardDecision::deny("R5-secret-read", &msg)
    } else {
        GuardDecision::allow()
    })
}

/// Lệnh đọc nguồn credential nhưng đầu ra không chứa giá trị: đếm/liệt kê/im lặng (`grep -c|-l|-q`), chỉ in tên khóa (`grep -o '^[A-Z_]*='`) hoặc che giá trị bằng `sed 's/=.*/=x/'`.
fn is_value_free_secret_reader(clause: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r#"^\s*(?:(?:grep|rg)\s+(?:[^|;&]*\s)?(?:-[A-Za-z]*[clLq][A-Za-z]*|--count|--files-with-matches|--files-without-match|--quiet)(?:\s|$)|(?:grep|rg)\s+(?:[^|;&]*\s)?-[A-Za-z]*o[A-Za-z]*\s+["']\^\[A-Z_\]|sed\s+(?:-[A-Za-z]+\s+)*["']s[/#|]=\.\*[/#|][^"']*["']\s+\S+\s*$)"#,
        )
        .unwrap()
    });
    // Tệp token thô không có dạng KEY=value nên `sed 's/=.*/'` vẫn in nguyên giá trị.
    let low = clause.to_ascii_lowercase();
    if low.contains("token") || low.contains("pgpass") {
        return false;
    }
    re.is_match(clause)
}

fn credential_shell_decision(cache: &RegistryCache, command: &str) -> Option<GuardDecision> {
    let stripped = strip_heredoc_data_bodies(command);
    let sanitized = strip_safe_sample_secret_names(&stripped);
    let has_source = group_matches(cache, "secret_source", &sanitized);
    let has_client = sanitized
        .as_bytes()
        .windows(4)
        .any(|word| word.eq_ignore_ascii_case(b"psql"));
    if !has_source && !has_client {
        return None;
    }
    let shell_bodies: Vec<String> = extract_shell_c_bodies(&stripped)
        .into_iter()
        .map(|b| strip_safe_sample_secret_names(&b))
        .collect();
    if has_source {
        let pipelines = split_shell_pipelines(&sanitized).unwrap_or_else(|_| vec![sanitized.clone()]);
        for pipe in pipelines.iter().chain(shell_bodies.iter()) {
            if is_metadata_or_mr_clause(cache, pipe) {
                continue;
            }
            let sub_clauses = split_shell_clauses(pipe).unwrap_or_else(|_| vec![pipe.clone()]);
            for clause in &sub_clauses {
                if group_matches(cache, "secret_source", clause)
                    && group_matches(cache, "secret_reader", clause)
                    && !is_value_free_secret_reader(clause)
                {
                    let mut msg = cache.groups["secret_source"].deny_message.clone();
                    let cl_lower = clause.to_ascii_lowercase();
                    if cl_lower.contains("gitlabtoken") || cl_lower.contains("gitlab-token") {
                        msg.push_str(" Dùng `cogain-fast gitlab-mr` / `cogain-fast gitlab-tag` / `cogain-fast ship` (tự nạp token nội bộ) thay vì đọc file token trực tiếp.");
                    }
                    return Some(GuardDecision::deny("R5-secret-read", &msg));
                }
            }
        }
    }
    if !has_client {
        return None;
    }
    // Kiểm từng nhánh; wrapper không miễn kiểm tra lệnh nối phía sau.
    let clauses = split_shell_clauses(&sanitized).unwrap_or_else(|_| vec![sanitized.clone()]);
    for clause in clauses.iter().chain(shell_bodies.iter()) {
        if group_matches(cache, "db_direct_client", clause) {
            let help_only = smart_regex_is_match(
                r#"^\s*(?:command\s+)?["']?(?:[^\s"']*/)?psql["']?\s+(?:--help|--version|-V)\s*$"#,
                clause,
                true,
            );
            if !help_only {
                let msg = format!(
                    "{} Mẫu: `cogain-fast run db tables --service <Svc>` hoặc `cogain-fast pg-readonly query --service <Svc> --sql \"SELECT ...\" --limit 20` (--limit 1..100).",
                    cache.groups["db_direct_client"].deny_message
                );
                return Some(GuardDecision::deny("R5-db-wrapper", &msg));
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct GuardDecision {
    pub blocked: bool,
    pub warn_only: bool,
    pub rule_id: Option<String>,
    pub reason: Option<String>,
    pub clause: Option<String>,
}

impl GuardDecision {
    fn allow() -> Self {
        Self {
            blocked: false,
            warn_only: false,
            rule_id: None,
            reason: None,
            clause: None,
        }
    }

    fn deny(rule_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            blocked: true,
            warn_only: false,
            rule_id: Some(rule_id.into()),
            reason: Some(reason.into()),
            clause: None,
        }
    }

    fn deny_clause(
        rule_id: impl Into<String>,
        reason: impl Into<String>,
        clause: impl Into<String>,
    ) -> Self {
        Self {
            blocked: true,
            warn_only: false,
            rule_id: Some(rule_id.into()),
            reason: Some(reason.into()),
            clause: Some(clause.into()),
        }
    }

    fn warn(rule_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            blocked: false,
            warn_only: true,
            rule_id: Some(rule_id.into()),
            reason: Some(reason.into()),
            clause: None,
        }
    }

    fn shadow(rule_id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            blocked: false,
            warn_only: false,
            rule_id: Some(rule_id.into()),
            reason: Some(reason.into()),
            clause: None,
        }
    }
}

pub(crate) fn extract_added_lines_for_r10(old_text: &str, new_text: &str) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for line in old_text.lines() {
        *counts.entry(line).or_insert(0) += 1;
    }
    let mut added: Vec<&str> = Vec::new();
    for line in new_text.lines() {
        if let Some(c) = counts.get_mut(line) {
            if *c > 0 {
                *c -= 1;
                continue;
            }
        }
        added.push(line);
    }
    added.join("\n")
}

pub fn evaluate_boundary_payload(payload: &Value, options: &GuardOptions) -> GuardDecision {
    let root = match &options.root {
        Some(r) => r.clone(),
        None => match resolve_target_root(None) {
            Ok(r) => r,
            Err(_) => return GuardDecision::allow(),
        },
    };
    let Some(reg_cache) = load_registry_cached(&root) else {
        return GuardDecision::allow();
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

    if let Some(decision) = credential_read_decision(&reg_cache, tool_name, &tool_input) {
        return decision;
    }

    let raw_command = tool_input
        .get("command")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_bash = matches!(
        tool_name,
        "Bash" | "bash" | "RunCommand" | "run_command" | "shell"
    ) || (!raw_command.is_empty()
        && tool_input.get("file_path").is_none()
        && tool_input.get("Path").is_none());

    let resolved = resolve_role(options, raw_command, &root, registry);
    let protected_paths = collect_protected_paths(registry);
    let test_paths = string_list_at(&registry, "/test_paths");
    let mig_paths = string_list_at(&registry, "/migration_paths");

    // 1. Write target checks
    let mut candidate_paths: Vec<String> = Vec::new();
    for key in ["file_path", "TargetFile", "path", "Path", "AbsolutePath"] {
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

    // Read new/old content for diff-scoped R10
    let mut new_content_owned: Option<String> = tool_input
        .get("new_content")
        .or_else(|| tool_input.get("content"))
        .or_else(|| tool_input.get("Content"))
        .or_else(|| tool_input.get("new_string"))
        .or_else(|| tool_input.get("CodeContent"))
        .or_else(|| tool_input.get("Replacement"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let mut old_content_owned: Option<String> = tool_input
        .get("old_content")
        .or_else(|| tool_input.get("old_string"))
        .or_else(|| tool_input.get("Target"))
        .or_else(|| tool_input.get("TargetContent"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if new_content_owned.is_none() {
        if let Some(chunks) = tool_input.get("ReplacementChunks").and_then(|v| v.as_array()) {
            let mut combined_new = Vec::new();
            let mut combined_old = Vec::new();
            for ch in chunks {
                if let Some(rc) = ch.get("ReplacementContent").and_then(|v| v.as_str()) {
                    combined_new.push(rc.to_string());
                }
                if let Some(tc) = ch.get("TargetContent").and_then(|v| v.as_str()) {
                    combined_old.push(tc.to_string());
                }
            }
            if !combined_new.is_empty() {
                new_content_owned = Some(combined_new.join("\n"));
            }
            if old_content_owned.is_none() && !combined_old.is_empty() {
                old_content_owned = Some(combined_old.join("\n"));
            }
        }
    }
    let is_write_create_tool = matches!(
        tool_name,
        "Write" | "write_file" | "write_to_file" | "create_file"
    ) && old_content_owned.is_none();
    let r10_content: Option<String> = new_content_owned.map(|nc| {
        if let Some(ref oc) = old_content_owned {
            extract_added_lines_for_r10(oc, &nc)
        } else {
            nc
        }
    });
    let new_content = r10_content.as_deref();

    let mut non_blocking_r10: Option<GuardDecision> = None;

    for raw_p in candidate_paths {
        let Some((rel, effective_root)) = resolve_write_target_with_root(
            &raw_p,
            &root,
            &options.checkout_roots,
            options.check_fs,
        ) else {
            continue;
        };

        // R3 self-protect
        if is_protected_self_path(&rel, &protected_paths) && resolved.role != "maintainer" {
            return GuardDecision::deny(
                "R3-self-protect",
                format!(
                    "R3-self-protect: `{rel}` thuộc vùng cấu hình/guard được bảo vệ; chỉ `maintainer` được phép chỉnh sửa."
                ),
            );
        }

        // R7 migration-write
        if mig_paths.iter().any(|g| glob_matches(g, &rel)) && resolved.role != "maintainer" {
            return GuardDecision::deny(
                "R7-migration-write",
                format!("R7-migration-write: CẤM agent sửa tay file migration/snapshot `{rel}`."),
            );
        }

        // R2: chỉ `tester` (và `maintainer`) ghi cây test; người viết code không tự chấm bài
        // (đo 19/12: backend sửa `Assert.Equal(110→96)`, làm yếu assert để qua).
        let is_test_file = test_paths.iter().any(|g| glob_matches(g, &rel));
        if is_test_file && !matches!(resolved.role.as_str(), "tester" | "maintainer") {
            return GuardDecision::deny(
                "R2-test-write",
                format!(
                    "R2-test-write: tệp test `{rel}` thuộc quyền `tester` (role hiện tại: `{}`). Test sai đặc tả thì dừng và báo `test-spec-conflict` kèm case ID.",
                    resolved.role
                ),
            );
        }

        // R4 write boundaries (`write_paths` & `deny_write_paths`)
        let shared = string_list_at(&registry, "/shared_write_paths");
        let in_shared = shared.iter().any(|g| glob_matches(g, &rel));
        if let Some(ref entry) = resolved.agent_entry {
            if entry.deny_write_paths.iter().any(|g| glob_matches(g, &rel)) {
                return GuardDecision::deny(
                    "R4-outside-write-path",
                    format!(
                        "R4-outside-write-path: `{rel}` nằm trong deny_write_paths của `{}`.",
                        entry.name
                    ),
                );
            }
            let is_tester_e2e = entry.name == "tester"
                && (in_shared || is_verifier_temp_playwright_path(&rel));
            if entry.kind == "gate" && !is_tester_e2e {
                return GuardDecision::deny(
                    "R4-outside-write-path",
                    format!(
                        "R4-outside-write-path: agent `{}` chỉ đọc, không được ghi `{rel}`.",
                        entry.name
                    ),
                );
            }
            if !in_shared
                && !is_tester_e2e
                && !entry.write_paths.is_empty()
                && !entry.write_paths.iter().any(|g| glob_matches(g, &rel))
            {
                return GuardDecision::deny(
                    "R4-outside-write-path",
                    format!(
                        "R4-outside-write-path: `{rel}` nằm ngoài write_paths của `{}`.",
                        entry.name
                    ),
                );
            }
            if !in_shared
                && !is_tester_e2e
                && !options.slice_allowed_paths.is_empty()
                && !options.slice_allowed_paths.iter().any(|pat| {
                    let norm_pat = pat.trim().replace('\\', "/");
                    let clean = norm_pat.trim_start_matches("./").trim_start_matches('/');
                    if clean.is_empty() {
                        return false;
                    }
                    if clean.ends_with('/') {
                        rel.starts_with(clean)
                    } else if rel == clean || rel.starts_with(&format!("{clean}/")) {
                        true
                    } else {
                        glob_matches(clean, &rel)
                    }
                })
            {
                return GuardDecision::deny(
                    "R4-outside-slice-scope",
                    format!(
                        "R4-outside-slice-scope: `{rel}` nằm ngoài `allowed_paths` của slice; báo lại Main nếu cần mở rộng phạm vi."
                    ),
                );
            }
        }

        // Main không ghi repo (AGENTS.md): chỉ `.planning/**` và đường ngoài repo (local://, tuyệt đối ngoài checkout) được phép.
        let is_write_tool = matches!(
            tool_name.to_ascii_lowercase().as_str(),
            "edit" | "write" | "write_file" | "edit_file" | "write_to_file" | "create_file" | "multiedit" | "multi_edit" | "notebookedit" | "apply_patch"
        );
        let main_allowed = rel.starts_with(".planning/") || rel.starts_with('/') || raw_p.contains("://");
        if is_write_tool && !resolved.is_subagent && resolved.role == "implementer" && resolved.agent_entry.is_none() && !main_allowed {
            return GuardDecision::deny(
                "R4-main-small-edit-limit",
                "R4-main-small-edit-limit: Main không tự sửa (AGENTS.md): giao `task`/specialist bằng 1 lô `task`.".to_string(),
            );
        }

        // R10-raw-browser-launch: mọi role (kể cả maintainer) đều bị chặn, chỉ ngoại lệ bằng marker có lý do.
        if let Some(txt) = new_content {
            if raw_browser_path_restricted(&reg_cache, &rel) {
                match raw_browser_scan(&reg_cache, txt) {
                    Err(detail) => return raw_browser_deny(&reg_cache, &rel, &detail),
                    Ok(true) if non_blocking_r10.is_none() => {
                        non_blocking_r10 = Some(raw_browser_escape_warn(&rel));
                    }
                    Ok(_) => {}
                }
            }
        }

        // R10-e2e-new-file: e2e là công cụ cục bộ, tệp script e2e mới đặt ở `.agent/e2e/<app>/`.
        if is_write_tool && e2e_new_file_violation(&reg_cache, &rel, &effective_root.join(&rel)) {
            return e2e_new_file_deny(&reg_cache, &rel);
        }

        // R10 code conventions (maintainer allowed!)
        if resolved.role != "maintainer" {
            if let Some(txt) = new_content {
                let is_new_file_write = is_write_create_tool
                    && (!options.check_fs || !effective_root.join(&rel).exists());
                if let Some((rule_id, msg, mode)) = check_r10_code_conventions(
                    &rel,
                    txt,
                    &effective_root,
                    &reg_cache,
                    options,
                    is_new_file_write,
                ) {
                    match mode.as_str() {
                        "shadow" => {
                            if non_blocking_r10.is_none() {
                                non_blocking_r10 = Some(GuardDecision::shadow(rule_id, msg));
                            }
                        }
                        "warn" => {
                            non_blocking_r10 = Some(GuardDecision::warn(rule_id, msg));
                        }
                        _ => return GuardDecision::deny(rule_id, msg),
                    }
                }
            }
        }
    }

    if !is_bash || raw_command.trim().is_empty() {
        return non_blocking_r10.unwrap_or_else(GuardDecision::allow);
    }

    // 2. Bash command analysis
    let body_stripped = strip_heredoc_data_bodies(raw_command);
    let quote_stripped = strip_quotes_for_command_match(&body_stripped);
    let eph_stripped_body = strip_ephemeral_log_redirects(&body_stripped);
    let eph_stripped_quote = strip_ephemeral_log_redirects(&quote_stripped);
    let lower_eph_body = eph_stripped_body.to_lowercase();

    if resolved.inline_clamped && is_readonly_role(resolved.base_role.as_str()) {
        return GuardDecision::deny(
            "R4-gate-readonly-shell",
            format!(
                "R4-gate-readonly-shell: agent `{}` không được đổi role inline sang `{}`.",
                resolved.base_role,
                resolved.inline_role.as_deref().unwrap_or("")
            ),
        );
    }

    // R3 self-protect shell (short-circuit if no write verb in command!)
    if resolved.role != "maintainer" && command_has_any_write_hint(&lower_eph_body) {
        for p in &protected_paths {
            let p_clean = expand_tilde_and_env(p.trim_end_matches('/'));
            if command_looks_like_writing_path(&eph_stripped_body, &p_clean) {
                return GuardDecision::deny(
                    "R3-self-protect-shell",
                    format!(
                        "R3-self-protect-shell: lệnh shell chạm vùng được bảo vệ `{p_clean}` (cần `maintainer`)."
                    ),
                );
            }
        }
        if command_looks_like_writing_path(&eph_stripped_body, ".agent/scratch/.runtime/agent-role")
        {
            return GuardDecision::deny(
                "R3-self-protect-shell",
                "R3-self-protect-shell: không được tự ghi `.agent/scratch/.runtime/agent-role`.",
            );
        }
    }

    // Unwrap quoted shell -c "..." so R1/R4 inspect actual shell sub-commands without triggering on rg/grep literals
    let raw_shell_c = extract_shell_c_bodies(&eph_stripped_body);
    let shell_c_inner: Vec<String> = raw_shell_c
        .iter()
        .map(|s| strip_quotes_for_command_match(s))
        .collect();

    // R1 test-runner BEFORE R2 test-write-shell (narrow pure unit/arch tests allowed for coding specialists/implementer, NEVER readonly gate roles)
    if !matches!(resolved.role.as_str(), "tester" | "maintainer") {
        let hit = group_matches(&reg_cache, "test_runner", &eph_stripped_quote)
            || shell_c_inner
                .iter()
                .any(|s| group_matches(&reg_cache, "test_runner", s));
        let allow_narrow = !is_strict_readonly_role(resolved.role.as_str())
            && is_narrow_pure_unit_test_command(&eph_stripped_quote, &shell_c_inner);
        if hit && !allow_narrow {
            let deny_msg = reg_cache
                .groups
                .get("test_runner")
                .map(|g| g.deny_message.as_str())
                .unwrap_or("Chỉ tester được chạy test runner");
            let hint = if is_strict_readonly_role(resolved.role.as_str()) {
                " Role này không được chạy test; báo Main giao tester."
            } else {
                " Chỉ chạy lệnh hẹp: `cogain-fast test-be <csproj> --filter <expr> --no-build` hoặc `vitest run <1 tệp .test.ts>`; không chạy full suite."
            };
            return GuardDecision::deny("R1-test-runner", &format!("{deny_msg}{hint}"));
        }
    }

    let parsed_clauses = split_shell_clauses(&eph_stripped_body);

    // R2 test-write-shell (clause-scoped with fail-closed fallback on parse Err)
    if !matches!(resolved.role.as_str(), "tester" | "maintainer") {
        let markers = string_list_at(registry, "/enforcement/rules/test_write/shell_path_markers");
        let tokens = string_list_at(registry, "/enforcement/rules/test_write/shell_mutating_tokens");
        let is_ephemeral_test_artifact_only = |clause_low: &str| -> bool {
            if clause_low.contains("..") {
                return false;
            }
            // Cho phép dọn thư mục sinh tạm TestResults/ (TRX/coverage) miễn là mọi đường dẫn chạm backend/tests trong mệnh đề đều nằm dưới /testresults
            let mut has_ephemeral = false;
            for tok in clause_low.split_whitespace() {
                let clean = tok.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ')' | '('));
                if markers.iter().any(|m| clean.contains(&m.to_lowercase())) {
                    if clean.contains("/testresults/") || clean.ends_with("/testresults") {
                        has_ephemeral = true;
                    } else {
                        return false;
                    }
                }
            }
            has_ephemeral
        };
        let r2_hit_clause = match &parsed_clauses {
            Ok(clauses) => clauses.iter().find_map(|c| {
                let lc = c.to_lowercase();
                if !markers.iter().any(|m| lc.contains(&m.to_lowercase())) {
                    return None;
                }
                if is_ephemeral_test_artifact_only(&lc) {
                    return None;
                }
                let lcq = strip_quotes_for_command_match(c).to_lowercase();
                if tokens.iter().any(|t| shell_mutating_token_hits(&lcq, t)) {
                    Some(c.clone())
                } else {
                    None
                }
            }),
            Err(()) => {
                let hits_marker = markers.iter().any(|m| lower_eph_body.contains(&m.to_lowercase()));
                if hits_marker
                    && !is_ephemeral_test_artifact_only(&lower_eph_body)
                    && tokens.iter().any(|t| shell_mutating_token_hits(&lower_eph_body, t))
                {
                    Some(eph_stripped_body.clone())
                } else {
                    None
                }
            }
        };
        if let Some(cl) = r2_hit_clause {
            return GuardDecision::deny_clause(
                "R2-test-write-shell",
                "R2-test-write-shell: lệnh shell sửa/xóa tệp test phải do `tester` thực hiện.",
                cl,
            );
        }
    }

    // R7 migration-write-shell (clause-scoped with fail-closed fallback on parse Err)
    if resolved.role != "maintainer" {
        let tokens = string_list_at(registry, "/enforcement/rules/test_write/shell_mutating_tokens");
        let has_mig = |low: &str| {
            low.contains("/migrations/")
                || low.contains(".designer.cs")
                || low.contains("modelsnapshot.cs")
        };
        let r7_hit_clause = match &parsed_clauses {
            Ok(clauses) => clauses.iter().find_map(|c| {
                let lc = c.to_lowercase();
                if !has_mig(&lc) {
                    return None;
                }
                if is_safe_git_restore_head_clause(c) {
                    return None;
                }
                let lcq = strip_quotes_for_command_match(c).to_lowercase();
                if tokens.iter().any(|t| shell_mutating_token_hits(&lcq, t)) {
                    Some(c.clone())
                } else {
                    None
                }
            }),
            Err(()) => {
                if has_mig(&lower_eph_body)
                    && tokens.iter().any(|t| shell_mutating_token_hits(&lower_eph_body, t))
                {
                    Some(eph_stripped_body.clone())
                } else {
                    None
                }
            }
        };
        if let Some(cl) = r7_hit_clause {
            return GuardDecision::deny_clause(
                "R7-migration-write-shell",
                "R7-migration-write-shell: cấm sửa/xóa tay file migration EF Core qua shell.",
                cl,
            );
        }
    }

    // R11 db_nondev_write: kiểm theo từng clause; miễn Docker Postgres local (localhost/127.0.0.1) không nhắm host ngoài dev
    let r11_clause_matches = |text: &str| -> bool {
        let is_local_docker = smart_regex_is_match(
            r"(?i)(?:\bdocker\s+(?:run|exec)\b|\b(?:psql|pgcli)\b[^\n;|&]*\s(?:-h|--host)\s*(?:localhost|127\.0\.0\.1)\b)",
            text,
            true,
        ) && !smart_regex_is_match(
            r"(?i)(?:\b10\.\d+\.\d+\.\d+|\bpg-uat\b|appsettings\.(?:staging|production|uat|pre_?uat)\.json)",
            text,
            true,
        );
        if is_local_docker {
            return false;
        }
        ["client_pattern", "target_pattern", "write_pattern"].iter().all(|key| {
            registry
                .pointer(&format!("/enforcement/rules/db_nondev_write/{key}"))
                .and_then(|v| v.as_str())
                .is_some_and(|pat| smart_regex_is_match(pat, text, true))
        })
    };
    let r11_hit = match &parsed_clauses {
        Ok(clauses) => clauses.iter().any(|c| r11_clause_matches(c)),
        Err(()) => r11_clause_matches(&eph_stripped_body),
    };
    if r11_hit && !is_allowlisted(&reg_cache, options, "R11-db-nondev-write", "", Some(&body_stripped)) {
        let deny_msg = registry
            .pointer("/enforcement/rules/db_nondev_write/deny_message")
            .and_then(|v| v.as_str())
            .unwrap_or("R11-db-nondev-write");
        return GuardDecision::deny("R11-db-nondev-write", deny_msg);
    }

    if is_workspace_build_poll(&eph_stripped_body) {
        return GuardDecision::deny(
            "R10-workspace-build-poll",
            "Không lặp `dotnet build|test` kèm `sleep` trên workspace; dùng `cogain-fast build-be` (có khóa build) hoặc `cogain-fast test-be --no-build` thay vòng poll.",
        );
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
        if matched && !is_allowlisted(&reg_cache, options, rule_id, "", Some(&body_stripped)) {
            let deny_msg = reg_cache
                .groups
                .get(group)
                .map(|g| g.deny_message.as_str())
                .unwrap_or(rule_id);
            return GuardDecision::deny(rule_id, deny_msg);
        }
    }

    if let Some(decision) = credential_shell_decision(&reg_cache, raw_command) {
        return decision;
    }

    // R4-architect-no-shell: architect là boss, không có shell/eval (AGY run_command; OMP bash/eval). Dò giao researcher qua task/invoke_subagent.
    let is_architect_caller = resolved
        .agent_entry
        .as_ref()
        .is_some_and(|e| e.name == "architect")
        || options
            .agent_name
            .as_deref()
            .is_some_and(|a| a.trim().eq_ignore_ascii_case("architect"));
    if is_architect_caller && matches!(tool_name, "RunCommand" | "run_command" | "Bash" | "bash" | "Eval" | "eval") {
        return GuardDecision::deny(
            "R4-architect-no-shell",
            "[architect-no-shell] Role `architect` không được tự chạy lệnh shell (`run_command`/`bash`) hay `eval` để dò dữ liệu; hãy giao `researcher` qua `task` (OMP) hoặc `invoke_subagent` (AGY, kèm `Model: \"Gemini Helium (High)\"`). Tự đọc đoạn mã quyết định bằng `read`/`read_file`.",
        );
    }

    // with-auth chỉ là vỏ bọc đăng nhập: lệnh con được chấm đúng như chạy trực tiếp cho role này.
    let read_only_role = is_readonly_role(resolved.role.as_str());
    for inner in with_auth_inner_commands(raw_command) {
        let inner_decision = evaluate_boundary_payload(
            &json!({ "tool_name": "Bash", "tool_input": { "command": inner } }),
            options,
        );
        if inner_decision.blocked {
            return GuardDecision::deny(
                "R4-with-auth-inner",
                format!(
                    "R4-with-auth-inner: lệnh con trong `with-auth` bị chặn ({}). Chạy trực tiếp cho role `{}` cũng bị chặn; with-auth không phải đường vòng.",
                    inner_decision.rule_id.as_deref().unwrap_or("unknown"),
                    resolved.role
                ),
            );
        }
        if read_only_role && !is_with_auth_readonly_inner(&inner) {
            return GuardDecision::deny(
                "R4-with-auth-inner",
                format!(
                    "R4-with-auth-inner: role `{}` chỉ được bọc with-auth quanh `cogain-fast run measure|compare`, `run db explain` hoặc `pg-readonly explain`; lệnh con khác (script tự viết, curl, node, ...) bị chặn.",
                    resolved.role
                ),
            );
        }
    }

    // R4 readonly shell gate (tester cho phép chạy luồng E2E Playwright; ui-designer cho phép web-crawl.cjs)
    if is_readonly_role(resolved.role.as_str()) {
        if resolved.role == "tester" && is_verifier_e2e_shell_command(raw_command, &eph_stripped_body) {
            return GuardDecision::allow();
        }
        if resolved.role == "ui-designer" && is_ui_designer_crawl_shell_command(raw_command) {
            return GuardDecision::allow();
        }
        if is_readonly_shell_violation(
            resolved.role.as_str(),
            &body_stripped,
            &eph_stripped_body,
            &eph_stripped_quote,
            &raw_shell_c,
            &shell_c_inner,
        ) {
            // Gọi lại kiểm tra theo từng mệnh đề để nêu đúng lệnh bị chặn (chỉ lấy tên lệnh đầu, không in tham số).
            let blocked_head = split_shell_clauses(&eph_stripped_body)
                .unwrap_or_default()
                .iter()
                .find(|c| {
                    let cq = strip_quotes_for_command_match(c);
                    is_readonly_shell_violation(resolved.role.as_str(), c, c, &cq, &[], &[])
                })
                .and_then(|c| c.split_whitespace().next().map(|h| format!(" `{h}` bị chặn.")))
                .unwrap_or_default();
            return GuardDecision::deny(
                "R4-gate-readonly-shell",
                format!(
                    "R4-gate-readonly-shell: role `{}` chỉ được chạy lệnh read-only.{blocked_head} Đọc DB: `cogain-fast run db query --service <Svc> --sql \"SELECT ...\" --limit 20`; đọc mã: `cogain-lsp symbols|definition|references`, `rg -n -w <Symbol>`, `jq`; lệnh ghi/sửa thì báo Main giao specialist qua `invoke_subagent`.",
                    resolved.role
                ),
            );
        }
    }

    // R10-raw-browser-launch cho Bash: lệnh ghi tệp script trình duyệt (heredoc, `>`, `tee`) cũng bị chặn.
    if let Some(target) = raw_browser_bash_redirect_target(&reg_cache, &root, options, raw_command) {
        match raw_browser_scan(&reg_cache, raw_command) {
            Err(detail) => return raw_browser_deny(&reg_cache, &target, &detail),
            Ok(true) if non_blocking_r10.is_none() => {
                non_blocking_r10 = Some(raw_browser_escape_warn(&target));
            }
            Ok(_) => {}
        }
    }

    // R10-e2e-new-file cho Bash: lệnh tạo tệp e2e mới (heredoc, `>`, `tee`) cũng bị chặn.
    if let Some((rel, _)) = bash_redirect_targets(&root, options, raw_command)
        .into_iter()
        .find(|(rel, abs)| e2e_new_file_violation(&reg_cache, rel, abs))
    {
        return e2e_new_file_deny(&reg_cache, &rel);
    }

    // R10-inline-script đứng SAU các luật cụ thể hơn (R5 đọc bí mật, R4 gate chỉ đọc...) để chúng giữ nguyên rule_id của mình.
    if let Some(kill_reason) = check_e2e_kill_violation(raw_command) {
        if !options.sandbox {
            crate::e2e_lease::record_e2e_anomaly(
                &root,
                "e2e_kill_blocked",
                "e2e-stack",
                &kill_reason,
                "e2e-kill-blocked",
                false,
            );
        }
        return GuardDecision::deny("R4-e2e-kill-guard", kill_reason);
    }

    if is_inline_script_command(&eph_stripped_body, raw_command)
        && !is_allowlisted(&reg_cache, options, "R10-inline-script", "", Some(&body_stripped))
    {
        return GuardDecision::deny(
            "R10-inline-script",
            "Không dùng `node -e`/`python3 -c` (hay `python3 - <<EOF`) để đọc hoặc lọc tệp. Đọc mã: tool đọc native (`read_file`/`read`); lọc JSON/log: `jq`/`rg`; ai gọi/định nghĩa và quy mô: `cogain-lsp` hoặc `rg -n -w`. Bảng đầy đủ ở AGENTS.md.",
        );
    }

    non_blocking_r10.unwrap_or_else(GuardDecision::allow)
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

fn short_telemetry_text(raw: &str, max_chars: usize) -> String {
    let one_line: String = raw
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        .collect();
    let trimmed = one_line.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push_str("...");
        s
    }
}

fn classify_r5_target_class(chk: &Value, rule_id: &str) -> &'static str {
    if rule_id == "R5-secret-inline" {
        return "[R5:inline-secret]";
    }
    if rule_id == "R5-db-wrapper" {
        return "[R5:psql-direct]";
    }
    let hint = chk
        .pointer("/tool_input/file_path")
        .or_else(|| chk.pointer("/tool_input/TargetFile"))
        .or_else(|| chk.pointer("/tool_input/path"))
        .or_else(|| chk.pointer("/tool_input/Path"))
        .or_else(|| chk.pointer("/tool_input/AbsolutePath"))
        .or_else(|| chk.pointer("/tool_input/command"))
        .or_else(|| chk.pointer("/tool_input/CommandLine"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if hint.contains("appsettings") {
        "[R5:appsettings]"
    } else if hint.contains("gitlabtoken") || hint.contains("gitlab-token") {
        "[R5:gitlabtoken]"
    } else if hint.contains(".pgpass") {
        "[R5:pgpass]"
    } else if hint.contains("e2e") || hint.contains("auth") {
        "[R5:auth-config]"
    } else if hint.contains(".env") {
        "[R5:dotenv]"
    } else {
        "[R5:credential-access]"
    }
}

fn record_guard_event_telemetry(chk: &Value, decision: &GuardDecision, options: &GuardOptions) {
    if std::env::var_os("COGAIN_GUARD_NO_LOG").is_some()
        || options.sandbox
        || (!decision.blocked && decision.rule_id.is_none())
    {
        return;
    }
    let root = match &options.root {
        Some(r) => r.clone(),
        None => match resolve_target_root(None) {
            Ok(r) => r,
            Err(_) => return,
        },
    };
    if cfg!(test) && !root.starts_with(std::env::temp_dir()) {
        return;
    }
    let rule_id = decision.rule_id.as_deref().unwrap_or("unknown");
    let role = options
        .agent_name
        .as_deref()
        .or(options.role_override.as_deref())
        .or(options.env_role.as_deref())
        .or(options.state_role.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or_else(|| read_state_file_role(&root, options.conversation_id.as_deref(), false))
        .unwrap_or_else(|| "implementer".to_string());

    let sensitive = rule_id.starts_with("R5-");
    let raw_cmd = if sensitive {
        None
    } else {
        chk.pointer("/tool_input/command")
            .or_else(|| chk.pointer("/tool_input/CommandLine"))
            .and_then(|v| v.as_str())
    };
    let raw_target = if sensitive {
        classify_r5_target_class(chk, rule_id)
    } else {
        chk.pointer("/tool_input/file_path")
            .or_else(|| chk.pointer("/tool_input/TargetFile"))
            .or_else(|| chk.pointer("/tool_input/path"))
            .or_else(|| chk.pointer("/tool_input/Path"))
            .or_else(|| chk.pointer("/tool_input/AbsolutePath"))
            .and_then(|v| v.as_str())
            .or(raw_cmd)
            .unwrap_or("")
    };
    let scrubbed_target = redact_secrets(raw_target);
    let target = short_telemetry_text(&scrubbed_target, 320);
    let cmd_redacted = raw_cmd.map(|c| short_telemetry_text(&redact_secrets(c), 2048));
    let cmd_sha = cmd_redacted
        .as_deref()
        .map(|c| sha256_hex(c.trim().as_bytes()));
    let clause = decision
        .clause
        .as_deref()
        .filter(|_| !sensitive)
        .map(|c| short_telemetry_text(&redact_secrets(c), 200));
    let summary = short_telemetry_text(
        &redact_secrets(decision.reason.as_deref().unwrap_or(rule_id)),
        220,
    );
    let ts = now_iso_utc();
    let kind = if decision.blocked {
        "guard-deny"
    } else if decision.warn_only {
        "guard-warn"
    } else {
        "guard-shadow"
    };

    let reports_dir = root.join(".agent/reports");
    let max_bytes = 2 * 1024 * 1024;
    if decision.blocked {
        let log_path = reports_dir.join("boundary-guard.log");
        let _ = append_with_rotation(
            &log_path,
            &format!("{ts} DENY role={role} rule={rule_id} target={target}"),
            max_bytes,
        );
    }

    let fric_path = reports_dir.join("agent-friction.jsonl");
    let entry = json!({
        "v": 2,
        "ts": ts,
        "kind": kind,
        "role": role,
        "rule_id": rule_id,
        "target": target,
        "clause": clause,
        "cmd_redacted": cmd_redacted,
        "cmd_sha": cmd_sha,
        "summary": summary
    });
    let _ = append_with_rotation(&fric_path, &entry.to_string(), max_bytes);
}

pub fn evaluate_boundary_checks_detailed(checks: &[Value], options: &GuardOptions) -> GuardDecision {
    let mut non_blocking: Option<GuardDecision> = None;
    for chk in checks {
        let d = evaluate_boundary_payload(chk, options);
        if d.blocked {
            record_guard_event_telemetry(chk, &d, options);
            return d;
        }
        if d.rule_id.is_some() {
            record_guard_event_telemetry(chk, &d, options);
            if non_blocking.is_none() || d.warn_only {
                non_blocking = Some(d);
            }
        }
    }
    non_blocking.unwrap_or_else(GuardDecision::allow)
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast guard - Kiểm tra ranh giới R1-R10 cho Write/Bash/ApplyPatch\n\nDùng:\n  cogain-fast guard [--sandbox] [--root <dir>] [--agent <name>] [--role <role>] [--check-command <cmd> | --check-write <path> [--content <text>]]\n  cogain-fast guard --scan-raw-browser   (liệt kê script vi phạm R10-raw-browser-launch, chỉ đọc)"
        );
        return EXIT_OK;
    }

    let mut sandbox = false;
    let mut root_arg: Option<String> = None;
    let mut agent_name: Option<String> = None;
    let mut role_override: Option<String> = None;
    let mut check_cmd: Option<String> = None;
    let mut check_write: Option<String> = None;
    let mut check_content: Option<String> = None;
    let mut scan_raw_browser = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--sandbox" => sandbox = true,
            "--scan-raw-browser" => scan_raw_browser = true,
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
            "--content" if i + 1 < args.len() => {
                i += 1;
                check_content = Some(args[i].clone());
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

    if scan_raw_browser {
        let Some(cache) = load_registry_cached(&root) else {
            eprintln!("Không đọc được registry R10.");
            return EXIT_FAIL;
        };
        let hits = scan_raw_browser_violations(&root, &cache);
        println!("R10-raw-browser-launch: {} tệp vi phạm (chỉ liệt kê, không tự sửa)", hits.len());
        for hit in &hits {
            println!("  {hit}");
        }
        return EXIT_OK;
    }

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
        let mut ti = serde_json::Map::new();
        ti.insert("file_path".to_string(), json!(path));
        if let Some(c) = check_content {
            ti.insert("new_content".to_string(), json!(c));
        }
        json!({ "tool_name": "Write", "tool_input": Value::Object(ti) })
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

fn is_safe_git_restore_head_clause(clause: &str) -> bool {
    if clause.contains('>')
        || clause.contains('<')
        || clause.contains('|')
        || clause.contains("$(")
        || clause.contains('`')
        || clause.contains('\n')
    {
        return false;
    }
    let parts: Vec<&str> = clause.split_whitespace().collect();
    if parts.len() < 3 || parts[0] != "git" {
        return false;
    }
    if parts[1] == "checkout" {
        // Bắt buộc đúng mẫu `git checkout HEAD -- <paths...>`
        return parts.len() >= 5
            && parts[2] == "HEAD"
            && parts[3] == "--"
            && parts[4..].iter().all(|p| !p.starts_with('-'));
    }
    if parts[1] != "restore" {
        return false;
    }
    let mut i = 2usize;
    let mut seen_dash_dash = false;
    let mut path_count = 0usize;
    while i < parts.len() {
        let tok = parts[i];
        if !seen_dash_dash {
            if tok == "--" {
                seen_dash_dash = true;
                i += 1;
                continue;
            }
            if tok.starts_with('-') {
                match tok {
                    "--staged" | "-S" | "--worktree" | "-W" | "--source=HEAD" | "-s=HEAD" => {
                        i += 1;
                        continue;
                    }
                    "--source" | "-s" => {
                        if i + 1 < parts.len() && parts[i + 1] == "HEAD" {
                            i += 2;
                            continue;
                        }
                        return false;
                    }
                    _ => return false,
                }
            }
        }
        if tok.starts_with('-') && !seen_dash_dash {
            return false;
        }
        path_count += 1;
        i += 1;
    }
    path_count > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inv_inline_script_read_is_denied_but_legit_mentions_are_not() {
        // RED: đúng các cách agent đã dùng để đọc/lọc tệp ngoài công cụ kit
        for bad in [
            "node -e \"console.log(require('fs').readFileSync('a.json','utf8'))\"",
            "python3 -c 'import json; print(json.load(open(\"a.json\")))'",
            "cd frontend && node --eval \"require('fs').readdirSync('.')\"",
            "FOO=1 python -c \"print(open('a.txt').read())\"",
            "timeout 30 node -p \"require('fs').readFileSync('x','utf8')\"",
            "npx bun -e \"await Bun.file('a').text(); require('fs').readFileSync('a')\"",
            "rg foo src | head -n 3; python3 -c 'print(open(\"a\").read())'",
        ] {
            assert!(is_inline_script_command(bad, bad), "phải chặn: {bad}");
        }
        // Script qua stdin: thân heredoc bị cắt khỏi `command` nhưng vẫn soi được qua raw_command
        assert!(is_inline_script_command(
            "python3 -",
            "python3 - <<'EOF'\nimport os\nprint(os.listdir('.'))\nEOF"
        ));
        // GREEN: tính toán thuần, chỉ nhắc tới chuỗi, hoặc chạy tệp script có sẵn
        for ok in [
            "rg \"node -e\" docs/",
            "echo \"python3 -c is banned\"",
            "node scripts/gate/run-pre-commit.mjs",
            "python3 tools/gen.py --out x",
            "jq '.a' a.json",
            "node --test scripts/gate/__tests__/gate-properties.test.mjs",
            "pnpm exec vitest run",
            "python3 -c 'print(3 >= 2)'",
            "node -p \"1+1\"",
            "python3 -c 'import re; print(re.sub(r\"a\", \"b\", \"x\"))'",
        ] {
            assert!(!is_inline_script_command(ok, ok), "không được chặn nhầm: {ok}");
        }
    }

    #[test]
    fn inv_workspace_build_poll_denies_loop_with_sleep_and_dotnet_build_only() {
        assert!(is_workspace_build_poll(
            "for i in $(seq 1 60); do dotnet build HR.API.csproj && break; sleep 10; done"
        ));
        assert!(is_workspace_build_poll("until dotnet test X.csproj; do sleep 5; done"));
        assert!(!is_workspace_build_poll("dotnet build HR.API.csproj; sleep 5"));
        assert!(!is_workspace_build_poll("for f in a b; do echo $f; done; dotnet build X.csproj"));
    }

    #[test]
    fn added_lines_diff_skips_unchanged_legacy_lines() {
        let old = "const a = x as unknown as Foo;\nconst b = 1;";
        let new = "const a = x as unknown as Foo;\nconst b = 2;";
        assert_eq!(extract_added_lines_for_r10(old, new), "const b = 2;");
    }

    #[test]
    fn shell_clause_split_allows_readonly_after_and_and() {
        let cmd = "echo hi > /tmp/x && cat .agent/contracts/agent-registry.json";
        assert!(!command_looks_like_writing_path(cmd, ".agent/contracts/agent-registry.json"));
        let bad = "echo hi && echo x > .agent/contracts/agent-registry.json";
        assert!(command_looks_like_writing_path(bad, ".agent/contracts/agent-registry.json"));
    }

    #[test]
    fn heredoc_preserves_python_inline_body() {
        let cmd = "python3 <<'EOF'\nopen('foo.txt', 'w').write('x')\nEOF";
        let stripped = strip_heredoc_data_bodies(cmd);
        assert!(stripped.contains("open('foo.txt', 'w')"));
        let cat_cmd = "cat <<'EOF'\nrm -rf .agent\nEOF";
        assert!(!strip_heredoc_data_bodies(cat_cmd).contains("rm -rf"));
    }

    #[test]
    fn frontend_app_name_excludes_shared() {
        assert_eq!(extract_frontend_app_name("frontend/hrm/src/main.tsx"), Some("hrm"));
        assert_eq!(extract_frontend_app_name("frontend/shared/ui/btn.tsx"), None);
    }

    #[test]
    fn shell_clause_splitter_respects_quotes_and_fails_closed() {
        let quoted = r#"rg "a|b;c" src/ && echo ok"#;
        let parts = split_shell_clauses(quoted).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], r#"rg "a|b;c" src/"#);
        assert_eq!(parts[1], "echo ok");

        let subshell = "echo $(cat foo | head) && ls";
        let sub_parts = split_shell_clauses(subshell).unwrap();
        assert_eq!(sub_parts.len(), 2);

        assert!(split_shell_clauses("echo \"unclosed").is_err());
        assert!(split_shell_clauses("eval 'rm -rf backend/tests'").is_err());
    }

    #[test]
    fn r2_r7_clause_isolation_and_fail_closed_fallback() {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            env_role: Some("implementer".to_string()),
            state_role: Some(String::new()),
            ..Default::default()
        };

        // Read migration in clause 1, remove /tmp file in clause 2 -> allow
        let ok_mig = json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cat backend/src/Services/HR/HR.Migrations/Migrations/Init.cs | head; rm -f /tmp/e2e.log" }
        });
        assert!(!evaluate_boundary_payload(&ok_mig, &opts).blocked);

        // Actual rm on migration -> deny R7-migration-write-shell
        let bad_mig = json!({
            "tool_name": "Bash",
            "tool_input": { "command": "echo ok && rm -f backend/src/Services/HR/HR.Migrations/Migrations/Init.cs" }
        });
        let d_bad = evaluate_boundary_payload(&bad_mig, &opts);
        assert!(d_bad.blocked);
        assert_eq!(d_bad.rule_id.as_deref(), Some("R7-migration-write-shell"));

        // Unbalanced quote falls back to whole-command check -> deny
        let unbal = json!({
            "tool_name": "Bash",
            "tool_input": { "command": "echo \"oops; rm -f backend/src/Services/HR/HR.Migrations/Migrations/Init.cs" }
        });
        assert!(evaluate_boundary_payload(&unbal, &opts).blocked);

        // Safe git restore / git checkout HEAD -- on dirty snapshot -> allow
        for safe_cmd in [
            "git restore backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs",
            "git restore --staged --worktree --source=HEAD -- backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs",
            "git checkout HEAD -- backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs",
        ] {
            let payload = json!({ "tool_name": "Bash", "tool_input": { "command": safe_cmd } });
            let d = evaluate_boundary_payload(&payload, &opts);
            assert!(!d.blocked, "expected allow for `{safe_cmd}`, got {:?}", d.rule_id);
        }

        // Unsafe git restore/checkout from other source or redirection -> deny R7-migration-write-shell
        for bad_cmd in [
            "git restore --source=origin/develop -- backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs",
            "git restore -s origin/develop -- backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs",
            "git checkout feature/other -- backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs",
            "git restore backend/src/Services/HR/HR.Migrations/Migrations/AppDbContextModelSnapshot.cs > backend/src/Services/HR/HR.Migrations/Migrations/Other.cs",
        ] {
            let payload = json!({ "tool_name": "Bash", "tool_input": { "command": bad_cmd } });
            let d = evaluate_boundary_payload(&payload, &opts);
            assert_eq!(
                d.rule_id.as_deref(),
                Some("R7-migration-write-shell"),
                "expected deny R7-migration-write-shell for `{bad_cmd}`"
            );
        }
    }

    #[test]
    fn r4_recovers_missing_leading_slash_for_repo_path() {
        let root = resolve_target_root(None).unwrap();
        let rel_probe = format!(
            "{}/backend/src/Services/HR/Foo.cs",
            root.to_string_lossy().trim_start_matches('/')
        );
        let res = resolve_write_target_with_root(&rel_probe, &root, &[], true);
        let (rel, _) = res.expect("should resolve recovered absolute path");
        assert_eq!(rel, "backend/src/Services/HR/Foo.cs");
    }

    #[test]
    fn r4_enforces_slice_allowed_paths_for_specialist() {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("frontend-specialist".to_string()),
            check_fs: false,
            slice_allowed_paths: vec!["frontend/bizdoc/**".to_string()],
            ..Default::default()
        };
        let ok_write = json!({
            "tool_name": "Write",
            "tool_input": {
                "file_path": "frontend/bizdoc/src/a.tsx",
                "new_content": "export const A = 1;\n"
            }
        });
        assert!(!evaluate_boundary_payload(&ok_write, &opts).blocked);

        let bad_shared = json!({
            "tool_name": "Write",
            "tool_input": {
                "file_path": "frontend/shared/src/b.tsx",
                "new_content": "export const B = 1;\n"
            }
        });
        let dec = evaluate_boundary_payload(&bad_shared, &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R4-outside-slice-scope"));
    }

    #[test]
    fn r5_target_classification_preserves_file_class_without_secrets() {
        let app_chk = json!({ "tool_input": { "file_path": "backend/src/Services/HR/HR.API/appsettings.Development.json" } });
        assert_eq!(classify_r5_target_class(&app_chk, "R5-secret-read"), "[R5:appsettings]");
        let env_chk = json!({ "tool_input": { "file_path": "frontend/.env.local" } });
        assert_eq!(classify_r5_target_class(&env_chk, "R5-secret-read"), "[R5:dotenv]");
        let psql_chk = json!({ "tool_input": { "command": "psql -h localhost" } });
        assert_eq!(classify_r5_target_class(&psql_chk, "R5-db-wrapper"), "[R5:psql-direct]");
    }

    fn raw_browser_opts() -> GuardOptions {
        GuardOptions {
            root: Some(resolve_target_root(None).unwrap()),
            sandbox: true,
            agent_name: Some("tester".to_string()),
            state_role: Some(String::new()),
            check_fs: false,
            ..Default::default()
        }
    }

    fn raw_browser_write(path: &str, content: &str) -> Value {
        json!({ "tool_name": "write_file", "tool_input": { "file_path": path, "content": content } })
    }

    #[test]
    fn raw_browser_blocks_launch_in_e2e_script() {
        let opts = raw_browser_opts();
        let launch = raw_browser_write(
            "frontend/interactive/e2e/perf/x.cjs",
            "const b = await chromium.launch({ headless: true });\n",
        );
        let dec = evaluate_boundary_payload(&launch, &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-raw-browser-launch"));

        let persistent = raw_browser_write(
            "frontend/hrm/e2e/x.cjs",
            "const c = await chromium.launchPersistentContext(dir);\n",
        );
        let dec = evaluate_boundary_payload(&persistent, &opts);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-raw-browser-launch"));
    }

    #[test]
    fn raw_browser_allows_open_authed_scenario_and_official_spec() {
        let opts = raw_browser_opts();
        let scenario = raw_browser_write(
            ".agent/e2e/hrm/scenarios/employee.scenario.cjs",
            "const { openAuthed } = require('../../../../.agent/skills/playwright-skill/lib/session.cjs');\nconst page = await openAuthed('hrm');\n",
        );
        assert!(!evaluate_boundary_payload(&scenario, &opts).blocked);

        let spec = raw_browser_write(
            ".agent/e2e/shared/self-approval-ui/x.spec.ts",
            "import { test } from '@playwright/test';\ntest('x', async ({ page }) => { await page.goto('/'); });\n",
        );
        assert!(!evaluate_boundary_payload(&spec, &opts).blocked);
    }

    #[test]
    fn raw_browser_escape_marker_with_reason_warns_without_reason_blocks() {
        let opts = raw_browser_opts();
        let escaped = raw_browser_write(
            ".agent/e2e/interactive/perf/x.cjs",
            "// cogain-allow-raw-browser: đối chiếu baseline không qua cache\nconst b = await chromium.launch();\n",
        );
        let dec = evaluate_boundary_payload(&escaped, &opts);
        assert!(!dec.blocked);
        assert!(dec.warn_only);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-raw-browser-launch"));

        let empty_reason = raw_browser_write(
            "frontend/interactive/e2e/perf/x.cjs",
            "// cogain-allow-raw-browser:\nconst b = await chromium.launch();\n",
        );
        let dec = evaluate_boundary_payload(&empty_reason, &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-raw-browser-launch"));
    }

    #[test]
    fn raw_browser_path_predicate_scopes_rule() {
        let root = resolve_target_root(None).unwrap();
        let cache = load_registry_cached(&root).unwrap();
        assert!(raw_browser_path_restricted(&cache, "frontend/interactive/e2e/perf/x.cjs"));
        assert!(raw_browser_path_restricted(&cache, ".agent/scratch/probe.mjs"));
        assert!(raw_browser_path_restricted(&cache, "/tmp/playwright-probe.cjs"));
        assert!(!raw_browser_path_restricted(&cache, ".agent/skills/playwright-skill/lib/session.cjs"));
        assert!(!raw_browser_path_restricted(&cache, ".agent/skills/playwright-skill/lib/auth-driver.cjs"));
        assert!(!raw_browser_path_restricted(&cache, "frontend/hrm/src/app.ts"));
    }

    #[test]
    fn raw_browser_bash_redirect_blocks_heredoc_script_write() {
        let opts = GuardOptions {
            agent_name: None,
            env_role: Some("implementer".to_string()),
            ..raw_browser_opts()
        };
        let cmd = "cat > frontend/interactive/e2e/perf/x.cjs <<'EOF'\nconst b = await chromium.launch();\nEOF";
        let dec = evaluate_boundary_payload(&json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }), &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-raw-browser-launch"));
    }

    #[test]
    fn e2e_new_file_blocks_creating_frontend_script_but_allows_editing_existing() {
        let opts = raw_browser_opts();
        let create = raw_browser_write("frontend/hrm/e2e/brand-new-e2e.cjs", "console.log('x');\n");
        let dec = evaluate_boundary_payload(&create, &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-e2e-new-file"));

        let root = resolve_target_root(None).unwrap();
        let cache = load_registry_cached(&root).unwrap();
        let tmp = std::env::temp_dir().join(format!("cogain-e2e-new-file-{}", std::process::id()));
        let existing = tmp.join("frontend/hrm/e2e/existing.cjs");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, "console.log('old');\n").unwrap();
        let on_disk = e2e_new_file_violation(&cache, "frontend/hrm/e2e/existing.cjs", &existing);
        let missing_abs = tmp.join("frontend/hrm/e2e/brand-new-e2e.cjs");
        let missing = e2e_new_file_violation(&cache, "frontend/hrm/e2e/brand-new-e2e.cjs", &missing_abs);
        fs::remove_dir_all(&tmp).ok();
        assert!(!on_disk);
        assert!(missing);
    }

    #[test]
    fn e2e_new_file_bash_redirect_blocks_creating_frontend_script() {
        let opts = GuardOptions {
            agent_name: None,
            env_role: Some("implementer".to_string()),
            ..raw_browser_opts()
        };
        let cmd = "cat > frontend/hrm/e2e/brand-new-e2e.cjs <<'EOF'\nconsole.log('x');\nEOF";
        let dec = evaluate_boundary_payload(&json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }), &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-e2e-new-file"));
    }

    #[test]
    fn e2e_agent_dir_allows_plain_script_and_blocks_raw_launch() {
        let opts = raw_browser_opts();
        let plain = raw_browser_write(
            ".agent/e2e/interactive/x.cjs",
            "const { openAuthed } = require('../../skills/playwright-skill/lib/session.cjs');\n",
        );
        assert!(!evaluate_boundary_payload(&plain, &opts).blocked);

        let launch = raw_browser_write(".agent/e2e/interactive/x.cjs", "const b = await chromium.launch();\n");
        let dec = evaluate_boundary_payload(&launch, &opts);
        assert!(dec.blocked);
        assert_eq!(dec.rule_id.as_deref(), Some("R10-raw-browser-launch"));
    }

    #[test]
    fn guard_deny_messages_forbid_bypass_attempts() {
        let opts = raw_browser_opts();
        let launch = raw_browser_write(".agent/e2e/interactive/perf/x.cjs", "await chromium.launch();\n");
        let new_file = raw_browser_write("frontend/hrm/e2e/brand-new-e2e.cjs", "console.log('x');\n");
        for payload in [launch, new_file] {
            let dec = evaluate_boundary_payload(&payload, &opts);
            assert!(dec.blocked);
            assert!(dec.reason.as_deref().unwrap_or("").contains("Cấm tìm cách lách"));
        }
    }

    #[test]
    fn r10_no_micro_partial_service_enforces_whitelist_on_new_files() {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("backend-specialist".to_string()),
            state_role: Some(String::new()),
            check_fs: false,
            ..Default::default()
        };

        let bad_write = json!({
            "tool_name": "write_file",
            "tool_input": {
                "Path": "backend/src/Services/Demo/Demo.Services/Implement/DemoOrderService.PublicSubmit.cs",
                "Content": "public partial class DemoOrderService {}\n"
            }
        });
        let dec_bad = evaluate_boundary_payload(&bad_write, &opts);
        assert!(dec_bad.blocked);
        assert_eq!(dec_bad.rule_id.as_deref(), Some("R10-no-micro-partial-service"));

        let ok_method = json!({
            "tool_name": "write_file",
            "tool_input": {
                "Path": "backend/src/Services/Demo/Demo.Services/Implement/DemoOrderService.Method.cs",
                "Content": "public partial class DemoOrderService {}\n"
            }
        });
        assert!(!evaluate_boundary_payload(&ok_method, &opts).blocked);

        let ok_edit = json!({
            "tool_name": "edit_file",
            "tool_input": {
                "Path": "backend/src/Services/Demo/Demo.Services/Implement/DemoOrderService.Closing.cs",
                "Target": "public void Foo() {}",
                "Replacement": "public void Foo() { /* ok */ }"
            }
        });
        assert!(!evaluate_boundary_payload(&ok_edit, &opts).blocked);

        let ok_grpc_partial = json!({
            "tool_name": "write_file",
            "tool_input": {
                "Path": "backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.Employee.cs",
                "Content": "public partial class MasterDataInfoGrpcService {}\n"
            }
        });
        assert!(!evaluate_boundary_payload(&ok_grpc_partial, &opts).blocked);

        let bad_print_impl = json!({
            "tool_name": "write_file",
            "tool_input": {
                "Path": "backend/src/Services/Demo/Demo.Services/Implement/DemoOrderPrintService.cs",
                "Content": "public class DemoOrderPrintService {}\n"
            }
        });
        let dec_print_impl = evaluate_boundary_payload(&bad_print_impl, &opts);
        assert!(dec_print_impl.blocked);
        assert_eq!(dec_print_impl.rule_id.as_deref(), Some("R10-no-separate-print-service"));

        let bad_print_iface = json!({
            "tool_name": "write_file",
            "tool_input": {
                "Path": "backend/src/Services/Demo/Demo.Services/Interfaces/IDemoOrderPrintService.cs",
                "Content": "public interface IDemoOrderPrintService {}\n"
            }
        });
        let dec_print_iface = evaluate_boundary_payload(&bad_print_iface, &opts);
        assert!(dec_print_iface.blocked);
        assert_eq!(dec_print_iface.rule_id.as_deref(), Some("R10-no-separate-print-service"));
    }

    #[test]
    fn r5_and_r11_reduce_false_positives_without_weakening_real_blocks() {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            env_role: Some("implementer".to_string()),
            state_role: Some(String::new()),
            check_fs: false,
            ..Default::default()
        };

        // R5: MR submit heredoc nhắc appsettings.json, .env.example, git status | grep .env -> ALLOW
        for ok_cmd in [
            "cogain-fast gitlab-mr submit --description-stdin <<'EOF'\n- [ ] RequiredServiceVersions trong appsettings.json\nEOF",
            "git status --short | grep -qE '\\.env'",
            "ls -la frontend/*/.env*",
        ] {
            let d = evaluate_boundary_payload(&json!({ "tool_name": "Bash", "tool_input": { "command": ok_cmd } }), &opts);
            assert!(!d.blocked, "expected allow for `{ok_cmd}`, got {:?}", d.rule_id);
        }
        let d_example = evaluate_boundary_payload(&json!({
            "tool_name": "read_file",
            "tool_input": { "Path": "frontend/interactive/.env.example" }
        }), &opts);
        assert!(!d_example.blocked, "expected allow for .env.example");

        // R5: đọc thật .env hoặc appsettings.Development.json vẫn DENY
        let d_real_env = evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cat frontend/hrm/.env" }
        }), &opts);
        assert_eq!(d_real_env.rule_id.as_deref(), Some("R5-secret-read"));

        // R11: pg-readonly preuat + docker postgres local test -> ALLOW; psql ghi thẳng preuat -> DENY
        let d_docker_local = evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cogain-fast pg-readonly query --env-pg --sql 'select 1'; docker run -d --name fixpg -e POSTGRES_DB=hr_preuat postgres:16; docker exec fixpg psql -U postgres -d hr_preuat -f load.sql" }
        }), &opts);
        assert!(!d_docker_local.blocked, "expected allow for local docker dry-run, got {:?}", d_docker_local.rule_id);

        let d_real_preuat = evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "PGDATABASE=hr_preuat psql -h 10.8.0.39 -c \"update employee set code='x'\"" }
        }), &opts);
        assert_eq!(d_real_preuat.rule_id.as_deref(), Some("R11-db-nondev-write"));
    }

    #[test]
    fn verifier_e2e_paths_and_narrow_r1_r2_work_as_designed() {
        let root = resolve_target_root(None).unwrap();
        let ver_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: Some("verifier".to_string()),
            check_fs: false,
            ..Default::default()
        };
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": ".agent/reports/ui-evidence/demo/plan.json", "new_content": "{}" }
        }), &ver_opts).blocked);
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": "/tmp/playwright-smoke.js", "new_content": "console.log(1)" }
        }), &ver_opts).blocked);
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "mkdir -p .agent/reports/ui-evidence/demo && node .agent/skills/playwright-skill/run.js <<'EOF'\nconsole.log(1);\nEOF" }
        }), &ver_opts).blocked);
        assert!(evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": "backend/src/Foo.cs", "new_content": "class Foo {}" }
        }), &ver_opts).blocked);

        let be_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: Some("backend-specialist".to_string()),
            check_fs: false,
            ..Default::default()
        };
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "dotnet test backend/tests/Excel.UnitTests/Excel.UnitTests.csproj --filter \"FullyQualifiedName~Insurance\"" }
        }), &be_opts).blocked);
        assert_eq!(evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "dotnet test backend/tests/ServiceDesk.IntegrationTests/ServiceDesk.IntegrationTests.csproj --filter Foo" }
        }), &be_opts).rule_id.as_deref(), Some("R1-test-runner"));
        // Người viết code không bao giờ ghi test hay tệp khóa test-plan, kể cả test cũ cùng miền.
        for (tool, path) in [
            ("Edit", "backend/tests/Excel.UnitTests/FooTests.cs"),
            ("Write", "backend/tests/Excel.UnitTests/NewRegressionTests.cs"),
            ("Write", "backend/tests/Architecture.Tests/NewInvariantTests.cs"),
            ("Write", ".agent/reports/test-runs/TP-20261220-01.lock.json"),
        ] {
            let d = evaluate_boundary_payload(&json!({
                "tool_name": tool,
                "tool_input": { "file_path": path, "old_content": "a", "new_content": "b" }
            }), &be_opts);
            assert_eq!(d.rule_id.as_deref(), Some("R2-test-write"), "{tool} {path}");
        }
        let tester_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: Some("tester".to_string()),
            check_fs: false,
            ..Default::default()
        };
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": "backend/tests/Excel.UnitTests/FooTests.cs", "new_content": "class FooTests {}" }
        }), &tester_opts).blocked);
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "node .agent/skills/playwright-skill/ui-probe.cjs --url http://localhost:3004" }
        }), &tester_opts).blocked);
        assert!(evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": "backend/src/Foo.cs", "new_content": "class Foo {}" }
        }), &tester_opts).blocked);

        let ta_opts = GuardOptions { agent_name: Some("test-author".to_string()), ..be_opts.clone() };
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Edit",
            "tool_input": { "file_path": "backend/tests/Excel.UnitTests/FooTests.cs", "old_content": "a", "new_content": "b" }
        }), &ta_opts).blocked);
        assert_eq!(evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": "backend/tests/ServiceDesk.IntegrationTests/NewIntTests.cs", "new_content": "class NewIntTests {}" }
        }), &be_opts).rule_id.as_deref(), Some("R2-test-write"));
        assert_eq!(evaluate_boundary_payload(&json!({
            "tool_name": "Write",
            "tool_input": { "file_path": "backend/tests/CRM.UnitTests/CRM.UnitTests.csproj", "new_content": "<Project />" }
        }), &be_opts).rule_id.as_deref(), Some("R2-test-write"));

        let fe_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: Some("frontend-specialist".to_string()),
            check_fs: false,
            ..Default::default()
        };
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cd frontend/bizdoc && npx vitest run src/routes/kiosk/_lib" }
        }), &fe_opts).blocked, "Scoped pure unit test subfolder must be allowed for frontend-specialist");
        assert_eq!(evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cd frontend/bizdoc && npx vitest run src" }
        }), &fe_opts).rule_id.as_deref(), Some("R1-test-runner"));
        assert_eq!(evaluate_boundary_payload(&json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cd frontend/bizdoc && npx vitest run" }
        }), &fe_opts).rule_id.as_deref(), Some("R1-test-runner"));
    }

    #[test]
    fn main_never_writes_repo_outside_planning_but_specialists_and_external_pass() {
        let root = resolve_target_root(None).unwrap();
        let sess = format!("main-limit-{}", std::process::id());
        let opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            env_role: Some("implementer".to_string()),
            state_role: Some(String::new()),
            check_fs: false,
            conversation_id: Some(sess.clone()),
            ..Default::default()
        };
        // Main sửa tệp app source bị chặn.
        let main_edit = evaluate_boundary_payload(&json!({
            "tool_name": "Edit",
            "tool_input": { "file_path": "frontend/hrm/src/a.tsx", "old_content": "a", "new_content": "b" }
        }), &opts);
        assert_eq!(main_edit.rule_id.as_deref(), Some("R4-main-small-edit-limit"));
        assert!(main_edit.blocked);

        // Main không ghi test/spec, .agent/**, cấu hình hay AI_RULES; chỉ .planning/** và đường ngoài repo được phép.
        for blocked_path in ["frontend/hrm/src/x.test.ts", ".agent/rules/a.md"] {
            assert!(evaluate_boundary_payload(&json!({
                "tool_name": "Edit",
                "tool_input": { "file_path": blocked_path, "old_content": "a", "new_content": "b" }
            }), &opts).blocked, "{blocked_path}");
        }
        for ok_path in ["local://plan.md", "/tmp/x.md"] {
            let d = evaluate_boundary_payload(&json!({
                "tool_name": "Edit",
                "tool_input": { "file_path": ok_path, "old_content": "a", "new_content": "b" }
            }), &opts);
            assert!(!d.blocked, "{ok_path}: {:?}", d.rule_id);
        }
        // Artifact trong .planning/** vẫn cho Main ghi.
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Edit",
            "tool_input": { "file_path": ".planning/notes.md", "old_content": "a", "new_content": "b" }
        }), &opts).blocked);

        // Specialist (backend-specialist) không bị ngưỡng Main chặn.
        let too_long = (0..45).map(|i| format!("const x{i} = {i};")).collect::<Vec<_>>().join("\n");
        let be_opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("backend-specialist".to_string()),
            state_role: Some(String::new()),
            check_fs: false,
            conversation_id: Some(sess),
            ..Default::default()
        };
        assert!(!evaluate_boundary_payload(&json!({
            "tool_name": "Edit",
            "tool_input": { "file_path": "backend/src/BuildingBlocks/Infrastructure/Foo.cs", "old_content": "a", "new_content": too_long }
        }), &be_opts).blocked);
    }

    #[test]
    fn harness_maintainer_writes_protected_paths_only_when_user_gate_open() {
        let root = resolve_target_root(None).unwrap();
        let opts = |state: &str| GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: Some("harness-maintainer".to_string()),
            state_role: Some(state.to_string()),
            check_fs: false,
            ..Default::default()
        };
        let edit = |path: &str, o: &GuardOptions| {
            evaluate_boundary_payload(&json!({
                "tool_name": "Edit",
                "tool_input": { "file_path": path, "old_content": "a", "new_content": "b" }
            }), o)
        };
        let open = opts("maintainer");
        let closed = opts("");
        for p in [".agent/tools/cogain-fast/src/guard.rs", ".agent/contracts/agent-registry.json", "AI_RULES.md"] {
            let d = edit(p, &open);
            assert!(!d.blocked, "cổng mở phải cho ghi {p}: {:?}", d.rule_id);
            assert_eq!(edit(p, &closed).rule_id.as_deref(), Some("R3-self-protect"), "cổng đóng phải chặn {p}");
        }
        // Cổng mở vẫn không lan sang mã sản phẩm, test hay migration.
        for p in ["backend/src/HR/Foo.cs", "backend/tests/HR.UnitTests/FooTests.cs", "frontend/hrm/src/a.tsx"] {
            assert!(edit(p, &open).blocked, "harness-maintainer không được ghi {p}");
        }
        // Agent con khác không mượn được cổng của người dùng.
        let other = GuardOptions { agent_name: Some("backend-specialist".to_string()), ..opts("maintainer") };
        assert_eq!(edit(".agent/tools/cogain-fast/src/guard.rs", &other).rule_id.as_deref(), Some("R3-self-protect"));
    }

    #[test]
    fn self_timed_http_script_warns_only_in_scratch() {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("implementer".to_string()),
            env_role: Some("implementer".to_string()),
            state_role: Some(String::new()),
            check_fs: false,
            ..Default::default()
        };
        let timed = "const t0 = performance.now(); await fetch(u); console.log(performance.now() - t0);";
        let d = evaluate_boundary_payload(
            &json!({ "tool_name": "Write", "tool_input": { "file_path": ".agent/scratch/measure/x.cjs", "new_content": timed } }),
            &opts,
        );
        assert!(!d.blocked, "script đo tự viết chỉ được cảnh báo, không chặn: {:?}", d.reason);
        assert!(d.warn_only, "phải cảnh báo warn trong .agent/scratch");
        assert_eq!(d.rule_id.as_deref(), Some("R10-self-timed-http-script"));

        // UX metrics trong playwright-skill dùng performance.now cho DOM, không thuộc phạm vi cảnh báo.
        let ux = evaluate_boundary_payload(
            &json!({ "tool_name": "Write", "tool_input": { "file_path": ".agent/skills/playwright-skill/lib/ux-metrics.js", "new_content": timed } }),
            &opts,
        );
        assert_ne!(ux.rule_id.as_deref(), Some("R10-self-timed-http-script"));
    }

    fn with_auth_decision(role: &str, cmd: &str) -> GuardDecision {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            env_role: Some(role.to_string()),
            state_role: Some("maintainer".to_string()),
            check_fs: false,
            ..Default::default()
        };
        evaluate_boundary_payload(&json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }), &opts)
    }

    #[test]
    fn with_auth_wrapper_applies_direct_rules_to_inner_command() {
        let wrapper = "node .agent/skills/playwright-skill/scripts/cogain-browser.cjs with-auth --app bizdoc -- ";
        let denied = [
            "node evil.js",
            "curl -X POST http://127.0.0.1:5000/x",
            "cogain-fast run sql-dev --sql 'update x set y=1'",
            "bash -c \"curl -X POST http://127.0.0.1:5000/x\"",
            "cogain-fast run measure --scenario x.json --label t; curl -X POST http://127.0.0.1:5000/x",
            "cogain-fast run measure --scenario x.json --label t --label $(curl -X POST http://127.0.0.1:5000/x)",
        ];
        for role in ["researcher", "reviewer", "tester"] {
            for inner in denied {
                let d = with_auth_decision(role, &format!("{wrapper}{inner}"));
                assert!(d.blocked, "role {role} phải bị chặn với with-auth -- {inner}");
            }
            for inner in [
                "cogain-fast run measure --scenario x.json --label t",
                "cogain-fast run measure compare --a a.json --b b.json --equivalent 10",
                "cogain-fast run db explain --service bizdoc --sql \"SELECT 1\" --analyze --runs 7",
            ] {
                let d = with_auth_decision(role, &format!("{wrapper}{inner}"));
                assert!(!d.blocked, "role {role} phải được chạy with-auth -- {inner}: {:?}", d.reason);
            }
        }
        let e2e_then_write = "node .agent/skills/playwright-skill/scripts/cogain-browser.cjs cdp-perf --app bizdoc --route /x --json; curl -X POST http://127.0.0.1:5000/x";
        assert!(with_auth_decision("tester", e2e_then_write).blocked, "tester không được che curl ghi sau mệnh đề cogain-browser");
    }

    #[test]
    fn readonly_shell_property_matrix_blocks_all_discovered_escapes_and_allows_local_fast_tools() {
        let root = resolve_target_root(None).unwrap();
        let reviewer_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            env_role: Some("reviewer".to_string()),
            state_role: Some("maintainer".to_string()),
            check_fs: false,
            ..Default::default()
        };
        let researcher_opts = GuardOptions {
            env_role: Some("researcher".to_string()),
            ..reviewer_opts.clone()
        };
        let verifier_opts = GuardOptions {
            env_role: Some("verifier".to_string()),
            ..reviewer_opts.clone()
        };

        let must_deny_strict = [
            "cogain-fast pg-dev-exec --file /tmp/x.sql",
            "cogain-fast codemod apply --id foo",
            "cogain-fast gitlab-mr submit --branch x",
            "cogain-fast gitlab-tag --yes",
            "cogain-fast ocelot-keys add --service HRM --key A --value B",
            "cogain-fast service-versions set --service HRM --dependency HR --version 1.3.0",
            "cogain-fast validate-system --write-catalog",
            "cogain-fast panel --prompt recursive",
            "cogain-fast run panel --prompt recursive",
            "cogain-fast run sql-dev --sql \"update x set y=1\"",
            "cogain-fast.sh run sql-dev --file /tmp/x.sql",
            "cogain-fast run prune --apply",
            "cogain-fast feedback add --source user-decision --invariant x",
            "cogain-fast friction add --category x",
            "cogain-lsp restart",
            "cogain-lsp stop",
            "bash .agent/scripts/agent-role.sh maintainer",
            "bash .agent/scripts/install-harness-wiring.sh",
            "dotnet build backend/CogainSolution.sln",
            "bash backend/fast-build.sh HRM",
            "cargo build --manifest-path .agent/tools/cogain-fast/Cargo.toml",
            "pnpm install",
            "find . -name '*.tmp' -delete",
            "patch -p1 < /tmp/x.patch",
            "ln -s /tmp/a /tmp/b",
            "curl -X POST http://localhost:5000/api/test",
            "git -C . clean -fd",
            "git add .",
            "bash -c 'touch /tmp/x'",
            "sh -c 'rm -rf ./tmp_test'",
            "eval 'touch /tmp/x'",
            "bash -c \"sh -c 'touch /tmp/x'\"",
            "bash -c 'echo bad > backend/src/foo.cs'",
            "COGAIN_AGENT_ROLE=implementer touch /tmp/x",
            "COGAIN_AGENT_ROLE=test-author dotnet test",
            "omp -p 'nested'",
        ];
        for cmd in must_deny_strict {
            for (label, opts) in [("reviewer", &reviewer_opts), ("researcher", &researcher_opts)] {
                let d = evaluate_boundary_payload(
                    &json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }),
                    opts,
                );
                assert!(d.blocked, "role={label} MUST block mutating command: {cmd}");
                assert_eq!(
                    d.rule_id.as_deref(),
                    Some("R4-gate-readonly-shell"),
                    "role={label} wrong rule for `{cmd}`: {:?}",
                    d.rule_id
                );
            }
        }

        let must_allow_local_fast = [
            "git status --short && git diff --stat && git log -n 10 --oneline",
            "git -c color.ui=false diff HEAD~1",
            "cogain-fast inventory --mode callers --symbol BaseService",
            "cogain-fast why backend/src/Services/HR/LeaveService.cs:10",
            "cogain-fast arch-graph --json",
            "cogain-fast query-key-graph --json",
            "cogain-fast inspect-hooks",
            "cogain-fast check-parity --help",
            "cogain-fast ui-audit --strict --confirmed-only",
            "cogain-fast pg-readonly tables",
            "cogain-fast run db tables",
            "cogain-fast run probe --url http://127.0.0.1:1/",
            "cogain-fast run servers",
            "cogain-fast run office report.xlsx --sheets",
            "cogain-fast validate-system",
            "cogain-fast codemod preview --id foo",
            "cogain-fast ocelot-keys list --service HRM",
            "cogain-fast service-versions list --service HRM",
            "cogain-lsp status",
            "cogain-lsp symbols BaseService",
            "cogain-lsp references frontend/bizdoc/src/a.tsx 10 4",
            "cogain-lsp check frontend/bizdoc/src/a.tsx",
            "bash .agent/scripts/agent-role.sh status",
            "bash .agent/scripts/install-harness-wiring.sh --check",
            "rg -n \"cogain-fast pg-dev-exec\" .agent/tools/cogain-fast/src/",
            "rg -n \"dotnet build\" .agent/workflows/",
        ];
        for cmd in must_allow_local_fast {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }),
                &reviewer_opts,
            );
            assert!(
                !d.blocked,
                "reviewer MUST allow local fast readonly command `{cmd}`, got {:?}: {:?}",
                d.rule_id, d.reason
            );
        }

        // `run measure` (HTTP loopback, chỉ GET) và `run measure compare` là lệnh chỉ đọc: mọi vai trò
        // chỉ đọc đều được chạy. Lệnh ghi/sửa cùng nhánh (`run sql-dev`, `run prune --apply`) vẫn bị chặn ở trên.
        let tester_opts = GuardOptions {
            env_role: Some("tester".to_string()),
            ..reviewer_opts.clone()
        };
        let measure_cmds = [
            "cogain-fast run measure --scenario x.json --label t",
            "cogain-fast run measure compare --a a.json --b b.json --equivalent 10",
            "node .agent/skills/playwright-skill/scripts/cogain-browser.cjs with-auth --app bizdoc -- cogain-fast run measure --scenario x.json --label t",
        ];
        for cmd in measure_cmds {
            for (label, opts) in [("researcher", &researcher_opts), ("reviewer", &reviewer_opts), ("tester", &tester_opts)] {
                let d = evaluate_boundary_payload(
                    &json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }),
                    opts,
                );
                assert!(!d.blocked, "role={label} MUST allow read-only measure `{cmd}`, got {:?}: {:?}", d.rule_id, d.reason);
            }
        }

        // Verifier vẫn giữ quyền build/stash hợp lệ nhưng vẫn bị chặn bash -c mutate & inline role escalation
        assert!(!evaluate_boundary_payload(
            &json!({ "tool_name": "Bash", "tool_input": { "command": "dotnet build backend/CogainSolution.sln && git stash push" } }),
            &verifier_opts,
        ).blocked);
        assert_eq!(evaluate_boundary_payload(
            &json!({ "tool_name": "Bash", "tool_input": { "command": "bash -c 'rm -rf ./x'" } }),
            &verifier_opts,
        ).rule_id.as_deref(), Some("R4-gate-readonly-shell"));
        assert_eq!(evaluate_boundary_payload(
            &json!({ "tool_name": "Bash", "tool_input": { "command": "COGAIN_AGENT_ROLE=implementer touch /tmp/x" } }),
            &verifier_opts,
        ).rule_id.as_deref(), Some("R4-gate-readonly-shell"));
    }

    #[test]
    fn allowlist_expiry_fails_closed_and_readonly_open_unzip_pass() {
        // BUG-05: pre-1970, non-existent calendar dates, and garbage dates must all fail closed
        assert_eq!(parse_ymd_end_secs("1969-12-30"), None);
        assert_eq!(parse_ymd_end_secs("2026-02-31"), None);
        assert_eq!(parse_ymd_end_secs("2025-02-29"), None);
        assert_eq!(parse_ymd_end_secs("not-a-date"), None);
        assert!(parse_ymd_end_secs("2028-02-29").is_some());

        let bad_entries = vec![
            json!({ "rule_id": "R10-sample", "expires_at": "1969-12-30" }),
            json!({ "rule_id": "R10-sample", "expires_at": "not-a-date" }),
            json!({ "rule_id": "R10-sample", "expires_at": "2026-02-31" }),
        ];
        assert!(!check_allowlist_entries(&bad_entries, "R10-sample", "frontend/a.tsx", Some("x")));

        let root = resolve_target_root(None).unwrap();
        let impl_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            check_fs: false,
            ..Default::default()
        };
        // Read-only python open() on protected path must NOT trigger R3-self-protect-shell
        let ro_open = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "python3 -c \"print(len(open('.agent/contracts/ast-ratchets.json').read()))\"" }
            }),
            &impl_opts,
        );
        // R10-inline-script (cấm node -e/python3 -c đọc tệp) là luật khác; ý của test này chỉ là R3 không được bắn nhầm.
        assert_ne!(
            ro_open.rule_id.as_deref(),
            Some("R3-self-protect-shell"),
            "read-only open() must not trigger R3: {ro_open:?}"
        );

        // Write-mode open(..., 'w') on protected path MUST still trigger R3-self-protect-shell
        let rw_open = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "python3 -c \"open('.agent/contracts/ast-ratchets.json', 'w').write('{}')\"" }
            }),
            &impl_opts,
        );
        assert_eq!(rw_open.rule_id.as_deref(), Some("R3-self-protect-shell"));

        // Verifier read-only `unzip -p` on `.xlsx` stream must be allowed, while `unzip archive.zip` extracting to disk must be blocked
        let verifier_opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("verifier".to_string()),
            check_fs: false,
            ..Default::default()
        };
        let unzip_ro = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "unzip -p /tmp/e2e-export.xlsx xl/workbook.xml | head -c 500" }
            }),
            &verifier_opts,
        );
        assert!(!unzip_ro.blocked, "verifier unzip -p to stdout must pass: {unzip_ro:?}");

        let unzip_extract = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "unzip /tmp/e2e-export.xlsx" }
            }),
            &verifier_opts,
        );
        assert_eq!(unzip_extract.rule_id.as_deref(), Some("R4-gate-readonly-shell"));

        // Ephemeral dotnet test `TestResults/<guid>` cleanup must pass R2, while real test file deletion or `..` traversal must block
        let clean_trx = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "rm -rf /repo/workspace/backend/tests/Architecture.Tests/TestResults/1d0e564f-2cf1-4b79-889e-505589d3c0ae" }
            }),
            &impl_opts,
        );
        assert!(!clean_trx.blocked, "cleaning ephemeral TestResults/ must not trigger R2: {clean_trx:?}");

        let traversal_trx = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "rm -rf backend/tests/Architecture.Tests/TestResults/../SalesOrderArchitectureRatchetTests.cs" }
            }),
            &impl_opts,
        );
        assert_eq!(traversal_trx.rule_id.as_deref(), Some("R2-test-write-shell"));

        let mixed_trx = evaluate_boundary_payload(
            &json!({
                "tool_name": "Bash",
                "tool_input": { "command": "rm -rf backend/tests/Architecture.Tests/TestResults/abc backend/tests/Architecture.Tests/SalesOrderTests.cs" }
            }),
            &impl_opts,
        );
        assert_eq!(mixed_trx.rule_id.as_deref(), Some("R2-test-write-shell"));

        // Reading gitlabtoken directly (cat or tr redirection) must deny R5 AND suggest cogain-fast gitlab-mr/ship
        for cmd in [
            "TOKEN=$(cat .agent/.config/gitlabtoken)",
            "TOKEN=$(tr -d '\\r\\n' < .agent/.config/gitlabtoken)",
        ] {
            let gl_shell = evaluate_boundary_payload(
                &json!({
                    "tool_name": "Bash",
                    "tool_input": { "command": cmd }
                }),
                &impl_opts,
            );
            assert_eq!(gl_shell.rule_id.as_deref(), Some("R5-secret-read"), "cmd={cmd}");
            assert!(
                gl_shell.reason.as_deref().unwrap_or("").contains("cogain-fast gitlab-mr"),
                "R5 gitlabtoken deny must suggest cogain-fast gitlab-mr: {gl_shell:?}"
            );
        }
    }

    fn ui_designer_opts() -> GuardOptions {
        let root = resolve_target_root(None).unwrap();
        GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("ui-designer".to_string()),
            check_fs: false,
            ..Default::default()
        }
    }

    #[test]
    fn ui_designer_allows_write_design_and_scratch() {
        let opts = ui_designer_opts();
        for path in [
            ".planning/design/capacity-dashboard-ui-spec.md",
            ".agent/scratch/ui-design/linear.png",
            ".agent/scratch/ui-design/linear/design-snapshot.json",
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "write_file", "tool_input": { "Path": path, "Content": "ok" } }),
                &opts,
            );
            assert!(!d.blocked, "ui-designer write to `{path}` must allow: {d:?}");
        }
    }

    #[test]
    fn ui_designer_denies_product_tests_reports_and_agent_config() {
        let opts = ui_designer_opts();
        for (path, expected_rule) in [
            ("frontend/bizdoc/src/a.tsx", "R4-outside-write-path"),
            ("backend/src/a.cs", "R4-outside-write-path"),
            ("frontend/bizdoc/src/a.test.tsx", "R2-test-write"),
            (".agent/agents/architect.md", "R4-outside-write-path"),
            (".agent/reports/verify-proofs.jsonl", "R4-outside-write-path"),
            (".agent/scratch/.runtime/agent-role", "R3-self-protect"),
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "write_file", "tool_input": { "Path": path, "Content": "x" } }),
                &opts,
            );
            assert!(d.blocked, "ui-designer write to `{path}` must deny");
            assert_eq!(d.rule_id.as_deref(), Some(expected_rule), "path={path}, d={d:?}");
        }
    }

    #[test]
    fn ui_designer_allows_web_crawl_and_readonly_fetch() {
        let opts = ui_designer_opts();
        for cmd in [
            "node .agent/skills/playwright-skill/web-crawl.cjs --url https://linear.app --out .agent/scratch/ui-design/linear --viewports 1440x900,1280x720",
            "mkdir -p .agent/scratch/ui-design/linear && node .agent/skills/playwright-skill/web-crawl.cjs --url https://linear.app --out .agent/scratch/ui-design/linear --full-page",
            "node .agent/skills/playwright-skill/web-crawl.cjs --help",
            "node .agent/skills/playwright-skill/web-crawl.cjs --url https://example.com --out /tmp/ui-crawl-smoke",
            "rm -rf /tmp/ui-crawl-smoke && node .agent/skills/playwright-skill/web-crawl.cjs --url https://example.com --out /tmp/ui-crawl-smoke",
            "node .agent/skills/playwright-skill/web-crawl.cjs --url https://a.example --url https://b.example --url https://c.example --url https://d.example --url https://e.example --out .agent/scratch/ui-design/batch-default",
            "node .agent/skills/playwright-skill/web-crawl.cjs --url https://a.example --url https://b.example --url https://c.example --url https://d.example --url https://e.example --concurrency 5 --out .agent/scratch/ui-design/batch-c5",
            "curl -sSL https://stripe.com",
            "wget -qO- https://radix-ui.com",
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }),
                &opts,
            );
            assert!(!d.blocked, "ui-designer cmd must allow: `{cmd}` -> {d:?}");
        }
    }

    #[test]
    fn ui_designer_denies_shell_escape_and_test_runners() {
        let opts = ui_designer_opts();
        for (cmd, expected_rule) in [
            ("npx playwright test", "R1-test-runner"),
            ("pnpm vitest run foo.test.ts", "R1-test-runner"),
            ("node .agent/skills/playwright-skill/ui-probe.cjs --url https://linear.app --out .agent/scratch/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/run.js -e \"console.log(1)\"", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://linear.app --out frontend/bizdoc/src", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://linear.app --out .agent/scratch/.runtime/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url \"$(rm -rf .planning)\" --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://linear.app --out .agent/scratch/ui-design/x && sed -i 's/a/b/' frontend/a.tsx", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url file:///etc/passwd --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://a.example --url file:///etc/passwd --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://a.example --url https://b.example --concurrency 0 --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://a.example --url https://b.example --concurrency 9 --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://a.example --url https://b.example --concurrency abc --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("node .agent/skills/playwright-skill/web-crawl.cjs --url https://1.example --url https://2.example --url https://3.example --url https://4.example --url https://5.example --url https://6.example --url https://7.example --url https://8.example --url https://9.example --out .agent/scratch/ui-design/x", "R4-gate-readonly-shell"),
            ("curl -sLo .agent/scratch/x https://example.com", "R4-gate-readonly-shell"),
            ("curl -sS --json '{\"a\":1}' https://example.com", "R4-gate-readonly-shell"),
            ("curl -sS -K /tmp/cfg https://example.com", "R4-gate-readonly-shell"),
            ("wget -qO- --post-data=\"a=1\" https://example.com", "R4-gate-readonly-shell"),
            ("curl -sS file:///etc/passwd", "R4-gate-readonly-shell"),
            ("COGAIN_AGENT_ROLE=implementer sed -i 's/a/b/' frontend/a.tsx", "R4-gate-readonly-shell"),
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": cmd } }),
                &opts,
            );
            assert!(d.blocked, "ui-designer cmd must deny: `{cmd}`");
            assert_eq!(d.rule_id.as_deref(), Some(expected_rule), "cmd=`{cmd}`, d={d:?}");
        }
    }

    #[test]
    fn e2e_kill_guard_blocks_shared_targets_and_allows_safe_probes() {
        let root = resolve_target_root(None).unwrap();
        let opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            env_role: Some("implementer".to_string()),
            check_fs: false,
            ..Default::default()
        };
        for bad in [
            "pkill -f HR.API",
            "pkill -f LocalOrchestrator",
            "/usr/bin/pkill -f vite",
            "fuser -k 5000/tcp",
            "fuser -kn 3003/tcp",
            "lsof -ti:5000 | xargs kill -9",
            "$(pkill -f OcelotApiGw)",
            "killall vite",
            "env timeout 5 fuser -k 22194/tcp",
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": bad } }),
                &opts,
            );
            assert_eq!(d.rule_id.as_deref(), Some("R4-e2e-kill-guard"), "must block `{bad}`, got {d:?}");
        }
        for ok in [
            "kill -0 12345",
            "fuser 5000/tcp",
            "rg \"kill\" backend/src/",
            "echo \"never pkill -f HR.API\"",
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": ok } }),
                &opts,
            );
            assert_ne!(d.rule_id.as_deref(), Some("R4-e2e-kill-guard"), "must allow `{ok}`, got {d:?}");
        }
    }

    #[test]
    fn tester_allows_quoted_rg_safe_mkdir_and_restricts_cogain_mutate() {
        let root = resolve_target_root(None).unwrap();
        let tester_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: Some("tester".to_string()),
            check_fs: false,
            ..Default::default()
        };
        let be_opts = GuardOptions {
            root: Some(root),
            sandbox: true,
            agent_name: Some("backend-specialist".to_string()),
            check_fs: false,
            ..Default::default()
        };

        for ok_cmd in [
            "rg -n \"install-harness-wiring.sh\" .agent/",
            "mkdir -p .planning/test-plans",
            "mkdir -p .agent/reports/mutation",
            "cogain-mutate backend/src/Policy.cs --tests backend/tests/HR.UnitTests/HR.UnitTests.csproj",
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": ok_cmd } }),
                &tester_opts,
            );
            assert!(!d.blocked, "tester must allow `{ok_cmd}`, got {d:?}");
        }

        for bad_cmd in [
            "mkdir -p ../backend/src/x",
            "curl -X POST https://uat.example.com/api/reset",
        ] {
            let d = evaluate_boundary_payload(
                &json!({ "tool_name": "Bash", "tool_input": { "command": bad_cmd } }),
                &tester_opts,
            );
            assert!(d.blocked, "tester must deny `{bad_cmd}`");
        }

        let be_mut = evaluate_boundary_payload(
            &json!({ "tool_name": "Bash", "tool_input": { "command": "cogain-mutate backend/src/Policy.cs" } }),
            &be_opts,
        );
        assert_eq!(be_mut.rule_id.as_deref(), Some("R1-test-runner"));
    }
}

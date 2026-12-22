use crate::common::{
    lexically_normalize, resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
    EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use regex::Regex;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::env;
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const ROOT_FILES: &[&str] = &["AI_RULES.md", "AGENTS.md", "OPINION.md"];

const AGENT_SUBPATHS: &[&str] = &[
    "ARCHITECTURE.md",
    "agents",
    "contracts",
    "evals",
    "harness",
    "knowledge",
    "rules",
    "scripts",
    "skills",
    "specs",
    "tools",
    "workflows",
];

const EXCLUDED_SEGMENTS: &[&str] = &[
    ".config",
    "archive",
    "planning",
    "reports",
    "scratch",
    "artifacts",
    "task-manifests",
    "node_modules",
    "target",
    "__pycache__",
    ".DS_Store",
];

const EXCLUDED_EXACT_OR_PREFIX: &[&str] = &[
    ".agent/SKILLS.md",
    ".agent/scripts/pg-slowlog.sh",
    ".agent/skills/cogain-gitlab-mr",
    ".agent/tools/fastmut/bin",
    ".agent/tools/fastmut/obj",
    ".agent/tools/fastmut/runner/bin",
    ".agent/tools/fastmut/runner/obj",
    ".agent/workflows/create-mr.md",
    ".agent/workflows/create-tag.md",
    ".agent/skills/playwright-skill/drivers/cogain-auth-driver.cjs",
    ".agent/skills/playwright-skill/test-ux-metrics.mjs",
    ".agent/skills/playwright-skill/sub-skills/cogain-authenticated-e2e.md",
    ".agent/skills/playwright-skill/features",
    ".agent/skills/playwright-skill/package-lock.json",
];

const ALLOW_SETTINGS_DOMAIN: &str = concat!("settings", ".", "local");
const ALLOW_COGAIN_DOMAIN: &str = concat!("cogain", ".", "local");
const ALLOW_ENV_LOCAL_FILE: &str = concat!("env", ".", "local");

fn domain_leak_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\b[a-z0-9-]+(?:\.[a-z0-9-]+)*\.(?:",
            "local",
            "|",
            "internal",
            "|",
            "lan",
            ")"
        ))
        .unwrap()
    })
}

fn special_internal_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)(?:\b",
            "cg",
            "-dev",
            r"\b|\.",
            "cogain",
            "-e2e",
            r"\.",
            "env",
            ")"
        ))
        .unwrap()
    })
}

fn secret_leak_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"\b(?:",
            "glpat",
            r"-[A-Za-z0-9_-]{16,}|",
            "ghp",
            r"_[A-Za-z0-9]{20,}|",
            "github_pat",
            r"_[A-Za-z0-9_]{20,}|",
            "sk",
            r"-[A-Za-z0-9]{20,}|",
            "AKIA",
            r"[0-9A-Z]{16}",
            r")\b"
        ))
        .unwrap()
    })
}

fn local_user_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?:/(?:",
            "home",
            "|",
            "Users",
            r")/[A-Za-z0-9._-]+/|/",
            "mnt",
            r"/[a-zA-Z]/",
            "Users",
            r"/[A-Za-z0-9._-]+/)"
        ))
        .unwrap()
    })
}

fn text_ext_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\.(?:md|mjs|cjs|js|ts|tsx|json|yml|yaml|toml|sh|py|rs|lock|c|h|cs|csproj|txt|csv|tla|cfg)$")
            .unwrap()
    })
}

fn eval_case_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\.agent/evals/cases/[^/]+\.json$").unwrap())
}

fn workflow_readme_row_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\|\s*`([a-z0-9-]+)`\s*\|").unwrap())
}

struct Options {
    root: Option<String>,
    kit: Option<String>,
    check_only: bool,
    commit_message: Option<String>,
    push: bool,
    json: bool,
}

enum PendingOp {
    Symlink {
        dst: PathBuf,
        target: PathBuf,
        dst_exists: bool,
    },
    File {
        dst: PathBuf,
        out_buf: Vec<u8>,
        mode: u32,
        dst_exists: bool,
    },
}

enum BackupEntry {
    Missing {
        dst: PathBuf,
    },
    Symlink {
        dst: PathBuf,
        target: PathBuf,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    File {
        dst: PathBuf,
        buf: Vec<u8>,
        mode: u32,
    },
}

fn print_help() {
    println!(
        "Đồng bộ một chiều có màng lọc khử riêng tư từ dự án sang kho nguyentd-agent-kit.

Cách dùng:
  cogain-fast sync-kit [--check|--dry-run] [--kit <path>] [--root <dir>] [--commit \"<msg>\" [--push]] [--json] [-h|--help]

Tùy chọn:
  --check, --dry-run  Kiểm tra preflight và độ lệch giữa dự án với kit, không ghi đĩa
  --kit <path>        Đường dẫn kho nguyentd-agent-kit (mặc định: $NGUYENTD_AGENT_KIT_DIR hoặc ~/nguyentd-agent-kit)
  --root <dir>        Thư mục dự án nguồn (mặc định: git root hiện tại)
  --commit <msg>      Tự động git add & commit trên kho kit nếu có thay đổi
  --push              Đẩy commit lên origin main (yêu cầu đi kèm --commit)
  --json              Xuất đúng 1 JSON document ra stdout
  -h, --help          Hiển thị trợ giúp và thoát 0"
    );
}

fn parse_args(args: &[String]) -> Result<Option<Options>, (String, i32)> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(None);
    }
    let mut opts = Options {
        root: None,
        kit: None,
        check_only: false,
        commit_message: None,
        push: false,
        json: false,
    };

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--check" || arg == "--dry-run" {
            opts.check_only = true;
        } else if arg == "--push" {
            opts.push = true;
        } else if arg == "--json" {
            opts.json = true;
        } else if arg == "--kit" {
            if i + 1 >= args.len() {
                return Err(("Thiếu giá trị cho --kit.".to_string(), EXIT_INVALID_ARGS));
            }
            i += 1;
            opts.kit = Some(args[i].clone());
        } else if let Some(val) = arg.strip_prefix("--kit=") {
            if val.trim().is_empty() {
                return Err(("Thiếu giá trị cho --kit=.".to_string(), EXIT_INVALID_ARGS));
            }
            opts.kit = Some(val.to_string());
        } else if arg == "--root" || arg == "--project" {
            if i + 1 >= args.len() {
                return Err((format!("Thiếu giá trị cho {arg}."), EXIT_INVALID_ARGS));
            }
            i += 1;
            opts.root = Some(args[i].clone());
        } else if let Some(val) = arg
            .strip_prefix("--root=")
            .or_else(|| arg.strip_prefix("--project="))
        {
            if val.trim().is_empty() {
                return Err(("Thiếu giá trị cho --root=.".to_string(), EXIT_INVALID_ARGS));
            }
            opts.root = Some(val.to_string());
        } else if arg == "--commit" {
            if i + 1 >= args.len() {
                return Err(("Thiếu thông điệp cho --commit.".to_string(), EXIT_INVALID_ARGS));
            }
            i += 1;
            let trimmed = args[i].trim().to_string();
            if trimmed.is_empty() {
                return Err(("Thông điệp --commit không được rỗng.".to_string(), EXIT_INVALID_ARGS));
            }
            opts.commit_message = Some(trimmed);
        } else if let Some(val) = arg.strip_prefix("--commit=") {
            let trimmed = val.trim().to_string();
            if trimmed.is_empty() {
                return Err(("Thông điệp --commit không được rỗng.".to_string(), EXIT_INVALID_ARGS));
            }
            opts.commit_message = Some(trimmed);
        } else {
            return Err((
                format!(
                    "Tham số không hợp lệ: {arg}\nCách dùng: cogain-fast sync-kit [--check|--dry-run] [--kit <path>] [--root <dir>] [--commit \"<msg>\" [--push]] [--json]"
                ),
                EXIT_INVALID_ARGS,
            ));
        }
        i += 1;
    }

    if opts.push && opts.commit_message.is_none() {
        return Err((
            "Cờ --push yêu cầu đi kèm --commit \"<thông điệp>\" tường minh.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    if opts.check_only && (opts.commit_message.is_some() || opts.push) {
        return Err((
            "Không kết hợp --check với --commit hoặc --push.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }

    Ok(Some(opts))
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn resolve_kit_root(explicit_kit: Option<&str>) -> Result<PathBuf, (String, i32)> {
    let cwd = env::current_dir().map_err(|e| (e.to_string(), EXIT_FAIL))?;
    let raw_path = if let Some(raw) = explicit_kit {
        expand_tilde(raw)
    } else if let Ok(env_kit) = env::var("NGUYENTD_AGENT_KIT_DIR") {
        let trimmed = env_kit.trim();
        if !trimmed.is_empty() {
            expand_tilde(trimmed)
        } else {
            let home = env::var_os("HOME").ok_or_else(|| {
                ("Không xác định được thư mục HOME để tìm nguyentd-agent-kit.".to_string(), EXIT_FAIL)
            })?;
            PathBuf::from(home).join("nguyentd-agent-kit")
        }
    } else {
        let home = env::var_os("HOME").ok_or_else(|| {
            ("Không xác định được thư mục HOME để tìm nguyentd-agent-kit.".to_string(), EXIT_FAIL)
        })?;
        PathBuf::from(home).join("nguyentd-agent-kit")
    };

    let abs = if raw_path.is_absolute() {
        raw_path
    } else {
        cwd.join(raw_path)
    };
    Ok(lexically_normalize(&abs))
}

fn is_excluded_rel(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    for p in norm.split('/') {
        if EXCLUDED_SEGMENTS.contains(&p) || p.starts_with(".temp-") || p.ends_with(".pyc") {
            return true;
        }
    }
    EXCLUDED_EXACT_OR_PREFIX.iter().any(|prefix| {
        norm == *prefix
            || (norm.len() > prefix.len()
                && norm.starts_with(prefix)
                && norm.as_bytes()[prefix.len()] == b'/')
    })
}

fn collect_candidate_paths(project_root: &Path) -> Vec<String> {
    fn walk_dir(project_root: &Path, rel: &str, out: &mut Vec<String>) {
        if is_excluded_rel(rel) {
            return;
        }
        let full = project_root.join(rel);
        if !full.exists() {
            return;
        }
        let Ok(st) = fs::symlink_metadata(&full) else {
            return;
        };
        if st.file_type().is_symlink() {
            out.push(rel.to_string());
            return;
        }
        if st.file_type().is_dir() {
            let Ok(rd) = fs::read_dir(&full) else {
                return;
            };
            let mut entries: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            entries.sort();
            let norm_rel = rel.replace('\\', "/");
            for entry in entries {
                walk_dir(project_root, &format!("{norm_rel}/{entry}"), out);
            }
            return;
        }
        if st.file_type().is_file() {
            out.push(rel.to_string());
        }
    }

    let mut list = Vec::new();
    for rf in ROOT_FILES {
        if project_root.join(rf).exists() {
            list.push((*rf).to_string());
        }
    }
    for sub in AGENT_SUBPATHS {
        walk_dir(project_root, &format!(".agent/{sub}"), &mut list);
    }
    list
}

fn has_internal_domain(text: &str) -> bool {
    let bytes = text.as_bytes();
    for m in domain_leak_re().find_iter(text) {
        if let Some(&next) = bytes.get(m.end()) {
            if next.is_ascii_alphanumeric() || next == b'-' || next == b'_' {
                continue;
            }
        }
        let lower = m.as_str().to_ascii_lowercase();
        if lower == ALLOW_SETTINGS_DOMAIN
            || lower == ALLOW_COGAIN_DOMAIN
            || lower == ALLOW_ENV_LOCAL_FILE
        {
            continue;
        }
        return true;
    }
    false
}

fn has_internal_content(text: &str) -> bool {
    special_internal_re().is_match(text) || has_internal_domain(text)
}

fn extract_rs_strings_and_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    let push_slice = |out: &mut String, start: usize, end: usize| {
        if let Ok(s) = std::str::from_utf8(&bytes[start..end]) {
            out.push_str(s);
        }
    };

    while i < len {
        // Line comment: // ...
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            push_slice(&mut out, start, i);
            continue;
        }

        // Nested block comment: /* ... */
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_slice(&mut out, start, i);
            continue;
        }

        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let raw_prefix_end = if !prev_is_ident && bytes[i] == b'r' {
            Some(i + 1)
        } else if !prev_is_ident
            && matches!(bytes[i], b'b' | b'c')
            && bytes.get(i + 1) == Some(&b'r')
        {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = raw_prefix_end {
            let mut hashes = 0usize;
            while j < len && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                let start = i;
                j += 1;
                while j < len {
                    if bytes[j] == b'"' {
                        let mut k = 0usize;
                        while k < hashes && bytes.get(j + 1 + k) == Some(&b'#') {
                            k += 1;
                        }
                        if k == hashes {
                            j += 1 + hashes;
                            break;
                        }
                    }
                    j += 1;
                }
                push_slice(&mut out, start, j);
                i = j;
                continue;
            }
        }

        // Char literal that contains a quote: '"' or '\"' or '\''
        if bytes[i] == b'\'' {
            if bytes.get(i + 1) == Some(&b'\\') {
                let mut j = i + 2;
                while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'\'') {
                    out.push(' ');
                    i = j + 1;
                    continue;
                }
            } else if bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'\'') {
                out.push(' ');
                i += 3;
                continue;
            }
        }

        // Normal string literal: "..."
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_slice(&mut out, start, i);
            continue;
        }

        if bytes[i] == b'\n' {
            out.push('\n');
        } else if bytes[i] < 0x80 {
            out.push(' ');
        }
        i += 1;
    }

    out
}

fn domain_scan_view<'a>(text: &'a str, rel_path: &str) -> Cow<'a, str> {
    if rel_path.ends_with(".rs") {
        Cow::Owned(extract_rs_strings_and_comments(text))
    } else {
        Cow::Borrowed(text)
    }
}

fn has_internal_content_for_path(text: &str, rel_path: &str) -> bool {
    if special_internal_re().is_match(text) {
        return true;
    }
    let view = domain_scan_view(text, rel_path);
    has_internal_domain(&view)
}

fn posix_dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(idx) => &path[..idx],
        None => ".",
    }
}

fn posix_basename(path: &str) -> &str {
    match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    }
}

fn posix_split_norm(path: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts
}

fn posix_relative(from_dir: &str, to_path: &str) -> String {
    let from_parts = posix_split_norm(from_dir);
    let to_parts = posix_split_norm(to_path);
    let mut common = 0usize;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut out = Vec::new();
    for _ in common..from_parts.len() {
        out.push("..");
    }
    for seg in &to_parts[common..] {
        out.push(*seg);
    }
    out.join("/")
}

fn sanitize_text(raw_text: &str, rel_path: &str, project_root: &Path) -> String {
    let norm = rel_path.replace('\\', "/");
    let root_posix = project_root.to_string_lossy().replace('\\', "/");
    let root_trimmed = root_posix.trim_end_matches('/');
    let pattern = format!(
        r#"file://{}/([^)\s"'`#]+)(#[^)\s"'`]*)?"#,
        regex::escape(root_trimmed)
    );
    let from_dir = posix_dirname(&norm);
    let mut out = if let Ok(file_uri_re) = Regex::new(&pattern) {
        file_uri_re
            .replace_all(raw_text, |caps: &regex::Captures| {
                let target_rel = &caps[1];
                let hash = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                if norm.ends_with(".md") && !from_dir.is_empty() && from_dir != "." {
                    let rel_link = posix_relative(from_dir, target_rel);
                    let display = if rel_link.is_empty() {
                        posix_basename(target_rel).to_string()
                    } else {
                        rel_link
                    };
                    format!("{display}{hash}")
                } else {
                    format!("{target_rel}{hash}")
                }
            })
            .into_owned()
    } else {
        raw_text.to_string()
    };

    if eval_case_path_re().is_match(&norm) || norm == ".agent/evals/guard-fixtures.json" {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&out) {
            if let Some(cases_val) = parsed.get_mut("cases").and_then(|v| v.as_array_mut()) {
                let excluded_skills: HashSet<&str> = EXCLUDED_EXACT_OR_PREFIX
                    .iter()
                    .filter_map(|p| {
                        let rest = p.trim_end_matches('/').strip_prefix(".agent/skills/")?;
                        if !rest.is_empty() && !rest.contains('/') {
                            Some(rest)
                        } else {
                            None
                        }
                    })
                    .collect();
                cases_val.retain(|c| {
                    let has_excluded_skill = c
                        .get("skills")
                        .and_then(|v| v.as_array())
                        .is_some_and(|arr| {
                            arr.iter()
                                .filter_map(|s| s.as_str())
                                .any(|s| excluded_skills.contains(s))
                        });
                    if has_excluded_skill {
                        return false;
                    }
                    let serialized = serde_json::to_string(c).unwrap_or_default();
                    !has_internal_content(&serialized)
                });
                if let Ok(pretty) = serde_json::to_string_pretty(&parsed) {
                    out = format!("{pretty}\n");
                }
            }
        }
    } else if norm == ".agent/workflows/README.md" {
        let excluded_wf: HashSet<&str> = EXCLUDED_EXACT_OR_PREFIX
            .iter()
            .filter(|p| p.starts_with(".agent/workflows/") && p.ends_with(".md"))
            .filter_map(|p| posix_basename(p).strip_suffix(".md"))
            .collect();
        let row_re = workflow_readme_row_re();
        out = out
            .split('\n')
            .filter(|line| {
                if let Some(cap) = row_re.captures(line) {
                    if let Some(name) = cap.get(1) {
                        return !excluded_wf.contains(name.as_str());
                    }
                }
                true
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    out
}

fn scan_leaks(text: &str, rel_path: &str) -> Vec<String> {
    let mut findings = Vec::new();
    let secret_re = secret_leak_re();
    let local_re = local_user_path_re();
    let domain_view = domain_scan_view(text, rel_path);
    let mut domain_lines = domain_view.lines();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let domain_line = domain_lines.next().unwrap_or("");
        if secret_re.is_match(line) {
            findings.push(format!("{rel_path}:{line_no}: phát hiện mẫu khóa bí mật/token"));
        }
        if local_re.is_match(line) {
            findings.push(format!(
                "{rel_path}:{line_no}: {}",
                concat!("phát hiện đường dẫn máy cá nhân (/", "home/ hoặc /", "Users/)")
            ));
        }
        if special_internal_re().is_match(line) || has_internal_domain(domain_line) {
            findings.push(format!("{rel_path}:{line_no}: phát hiện tên miền/tài khoản nội bộ"));
        }
    }
    findings
}

fn symlink_escapes_kit(rel: &str, target: &Path) -> bool {
    let target_str = target.to_string_lossy().replace('\\', "/");
    if target.is_absolute() || target_str.starts_with('/') {
        return true;
    }
    let rel_parent = Path::new(rel).parent().unwrap_or_else(|| Path::new(""));
    let normalized = lexically_normalize(&rel_parent.join(target));
    matches!(normalized.components().next(), Some(Component::ParentDir))
}

fn ensure_safe_kit_target(dst_path: &Path, real_kit_root: &Path) -> Result<(), String> {
    let parent = dst_path
        .parent()
        .ok_or_else(|| format!("Đường dẫn đích không hợp lệ: {}", dst_path.display()))?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let real_parent = fs::canonicalize(parent).map_err(|e| e.to_string())?;
    if real_parent != real_kit_root && !real_parent.starts_with(real_kit_root) {
        return Err(format!(
            "Từ chối ghi xuyên symlink ra ngoài thư mục kit: {} -> {}",
            dst_path.display(),
            real_parent.display()
        ));
    }
    if let Ok(st) = fs::symlink_metadata(dst_path) {
        if st.file_type().is_symlink() {
            fs::remove_file(dst_path).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn push_dst_backup(dst: &Path, dst_exists: bool, backups: &mut Vec<BackupEntry>) {
    if !dst_exists {
        backups.push(BackupEntry::Missing {
            dst: dst.to_path_buf(),
        });
        return;
    }
    if let Ok(st) = fs::symlink_metadata(dst) {
        if st.file_type().is_symlink() {
            if let Ok(old_t) = fs::read_link(dst) {
                backups.push(BackupEntry::Symlink {
                    dst: dst.to_path_buf(),
                    target: old_t,
                });
            }
        } else if let Ok(old_b) = fs::read(dst) {
            backups.push(BackupEntry::File {
                dst: dst.to_path_buf(),
                buf: old_b,
                mode: st.permissions().mode(),
            });
        }
    }
}

fn rollback_all(backups: &[BackupEntry]) {
    for b in backups.iter().rev() {
        match b {
            BackupEntry::Missing { dst } => {
                let _ = fs::remove_file(dst);
            }
            BackupEntry::Symlink { dst, target } => {
                let _ = fs::remove_file(dst);
                if let Some(p) = dst.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let _ = symlink(target, dst);
            }
            BackupEntry::Move { from, to } => {
                if let Some(p) = from.parent() {
                    let _ = fs::create_dir_all(p);
                }
                let _ = fs::rename(to, from);
            }
            BackupEntry::File { dst, buf, mode } => {
                if let Some(p) = dst.parent() {
                    let _ = fs::create_dir_all(p);
                }
                if fs::write(dst, buf).is_ok() {
                    let _ = fs::set_permissions(dst, Permissions::from_mode(mode & 0o7777));
                }
            }
        }
    }
}

fn read_quarantined_skills(gov_path: &Path) -> Result<Vec<String>, String> {
    if !gov_path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(gov_path).map_err(|e| format!("Lỗi đọc {}: {e}", gov_path.display()))?;
    let gov: Value =
        serde_json::from_str(&raw).map_err(|e| format!("Lỗi parse {}: {e}", gov_path.display()))?;
    let mut names = Vec::new();
    if let Some(arr) = gov.get("quarantinedSkills").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                if !name.is_empty() && !name.contains('/') && !name.contains('\\') && name != "." && name != ".." {
                    names.push(name.to_string());
                }
            }
        }
    }
    Ok(names)
}

fn run_git_cmd(kit_root: &Path, args: &[&str], quiet: bool) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(kit_root).args(args);
    if quiet {
        let out = cmd.output().map_err(|e| format!("Không chạy được git: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !err.is_empty() { err } else { stdout };
            return Err(format!("git {} thất bại: {detail}", args.join(" ")));
        }
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("Không chạy được git: {e}"))?;
    if !status.success() {
        return Err(format!("git {} thất bại (exit {:?})", args.join(" "), status.code()));
    }
    Ok(String::new())
}

#[allow(clippy::too_many_arguments)]
fn emit_json_result(
    ok: bool,
    check_only: bool,
    project_root: &Path,
    kit_root: &Path,
    added: &[String],
    updated: &[String],
    quarantined_moved: &[String],
    stale_kit_files: &[String],
    skipped_internal: &[String],
    leak_errors: &[String],
    validation: Option<(usize, usize, &[String])>,
    committed: bool,
    pushed: bool,
    error: Option<&str>,
) {
    let total_changes =
        added.len() + updated.len() + quarantined_moved.len() + stale_kit_files.len();
    let val_json = match validation {
        Some((errs, warns, err_msgs)) => json!({
            "ran": true,
            "errors": errs,
            "warnings": warns,
            "errorMessages": err_msgs,
        }),
        None => json!(null),
    };
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "ok": ok,
        "mode": if check_only { "check" } else { "sync" },
        "projectRoot": project_root.display().to_string(),
        "kitRoot": kit_root.display().to_string(),
        "totalChanges": total_changes,
        "added": added,
        "updated": updated,
        "quarantinedMoved": quarantined_moved,
        "staleKitFiles": stale_kit_files,
        "skippedInternal": skipped_internal,
        "leakErrors": leak_errors,
        "validation": val_json,
        "committed": committed,
        "pushed": pushed,
        "error": error,
    });
    println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
}

pub fn run(args: &[String]) -> i32 {
    let opts = match parse_args(args) {
        Ok(Some(o)) => o,
        Ok(None) => {
            print_help();
            return EXIT_OK;
        }
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let project_root = match resolve_target_root(opts.root.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            if opts.json {
                let payload = json!({ "schema_version": SCHEMA_VERSION, "ok": false, "error": msg });
                println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
            } else {
                eprintln!("✖ {msg}");
            }
            return code;
        }
    };

    let kit_root = match resolve_kit_root(opts.kit.as_deref()) {
        Ok(k) => k,
        Err((msg, code)) => {
            if opts.json {
                let payload = json!({ "schema_version": SCHEMA_VERSION, "ok": false, "error": msg });
                println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
            } else {
                eprintln!("✖ {msg}");
            }
            return code;
        }
    };

    let fail_early = |msg: &str, code: i32| -> i32 {
        if opts.json {
            emit_json_result(
                false,
                opts.check_only,
                &project_root,
                &kit_root,
                &[],
                &[],
                &[],
                &[],
                &[],
                &[],
                None,
                false,
                false,
                Some(msg),
            );
        } else {
            eprintln!("✖ {msg}");
        }
        code
    };

    if !project_root
        .join(".agent")
        .join("tools")
        .join("cogain-fast")
        .join("Cargo.toml")
        .exists()
    {
        return fail_early(
            &format!("Không tìm thấy nguồn .agent hợp lệ tại: {}", project_root.display()),
            EXIT_FAIL,
        );
    }
    if !kit_root.join("bin").join("install.js").exists()
        || !kit_root.join("core").join(".agent-core").exists()
    {
        return fail_early(
            &format!("Không tìm thấy kho nguyentd-agent-kit hợp lệ tại: {}", kit_root.display()),
            EXIT_FAIL,
        );
    }

    let canon_project = fs::canonicalize(&project_root).unwrap_or_else(|_| project_root.clone());
    let canon_kit = fs::canonicalize(&kit_root).unwrap_or_else(|_| kit_root.clone());
    if canon_project == canon_kit {
        return fail_early("Thư mục dự án và thư mục kit không được trùng nhau.", EXIT_FAIL);
    }

    let candidates = collect_candidate_paths(&project_root);
    let mut added: Vec<String> = Vec::new();
    let mut updated: Vec<String> = Vec::new();
    let mut quarantined_moved: Vec<String> = Vec::new();
    let mut skipped_internal: Vec<String> = Vec::new();
    let mut leak_errors: Vec<String> = Vec::new();
    let mut pending_ops: Vec<PendingOp> = Vec::new();

    for rel in &candidates {
        let src = project_root.join(rel);
        let dst = kit_root.join(rel);
        let src_meta = match fs::symlink_metadata(&src) {
            Ok(m) => m,
            Err(e) => return fail_early(&format!("Lỗi đọc metadata {}: {e}", src.display()), EXIT_FAIL),
        };

        if src_meta.file_type().is_symlink() {
            let target = match fs::read_link(&src) {
                Ok(t) => t,
                Err(e) => return fail_early(&format!("Lỗi đọc symlink {}: {e}", src.display()), EXIT_FAIL),
            };
            let target_str = target.to_string_lossy().replace('\\', "/");
            if local_user_path_re().is_match(&target_str) || symlink_escapes_kit(rel, &target) {
                leak_errors.push(format!("{rel}: symlink không an toàn ({})", target.display()));
                continue;
            }
            let dst_meta = fs::symlink_metadata(&dst).ok();
            let dst_exists = dst_meta.is_some();
            let same_link = dst_meta.as_ref().is_some_and(|m| m.file_type().is_symlink())
                && fs::read_link(&dst).ok().as_ref() == Some(&target);
            if !same_link {
                if dst_exists {
                    updated.push(rel.clone());
                } else {
                    added.push(rel.clone());
                }
                pending_ops.push(PendingOp::Symlink {
                    dst,
                    target,
                    dst_exists,
                });
            }
            continue;
        }

        let raw_buf = match fs::read(&src) {
            Ok(b) => b,
            Err(e) => return fail_early(&format!("Lỗi đọc tệp {}: {e}", src.display()), EXIT_FAIL),
        };
        let mut out_buf = raw_buf;

        if text_ext_re().is_match(rel) {
            let raw_str = String::from_utf8_lossy(&out_buf);
            let sanitized = sanitize_text(&raw_str, rel, &project_root);
            if has_internal_content_for_path(&sanitized, rel) {
                if dst.exists() {
                    skipped_internal.push(rel.clone());
                    continue;
                }
                leak_errors.extend(scan_leaks(&sanitized, rel));
                continue;
            }
            let leaks = scan_leaks(&sanitized, rel);
            if !leaks.is_empty() {
                leak_errors.extend(leaks);
                continue;
            }
            out_buf = sanitized.into_bytes();
        }

        let dst_meta = fs::symlink_metadata(&dst).ok();
        let dst_exists = dst_meta.is_some();
        let is_same = dst_meta.as_ref().is_some_and(|m| m.file_type().is_file())
            && fs::read(&dst).ok().as_deref() == Some(out_buf.as_slice());
        if !is_same {
            if dst_exists {
                updated.push(rel.clone());
            } else {
                added.push(rel.clone());
            }
            pending_ops.push(PendingOp::File {
                dst,
                out_buf,
                mode: src_meta.permissions().mode(),
                dst_exists,
            });
        }
    }

    if !leak_errors.is_empty() {
        if opts.json {
            emit_json_result(
                false,
                opts.check_only,
                &project_root,
                &kit_root,
                &added,
                &updated,
                &quarantined_moved,
                &[],
                &skipped_internal,
                &leak_errors,
                None,
                false,
                false,
                Some("Phát hiện dữ liệu nhạy cảm hoặc đường dẫn cục bộ tại preflight."),
            );
        } else {
            eprintln!("✖ Chặn đồng bộ ngay tại preflight (chưa ghi tệp nào ra kit) do phát hiện dữ liệu nhạy cảm hoặc đường dẫn cục bộ:");
            for err in &leak_errors {
                eprintln!("  - {err}");
            }
        }
        return EXIT_POLICY_DENY;
    }

    let mut backups: Vec<BackupEntry> = Vec::new();
    let real_kit_root = canon_kit;

    if !opts.check_only {
        for op in pending_ops {
            match op {
                PendingOp::Symlink {
                    dst,
                    target,
                    dst_exists,
                } => {
                    push_dst_backup(&dst, dst_exists, &mut backups);
                    if let Err(e) = ensure_safe_kit_target(&dst, &real_kit_root)
                        .and_then(|_| symlink(&target, &dst).map_err(|e| e.to_string()))
                    {
                        rollback_all(&backups);
                        return fail_early(&e, EXIT_FAIL);
                    }
                }
                PendingOp::File {
                    dst,
                    out_buf,
                    mode,
                    dst_exists,
                } => {
                    push_dst_backup(&dst, dst_exists, &mut backups);
                    if let Err(e) = ensure_safe_kit_target(&dst, &real_kit_root).and_then(|_| {
                        fs::write(&dst, &out_buf).map_err(|e| e.to_string())?;
                        fs::set_permissions(&dst, Permissions::from_mode(mode & 0o7777))
                            .map_err(|e| e.to_string())
                    }) {
                        rollback_all(&backups);
                        return fail_early(&e, EXIT_FAIL);
                    }
                }
            }
        }
    }

    let gov_path = project_root
        .join(".agent")
        .join("knowledge")
        .join("skill-governance.json");
    let quarantined_skills = match read_quarantined_skills(&gov_path) {
        Ok(list) => list,
        Err(e) => {
            if !opts.check_only {
                rollback_all(&backups);
            }
            return fail_early(&e, EXIT_FAIL);
        }
    };
    let quarantined_skill_set: HashSet<&str> =
        quarantined_skills.iter().map(|s| s.as_str()).collect();
    let candidate_set: HashSet<String> = candidates
        .iter()
        .map(|p| p.replace('\\', "/"))
        .collect();
    let skipped_internal_set: HashSet<String> = skipped_internal
        .iter()
        .map(|p| p.replace('\\', "/"))
        .collect();

    let mut stale_kit_files: Vec<String> = Vec::new();
    fn walk_kit(
        kit_root: &Path,
        rel: &str,
        candidate_set: &HashSet<String>,
        skipped_internal_set: &HashSet<String>,
        quarantined_skill_set: &HashSet<&str>,
        stale_kit_files: &mut Vec<String>,
    ) {
        let norm = rel.replace('\\', "/");
        if is_excluded_rel(&norm) {
            return;
        }
        if norm.starts_with(".agent/skills/") {
            if let Some(skill_name) = norm.split('/').nth(2) {
                if quarantined_skill_set.contains(skill_name) {
                    return;
                }
            }
        }
        let full = kit_root.join(&norm);
        let Ok(st) = fs::symlink_metadata(&full) else {
            return;
        };
        if st.file_type().is_symlink() || st.file_type().is_file() {
            if !candidate_set.contains(&norm) && !skipped_internal_set.contains(&norm) {
                stale_kit_files.push(norm);
            }
            return;
        }
        if st.file_type().is_dir() {
            let Ok(rd) = fs::read_dir(&full) else {
                return;
            };
            let mut entries: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            entries.sort();
            for entry in entries {
                walk_kit(
                    kit_root,
                    &format!("{norm}/{entry}"),
                    candidate_set,
                    skipped_internal_set,
                    quarantined_skill_set,
                    stale_kit_files,
                );
            }
        }
    }

    for sub in AGENT_SUBPATHS {
        walk_kit(
            &kit_root,
            &format!(".agent/{sub}"),
            &candidate_set,
            &skipped_internal_set,
            &quarantined_skill_set,
            &mut stale_kit_files,
        );
    }

    if !opts.check_only && !stale_kit_files.is_empty() {
        let mut touched_parents: BTreeSet<PathBuf> = BTreeSet::new();
        for rel in &stale_kit_files {
            let full = kit_root.join(rel);
            let st = match fs::symlink_metadata(&full) {
                Ok(s) => s,
                Err(e) => {
                    rollback_all(&backups);
                    return fail_early(&format!("Lỗi đọc metadata {}: {e}", full.display()), EXIT_FAIL);
                }
            };
            if st.file_type().is_symlink() {
                if let Ok(old_t) = fs::read_link(&full) {
                    backups.push(BackupEntry::Symlink {
                        dst: full.clone(),
                        target: old_t,
                    });
                }
            } else if let Ok(old_b) = fs::read(&full) {
                backups.push(BackupEntry::File {
                    dst: full.clone(),
                    buf: old_b,
                    mode: st.permissions().mode(),
                });
            }
            if let Err(e) = fs::remove_file(&full) {
                rollback_all(&backups);
                return fail_early(&format!("Lỗi xóa tệp cũ {}: {e}", full.display()), EXIT_FAIL);
            }
            if let Some(p) = full.parent() {
                touched_parents.insert(p.to_path_buf());
            }
        }
        let subpath_roots: HashSet<PathBuf> = AGENT_SUBPATHS
            .iter()
            .map(|s| kit_root.join(".agent").join(s))
            .collect();
        let kit_agent_dir = kit_root.join(".agent");
        for start_dir in touched_parents {
            let mut cur = start_dir;
            while cur.starts_with(&kit_agent_dir)
                && !subpath_roots.contains(&cur)
                && cur.exists()
            {
                let is_empty = fs::read_dir(&cur)
                    .map(|mut rd| rd.next().is_none())
                    .unwrap_or(false);
                if is_empty {
                    if let Err(e) = fs::remove_dir(&cur) {
                        rollback_all(&backups);
                        return fail_early(
                            &format!("Lỗi xóa thư mục rỗng {}: {e}", cur.display()),
                            EXIT_FAIL,
                        );
                    }
                    if let Some(p) = cur.parent() {
                        cur = p.to_path_buf();
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
    }

    for skill_name in &quarantined_skills {
        let active_in_kit = kit_root.join(".agent").join("skills").join(skill_name);
        let quarantine_in_kit = kit_root
            .join(".agent")
            .join("quarantine")
            .join("skills")
            .join(skill_name);
        if fs::symlink_metadata(&active_in_kit).is_ok() {
            quarantined_moved.push(format!(
                ".agent/skills/{skill_name} -> .agent/quarantine/skills/{skill_name}"
            ));
            if !opts.check_only {
                let res = (|| -> Result<(), String> {
                    ensure_safe_kit_target(&quarantine_in_kit, &real_kit_root)?;
                    if let Ok(st) = fs::symlink_metadata(&quarantine_in_kit) {
                        if st.file_type().is_dir() {
                            fs::remove_dir_all(&quarantine_in_kit).map_err(|e| e.to_string())?;
                        } else {
                            fs::remove_file(&quarantine_in_kit).map_err(|e| e.to_string())?;
                        }
                    }
                    fs::rename(&active_in_kit, &quarantine_in_kit).map_err(|e| e.to_string())?;
                    Ok(())
                })();
                if let Err(e) = res {
                    rollback_all(&backups);
                    return fail_early(&e, EXIT_FAIL);
                }
                backups.push(BackupEntry::Move {
                    from: active_in_kit,
                    to: quarantine_in_kit,
                });
            }
        }
    }

    let total_changes =
        added.len() + updated.len() + quarantined_moved.len() + stale_kit_files.len();

    if !opts.json {
        println!(
            "=== Đồng bộ Agent Kit ({}) ===",
            if opts.check_only {
                "KIỂM TRA TRƯỚC"
            } else {
                "GHI THẬT"
            }
        );
        println!("Nguồn : {}", project_root.display());
        println!("Đích  : {}", kit_root.display());
        println!(
            "Mới: {} | Cập nhật: {} | Cách ly skill: {} | Gỡ tệp cũ: {} | Bỏ qua nội bộ: {}",
            added.len(),
            updated.len(),
            quarantined_moved.len(),
            stale_kit_files.len(),
            skipped_internal.len()
        );
        for f in &added {
            println!("  [+] {f}");
        }
        for f in &updated {
            println!("  [~] {f}");
        }
        for f in &quarantined_moved {
            println!("  [quarantine] {f}");
        }
        for f in &stale_kit_files {
            println!("  [-] {f}");
        }
        for f in &skipped_internal {
            println!("  [skip-internal] {f} (giữ bản trung lập trên kit)");
        }
    }

    if opts.check_only {
        let ok = total_changes == 0;
        if opts.json {
            emit_json_result(
                ok,
                true,
                &project_root,
                &kit_root,
                &added,
                &updated,
                &quarantined_moved,
                &stale_kit_files,
                &skipped_internal,
                &leak_errors,
                None,
                false,
                false,
                if ok {
                    None
                } else {
                    Some("Kho kit đang lệch so với bản dự án.")
                },
            );
        } else if !ok {
            println!("-> Kho kit đang lệch so với bản dự án. Chạy lại không kèm --check để đồng bộ.");
        } else {
            println!("-> Kho kit đã đồng bộ 100%.");
        }
        return if ok { EXIT_OK } else { EXIT_FAIL };
    }

    if !opts.json {
        println!("\n=== Chạy kiểm định trên kho kit ===");
    }
    let (val_errors, val_warnings, val_err_msgs, _val_warn_msgs) =
        crate::validate_system::validate_repo(&kit_root, false, false);
    if val_errors > 0 || !val_err_msgs.is_empty() {
        rollback_all(&backups);
        if opts.json {
            emit_json_result(
                false,
                false,
                &project_root,
                &kit_root,
                &added,
                &updated,
                &quarantined_moved,
                &stale_kit_files,
                &skipped_internal,
                &leak_errors,
                Some((val_errors, val_warnings, &val_err_msgs)),
                false,
                false,
                Some("Kiểm định kit thất bại; đã hoàn tác các tệp vừa ghi."),
            );
        } else {
            eprintln!("✖ Kiểm định kit thất bại ({val_errors} lỗi); đang hoàn tác các tệp vừa ghi...");
            for err in &val_err_msgs {
                eprintln!("  - {err}");
            }
        }
        return EXIT_FAIL;
    }

    let mut committed = false;
    let mut pushed = false;

    if let Some(commit_msg) = opts.commit_message.as_deref() {
        let status = match run_git_cmd(&kit_root, &["status", "--porcelain"], true) {
            Ok(s) => s,
            Err(e) => return fail_early(&e, EXIT_FAIL),
        };
        if status.trim().is_empty() {
            if !opts.json {
                println!("Không có thay đổi mới trên kho kit để commit.");
            }
        } else {
            let mut add_args: Vec<&str> = vec!["add", "-A", "--", ".agent"];
            for rf in ROOT_FILES {
                if kit_root.join(rf).exists() {
                    add_args.push(rf);
                }
            }
            if let Err(e) = run_git_cmd(&kit_root, &add_args, opts.json) {
                return fail_early(&e, EXIT_FAIL);
            }
            let has_staged = Command::new("git")
                .arg("-C")
                .arg(&kit_root)
                .args(["diff", "--cached", "--quiet"])
                .status()
                .map(|s| !s.success())
                .unwrap_or(true);
            if !has_staged {
                if !opts.json {
                    println!("Không có thay đổi mới trong phạm vi đồng bộ để commit.");
                }
            } else {
                if let Err(e) = run_git_cmd(&kit_root, &["commit", "-m", commit_msg], opts.json) {
                    return fail_early(&e, EXIT_FAIL);
                }
                committed = true;
                if opts.push {
                    if let Err(e) = run_git_cmd(&kit_root, &["push", "origin", "main"], opts.json) {
                        return fail_early(&e, EXIT_FAIL);
                    }
                    pushed = true;
                }
            }
        }
    }

    if opts.json {
        emit_json_result(
            true,
            false,
            &project_root,
            &kit_root,
            &added,
            &updated,
            &quarantined_moved,
            &stale_kit_files,
            &skipped_internal,
            &leak_errors,
            Some((val_errors, val_warnings, &val_err_msgs)),
            committed,
            pushed,
            None,
        );
    }

    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rewrites_file_uris_to_relative_in_md() {
        let root = Path::new("/tmp/sample-proj");
        let raw = "Xem [rule](file:///tmp/sample-proj/.agent/skills/foo/SKILL.md#L10)";
        let out = sanitize_text(raw, ".agent/rules/bar.md", root);
        assert_eq!(out, "Xem [rule](../skills/foo/SKILL.md#L10)");
    }

    #[test]
    fn internal_content_allows_settings_and_cogain_only() {
        let ok1 = concat!("use ", "settings", ".", "local", " and ", "cogain", ".", "local");
        assert!(!has_internal_content(ok1));

        let bad1 = concat!("host ", "gitlab", ".", "local", " port");
        assert!(has_internal_content(bad1));

        let bad2 = concat!("api", ".", "internal");
        assert!(has_internal_content(bad2));

        let bad3 = concat!("printer", ".", "lan");
        assert!(has_internal_content(bad3));

        let bad4 = concat!("foo.", "settings", ".", "local");
        assert!(has_internal_content(bad4));

        let ok2 = concat!("host", ".", "local", "host");
        assert!(!has_internal_content(ok2));

        let ok3 = concat!("listener.", "local", "_addr()");
        assert!(!has_internal_content(ok3));
    }

    #[test]
    fn scan_leaks_catches_paths_secrets_and_internal() {
        let sample = format!(
            "{}\n{}\n",
            concat!("/", "home/", "alice/repo"),
            concat!("glpat", "-ABCDEFGHIJKLMNOP1234")
        );
        let findings = scan_leaks(&sample, ".agent/rules/x.md");
        assert_eq!(findings.len(), 2);
    }

    #[test]
    fn scan_leaks_ignores_rust_field_access_but_catches_strings_and_comments() {
        let clean_rs = concat!(
            "fn demo(specifier: &Spec, s: &Spec) -> &str {\n",
            "    let _q = '\"';\n",
            "    let _a = &specifier.", "local", ";\n",
            "    let _b = &s.", "local", ";\n",
            "    specifier.", "local", ".name.as_str()\n",
            "}\n"
        );
        assert!(!has_internal_content_for_path(clean_rs, ".agent/tools/cogain-fast/src/i18n_locale.rs"));
        assert!(scan_leaks(clean_rs, ".agent/tools/cogain-fast/src/i18n_locale.rs").is_empty());

        let leaky_rs = concat!(
            "fn demo() {\n",
            "    let _u = \"https://gitlab.", "local", "/api\";\n",
            "    let _r = r#\"api.", "internal", "\"#;\n",
            "    // host printer.", "lan", "\n",
            "    /* corp.", "internal", " */\n",
            "}\n"
        );
        assert!(has_internal_content_for_path(leaky_rs, ".agent/tools/cogain-fast/src/demo.rs"));
        let findings = scan_leaks(leaky_rs, ".agent/tools/cogain-fast/src/demo.rs");
        assert_eq!(findings.len(), 4);
        assert!(findings[0].contains(":2:"));
        assert!(findings[1].contains(":3:"));
        assert!(findings[2].contains(":4:"));
        assert!(findings[3].contains(":5:"));
    }

    #[test]
    fn fastmut_exclusions_and_csharp_text_ext() {
        assert!(is_excluded_rel(".agent/scripts/pg-slowlog.sh"));
        assert!(is_excluded_rel(".agent/tools/fastmut/bin/Release/fastmut.dll"));
        assert!(is_excluded_rel(".agent/tools/fastmut/obj/fastmut.csproj.nuget.dgspec.json"));
        assert!(is_excluded_rel(".agent/tools/fastmut/runner/bin/Release/net8.0/Runner.dll"));
        assert!(is_excluded_rel(".agent/tools/fastmut/runner/obj/Runner.csproj.nuget.dgspec.json"));
        assert!(!is_excluded_rel(".agent/tools/fastmut/Program.cs"));
        assert!(is_excluded_rel(".agent/skills/playwright-skill/test-ux-metrics.mjs"));
        assert!(text_ext_re().is_match(".agent/tools/fastmut/Program.cs"));
        assert!(text_ext_re().is_match(".agent/tools/fastmut/fastmut.csproj"));
    }
}

//! `cogain-fast security-scan`: quét bảo mật tất định, chạy local (không mạng, không DB).
//!
//! Luật nằm ở `.agent/contracts/security-rules.json`, ngưỡng ở `security-baseline.json`.
//! Đầu ra tuyệt đối không in giá trị secret: chỉ `path:line`, mã luật và `***(len N)`.
//! Baseline chỉ lưu fingerprint và trọng số; chỉ được thu hẹp, không được nới.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};

use crate::common::{
    atomic_write_bytes, now_iso_utc, resolve_target_root, sha256_hex, to_posix_rel, EXIT_FAIL,
    EXIT_INVALID_ARGS, EXIT_OK,
};

const EXIT_NEW: i32 = EXIT_FAIL;
const EXIT_RUN_ERROR: i32 = 2;
const RULES_PATH: &str = ".agent/contracts/security-rules.json";
const BASELINE_PATH: &str = ".agent/contracts/security-baseline.json";
const REPORT_PATH: &str = ".agent/reports/security-scan.json";
const FILTER_PATH: &str = "backend/src/BuildingBlocks/Contracts/Filters/EntityPermissionActionFilter.cs";
const SKIP_DIRS: [&str; 5] = ["bin", "obj", "node_modules", "dist", ".git"];
const MAX_SCAN_BYTES: u64 = 2_000_000;
const CATEGORIES: [&str; 4] = ["rules", "authz", "secrets", "deps"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Line,
    Count,
    Missing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Level {
    Error,
    Warn,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    New,
    Known,
    Warn,
    Blocked,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::New => "new",
            Status::Known => "known",
            Status::Warn => "warn",
            Status::Blocked => "blocked",
        }
    }
}

/// Một phát hiện. `weight` cộng dồn theo `fp`; so với baseline để ra trạng thái.
#[derive(Clone)]
struct Finding {
    category: &'static str,
    rule: String,
    owasp: String,
    level: Level,
    path: String,
    line: usize,
    fp: String,
    weight: u64,
    message: String,
    /// Phát hiện chặn (AUTHZ-VIEW): luôn thoát 1, không bao giờ chốt vào baseline.
    blocking: bool,
}

struct Rule {
    id: String,
    owasp: String,
    globs: GlobSet,
    mode: Mode,
    pattern: Regex,
    require: Option<Regex>,
    unless: Option<Regex>,
    /// Bỏ qua dòng comment `//` và khối `/* */` trong tệp mã C#/TS/JS (mặc định bật).
    skip_comments: bool,
    level: Level,
    message: String,
}

impl Rule {
    fn finding(&self, rel: &str, line: usize, fp: String, weight: u64) -> Finding {
        Finding {
            category: "rules",
            rule: self.id.clone(),
            owasp: self.owasp.clone(),
            level: self.level,
            path: rel.to_string(),
            line,
            fp,
            weight,
            message: self.message.clone(),
            blocking: false,
        }
    }
}

type Sections = BTreeMap<String, BTreeMap<String, u64>>;

#[derive(Default)]
struct Opts {
    rules: bool,
    authz: bool,
    secrets: bool,
    deps: bool,
    json: bool,
    update: bool,
    since: Option<String>,
    timeout: u64,
    root: Option<String>,
}

fn print_help() {
    println!(
        "cogain-fast security-scan - Quét bảo mật tất định (luật tĩnh, phân quyền, secret, phụ thuộc)

Cách dùng: cogain-fast security-scan [--rules] [--authz] [--secrets] [--deps] [--json]
           [--update-baseline] [--since <commit>] [--timeout-secs N] [--root <path>]

Mặc định (không có cờ lớp): --rules --authz --secrets. --deps chạy riêng vì chậm (~45 s).
--update-baseline: lần đầu chốt baseline; sau đó chỉ cho phép thu hẹp, từ chối nếu có phát hiện MỚI.
--since <commit>: chỉ quét tệp đổi so với commit (không áp dụng cho authz và deps).
Mã thoát: 0 sạch hoặc chỉ đã biết, 1 có phát hiện MỚI, 2 lỗi chạy, 4 tham số sai.
Báo cáo JSON: .agent/reports/security-scan.json (không chứa giá trị secret)."
    );
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts { timeout: 300, ..Default::default() };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--rules" => o.rules = true,
            "--authz" => o.authz = true,
            "--secrets" => o.secrets = true,
            "--deps" => o.deps = true,
            "--json" => o.json = true,
            "--update-baseline" => o.update = true,
            "--since" => o.since = Some(it.next().ok_or("--since cần mã commit")?.clone()),
            "--timeout-secs" => {
                o.timeout = it
                    .next()
                    .ok_or("--timeout-secs cần số giây")?
                    .parse::<u64>()
                    .map_err(|_| "--timeout-secs phải là số nguyên".to_string())?;
            }
            "--root" => o.root = Some(it.next().ok_or("--root cần đường dẫn")?.clone()),
            other => return Err(format!("tham số không hợp lệ: {other}")),
        }
    }
    if !(o.rules || o.authz || o.secrets || o.deps) {
        o.rules = true;
        o.authz = true;
        o.secrets = true;
    }
    if o.update && o.since.is_some() {
        return Err("--update-baseline không được đi cùng --since".into());
    }
    Ok(o)
}

fn is_selected(o: &Opts, cat: &str) -> bool {
    match cat {
        "rules" => o.rules,
        "authz" => o.authz,
        "secrets" => o.secrets,
        _ => o.deps,
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn read_json(p: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(p).map_err(|e| format!("không đọc được: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("JSON không hợp lệ: {e}"))
}

fn compile_opt(r: &Value, key: &str, id: &str) -> Result<Option<Regex>, String> {
    str_of(r, key)
        .map(|p| Regex::new(p).map_err(|e| format!("{id}: {key} không biên dịch được: {e}")))
        .transpose()
}

fn parse_rules(doc: &Value) -> Result<Vec<Rule>, String> {
    if doc.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("version phải là 1".into());
    }
    let arr = doc.get("rules").and_then(Value::as_array).ok_or("thiếu mảng rules[]")?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for r in arr {
        let id = str_of(r, "id").ok_or("rule thiếu id")?;
        if !seen.insert(id) {
            return Err(format!("{id}: trùng id"));
        }
        let mut gb = GlobSetBuilder::new();
        for g in r.get("globs").and_then(Value::as_array).into_iter().flatten() {
            let g = g.as_str().ok_or_else(|| format!("{id}: glob phải là chuỗi"))?;
            gb.add(Glob::new(g).map_err(|e| format!("{id}: glob '{g}': {e}"))?);
        }
        let globs = gb.build().map_err(|e| format!("{id}: {e}"))?;
        let mode = match str_of(r, "mode") {
            Some("line") => Mode::Line,
            Some("count") => Mode::Count,
            Some("missing") => Mode::Missing,
            _ => return Err(format!("{id}: mode phải là line|count|missing")),
        };
        let level = match str_of(r, "level") {
            Some("error") => Level::Error,
            Some("warn") => Level::Warn,
            _ => return Err(format!("{id}: level phải là error|warn")),
        };
        let pattern = compile_opt(r, "pattern", id)?.ok_or_else(|| format!("{id}: thiếu pattern"))?;
        out.push(Rule {
            id: id.to_string(),
            owasp: str_of(r, "owasp").unwrap_or("").to_string(),
            globs,
            mode,
            pattern,
            require: compile_opt(r, "require", id)?,
            unless: compile_opt(r, "unless", id)?,
            level,
            message: str_of(r, "message").unwrap_or("").to_string(),
            skip_comments: r.get("skip_comments").and_then(Value::as_bool).unwrap_or(true),
        });
    }
    Ok(out)
}

fn load_rules(root: &Path) -> Result<Vec<Rule>, String> {
    parse_rules(&read_json(&root.join(RULES_PATH))?)
}

fn parse_baseline(doc: &Value) -> Result<Sections, String> {
    if doc.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("version phải là 1".into());
    }
    let secs = doc.get("sections").and_then(Value::as_object).ok_or("thiếu sections")?;
    let mut out = Sections::new();
    for (cat, entries) in secs {
        let m = entries.as_object().ok_or_else(|| format!("section {cat} phải là object"))?;
        let mut sec = BTreeMap::new();
        for (fp, w) in m {
            let w = w.as_u64().ok_or_else(|| format!("{cat}: trọng số của {fp} phải là số nguyên ≥ 0"))?;
            sec.insert(fp.clone(), w);
        }
        out.insert(cat.clone(), sec);
    }
    Ok(out)
}

/// Baseline chưa tồn tại được coi là rỗng; lần `--update-baseline` đầu sẽ tạo tệp.
fn load_baseline(root: &Path) -> Result<Sections, String> {
    let p = root.join(BASELINE_PATH);
    if !p.exists() {
        return Ok(Sections::new());
    }
    parse_baseline(&read_json(&p)?)
}

/// Kiểm `security-rules.json` và `security-baseline.json` cho validate-system (id duy nhất, regex/glob biên dịch được).
pub fn validate_contract_files(root: &Path) -> Vec<String> {
    let mut errs = Vec::new();
    if let Err(e) = load_rules(root) {
        errs.push(format!("{RULES_PATH}: {e}"));
    }
    if !root.join(BASELINE_PATH).exists() {
        errs.push(format!("{BASELINE_PATH}: thiếu baseline (chạy security-scan --update-baseline)"));
    } else if let Err(e) = load_baseline(root) {
        errs.push(format!("{BASELINE_PATH}: {e}"));
    }
    errs
}

fn walk_rel(root: &Path, sub: &str) -> Vec<(PathBuf, String)> {
    let base = root.join(sub);
    if !base.is_dir() {
        return Vec::new();
    }
    WalkBuilder::new(&base)
        .hidden(false)
        .filter_entry(|e| e.file_name().to_str().is_none_or(|n| !SKIP_DIRS.contains(&n)))
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| {
            let abs = e.into_path();
            let rel = to_posix_rel(root, &abs);
            (abs, rel)
        })
        .collect()
}

fn in_scope(since: Option<&HashSet<String>>, rel: &str) -> bool {
    since.is_none_or(|s| s.contains(rel))
}

/// Tệp mã có cú pháp comment `//` và `/* */` (C#, TS/JS).
fn is_code_file(rel: &str) -> bool {
    matches!(Path::new(rel).extension().and_then(|e| e.to_str()), Some("cs" | "ts" | "tsx" | "js" | "jsx"))
}

/// Các dòng (số dòng, nội dung) cần quét. Khi `skip_comments`, bỏ dòng `//` và khối `/* */` (xấp xỉ, không phân tích cú pháp).
fn code_lines(text: &str, skip_comments: bool) -> Vec<(usize, &str)> {
    let mut in_block = false;
    text.lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            if !skip_comments {
                return Some((idx + 1, line));
            }
            let t = line.trim_start();
            if in_block {
                in_block = !t.contains("*/");
                return None;
            }
            if t.starts_with("//") {
                return None;
            }
            if t.starts_with("/*") {
                in_block = !t.contains("*/");
                return None;
            }
            Some((idx + 1, line))
        })
        .collect()
}

fn scan_text_rules(rules: &[Rule], rel: &str, text: &str, out: &mut Vec<Finding>) {
    let code = is_code_file(rel);
    for rule in rules.iter().filter(|r| r.globs.is_match(rel)) {
        if rule.require.as_ref().is_some_and(|re| !re.is_match(text)) {
            continue;
        }
        if rule.unless.as_ref().is_some_and(|re| re.is_match(text)) {
            continue;
        }
        let lines = code_lines(text, code && rule.skip_comments);
        match rule.mode {
            Mode::Line => {
                for &(lineno, line) in &lines {
                    if rule.pattern.is_match(line) {
                        let fp = format!("{}|{rel}|{}", rule.id, &sha256_hex(line.trim().as_bytes())[..16]);
                        out.push(rule.finding(rel, lineno, fp, 1));
                    }
                }
            }
            Mode::Count => {
                let mut n = 0u64;
                let mut first = 0usize;
                for &(lineno, line) in &lines {
                    if rule.pattern.is_match(line) {
                        if n == 0 {
                            first = lineno;
                        }
                        n += 1;
                    }
                }
                if n > 0 {
                    out.push(rule.finding(rel, first, format!("{}|{rel}", rule.id), n));
                }
            }
            Mode::Missing => {
                if let Some(&(lineno, _)) = lines.iter().find(|(_, l)| rule.pattern.is_match(l)) {
                    out.push(rule.finding(rel, lineno, format!("{}|{rel}", rule.id), 1));
                }
            }
        }
    }
}

fn scan_rules(root: &Path, rules: &[Rule], since: Option<&HashSet<String>>) -> Vec<Finding> {
    let files: Vec<(PathBuf, String)> = ["backend", "frontend"]
        .iter()
        .flat_map(|sub| walk_rel(root, sub))
        .filter(|(_, rel)| in_scope(since, rel))
        .collect();
    files
        .par_iter()
        .flat_map_iter(|(abs, rel)| {
            let mut out = Vec::new();
            if !rules.iter().any(|r| r.globs.is_match(rel.as_str())) {
                return out;
            }
            let small = std::fs::metadata(abs).is_ok_and(|m| m.len() <= MAX_SCAN_BYTES);
            if let (true, Ok(text)) = (small, std::fs::read_to_string(abs)) {
                scan_text_rules(rules, rel, &text, &mut out);
            }
            out
        })
        .collect()
}

fn scan_authz(root: &Path) -> Vec<Finding> {
    let mut out = Vec::new();
    let view_re = Regex::new(r"\bView\b").expect("regex cố định");
    match std::fs::read_to_string(root.join(FILTER_PATH)) {
        Ok(text) => {
            for (idx, line) in text.lines().enumerate() {
                if line.trim_start().starts_with("//") && view_re.is_match(line) {
                    out.push(Finding {
                        category: "authz",
                        rule: "AUTHZ-VIEW".into(),
                        owasp: "A01".into(),
                        level: Level::Error,
                        path: FILTER_PATH.into(),
                        line: idx + 1,
                        fp: format!("authz|view-comment|{}", &sha256_hex(line.trim().as_bytes())[..16]),
                        weight: 1,
                        message: "Actions.View bị comment trong EntityPermissionActionFilter: đường đọc mất kiểm quyền (I1)".into(),
                        blocking: true,
                    });
                }
            }
        }
        Err(e) => out.push(Finding {
            category: "authz",
            rule: "AUTHZ-VIEW".into(),
            owasp: "A01".into(),
            level: Level::Error,
            path: FILTER_PATH.into(),
            line: 0,
            fp: "authz|anchor-missing".into(),
            weight: 1,
            message: format!("không đọc được EntityPermissionActionFilter ({e}): không kiểm được I1"),
            blocking: true,
        }),
    }

    let base_re = Regex::new(r":\s*BaseController<").expect("regex cố định");
    let hook_re = Regex::new(r"override\s+.*(?:AfterGetByIdAsync|BeforeGetById\w*)").expect("regex cố định");
    let files = walk_rel(root, "backend/src");
    let found: Vec<Finding> = files
        .par_iter()
        .filter(|(abs, _)| abs.extension().is_some_and(|e| e == "cs"))
        .flat_map_iter(|(abs, rel)| {
            let mut v = Vec::new();
            let Ok(text) = std::fs::read_to_string(abs) else {
                return v;
            };
            if base_re.is_match(&text) && !text.contains("[HasPermission(") && !text.contains("[Authorize(Policy") {
                v.push(Finding {
                    category: "authz",
                    rule: "AUTHZ-CTRL".into(),
                    owasp: "A01".into(),
                    level: Level::Warn,
                    path: rel.clone(),
                    line: 0,
                    fp: format!("authz|unprotected-controller|{rel}"),
                    weight: 1,
                    blocking: false,
                    message: "controller kế thừa BaseController không có [HasPermission] hay [Authorize(Policy]: kiểm đường đọc (cảnh báo; thường là triệu chứng của AUTHZ-VIEW khi filter bị comment)".into(),
                });
            }
            if hook_re.is_match(&text) && !text.contains("GetByIds") {
                v.push(Finding {
                    category: "authz",
                    rule: "AUTHZ-HOOK".into(),
                    owasp: "A01".into(),
                    level: Level::Warn,
                    path: rel.clone(),
                    line: 0,
                    fp: format!("authz|hook-no-getbyids|{rel}"),
                    weight: 1,
                    blocking: false,
                    message: "hook quyền theo bản ghi nhưng thiếu override GetByIds (mẫu SD-01)".into(),
                });
            }
            v
        })
        .collect();
    out.extend(found);
    out
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("không chạy được git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {} thất bại", args.join(" ")));
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

fn changed_files(root: &Path, commit: &str) -> Result<HashSet<String>, String> {
    let diff = git(root, &["diff", "--name-only", commit])?;
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard"])?;
    Ok(diff
        .lines()
        .chain(untracked.lines())
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

fn is_placeholder(v: &str) -> bool {
    v.is_empty() || v.contains("${") || v.contains('<') || v.contains("CHANGE_ME") || v.contains("__")
}

fn secret_finding(rel: &str, line: usize, key: &str, message: String) -> Finding {
    Finding {
        category: "secrets",
        rule: "SECRET-KEY".into(),
        owasp: "A07".into(),
        level: Level::Error,
        path: rel.into(),
        line,
        fp: format!("secrets|{rel}|{key}"),
        weight: 1,
        blocking: false,
        message,
    }
}

/// Quét các tệp đã theo dõi bằng git: khóa nhạy cảm có giá trị literal và khóa PEM. Không bao giờ in giá trị.
fn scan_secret_files(root: &Path, files: &[&str]) -> Vec<Finding> {
    let mut gb = GlobSetBuilder::new();
    for g in ["backend/**/appsettings*.json", "**/.env*", "**/*.pem", "**/*.key"] {
        gb.add(Glob::new(g).expect("glob cố định"));
    }
    let globs = gb.build().expect("glob cố định");
    let json_re = Regex::new(
        r#"(?i)"([A-Za-z0-9_]*(?:Secret|Password|ApiToken|Pepper|ConnectionString)[A-Za-z0-9_]*)"\s*:\s*"((?:[^"\\]|\\.)*)""#,
    )
    .expect("regex cố định");
    let env_re = Regex::new(
        r"(?i)^\s*(?:export\s+)?([A-Za-z0-9_]*(?:SECRET|PASSWORD|APITOKEN|PEPPER|CONNECTIONSTRING)[A-Za-z0-9_]*)\s*=\s*(.*?)\s*$",
    )
    .expect("regex cố định");
    let pem_re = Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY-----").expect("regex cố định");

    let mut out = Vec::new();
    for &rel in files {
        if !globs.is_match(rel) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(rel)) else {
            continue;
        };
        let is_json = rel.ends_with(".json");
        for (idx, line) in text.lines().enumerate() {
            if pem_re.is_match(line) {
                out.push(secret_finding(rel, idx + 1, "private-key", "khối PRIVATE KEY nằm trong tệp được git theo dõi".into()));
                continue;
            }
            let caps = if is_json { json_re.captures(line) } else { env_re.captures(line) };
            let Some(caps) = caps else {
                continue;
            };
            let key = caps.get(1).map_or("", |m| m.as_str());
            let raw = caps.get(2).map_or("", |m| m.as_str());
            let value = raw.trim_matches(|c| c == '"' || c == '\'');
            if is_placeholder(value) {
                continue;
            }
            out.push(secret_finding(
                rel,
                idx + 1,
                &key.to_ascii_lowercase(),
                format!("khóa '{key}' có giá trị literal, value=***(len {})", value.len()),
            ));
        }
    }
    out
}

fn scan_secrets(root: &Path, since: Option<&HashSet<String>>) -> Result<Vec<Finding>, String> {
    let listed = git(root, &["ls-files"])?;
    let files: Vec<&str> = listed.lines().filter(|f| in_scope(since, f)).collect();
    Ok(scan_secret_files(root, &files))
}

fn run_cmd(program: &str, args: &[&str], cwd: &Path, timeout: Duration) -> Result<Vec<u8>, String> {
    // Đầu ra ghi vào tệp tạm thay vì pipe: công cụ con (MSBuild node) có thể giữ pipe và làm treo đọc.
    let tmp = std::env::temp_dir().join(format!("cogain-security-scan-{}-{program}.out", std::process::id()));
    let file = std::fs::File::create(&tmp).map_err(|e| format!("không tạo được tệp tạm: {e}"))?;
    let result = (|| -> Result<Vec<u8>, String> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(file))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("không chạy được `{program}`: {e}"))?;
        let start = Instant::now();
        loop {
            if child.try_wait().map_err(|e| format!("`{program}`: {e}"))?.is_some() {
                break;
            }
            if start.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`{program}` vượt quá {}s", timeout.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::read(&tmp).map_err(|e| format!("không đọc được đầu ra `{program}`: {e}"))
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

fn deps_finding(category_rule: &str, owasp: &str, path: &str, fp: String, sev: &str, message: String) -> Finding {
    let level = if matches!(sev, "critical" | "high") { Level::Error } else { Level::Warn };
    Finding {
        category: "deps",
        rule: category_rule.into(),
        owasp: owasp.into(),
        level,
        path: path.into(),
        line: 0,
        fp,
        weight: 1,
        blocking: false,
        message,
    }
}

/// Gộp NuGet: cùng gói-phiên bản-severity-advisory ở nhiều dự án chỉ tính một lần.
fn collect_nuget(doc: &Value, map: &mut BTreeMap<String, Finding>) {
    for proj in doc.get("projects").and_then(Value::as_array).into_iter().flatten() {
        for fw in proj.get("frameworks").and_then(Value::as_array).into_iter().flatten() {
            for list in ["topLevelPackages", "transitivePackages"] {
                for pkg in fw.get(list).and_then(Value::as_array).into_iter().flatten() {
                    let id = str_of(pkg, "id").unwrap_or("?");
                    let ver = str_of(pkg, "resolvedVersion").unwrap_or("?");
                    for v in pkg.get("vulnerabilities").and_then(Value::as_array).into_iter().flatten() {
                        let sev = str_of(v, "severity").unwrap_or("unknown").to_ascii_lowercase();
                        let url = str_of(v, "advisoryurl").unwrap_or("");
                        let fp = format!("deps|nuget|{id}|{ver}|{sev}|{url}");
                        let message = format!("{id} {ver}: lỗ hổng {sev} ({url})");
                        map.entry(fp.clone())
                            .or_insert_with(|| deps_finding("DEPS-NUGET", "A03", "backend/CogainSolution.sln", fp, &sev, message));
                    }
                }
            }
        }
    }
}

fn collect_npm(doc: &Value, map: &mut BTreeMap<String, Finding>) {
    for a in doc.get("advisories").and_then(Value::as_object).into_iter().flat_map(|o| o.values()) {
        let module = str_of(a, "module_name").unwrap_or("?");
        let ver = str_of(a, "vulnerable_versions").unwrap_or("?");
        let sev = str_of(a, "severity").unwrap_or("unknown").to_ascii_lowercase();
        let url = str_of(a, "url").unwrap_or("");
        let fp = format!("deps|npm|{module}|{ver}|{sev}|{url}");
        let message = format!("{module} {ver}: lỗ hổng {sev} ({url})");
        map.entry(fp.clone())
            .or_insert_with(|| deps_finding("DEPS-NPM", "A03", "frontend", fp, &sev, message));
    }
}

fn parse_stdout(b: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(b).map_err(|e| format!("JSON không hợp lệ: {e}"))
}

/// Chạy `dotnet list ... --vulnerable` và `pnpm audit`. Không dựa vào exit code: dotnet luôn trả 0, pnpm trả 1 khi có lỗ hổng.
fn scan_deps(root: &Path, timeout: Duration) -> (Vec<Finding>, Vec<String>) {
    let mut map = BTreeMap::new();
    let mut errors = Vec::new();
    let nuget = run_cmd(
        "dotnet",
        &["list", "backend/CogainSolution.sln", "package", "--vulnerable", "--include-transitive", "--format", "json", "--no-restore"],
        root,
        timeout,
    )
    .and_then(|b| parse_stdout(&b));
    match nuget {
        Ok(doc) => collect_nuget(&doc, &mut map),
        Err(e) => errors.push(format!("nuget: {e}")),
    }
    let npm = run_cmd("pnpm", &["audit", "--prod", "--json"], &root.join("frontend"), timeout)
        .and_then(|b| parse_stdout(&b));
    match npm {
        Ok(doc) => collect_npm(&doc, &mut map),
        Err(e) => errors.push(format!("npm: {e}")),
    }
    (map.into_values().collect(), errors)
}

fn totals_of(findings: &[Finding]) -> HashMap<&str, u64> {
    let mut totals: HashMap<&str, u64> = HashMap::new();
    for f in findings {
        *totals.entry(f.fp.as_str()).or_insert(0) += f.weight;
    }
    totals
}

fn classify_all(findings: &[Finding], baseline: &Sections) -> Vec<Status> {
    let totals = totals_of(findings);
    findings
        .iter()
        .map(|f| {
            if f.blocking {
                return Status::Blocked;
            }
            if f.level == Level::Warn {
                return Status::Warn;
            }
            let known = baseline.get(f.category).and_then(|s| s.get(&f.fp)).copied().unwrap_or(0);
            if totals[f.fp.as_str()] > known {
                Status::New
            } else {
                Status::Known
            }
        })
        .collect()
}

/// Baseline mới: giữ các mục cũ, thay các section đã chọn bằng phát hiện hiện tại (chỉ mức error, không chốt phát hiện chặn).
fn next_baseline(old: &Sections, selected: &[&str], findings: &[Finding]) -> Sections {
    let totals = totals_of(findings);
    let mut next = old.clone();
    for cat in selected {
        let sec: BTreeMap<String, u64> = findings
            .iter()
            .filter(|f| f.category == *cat && f.level == Level::Error && !f.blocking)
            .map(|f| (f.fp.clone(), totals[f.fp.as_str()]))
            .collect();
        next.insert((*cat).to_string(), sec);
    }
    next
}

fn write_baseline(root: &Path, sections: &Sections) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(&json!({ "version": 1, "sections": sections })).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    atomic_write_bytes(&root.join(BASELINE_PATH), &bytes)
}

fn loc(f: &Finding) -> String {
    if f.line > 0 {
        format!(":{}", f.line)
    } else {
        String::new()
    }
}

fn print_human(findings: &[Finding], statuses: &[Status], run_errors: &[String], selected: &[&str], ms: u128, code: i32) {
    println!("security-scan [{}] - {ms} ms", selected.join(", "));
    let mut known: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (f, s) in findings.iter().zip(statuses) {
        match s {
            Status::New => println!("  [MỚI] {} ({}) {}{} - {}", f.rule, f.owasp, f.path, loc(f), f.message),
            Status::Known => known.entry(f.rule.as_str()).or_default().push(format!("{}{}", f.path, loc(f))),
            Status::Blocked => println!("  [CHẶN] {} ({}) {}{} - {}", f.rule, f.owasp, f.path, loc(f), f.message),
            Status::Warn => println!("  [CẢNH BÁO] {} ({}) {}{} - {}", f.rule, f.owasp, f.path, loc(f), f.message),
        }
    }
    for (rule, locs) in &known {
        let sample: Vec<&str> = locs.iter().take(3).map(String::as_str).collect();
        println!("  [đã biết] {rule}: {} (ví dụ: {})", locs.len(), sample.join(", "));
    }
    for e in run_errors {
        println!("  [LỖI CHẠY] {e}");
    }
    let count = |s: Status| statuses.iter().filter(|x| **x == s).count();
    println!(
        "Tổng: {} mới, {} chặn, {} đã biết, {} cảnh báo, {} lỗi chạy -> mã thoát {code}",
        count(Status::New),
        count(Status::Blocked),
        count(Status::Known),
        count(Status::Warn),
        run_errors.len()
    );
}

fn finding_json(f: &Finding, status: Status) -> Value {
    json!({
        "status": status.as_str(),
        "category": f.category,
        "rule": f.rule,
        "owasp": f.owasp,
        "level": f.level.as_str(),
        "path": f.path,
        "line": f.line,
        "weight": f.weight,
        "fingerprint": f.fp,
        "message": f.message,
    })
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_INVALID_ARGS;
        }
    };
    let root = match resolve_target_root(opts.root.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    let started = Instant::now();
    let selected: Vec<&str> = CATEGORIES.iter().copied().filter(|c| is_selected(&opts, c)).collect();
    let since = match opts.since.as_deref() {
        Some(commit) => match changed_files(&root, commit) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("✖ --since: {e}");
                return EXIT_RUN_ERROR;
            }
        },
        None => None,
    };

    let mut findings: Vec<Finding> = Vec::new();
    let mut run_errors: Vec<String> = Vec::new();
    let mut timings: BTreeMap<&str, u64> = BTreeMap::new();
    let timeout = Duration::from_secs(opts.timeout);
    for cat in &selected {
        let t = Instant::now();
        match *cat {
            "rules" => match load_rules(&root) {
                Ok(rules) => findings.extend(scan_rules(&root, &rules, since.as_ref())),
                Err(e) => run_errors.push(format!("rules: {e}")),
            },
            "authz" => findings.extend(scan_authz(&root)),
            "secrets" => match scan_secrets(&root, since.as_ref()) {
                Ok(f) => findings.extend(f),
                Err(e) => run_errors.push(format!("secrets: {e}")),
            },
            _ => {
                let (f, errs) = scan_deps(&root, timeout);
                findings.extend(f);
                run_errors.extend(errs.into_iter().map(|e| format!("deps: {e}")));
            }
        }
        timings.insert(*cat, t.elapsed().as_millis() as u64);
    }

    let mut baseline = match load_baseline(&root) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("✖ {BASELINE_PATH}: {e}");
            return EXIT_RUN_ERROR;
        }
    };
    let mut statuses = classify_all(&findings, &baseline);
    let mut write_failed = false;
    if opts.update {
        // Nhóm chưa có section trong baseline là lần chốt đầu tiên: được phép; nhóm đã có thì chỉ được thu hẹp.
        let new_n = findings
            .iter()
            .zip(&statuses)
            .filter(|(f, s)| **s == Status::New && baseline.contains_key(f.category))
            .count();
        if !run_errors.is_empty() {
            eprintln!("✖ --update-baseline từ chối: có lỗi chạy nên kết quả chưa đầy đủ");
        } else if new_n > 0 {
            eprintln!("✖ --update-baseline từ chối: còn {new_n} phát hiện MỚI; baseline chỉ được thu hẹp");
        } else {
            let next = next_baseline(&baseline, &selected, &findings);
            match write_baseline(&root, &next) {
                Ok(()) => {
                    baseline = next;
                    statuses = classify_all(&findings, &baseline);
                    println!("✔ Đã cập nhật {BASELINE_PATH}");
                }
                Err(e) => {
                    eprintln!("✖ không ghi được {BASELINE_PATH}: {e}");
                    write_failed = true;
                }
            }
        }
    }

    let new_n = statuses.iter().filter(|s| **s == Status::New).count();
    let known_n = statuses.iter().filter(|s| **s == Status::Known).count();
    let warn_n = statuses.iter().filter(|s| **s == Status::Warn).count();
    let blocked_n = statuses.iter().filter(|s| **s == Status::Blocked).count();
    let code = if new_n + blocked_n > 0 {
        EXIT_NEW
    } else if !run_errors.is_empty() || write_failed {
        EXIT_RUN_ERROR
    } else {
        EXIT_OK
    };

    let ms = started.elapsed().as_millis();
    let report = json!({
        "schema_version": 1,
        "generated_at": now_iso_utc(),
        "categories": selected,
        "summary": { "new": new_n, "blocked": blocked_n, "known": known_n, "warn": warn_n, "run_errors": run_errors.len() },
        "findings": findings.iter().zip(&statuses).map(|(f, s)| finding_json(f, *s)).collect::<Vec<_>>(),
        "errors": run_errors,
        "timings_ms": timings,
        "total_ms": ms as u64,
    });
    let report_path = root.join(REPORT_PATH);
    if let Some(dir) = report_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match serde_json::to_vec_pretty(&report) {
        Ok(bytes) => {
            if let Err(e) = atomic_write_bytes(&report_path, &bytes) {
                eprintln!("✖ không ghi được báo cáo: {e}");
            }
        }
        Err(e) => eprintln!("✖ không tuần tự hóa được báo cáo: {e}"),
    }

    if opts.json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    } else {
        print_human(&findings, &statuses, &run_errors, &selected, ms, code);
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES_JSON: &str = include_str!("../../../contracts/security-rules.json");

    fn tmp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("cogain-secscan-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tạo thư mục tạm");
        dir
    }

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("có thư mục cha")).expect("tạo thư mục");
        std::fs::write(p, text).expect("ghi tệp");
    }

    fn rules() -> Vec<Rule> {
        parse_rules(&serde_json::from_str(RULES_JSON).expect("JSON luật")).expect("luật hợp lệ")
    }

    fn args(extra: &[&str], root: &Path) -> Vec<String> {
        let mut v: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
        v.push("--root".into());
        v.push(root.display().to_string());
        v
    }

    #[test]
    fn rules_file_is_valid_and_ids_unique() {
        let r = rules();
        assert_eq!(r.len(), 11);
        assert!(validate_contract_files(Path::new("/nonexistent-root")).len() == 2);
    }

    #[test]
    fn each_rule_flags_bad_and_passes_good() {
        // (mã luật, đường dẫn, nội dung xấu, nội dung tốt)
        let cases: &[(&str, &str, &str, &str)] = &[
            ("SEC-CORS-01", "backend/a/Program.cs", "b.SetIsOriginAllowed(_ => true).AllowCredentials();", "b.SetIsOriginAllowed(o => o == \"https://x\").AllowCredentials();"),
            ("SEC-JWT-01", "backend/a/Jwt.cs", "ValidateAudience = false,", "ValidateAudience = true,"),
            ("SEC-ANON-01", "backend/a/C.cs", "[AllowAnonymous]", "[Authorize]"),
            ("SEC-SKIPPERM-01", "backend/a/C.cs", "[SkipPermissionCheck]", "[HasPermission(Actions.View)]"),
            ("SEC-SFTP-01", "backend/a/File.cs", "var c = new SftpClient(h, 22, u, p);", "var c = new SftpClient(h, 22, u, p); c.HostKeyReceived += Check;"),
            ("SEC-FALLBACK-01", "backend/a/Pin.cs", "const string DevFallbackSecret = x;", "const string Pepper = Read();"),
            ("SEC-FE-XSS-01", "frontend/crm/src/a.tsx", "<div dangerouslySetInnerHTML={{ __html: raw }} />", "<div dangerouslySetInnerHTML={{ __html: DOMPurify.sanitize(raw) }} />"),
            ("SEC-FE-TOKEN-01", "frontend/crm/src/t.ts", "localStorage.setItem(\"accessToken\", tok);", "localStorage.setItem(\"theme\", \"dark\");"),
            ("SEC-FE-LOG-01", "frontend/crm/src/l.ts", "console.log(\"user\", user);", "console.log(\"ready\");"),
            ("SEC-DOCKER-01", "backend/src/X/Dockerfile", "FROM mcr.microsoft.com/dotnet/aspnet:8.0\nCOPY . .\n", "FROM mcr.microsoft.com/dotnet/aspnet:8.0\nUSER app\n"),
            ("SEC-DESER-01", "backend/a/S.cs", "s.TypeNameHandling = TypeNameHandling.All;", "s.TypeNameHandling = TypeNameHandling.None;"),
        ];
        let rules = rules();
        for (id, path, bad, good) in cases {
            let bad_root = tmp_root(&format!("{id}-bad"));
            write(&bad_root, path, bad);
            let hits = scan_rules(&bad_root, &rules, None);
            assert!(hits.iter().any(|f| f.rule == *id), "{id}: thiếu phát hiện với mẫu xấu");

            let good_root = tmp_root(&format!("{id}-good"));
            write(&good_root, path, good);
            let hits = scan_rules(&good_root, &rules, None);
            assert!(hits.iter().all(|f| f.rule != *id), "{id}: báo nhầm với mẫu tốt");
        }
    }

    #[test]
    fn count_rule_weights_by_occurrence() {
        let root = tmp_root("anon-count");
        write(&root, "backend/a/C.cs", "[AllowAnonymous]\n[AllowAnonymous]\n");
        let hits: Vec<Finding> = scan_rules(&root, &rules(), None).into_iter().filter(|f| f.rule == "SEC-ANON-01").collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].weight, 2);
    }

    #[test]
    fn secrets_are_masked_and_placeholders_pass() {
        let root = tmp_root("secrets");
        let literal = "s3cr3t-LITERAL-value-xyz";
        write(&root, "backend/a/appsettings.json", &format!("{{\n  \"JwtSettings\": {{\n    \"SecretKey\": \"{literal}\"\n  }},\n  \"ApiToken\": \"${{API_TOKEN}}\",\n  \"Pepper\": \"\"\n}}\n"));
        let findings = scan_secret_files(&root, &["backend/a/appsettings.json"]);
        assert_eq!(findings.len(), 1, "chỉ SecretKey literal bị báo");
        assert_eq!(findings[0].line, 3);
        assert!(findings[0].message.contains("***(len "));
        let dump = serde_json::to_string(&findings.iter().map(|f| f.message.clone()).collect::<Vec<_>>()).unwrap_or_default();
        assert!(!dump.contains(literal), "không được rò giá trị secret");
        assert!(!findings[0].fp.contains(literal));
    }

    #[test]
    fn authz_flags_commented_view_mapping() {
        let root = tmp_root("authz-view");
        write(&root, FILTER_PATH, "            // Actions.View,\n            Actions.Edit,\n");
        let hits: Vec<Finding> = scan_authz(&root).into_iter().filter(|f| f.rule == "AUTHZ-VIEW").collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].level, Level::Error);
        assert!(hits[0].blocking, "AUTHZ-VIEW phải là phát hiện chặn");

        let ok_root = tmp_root("authz-view-ok");
        write(&ok_root, FILTER_PATH, "            Actions.View,\n");
        assert!(scan_authz(&ok_root).iter().all(|f| f.rule != "AUTHZ-VIEW"));
    }

    #[test]
    fn cors_matches_every_allow_all_origin_shape() {
        let rules = rules();
        let shapes = ["_ => true", "(host) => true", "(_) => true", "(string origin) => true", "o => true"];
        for (i, shape) in shapes.iter().enumerate() {
            let root = tmp_root(&format!("cors-shape-{i}"));
            write(&root, "backend/src/Api/Program.cs", &format!("b.SetIsOriginAllowed({shape})\n    .AllowCredentials();"));
            assert!(scan_rules(&root, &rules, None).iter().any(|f| f.rule == "SEC-CORS-01"), "thiếu phát hiện với mẫu {shape}");
        }
        let root = tmp_root("cors-shape-good");
        write(&root, "backend/src/Api/Program.cs", "b.SetIsOriginAllowed(o => o == \"https://x\").AllowCredentials();");
        assert!(scan_rules(&root, &rules, None).iter().all(|f| f.rule != "SEC-CORS-01"));
    }

    #[test]
    fn comment_lines_are_ignored_in_code_files() {
        let rules = rules();
        let root = tmp_root("comment-skip");
        write(&root, "backend/a/Jwt.cs", "//            ValidateAudience = false,\n/* ValidateAudience = false, */\n/*\nValidateAudience = false,\n*/\n");
        assert!(scan_rules(&root, &rules, None).iter().all(|f| f.rule != "SEC-JWT-01"));
        let live = tmp_root("comment-live");
        write(&live, "backend/a/Jwt.cs", "ValidateAudience = false,\n");
        assert!(scan_rules(&live, &rules, None).iter().any(|f| f.rule == "SEC-JWT-01"));
    }

    #[test]
    fn nuget_parse_handles_null_arrays_and_dedupes() {
        let doc = json!({"projects": [
            {"frameworks": [{"topLevelPackages": null, "transitivePackages": [
                {"id": "X", "resolvedVersion": "1.0", "vulnerabilities": [{"severity": "High", "advisoryurl": "u1"}]}
            ]}]},
            {"frameworks": [{"topLevelPackages": [
                {"id": "X", "resolvedVersion": "1.0", "vulnerabilities": [{"severity": "High", "advisoryurl": "u1"}]},
                {"id": "Y", "resolvedVersion": "2.0", "vulnerabilities": null}
            ], "transitivePackages": null}]}
        ]});
        let mut map = BTreeMap::new();
        collect_nuget(&doc, &mut map);
        assert_eq!(map.len(), 1);
        assert!(map.values().all(|f| f.level == Level::Error));
    }

    #[test]
    fn npm_moderate_is_warn_and_high_is_error() {
        let doc = json!({"advisories": {
            "1": {"module_name": "a", "vulnerable_versions": "<1", "severity": "moderate", "url": "x"},
            "2": {"module_name": "b", "vulnerable_versions": "<2", "severity": "high", "url": "y"}
        }});
        let mut map = BTreeMap::new();
        collect_npm(&doc, &mut map);
        let errors = map.values().filter(|f| f.level == Level::Error).count();
        let warns = map.values().filter(|f| f.level == Level::Warn).count();
        assert_eq!((errors, warns), (1, 1));
    }

    #[test]
    fn update_baseline_bootstraps_then_refuses_new_findings() {
        let root = tmp_root("ratchet");
        write(&root, ".agent/contracts/security-rules.json", RULES_JSON);
        write(&root, "backend/src/Api/Program.cs", "b.SetIsOriginAllowed(_ => true).AllowCredentials();");

        // Lần đầu: chốt baseline hiện tại, thoát 0 ở lần chạy kế.
        assert_eq!(run(&args(&["--rules", "--update-baseline"], &root)), EXIT_OK);
        assert!(root.join(BASELINE_PATH).exists());
        assert_eq!(run(&args(&["--rules"], &root)), EXIT_OK);

        // Thêm vi phạm mới: cập nhật baseline phải bị từ chối, baseline giữ nguyên.
        let before = std::fs::read(root.join(BASELINE_PATH)).expect("đọc baseline");
        write(&root, "backend/src/Api/Other.cs", "b.SetIsOriginAllowed(_ => true).AllowCredentials();");
        assert_eq!(run(&args(&["--rules", "--update-baseline"], &root)), EXIT_NEW);
        assert_eq!(std::fs::read(root.join(BASELINE_PATH)).expect("đọc baseline"), before);
        assert_eq!(run(&args(&["--rules"], &root)), EXIT_NEW);

        // Sửa vi phạm: baseline được thu hẹp.
        write(&root, "backend/src/Api/Other.cs", "// đã sửa");
        write(&root, "backend/src/Api/Program.cs", "// đã sửa");
        assert_eq!(run(&args(&["--rules", "--update-baseline"], &root)), EXIT_OK);
        let shrunk: Value = read_json(&root.join(BASELINE_PATH)).expect("baseline");
        assert_eq!(shrunk["sections"]["rules"], json!({}));
    }

    #[test]
    fn first_time_category_bootstraps_without_ratchet_refusal() {
        let root = tmp_root("bootstrap-section");
        write(&root, ".agent/contracts/security-rules.json", RULES_JSON);
        write(&root, ".agent/contracts/security-baseline.json", "{\"version\":1,\"sections\":{\"rules\":{}}}");
        write(&root, FILTER_PATH, "            // Actions.View,\n");
        // Section authz chưa có trong baseline: chốt lần đầu phải được phép dù có phát hiện mới.
        // Phát hiện chặn (AUTHZ-VIEW) không bao giờ vào baseline; vẫn thoát 1 dù đã chốt.
        assert_eq!(run(&args(&["--authz", "--update-baseline"], &root)), EXIT_NEW);
        let saved: Value = read_json(&root.join(BASELINE_PATH)).expect("baseline");
        assert_eq!(saved["sections"]["authz"], json!({}));
        assert_eq!(run(&args(&["--authz"], &root)), EXIT_NEW);
    }

    #[test]
    fn invalid_args_return_invalid_args_code() {
        assert_eq!(run(&["--nope".to_string()]), EXIT_INVALID_ARGS);
        assert_eq!(run(&["--update-baseline".into(), "--since".into(), "HEAD".into()]), EXIT_INVALID_ARGS);
    }
}

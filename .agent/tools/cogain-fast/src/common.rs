use ignore::WalkBuilder;
use regex::{Regex, RegexBuilder};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub const SCHEMA_VERSION: u32 = 1;
pub const EXIT_OK: i32 = 0;
pub const EXIT_FAIL: i32 = 1;
pub const EXIT_POLICY_DENY: i32 = 2;
pub const EXIT_DEGRADED: i32 = 3;
pub const EXIT_INVALID_ARGS: i32 = 4;
pub const EXIT_STALE: i32 = 5;

pub fn resolve_target_root(explicit_root: Option<&str>) -> Result<PathBuf, (String, i32)> {
    if let Some(raw) = explicit_root {
        let cwd = std::env::current_dir().map_err(|e| (e.to_string(), EXIT_FAIL))?;
        let candidate = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            cwd.join(raw)
        };
        if !candidate.exists() {
            return Err((format!("Thư mục --root không tồn tại: {raw}"), EXIT_INVALID_ARGS));
        }
        return fs::canonicalize(&candidate)
            .map_err(|e| (format!("Lỗi đọc --root: {e}"), EXIT_INVALID_ARGS));
    }
    let cwd = std::env::current_dir().map_err(|e| (e.to_string(), EXIT_FAIL))?;
    // Fast O(depth) in-memory parent walk (~4µs vs ~8,000µs fork+exec `git rev-parse`)
    let mut cur = cwd.as_path();
    for _ in 0..32 {
        if cur.join(".git").exists() || cur.join(".agent/contracts/agent-registry.json").exists() {
            if let Ok(canon) = fs::canonicalize(cur) {
                return Ok(canon);
            }
        }
        let Some(parent) = cur.parent() else { break };
        cur = parent;
    }
    if let Ok(out) = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
    {
        if out.status.success() {
            let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !top.is_empty() && Path::new(&top).exists() {
                if let Ok(canon) = fs::canonicalize(&top) {
                    return Ok(canon);
                }
            }
        }
    }
    fs::canonicalize(&cwd).map_err(|e| (e.to_string(), EXIT_FAIL))
}

pub fn to_posix_rel(root: &Path, target: &Path) -> String {
    match target.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => target.to_string_lossy().replace('\\', "/"),
    }
}

pub fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            _ => out.push(comp),
        }
    }
    out
}

pub fn byte_offset_to_line_col(text: &str, byte_offset: usize) -> (usize, usize) {
    let mut clamped = byte_offset.min(text.len());
    while clamped > 0 && !text.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let slice = &text.as_bytes()[..clamped];
    let mut line = 1usize;
    let mut last_nl = 0usize;
    for (idx, &b) in slice.iter().enumerate() {
        if b == b'\n' {
            line += 1;
            last_nl = idx + 1;
        }
    }
    let col = text[last_nl..clamped].chars().count() + 1;
    (line, col)
}

pub fn count_lines_fast(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let mut lines = 1usize + bytes.iter().filter(|&&b| b == b'\n').count();
    if bytes.last() == Some(&b'\n') {
        lines -= 1;
    }
    lines
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn now_iso_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86400) as i64;
    let sod = secs % 86400;
    let h = sod / 3600;
    let m = (sod % 3600) / 60;
    let s = sod % 60;
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn collect_files(target: &Path, extensions: &[&str], skip_dts: bool) -> Vec<PathBuf> {
    if !target.exists() {
        return Vec::new();
    }
    if target.is_file() {
        let keep = target
            .file_name()
            .and_then(|n| n.to_str())
            .map(|name| {
                (!skip_dts || !name.ends_with(".d.ts"))
                    && (extensions.is_empty() || extensions.iter().any(|ext| name.ends_with(ext)))
            })
            .unwrap_or(false);
        return if keep {
            vec![target.to_path_buf()]
        } else {
            Vec::new()
        };
    }
    let threads = rayon::current_num_threads().clamp(2, 8);
    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .threads(threads)
        .filter_entry(|e| {
            if let Some(name) = e.file_name().to_str() {
                if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    return !matches!(name, "node_modules" | "dist" | "bin" | "obj" | ".git");
                }
            }
            true
        });

    let out_mutex: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    builder.build_parallel().run(|| {
        let out_ref = &out_mutex;
        Box::new(move |res| {
            let Ok(entry) = res else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                return ignore::WalkState::Continue;
            }
            let path = entry.into_path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if skip_dts && name.ends_with(".d.ts") {
                    return ignore::WalkState::Continue;
                }
                if extensions.is_empty() || extensions.iter().any(|ext| name.ends_with(ext)) {
                    if let Ok(mut guard) = out_ref.lock() {
                        guard.push(path);
                    }
                }
            }
            ignore::WalkState::Continue
        })
    });
    let mut out = out_mutex.into_inner().unwrap_or_default();
    out.sort();
    out
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state.json");
    let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|e| format!("open tmp {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.flush()) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write tmp {}: {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename {} -> {}: {e}", tmp.display(), path.display()));
    }
    Ok(())
}

pub struct FileLockGuard {
    _file: fs::File,
}

#[cfg(unix)]
fn try_flock_exclusive_nonblocking(file: &fs::File) -> bool {
    use std::os::unix::io::AsRawFd;
    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) == 0 }
}

#[cfg(not(unix))]
fn try_flock_exclusive_nonblocking(_file: &fs::File) -> bool {
    true
}

/// Khóa tệp loại trừ tương hỗ ở cấp nhân hệ điều hành (`flock(LOCK_EX | LOCK_NB)`).
/// Bất biến TLA+ (`SessionLifecycleAndDominance.tla` - `InvMutualExclusion`):
/// - TUYỆT ĐỐI KHÔNG `unlink` tệp `.lock` khi nhả khóa (tránh lỗi split-brain 2 inode song song).
/// - Khi tiến trình sập (`SIGKILL`/panic), nhân Linux tự thu hồi khóa ngay khi file descriptor đóng (`0` stale lock).
/// - Mỗi lần `OpenOptions::open` tạo một open file description riêng trong nhân nên khóa an toàn cả đa tiến trình lẫn đa luồng cùng PID.
pub fn acquire_file_lock(
    lock_path: &Path,
    timeout_ms: u64,
    _stale_ms: u64,
) -> Result<FileLockGuard, String> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|e| format!("open lock {}: {e}", lock_path.display()))?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(20));
    let mut sleep_us: u64 = 500;
    loop {
        if try_flock_exclusive_nonblocking(&file) {
            return Ok(FileLockGuard { _file: file });
        }
        if Instant::now() >= deadline {
            return Err(format!("Timeout acquiring lock {}", lock_path.display()));
        }
        thread::sleep(Duration::from_micros(sleep_us));
        sleep_us = (sleep_us * 2).min(5_000);
    }
}

pub fn canonical_json(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut sorted: BTreeMap<&str, &Value> = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.as_str(), v);
            }
            let mut s = String::from("{");
            for (idx, (k, v)) in sorted.iter().enumerate() {
                if idx > 0 {
                    s.push(',');
                }
                s.push_str(&serde_json::to_string(k).unwrap_or_default());
                s.push(':');
                s.push_str(&canonical_json(v));
            }
            s.push('}');
            s
        }
        Value::Array(arr) => {
            let mut s = String::from("[");
            for (idx, v) in arr.iter().enumerate() {
                if idx > 0 {
                    s.push(',');
                }
                s.push_str(&canonical_json(v));
            }
            s.push(']');
            s
        }
        _ => serde_json::to_string(val).unwrap_or_else(|_| "null".to_string()),
    }
}

pub fn sha1_hex(bytes: &[u8]) -> String {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (bytes.len() as u64) * 8;
    let mut msg = bytes.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

fn compile_smart_regex(pattern: &str, case_insensitive: bool) -> Result<(Regex, Option<Regex>), regex::Error> {
    let rewritten = pattern
        .replace(r#"(?!\.)[^/'"]+"#, r#"(?:[^./'"][^/'"]*)"#)
        .replace(
            r#"(['"]?)[^\s'"$\[{(;&|]+\2"#,
            r#"(?:'[^'$\[{(;&|]+?'|"[^"$\[{(;&|]+?"|[^\s'"$\[{(;&|]+)"#,
        );
    let mut base_pat = rewritten.as_str();
    let mut neg_lookahead: Option<String> = None;
    if base_pat.ends_with(')') {
        if let Some(pos) = base_pat.rfind("(?!") {
            // Check balanced parens from `pos` to end
            let tail = &base_pat[pos..];
            let mut depth = 0i32;
            let mut balanced = true;
            let mut escaped = false;
            for (idx, ch) in tail.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                    continue;
                }
                if ch == '(' {
                    depth += 1;
                } else if ch == ')' {
                    depth -= 1;
                    if depth == 0 && idx + 1 < tail.len() {
                        balanced = false;
                        break;
                    }
                }
            }
            if balanced && depth == 0 && tail.len() > 4 {
                neg_lookahead = Some(format!("^(?:{})", &tail[3..tail.len() - 1]));
                base_pat = &base_pat[..pos];
            }
        }
    }
    let main_re = RegexBuilder::new(base_pat)
        .case_insensitive(case_insensitive)
        .build()?;
    let neg_re = match neg_lookahead {
        Some(np) => Some(RegexBuilder::new(&np).case_insensitive(case_insensitive).build()?),
        None => None,
    };
    Ok((main_re, neg_re))
}

static SMART_REGEX_CACHE: OnceLock<Mutex<HashMap<(String, bool), Option<(Regex, Option<Regex>)>>>> =
    OnceLock::new();

pub fn smart_regex_is_match(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let cache = SMART_REGEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (pattern.to_string(), case_insensitive);
    let compiled = if let Ok(guard) = cache.lock() {
        guard.get(&key).cloned()
    } else {
        None
    };
    let pair = match compiled {
        Some(Some(p)) => p,
        Some(None) => return false,
        None => {
            let built = compile_smart_regex(pattern, case_insensitive).ok();
            if let Ok(mut guard) = cache.lock() {
                guard.insert(key, built.clone());
            }
            match built {
                Some(p) => p,
                None => return false,
            }
        }
    };
    let (main_re, neg_re) = pair;
    match neg_re {
        None => main_re.is_match(text),
        Some(neg) => main_re
            .find_iter(text)
            .any(|m| !neg.is_match(&text[m.end()..])),
    }
}

pub fn redact_secrets(text: &str) -> String {
    static RE_PWD_EQ: OnceLock<Regex> = OnceLock::new();
    static RE_JSON_KEY: OnceLock<Regex> = OnceLock::new();
    static RE_KV: OnceLock<Regex> = OnceLock::new();
    static RE_PG: OnceLock<Regex> = OnceLock::new();
    static RE_TOKENS: OnceLock<Regex> = OnceLock::new();
    static RE_JWT: OnceLock<Regex> = OnceLock::new();
    static RE_AUTH: OnceLock<Regex> = OnceLock::new();

    let mut out = text.to_string();

    let re_pwd_eq = RE_PWD_EQ.get_or_init(|| Regex::new(r#"(?i)\b(Password=)([^\s;"']+)"#).unwrap());
    out = re_pwd_eq
        .replace_all(&out, |c: &regex::Captures| {
            let val = &c[2];
            if val.starts_with("[REDACTED") {
                c[0].to_string()
            } else {
                format!("{}[REDACTED]", &c[1])
            }
        })
        .to_string();

    let re_json = RE_JSON_KEY.get_or_init(|| {
        Regex::new(r#"(?i)("[A-Za-z0-9_.-]*(?:password|passwd|pwd|secret|token|api[-_]?key|private[-_]?key|credential)[A-Za-z0-9_.-]*"\s*:\s*)"(?:\\.|[^"\\])*"?"#).unwrap()
    });
    out = re_json.replace_all(&out, r#"$1"[REDACTED]""#).to_string();

    let re_kv = RE_KV.get_or_init(|| {
        Regex::new(r#"(?i)\b((?:password|passwd|pwd|api[-_]?key|client[-_]?secret|secret|token|access[-_]?token|refresh[-_]?token)\s*[:=]\s*)([^\s"'&,;}\]]+)"#).unwrap()
    });
    out = re_kv
        .replace_all(&out, |c: &regex::Captures| {
            let val = &c[2];
            if val.starts_with("[REDACTED") || val.starts_with("\"[REDACTED") {
                c[0].to_string()
            } else {
                format!("{}[REDACTED]", &c[1])
            }
        })
        .to_string();

    let re_pg = RE_PG.get_or_init(|| Regex::new(r#"(?i)\bpostgres(?:ql)?://[^\s"'<>]+"#).unwrap());
    out = re_pg.replace_all(&out, "postgresql://[REDACTED]").to_string();

    let re_tokens = RE_TOKENS.get_or_init(|| {
        Regex::new(r"\b(?:glpat-[A-Za-z0-9_-]{10,}|ghp_[A-Za-z0-9]{10,}|github_pat_[A-Za-z0-9_]{10,}|sk-[A-Za-z0-9]{10,}|AKIA[0-9A-Z]{16})\b").unwrap()
    });
    out = re_tokens.replace_all(&out, "[REDACTED]").to_string();

    let re_jwt = RE_JWT.get_or_init(|| Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{6,}\b").unwrap());
    out = re_jwt.replace_all(&out, "[REDACTED_JWT]").to_string();

    let re_auth = RE_AUTH.get_or_init(|| Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+").unwrap());
    out = re_auth.replace_all(&out, "$1 [REDACTED]").to_string();
    out
}

pub fn append_with_rotation(file_path: &Path, line: &str, max_bytes: u64) -> std::io::Result<()> {
    if let Some(parent) = file_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = fs::metadata(file_path) {
        if meta.len() >= max_bytes {
            let rotated = PathBuf::from(format!("{}.1", file_path.display()));
            let _ = fs::rename(file_path, &rotated);
        }
    }
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)?;
    writeln!(f, "{line}")
}

#[cfg(test)]
mod common_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_json_sorts_keys_recursively() {
        let v = json!({"b": 1, "a": {"z": true, "c": [3, 2, {"y": 1, "x": 2}]}});
        assert_eq!(
            canonical_json(&v),
            r#"{"a":{"c":[3,2,{"x":2,"y":1}],"z":true},"b":1}"#
        );
    }

    #[test]
    fn sha1_hex_matches_rfc3174() {
        assert_eq!(
            sha1_hex(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn smart_regex_handles_negative_lookahead() {
        let dotnet_pat = r"(?:^|[;&|(`])\s*(?:env\s+)?(?:[A-Za-z_][A-Za-z0-9_]*=[^\s;&|]+\s+)*dotnet\s+(?:build|publish|msbuild)\b(?!-)";
        assert!(smart_regex_is_match(dotnet_pat, "dotnet build foo.csproj", true));
        assert!(!smart_regex_is_match(dotnet_pat, "dotnet build-server shutdown", true));

        let route_pat = r#"(?:\.\./)+(?!\.)[^/'"]+/(?:_components|-components)/"#;
        assert!(smart_regex_is_match(route_pat, "../other/_components/Foo", false));
        assert!(!smart_regex_is_match(route_pat, "../../_components/Foo", false));
    }

    #[test]
    fn redact_secrets_scrubs_credentials_and_tokens() {
        let fake_pat = concat!("glpat-", "abcdefghijklmnop");
        let raw = format!(
            "Host=127.0.0.1;Password=supersecret postgresql://user:pass@localhost/db Bearer abc.def.ghi {fake_pat}"
        );
        let scrubbed = redact_secrets(&raw);
        assert!(!scrubbed.contains("supersecret"));
        assert!(!scrubbed.contains("user:pass"));
        assert!(!scrubbed.contains("abc.def.ghi"));
        assert!(!scrubbed.contains(fake_pat));
        assert!(scrubbed.contains("Password=[REDACTED]"));
        assert!(scrubbed.contains("postgresql://[REDACTED]"));
        assert!(scrubbed.contains("Bearer [REDACTED]"));
    }

    #[test]
    fn append_with_rotation_rotates_at_limit() {
        let dir = std::env::temp_dir().join(format!("cogain-rot-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("events.jsonl");
        append_with_rotation(&file, &"a".repeat(60), 100).unwrap();
        append_with_rotation(&file, &"b".repeat(60), 100).unwrap();
        append_with_rotation(&file, "third", 100).unwrap();
        let rotated = dir.join("events.jsonl.1");
        assert!(rotated.exists());
        assert_eq!(fs::read_to_string(&file).unwrap().trim(), "third");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_second_acquirer_returns_err_within_bound_instead_of_hanging() {
        let dir = std::env::temp_dir().join(format!("cogain-lock-bound-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lock_file = dir.join("bound.lock");
        let held = acquire_file_lock(&lock_file, 300, 10_000).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let lp = lock_file.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let r = acquire_file_lock(&lp, 40, 10_000);
            let _ = tx.send((r.is_err(), started.elapsed()));
        });
        let (is_err, elapsed) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second acquirer hung past its timeout bound");
        assert!(is_err && elapsed < Duration::from_secs(2), "err={is_err} elapsed={elapsed:?}");
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn arbitrary_utf8_never_panics_and_locks_reclaim_stale() {
        let sample = "Đơn hàng công trình ệ ă ơ 🚀\nDòng 2: kiểm thử tiếng Việt";
        for offset in 0..=(sample.len() + 8) {
            let (line, col) = byte_offset_to_line_col(sample, offset);
            assert!(line >= 1 && col >= 1);
        }

        let dir = std::env::temp_dir().join(format!("cogain-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lock_file = dir.join("test.lock");
        // Write a pre-existing stale lock file from a dead PID -> kernel flock acquires immediately
        fs::write(&lock_file, "999999999").unwrap();
        let guard = acquire_file_lock(&lock_file, 300, 10_000).expect("stale lock file must not block flock");
        assert!(
            acquire_file_lock(&lock_file, 40, 10_000).is_err(),
            "second concurrent acquire while guard held MUST block/timeout (InvMutualExclusion)"
        );
        drop(guard);
        let guard2 = acquire_file_lock(&lock_file, 200, 10_000).expect("lock must release on drop");
        drop(guard2);

        // Multi-threaded 8x40 RMW stress test proving zero inode split-brain under contention
        let counter_path = dir.join("counter.txt");
        fs::write(&counter_path, "0").unwrap();
        std::thread::scope(|s| {
            for _ in 0..8 {
                let lp = &lock_file;
                let cp = &counter_path;
                s.spawn(move || {
                    for _ in 0..40 {
                        let _g = acquire_file_lock(lp, 5_000, 10_000).unwrap();
                        let cur: u64 = fs::read_to_string(cp).unwrap().trim().parse().unwrap();
                        fs::write(cp, format!("{}", cur + 1)).unwrap();
                    }
                });
            }
        });
        assert_eq!(fs::read_to_string(&counter_path).unwrap().trim(), "320");
        let _ = fs::remove_dir_all(&dir);
    }
}

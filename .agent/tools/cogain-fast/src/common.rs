use ignore::WalkBuilder;
use regex::{Regex, RegexBuilder};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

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
    let cwd = std::env::current_dir().map_err(|e| (e.to_string(), EXIT_FAIL))?;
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
    let clamped = byte_offset.min(text.len());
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

pub fn collect_files(target: &Path, extensions: &[&str], skip_dts: bool) -> Vec<PathBuf> {
    if !target.exists() {
        return Vec::new();
    }
    if target.is_file() {
        return vec![target.to_path_buf()];
    }
    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(|e| {
            if let Some(name) = e.file_name().to_str() {
                if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    return !matches!(name, "node_modules" | "dist" | "bin" | "obj" | ".git");
                }
            }
            true
        });

    let mut out = Vec::new();
    for entry in builder.build().flatten() {
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.into_path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if skip_dts && name.ends_with(".d.ts") {
                continue;
            }
            if extensions.is_empty() || extensions.iter().any(|ext| name.ends_with(ext)) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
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
}

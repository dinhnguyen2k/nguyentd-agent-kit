use ignore::WalkBuilder;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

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

//! Khoảng hở có kiểm soát cho R5: đọc/ghi DUY NHẤT mục `CacheKeys` trong appsettings.json của
//! `<Svc>.API` để khai báo route Ocelot (backend/merge-ocelot.js sinh ocelot.json từ CacheKeys).
//! Không bao giờ in phần còn lại của appsettings (connection string, secret).

use crate::common::{
    acquire_file_lock, atomic_write_bytes, redact_secrets, resolve_target_root, EXIT_FAIL,
    EXIT_INVALID_ARGS, EXIT_OK,
};
use regex::Regex;
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const HELP: &str = "cogain-fast ocelot-keys - Khai báo route Ocelot qua CacheKeys mà không lộ appsettings

Cách dùng:
  cogain-fast ocelot-keys list --service <Svc>
  cogain-fast ocelot-keys add  --service <Svc> --key <Key> [--value <Value>] [--merge]

  --service  Thư mục trong backend/src/Services (ví dụ ServiceDesk); tệp: <Svc>/<Svc>.API/appsettings.json
  --key      Tên entity số ít PascalCase (ví dụ DeliveryAcceptanceReport) hoặc route tùy biến có '/'
  --value    Tiền tố mã sinh tự động; bỏ trống cho controller không sinh mã (report) - mặc định \"\"
  --merge    Sau khi thêm: chạy node backend/merge-ocelot.js rồi prettier ocelot.json
  --root     Thư mục gốc repo (mặc định tự dò)

Chỉ in/ghi mục CacheKeys; mọi mục khác của appsettings giữ nguyên và không bao giờ được in ra.";

struct Args {
    action: String,
    service: Option<String>,
    key: Option<String>,
    value: Option<String>,
    merge: bool,
    root: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut it = args.iter();
    let action = it.next().cloned().ok_or("thiếu action (list|add)")?;
    let mut out = Args { action, service: None, key: None, value: None, merge: false, root: None };
    while let Some(a) = it.next() {
        let mut take = || it.next().cloned().ok_or(format!("thiếu giá trị cho {a}"));
        match a.as_str() {
            "--service" => out.service = Some(take()?),
            "--key" => out.key = Some(take()?),
            "--value" => out.value = Some(take()?),
            "--root" => out.root = Some(take()?),
            "--merge" => out.merge = true,
            other => return Err(format!("tham số không hợp lệ '{other}'")),
        }
    }
    Ok(out)
}

/// Quét mọi object gốc khớp `section` (không phân biệt hoa/thường theo chuẩn .NET IConfiguration);
/// bỏ qua chuỗi giá trị và comment `//`, `/* */` ở bất kỳ vị trí nào quanh dấu `:`.
pub(crate) fn find_root_object_spans_ci(text: &str, section: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut active_start: Option<usize> = None;
    let mut last_root_key: Option<(usize, usize)> = None;
    let mut after_root_colon = false;
    let mut expect_section_obj = false;

    while i < b.len() {
        match b[i] {
            b'"' => {
                let s = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i = (i + if b[i] == b'\\' { 2 } else { 1 }).min(b.len());
                }
                if i < b.len() && b[i] == b'"' && depth == 1 {
                    if !after_root_colon {
                        last_root_key = Some((s + 1, i));
                    } else {
                        expect_section_obj = false;
                    }
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b':' if depth == 1 && !after_root_colon => {
                after_root_colon = true;
                expect_section_obj = last_root_key
                    .and_then(|(ks, ke)| text.get(ks..ke))
                    .is_some_and(|k| k.eq_ignore_ascii_case(section));
            }
            b',' if depth == 1 => {
                after_root_colon = false;
                last_root_key = None;
                expect_section_obj = false;
            }
            b'{' => {
                if depth == 1 && expect_section_obj && active_start.is_none() {
                    active_start = Some(i);
                }
                if depth == 1 {
                    expect_section_obj = false;
                }
                depth += 1;
            }
            b'[' => {
                if depth == 1 {
                    expect_section_obj = false;
                }
                depth += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                if depth == 1 && b[i] == b'}' {
                    if let Some(s) = active_start.take() {
                        out.push((s, i));
                    }
                }
            }
            c if depth == 1 && after_root_colon && !c.is_ascii_whitespace() => {
                expect_section_obj = false;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

pub(crate) fn find_unique_root_object_span(text: &str, section: &str) -> Result<(usize, usize), String> {
    let spans = find_root_object_spans_ci(text, section);
    match spans.as_slice() {
        [] => Err(format!("không tìm thấy mục {section} ở cấp gốc")),
        [only] => Ok(*only),
        _ => Err(format!(
            "phát hiện nhiều mục gốc trùng tên (không phân biệt hoa/thường) với '{section}' - .NET IConfiguration sẽ ném FormatException"
        )),
    }
}

pub(crate) fn find_root_object_span(text: &str, section: &str) -> Option<(usize, usize)> {
    find_unique_root_object_span(text, section).ok()
}

fn load_from_text(text: &str) -> Result<(usize, usize, Map<String, Value>), String> {
    let (s, e) = find_unique_root_object_span(text, "CacheKeys")?;
    let obj: Map<String, Value> = serde_json::from_str(&text[s..=e])
        .map_err(|e| format!("CacheKeys không phải JSON thuần (có comment/trailing comma?): {e}"))?;
    Ok((s, e, obj))
}

fn load(path: &Path) -> Result<(String, usize, usize, Map<String, Value>), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("không đọc được appsettings của service: {e}"))?;
    let (s, e, obj) = load_from_text(&text)?;
    Ok((text, s, e, obj))
}

pub(crate) fn ensure_regular_file_under_root(root: &Path, target: &Path, label: &str) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(target)
        .map_err(|_| format!("không có {label}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("từ chối {label}: không được là symlink hoặc tệp đặc biệt (bảo vệ R5)"));
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("không canonicalize được root: {e}"))?;
    let canon_target = target
        .canonicalize()
        .map_err(|e| format!("không canonicalize được {label}: {e}"))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(format!("từ chối {label}: đường dẫn thoát ra ngoài root (bảo vệ R5)"));
    }
    Ok(canon_target)
}

pub(crate) fn settings_path(root: &Path, service: &str) -> Result<PathBuf, String> {
    if !Regex::new(r"^[A-Za-z][A-Za-z0-9]*$").unwrap().is_match(service) {
        return Err(format!("--service không hợp lệ '{service}'"));
    }
    let rel = format!("backend/src/Services/{service}/{service}.API/appsettings.json");
    let p = root.join(&rel);
    ensure_regular_file_under_root(root, &p, &rel)
}

pub(crate) fn insert_entry(text: &str, s: usize, e: usize, key: &str, value: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let line_indent = |pos: usize| -> &str {
        let mut safe = pos.min(text.len());
        while safe > 0 && !text.is_char_boundary(safe) {
            safe -= 1;
        }
        let ls = text[..safe].rfind('\n').map_or(0, |p| p + 1);
        let rest = &text[ls..];
        let ws_len = rest.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
        &rest[..ws_len]
    };
    let entry = format!("{}: {}", Value::from(key), Value::from(value));
    let body_end = s + 1 + text[s + 1..e].trim_end().len();
    if body_end == s + 1 {
        let close_indent = line_indent(e);
        let inner = format!("{close_indent}  ");
        return format!("{}{nl}{inner}{entry}{nl}{close_indent}{}", &text[..=s], &text[e..]);
    }
    let indent = line_indent(body_end - 1).to_string();
    format!("{},{nl}{indent}{entry}{}", &text[..body_end], &text[body_end..])
}

fn verify_trusted_merge_script(root: &Path) -> Result<PathBuf, String> {
    let script = ensure_regular_file_under_root(root, &root.join("backend/merge-ocelot.js"), "backend/merge-ocelot.js")?;
    if root.join(".git").exists() {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["status", "--porcelain", "--", "backend/merge-ocelot.js"])
            .output()
            .map_err(|e| format!("không kiểm tra được trạng thái git của merge-ocelot.js: {e}"))?;
        if !out.status.success() || !out.stdout.is_empty() {
            return Err("từ chối chạy --merge khi backend/merge-ocelot.js chưa được git track sạch (bảo vệ R5)".into());
        }
    } else {
        return Err("từ chối chạy --merge ngoài git repository hợp lệ (bảo vệ R5)".into());
    }
    Ok(script)
}

fn run_merge(root: &Path) -> Result<(), String> {
    let script = verify_trusted_merge_script(root)?;
    let out = Command::new("node")
        .arg(&script)
        .current_dir(root)
        .output()
        .map_err(|e| format!("không chạy được node: {e}"))?;
    if !out.status.success() {
        let stderr_clean = redact_secrets(&String::from_utf8_lossy(&out.stderr));
        let first_line = stderr_clean.lines().next().unwrap_or("exit non-zero");
        return Err(format!("merge-ocelot.js thất bại ({first_line})"));
    }
    let prettier_cand = root.join("node_modules/.bin/prettier");
    if prettier_cand.exists() {
        let canon_root = root.canonicalize().map_err(|e| format!("canonicalize root: {e}"))?;
        let canon_prettier = prettier_cand
            .canonicalize()
            .map_err(|e| format!("canonicalize prettier: {e}"))?;
        if !canon_prettier.starts_with(&canon_root) {
            return Err("từ chối chạy prettier trỏ ra ngoài root (bảo vệ R5)".into());
        }
        let ocelot_out = ensure_regular_file_under_root(
            root,
            &root.join("backend/src/ApiGateways/OcelotApiGw/ocelot.json"),
            "backend/src/ApiGateways/OcelotApiGw/ocelot.json",
        )?;
        let p_out = Command::new(&canon_prettier)
            .arg("--write")
            .arg(&ocelot_out)
            .current_dir(root)
            .output()
            .map_err(|e| format!("không chạy được prettier: {e}"))?;
        if !p_out.status.success() {
            return Err("prettier ocelot.json thất bại".into());
        }
    }
    Ok(())
}

pub(crate) fn appsettings_lock_path(settings_file: &Path) -> PathBuf {
    let fname = settings_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("appsettings.json");
    settings_file.with_file_name(format!(".{fname}.cogain.lock"))
}

fn execute(a: Args) -> Result<(), (String, i32)> {
    let inv = |m: String| (m, EXIT_INVALID_ARGS);
    let fail = |m: String| (m, EXIT_FAIL);
    let root = resolve_target_root(a.root.as_deref())?;
    let service = a.service.ok_or_else(|| inv("thiếu --service".into()))?;
    let path = settings_path(&root, &service).map_err(inv)?;
    match a.action.as_str() {
        "list" => {
            let (_text, _s, _e, obj) = load(&path).map_err(fail)?;
            for (k, v) in &obj {
                println!("{k}: {}", v.as_str().map_or_else(|| v.to_string(), str::to_string));
            }
            println!("({} khóa CacheKeys trong {service}.API)", obj.len());
            Ok(())
        }
        "add" => {
            let key = a.key.ok_or_else(|| inv("thiếu --key".into()))?;
            let value = a.value.unwrap_or_default();
            if !Regex::new(r"^[A-Z][A-Za-z0-9]*(/[A-Za-z0-9-]+)*$").unwrap().is_match(&key) {
                return Err(inv(format!("--key không hợp lệ '{key}' (PascalCase, route tùy biến ngăn bằng '/')")));
            }
            if !Regex::new(r"^[A-Za-z0-9_.:-]{0,64}$").unwrap().is_match(&value) {
                return Err(inv(format!("--value không hợp lệ '{value}'")));
            }
            let lock_path = appsettings_lock_path(&path);
            let _guard = acquire_file_lock(&lock_path, 5_000, 15_000)
                .map_err(|e| fail(format!("không khóa được appsettings để ghi nguyên tử: {e}")))?;
            let (text, s, e, obj) = load(&path).map_err(fail)?;
            if obj.keys().any(|k| k.eq_ignore_ascii_case(&key)) {
                return Err(fail(format!("CacheKeys của {service}.API đã có khóa '{key}'")));
            }
            let updated = insert_entry(&text, s, e, &key, &value);
            let (_us, _ue, check) = load_from_text(&updated)
                .map_err(|e| fail(format!("lỗi nội bộ: CacheKeys sau khi chèn không hợp lệ: {e}")))?;
            if check.get(&key).and_then(Value::as_str) != Some(value.as_str()) || check.len() != obj.len() + 1 {
                return Err(fail("lỗi nội bộ: kiểm tra sau khi chèn không khớp".into()));
            }
            atomic_write_bytes(&path, updated.as_bytes())
                .map_err(|e| fail(format!("không ghi nguyên tử được appsettings: {e}")))?;
            drop(_guard);
            println!("✔ Đã thêm CacheKeys:{key} = {value} vào {service}.API");
            if a.merge {
                run_merge(&root).map_err(|e| {
                    fail(format!(
                        "đã lưu appsettings của {service}.API nhưng bước --merge thất bại: {e}"
                    ))
                })?;
                println!("✔ Đã sinh lại backend/src/ApiGateways/OcelotApiGw/ocelot.json");
            }
            Ok(())
        }
        other => Err(inv(format!("action không hợp lệ '{other}' (list|add)"))),
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{HELP}");
        return EXIT_OK;
    }
    match parse_args(args).map_err(|m| (m, EXIT_INVALID_ARGS)).and_then(execute) {
        Ok(()) => EXIT_OK,
        Err((m, code)) => {
            eprintln!("✖ {m}");
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "{\n  \"ConnectionStrings\": { \"Db\": \"x\" },\n  \"CacheKeys\": {\n    \"Job\": \"JOB\",\n    \"Task\": \"TSK\"\n  },\n  \"Nested\": { \"CacheKeys\": { \"Bad\": \"1\" } }\n}\n";

    #[test]
    fn appends_to_root_cache_keys_only() {
        let (s, e) = find_root_object_span(SAMPLE, "CacheKeys").unwrap();
        let out = insert_entry(SAMPLE, s, e, "DeliveryAcceptanceReport", "DAR");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["CacheKeys"]["DeliveryAcceptanceReport"], "DAR");
        assert_eq!(v["Nested"]["CacheKeys"].as_object().unwrap().len(), 1);
        assert!(out.contains("    \"Task\": \"TSK\",\n    \"DeliveryAcceptanceReport\": \"DAR\"\n  },"));
    }

    #[test]
    fn handles_empty_object_and_comments() {
        let text = "{\n  // \"CacheKeys\": {}\n  \"CacheKeys\": {}\n}";
        let (s, e) = find_root_object_span(text, "CacheKeys").unwrap();
        let out = insert_entry(text, s, e, "Job", "JOB");
        let (s2, e2) = find_root_object_span(&out, "CacheKeys").unwrap();
        let m: Map<String, Value> = serde_json::from_str(&out[s2..=e2]).unwrap();
        assert_eq!(m["Job"], "JOB");
    }

    #[test]
    fn rejects_duplicate_ci_root_sections_symlinks_and_handles_comments_around_colon() {
        let dup = "{\n  \"CacheKeys\": { \"Job\": \"J\" },\n  \"cacheKeys\": { \"Task\": \"T\" }\n}";
        let err = find_unique_root_object_span(dup, "CacheKeys").unwrap_err();
        assert!(err.contains("nhiều mục gốc trùng tên"), "unexpected: {err}");

        let commented = "{\n  \"Note\": \"CacheKeys\",\n  \"CacheKeys\" /* route */ : // inline\n  {\n    \"Job\": \"Đ\"\n  }\n}";
        let (s, e) = find_unique_root_object_span(commented, "CacheKeys").unwrap();
        let out = insert_entry(commented, s, e, "Task", "TSK");
        let (s2, e2) = find_unique_root_object_span(&out, "CacheKeys").unwrap();
        let m: Map<String, Value> = serde_json::from_str(&out[s2..=e2]).unwrap();
        assert_eq!(m["Job"], "Đ");
        assert_eq!(m["Task"], "TSK");

        // Unclosed trailing escape never panics
        assert!(find_root_object_span("{\"CacheKeys\\", "CacheKeys").is_none());

        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!("cogain-ocelot-r5-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let outside = std::env::temp_dir().join(format!("cogain-outside-{}.json", std::process::id()));
            fs::write(&outside, "{\"CacheKeys\":{}}").unwrap();
            let api_dir = dir.join("backend/src/Services/Fake/Fake.API");
            fs::create_dir_all(&api_dir).unwrap();
            std::os::unix::fs::symlink(&outside, api_dir.join("appsettings.json")).unwrap();
            let res = settings_path(&dir, "Fake");
            assert!(res.is_err(), "symlink appsettings must be rejected by R5 defense");
            let _ = fs::remove_file(&outside);
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

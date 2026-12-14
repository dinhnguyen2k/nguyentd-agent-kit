//! Khoảng hở có kiểm soát cho R5: đọc/ghi DUY NHẤT mục `CacheKeys` trong appsettings.json của
//! `<Svc>.API` để khai báo route Ocelot (backend/merge-ocelot.js sinh ocelot.json từ CacheKeys).
//! Không bao giờ in phần còn lại của appsettings (connection string, secret).

use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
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

/// Vị trí `{` và `}` của object `section` ở cấp gốc; bỏ qua chuỗi và comment.
/// Dùng chung cho các lane R5 chỉ được chạm đúng một mục cố định của appsettings.
pub(crate) fn find_root_object_span(text: &str, section: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let (mut i, mut depth, mut start, mut last_str): (usize, i32, Option<usize>, Option<(usize, usize)>) = (0, 0, None, None);
    while i < b.len() {
        match b[i] {
            b'"' => {
                let s = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                last_str = Some((s + 1, i));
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
            b'{' | b'[' => {
                if b[i] == b'{' && depth == 1 && start.is_none() {
                    let is_key = last_str.is_some_and(|(s, e)| &text[s..e] == section && text[e + 1..i].trim() == ":");
                    if is_key {
                        start = Some(i);
                    }
                }
                depth += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                if depth == 1 {
                    if let Some(s) = start {
                        return Some((s, i));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn load(path: &Path) -> Result<(String, usize, usize, Map<String, Value>), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("không đọc được appsettings của service: {e}"))?;
    let (s, e) = find_root_object_span(&text, "CacheKeys").ok_or("không tìm thấy mục CacheKeys ở cấp gốc")?;
    let obj: Map<String, Value> = serde_json::from_str(&text[s..=e])
        .map_err(|e| format!("CacheKeys không phải JSON thuần (có comment/trailing comma?): {e}"))?;
    Ok((text, s, e, obj))
}

pub(crate) fn settings_path(root: &Path, service: &str) -> Result<PathBuf, String> {
    if !Regex::new(r"^[A-Za-z][A-Za-z0-9]*$").unwrap().is_match(service) {
        return Err(format!("--service không hợp lệ '{service}'"));
    }
    let p = root.join("backend/src/Services").join(service).join(format!("{service}.API")).join("appsettings.json");
    if p.is_file() { Ok(p) } else { Err(format!("không có backend/src/Services/{service}/{service}.API/appsettings.json")) }
}

pub(crate) fn insert_entry(text: &str, s: usize, e: usize, key: &str, value: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let line_indent = |pos: usize| -> &str {
        let ls = text[..pos].rfind('\n').map_or(0, |p| p + 1);
        let line = &text[ls..];
        &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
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

fn run_merge(root: &Path) -> Result<(), String> {
    let st = Command::new("node").arg("backend/merge-ocelot.js").current_dir(root).status().map_err(|e| format!("không chạy được node: {e}"))?;
    if !st.success() {
        return Err("merge-ocelot.js thất bại".into());
    }
    let prettier = root.join("node_modules/.bin/prettier");
    if prettier.is_file() {
        let st = Command::new(prettier).args(["--write", "backend/src/ApiGateways/OcelotApiGw/ocelot.json"]).current_dir(root).status().map_err(|e| format!("không chạy được prettier: {e}"))?;
        if !st.success() {
            return Err("prettier ocelot.json thất bại".into());
        }
    }
    Ok(())
}

fn execute(a: Args) -> Result<(), (String, i32)> {
    let inv = |m: String| (m, EXIT_INVALID_ARGS);
    let fail = |m: String| (m, EXIT_FAIL);
    let root = resolve_target_root(a.root.as_deref())?;
    let service = a.service.ok_or_else(|| inv("thiếu --service".into()))?;
    let path = settings_path(&root, &service).map_err(inv)?;
    let (text, s, e, obj) = load(&path).map_err(fail)?;
    match a.action.as_str() {
        "list" => {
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
            if obj.keys().any(|k| k.eq_ignore_ascii_case(&key)) {
                return Err(fail(format!("CacheKeys của {service}.API đã có khóa '{key}'")));
            }
            let updated = insert_entry(&text, s, e, &key, &value);
            let (us, ue) = find_root_object_span(&updated, "CacheKeys").ok_or_else(|| fail("lỗi nội bộ: mất CacheKeys sau khi chèn".into()))?;
            let check: Map<String, Value> = serde_json::from_str(&updated[us..=ue]).map_err(|e| fail(format!("lỗi nội bộ: CacheKeys sau khi chèn không hợp lệ: {e}")))?;
            if check.get(&key).and_then(Value::as_str) != Some(value.as_str()) || check.len() != obj.len() + 1 {
                return Err(fail("lỗi nội bộ: kiểm tra sau khi chèn không khớp".into()));
            }
            fs::write(&path, updated).map_err(|e| fail(format!("không ghi được appsettings: {e}")))?;
            println!("✔ Đã thêm CacheKeys:{key} = {value} vào {service}.API");
            if a.merge {
                run_merge(&root).map_err(fail)?;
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
}

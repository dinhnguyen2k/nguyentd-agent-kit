//! Khoảng hở có kiểm soát cho R5: đọc/ghi DUY NHẤT mục `RequiredServiceVersions` trong
//! appsettings.json của `<Svc>.API` (sàn version gRPC mà job CI `check-version` kiểm tra).
//! Không bao giờ in phần còn lại của appsettings (connection string, secret).

use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use crate::ocelot_keys::{find_root_object_span, insert_entry, settings_path};
use regex::Regex;
use serde_json::{Map, Value};
use std::fs;

const SECTION: &str = "RequiredServiceVersions";

const HELP: &str = "cogain-fast service-versions - Đọc/sửa sàn RequiredServiceVersions mà không lộ appsettings

Cách dùng:
  cogain-fast service-versions list --service <Svc>
  cogain-fast service-versions set  --service <Svc> --dependency <Dep> --version <x.y.z>

  --service     Service gọi (thư mục trong backend/src/Services); tệp: <Svc>/<Svc>.API/appsettings.json
  --dependency  Service bị gọi qua gRPC (ví dụ HR, MasterData); chưa có thì thêm mới
  --version     Version tối thiểu dạng x.y.z; từ chối hạ thấp hơn sàn hiện tại
  --root        Thư mục gốc repo (mặc định tự dò)

Tra tag mới nhất: git tag -l \"<service>-api-v*\" | sort -V | tail -1.
Chỉ in/ghi mục RequiredServiceVersions; mọi mục khác của appsettings giữ nguyên và không bao giờ được in ra.";

struct Args {
    action: String,
    service: Option<String>,
    dependency: Option<String>,
    version: Option<String>,
    root: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut it = args.iter();
    let action = it.next().cloned().ok_or("thiếu action (list|set)")?;
    let mut out = Args { action, service: None, dependency: None, version: None, root: None };
    while let Some(a) = it.next() {
        let mut take = || it.next().cloned().ok_or(format!("thiếu giá trị cho {a}"));
        match a.as_str() {
            "--service" => out.service = Some(take()?),
            "--dependency" => out.dependency = Some(take()?),
            "--version" => out.version = Some(take()?),
            "--root" => out.root = Some(take()?),
            other => return Err(format!("tham số không hợp lệ '{other}'")),
        }
    }
    Ok(out)
}

fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.split('.').map(|p| p.parse::<u64>().ok());
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

/// Khoảng nội dung (không gồm dấu nháy) của giá trị chuỗi gán cho `key` ở cấp 1 của object `[s, e]`.
fn member_string_value_span(text: &str, s: usize, e: usize, key: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let (mut i, mut depth, mut last_str, mut expect_value) = (s + 1, 0i32, None::<(usize, usize)>, false);
    while i < e {
        match b[i] {
            b'"' => {
                let start = i + 1;
                i += 1;
                while i < e && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                if expect_value {
                    return Some((start, i));
                }
                last_str = Some((start, i));
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < e && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < e && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b':' if depth == 0 => expect_value = last_str.is_some_and(|(ks, ke)| &text[ks..ke] == key),
            b'{' | b'[' => {
                if expect_value {
                    return None;
                }
                depth += 1;
            }
            b'}' | b']' => depth -= 1,
            c if expect_value && !c.is_ascii_whitespace() => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Trả nội dung appsettings sau khi đặt sàn `dependency = version`; None nếu không đổi.
fn apply_set(text: &str, dependency: &str, version: &str) -> Result<Option<String>, String> {
    let (s, e) = find_root_object_span(text, SECTION).ok_or("không tìm thấy mục RequiredServiceVersions ở cấp gốc")?;
    let obj = section_map(text, s, e)?;
    let target = parse_version(version).ok_or(format!("--version không hợp lệ '{version}' (x.y.z)"))?;
    let updated = match obj.get(dependency) {
        Some(current) => {
            let current = current.as_str().ok_or(format!("{SECTION}:{dependency} không phải chuỗi"))?;
            let floor = parse_version(current).ok_or(format!("{SECTION}:{dependency} hiện tại không phải x.y.z"))?;
            if target == floor {
                return Ok(None);
            }
            if target < floor {
                return Err(format!("từ chối hạ sàn {dependency} từ {current} xuống {version}"));
            }
            let (vs, ve) = member_string_value_span(text, s, e, dependency)
                .ok_or(format!("không định vị được giá trị {SECTION}:{dependency}"))?;
            format!("{}{version}{}", &text[..vs], &text[ve..])
        }
        None => {
            if obj.keys().any(|k| k.eq_ignore_ascii_case(dependency)) {
                return Err(format!("{SECTION} đã có khóa khác hoa/thường với '{dependency}'"));
            }
            insert_entry(text, s, e, dependency, version)
        }
    };
    let (us, ue) = find_root_object_span(&updated, SECTION).ok_or("lỗi nội bộ: mất RequiredServiceVersions sau khi sửa")?;
    let check = section_map(&updated, us, ue)?;
    let expected_len = obj.len() + usize::from(!obj.contains_key(dependency));
    if check.get(dependency).and_then(Value::as_str) != Some(version) || check.len() != expected_len {
        return Err("lỗi nội bộ: kiểm tra sau khi sửa không khớp".into());
    }
    Ok(Some(updated))
}

fn section_map(text: &str, s: usize, e: usize) -> Result<Map<String, Value>, String> {
    serde_json::from_str(&text[s..=e])
        .map_err(|err| format!("RequiredServiceVersions không phải JSON thuần (có comment/trailing comma?): {err}"))
}

fn execute(a: Args) -> Result<(), (String, i32)> {
    let inv = |m: String| (m, EXIT_INVALID_ARGS);
    let fail = |m: String| (m, EXIT_FAIL);
    let root = resolve_target_root(a.root.as_deref())?;
    let service = a.service.ok_or_else(|| inv("thiếu --service".into()))?;
    let path = settings_path(&root, &service).map_err(inv)?;
    let text = fs::read_to_string(&path).map_err(|e| fail(format!("không đọc được appsettings của service: {e}")))?;
    match a.action.as_str() {
        "list" => {
            let (s, e) = find_root_object_span(&text, SECTION)
                .ok_or_else(|| fail("không tìm thấy mục RequiredServiceVersions ở cấp gốc".into()))?;
            let obj = section_map(&text, s, e).map_err(fail)?;
            for (k, v) in &obj {
                println!("{k}: {}", v.as_str().map_or_else(|| v.to_string(), str::to_string));
            }
            println!("({} sàn version trong {service}.API)", obj.len());
            Ok(())
        }
        "set" => {
            let dependency = a.dependency.ok_or_else(|| inv("thiếu --dependency".into()))?;
            let version = a.version.ok_or_else(|| inv("thiếu --version".into()))?;
            if !Regex::new(r"^[A-Z][A-Za-z0-9]*$").unwrap().is_match(&dependency) {
                return Err(inv(format!("--dependency không hợp lệ '{dependency}' (PascalCase)")));
            }
            if parse_version(&version).is_none() {
                return Err(inv(format!("--version không hợp lệ '{version}' (x.y.z)")));
            }
            match apply_set(&text, &dependency, &version).map_err(fail)? {
                None => println!("= {service}.API đã có {SECTION}:{dependency} = {version}"),
                Some(updated) => {
                    fs::write(&path, updated).map_err(|e| fail(format!("không ghi được appsettings: {e}")))?;
                    println!("✔ Đã đặt {SECTION}:{dependency} = {version} cho {service}.API");
                }
            }
            Ok(())
        }
        other => Err(inv(format!("action không hợp lệ '{other}' (list|set)"))),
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

    const SAMPLE: &str = "{\n  \"ConnectionStrings\": { \"HR\": \"Host=x\" },\n  // \"RequiredServiceVersions\": {}\n  \"RequiredServiceVersions\": {\n    \"HR\": \"1.2.71\",\n    \"ServiceDesk\": \"1.0.9\"\n  },\n  \"Nested\": { \"RequiredServiceVersions\": { \"HR\": \"0.0.1\" } }\n}\n";

    fn parse(text: &str) -> Value {
        let without_comment: String = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
        serde_json::from_str(&without_comment).unwrap()
    }

    #[test]
    fn bumps_only_root_section_value() {
        let out = apply_set(SAMPLE, "HR", "1.3.0").unwrap().unwrap();
        let v = parse(&out);
        assert_eq!(v["RequiredServiceVersions"]["HR"], "1.3.0");
        assert_eq!(v["ConnectionStrings"]["HR"], "Host=x");
        assert_eq!(v["Nested"]["RequiredServiceVersions"]["HR"], "0.0.1");
        assert_eq!(out.len(), SAMPLE.len() - 1);
    }

    #[test]
    fn rejects_downgrade_and_keeps_same_version() {
        assert!(apply_set(SAMPLE, "HR", "1.2.9").unwrap_err().contains("từ chối hạ sàn"));
        assert!(apply_set(SAMPLE, "HR", "1.2.71").unwrap().is_none());
    }

    #[test]
    fn inserts_missing_dependency() {
        let out = apply_set(SAMPLE, "MasterData", "1.3.0").unwrap().unwrap();
        let v = parse(&out);
        assert_eq!(v["RequiredServiceVersions"]["MasterData"], "1.3.0");
        assert_eq!(v["RequiredServiceVersions"]["ServiceDesk"], "1.0.9");
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(apply_set(SAMPLE, "ServiceDesk", "1.0.10").unwrap().is_some());
        assert!(parse_version("1.2").is_none() && parse_version("1.2.3.4").is_none());
    }
}

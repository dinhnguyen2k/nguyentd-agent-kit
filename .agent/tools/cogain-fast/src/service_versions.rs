//! Khoảng hở có kiểm soát cho R5: đọc/ghi DUY NHẤT mục `RequiredServiceVersions` trong
//! appsettings.json của `<Svc>.API` (sàn version gRPC mà job CI `check-version` kiểm tra).
//! Không bao giờ in phần còn lại của appsettings (connection string, secret).

use crate::common::{
    acquire_file_lock, atomic_write_bytes, resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS,
    EXIT_OK,
};
use crate::ocelot_keys::{
    appsettings_lock_path, find_unique_root_object_span, insert_entry, settings_path,
};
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

fn parse_strict_component(seg: &str) -> Option<u32> {
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if seg.len() > 1 && seg.starts_with('0') {
        return None;
    }
    let val: u64 = seg.parse().ok()?;
    if val > i32::MAX as u64 {
        return None;
    }
    Some(val as u32)
}

fn parse_version(raw: &str) -> Option<(u32, u32, u32)> {
    let mut parts = raw.split('.');
    let v = (
        parse_strict_component(parts.next()?)?,
        parse_strict_component(parts.next()?)?,
        parse_strict_component(parts.next()?)?,
    );
    parts.next().is_none().then_some(v)
}

/// Phân tích sàn hiện có trong appsettings (chấp nhận cả `x.y.z.w` của System.Version hoặc `x.y.z-rc.1`
/// để không rơi vào bế tắc R5; bản `-pre` có bậc `is_release = 0 < 1` nên nâng lên `x.y.z` luôn hợp lệ).
fn parse_existing_floor(raw: &str) -> Option<(u32, u32, u32, u32, u8)> {
    let (core, has_pre) = match raw.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, true),
        Some(_) => return None,
        None => (raw.split('+').next().unwrap_or(raw), false),
    };
    let segs: Vec<&str> = core.split('.').collect();
    if segs.len() != 3 && segs.len() != 4 {
        return None;
    }
    let parse_loose = |s: &str| -> Option<u32> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: u64 = s.parse().ok()?;
        (v <= i32::MAX as u64).then_some(v as u32)
    };
    let a = parse_loose(segs[0])?;
    let b = parse_loose(segs[1])?;
    let c = parse_loose(segs[2])?;
    let d = if segs.len() == 4 { parse_loose(segs[3])? } else { 0 };
    let is_release = if has_pre { 0 } else { 1 };
    Some((a, b, c, d, is_release))
}

/// Khoảng nội dung (không gồm dấu nháy) của giá trị chuỗi gán cho `key` ở cấp 1 của object `[s, e]`.
fn member_string_value_span(text: &str, s: usize, e: usize, key: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let (mut i, mut depth, mut last_key, mut after_colon, mut expect_value) =
        (s + 1, 0i32, None::<(usize, usize)>, false, false);
    while i < e {
        match b[i] {
            b'"' => {
                let start = i + 1;
                i += 1;
                while i < e && b[i] != b'"' {
                    i = (i + if b[i] == b'\\' { 2 } else { 1 }).min(e);
                }
                if i < e && b[i] == b'"' {
                    if expect_value {
                        return Some((start, i));
                    }
                    if depth == 0 && !after_colon {
                        last_key = Some((start, i));
                    }
                }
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
            b':' if depth == 0 && !after_colon => {
                after_colon = true;
                expect_value = last_key
                    .and_then(|(ks, ke)| text.get(ks..ke))
                    .is_some_and(|k| k == key);
            }
            b',' if depth == 0 => {
                after_colon = false;
                last_key = None;
                expect_value = false;
            }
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
    let (s, e) = find_unique_root_object_span(text, SECTION)?;
    let obj = section_map(text, s, e)?;
    let (ta, tb, tc) = parse_version(version).ok_or(format!("--version không hợp lệ '{version}' (x.y.z chuẩn SemVer)"))?;
    let canon_version = format!("{ta}.{tb}.{tc}");
    let target_tuple = (ta, tb, tc, 0u32, 1u8);
    let updated = match obj.get(dependency) {
        Some(current) => {
            let current = current.as_str().ok_or(format!("{SECTION}:{dependency} không phải chuỗi"))?;
            let floor = parse_existing_floor(current)
                .ok_or(format!("{SECTION}:{dependency} hiện tại '{current}' không phải version hợp lệ"))?;
            if target_tuple == floor && current == canon_version {
                return Ok(None);
            }
            if target_tuple < floor {
                return Err(format!("từ chối hạ sàn {dependency} từ {current} xuống {canon_version}"));
            }
            let (vs, ve) = member_string_value_span(text, s, e, dependency)
                .ok_or(format!("không định vị được giá trị {SECTION}:{dependency}"))?;
            format!("{}{canon_version}{}", &text[..vs], &text[ve..])
        }
        None => {
            if obj.keys().any(|k| k.eq_ignore_ascii_case(dependency)) {
                return Err(format!("{SECTION} đã có khóa khác hoa/thường với '{dependency}'"));
            }
            insert_entry(text, s, e, dependency, &canon_version)
        }
    };
    let (us, ue) = find_unique_root_object_span(&updated, SECTION)
        .map_err(|e| format!("lỗi nội bộ: mất RequiredServiceVersions sau khi sửa ({e})"))?;
    let check = section_map(&updated, us, ue)?;
    let expected_len = obj.len() + usize::from(!obj.contains_key(dependency));
    if check.get(dependency).and_then(Value::as_str) != Some(canon_version.as_str()) || check.len() != expected_len {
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
    match a.action.as_str() {
        "list" => {
            let text = fs::read_to_string(&path).map_err(|e| fail(format!("không đọc được appsettings của service: {e}")))?;
            let (s, e) = find_unique_root_object_span(&text, SECTION).map_err(fail)?;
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
                return Err(inv(format!("--version không hợp lệ '{version}' (x.y.z chuẩn SemVer, không số 0 đầu hoặc dấu '+')")));
            }
            let lock_path = appsettings_lock_path(&path);
            let _guard = acquire_file_lock(&lock_path, 5_000, 15_000)
                .map_err(|e| fail(format!("không khóa được appsettings để ghi nguyên tử: {e}")))?;
            let text = fs::read_to_string(&path).map_err(|e| fail(format!("không đọc được appsettings của service: {e}")))?;
            match apply_set(&text, &dependency, &version).map_err(fail)? {
                None => println!("= {service}.API đã có {SECTION}:{dependency} = {version}"),
                Some(updated) => {
                    atomic_write_bytes(&path, updated.as_bytes())
                        .map_err(|e| fail(format!("không ghi nguyên tử được appsettings: {e}")))?;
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
        // Strict SemVer: reject '+' sign, leading zeros, and > i32::MAX
        assert!(parse_version("+1.3.0").is_none());
        assert!(parse_version("01.3.0").is_none());
        assert!(parse_version("1.03.0").is_none());
        assert!(parse_version("3000000000.0.0").is_none());
        // Forgiving existing floor: upgrade 4-part System.Version or pre-release without R5 deadlock
        let rc_sample = "{\"RequiredServiceVersions\":{\"HR\":\"1.3.0-rc.1\",\"MasterData\":\"1.2.3.0\"}}";
        let upgraded = apply_set(rc_sample, "HR", "1.3.0").unwrap().unwrap();
        assert!(upgraded.contains("\"HR\":\"1.3.0\""));
        let upgraded2 = apply_set(&upgraded, "MasterData", "1.2.4").unwrap().unwrap();
        assert!(upgraded2.contains("\"MasterData\":\"1.2.4\""));
    }
}

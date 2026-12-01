use crate::common::{
    canonical_json, resolve_target_root, sha256_hex, to_posix_rel, EXIT_FAIL, EXIT_OK,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn normalize_slash(s: &str) -> String {
    s.replace('\\', "/").trim().trim_start_matches("./").to_string()
}

pub fn digest_ui_evidence(payload: &Value) -> String {
    let cloned = if let Some(obj) = payload.as_object() {
        let mut copy = obj.clone();
        copy.remove("digest");
        copy.remove("signature");
        Value::Object(copy)
    } else {
        payload.clone()
    };
    sha256_hex(canonical_json(&cloned).as_bytes())
}

pub fn compute_ui_source_identity(root: &Path, source_paths: &[String]) -> String {
    let mut normalized: BTreeSet<String> = BTreeSet::new();
    for p in source_paths {
        let rel = normalize_slash(p);
        if !rel.is_empty() {
            normalized.insert(rel);
        }
    }
    let mut records: Vec<Value> = Vec::new();
    for rel in normalized {
        let abs = root.join(&rel);
        let hash = match fs::read(&abs) {
            Ok(bytes) => json!(sha256_hex(&bytes)),
            Err(_) => Value::Null,
        };
        records.push(json!({ "path": rel, "sha256": hash }));
    }
    sha256_hex(canonical_json(&Value::Array(records)).as_bytes())
}

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFFFFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB88320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(tag);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(&crc_input).to_be_bytes());
}

pub fn make_valid_test_png(width: u32, height: u32) -> Vec<u8> {
    let w = width.max(1);
    let h = height.max(1);
    let mut out = vec![137u8, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    let stride = 1 + (w as usize) * 4;
    let raw_len = stride * (h as usize);
    let raw = vec![0u8; raw_len];
    let mut zlib = Vec::new();
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_last = offset + chunk_len >= raw.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    push_png_chunk(&mut out, b"IDAT", &zlib);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

pub fn check_valid_png(abs_path: &Path, root: &Path) -> Result<(u32, u32), String> {
    let meta = fs::symlink_metadata(abs_path)
        .map_err(|_| format!("Screenshot không tồn tại: {}", to_posix_rel(root, abs_path)))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "Screenshot không được là symlink: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "Screenshot không phải tệp thường: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    let bytes = fs::read(abs_path)
        .map_err(|e| format!("Không đọc được PNG {}: {e}", to_posix_rel(root, abs_path)))?;
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(format!(
            "Screenshot sai PNG header: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    if &bytes[12..16] != b"IHDR" {
        return Err(format!(
            "Screenshot thiếu chunk IHDR: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 {
        return Err(format!(
            "Screenshot PNG kích thước không hợp lệ ({w}x{h}): {}",
            to_posix_rel(root, abs_path)
        ));
    }
    Ok((w, h))
}

fn is_safe_screenshot_rel(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let s = normalize_slash(raw);
    if s.is_empty() || s.starts_with('/') || s.contains("..") {
        return Err(format!("Đường dẫn screenshot phải relative trong repo: {raw}"));
    }
    let abs = root.join(&s);
    Ok(abs)
}

pub fn validate_ui_evidence_plan(root: &Path, plan: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = plan.as_object() else {
        errors.push("ui-evidence plan phải là JSON object".to_string());
        return errors;
    };
    let routes = obj.get("routes").and_then(|v| v.as_array());
    if routes.map(|a| a.is_empty()).unwrap_or(true) {
        errors.push("ui-evidence plan thiếu `routes`".to_string());
    }
    if let Some(paths) = obj.get("source_paths").and_then(|v| v.as_array()) {
        for p in paths {
            if let Some(rel) = p.as_str() {
                if !root.join(normalize_slash(rel)).exists() {
                    errors.push(format!("Plan source_path không tồn tại: {rel}"));
                }
            }
        }
    }
    if let Some(vp) = obj.get("viewports").and_then(|v| v.as_array()) {
        if vp.is_empty() {
            errors.push("ui-evidence plan `viewports` rỗng".to_string());
        }
    }
    errors
}

pub fn validate_ui_evidence(root: &Path, evidence: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = evidence.as_object() else {
        errors.push("ui-evidence phải là JSON object".to_string());
        return errors;
    };

    let status = obj
        .get("status")
        .or_else(|| obj.get("gate_status"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !matches!(status, "pass" | "PASS" | "ok" | "OK") {
        errors.push(format!("ui-evidence status không đạt (`{status}`)"));
    }

    if let Some(expected_digest) = obj.get("digest").and_then(|v| v.as_str()) {
        let actual = digest_ui_evidence(evidence);
        if actual != expected_digest {
            errors.push(format!(
                "ui-evidence digest mismatch (expected {expected_digest}, got {actual})"
            ));
        }
    }

    if let Some(src_arr) = obj.get("source_paths").and_then(|v| v.as_array()) {
        let paths: Vec<String> = src_arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        if let Some(expected_id) = obj.get("source_identity").and_then(|v| v.as_str()) {
            let actual_id = compute_ui_source_identity(root, &paths);
            if actual_id != expected_id {
                errors.push("ui-evidence source_identity bị stale so với file thực tế".to_string());
            }
        }
    }

    if let Some(console_errs) = obj.get("console_errors").and_then(|v| v.as_u64()) {
        if console_errs > 0 {
            errors.push(format!("ui-evidence còn {console_errs} console_errors"));
        }
    }
    if let Some(page_errs) = obj.get("page_errors").and_then(|v| v.as_u64()) {
        if page_errs > 0 {
            errors.push(format!("ui-evidence còn {page_errs} page_errors"));
        }
    }
    if let Some(failed_reqs) = obj.get("failed_requests").and_then(|v| v.as_u64()) {
        if failed_reqs > 0 {
            errors.push(format!("ui-evidence còn {failed_reqs} failed_requests"));
        }
    }

    let mut checked_screenshots = 0usize;
    if let Some(shots) = obj.get("screenshots").and_then(|v| v.as_array()) {
        for item in shots {
            let rel = if let Some(s) = item.as_str() {
                s
            } else if let Some(s) = item.get("path").and_then(|v| v.as_str()) {
                s
            } else {
                errors.push("ui-evidence screenshot entry thiếu `path`".to_string());
                continue;
            };
            match is_safe_screenshot_rel(root, rel) {
                Ok(abs) => match check_valid_png(&abs, root) {
                    Ok(_) => checked_screenshots += 1,
                    Err(e) => errors.push(e),
                },
                Err(e) => errors.push(e),
            }
        }
    }
    if let Some(checks) = obj.get("checks").and_then(|v| v.as_array()) {
        for chk in checks {
            if let Some(pass) = chk.get("passed").and_then(|v| v.as_bool()) {
                if !pass {
                    let name = chk.get("name").and_then(|v| v.as_str()).unwrap_or("check");
                    errors.push(format!("ui-evidence check `{name}` failed"));
                }
            }
            if let Some(shot) = chk.get("screenshot").and_then(|v| v.as_str()) {
                match is_safe_screenshot_rel(root, shot) {
                    Ok(abs) => match check_valid_png(&abs, root) {
                        Ok(_) => checked_screenshots += 1,
                        Err(e) => errors.push(e),
                    },
                    Err(e) => errors.push(e),
                }
            }
        }
    }
    if checked_screenshots == 0
        && obj
            .get("require_screenshots")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
        && obj.get("screenshots").is_some()
    {
        errors.push("ui-evidence chưa có screenshot PNG hợp lệ".to_string());
    }

    if let Some(plan) = obj.get("plan") {
        errors.extend(validate_ui_evidence_plan(root, plan));
    }

    errors
}

pub fn validate_ui_evidence_files(root: &Path, paths: &[String]) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for p in paths {
        let abs = if Path::new(p).is_absolute() {
            PathBuf::from(p)
        } else {
            root.join(p)
        };
        let meta = match fs::symlink_metadata(&abs) {
            Ok(m) => m,
            Err(_) => {
                errors.push(format!("Không tìm thấy tệp evidence: {p}"));
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            errors.push(format!("Evidence không được là symlink: {p}"));
            continue;
        }
        let Ok(raw) = fs::read_to_string(&abs) else {
            errors.push(format!("Không đọc được tệp evidence: {p}"));
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            errors.push(format!("Tệp evidence không phải JSON hợp lệ: {p}"));
            continue;
        };
        errors.extend(validate_ui_evidence(root, &val));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast validate-ui-evidence - Xác thực JSON evidence & PNG từ UI Playwright gate\n\nDùng:\n  cogain-fast validate-ui-evidence [--root <dir>] <evidence1.json> [evidence2.json...]"
        );
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            s if !s.starts_with("--") => files.push(s.to_string()),
            _ => {}
        }
        i += 1;
    }

    if files.is_empty() {
        eprintln!("Thiếu đường dẫn tệp evidence JSON.");
        return EXIT_FAIL;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("{msg}");
            return code;
        }
    };

    match validate_ui_evidence_files(&root, &files) {
        Ok(()) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "validatedFiles": files.len()
                }))
                .unwrap()
            );
            EXIT_OK
        }
        Err(errs) => {
            for e in &errs {
                eprintln!("✖ {e}");
            }
            EXIT_FAIL
        }
    }
}

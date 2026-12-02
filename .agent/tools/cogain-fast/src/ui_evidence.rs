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

pub fn make_valid_test_webm() -> Vec<u8> {
    vec![
        0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x42, 0xF7, 0x81, 0x01, 0x42, 0xF2,
        0x81, 0x04, 0x42, 0xF3, 0x81, 0x08, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x42, 0x87,
        0x81, 0x02, 0x42, 0x85, 0x81, 0x02,
    ]
}

pub fn check_valid_webm(abs_path: &Path, root: &Path) -> Result<(u64, String), String> {
    let meta = fs::symlink_metadata(abs_path)
        .map_err(|_| format!("Video đối soát không tồn tại: {}", to_posix_rel(root, abs_path)))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "Video đối soát không được là symlink: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "Video đối soát không phải tệp thường: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    let bytes = fs::read(abs_path)
        .map_err(|e| format!("Không đọc được video {}: {e}", to_posix_rel(root, abs_path)))?;
    if bytes.len() < 4 || &bytes[0..4] != b"\x1A\x45\xDF\xA3" {
        return Err(format!(
            "Video đối soát sai định dạng WebM/EBML header: {}",
            to_posix_rel(root, abs_path)
        ));
    }
    let digest = sha256_hex(&bytes);
    Ok((bytes.len() as u64, digest))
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
    validate_ui_evidence_with_base(root, evidence, None)
}

pub fn validate_ui_evidence_with_base(
    root: &Path,
    evidence: &Value,
    artifact_base: Option<&Path>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = evidence.as_object() else {
        errors.push("ui-evidence phải là JSON object".to_string());
        return errors;
    };

    let kind = obj.get("kind").and_then(|v| v.as_str());
    if kind == Some("plan") {
        return validate_ui_evidence_plan(root, evidence);
    }
    if kind == Some("review") {
        let dec = obj.get("decision").and_then(|v| v.as_str()).unwrap_or("");
        if dec != "PASS" {
            errors.push(format!("ui-evidence review decision không đạt (`{dec}`)"));
        }
        if obj
            .get("reviewed_images")
            .and_then(|v| v.as_array())
            .map(|a| a.is_empty())
            .unwrap_or(true)
        {
            errors.push("ui-evidence review thiếu `reviewed_images`".to_string());
        }
        let rev_vid = obj
            .get("reviewed_video")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if rev_vid.len() != 64 || !rev_vid.chars().all(|c| c.is_ascii_hexdigit()) {
            errors.push("ui-evidence review thiếu `reviewed_video` SHA-256 hợp lệ".to_string());
        }
        if dec == "PASS" {
            if let Some(fnds) = obj.get("findings").and_then(|v| v.as_array()) {
                for f in fnds {
                    let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
                    let cat = f.get("category").and_then(|v| v.as_str()).unwrap_or("");
                    if matches!(sev, "critical" | "major") && cat != "taste" {
                        errors.push(format!(
                            "ui-evidence review PASS nhưng còn finding `{sev}/{cat}` chưa xử lý."
                        ));
                    }
                }
            }
            if let Some(unres) = obj.get("unresolved_signals").and_then(|v| v.as_array()) {
                if !unres.is_empty() {
                    errors.push(format!(
                        "ui-evidence review PASS nhưng còn {} `unresolved_signals`.",
                        unres.len()
                    ));
                }
            }
        }
        if let Some(expected_digest) = obj.get("digest").and_then(|v| v.as_str()) {
            let actual = digest_ui_evidence(evidence);
            if actual != expected_digest {
                errors.push(format!(
                    "ui-evidence review digest mismatch (expected {expected_digest}, got {actual})"
                ));
            }
        }
        return errors;
    }

    if kind != Some("capture") {
        let status = obj
            .get("status")
            .or_else(|| obj.get("gate_status"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !matches!(status, "pass" | "PASS" | "ok" | "OK") {
            errors.push(format!("ui-evidence status không đạt (`{status}`)"));
        }
    } else {
        if let Some(unmet) = obj.get("unmet_preconditions").and_then(|v| v.as_array()) {
            if !unmet.is_empty() {
                errors.push("ui-evidence capture còn `unmet_preconditions`".to_string());
            }
        }
        if let (Some(sb), Some(sa)) = (obj.get("source_before"), obj.get("source_after")) {
            if sb != sa {
                errors.push("ui-evidence source thay đổi trong lúc capture".to_string());
            }
        }
        if let Some(sa_obj) = obj.get("source_after").and_then(|v| v.as_object()) {
            if let (Some(paths_arr), Some(fp)) = (
                sa_obj.get("source_paths").and_then(|v| v.as_array()),
                sa_obj.get("source_fingerprint").and_then(|v| v.as_str()),
            ) {
                let paths: Vec<String> = paths_arr
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                if !paths.is_empty() {
                    let current = crate::contracts::compute_source_identity(root, &paths, None);
                    if current.get("source_fingerprint").and_then(|v| v.as_str()) != Some(fp) {
                        errors.push("ui-evidence source_after bị stale so với mã nguồn hiện tại".to_string());
                    }
                }
            }
        }
        if let Some(srv_errs) = obj
            .get("runtime_errors")
            .and_then(|v| v.get("serverErrors"))
            .and_then(|v| v.as_array())
        {
            if !srv_errs.is_empty() {
                errors.push(format!("ui-evidence capture còn {} serverErrors", srv_errs.len()));
            }
        }
        if let Some(cc) = obj
            .get("runtime_errors")
            .and_then(|v| v.get("consoleCounts"))
            .and_then(|v| v.as_object())
        {
            let cerr = cc.get("error").and_then(|v| v.as_u64()).unwrap_or(0);
            let perr = cc.get("pageerror").and_then(|v| v.as_u64()).unwrap_or(0);
            if cerr > 0 || perr > 0 {
                errors.push(format!(
                    "ui-evidence capture còn lỗi runtime consoleCounts (error={cerr}, pageerror={perr})"
                ));
            }
        }
        let captures_arr = obj.get("captures").and_then(|v| v.as_array());
        if captures_arr.map(|c| c.is_empty()).unwrap_or(true) {
            errors.push("ui-evidence capture thiếu `captures` không rỗng".to_string());
        }
        if let Some(captures) = captures_arr {
            for cap in captures {
                if let Some(img) = cap.get("image").and_then(|v| v.as_str()) {
                    let rel = normalize_slash(img);
                    if rel.is_empty() || rel.starts_with('/') || rel.contains("..") {
                        errors.push(format!("Đường dẫn capture image phải relative: {img}"));
                    } else {
                        let abs_img = match artifact_base {
                            Some(base) if base.join(&rel).exists() => base.join(&rel),
                            _ => root.join(&rel),
                        };
                        if let Err(e) = check_valid_png(&abs_img, root) {
                            errors.push(e);
                        } else if let Some(exp_img_dig) = cap.get("image_digest").and_then(|v| v.as_str()) {
                            if let Ok(bytes) = fs::read(&abs_img) {
                                let actual_img_dig = sha256_hex(&bytes);
                                if actual_img_dig != exp_img_dig {
                                    errors.push(format!(
                                        "ui-evidence image_digest mismatch cho {rel} (expected {exp_img_dig}, got {actual_img_dig})"
                                    ));
                                }
                            }
                        }
                    }
                }
                if let Some(conf_errs) = cap.get("confirmed_errors").and_then(|v| v.as_array()) {
                    if !conf_errs.is_empty() {
                        errors.push("ui-evidence capture còn `confirmed_errors`".to_string());
                    }
                }
            }
        }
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

    let require_video = obj
        .get("require_video")
        .and_then(|v| v.as_bool())
        .unwrap_or(kind == Some("capture") || obj.get("screenshots").is_some() || obj.get("captures").is_some());
    if require_video {
        match obj.get("video").and_then(|v| v.as_object()) {
            None => errors.push("ui-evidence bắt buộc phải có video đối soát (.webm)".to_string()),
            Some(vid) => {
                let rel = vid.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let exp_sha = vid.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
                let exp_bytes = vid.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0);
                if exp_sha.len() != 64 || exp_bytes == 0 {
                    errors.push("ui-evidence `video` thiếu `sha256` hoặc `bytes` hợp lệ".to_string());
                } else {
                    let s = normalize_slash(rel);
                    if s.is_empty() || s.starts_with('/') || s.contains("..") {
                        errors.push(format!("Đường dẫn video phải relative trong repo: {rel}"));
                    } else {
                        let abs_vid = match artifact_base {
                            Some(base) if base.join(&s).exists() => base.join(&s),
                            _ => root.join(&s),
                        };
                        match check_valid_webm(&abs_vid, root) {
                            Ok((actual_bytes, actual_sha)) => {
                                if actual_bytes != exp_bytes || actual_sha != exp_sha {
                                    errors.push("ui-evidence `video` mismatch bytes hoặc sha256".to_string());
                                }
                            }
                            Err(e) => errors.push(e),
                        }
                    }
                }
            }
        }
    }

    if let Some(plan) = obj.get("plan") {
        errors.extend(validate_ui_evidence_plan(root, plan));
    }

    errors
}

pub fn validate_ui_evidence_files(root: &Path, paths: &[String]) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let mut plan_doc: Option<Value> = None;
    let mut capture_doc: Option<Value> = None;
    let mut review_doc: Option<Value> = None;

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
        errors.extend(validate_ui_evidence_with_base(root, &val, abs.parent()));
        match val.get("kind").and_then(|v| v.as_str()) {
            Some("plan") => plan_doc = Some(val),
            Some("capture") => capture_doc = Some(val),
            Some("review") => review_doc = Some(val),
            _ => {}
        }
    }

    if let (Some(plan), Some(capture)) = (&plan_doc, &capture_doc) {
        let pd_plan = plan.get("digest").and_then(|v| v.as_str()).unwrap_or("");
        let pd_cap = capture.get("plan_digest").and_then(|v| v.as_str()).unwrap_or("");
        if !pd_plan.is_empty() && !pd_cap.is_empty() && pd_plan != pd_cap {
            errors.push(format!(
                "ui-evidence bundle mismatch: capture.plan_digest ({pd_cap}) != plan.digest ({pd_plan})"
            ));
        }
    }
    if let (Some(plan), Some(review)) = (&plan_doc, &review_doc) {
        let pd_plan = plan.get("digest").and_then(|v| v.as_str()).unwrap_or("");
        let pd_rev = review.get("plan_digest").and_then(|v| v.as_str()).unwrap_or("");
        if !pd_plan.is_empty() && !pd_rev.is_empty() && pd_plan != pd_rev {
            errors.push(format!(
                "ui-evidence bundle mismatch: review.plan_digest ({pd_rev}) != plan.digest ({pd_plan})"
            ));
        }
        let impl_id = plan.get("implementer").and_then(|v| v.as_str()).unwrap_or("").trim();
        let rev_id = review.get("reviewer").and_then(|v| v.as_str()).unwrap_or("").trim();
        if !impl_id.is_empty() && !rev_id.is_empty() && impl_id == rev_id {
            errors.push(format!(
                "ui-evidence review vi phạm reviewer độc lập: reviewer ('{rev_id}') trùng implementer"
            ));
        }
    }
    if let (Some(capture), Some(review)) = (&capture_doc, &review_doc) {
        let cd_cap = capture.get("digest").and_then(|v| v.as_str()).unwrap_or("");
        let cd_rev = review.get("evidence_digest").and_then(|v| v.as_str()).unwrap_or("");
        if !cd_cap.is_empty() && !cd_rev.is_empty() && cd_cap != cd_rev {
            errors.push(format!(
                "ui-evidence bundle mismatch: review.evidence_digest ({cd_rev}) != capture.digest ({cd_cap})"
            ));
        }
        let cap_vid = capture
            .get("video")
            .and_then(|v| v.get("sha256"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let rev_vid = review
            .get("reviewed_video")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !cap_vid.is_empty() && !rev_vid.is_empty() && cap_vid != rev_vid {
            errors.push(format!(
                "ui-evidence bundle mismatch: review.reviewed_video ({rev_vid}) != capture.video.sha256 ({cap_vid})"
            ));
        }
        let reviewed_imgs: BTreeSet<&str> = review
            .get("reviewed_images")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if !reviewed_imgs.is_empty() {
            if let Some(caps) = capture.get("captures").and_then(|v| v.as_array()) {
                for cap in caps {
                    if let Some(dig) = cap.get("image_digest").and_then(|v| v.as_str()) {
                        if !reviewed_imgs.contains(dig) {
                            errors.push(format!(
                                "ui-evidence bundle mismatch: capture image_digest ({dig}) chưa có trong review.reviewed_images"
                            ));
                        }
                    }
                }
            }
        }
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

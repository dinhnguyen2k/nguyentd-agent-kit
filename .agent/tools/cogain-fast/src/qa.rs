use crate::common::{now_iso_utc, resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CHARTER_AXES: [&str; 5] = [
    "T1_lifecycle_state",
    "T2_permission_bola",
    "T3_concurrency_interrupt",
    "T4_boundary_math_data",
    "T5_ux_cta_a11y",
];

fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str())
}

fn print_help() {
    println!(
        "cogain-fast qa - Quản lý Test Charter v2 & Phiếu Manual QA 1 màn hình

Cách dùng:
  cogain-fast qa check-charter <path> [--json]
  cogain-fast qa sign <plan-id> [--item <MQA-xx> | --all | --waive \"<lý do>\"] [--note \"...\"] [--by \"<tên>\"] [--root <dir>] [--json]

Ghi chú:
  - Chỉ kiểm nghiêm ngặt các tệp .planning/test-plans/*.json có \"schema_version\": 2.
  - 9 tệp kế hoạch v1 cũ được miễn trừ (0 cảnh báo giả)."
    );
}

fn parse_date_epoch_days(s: &str) -> Option<i64> {
    let date = s.trim().split('T').next()?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

fn age_days_from_json(val: &Value, file_path: &Path) -> i64 {
    let now_days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86400) as i64)
        .unwrap_or(0);
    if let Some(created) = val.get("created_at").and_then(|v| v.as_str()) {
        if let Some(cd) = parse_date_epoch_days(created) {
            return (now_days - cd).max(0);
        }
    }
    if let Ok(md) = fs::metadata(file_path) {
        if let Ok(secs) = md.modified().and_then(|t| t.duration_since(UNIX_EPOCH).map_err(|_| std::io::Error::other("time"))) {
            let file_days = (secs.as_secs() / 86400) as i64;
            return (now_days - file_days).max(0);
        }
    }
    0
}

pub fn check_charter_value(val: &Value) -> Result<(bool, Vec<String>), Vec<String>> {
    let ver = val.get("schema_version").and_then(|v| v.as_u64()).unwrap_or(1);
    if ver < 2 {
        // Legacy v1 plans are exempt (0 false positives)
        return Ok((true, Vec::new()));
    }
    let mut errs = Vec::new();
    let Some(axes) = val.get("axes").and_then(|v| v.as_object()) else {
        return Err(vec!["Thiếu object 'axes' trong Charter v2".to_string()]);
    };
    for axis in CHARTER_AXES {
        let Some(entry) = axes.get(axis).and_then(|v| v.as_object()) else {
            errs.push(format!("Thiếu trục bắt buộc '{axis}' trong axes"));
            continue;
        };
        let status = entry
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match status.as_str() {
            "covered" => {
                let count = entry
                    .get("case_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                if count == 0 {
                    errs.push(format!("Trục '{axis}' ghi status='covered' nhưng case_ids rỗng"));
                }
            }
            "na" => {
                let reason = entry
                    .get("na_reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if reason.is_empty() {
                    errs.push(format!("Trục '{axis}' ghi status='na' nhưng thiếu na_reason"));
                }
            }
            other => {
                errs.push(format!(
                    "Trục '{axis}' có status='{other}' không hợp lệ (cần 'covered' hoặc 'na')"
                ));
            }
        }
    }
    if let Some(cases) = val.get("cases").and_then(|v| v.as_array()) {
        for (idx, c) in cases.iter().enumerate() {
            let cid = c.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let label = if cid.is_empty() { format!("cases[{idx}]") } else { cid.to_string() };
            for req in ["axis", "layer", "oracle_source"] {
                let present = c
                    .get(req)
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                if !present {
                    errs.push(format!("Case '{label}' thiếu trường bắt buộc '{req}'"));
                }
            }
        }
    } else {
        errs.push("Thiếu mảng 'cases' trong Charter v2".to_string());
    }

    if errs.is_empty() {
        Ok((false, Vec::new()))
    } else {
        Err(errs)
    }
}

/// Scans `.planning/test-plans/*.json` (STRICTLY `schema_version == 2` only!) for `debt.rs`.
/// Returns `(yellow_pending_items, skipped_axes_count, archived_count)`.
pub fn collect_manual_qa_debt(root: &Path) -> (Vec<Value>, usize, usize) {
    let dir = root.join(".planning/test-plans");
    let Ok(rd) = fs::read_dir(&dir) else {
        return (Vec::new(), 0, 0);
    };
    let mut pending = Vec::new();
    let mut skipped_axes = 0usize;
    let mut archived = 0usize;
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();

    for path in files {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if val.get("schema_version").and_then(|v| v.as_u64()) != Some(2) {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("plan")
            .to_string();
        let plan_id = val
            .get("plan_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&stem)
            .to_string();
        let mr_status = val
            .get("mr_status")
            .and_then(|v| v.as_str())
            .unwrap_or("open")
            .to_ascii_lowercase();
        let age_days = age_days_from_json(&val, &path);
        let is_archived_plan = mr_status == "closed" && age_days > 14;

        if let Some(axes) = val.get("axes").and_then(|v| v.as_object()) {
            for axis in CHARTER_AXES {
                if let Some(a) = axes.get(axis).and_then(|v| v.as_object()) {
                    let st = a.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let reason = a.get("na_reason").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if st == "skipped" || (st == "na" && reason.is_empty()) {
                        if is_archived_plan {
                            archived += 1;
                        } else {
                            skipped_axes += 1;
                            pending.push(json!({
                                "kind": "skipped_axis",
                                "plan_id": plan_id,
                                "item_id": axis,
                                "title": format!("Trục {axis} bị bỏ qua chưa có na_reason"),
                                "sign_cmd": format!("cogain-fast qa check-charter .planning/test-plans/{stem}.json"),
                            }));
                        }
                    }
                }
            }
        }

        if let Some(items) = val.get("manual_qa_items").and_then(|v| v.as_array()) {
            for it in items {
                let st = it
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("pending")
                    .to_ascii_lowercase();
                if st != "pending" {
                    continue;
                }
                if is_archived_plan {
                    archived += 1;
                    continue;
                }
                let item_id = it.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let title = it.get("title").and_then(|v| v.as_str()).unwrap_or("");
                pending.push(json!({
                    "kind": "manual_qa_pending",
                    "plan_id": plan_id,
                    "item_id": item_id,
                    "title": title,
                    "age_days": age_days,
                    "mr_status": mr_status,
                    "sign_cmd": format!("cogain-fast qa sign {stem} --item {item_id}"),
                }));
            }
        }
    }
    (pending, skipped_axes, archived)
}

fn resolve_plan_path(root: &Path, plan_id: &str) -> PathBuf {
    let direct = PathBuf::from(plan_id);
    if direct.is_file() {
        return direct;
    }
    let with_ext = if plan_id.ends_with(".json") {
        plan_id.to_string()
    } else {
        format!("{plan_id}.json")
    };
    let in_dir = root.join(".planning/test-plans").join(&with_ext);
    if in_dir.is_file() {
        return in_dir;
    }
    // Also match inside JSON `plan_id` field
    let tp_dir = root.join(".planning/test-plans");
    if let Ok(rd) = fs::read_dir(&tp_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                    if val.get("plan_id").and_then(|v| v.as_str()) == Some(plan_id) {
                        return p;
                    }
                }
            }
        }
    }
    in_dir
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        print_help();
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "check-charter" => {
            let Some(raw_path) = rest.iter().find(|a| !a.starts_with('-')) else {
                eprintln!("✖ Thiếu đường dẫn tệp Charter JSON.");
                return EXIT_INVALID_ARGS;
            };
            let root = match resolve_target_root(flag_val(rest, "--root")) {
                Ok(r) => r,
                Err((m, c)) => {
                    eprintln!("✖ {m}");
                    return c;
                }
            };
            let path = if Path::new(raw_path).is_absolute() {
                PathBuf::from(raw_path)
            } else {
                root.join(raw_path)
            };
            let Ok(txt) = fs::read_to_string(&path) else {
                eprintln!("✖ Không đọc được tệp: {}", path.display());
                return EXIT_FAIL;
            };
            let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                eprintln!("✖ JSON không hợp lệ: {}", path.display());
                return EXIT_FAIL;
            };
            match check_charter_value(&val) {
                Ok((exempt, _)) => {
                    if want_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": true,
                                "exempt_v1": exempt,
                                "path": raw_path,
                                "errors": []
                            }))
                            .unwrap()
                        );
                    } else if exempt {
                        println!("✓ {raw_path}: schema v1 cũ (miễn trừ, 0 lỗi).");
                    } else {
                        println!("✓ {raw_path}: Charter v2 hợp lệ (đủ 5 trục & oracle).");
                    }
                    EXIT_OK
                }
                Err(errs) => {
                    if want_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "ok": false,
                                "exempt_v1": false,
                                "path": raw_path,
                                "errors": errs
                            }))
                            .unwrap()
                        );
                    } else {
                        eprintln!("✖ {raw_path}: Charter v2 không hợp lệ:");
                        for e in &errs {
                            eprintln!("  - {e}");
                        }
                    }
                    EXIT_FAIL
                }
            }
        }
        "sign" => {
            let Some(plan_id) = rest.iter().find(|a| !a.starts_with('-')) else {
                eprintln!("✖ Thiếu <plan-id>.");
                return EXIT_INVALID_ARGS;
            };
            let root = match resolve_target_root(flag_val(rest, "--root")) {
                Ok(r) => r,
                Err((m, c)) => {
                    eprintln!("✖ {m}");
                    return c;
                }
            };
            let item_target = flag_val(rest, "--item");
            let sign_all = rest.iter().any(|a| a == "--all");
            let waive_reason = flag_val(rest, "--waive");
            let note = flag_val(rest, "--note");
            let signed_by = flag_val(rest, "--by")
                .map(|s| s.to_string())
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "user".to_string());
            if item_target.is_none() && !sign_all && waive_reason.is_none() {
                eprintln!("✖ Cần truyền --item <MQA-xx>, --all hoặc --waive \"<lý do>\".");
                return EXIT_INVALID_ARGS;
            }
            let path = resolve_plan_path(&root, plan_id);
            let Ok(raw) = fs::read_to_string(&path) else {
                eprintln!("✖ Không tìm thấy test-plan: {}", path.display());
                return EXIT_FAIL;
            };
            let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
                eprintln!("✖ JSON không hợp lệ: {}", path.display());
                return EXIT_FAIL;
            };
            let new_status = if waive_reason.is_some() { "waived" } else { "signed" };
            let final_note = waive_reason.or(note).unwrap_or("");
            let now = now_iso_utc();
            let mut updated = 0usize;
            if let Some(items) = val.get_mut("manual_qa_items").and_then(|v| v.as_array_mut()) {
                for it in items.iter_mut() {
                    let id = it.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let matches = sign_all
                        || item_target.is_some_and(|t| t == id)
                        || (item_target.is_none() && waive_reason.is_some());
                    if matches {
                        if let Some(obj) = it.as_object_mut() {
                            obj.insert("status".to_string(), json!(new_status));
                            obj.insert("signed_by".to_string(), json!(signed_by));
                            obj.insert("signed_at".to_string(), json!(now));
                            if !final_note.is_empty() {
                                obj.insert("note".to_string(), json!(final_note));
                            }
                            updated += 1;
                        }
                    }
                }
            }
            if updated == 0 {
                eprintln!("✖ Không tìm thấy mục manual_qa_items phù hợp trong {}", path.display());
                return EXIT_FAIL;
            }
            let out = serde_json::to_string_pretty(&val).unwrap() + "\n";
            if let Err(e) = fs::write(&path, out) {
                eprintln!("✖ Ghi thất bại {}: {e}", path.display());
                return EXIT_FAIL;
            }
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "plan": plan_id,
                        "status": new_status,
                        "updated": updated,
                        "signed_by": signed_by,
                        "signed_at": now,
                    }))
                    .unwrap()
                );
            } else {
                println!("✓ Đã cập nhật {updated} mục trong {plan_id} -> {new_status} (bởi {signed_by}).");
            }
            EXIT_OK
        }
        other => {
            eprintln!("✖ Subcommand qa không hợp lệ: '{other}'. Cần: check-charter | sign.");
            EXIT_INVALID_ARGS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_v2_plan(status: &str, mr_status: &str, created_at: &str) -> Value {
        json!({
            "schema_version": 2,
            "plan_id": "HRO-20261223-test",
            "tier": "T2",
            "mr_status": mr_status,
            "created_at": created_at,
            "axes": {
                "T1_lifecycle_state": { "status": "covered", "case_ids": ["C1"] },
                "T2_permission_bola": { "status": "covered", "case_ids": ["C2"] },
                "T3_concurrency_interrupt": { "status": "na", "na_reason": "Pure read query" },
                "T4_boundary_math_data": { "status": "covered", "case_ids": ["C3"] },
                "T5_ux_cta_a11y": { "status": "covered", "case_ids": ["C4"] }
            },
            "cases": [
                { "id": "C1", "axis": "T1_lifecycle_state", "layer": "unit", "oracle_source": "spec §1" }
            ],
            "manual_qa_items": [
                { "id": "MQA-01", "title": "Kiểm in Excel", "status": status }
            ]
        })
    }

    #[test]
    fn qa_check_charter_validates_v2_and_exempts_v1() {
        let v1 = json!({ "cases": [{ "id": "OLD-1" }] });
        assert_eq!(check_charter_value(&v1), Ok((true, vec![])));

        let v2_ok = sample_v2_plan("pending", "open", "2026-12-23");
        assert_eq!(check_charter_value(&v2_ok), Ok((false, vec![])));

        let mut v2_bad = sample_v2_plan("pending", "open", "2026-12-23");
        v2_bad["axes"]["T3_concurrency_interrupt"]["na_reason"] = json!("");
        v2_bad["cases"][0]["oracle_source"] = json!("");
        let errs = check_charter_value(&v2_bad).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("na_reason")), "{errs:?}");
        assert!(errs.iter().any(|e| e.contains("oracle_source")), "{errs:?}");
    }

    #[test]
    fn qa_sign_and_debt_ttl_14_days_exempt_v1_plans() {
        let tmp = std::env::temp_dir().join(format!("cogain-qa-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let tp = tmp.join(".planning/test-plans");
        fs::create_dir_all(&tp).unwrap();

        // v1 legacy plan must produce 0 warnings
        fs::write(tp.join("OLD-v1.json"), json!({ "cases": [] }).to_string()).unwrap();
        // v2 open pending -> yellow
        fs::write(tp.join("OPEN-v2.json"), sample_v2_plan("pending", "open", "2026-12-23").to_string()).unwrap();
        // v2 closed > 14 days -> archived (NOT yellow)
        fs::write(tp.join("ARCH-v2.json"), sample_v2_plan("pending", "closed", "2020-01-01").to_string()).unwrap();

        let (pending, _skipped, archived) = collect_manual_qa_debt(&tmp);
        assert_eq!(pending.len(), 1, "only OPEN-v2 should be pending: {pending:?}");
        assert_eq!(pending[0]["item_id"], json!("MQA-01"));
        assert_eq!(archived, 1, "ARCH-v2 must be archived");

        // Sign OPEN-v2 MQA-01 -> pending becomes 0
        let root_s = tmp.to_string_lossy().to_string();
        assert_eq!(
            run(&["sign".into(), "OPEN-v2".into(), "--item".into(), "MQA-01".into(), "--note".into(), "ok".into(), "--by".into(), "tester".into(), "--root".into(), root_s]),
            EXIT_OK
        );
        let (pending_after, _, _) = collect_manual_qa_debt(&tmp);
        assert!(pending_after.is_empty(), "signed item must clear from pending");

        let _ = fs::remove_dir_all(&tmp);
    }
}

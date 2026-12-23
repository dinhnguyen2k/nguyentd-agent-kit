use crate::common::{resolve_target_root, sha256_hex, EXIT_OK, SCHEMA_VERSION};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str())
}

fn classify_feedback_group(row: &Value) -> &'static str {
    let sym = row
        .get("symptom")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let rk = row
        .get("recurrence_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let hay = format!("{sym} {rk}");
    if hay.contains("e2e")
        || hay.contains("lease")
        || hay.contains("aspire")
        || hay.contains("peer_busy")
        || hay.contains("22194")
        || hay.contains("playwright")
    {
        "E2E/Đa phiên"
    } else if hay.contains("ui-")
        || hay.contains("ux-")
        || hay.contains("css")
        || hay.contains("contrast")
        || hay.contains("focus")
        || hay.contains("layout")
        || hay.contains("ui_gate")
    {
        "UI-UX"
    } else if hay.contains("guard")
        || hay.contains("hook")
        || hay.contains("lsp")
        || hay.contains("build")
        || hay.contains("harness")
        || hay.contains("agent")
        || hay.contains("omp")
        || hay.contains("agy")
        || hay.contains("cogain-fast")
    {
        "Hạ tầng/Công cụ"
    } else {
        "Khác"
    }
}

fn iso_within_days(iso: &str, days: u64) -> bool {
    let Some(s) = iso.trim().strip_suffix('Z') else {
        return true;
    };
    let Some((date, _)) = s.split_once('T') else {
        return true;
    };
    let mut dp = date.split('-');
    let (Some(y), Some(m), Some(d)) = (
        dp.next().and_then(|v| v.parse::<i64>().ok()),
        dp.next().and_then(|v| v.parse::<i64>().ok()),
        dp.next().and_then(|v| v.parse::<i64>().ok()),
    ) else {
        return true;
    };
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let epoch_days = era * 146097 + doe - 719468;
    let now_days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|dur| (dur.as_secs() / 86400) as i64)
        .unwrap_or(epoch_days);
    epoch_days >= now_days - days as i64
}

fn unix_secs_to_date(secs: u64) -> String {
    // Howard Hinnant civil-from-days
    let z = (secs / 86400) as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y_adj = if m <= 2 { y + 1 } else { y };
    format!("{y_adj:04}-{m:02}-{d:02}")
}

fn collect_deferred_debt_docs(root: &Path) -> Vec<Value> {
    let dir = root.join(".planning/design");
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(u64, String)> = Vec::new();
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let low = name.to_ascii_lowercase();
        if !low.ends_with(".md") || !low.contains("debt") {
            continue;
        }
        let mtime = p
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        rows.push((mtime, name.to_string()));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter()
        .take(5)
        .map(|(mtime, name)| {
            json!({
                "file": name,
                "path": format!(".planning/design/{name}"),
                "updated_date": unix_secs_to_date(mtime),
            })
        })
        .collect()
}

pub fn collect_debt_snapshot(root: &Path, days: u64) -> Value {
    // 1. FEEDBACK.jsonl (open / triaged / approved / repeated)
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    let mut red_items: Vec<Value> = Vec::new();
    let mut open_items: Vec<Value> = Vec::new();
    let mut group_counts: BTreeMap<String, usize> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(&fb_path) {
        for line in raw.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let st = v.get("status").and_then(|x| x.as_str()).unwrap_or("open");
            if matches!(st, "done" | "wontfix" | "blocked-non-automatable") {
                continue;
            }
            let repeated = v.get("repeated").and_then(|x| x.as_bool()).unwrap_or(false);
            let group = classify_feedback_group(&v);
            *group_counts.entry(group.to_string()).or_insert(0) += 1;
            let item = json!({
                "id": v.get("id").and_then(|x| x.as_str()).unwrap_or(""),
                "group": group,
                "status": st,
                "repeated": repeated,
                "recurrence_key": v.get("recurrence_key").and_then(|x| x.as_str()).unwrap_or(""),
                "symptom": v.get("symptom").and_then(|x| x.as_str()).unwrap_or(""),
                "at": v.get("at").and_then(|x| x.as_str()).unwrap_or(""),
            });
            if repeated || group == "E2E/Đa phiên" {
                red_items.push(item.clone());
            }
            open_items.push(item);
        }
    }
    open_items.reverse();
    let top_open: Vec<Value> = open_items.iter().take(5).cloned().collect();

    // 2. e2e-lease live status
    let lease_status = crate::e2e_lease::status_all();
    let active_leases = lease_status
        .get("totalActiveLeases")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let pruned_dead = lease_status
        .get("totalPrunedDead")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    // 3. agent-friction.jsonl within N days
    let fric_path = root.join(".agent/reports/agent-friction.jsonl");
    let mut auto_healed = 0usize;
    let mut kill_blocked = 0usize;
    let mut rule_counts: BTreeMap<String, usize> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(&fric_path) {
        for line in raw.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let ts = v.get("ts").and_then(|x| x.as_str()).unwrap_or("");
            if !iso_within_days(ts, days) {
                continue;
            }
            let kind = v.get("kind").and_then(|x| x.as_str()).unwrap_or("");
            match kind {
                "e2e-auto-healed" => auto_healed += 1,
                "e2e-kill-blocked" => kill_blocked += 1,
                _ => {}
            }
            if let Some(rk) = v
                .get("rule_id")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                *rule_counts.entry(rk.to_string()).or_insert(0) += 1;
            }
        }
    }
    let mut top_friction: Vec<(String, usize)> = rule_counts.into_iter().collect();
    top_friction.sort_by(|a, b| b.1.cmp(&a.1));
    top_friction.truncate(5);
    let top_friction_json: Vec<Value> = top_friction
        .into_iter()
        .map(|(k, c)| json!({ "rule_id": k, "count": c }))
        .collect();

    // 4. Prune-state dry run
    let (prune_files, prune_bytes) = crate::lean_ops::compute_prune_stats(root, days);
    let prune_mb = (prune_bytes as f64 / (1024.0 * 1024.0) * 100.0).round() / 100.0;

    // 5. Deferred tech-debt design docs (.planning/design/*debt*.md)
    let deferred_debt_docs = collect_deferred_debt_docs(root);

    // 6. Manual QA pending items (STRICTLY Charter v2 only; 9 legacy v1 plans produce 0 warnings)
    let (manual_qa_pending, skipped_axes_count, manual_qa_archived) =
        crate::qa::collect_manual_qa_debt(root);

    json!({
        "schema_version": SCHEMA_VERSION,
        "days": days,
        "red": {
            "count": red_items.len(),
            "killBlockedCount": kill_blocked,
            "items": red_items,
        },
        "yellow": {
            "openFeedbackCount": open_items.len(),
            "byGroup": group_counts,
            "topOpen": top_open,
            "topFriction": top_friction_json,
            "deferred_debt_docs": deferred_debt_docs,
            "manual_qa_pending": manual_qa_pending,
            "skipped_axes_count": skipped_axes_count,
            "manual_qa_archived_count": manual_qa_archived,
            "pruneCandidates": prune_files,
            "pruneMb": prune_mb,
        },
        "green": {
            "autoHealedCount": auto_healed,
            "activeE2eLeases": active_leases,
            "prunedDeadNow": pruned_dead,
        },
    })
}

/// Returns `(fingerprint, one_line_notice)` ONLY when there are RED items or open debt items.
pub fn maybe_debt_digest_notice(root: &Path) -> Option<(String, String)> {
    let snap = collect_debt_snapshot(root, 7);
    let red_count = snap.pointer("/red/count").and_then(|v| v.as_u64()).unwrap_or(0);
    let kill_blocked = snap
        .pointer("/red/killBlockedCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let open_count = snap
        .pointer("/yellow/openFeedbackCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if red_count == 0 && kill_blocked == 0 && open_count == 0 {
        return None;
    }
    let fp_src = format!("{red_count}:{kill_blocked}:{open_count}");
    let fp = sha256_hex(fp_src.as_bytes())[..12].to_string();
    let notice = format!(
        "[DEBT-DIGEST] Đỏ={red_count} (lặp/E2E), kill-blocked={kill_blocked}, nợ mở={open_count}. Chạy `cogain-fast debt` để xem báo cáo 3 tầng gọn và gợi ý xử lý."
    );
    Some((fp, notice))
}

pub fn run(args: &[String]) -> i32 {
    if has_help(args) {
        println!(
            "cogain-fast debt [--days 7] [--json] [--root <dir>]
Báo cáo giám sát nợ & sức khỏe 3 tầng (Đỏ / Vàng / Xanh) hợp nhất từ FEEDBACK.jsonl, e2e-lease, agent-friction.jsonl và prune-state."
        );
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let days: u64 = flag_val(args, "--days")
        .and_then(|s| s.parse().ok())
        .unwrap_or(7);
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let snap = collect_debt_snapshot(&root, days);
    if want_json {
        println!("{}", serde_json::to_string_pretty(&snap).unwrap());
        return EXIT_OK;
    }

    let red_count = snap.pointer("/red/count").and_then(|v| v.as_u64()).unwrap_or(0);
    let kill_blocked = snap
        .pointer("/red/killBlockedCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let open_count = snap
        .pointer("/yellow/openFeedbackCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let prune_files = snap
        .pointer("/yellow/pruneCandidates")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let prune_mb = snap
        .pointer("/yellow/pruneMb")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let auto_healed = snap
        .pointer("/green/autoHealedCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let active_leases = snap
        .pointer("/green/activeE2eLeases")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let pruned_now = snap
        .pointer("/green/prunedDeadNow")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    println!("=== BÁO CÁO NỢ & SỨC KHỎE ({days} ngày gần nhất) ===");
    println!("🔴 ĐỎ (Cần xử lý / đang lặp / E2E): {red_count} mục, {kill_blocked} lần chặn kill");
    if let Some(arr) = snap.pointer("/red/items").and_then(|v| v.as_array()) {
        for it in arr.iter().take(5) {
            let id = it["id"].as_str().unwrap_or("");
            let grp = it["group"].as_str().unwrap_or("");
            let sym = it["symptom"].as_str().unwrap_or("");
            let rep = if it["repeated"].as_bool() == Some(true) { " [LẶP]" } else { "" };
            println!("   - {id} ({grp}){rep}: {sym}");
        }
    }
    if red_count > 0 {
        println!("   → Gợi ý: `cogain-fast feedback list --status open` / xử lý gốc L0-L3.");
    }

    println!("\n🟡 VÀNG (Nợ mở & rác cũ): {open_count} mục mở | rác quá hạn: {prune_files} tệp ({prune_mb:.2} MB)");
    if let Some(map) = snap.pointer("/yellow/byGroup").and_then(|v| v.as_object()) {
        if !map.is_empty() {
            let summary: Vec<String> = map.iter().map(|(k, v)| format!("{k}: {v}")).collect();
            println!("   Nhóm: {}", summary.join(" | "));
        }
    }
    if let Some(arr) = snap.pointer("/yellow/topOpen").and_then(|v| v.as_array()) {
        for it in arr {
            let id = it["id"].as_str().unwrap_or("");
            let grp = it["group"].as_str().unwrap_or("");
            let sym = it["symptom"].as_str().unwrap_or("");
            println!("   - {id} ({grp}): {}", sym.chars().take(110).collect::<String>());
        }
    }
    if let Some(docs) = snap.pointer("/yellow/deferred_debt_docs").and_then(|v| v.as_array()) {
        if !docs.is_empty() {
            println!("   Tài liệu nợ (`.planning/design/*debt*.md`):");
            for d in docs {
                let f = d["file"].as_str().unwrap_or("");
                let dt = d["updated_date"].as_str().unwrap_or("");
                println!("   - {f} ({dt})");
            }
        }
    }
    if let Some(mqa) = snap.pointer("/yellow/manual_qa_pending").and_then(|v| v.as_array()) {
        if !mqa.is_empty() {
            println!("   Manual QA chờ ký (Charter v2):");
            for it in mqa.iter().take(5) {
                let pid = it["plan_id"].as_str().unwrap_or("");
                let iid = it["item_id"].as_str().unwrap_or("");
                let title = it["title"].as_str().unwrap_or("");
                let cmd = it["sign_cmd"].as_str().unwrap_or("");
                println!("   - {pid} / {iid}: {title} → `{cmd}`");
            }
        }
    }
    if prune_files > 0 {
        println!("   → Dọn rác an toàn: `cogain-fast prune-state --apply`");
    }

    println!(
        "\n🟢 XANH (Tự chữa & E2E đang chạy): {auto_healed} vụ tự chữa ({days} ngày) | {active_leases} phiếu E2E sống | {pruned_now} lease chết vừa dọn"
    );
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debt_snapshot_groups_tiers_and_notice_fingerprint() {
        let tmp = std::env::temp_dir().join(format!("cogain-debt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".planning/errors")).unwrap();
        fs::create_dir_all(tmp.join(".agent/reports")).unwrap();

        let fb = format!(
            "{}\n{}\n{}\n",
            json!({ "id": "FB-1", "status": "open", "repeated": true, "symptom": "focus ring low contrast", "recurrence_key": "ui-focus", "at": "2026-12-23T00:00:00Z" }),
            json!({ "id": "FB-2", "status": "open", "repeated": false, "symptom": "peer_busy_timeout on be-stack", "recurrence_key": "e2e-peer", "at": "2026-12-23T00:00:00Z" }),
            json!({ "id": "FB-3", "status": "done", "repeated": true, "symptom": "already fixed", "recurrence_key": "old", "at": "2026-12-23T00:00:00Z" }),
        );
        fs::write(tmp.join(".planning/errors/FEEDBACK.jsonl"), fb).unwrap();
        let fric = format!(
            "{}\n{}\n",
            json!({ "ts": "2026-12-23T00:00:00Z", "kind": "e2e-auto-healed", "rule_id": "orphan_lease_reaped" }),
            json!({ "ts": "2026-12-23T00:00:00Z", "kind": "e2e-kill-blocked", "rule_id": "e2e_kill_blocked" }),
        );
        fs::write(tmp.join(".agent/reports/agent-friction.jsonl"), fric).unwrap();

        let snap = collect_debt_snapshot(&tmp, 7);
        assert_eq!(snap["red"]["count"], json!(2));
        assert_eq!(snap["red"]["killBlockedCount"], json!(1));
        assert_eq!(snap["yellow"]["openFeedbackCount"], json!(2));
        assert_eq!(snap["green"]["autoHealedCount"], json!(1));

        fs::create_dir_all(tmp.join(".planning/design")).unwrap();
        fs::write(tmp.join(".planning/design/sample-debt-plan.md"), "# Debt\n").unwrap();
        fs::write(tmp.join(".planning/design/regular-spec.md"), "# Spec\n").unwrap();
        let snap2 = collect_debt_snapshot(&tmp, 7);
        let docs = snap2["yellow"]["deferred_debt_docs"].as_array().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["file"], json!("sample-debt-plan.md"));

        let notice = maybe_debt_digest_notice(&tmp).expect("must emit notice when red>0");
        assert!(notice.1.contains("[DEBT-DIGEST]"));
        assert!(notice.1.contains("cogain-fast debt"));

        let _ = fs::remove_dir_all(&tmp);
    }
}

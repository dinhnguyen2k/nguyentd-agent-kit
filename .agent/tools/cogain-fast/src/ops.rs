use crate::common::{
    append_with_rotation, redact_secrets, resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS,
    EXIT_OK, SCHEMA_VERSION,
};
use crate::error_log::read_and_summarize_feedback;
use crate::guard::{evaluate_boundary_payload, GuardOptions};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn parse_iso_epoch_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    if s.as_bytes().get(4) != Some(&b'-') || s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    let mut h = 0i64;
    let mut mi = 0i64;
    let mut sec = 0i64;
    let mut tz_off_secs = 0i64;

    if s.len() > 10 && matches!(s.as_bytes()[10], b'T' | b't' | b' ') {
        let tpart = &s[11..];
        if tpart.len() >= 5 {
            h = tpart.get(0..2)?.parse().ok()?;
            mi = tpart.get(3..5)?.parse().ok()?;
            let mut pos = 5;
            if tpart.as_bytes().get(pos) == Some(&b':') && tpart.len() >= pos + 3 {
                sec = tpart.get(pos + 1..pos + 3)?.parse().ok()?;
                pos += 3;
            }
            if tpart.as_bytes().get(pos) == Some(&b'.') {
                pos += 1;
                while pos < tpart.len() && tpart.as_bytes()[pos].is_ascii_digit() {
                    pos += 1;
                }
            }
            let tz = &tpart[pos..];
            if let Some(sign) = tz.as_bytes().first().copied() {
                if (sign == b'+' || sign == b'-') && tz.len() >= 6 {
                    let oh: i64 = tz.get(1..3).and_then(|x| x.parse().ok()).unwrap_or(0);
                    let om: i64 = tz.get(4..6).and_then(|x| x.parse().ok()).unwrap_or(0);
                    let mag = oh * 3600 + om * 60;
                    tz_off_secs = if sign == b'+' { mag } else { -mag };
                }
            }
        }
    }
    let total_secs = days * 86400 + h * 3600 + mi * 60 + sec - tz_off_secs;
    Some(total_secs * 1000)
}

fn flag_val<'a>(args: &'a [String], prefix: &str) -> Option<&'a str> {
    for a in args {
        if let Some(rest) = a.strip_prefix(prefix) {
            return Some(rest);
        }
    }
    None
}

fn parse_entry_ts_ms(entry: &Value) -> Option<i64> {
    if let Some(s) = entry.get("ts").and_then(|v| v.as_str()) {
        if let Some(ms) = parse_iso_epoch_ms(s) {
            return Some(ms);
        }
        if let Ok(sec) = s.trim().parse::<i64>() {
            return Some(sec * 1000);
        }
    }
    if let Some(sec) = entry.get("ts").and_then(|v| v.as_i64()) {
        return Some(if sec > 1_000_000_000_000 { sec } else { sec * 1000 });
    }
    None
}

fn opt_flag_val<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    if let Some(v) = flag_val(args, &prefix) {
        return Some(v);
    }
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].as_str())
}

pub fn run_summarize_friction(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast summarize-friction\n\nDùng:\n  cogain-fast summarize-friction [--json] [--snapshot] [--days=N] [--since=YYYY-MM-DD] [--root=<dir>] [--warn-days=14] [--friction=<p>] [--guard-log=<p>] [--registry=<p>]"
        );
        return EXIT_OK;
    }

    let json_output = args.iter().any(|a| a == "--json");
    let emit_snapshot = args.iter().any(|a| a == "--snapshot");
    let warn_days: u64 = flag_val(args, "--warn-days=")
        .and_then(|s| s.parse().ok())
        .unwrap_or(14)
        .max(1);
    let now_epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let days_filter_ms: Option<i64> = opt_flag_val(args, "--days")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&d| d > 0)
        .map(|d| now_epoch_ms - d * 86_400_000);
    let since_filter_ms: Option<i64> = opt_flag_val(args, "--since").and_then(parse_iso_epoch_ms);
    let cutoff_ms: Option<i64> = match (days_filter_ms, since_filter_ms) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let root = flag_val(args, "--root=")
        .or_else(|| {
            args.windows(2)
                .find(|w| w[0] == "--root")
                .map(|w| w[1].as_str())
        })
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_target_root(None).unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))));
    let friction_path = root.join(flag_val(args, "--friction=").unwrap_or(".agent/reports/agent-friction.jsonl"));
    let guard_log_path = root.join(flag_val(args, "--guard-log=").unwrap_or(".agent/reports/boundary-guard.log"));
    let registry_path = root.join(flag_val(args, "--registry=").unwrap_or(".agent/contracts/agent-registry.json"));

    // 1. Friction + v2 telemetry
    struct FrGroup {
        key: String,
        count: u64,
        samples: Vec<String>,
    }
    #[derive(Default)]
    struct TelemetryRuleStat {
        denies: u64,
        warns: u64,
        shadows: u64,
        labeled_fp: u64,
        replayed_now_allowed: u64,
    }
    let mut fr_total = 0usize;
    let mut fr_malformed = 0usize;
    let mut fr_groups: HashMap<String, FrGroup> = HashMap::new();
    let mut kind_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut rule_health: BTreeMap<String, TelemetryRuleStat> = BTreeMap::new();
    let mut repeat_map: HashMap<(String, String, String), (u64, String)> = HashMap::new();
    let mut replay_candidates: HashMap<(String, String, String), (String, String, String, u64)> = HashMap::new();
    let mut last_friction_burst_unused: HashMap<(String, String), i64> = HashMap::new();
    let _ = &mut last_friction_burst_unused;

    if let Ok(raw) = fs::read_to_string(&friction_path) {
        let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
        for line in &lines {
            let Ok(entry) = serde_json::from_str::<Value>(line) else {
                fr_malformed += 1;
                continue;
            };
            let entry_ts_ms = parse_entry_ts_ms(&entry);
            if let Some(cut) = cutoff_ms {
                if entry_ts_ms.map(|t| t < cut).unwrap_or(true) {
                    continue;
                }
            }
            let rule_id = entry.get("rule_id").and_then(|v| v.as_str()).unwrap_or("unknown");
            let role = entry.get("role").and_then(|v| v.as_str()).unwrap_or("unknown");
            fr_total += 1;
            let is_v2 = entry.get("v").and_then(|v| v.as_u64()) == Some(2);
            let kind_str = entry.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if is_v2 && !kind_str.is_empty() {
                *kind_counts.entry(kind_str.to_string()).or_insert(0) += 1;
                let st = rule_health.entry(rule_id.to_string()).or_default();
                match kind_str {
                    "guard-deny" => {
                        st.denies += 1;
                        if let (Some(cmd), Some(sha)) = (
                            entry.get("cmd_redacted").and_then(|v| v.as_str()).filter(|s| !s.is_empty()),
                            entry.get("cmd_sha").and_then(|v| v.as_str()).filter(|s| !s.is_empty()),
                        ) {
                            let rkey = (role.to_string(), rule_id.to_string(), sha.to_string());
                            let rep_e = repeat_map.entry(rkey.clone()).or_insert_with(|| (0, cmd.chars().take(140).collect()));
                            rep_e.0 += 1;
                            let cand = replay_candidates
                                .entry(rkey)
                                .or_insert_with(|| (role.to_string(), rule_id.to_string(), cmd.to_string(), 0));
                            cand.3 += 1;
                        }
                    }
                    "guard-warn" => st.warns += 1,
                    "guard-shadow" => st.shadows += 1,
                    "guard-fp" => st.labeled_fp += 1,
                    _ => {}
                }
            }
            let key = ["rule_id", "category", "type", "kind", "skill"]
                .iter()
                .find_map(|k| entry.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
                .unwrap_or("uncategorized")
                .to_string();
            let inc = entry.get("count").and_then(|v| v.as_u64()).filter(|&n| n > 0).unwrap_or(1);
            let sample = ["message", "summary", "reason", "file"]
                .iter()
                .find_map(|k| entry.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()));
            let grp = fr_groups.entry(key.clone()).or_insert_with(|| FrGroup {
                key,
                count: 0,
                samples: Vec::new(),
            });
            grp.count += inc;
            if let Some(smp) = sample {
                let s140: String = smp.chars().take(140).collect();
                if grp.samples.len() < 3 && !grp.samples.contains(&s140) {
                    grp.samples.push(s140);
                }
            }
        }
    }
    let mut fr_vec: Vec<FrGroup> = fr_groups.into_values().collect();
    fr_vec.sort_by(|a, b| b.count.cmp(&a.count));
    let top_groups: Vec<Value> = fr_vec
        .into_iter()
        .take(10)
        .map(|g| json!({ "key": g.key, "count": g.count, "samples": g.samples }))
        .collect();

    let mut repeat_bursts: Vec<(u64, Value)> = repeat_map
        .into_iter()
        .filter(|(_, (cnt, _))| *cnt >= 3)
        .map(|((role, rule, cmd_sha), (cnt, sample))| {
            (
                cnt,
                json!({ "role": role, "rule_id": rule, "cmd_sha": cmd_sha, "count": cnt, "sample": sample }),
            )
        })
        .collect();
    repeat_bursts.sort_by(|a, b| b.0.cmp(&a.0));
    repeat_bursts.truncate(10);
    let repeat_deny_bursts: Vec<Value> = repeat_bursts.into_iter().map(|(_, v)| v).collect();

    let mut replayed_now_allowed: Vec<Value> = Vec::new();
    let mut replay_opts = GuardOptions {
        root: Some(root.clone()),
        sandbox: true,
        state_role: Some(String::new()),
        ..Default::default()
    };
    for ((_role, _rule, cmd_sha), (role, rule_id, cmd_redacted, count)) in replay_candidates {
        replay_opts.env_role = Some(role.clone());
        let payload = json!({
            "tool_name": "Bash",
            "tool_input": { "command": cmd_redacted }
        });
        let dec = evaluate_boundary_payload(&payload, &replay_opts);
        if !dec.blocked {
            if let Some(st) = rule_health.get_mut(&rule_id) {
                st.replayed_now_allowed += count;
            }
            if replayed_now_allowed.len() < 20 {
                replayed_now_allowed.push(json!({
                    "role": role,
                    "rule_id": rule_id,
                    "cmd_sha": cmd_sha,
                    "count": count,
                    "snippet": cmd_redacted.chars().take(120).collect::<String>()
                }));
            }
        }
    }

    let rule_health_json: BTreeMap<String, Value> = rule_health
        .into_iter()
        .map(|(rule_id, st)| {
            let denom = (st.denies + st.warns + st.shadows + st.labeled_fp).max(1) as f64;
            let fp_num = (st.labeled_fp + st.replayed_now_allowed) as f64;
            let fp_rate = ((fp_num / denom) * 1000.0).round() / 1000.0;
            (
                rule_id,
                json!({
                    "denies": st.denies,
                    "warns": st.warns,
                    "shadows": st.shadows,
                    "labeled_fp": st.labeled_fp,
                    "replayed_now_allowed": st.replayed_now_allowed,
                    "fp_rate": fp_rate
                }),
            )
        })
        .collect();

    // 2. Guard log
    static DENY_RE: OnceLock<Regex> = OnceLock::new();
    static DENY_NEW_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCKED_CMD_RE: OnceLock<Regex> = OnceLock::new();
    static RO_CMD_RE: OnceLock<Regex> = OnceLock::new();
    let deny_re = DENY_RE.get_or_init(|| Regex::new(r"^\S+\s+DENY\s+rule=(\S+)\s+role=(\S+)\s+::\s*(.*)$").unwrap());
    let deny_new_re = DENY_NEW_RE.get_or_init(|| Regex::new(r"^\S+\s+DENY\s+role=(\S+)\s+rule=(\S+)\s+(?:target=)?(.*)$").unwrap());
    let blocked_re = BLOCKED_CMD_RE.get_or_init(|| Regex::new(r"(?i)Lệnh bị chặn:\s*(.*)$").unwrap());
    let ro_re = RO_CMD_RE.get_or_init(|| Regex::new(r"(?i)^(?:git\s+(?:log|diff|show|grep)|rg|grep|echo|cat|head|tail|sed\s+-n)\b").unwrap());

    struct RuleStat {
        rule: String,
        count: u64,
        roles: BTreeMap<String, u64>,
        sample: String,
    }
    let mut total_denies = 0u64;
    let mut retired_denies = 0u64;
    let mut role_expired = 0u64;
    let mut guard_errors = 0u64;
    let mut rule_map: HashMap<String, RuleStat> = HashMap::new();
    let mut retired_rule_map: HashMap<String, RuleStat> = HashMap::new();
    let mut last_role_expired_ms: HashMap<String, i64> = HashMap::new();
    let mut last_guard_burst: HashMap<(String, String), i64> = HashMap::new();
    let suspect_fp: Vec<Value> = Vec::new();
    let _ = (&blocked_re, &ro_re);
    if let Ok(raw) = fs::read_to_string(&guard_log_path) {
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            let line_ts_ms = line.split_whitespace().next().and_then(parse_iso_epoch_ms);
            if let Some(cut) = cutoff_ms {
                if line_ts_ms.map(|t| t < cut).unwrap_or(true) {
                    continue;
                }
            }
            if line.contains(" ROLE-EXPIRED ") {
                let expired_role = line
                    .split("value=")
                    .nth(1)
                    .and_then(|s| s.split_whitespace().next())
                    .unwrap_or("default")
                    .to_string();
                let is_dup = line_ts_ms.is_some_and(|t| {
                    last_role_expired_ms
                        .get(&expired_role)
                        .is_some_and(|prev| (t - *prev).abs() <= 600_000)
                });
                if !is_dup {
                    role_expired += 1;
                    if let Some(t) = line_ts_ms {
                        last_role_expired_ms.insert(expired_role, t);
                    }
                }
                continue;
            }
            if line.contains(" GUARD-ERROR ") {
                guard_errors += 1;
                continue;
            }
            let (rule, role, reason) = if let Some(cap) = deny_re.captures(line) {
                (cap[1].to_string(), cap[2].to_string(), cap[3].to_string())
            } else if let Some(cap) = deny_new_re.captures(line) {
                (cap[2].to_string(), cap[1].to_string(), cap[3].to_string())
            } else {
                continue;
            };
            if let Some(t) = line_ts_ms {
                let gkey = (rule.clone(), role.clone());
                if last_guard_burst.get(&gkey).is_some_and(|prev| (t - *prev).abs() <= 2000) {
                    continue;
                }
                last_guard_burst.insert(gkey, t);
            }
            let reason = reason.as_str();
            if rule.starts_with("R8") {
                retired_denies += 1;
                let entry = retired_rule_map.entry(rule.clone()).or_insert_with(|| RuleStat {
                    rule: rule.clone(),
                    count: 0,
                    roles: BTreeMap::new(),
                    sample: String::new(),
                });
                entry.count += 1;
                *entry.roles.entry(role.clone()).or_insert(0) += 1;
                if entry.sample.is_empty() {
                    entry.sample = reason.chars().take(140).collect();
                }
                continue;
            }
            total_denies += 1;
            let entry = rule_map.entry(rule.clone()).or_insert_with(|| RuleStat {
                rule: rule.clone(),
                count: 0,
                roles: BTreeMap::new(),
                sample: String::new(),
            });
            entry.count += 1;
            *entry.roles.entry(role.clone()).or_insert(0) += 1;
            if entry.sample.is_empty() {
                entry.sample = reason.chars().take(140).collect();
            }
        }
    }
    let mut rvec: Vec<RuleStat> = rule_map.into_values().collect();
    rvec.sort_by(|a, b| b.count.cmp(&a.count));
    let top_rules: Vec<Value> = rvec
        .into_iter()
        .take(10)
        .map(|r| json!({ "rule": r.rule, "count": r.count, "roles": r.roles, "sample": r.sample }))
        .collect();
    let mut retired_vec: Vec<RuleStat> = retired_rule_map.into_values().collect();
    retired_vec.sort_by(|a, b| b.count.cmp(&a.count));
    let retired_rules: Vec<Value> = retired_vec
        .into_iter()
        .map(|r| json!({ "rule": r.rule, "count": r.count, "roles": r.roles, "sample": r.sample }))
        .collect();

    // 3. Allowlist
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let warn_ms = (warn_days as i64) * 86_400_000;
    let mut allow_total = 0usize;
    let mut expired = Vec::new();
    let mut expiring_soon = Vec::new();
    let mut active = Vec::new();
    let mut allow_err: Option<String> = None;

    if let Ok(raw) = fs::read_to_string(&registry_path) {
        match serde_json::from_str::<Value>(&raw) {
            Ok(reg) => {
                if let Some(arr) = reg.get("enforcement").and_then(|e| e.get("allowlist")).and_then(|a| a.as_array()) {
                    allow_total = arr.len();
                    for item in arr {
                        let exp_str = item.get("expires_at").and_then(|v| v.as_str()).unwrap_or("");
                        let record = json!({
                            "id": item.get("id").and_then(|v| v.as_str()).unwrap_or("(no-id)"),
                            "rule_id": item.get("rule_id").and_then(|v| v.as_str()).unwrap_or("(unknown)"),
                            "owner": item.get("owner").and_then(|v| v.as_str()).unwrap_or("(unknown)"),
                            "expires_at": if exp_str.is_empty() { "(missing)" } else { exp_str },
                            "path_globs": item.get("path_globs").cloned().unwrap_or_else(|| json!([])),
                            "reason": item.get("reason").and_then(|v| v.as_str()).unwrap_or("")
                        });
                        match parse_iso_epoch_ms(exp_str) {
                            None => expired.push(record),
                            Some(p) if p < now_ms => expired.push(record),
                            Some(p) if p - now_ms <= warn_ms => expiring_soon.push(record),
                            Some(_) => active.push(record),
                        }
                    }
                }
            }
            Err(e) => allow_err = Some(e.to_string()),
        }
    }

    let mut allow_obj = json!({
        "total": allow_total,
        "expired": expired,
        "expiringSoon": expiring_soon,
        "active": active
    });
    if let Some(e) = allow_err {
        allow_obj["error"] = Value::String(e);
    }

    let feedback_stats = read_and_summarize_feedback(&root);
    let mut report = json!({
        "friction": {
            "total": fr_total,
            "malformed": fr_malformed,
            "kindCounts": kind_counts,
            "topGroups": top_groups
        },
        "guard": {
            "totalDenies": total_denies,
            "retiredDenies": retired_denies,
            "roleExpired": role_expired,
            "guardErrors": guard_errors,
            "topRules": top_rules,
            "retiredRules": retired_rules,
            "suspectFalsePositives": suspect_fp,
            "replayedNowAllowed": replayed_now_allowed,
            "repeatDenyBursts": repeat_deny_bursts,
            "ruleHealth": rule_health_json
        },
        "feedback": feedback_stats,
        "allowlist": allow_obj
    });

    if emit_snapshot {
        let ymd = Command::new("date")
            .args(["-u", "+%Y-%m-%d"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "snapshot".to_string());
        let snap_dir = root.join(".agent/reports/learning-baseline");
        let _ = fs::create_dir_all(&snap_dir);
        let snap_path = snap_dir.join(format!("{ymd}.json"));
        let _ = fs::write(&snap_path, serde_json::to_string_pretty(&report).unwrap());
        report["snapshotPath"] = Value::String(format!(".agent/reports/learning-baseline/{ymd}.json"));
    }

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        return EXIT_OK;
    }

    println!("=== Agent Friction & Guard Summary ===");
    println!("Friction entries: {fr_total} (malformed: {fr_malformed})");
    for g in report["friction"]["topGroups"].as_array().unwrap() {
        let smp = g["samples"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str());
        let suffix = smp.map(|s| format!(" | sample: {s}")).unwrap_or_default();
        println!("  - {}: {}{}", g["key"].as_str().unwrap(), g["count"], suffix);
    }
    if !repeat_deny_bursts.is_empty() {
        println!("\nRepeat deny bursts (>= 3x same role+rule+cmd):");
        for b in &repeat_deny_bursts {
            println!(
                "  - [{}|{}] {}x {}",
                b["rule_id"].as_str().unwrap_or("?"),
                b["role"].as_str().unwrap_or("?"),
                b["count"],
                b["sample"].as_str().unwrap_or("")
            );
        }
    }
    if !report["guard"]["replayedNowAllowed"].as_array().unwrap().is_empty() {
        println!(
            "\nReplayed historical denies now ALLOWED: {}",
            report["guard"]["replayedNowAllowed"].as_array().unwrap().len()
        );
    }
    println!(
        "\nFeedback queue: total={} open={} done={} repeat_after_done={}",
        report["feedback"]["total"],
        report["feedback"]["by_status"]["open"].as_u64().unwrap_or(0),
        report["feedback"]["by_status"]["done"].as_u64().unwrap_or(0),
        report["feedback"]["repeat_after_done"]
    );
    println!("\nGuard denies: {total_denies} | ROLE-EXPIRED: {role_expired} | GUARD-ERROR: {guard_errors}");
    for r in report["guard"]["topRules"].as_array().unwrap() {
        let roles_str = r["roles"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("  - {}: {} ({roles_str})", r["rule"].as_str().unwrap(), r["count"]);
    }
    if let Some(fps) = report["guard"]["suspectFalsePositives"].as_array() {
        if !fps.is_empty() {
            println!("\nSuspect false-positive R8 denies (read-only commands):");
            for fp in fps {
                println!("  - [{}/{}] {}", fp["rule"].as_str().unwrap(), fp["role"].as_str().unwrap(), fp["snippet"].as_str().unwrap());
            }
        }
    }
    println!(
        "\nAllowlist entries: {allow_total} (expired: {}, expiring <= {warn_days}d: {}, active: {})",
        report["allowlist"]["expired"].as_array().unwrap().len(),
        report["allowlist"]["expiringSoon"].as_array().unwrap().len(),
        report["allowlist"]["active"].as_array().unwrap().len()
    );
    for item in report["allowlist"]["expired"].as_array().unwrap() {
        println!("  - [EXPIRED] {} ({}) owner={} expires={}", item["id"].as_str().unwrap(), item["rule_id"].as_str().unwrap(), item["owner"].as_str().unwrap(), item["expires_at"].as_str().unwrap());
    }
    for item in report["allowlist"]["expiringSoon"].as_array().unwrap() {
        println!("  - [EXPIRING] {} ({}) owner={} expires={}", item["id"].as_str().unwrap(), item["rule_id"].as_str().unwrap(), item["owner"].as_str().unwrap(), item["expires_at"].as_str().unwrap());
    }
    EXIT_OK
}

pub fn run_report_context(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("cogain-fast report-context [--json] [--profile=<name>]");
        return EXIT_OK;
    }

    let json_output = args.iter().any(|a| a == "--json");
    let selected = flag_val(args, "--profile=");
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("✖ {msg}");
            return EXIT_FAIL;
        }
    };
    let budget_path = root.join(".agent/contracts/context-budget.json");
    if !budget_path.exists() {
        eprintln!("✖ Missing .agent/contracts/context-budget.json");
        return EXIT_FAIL;
    }
    let Ok(raw_b) = fs::read_to_string(&budget_path) else { return EXIT_FAIL; };
    let Ok(budget) = serde_json::from_str::<Value>(&raw_b) else { return EXIT_FAIL; };

    let mut cache: HashMap<String, (usize, usize)> = HashMap::new();
    let mut measure = |rel: &str| -> Result<(usize, usize), String> {
        if let Some(&v) = cache.get(rel) {
            return Ok(v);
        }
        let full = root.join(rel);
        if !full.exists() {
            return Err(format!("Missing {rel}"));
        }
        let bytes = fs::metadata(&full).map(|m| m.len() as usize).unwrap_or(0);
        let txt = fs::read_to_string(&full).map_err(|e| e.to_string())?;
        let chars = txt.chars().count();
        cache.insert(rel.to_string(), (bytes, chars));
        Ok((bytes, chars))
    };

    let base_files: Vec<String> = budget["base_files"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let core_files: Vec<String> = budget["core_codebase_files"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let chars_per_tok = budget["estimated_chars_per_token"].as_f64().unwrap_or(4.0);
    let to_tokens = |val: usize| -> usize { ((val as f64) / chars_per_tok).ceil() as usize };

    let mut entry_bytes = 0usize;
    let mut entry_chars = 0usize;
    for f in &base_files {
        match measure(f) {
            Ok((b, c)) => { entry_bytes += b; entry_chars += c; }
            Err(e) => { eprintln!("✖ {e}"); return EXIT_FAIL; }
        }
    }
    let mut core_bytes = 0usize;
    let mut core_chars = 0usize;
    for f in &core_files {
        match measure(f) {
            Ok((b, c)) => { core_bytes += b; core_chars += c; }
            Err(e) => { eprintln!("✖ {e}"); return EXIT_FAIL; }
        }
    }

    let Some(profiles_obj) = budget["profiles"].as_object() else {
        eprintln!("✖ Missing profiles in context-budget.json");
        return EXIT_FAIL;
    };
    let profile_names: Vec<String> = match selected {
        Some(name) => {
            if !profiles_obj.contains_key(name) {
                eprintln!("✖ Unknown profile '{name}'");
                return EXIT_FAIL;
            }
            vec![name.to_string()]
        }
        None => profiles_obj.keys().cloned().collect(),
    };

    let lim_entry = budget["limits"]["entrypoint_max_bytes"].as_u64().unwrap_or(u64::MAX) as usize;
    let lim_prof = budget["limits"]["profile_max_bytes"].as_u64().unwrap_or(u64::MAX) as usize;
    let lim_fast = budget["limits"]["fast_max_estimated_tokens"].as_u64().unwrap_or(u64::MAX) as usize;
    let lim_std = budget["limits"]["standard_max_estimated_tokens"].as_u64().unwrap_or(u64::MAX) as usize;
    let lim_eff = budget["limits"]["effective_standard_max_estimated_tokens"].as_u64().map(|v| v as usize);
    let lim_gov = budget["limits"]["governed_core_max_estimated_tokens"].as_u64().unwrap_or(u64::MAX) as usize;

    let mut results = Vec::new();
    let mut any_over = false;

    for name in profile_names {
        let profile = &profiles_obj[&name];
        let p_file = profile["file"].as_str().unwrap_or("");
        let (p_bytes, p_chars) = match measure(p_file) {
            Ok(v) => v,
            Err(e) => { eprintln!("✖ {e}"); return EXIT_FAIL; }
        };
        let dom_rule = profile["domain_rule"].as_str();
        let (dr_bytes, dr_chars) = match dom_rule {
            Some(r) => match measure(r) {
                Ok(v) => v,
                Err(e) => { eprintln!("✖ {e}"); return EXIT_FAIL; }
            },
            None => (0, 0),
        };
        let mut auto_globs: Vec<String> = Vec::new();
        if let Some(arr) = profile["auto_glob_rules"].as_array() {
            for v in arr {
                if let Some(s) = v.as_str() {
                    if !auto_globs.contains(&s.to_string()) {
                        auto_globs.push(s.to_string());
                    }
                }
            }
        } else if let Some(r) = dom_rule {
            auto_globs.push(r.to_string());
        }
        let mut ag_bytes = 0usize;
        let mut ag_chars = 0usize;
        for g in &auto_globs {
            match measure(g) {
                Ok((b, c)) => { ag_bytes += b; ag_chars += c; }
                Err(e) => { eprintln!("✖ {e}"); return EXIT_FAIL; }
            }
        }

        let fast_b = entry_bytes + p_bytes;
        let std_b = fast_b + dr_bytes;
        let eff_b = fast_b + ag_bytes;
        let gov_b = std_b + core_bytes;
        let fast_c = entry_chars + p_chars;
        let std_c = fast_c + dr_chars;
        let eff_c = fast_c + ag_chars;
        let gov_c = std_c + core_chars;

        let ok_entry = entry_bytes <= lim_entry;
        let ok_prof = p_bytes <= lim_prof;
        let ok_fast = to_tokens(fast_b) <= lim_fast;
        let ok_std = to_tokens(std_b) <= lim_std;
        let ok_eff = lim_eff.map(|l| to_tokens(eff_b) <= l).unwrap_or(true);
        let ok_gov = to_tokens(gov_b) <= lim_gov;
        if !(ok_entry && ok_prof && ok_fast && ok_std && ok_eff && ok_gov) {
            any_over = true;
        }

        results.push(json!({
            "profile": name,
            "entrypoint_bytes": entry_bytes,
            "entrypoint_chars": entry_chars,
            "profile_bytes": p_bytes,
            "profile_chars": p_chars,
            "auto_glob_rules_bytes": ag_bytes,
            "auto_glob_rules_chars": ag_chars,
            "fast_estimated_tokens": to_tokens(fast_b),
            "fast_utf8_estimated_tokens": to_tokens(fast_c),
            "standard_estimated_tokens": to_tokens(std_b),
            "standard_utf8_estimated_tokens": to_tokens(std_c),
            "effective_standard_estimated_tokens": to_tokens(eff_b),
            "effective_standard_utf8_estimated_tokens": to_tokens(eff_c),
            "governed_core_estimated_tokens": to_tokens(gov_b),
            "governed_core_utf8_estimated_tokens": to_tokens(gov_c),
            "within_budget": {
                "entrypoint": ok_entry,
                "profile": ok_prof,
                "fast": ok_fast,
                "standard": ok_std,
                "effective_standard": ok_eff,
                "governed_core": ok_gov
            }
        }));
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "estimator": "static bytes and utf8 chars / estimated_chars_per_token",
                "results": results
            }))
            .unwrap()
        );
    } else {
        for r in &results {
            println!(
                "{}: fast={} (utf8={}), standard={} (utf8={}), effective-standard={} (utf8={}), governed-core={} (utf8={}) estimated tokens",
                r["profile"].as_str().unwrap(),
                r["fast_estimated_tokens"],
                r["fast_utf8_estimated_tokens"],
                r["standard_estimated_tokens"],
                r["standard_utf8_estimated_tokens"],
                r["effective_standard_estimated_tokens"],
                r["effective_standard_utf8_estimated_tokens"],
                r["governed_core_estimated_tokens"],
                r["governed_core_utf8_estimated_tokens"]
            );
        }
        println!("Note: target source, tests, selected skills, and runtime conversation are intentionally excluded; use runtime usage when the harness exposes it.");
    }

    if any_over { EXIT_FAIL } else { EXIT_OK }
}

pub fn run_friction(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast friction add --kind <harness-error|tool-error|guard-fp> --summary <text> [--rule <id>] [--role <r>] [--target <t>] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let sub = args.first().map(|s| s.as_str()).unwrap_or("");
    if sub != "add" {
        eprintln!("✖ Subcommand friction không hợp lệ '{sub}'. Cần: add");
        return EXIT_INVALID_ARGS;
    }
    let mut kind: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut rule_id = "none".to_string();
    let mut role = std::env::var("COGAIN_AGENT_ROLE").unwrap_or_else(|_| "unknown".to_string());
    let mut target: Option<String> = None;
    let mut root_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--kind" if i + 1 < args.len() => {
                i += 1;
                kind = Some(args[i].clone());
            }
            "--summary" if i + 1 < args.len() => {
                i += 1;
                summary = Some(args[i].clone());
            }
            "--rule" if i + 1 < args.len() => {
                i += 1;
                rule_id = args[i].clone();
            }
            "--role" if i + 1 < args.len() => {
                i += 1;
                role = args[i].clone();
            }
            "--target" if i + 1 < args.len() => {
                i += 1;
                target = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    let Some(k) = kind.filter(|s| matches!(s.as_str(), "harness-error" | "tool-error" | "guard-fp")) else {
        eprintln!("✖ --kind chỉ nhận: harness-error | tool-error | guard-fp");
        return EXIT_INVALID_ARGS;
    };
    let Some(sum_raw) = summary.filter(|s| !s.trim().is_empty()) else {
        eprintln!("✖ Yêu cầu --summary <mô tả>.");
        return EXIT_INVALID_ARGS;
    };
    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("✖ {msg}");
            return EXIT_FAIL;
        }
    };
    let ts = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            format!("1970-01-01T00:00:{}Z", secs % 60)
        });
    let ev = json!({
        "v": 2,
        "ts": ts,
        "kind": k,
        "role": if role.trim().is_empty() { "unknown" } else { role.trim() },
        "rule_id": rule_id,
        "target": target.unwrap_or_default(),
        "clause": Value::Null,
        "cmd_redacted": Value::Null,
        "cmd_sha": Value::Null,
        "summary": redact_secrets(sum_raw.trim())
    });
    let friction_path = root.join(".agent/reports/agent-friction.jsonl");
    if let Err(e) = append_with_rotation(&friction_path, &serde_json::to_string(&ev).unwrap(), 2 * 1024 * 1024) {
        eprintln!("✖ Lỗi ghi agent-friction.jsonl: {e}");
        return EXIT_FAIL;
    }
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "status": "added",
                "event": ev
            }))
            .unwrap()
        );
    } else {
        println!("✔ Đã ghi friction event ({k}) -> {}", friction_path.display());
    }
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::sha256_hex;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn friction_add_and_summarize_replay_detects_fixed_fp_and_bursts() {
        let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("cogain-ops-test-{uniq}"));
        fs::create_dir_all(tmp.join(".agent/reports")).unwrap();
        let root_str = tmp.to_string_lossy().to_string();

        assert_eq!(
            run_friction(&s(&[
                "add",
                "--kind", "tool-error",
                "--rule", "R8",
                "--role", "implementer",
                "--summary", "Fake failure Bearer topsecret_123",
                "--root", &root_str
            ])),
            EXIT_OK
        );

        // Append 3 repeated v2 guard-deny events for a now-allowed read-only command (`rg` with quoted write-word)
        let cmd = "rg -n \"Update\\(\" backend/src/";
        let sha = sha256_hex(cmd.as_bytes());
        let fr_path = tmp.join(".agent/reports/agent-friction.jsonl");
        for _ in 0..3 {
            let line = serde_json::to_string(&json!({
                "v": 2,
                "ts": "2026-12-03T00:00:00Z",
                "kind": "guard-deny",
                "role": "coordinator",
                "rule_id": "R8",
                "target": "Bash",
                "clause": cmd,
                "cmd_redacted": cmd,
                "cmd_sha": sha,
                "summary": "historical deny"
            }))
            .unwrap();
            append_with_rotation(&fr_path, &line, 2 * 1024 * 1024).unwrap();
        }
        let raw = fs::read_to_string(&fr_path).unwrap();
        assert!(!raw.contains("topsecret_123"));

        // Run summarize-friction with --snapshot and verify snapshot file exists and records replay + burst
        let root_flag = format!("--root={root_str}");
        assert_eq!(run_summarize_friction(&s(&[&root_flag, "--snapshot", "--json"])), EXIT_OK);
        let snap_dir = tmp.join(".agent/reports/learning-baseline");
        let snap_file = fs::read_dir(&snap_dir)
            .unwrap()
            .flatten()
            .next()
            .expect("snapshot json created")
            .path();
        let snap: Value = serde_json::from_str(&fs::read_to_string(snap_file).unwrap()).unwrap();
        assert_eq!(snap["guard"]["replayedNowAllowed"].as_array().unwrap().len(), 1);
        assert_eq!(snap["guard"]["repeatDenyBursts"].as_array().unwrap().len(), 1);
        assert_eq!(snap["guard"]["ruleHealth"]["R8"]["replayed_now_allowed"], 3);

        let _ = fs::remove_dir_all(&tmp);
    }
}

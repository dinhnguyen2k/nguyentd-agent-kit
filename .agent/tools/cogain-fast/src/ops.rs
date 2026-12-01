use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_OK};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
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

pub fn run_summarize_friction(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast summarize-friction\n\nDùng:\n  cogain-fast summarize-friction [--json] [--warn-days=14] [--friction=<p>] [--guard-log=<p>] [--registry=<p>]"
        );
        return EXIT_OK;
    }

    let json_output = args.iter().any(|a| a == "--json");
    let warn_days: u64 = flag_val(args, "--warn-days=")
        .and_then(|s| s.parse().ok())
        .unwrap_or(14)
        .max(1);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let friction_path = cwd.join(flag_val(args, "--friction=").unwrap_or(".agent/reports/agent-friction.jsonl"));
    let guard_log_path = cwd.join(flag_val(args, "--guard-log=").unwrap_or(".agent/reports/boundary-guard.log"));
    let registry_path = cwd.join(flag_val(args, "--registry=").unwrap_or(".agent/contracts/agent-registry.json"));

    // 1. Friction
    struct FrGroup {
        key: String,
        count: u64,
        samples: Vec<String>,
    }
    let mut fr_total = 0usize;
    let mut fr_malformed = 0usize;
    let mut fr_groups: HashMap<String, FrGroup> = HashMap::new();
    if let Ok(raw) = fs::read_to_string(&friction_path) {
        let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
        for line in &lines {
            let Ok(entry) = serde_json::from_str::<Value>(line) else {
                fr_malformed += 1;
                continue;
            };
            let key = ["rule_id", "category", "type", "skill"]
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
        fr_total = lines.len() - fr_malformed;
    }
    let mut fr_vec: Vec<FrGroup> = fr_groups.into_values().collect();
    fr_vec.sort_by(|a, b| b.count.cmp(&a.count));
    let top_groups: Vec<Value> = fr_vec
        .into_iter()
        .take(10)
        .map(|g| json!({ "key": g.key, "count": g.count, "samples": g.samples }))
        .collect();

    // 2. Guard log
    static DENY_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCKED_CMD_RE: OnceLock<Regex> = OnceLock::new();
    static RO_CMD_RE: OnceLock<Regex> = OnceLock::new();
    let deny_re = DENY_RE.get_or_init(|| Regex::new(r"^\S+\s+DENY\s+rule=(\S+)\s+role=(\S+)\s+::\s*(.*)$").unwrap());
    let blocked_re = BLOCKED_CMD_RE.get_or_init(|| Regex::new(r"(?i)Lệnh bị chặn:\s*(.*)$").unwrap());
    let ro_re = RO_CMD_RE.get_or_init(|| Regex::new(r"(?i)^(?:git\s+(?:log|diff|show|grep)|rg|grep|echo|cat|head|tail|sed\s+-n)\b").unwrap());

    struct RuleStat {
        rule: String,
        count: u64,
        roles: BTreeMap<String, u64>,
        sample: String,
    }
    let mut total_denies = 0u64;
    let mut role_expired = 0u64;
    let mut guard_errors = 0u64;
    let mut rule_map: HashMap<String, RuleStat> = HashMap::new();
    let mut suspect_fp: Vec<Value> = Vec::new();
    if let Ok(raw) = fs::read_to_string(&guard_log_path) {
        for line in raw.lines().filter(|l| !l.trim().is_empty()) {
            if line.contains(" ROLE-EXPIRED ") {
                role_expired += 1;
                continue;
            }
            if line.contains(" GUARD-ERROR ") {
                guard_errors += 1;
                continue;
            }
            let Some(cap) = deny_re.captures(line) else { continue };
            total_denies += 1;
            let rule = cap[1].to_string();
            let role = cap[2].to_string();
            let reason = &cap[3];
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
            if rule.starts_with("R8") && suspect_fp.len() < 10 {
                if let Some(bc) = blocked_re.captures(reason) {
                    let cmd_trim = bc[1].trim();
                    if ro_re.is_match(cmd_trim) {
                        let snip: String = cmd_trim.chars().take(140).collect();
                        suspect_fp.push(json!({ "rule": rule, "role": role, "snippet": snip }));
                    }
                }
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

    let report = json!({
        "friction": { "total": fr_total, "malformed": fr_malformed, "topGroups": top_groups },
        "guard": { "totalDenies": total_denies, "roleExpired": role_expired, "guardErrors": guard_errors, "topRules": top_rules, "suspectFalsePositives": suspect_fp },
        "allowlist": allow_obj
    });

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

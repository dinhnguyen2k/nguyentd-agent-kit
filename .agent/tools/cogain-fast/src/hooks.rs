use crate::common::{
    byte_offset_to_line_col, collect_files, resolve_target_root, to_posix_rel, EXIT_DEGRADED,
    EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::path::Path;

#[derive(Serialize)]
struct HookEntry {
    name: String,
    signature: String,
    file: String,
    line: usize,
}

#[derive(Serialize)]
struct OverrideEntry {
    file: String,
    line: usize,
    signature: String,
}

fn collect_hooks(root: &Path) -> Result<Vec<HookEntry>, String> {
    let svc_dir = root.join("backend/src/BuildingBlocks/Infrastructure/Services");
    if !svc_dir.exists() {
        return Err(format!("Không tìm thấy {}", svc_dir.display()));
    }
    let files: Vec<_> = collect_files(&svc_dir, &[".cs"], false)
        .into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("BaseService"))
                .unwrap_or(false)
        })
        .collect();
    let sig_re = Regex::new(r"\bprotected\s+virtual\s+([^\n\{;]+?\b([A-Za-z_][A-Za-z0-9_]*)\s*\([^)]*\))")
        .unwrap();
    let ws_re = Regex::new(r"\s+").unwrap();

    let mut hooks = Vec::new();
    for file in files {
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let rel = to_posix_rel(root, &file);
        for cap in sig_re.captures_iter(&text) {
            let full_match = cap.get(0).unwrap();
            let (line, _) = byte_offset_to_line_col(&text, full_match.start());
            let sig = ws_re.replace_all(&cap[1], " ").trim().to_string();
            hooks.push(HookEntry {
                name: cap[2].to_string(),
                signature: sig,
                file: rel.clone(),
                line,
            });
        }
    }
    Ok(hooks)
}

fn find_overrides(root: &Path, hook_name: &str, service_filter: Option<&str>) -> Vec<OverrideEntry> {
    let services_root = root.join("backend/src/Services");
    let search_dir = match service_filter {
        Some(svc) => services_root.join(svc),
        None => services_root,
    };
    if !search_dir.exists() {
        return Vec::new();
    }
    let files = collect_files(&search_dir, &[".cs"], false);
    let pat = format!(r"\boverride\b[^\n\{{;]*\b{}\s*\(", regex::escape(hook_name));
    let re = Regex::new(&pat).unwrap();

    let mut matches: Vec<OverrideEntry> = files
        .par_iter()
        .filter_map(|file| {
            let text = fs::read_to_string(file).ok()?;
            if !text.contains(hook_name) {
                return None;
            }
            let m = re.find(&text)?;
            let (line, _) = byte_offset_to_line_col(&text, m.start());
            let sig = text.lines().nth(line.saturating_sub(1)).unwrap_or("").trim().to_string();
            Some(OverrideEntry {
                file: to_posix_rel(root, file),
                line,
                signature: sig,
            })
        })
        .collect();
    matches.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
    matches
}

pub fn run(args: &[String]) -> i32 {
    let want_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Cogain BaseService Hook Inspector CLI (Rust, chỉ đọc)\n\nCách dùng:\n  cogain-fast inspect-hooks --list [--json]\n  cogain-fast inspect-hooks --hook <HookName> [--service <Svc>] [--json]"
        );
        return EXIT_OK;
    }

    let mut list = false;
    let mut hook: Option<String> = None;
    let mut service: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--list" => list = true,
            "--json" => {}
            "--hook" if i + 1 < args.len() => {
                i += 1;
                hook = Some(args[i].clone());
            }
            "--service" if i + 1 < args.len() => {
                i += 1;
                service = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                let err = format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}");
                if want_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "schema_version": SCHEMA_VERSION,
                            "status": "invalid_args",
                            "error": err,
                            "scope": {},
                            "findings": [],
                            "changes": [],
                            "skipped": [],
                            "verification": { "status": "not_run" }
                        }))
                        .unwrap()
                    );
                } else {
                    eprintln!("✖ {err}");
                }
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    if !list && hook.is_none() {
        let err = "Cần truyền --list hoặc --hook <HookName>.";
        if want_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "invalid_args",
                    "error": err,
                    "scope": {},
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }))
                .unwrap()
            );
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let hooks = match collect_hooks(&root) {
        Ok(h) => h,
        Err(msg) => {
            let p = json!({
                "schema_version": SCHEMA_VERSION,
                "status": "degraded",
                "error": msg,
                "scope": {},
                "findings": [],
                "changes": [],
                "skipped": [],
                "verification": { "status": "blocked" }
            });
            if want_json {
                println!("{}", serde_json::to_string_pretty(&p).unwrap());
            } else {
                eprintln!("✖ {}", p["error"].as_str().unwrap());
            }
            return EXIT_DEGRADED;
        }
    };

    if list {
        if want_json {
            let p = json!({
                "schema_version": SCHEMA_VERSION,
                "status": "ok",
                "scope": { "mode": "list", "total_hooks": hooks.len() },
                "findings": hooks,
                "changes": [],
                "skipped": [],
                "verification": { "status": "static_source_read" }
            });
            println!("{}", serde_json::to_string_pretty(&p).unwrap());
        } else {
            println!("=== BaseService Protected Virtual Hooks ({}) ===", hooks.len());
            for h in &hooks {
                println!("  {}:{} | {}", h.file, h.line, h.signature);
            }
        }
        return EXIT_OK;
    }

    let target_hook = hook.unwrap();
    let needle = target_hook.to_lowercase();
    let matched_hooks: Vec<_> = hooks
        .into_iter()
        .filter(|h| h.name.to_lowercase().contains(&needle))
        .collect();
    let overrides = find_overrides(&root, &target_hook, service.as_deref());
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "scope": { "mode": "hook", "hook": target_hook, "service": service.as_deref().unwrap_or("all") },
        "findings": [{ "hooks": matched_hooks, "overrides": overrides }],
        "changes": [],
        "skipped": [],
        "verification": { "status": "static_source_read" }
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        let ovs = payload["findings"][0]["overrides"].as_array().unwrap();
        println!("=== Hook '{target_hook}' ({} override(s)) ===", ovs.len());
        for o in ovs {
            println!("  {}:{} | {}", o["file"].as_str().unwrap(), o["line"], o["signature"].as_str().unwrap());
        }
    }
    EXIT_OK
}

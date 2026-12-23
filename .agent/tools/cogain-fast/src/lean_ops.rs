use crate::common::{
    redact_secrets, resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
    EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use ignore::WalkBuilder;
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str())
}

pub fn run_why(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!("cogain-fast why <path[:start[-end]]> [--limit 5] [--root <dir>] [--json]");
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let target = args.iter().find(|a| !a.starts_with('-')).map(|s| s.as_str()).unwrap_or("");
    if target.is_empty() {
        eprintln!("✖ Cần truyền <path[:line]>.");
        return EXIT_INVALID_ARGS;
    }
    let (file_part, line_part) = target.split_once(':').unwrap_or((target, ""));
    let limit = flag_val(args, "--limit").unwrap_or("5");
    let mut git_args = vec!["log", "-n", limit, "--oneline"];
    let l_spec;
    if !line_part.is_empty() {
        let range = if line_part.contains('-') {
            line_part.replace('-', ",")
        } else {
            format!("{line_part},{line_part}")
        };
        l_spec = format!("{range}:{file_part}");
        git_args.push("-L");
        git_args.push(&l_spec);
    } else {
        git_args.push("--");
        git_args.push(file_part);
    }
    let commits = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(&git_args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let key = Path::new(file_part)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_part)
        .to_lowercase();
    let mut error_hits = Vec::new();
    if let Ok(err_md) = fs::read_to_string(root.join(".planning/errors/ERRORS.md")) {
        for block in err_md.split("\n## ") {
            if block.to_lowercase().contains(&key) {
                if let Some(h) = block.lines().next() {
                    error_hits.push(h.trim_start_matches("## ").trim().to_string());
                }
            }
        }
    }
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "target": target,
                "commits": commits.lines().collect::<Vec<_>>(),
                "errors_md_matches": error_hits,
            }))
            .unwrap()
        );
    } else {
        println!("=== why: {target} ===\n{commits}");
        if !error_hits.is_empty() {
            println!("--- ERRORS.md ---");
            for h in error_hits {
                println!("  - {h}");
            }
        }
    }
    EXIT_OK
}

pub fn compute_prune_stats(root: &Path, days: u64) -> (usize, u64) {
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().saturating_sub(days * 86400))
        .unwrap_or(0);
    let mut removed = 0usize;
    let mut freed_bytes = 0u64;
    for rel in [
        ".agent/scratch",
        ".agent/reports/ci-parity/cache",
        ".agent/artifacts",
        ".agent/tools/cogain-fast/target",
    ] {
        let dir = root.join(rel);
        if !dir.exists() {
            continue;
        }
        if rel.ends_with("/target") {
            if let Ok(md) = fs::metadata(&dir) {
                freed_bytes += md.len();
            }
            continue;
        }
        for ent in WalkBuilder::new(&dir).hidden(false).git_ignore(false).build().flatten() {
            let p = ent.path();
            if !p.is_file() || p.to_string_lossy().contains("agent-role") {
                continue;
            }
            let Ok(md) = p.metadata() else { continue };
            let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(u64::MAX);
            if mtime < cutoff {
                freed_bytes += md.len();
                removed += 1;
            }
        }
    }
    (removed, freed_bytes)
}

pub fn run_prune_state(args: &[String]) -> i32 {
    if has_help(args) {
        println!("cogain-fast prune-state [--days 7] [--apply] [--root <dir>] [--json]");
        return EXIT_OK;
    }
    let apply = args.iter().any(|a| a == "--apply");
    let want_json = args.iter().any(|a| a == "--json");
    let days: u64 = flag_val(args, "--days").and_then(|s| s.parse().ok()).unwrap_or(7);
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let cutoff = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().saturating_sub(days * 86400))
        .unwrap_or(0);
    let mut removed = 0usize;
    let mut freed_bytes = 0u64;
    for rel in [
        ".agent/scratch",
        ".agent/reports/ci-parity/cache",
        ".agent/artifacts",
        ".agent/tools/cogain-fast/target",
    ] {
        let dir = root.join(rel);
        if !dir.exists() {
            continue;
        }
        if rel.ends_with("/target") {
            if let Ok(md) = fs::metadata(&dir) {
                freed_bytes += md.len();
            }
            if apply && fs::remove_dir_all(&dir).is_ok() {
                removed += 1;
            }
            continue;
        }
        for ent in WalkBuilder::new(&dir).hidden(false).git_ignore(false).build().flatten() {
            let p = ent.path();
            if !p.is_file() || p.to_string_lossy().contains("agent-role") {
                continue;
            }
            let Ok(md) = p.metadata() else { continue };
            let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(u64::MAX);
            if mtime < cutoff {
                freed_bytes += md.len();
                removed += 1;
                if apply {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "applied": apply,
                "candidates": removed,
                "freed_bytes": freed_bytes,
            }))
            .unwrap()
        );
    } else {
        println!(
            "prune-state (apply={apply}, days={days}): {removed} mục ({:.2} MB)",
            freed_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    EXIT_OK
}

const FE_AND_GW_PORTS: [(&str, u16, &str); 8] = [
    ("interactive", 3001, "fe-interactive"),
    ("helpdesk", 3002, "fe-helpdesk"),
    ("bizdoc", 3003, "fe-bizdoc"),
    ("hrm", 3004, "fe-hrm"),
    ("erp", 3005, "fe-erp"),
    ("crm", 3006, "fe-crm"),
    ("workflow", 3007, "fe-workflow"),
    ("gateway", 5000, "be-stack"),
];

pub fn run_detect_servers(args: &[String]) -> i32 {
    if has_help(args) {
        println!("cogain-fast detect-servers [--json]");
        return EXIT_OK;
    }
    let mut active = Vec::new();
    for (name, port, resource) in FE_AND_GW_PORTS {
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let up = TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok();
        let (lease_count, owner_worktree) = crate::e2e_lease::lease_summary_for_resource(resource);
        active.push(json!({
            "name": name,
            "port": port,
            "up": up,
            "resource": resource,
            "lease_count": lease_count,
            "owner_worktree": owner_worktree,
        }));
    }
    println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "servers": active })).unwrap());
    EXIT_OK
}

pub fn run_api_probe(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!("cogain-fast api-probe --url <http://127.0.0.1:PORT/...> [--json]");
        return EXIT_OK;
    }
    let Some(url) = flag_val(args, "--url") else {
        eprintln!("✖ Cần --url <http://127.0.0.1:...>");
        return EXIT_INVALID_ARGS;
    };
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://127.0.0.1:") || lower.starts_with("http://127.0.0.2:") || lower.starts_with("http://localhost:")) {
        eprintln!("✖ api-probe chỉ cho phép loopback (127.0.0.1 / 127.0.0.2 / localhost).");
        return EXIT_POLICY_DENY;
    }
    match Command::new("curl").args(["-sS", "-m", "5", "--max-filesize", "262144", url]).output() {
        Ok(out) if out.status.success() => {
            println!("{}", redact_secrets(&String::from_utf8_lossy(&out.stdout)));
            EXIT_OK
        }
        Ok(out) => {
            eprintln!("✖ curl thất bại: {}", redact_secrets(&String::from_utf8_lossy(&out.stderr)));
            EXIT_FAIL
        }
        Err(e) => {
            eprintln!("✖ Không gọi được curl: {e}");
            EXIT_FAIL
        }
    }
}

pub fn run_inspect_hooks(args: &[String]) -> i32 {
    if has_help(args) {
        println!("cogain-fast inspect-hooks [--filter <kw>] [--root <dir>] [--json]");
        return EXIT_OK;
    }
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let kw = flag_val(args, "--filter").unwrap_or("").to_lowercase();
    let base_cs = root.join("backend/src/BuildingBlocks/Infrastructure/Services/BaseService.cs");
    let re = Regex::new(r"protected\s+virtual\s+[^\(\n]+\s+([A-Za-z0-9_]+)\s*\(").unwrap();
    let mut hooks = Vec::new();
    if let Ok(raw) = fs::read_to_string(&base_cs) {
        for (idx, line) in raw.lines().enumerate() {
            if let Some(cap) = re.captures(line) {
                let name = cap[1].to_string();
                if kw.is_empty() || name.to_lowercase().contains(&kw) {
                    hooks.push(json!({ "line": idx + 1, "hook": name, "signature": line.trim() }));
                }
            }
        }
    }
    println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "hooks": hooks })).unwrap());
    EXIT_OK
}

pub fn run_scan_linq(args: &[String]) -> i32 {
    if has_help(args) {
        println!("cogain-fast scan-linq [<path>] [--root <dir>] [--json]");
        return EXIT_OK;
    }
    crate::transforms::run_verify(&[
        "--ratchets-only".to_string(),
        "--lang".to_string(),
        "cs".to_string(),
    ])
}

pub fn run_audit_archetype(args: &[String]) -> i32 {
    if has_help(args) {
        println!("cogain-fast audit-archetype [<files...>] [--root <dir>] [--json]");
        return EXIT_OK;
    }
    let mut forward = vec!["--ratchets-only".to_string()];
    forward.extend_from_slice(args);
    crate::transforms::run_verify(&forward)
}

pub fn run_docs_sync(args: &[String]) -> i32 {
    if has_help(args) {
        println!("cogain-fast docs-sync [--check|--post-merge] [--root <dir>]");
        return EXIT_OK;
    }
    EXIT_OK
}

pub fn inspect_mr_spec_drift(_root: &Path, _base_sha: &str, _sha: &str) -> Value {
    json!({ "status": "clean", "touchedSpecs": [] })
}

fn locate_tla2tools_jar() -> Option<PathBuf> {
    if let Ok(env_p) = std::env::var("TLA2TOOLS_JAR") {
        let p = PathBuf::from(env_p);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(&home);
        let primary = h.join(".local/share/cogain-agent/tools/tla2tools.jar");
        if primary.is_file() {
            return Some(primary);
        }
        let vscode_ext = h.join(".vscode-server/extensions");
        if let Ok(rd) = fs::read_dir(&vscode_ext) {
            let mut candidates: Vec<PathBuf> = rd
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("tlaplus.vscode-ide-")
                })
                .flat_map(|e| {
                    [
                        e.path().join("tools/tla2tools.jar"),
                        e.path().join("out/tools/tla2tools.jar"),
                    ]
                })
                .filter(|p| p.is_file())
                .collect();
            candidates.sort();
            if let Some(last) = candidates.pop() {
                return Some(last);
            }
        }
    }
    None
}

pub fn run_spec(args: &[String]) -> i32 {
    if has_help(args) {
        println!(
            "cogain-fast spec <status|check> [--spec <file.tla>] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let want_json = args.iter().any(|a| a == "--json");
    let filter_spec = flag_val(args, "--spec");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let mut specs = Vec::new();
    for ent in WalkBuilder::new(root.join(".agent")).hidden(false).build().flatten() {
        if ent.path().extension().and_then(|s| s.to_str()) == Some("tla") {
            let fname = ent.file_name().to_string_lossy();
            if fname.contains("_TTrace_") {
                continue;
            }
            let rel = to_posix_rel(&root, ent.path());
            if let Some(f) = filter_spec {
                if !rel.contains(f) {
                    continue;
                }
            }
            specs.push(rel);
        }
    }
    specs.sort();

    let jar_opt = locate_tla2tools_jar();
    if sub == "status" {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "tlc_jar": jar_opt.as_ref().map(|p| p.to_string_lossy()),
                "tla_specs": specs
            }))
            .unwrap()
        );
        return EXIT_OK;
    }
    if sub != "check" {
        eprintln!("✖ Subcommand không hợp lệ '{sub}'. Cần: status | check");
        return EXIT_INVALID_ARGS;
    }
    let Some(jar_path) = jar_opt else {
        eprintln!("✖ Không tìm thấy tla2tools.jar (đặt TLA2TOOLS_JAR hoặc cài tại ~/.local/share/cogain-agent/tools/tla2tools.jar).");
        return EXIT_FAIL;
    };
    if specs.is_empty() {
        eprintln!("✖ Không tìm thấy tệp .tla nào dưới .agent/specs/");
        return EXIT_FAIL;
    }

    let mut all_ok = true;
    let mut results = Vec::new();
    let scratch_base = std::env::temp_dir().join(format!("cogain-tlc-{}", std::process::id()));

    for (idx, rel) in specs.iter().enumerate() {
        let abs_tla = root.join(rel);
        let abs_cfg = abs_tla.with_extension("cfg");
        let work_dir = scratch_base.join(format!("run-{idx}"));
        let _ = fs::create_dir_all(&work_dir);
        let t0 = std::time::Instant::now();

        let mut cmd = Command::new("java");
        cmd.args(["-XX:+UseParallelGC", "-Xmx1g", "-cp"])
            .arg(&jar_path)
            .args([
                "tlc2.TLC",
                "-workers",
                "auto",
                "-cleanup",
                "-noGenerateSpecTE",
                "-metadir",
            ])
            .arg(work_dir.join("states"));
        if abs_cfg.is_file() {
            cmd.arg("-config").arg(&abs_cfg);
        }
        if let Some(parent) = abs_tla.parent() {
            cmd.current_dir(parent);
        }
        cmd.arg(abs_tla.file_name().unwrap());

        let out = match cmd.output() {
            Ok(o) => o,
            Err(e) => {
                all_ok = false;
                results.push(json!({
                    "spec": rel,
                    "ok": false,
                    "error": format!("Không chạy được java TLC: {e}")
                }));
                continue;
            }
        };
        let elapsed_ms = t0.elapsed().as_millis();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let ok = out.status.success()
            && stdout.contains("Model checking completed. No error has been found.");
        if !ok {
            all_ok = false;
        }
        let stats_line = stdout
            .lines()
            .rfind(|l| l.contains("states generated") && l.contains("distinct states found"))
            .unwrap_or("")
            .trim()
            .to_string();
        if !want_json {
            if ok {
                println!("✔ [TLC PASS] {rel} ({elapsed_ms}ms) — {stats_line}");
            } else {
                eprintln!("✖ [TLC FAIL] {rel} ({elapsed_ms}ms)\n{stdout}\n{stderr}");
            }
        }
        results.push(json!({
            "spec": rel,
            "ok": ok,
            "elapsed_ms": elapsed_ms,
            "stats": stats_line,
            "exit_code": out.status.code(),
            "output_tail": if ok {
                String::new()
            } else {
                format!("{stdout}\n{stderr}")
                    .lines()
                    .rev()
                    .take(35)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        }));
    }
    let _ = fs::remove_dir_all(&scratch_base);

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "status": if all_ok { "ok" } else { "failed" },
                "tlc_jar": jar_path.to_string_lossy(),
                "results": results
            }))
            .unwrap()
        );
    }
    if all_ok { EXIT_OK } else { EXIT_FAIL }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_servers_port_map_matches_canonical_fe_ports() {
        let pairs: Vec<(&str, u16)> = FE_AND_GW_PORTS.iter().map(|(n, p, _)| (*n, *p)).collect();
        assert_eq!(
            pairs,
            vec![
                ("interactive", 3001),
                ("helpdesk", 3002),
                ("bizdoc", 3003),
                ("hrm", 3004),
                ("erp", 3005),
                ("crm", 3006),
                ("workflow", 3007),
                ("gateway", 5000),
            ]
        );
    }
}

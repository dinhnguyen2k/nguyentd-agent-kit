use crate::common::{
    acquire_file_lock, append_with_rotation, now_iso_utc, redact_secrets, resolve_target_root,
    sha256_hex, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const E2E_RESOURCES: [&str; 8] = [
    "be-stack",
    "fe-interactive",
    "fe-helpdesk",
    "fe-bizdoc",
    "fe-hrm",
    "fe-erp",
    "fe-crm",
    "fe-workflow",
];

const BACKEND_ASSEMBLIES: [&str; 8] = [
    "LocalOrchestrator",
    "OcelotApiGw",
    "HR.API",
    "WorkFlow.API",
    "MasterData.API",
    "ServiceDesk.API",
    "ERP.API",
    "CRM.API",
];

const BACKEND_PORTS: [u16; 8] = [5000, 5001, 5002, 5003, 5004, 5006, 5007, 22194];

const HOST_APPSESETTING_DIRS: [&str; 7] = [
    "backend/src/ApiGateways/OcelotApiGw",
    "backend/src/Services/HR/HR.API",
    "backend/src/Services/WorkFlow/WorkFlow.API",
    "backend/src/Services/MasterData/MasterData.API",
    "backend/src/Services/ServiceDesk/ServiceDesk.API",
    "backend/src/Services/ERP/ERP.API",
    "backend/src/Services/CRM/CRM.API",
];

fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str())
}

fn print_help() {
    println!(
        "cogain-fast e2e-lease - Điều phối tài nguyên E2E đa phiên (kernel flock + startTicks)

Cách dùng:
  cogain-fast e2e-lease hold-lock --resource <R> [--timeout-ms 150000]
  cogain-fast e2e-lease status [--resource <R>] [--json]
  cogain-fast e2e-lease prune --resource <R> [--json]
  cogain-fast e2e-lease write-owner --resource <R> --json-stdin
  cogain-fast e2e-lease clear-owner --resource <R>
  cogain-fast e2e-lease write-lease --resource <R> --mode managed|user-reused --pid <pid> --start-ticks <t> --worktree <path> --fingerprint <fp> [--session-id <sid>]
  cogain-fast e2e-lease release --resource <R> --lease <id> [--graceful-ms 8000] [--skip-lock]
  cogain-fast e2e-lease stop --resource <R> [--if-idle] [--graceful-ms 8000]
  cogain-fast e2e-lease fingerprint --resource be-stack --root <worktreeRoot>
  cogain-fast e2e-lease record-anomaly --kind <kind> --resource <R> --symptom <text> [--recurrence-key <key>] [--auto-healed] [--root <dir>]

Tài nguyên hợp lệ: be-stack, fe-interactive, fe-helpdesk, fe-bizdoc, fe-hrm, fe-erp, fe-crm, fe-workflow (hoặc test-* trong test)."
    );
}

pub fn is_valid_resource(r: &str) -> bool {
    if E2E_RESOURCES.contains(&r) {
        return true;
    }
    if let Some(rest) = r.strip_prefix("test-") {
        return !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    }
    false
}

#[cfg(unix)]
fn current_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

pub fn lease_root() -> PathBuf {
    if let Ok(explicit) = std::env::var("COGAIN_E2E_LEASE_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
            return PathBuf::from(trimmed).join("cogain-e2e-leases");
        }
    }
    PathBuf::from(format!("/tmp/cogain-e2e-leases-{}", current_uid()))
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create_dir_all {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn resource_dir(resource: &str) -> PathBuf {
    lease_root().join(resource)
}

fn lock_path(resource: &str) -> PathBuf {
    resource_dir(resource).join("boot.lock")
}

fn owner_path(resource: &str) -> PathBuf {
    resource_dir(resource).join("owner.json")
}

fn leases_dir(resource: &str) -> PathBuf {
    resource_dir(resource).join("leases")
}

fn write_json_atomic(path: &Path, val: &Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Invalid path: {}", path.display()))?;
    ensure_private_dir(parent)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id(),
        nonce
    ));
    let mut data = serde_json::to_vec_pretty(val).map_err(|e| format!("serialize json: {e}"))?;
    data.push(b'\n');
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&tmp)
        .map_err(|e| format!("open tmp {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    f.write_all(&data)
        .map_err(|e| format!("write tmp {}: {e}", tmp.display()))?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), path.display())
    })
}

fn read_json_file(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

fn read_proc_stat_state_pgrp_ticks(pid: u32) -> Option<(char, u32, u64)> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let rest = raw.get(rparen + 2..)?;
    let mut fields = rest.split_whitespace();
    // After ") ": idx 0 = state (field 3), idx 1 = ppid (field 4), idx 2 = pgrp (field 5), idx 19 = startTicks (field 22)
    let state = fields.next()?.chars().next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse::<u32>().ok()?;
    let ticks = fields.nth(16)?.parse::<u64>().ok()?;
    Some((state, pgrp, ticks))
}

pub fn read_proc_stat(pid: u32) -> Option<(char, u64)> {
    let (state, _pgrp, ticks) = read_proc_stat_state_pgrp_ticks(pid)?;
    Some((state, ticks))
}

/// Fail-closed process liveness check:
/// - Missing `expected_start_ticks` -> `false`
/// - State `'Z'` (zombie) or `'X'` (dead) -> `false`
/// - `startTicks != expected_start_ticks` -> `false` (PID reuse)
pub fn is_pid_alive_exact(pid: u32, expected_start_ticks: Option<u64>) -> bool {
    let Some(expected) = expected_start_ticks else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    let Some((state, actual_ticks)) = read_proc_stat(pid) else {
        return false;
    };
    state != 'Z' && state != 'X' && actual_ticks == expected
}

fn get_boot_time_ms() -> Option<i64> {
    let raw = fs::read_to_string("/proc/stat").ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            let secs = rest.trim().parse::<i64>().ok()?;
            return Some(secs * 1000);
        }
    }
    None
}

fn get_clk_tck() -> u64 {
    static CLK: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CLK.get_or_init(|| {
        Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(100)
    })
}

fn parse_iso_utc_to_ms(iso: &str) -> Option<i64> {
    // Expects YYYY-MM-DDTHH:MM:SS(.sss)?Z
    let s = iso.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut tp = hms.split(':');
    let hh: i64 = tp.next()?.parse().ok()?;
    let mm: i64 = tp.next()?.parse().ok()?;
    let ss: i64 = tp.next()?.parse().ok()?;
    let ms: i64 = frac
        .chars()
        .take(3)
        .collect::<String>()
        .parse()
        .unwrap_or(0);
    // Howard Hinnant civil-from-days inverse
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + hh * 3600 + mm * 60 + ss) * 1000) + ms)
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn send_signal(pid: i32, sig: i32) -> bool {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe { kill(pid, sig) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, sig);
        false
    }
}

/// Returns `true` ONLY when at least one process in `pgid` exists in `/proc` with `state != 'Z' && state != 'X'`.
/// Avoids waiting the full `graceful_ms + 3000ms` when a parent calls blocking `releaseSync` before reaping a zombie child.
fn has_live_non_zombie_in_pgid(pgid: u32) -> bool {
    if pgid == 0 {
        return false;
    }
    let Ok(rd) = fs::read_dir("/proc") else {
        #[cfg(unix)]
        {
            extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            return unsafe { kill(-(pgid as i32), 0) == 0 };
        }
        #[cfg(not(unix))]
        {
            return false;
        }
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(ns) = name.to_str() else { continue };
        let Ok(pid) = ns.parse::<u32>() else { continue };
        let Some((state, pgrp, _ticks)) = read_proc_stat_state_pgrp_ticks(pid) else {
            continue;
        };
        if pgrp == pgid && state != 'Z' && state != 'X' {
            return true;
        }
    }
    false
}

const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

fn find_dcp_orphan_pids(owner_worktree_root: &str, owner_started_at_ms: i64) -> Vec<u32> {
    let mut pids = Vec::new();
    if owner_worktree_root.trim().is_empty() {
        return pids;
    }
    let boot_ms = get_boot_time_ms();
    let clk = get_clk_tck();
    let prefix = format!("{}/backend/", owner_worktree_root.trim_end_matches('/'));
    let Ok(rd) = fs::read_dir("/proc") else {
        return pids;
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let Some(ns) = name.to_str() else { continue };
        let Ok(pid) = ns.parse::<u32>() else { continue };
        if pid == std::process::id() {
            continue;
        }
        let Ok(raw_cmd) = fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let argv: Vec<String> = raw_cmd
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect();
        if argv.is_empty() {
            continue;
        }
        let bin = Path::new(&argv[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if bin != "dotnet" {
            continue;
        }
        let matches_host = argv.iter().skip(1).any(|arg| {
            arg.contains(&prefix)
                && BACKEND_ASSEMBLIES
                    .iter()
                    .any(|asm| arg.ends_with(&format!("/{asm}.dll")))
        });
        if !matches_host {
            continue;
        }
        if let (Some(bm), Some((state, ticks))) = (boot_ms, read_proc_stat(pid)) {
            if state == 'Z' || state == 'X' {
                continue;
            }
            let start_ms = bm + ((ticks as f64 / clk as f64) * 1000.0) as i64;
            if start_ms >= owner_started_at_ms - 2000 {
                pids.push(pid);
            }
        }
    }
    pids
}

fn any_backend_port_open() -> bool {
    for port in BACKEND_PORTS {
        for host in ["127.0.0.1", "127.0.0.2"] {
            if let Ok(addr) = format!("{host}:{port}").parse::<SocketAddr>() {
                if TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

fn stop_owner_process(resource: &str, owner: &Value, graceful_ms: u64) {
    let pid = owner.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let pgid = owner
        .get("pgid")
        .and_then(|v| v.as_u64())
        .unwrap_or(pid as u64) as i32;
    let start_ticks = owner.get("startTicks").and_then(|v| v.as_u64());
    let worktree = owner
        .get("worktreeRoot")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let started_ms = owner
        .get("startedAt")
        .and_then(|v| v.as_str())
        .and_then(parse_iso_utc_to_ms)
        .unwrap_or_else(now_epoch_ms);

    if is_pid_alive_exact(pid, start_ticks) && pgid > 0 {
        let pgid_u = pgid as u32;
        let _ = send_signal(-pgid, SIGTERM);
        let deadline = std::time::Instant::now() + Duration::from_millis(graceful_ms.max(200));
        while std::time::Instant::now() < deadline {
            if !is_pid_alive_exact(pid, start_ticks) && !has_live_non_zombie_in_pgid(pgid_u) {
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        if is_pid_alive_exact(pid, start_ticks) || has_live_non_zombie_in_pgid(pgid_u) {
            let _ = send_signal(-pgid, SIGKILL);
            let kill_deadline = std::time::Instant::now() + Duration::from_millis(3000);
            while std::time::Instant::now() < kill_deadline {
                if !has_live_non_zombie_in_pgid(pgid_u) && !is_pid_alive_exact(pid, start_ticks) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    if resource == "be-stack" && any_backend_port_open() {
        let orphans = find_dcp_orphan_pids(worktree, started_ms);
        if !orphans.is_empty() {
            for opid in &orphans {
                let _ = send_signal(*opid as i32, SIGTERM);
            }
            let dl = std::time::Instant::now() + Duration::from_millis(3000);
            while std::time::Instant::now() < dl {
                if orphans.iter().all(|&p| read_proc_stat(p).is_none()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            for opid in &orphans {
                if let Some((st, _)) = read_proc_stat(*opid) {
                    if st != 'Z' && st != 'X' {
                        let _ = send_signal(*opid as i32, SIGKILL);
                    }
                }
            }
        }
    }
}

fn prune_dead_leases_unlocked(resource: &str) -> (Vec<Value>, usize) {
    let dir = leases_dir(resource);
    let mut alive = Vec::new();
    let mut pruned = 0usize;
    let Ok(rd) = fs::read_dir(&dir) else {
        return (alive, 0);
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Some(val) = read_json_file(&p) else {
            let _ = fs::remove_file(&p);
            pruned += 1;
            continue;
        };
        let pid = val.get("holderPid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let ticks = val.get("holderStartTicks").and_then(|v| v.as_u64());
        if is_pid_alive_exact(pid, ticks) {
            alive.push(val);
        } else {
            let _ = fs::remove_file(&p);
            pruned += 1;
        }
    }
    alive.sort_by(|a, b| {
        let ak = a.get("leaseId").and_then(|v| v.as_str()).unwrap_or("");
        let bk = b.get("leaseId").and_then(|v| v.as_str()).unwrap_or("");
        ak.cmp(bk)
    });
    (alive, pruned)
}

fn resource_status_unlocked(resource: &str) -> Value {
    let (active_leases, pruned_dead) = prune_dead_leases_unlocked(resource);
    let owner = read_json_file(&owner_path(resource)).map(|mut o| {
        let pid = o.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let ticks = o.get("startTicks").and_then(|v| v.as_u64());
        let alive = is_pid_alive_exact(pid, ticks);
        if let Some(m) = o.as_object_mut() {
            m.insert("alive".to_string(), json!(alive));
        }
        o
    });
    if pruned_dead > 0 {
        if let Ok(root) = resolve_target_root(None) {
            record_e2e_anomaly(
                &root,
                "orphan_lease_reaped",
                resource,
                &format!("Tự dọn {pruned_dead} lease mồ côi trên '{resource}'"),
                &format!("e2e-orphan-lease-{resource}"),
                true,
            );
        }
    }
    json!({
        "resource": resource,
        "owner": owner,
        "activeLeases": active_leases,
        "activeCount": active_leases.len(),
        "prunedDeadCount": pruned_dead,
    })
}

pub fn status_all() -> Value {
    let mut map = serde_json::Map::new();
    let mut total_active = 0usize;
    let mut total_pruned = 0usize;
    for res in E2E_RESOURCES {
        let st = resource_status_unlocked(res);
        total_active += st.get("activeCount").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        total_pruned += st
            .get("prunedDeadCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        map.insert(res.to_string(), st);
    }
    json!({
        "schema_version": SCHEMA_VERSION,
        "lease_root": lease_root().to_string_lossy(),
        "totalActiveLeases": total_active,
        "totalPrunedDead": total_pruned,
        "resources": map,
    })
}

/// Returns `(resource, owner_pid, owner_pgid, live_lease_count, owner_worktree)` for all resources
/// that currently have `>= 1` live lease (used by `guard.rs` and `lean_ops.rs`).
pub fn active_owners_with_live_leases() -> Vec<(String, u32, u32, usize, String)> {
    let mut out = Vec::new();
    for res in E2E_RESOURCES {
        let (alive, _) = prune_dead_leases_unlocked(res);
        if alive.is_empty() {
            continue;
        }
        let owner = read_json_file(&owner_path(res));
        let pid = owner
            .as_ref()
            .and_then(|o| o.get("pid"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;
        let pgid = owner
            .as_ref()
            .and_then(|o| o.get("pgid"))
            .and_then(|v| v.as_u64())
            .unwrap_or(pid as u64) as u32;
        let wt = owner
            .as_ref()
            .and_then(|o| o.get("worktreeRoot"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out.push((res.to_string(), pid, pgid, alive.len(), wt));
    }
    out
}

pub fn lease_summary_for_resource(resource: &str) -> (usize, Option<String>) {
    let (alive, _) = prune_dead_leases_unlocked(resource);
    let wt = read_json_file(&owner_path(resource))
        .and_then(|o| o.get("worktreeRoot").and_then(|v| v.as_str()).map(String::from));
    (alive.len(), wt)
}

fn count_recent_friction_hits(root: &Path, recurrence_key: &str, days: u64) -> usize {
    let path = root.join(".agent/reports/agent-friction.jsonl");
    let Ok(raw) = fs::read_to_string(&path) else {
        return 0;
    };
    let cutoff_ms = now_epoch_ms().saturating_sub((days * 86400 * 1000) as i64);
    let mut hits = 0usize;
    for line in raw.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("recurrence_key").and_then(|x| x.as_str()) != Some(recurrence_key) {
            continue;
        }
        let ts_ok = v
            .get("ts")
            .and_then(|x| x.as_str())
            .and_then(parse_iso_utc_to_ms)
            .map(|ms| ms >= cutoff_ms)
            .unwrap_or(true);
        if ts_ok {
            hits += 1;
        }
    }
    hits
}

fn record_or_dedup_feedback_debt(root: &Path, recurrence_key: &str, symptom: &str, resource: &str) {
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    if let Some(parent) = fb_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let lock = root.join(".agent/scratch/.runtime/feedback.lock");
    let Ok(_guard) = acquire_file_lock(&lock, 5000, 30000) else {
        return;
    };
    let existing_raw = fs::read_to_string(&fb_path).unwrap_or_default();
    let mut rows: Vec<Value> = existing_raw
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    let clean_sym = redact_secrets(symptom).chars().take(240).collect::<String>();

    // Dedup against any currently open/triaged/approved entry with same recurrence_key
    let mut updated = false;
    for r in &mut rows {
        let st = r.get("status").and_then(|v| v.as_str()).unwrap_or("open");
        let rk = r
            .get("recurrence_key")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if rk == recurrence_key && !matches!(st, "done" | "wontfix" | "blocked-non-automatable") {
            if let Some(obj) = r.as_object_mut() {
                obj.insert("repeated".to_string(), json!(true));
                obj.insert("symptom".to_string(), json!(clean_sym));
            }
            updated = true;
            break;
        }
    }
    if updated {
        let mut out = String::new();
        for r in &rows {
            out.push_str(&r.to_string());
            out.push('\n');
        }
        let _ = fs::write(&fb_path, out);
        return;
    }

    let today = now_iso_utc()
        .get(0..10)
        .unwrap_or("2026-01-01")
        .replace('-', "");
    let prefix = format!("FB-{today}-");
    let max_seq = rows
        .iter()
        .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
        .filter_map(|id| id.strip_prefix(&prefix))
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    let new_id = format!("{prefix}{:02}", max_seq + 1);
    let entry = json!({
        "v": 1,
        "id": new_id,
        "at": now_iso_utc(),
        "source": "manual-test",
        "escaped": false,
        "scope": { "paths": [".agent/skills/playwright-skill/lib/"], "archetype": null },
        "symptom": format!("[E2E:{resource}] {clean_sym}"),
        "expected": null,
        "layer": null,
        "layer_reason": null,
        "control": null,
        "acceptance": [],
        "recurrence_key": recurrence_key,
        "repeated": false,
        "status": "open",
        "errors_ref": null,
        "event_ref": null,
        "closed_at": null
    });
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&fb_path) {
        let _ = writeln!(f, "{entry}");
    }
}

/// Auto-captures E2E anomalies into `agent-friction.jsonl`.
/// - Non-self-healing anomalies (`auto_healed == false`) immediately open/dedup a `FEEDBACK.jsonl` debt item.
/// - Self-healing anomalies (`auto_healed == true`) promote to `FEEDBACK.jsonl` if occurring >= 3 times in 7 days.
pub fn record_e2e_anomaly(
    root: &Path,
    kind: &str,
    resource: &str,
    symptom: &str,
    recurrence_key: &str,
    auto_healed: bool,
) {
    let fric_path = root.join(".agent/reports/agent-friction.jsonl");
    let event_kind = if kind == "e2e_kill_blocked" {
        "e2e-kill-blocked"
    } else if auto_healed {
        "e2e-auto-healed"
    } else {
        "e2e-anomaly"
    };
    let clean_sym = redact_secrets(symptom).chars().take(240).collect::<String>();
    let entry = json!({
        "v": 2,
        "ts": now_iso_utc(),
        "kind": event_kind,
        "role": "e2e-lease",
        "rule_id": kind,
        "resource": resource,
        "recurrence_key": recurrence_key,
        "auto_healed": auto_healed,
        "summary": clean_sym,
    });
    let _ = append_with_rotation(&fric_path, &entry.to_string(), 2 * 1024 * 1024);

    let should_promote = if !auto_healed {
        true
    } else {
        count_recent_friction_hits(root, recurrence_key, 7) >= 3
    };
    if should_promote {
        record_or_dedup_feedback_debt(root, recurrence_key, &clean_sym, resource);
    }
}

fn is_ignored_backend_rel(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    norm.contains("/bin/")
        || norm.contains("/obj/")
        || norm.contains("/Logs/")
        || norm.contains("/logs/")
        || norm.starts_with("backend/.local-aspire/.runtime/")
}

fn hash_file_into(hasher: &mut Sha256, label: &str, path: &Path) {
    if let Ok(bytes) = fs::read(path) {
        hasher.update(label.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
}

pub fn compute_backend_fingerprint(root: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    // 1. Tracked tree SHA for backend/
    let tree_sha = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD:backend"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    hasher.update(b"head-backend:");
    hasher.update(tree_sha.as_bytes());
    hasher.update(b"\n");

    // 2. Modified/untracked files under backend (excluding build/log/runtime artifacts)
    let status_out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-z", "--", "backend"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default();
    let mut dirty_rels: Vec<String> = Vec::new();
    for entry in status_out.split(|&b| b == 0) {
        if entry.len() < 4 {
            continue;
        }
        let line = String::from_utf8_lossy(entry);
        let rel = line.get(3..).unwrap_or("").trim();
        if !rel.is_empty() && !is_ignored_backend_rel(rel) {
            dirty_rels.push(rel.to_string());
        }
    }
    dirty_rels.sort();
    dirty_rels.dedup();
    for rel in dirty_rels {
        hasher.update(b"dirty:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\n");
        hash_file_into(&mut hasher, &rel, &root.join(&rel));
    }

    // 3. Key build & config files hashed in-memory only (NEVER printed/logged - R5 safe)
    for rel in [
        "backend/Directory.Build.props",
        "backend/Directory.Packages.props",
        "backend/global.json",
        "backend/src/ApiGateways/OcelotApiGw/ocelot.json",
    ] {
        hash_file_into(&mut hasher, rel, &root.join(rel));
    }
    for dir_rel in HOST_APPSESETTING_DIRS {
        let dir_abs = root.join(dir_rel);
        let Ok(rd) = fs::read_dir(&dir_abs) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("appsettings") && n.ends_with(".json") {
                    Some(n)
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        for name in names {
            let rel = format!("{dir_rel}/{name}");
            hash_file_into(&mut hasher, &rel, &dir_abs.join(&name));
        }
    }

    // 4. Runtime env flags affecting BE behavior
    for k in [
        "COGAIN_E2E_SAFE_MODE",
        "COGAIN_ASPIRE_SERVICES",
        "ASPNETCORE_ENVIRONMENT",
    ] {
        let val = std::env::var(k).unwrap_or_default();
        hasher.update(k.as_bytes());
        hasher.update(b"=");
        hasher.update(val.as_bytes());
        hasher.update(b"\n");
    }

    let digest = hasher.finalize();
    Ok(format!("sha256:{}", hex::encode(digest)))
}

fn require_resource<'a>(args: &'a [String]) -> Result<&'a str, i32> {
    let Some(res) = flag_val(args, "--resource") else {
        eprintln!("✖ Thiếu --resource <R>");
        return Err(EXIT_INVALID_ARGS);
    };
    if !is_valid_resource(res) {
        eprintln!("✖ Resource không hợp lệ: '{res}'");
        return Err(EXIT_INVALID_ARGS);
    }
    Ok(res)
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        print_help();
        return EXIT_OK;
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "hold-lock" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let timeout_ms: u64 = flag_val(rest, "--timeout-ms")
                .and_then(|s| s.parse().ok())
                .unwrap_or(150_000);
            if let Err(e) = ensure_private_dir(&resource_dir(res)) {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
            let _guard = match acquire_file_lock(&lock_path(res), timeout_ms, 0) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("✖ {e}");
                    return EXIT_FAIL;
                }
            };
            let mut out = io::stdout();
            let _ = out.write_all(b"LOCKED\n");
            let _ = out.flush();
            // Block until parent closes stdin (or dies/SIGKILL -> OS closes pipe -> kernel unlocks flock)
            let mut buf = [0u8; 64];
            let stdin = io::stdin();
            let mut handle = stdin.lock();
            loop {
                match handle.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            EXIT_OK
        }
        "status" => {
            if let Some(res) = flag_val(rest, "--resource") {
                if !is_valid_resource(res) {
                    eprintln!("✖ Resource không hợp lệ: '{res}'");
                    return EXIT_INVALID_ARGS;
                }
                let st = resource_status_unlocked(res);
                println!("{}", serde_json::to_string_pretty(&st).unwrap());
            } else {
                println!("{}", serde_json::to_string_pretty(&status_all()).unwrap());
            }
            EXIT_OK
        }
        "prune" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let _guard = acquire_file_lock(&lock_path(res), 10_000, 0).ok();
            let (alive, pruned) = prune_dead_leases_unlocked(res);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "resource": res,
                    "prunedDeadCount": pruned,
                    "activeCount": alive.len(),
                    "activeLeases": alive,
                }))
                .unwrap()
            );
            EXIT_OK
        }
        "write-owner" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let mut raw = String::new();
            if io::stdin().read_to_string(&mut raw).is_err() {
                eprintln!("✖ Không đọc được JSON từ stdin");
                return EXIT_INVALID_ARGS;
            }
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                eprintln!("✖ JSON owner không hợp lệ");
                return EXIT_INVALID_ARGS;
            };
            if let Err(e) = write_json_atomic(&owner_path(res), &val) {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
            println!("{}", val);
            EXIT_OK
        }
        "clear-owner" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let _ = fs::remove_file(owner_path(res));
            println!("{}", json!({ "ok": true, "resource": res }));
            EXIT_OK
        }
        "write-lease" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let mode = flag_val(rest, "--mode").unwrap_or("managed");
            if !matches!(mode, "managed" | "user-reused") {
                eprintln!("✖ --mode phải là managed hoặc user-reused");
                return EXIT_INVALID_ARGS;
            }
            let pid: u32 = match flag_val(rest, "--pid").and_then(|s| s.parse().ok()) {
                Some(p) if p > 0 => p,
                _ => {
                    eprintln!("✖ Thiếu hoặc sai --pid");
                    return EXIT_INVALID_ARGS;
                }
            };
            let start_ticks: u64 = match flag_val(rest, "--start-ticks").and_then(|s| s.parse().ok())
            {
                Some(t) => t,
                None => {
                    eprintln!("✖ Thiếu hoặc sai --start-ticks");
                    return EXIT_INVALID_ARGS;
                }
            };
            let worktree = flag_val(rest, "--worktree").unwrap_or("");
            let fingerprint = flag_val(rest, "--fingerprint").unwrap_or("");
            let session_id = flag_val(rest, "--session-id")
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| {
                    std::env::var("COGAIN_SESSION_ID")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                })
                .unwrap_or_else(|| format!("pid:{pid}"));
            let nonce_src = format!(
                "{pid}:{start_ticks}:{}:{session_id}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let nonce = &sha256_hex(nonce_src.as_bytes())[..8];
            let lease_id = format!("{pid}-{start_ticks}-{nonce}");
            let lease = json!({
                "schemaVersion": 1,
                "leaseId": lease_id,
                "resource": res,
                "holderPid": pid,
                "holderStartTicks": start_ticks,
                "sessionId": session_id,
                "worktreeRoot": worktree,
                "fingerprint": fingerprint,
                "mode": mode,
                "acquiredAt": now_iso_utc(),
            });
            let path = leases_dir(res).join(format!("{lease_id}.json"));
            if let Err(e) = write_json_atomic(&path, &lease) {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
            println!("{}", lease);
            EXIT_OK
        }
        "release" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let Some(lease_id) = flag_val(rest, "--lease") else {
                eprintln!("✖ Thiếu --lease <id>");
                return EXIT_INVALID_ARGS;
            };
            let graceful_ms: u64 = flag_val(rest, "--graceful-ms")
                .and_then(|s| s.parse().ok())
                .unwrap_or(8000);
            let skip_lock = rest.iter().any(|a| a == "--skip-lock");
            let _guard = if skip_lock {
                None
            } else {
                acquire_file_lock(&lock_path(res), 30_000, 0).ok()
            };
            let lp = leases_dir(res).join(format!("{lease_id}.json"));
            let released_mode = read_json_file(&lp)
                .and_then(|v| v.get("mode").and_then(|m| m.as_str()).map(String::from))
                .unwrap_or_else(|| "managed".to_string());
            let _ = fs::remove_file(&lp);
            let (alive, pruned) = prune_dead_leases_unlocked(res);
            if pruned > 0 {
                if let Ok(root) = resolve_target_root(None) {
                    record_e2e_anomaly(
                        &root,
                        "orphan_lease_reaped",
                        res,
                        &format!("Tự dọn {pruned} lease mồ côi khi nhả '{lease_id}' trên '{res}'"),
                        &format!("e2e-orphan-lease-{res}"),
                        true,
                    );
                }
            }
            if !alive.is_empty() {
                println!(
                    "{}",
                    json!({
                        "action": "kept-alive",
                        "resource": res,
                        "remaining": alive.len(),
                        "prunedDeadCount": pruned,
                    })
                );
                return EXIT_OK;
            }
            let op = owner_path(res);
            let Some(owner) = read_json_file(&op) else {
                println!(
                    "{}",
                    json!({
                        "action": "released-user",
                        "resource": res,
                        "mode": released_mode,
                        "remaining": 0,
                        "prunedDeadCount": pruned,
                    })
                );
                return EXIT_OK;
            };
            let managed = owner.get("managedBy").and_then(|v| v.as_str()) == Some("cogain-e2e");
            if !managed || released_mode == "user-reused" {
                println!(
                    "{}",
                    json!({
                        "action": "released-user",
                        "resource": res,
                        "remaining": 0,
                        "prunedDeadCount": pruned,
                    })
                );
                return EXIT_OK;
            }
            let was_booting = owner.get("state").and_then(|v| v.as_str()) == Some("booting");
            stop_owner_process(res, &owner, graceful_ms);
            let _ = fs::remove_file(&op);
            if was_booting {
                if let Ok(root) = resolve_target_root(None) {
                    record_e2e_anomaly(
                        &root,
                        "aborted_boot_cleaned",
                        res,
                        &format!("Tự dọn owner đang boot dở trên '{res}'"),
                        &format!("e2e-aborted-boot-{res}"),
                        true,
                    );
                }
            }
            println!(
                "{}",
                json!({
                    "action": "stopped",
                    "resource": res,
                    "remaining": 0,
                    "prunedDeadCount": pruned,
                })
            );
            EXIT_OK
        }
        "stop" => {
            let res = match require_resource(rest) {
                Ok(r) => r,
                Err(c) => return c,
            };
            let graceful_ms: u64 = flag_val(rest, "--graceful-ms")
                .and_then(|s| s.parse().ok())
                .unwrap_or(8000);
            let _guard = acquire_file_lock(&lock_path(res), 30_000, 0).ok();
            let (alive, pruned) = prune_dead_leases_unlocked(res);
            if !alive.is_empty() {
                eprintln!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "refused-active-leases",
                        "resource": res,
                        "activeCount": alive.len(),
                        "activeLeases": alive,
                        "prunedDeadCount": pruned,
                    }))
                    .unwrap()
                );
                return EXIT_POLICY_DENY;
            }
            let op = owner_path(res);
            if let Some(owner) = read_json_file(&op) {
                if owner.get("managedBy").and_then(|v| v.as_str()) == Some("cogain-e2e") {
                    stop_owner_process(res, &owner, graceful_ms);
                    let _ = fs::remove_file(&op);
                    println!(
                        "{}",
                        json!({ "action": "stopped", "resource": res, "remaining": 0 })
                    );
                    return EXIT_OK;
                }
            }
            println!(
                "{}",
                json!({ "action": "noop-no-managed-owner", "resource": res, "remaining": 0 })
            );
            EXIT_OK
        }
        "fingerprint" => {
            let res = flag_val(rest, "--resource").unwrap_or("be-stack");
            if !is_valid_resource(res) {
                eprintln!("✖ Resource không hợp lệ: '{res}'");
                return EXIT_INVALID_ARGS;
            }
            let root = match resolve_target_root(flag_val(rest, "--root")) {
                Ok(r) => r,
                Err((m, c)) => {
                    eprintln!("✖ {m}");
                    return c;
                }
            };
            match compute_backend_fingerprint(&root) {
                Ok(fp) => {
                    println!("{fp}");
                    EXIT_OK
                }
                Err(e) => {
                    eprintln!("✖ {e}");
                    EXIT_FAIL
                }
            }
        }
        "record-anomaly" => {
            let Some(kind) = flag_val(rest, "--kind") else {
                eprintln!("✖ Thiếu --kind <kind>");
                return EXIT_INVALID_ARGS;
            };
            let res = flag_val(rest, "--resource").unwrap_or("be-stack");
            let Some(symptom) = flag_val(rest, "--symptom") else {
                eprintln!("✖ Thiếu --symptom <text>");
                return EXIT_INVALID_ARGS;
            };
            let rk = flag_val(rest, "--recurrence-key")
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("e2e-{kind}-{res}"));
            let auto_healed = rest.iter().any(|a| a == "--auto-healed");
            let root = match resolve_target_root(flag_val(rest, "--root")) {
                Ok(r) => r,
                Err((m, c)) => {
                    eprintln!("✖ {m}");
                    return c;
                }
            };
            record_e2e_anomaly(&root, kind, res, symptom, &rk, auto_healed);
            println!("{}", json!({ "ok": true, "kind": kind, "resource": res, "auto_healed": auto_healed }));
            EXIT_OK
        }
        other => {
            eprintln!("✖ Subcommand e2e-lease không hợp lệ: '{other}'. Dùng --help.");
            EXIT_INVALID_ARGS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn e2e_lease_liveness_is_fail_closed_and_matches_current_process() {
        let my_pid = std::process::id();
        let (state, my_ticks) = read_proc_stat(my_pid).expect("current proc stat");
        assert_ne!(state, 'Z');
        assert!(is_pid_alive_exact(my_pid, Some(my_ticks)));
        assert!(!is_pid_alive_exact(my_pid, None), "missing startTicks must be fail-closed");
        assert!(!is_pid_alive_exact(my_pid, Some(my_ticks.saturating_add(1))), "mismatched startTicks must return false");
        assert!(!is_pid_alive_exact(0, Some(my_ticks)));
    }

    #[test]
    fn e2e_lease_lifecycle_write_prune_keep_alive_and_stop_safely() {
        let _lk = TEST_ENV_LOCK.lock().unwrap();
        let tmp = std::env::temp_dir().join(format!("cogain-e2e-lease-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        std::env::set_var("COGAIN_E2E_LEASE_DIR", &tmp);

        let res = "test-unit-01";
        let my_pid = std::process::id();
        let (_, my_ticks) = read_proc_stat(my_pid).unwrap();

        // Write 2 live leases (self) + 1 dead lease (impossible startTicks)
        assert_eq!(
            run(&[
                "write-lease".into(), "--resource".into(), res.into(),
                "--mode".into(), "managed".into(), "--pid".into(), my_pid.to_string(),
                "--start-ticks".into(), my_ticks.to_string(), "--worktree".into(), "/tmp/wt-a".into(),
                "--fingerprint".into(), "fp1".into(), "--session-id".into(), "s-a".into(),
            ]),
            EXIT_OK
        );
        let dead_path = leases_dir(res).join("999999-1-dead.json");
        write_json_atomic(&dead_path, &json!({
            "leaseId": "999999-1-dead",
            "holderPid": 999999,
            "holderStartTicks": 1,
            "sessionId": "dead"
        })).unwrap();

        // Write a user-reused owner check: release should NOT kill self!
        let (alive, pruned) = prune_dead_leases_unlocked(res);
        assert_eq!(pruned, 1);
        assert_eq!(alive.len(), 1);
        let lease_id = alive[0]["leaseId"].as_str().unwrap().to_string();

        // Stop must refuse while live lease exists
        assert_eq!(
            run(&["stop".into(), "--resource".into(), res.into(), "--if-idle".into()]),
            EXIT_POLICY_DENY
        );

        // Release last lease (no owner.json) -> released-user
        assert_eq!(
            run(&["release".into(), "--resource".into(), res.into(), "--lease".into(), lease_id]),
            EXIT_OK
        );
        let (alive_after, _) = prune_dead_leases_unlocked(res);
        assert!(alive_after.is_empty());

        std::env::remove_var("COGAIN_E2E_LEASE_DIR");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn e2e_lease_auto_capture_records_and_dedups_feedback_debt() {
        let tmp = std::env::temp_dir().join(format!("cogain-e2e-anomaly-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".planning/errors")).unwrap();
        fs::create_dir_all(tmp.join(".agent/reports")).unwrap();

        // 1. Self-healing anomaly x2 -> stays in friction only (no FEEDBACK promotion yet)
        record_e2e_anomaly(&tmp, "orphan_lease_reaped", "be-stack", "dọn 1 lease", "rk-test-heal", true);
        record_e2e_anomaly(&tmp, "orphan_lease_reaped", "be-stack", "dọn 1 lease", "rk-test-heal", true);
        assert!(!tmp.join(".planning/errors/FEEDBACK.jsonl").exists());

        // 2. 3rd self-healing anomaly within 7 days -> auto-promotes to FEEDBACK.jsonl
        record_e2e_anomaly(&tmp, "orphan_lease_reaped", "be-stack", "dọn 1 lease", "rk-test-heal", true);
        let fb = fs::read_to_string(tmp.join(".planning/errors/FEEDBACK.jsonl")).unwrap();
        assert_eq!(fb.lines().count(), 1);

        // 3. Non-self-healing anomaly twice -> dedups into 1 open entry with repeated=true
        record_e2e_anomaly(&tmp, "peer_busy_timeout", "fe-bizdoc", "chờ phiên khác quá 90s", "rk-peer-busy", false);
        record_e2e_anomaly(&tmp, "peer_busy_timeout", "fe-bizdoc", "chờ phiên khác quá 90s", "rk-peer-busy", false);
        let fb2 = fs::read_to_string(tmp.join(".planning/errors/FEEDBACK.jsonl")).unwrap();
        let rows: Vec<Value> = fb2.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(rows.len(), 2, "must dedup peer_busy_timeout into 1 entry");
        let peer_row = rows.iter().find(|r| r["recurrence_key"] == "rk-peer-busy").unwrap();
        assert_eq!(peer_row["repeated"], json!(true));
        assert_eq!(peer_row["source"], json!("manual-test"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn e2e_lease_resource_validation_accepts_known_and_test_prefix() {
        for r in E2E_RESOURCES {
            assert!(is_valid_resource(r));
        }
        assert!(is_valid_resource("test-abc_123"));
        assert!(!is_valid_resource("test-"));
        assert!(!is_valid_resource("../evil"));
        assert!(!is_valid_resource("unknown"));
    }

    #[cfg(unix)]
    #[test]
    fn pgid_zombie_is_not_treated_as_live() {
        use std::os::unix::process::CommandExt;
        extern "C" {
            fn setpgid(pid: i32, pgid: i32) -> i32;
        }
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 0"]);
        unsafe {
            cmd.pre_exec(|| {
                let _ = setpgid(0, 0);
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn zombie test child");
        let cpid = child.id();

        // Wait until child exits into zombie ('Z') without calling wait() yet
        let mut became_zombie = false;
        let mut zombie_ticks = 0u64;
        let dl = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < dl {
            if let Some((state, pgrp, ticks)) = read_proc_stat_state_pgrp_ticks(cpid) {
                if state == 'Z' && pgrp == cpid {
                    became_zombie = true;
                    zombie_ticks = ticks;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(became_zombie, "child {cpid} must reach zombie state 'Z' in its own pgid");

        let t0 = std::time::Instant::now();
        assert!(!has_live_non_zombie_in_pgid(cpid), "zombie PGID must NOT be treated as live");
        let owner = json!({
            "pid": cpid,
            "pgid": cpid,
            "startTicks": zombie_ticks,
            "worktreeRoot": "/tmp/nonexistent-wt",
            "startedAt": now_iso_utc(),
        });
        stop_owner_process("fe-bizdoc", &owner, 8000);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "stop_owner_process on zombie PGID must return immediately, took {elapsed:?}"
        );

        let _ = child.wait();
        assert!(!has_live_non_zombie_in_pgid(cpid));
    }
}

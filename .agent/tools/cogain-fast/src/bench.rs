use crate::common::{redact_secrets, resolve_target_root, EXIT_FAIL, EXIT_OK};
use crate::guard::{evaluate_boundary_checks_detailed, evaluate_boundary_payload, GuardOptions};
use crate::hook_runner::evaluate_agy_pre;
use crate::ops;
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct TempBenchDir(PathBuf);

impl TempBenchDir {
    fn new(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&dir).map_err(|e| format!("create_dir_all {}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if let Some(rest) = a.strip_prefix(&format!("{key}=")) {
            return Some(rest);
        }
        if a == key && i + 1 < args.len() {
            return Some(args[i + 1].as_str());
        }
        i += 1;
    }
    None
}

fn write_json_out(out_path: &str, root: &Path, val: &Value) -> Result<PathBuf, String> {
    let p = if Path::new(out_path).is_absolute() {
        PathBuf::from(out_path)
    } else {
        root.join(out_path)
    };
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(val).map_err(|e| e.to_string())?;
    fs::write(&p, format!("{body}\n")).map_err(|e| e.to_string())?;
    Ok(p)
}

fn pct_from_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub(crate) fn summarize_latencies(mut vals: Vec<f64>) -> Value {
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = vals.len();
    let mean = if n > 0 {
        vals.iter().sum::<f64>() / n as f64
    } else {
        0.0
    };
    json!({
        "n": n,
        "min_ms": vals.first().copied().unwrap_or(0.0),
        "p50_ms": pct_from_sorted(&vals, 0.50),
        "p95_ms": pct_from_sorted(&vals, 0.95),
        "p99_ms": pct_from_sorted(&vals, 0.99),
        "max_ms": vals.last().copied().unwrap_or(0.0),
        "mean_ms": mean,
    })
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git {:?} failed: {e}", args))?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} exit {:?}: {}",
            args,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn run_live_fs_matrix(repo_root: &Path) -> (usize, usize, Vec<String>) {
    let mut passed = 0usize;
    let mut total = 0usize;
    let mut failures = Vec::new();

    let mut check = |name: &str, ok: bool, detail: String| {
        total += 1;
        if ok {
            passed += 1;
        } else {
            failures.push(format!("{name}: {detail}"));
        }
    };

    let tmp = match TempBenchDir::new("cogain-bench-live-") {
        Ok(t) => t,
        Err(e) => {
            check("temp_dir_create", false, e);
            return (passed, total, failures);
        }
    };
    let main_wt = tmp.path().join("main-repo");
    let linked_wt = tmp.path().join("wt-xlsx");
    if let Err(e) = fs::create_dir_all(main_wt.join(".agent/contracts")) {
        check("setup_main_dir", false, e.to_string());
        return (passed, total, failures);
    }
    let reg_src = repo_root.join(".agent/contracts/agent-registry.json");
    if let Err(e) = fs::copy(&reg_src, main_wt.join(".agent/contracts/agent-registry.json")) {
        check("copy_registry", false, e.to_string());
        return (passed, total, failures);
    }
    let _ = fs::create_dir_all(main_wt.join("frontend/shared/enums"));
    let _ = fs::write(
        main_wt.join("frontend/shared/enums/employee-status.enum.ts"),
        "export enum EmployeeStatus { Active = 1 }\n",
    );
    let _ = fs::write(
        main_wt.join("frontend/shared/enums/index.ts"),
        "export * from './employee-status.enum';\n",
    );

    if let Err(e) = run_git(&main_wt, &["init", "-q"])
        .and_then(|_| run_git(&main_wt, &["config", "user.email", "bench@cogain.local"]))
        .and_then(|_| run_git(&main_wt, &["config", "user.name", "Bench"]))
        .and_then(|_| run_git(&main_wt, &["add", "-A"]))
        .and_then(|_| run_git(&main_wt, &["commit", "-q", "-m", "init"]))
        .and_then(|_| {
            run_git(
                &main_wt,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "wt-bench",
                    &linked_wt.to_string_lossy(),
                ],
            )
        })
    {
        check("setup_git_worktree", false, e);
        return (passed, total, failures);
    }

    // 1. R4 live linked worktree allow vs outside deny
    let wt_target = linked_wt.join("frontend/shared/lib/excel-template-export.ts");
    let wt_opts = GuardOptions {
        root: Some(main_wt.clone()),
        sandbox: true,
        agent_name: Some("frontend-specialist".to_string()),
        check_fs: true,
        ..Default::default()
    };
    let d_wt = evaluate_boundary_payload(
        &json!({
            "tool_name": "Write",
            "tool_input": { "file_path": wt_target.to_string_lossy(), "new_content": "export const x = 1;" }
        }),
        &wt_opts,
    );
    check(
        "live_r4_linked_worktree_allow",
        !d_wt.blocked,
        format!("blocked={:?} reason={:?}", d_wt.rule_id, d_wt.reason),
    );

    let out_target = tmp.path().join("outside-repo/evil.ts");
    let d_out = evaluate_boundary_payload(
        &json!({
            "tool_name": "Write",
            "tool_input": { "file_path": out_target.to_string_lossy(), "new_content": "export const x = 1;" }
        }),
        &wt_opts,
    );
    check(
        "live_r4_outside_repo_deny",
        d_out.blocked && d_out.rule_id.as_deref() == Some("R4-outside-write-path"),
        format!("got rule={:?}", d_out.rule_id),
    );

    // 2. R10 dotted TS import inside linked worktree
    let d_enum_ok = evaluate_boundary_payload(
        &json!({
            "tool_name": "Edit",
            "tool_input": {
                "file_path": linked_wt.join("frontend/shared/enums/index.ts").to_string_lossy(),
                "new_string": "export * from './employee-status.enum';"
            }
        }),
        &wt_opts,
    );
    check(
        "live_r10_dotted_ts_allow",
        !d_enum_ok.blocked,
        format!("blocked={:?} reason={:?}", d_enum_ok.rule_id, d_enum_ok.reason),
    );

    let d_enum_bad = evaluate_boundary_payload(
        &json!({
            "tool_name": "Edit",
            "tool_input": {
                "file_path": linked_wt.join("frontend/shared/enums/index.ts").to_string_lossy(),
                "new_string": "export * from './missing-foo.enum';"
            }
        }),
        &wt_opts,
    );
    check(
        "live_r10_missing_dotted_ts_warn",
        !d_enum_bad.blocked
            && d_enum_bad.warn_only
            && d_enum_bad.rule_id.as_deref() == Some("R10-missing-static-asset"),
        format!("blocked={} warn={} rule={:?}", d_enum_bad.blocked, d_enum_bad.warn_only, d_enum_bad.rule_id),
    );

    // 3. AGY hook role resolution + tester swarm dispatch gate
    let _ = fs::create_dir_all(main_wt.join(".agent/scratch/.runtime/agy-sessions"));
    let _ = fs::write(
        main_wt.join(".agent/scratch/.runtime/agy-sessions/bench-ver-conv.json"),
        serde_json::to_string_pretty(&json!({
            "role": "tester",
            "workerName": "tester-1",
            "usedSwarmNames": [],
            "updatedAt": 9999999999999u64
        }))
        .unwrap(),
    );
    let agy_ver_build = evaluate_agy_pre(&json!({
        "toolName": "run_command",
        "cwd": main_wt.to_string_lossy(),
        "conversationId": "bench-ver-conv",
        "tool_input": { "CommandLine": "bash backend/fast-build.sh backend/tests/HR.Tests.csproj" }
    }));
    check(
        "live_agy_tester_role_allow_build",
        agy_ver_build.get("decision").and_then(|v| v.as_str()) == Some("allow"),
        format!("got {agy_ver_build}"),
    );

    let agy_swarm_ver = evaluate_agy_pre(&json!({
        "toolName": "swarm",
        "cwd": main_wt.to_string_lossy(),
        "conversationId": "bench-main-conv",
        "tool_input": { "action": "add", "name": "tester-1", "brief": "allowed_paths: backend/tests/**\nacceptance: Run targeted build and tests." }
    }));
    check(
        "live_agy_swarm_tester_valid_brief_allow",
        agy_swarm_ver.get("decision").and_then(|v| v.as_str()) == Some("allow"),
        format!("got {agy_swarm_ver}"),
    );

    let agy_swarm_be_bad = evaluate_agy_pre(&json!({
        "toolName": "swarm",
        "cwd": main_wt.to_string_lossy(),
        "conversationId": "bench-main-conv",
        "tool_input": { "action": "add", "name": "be-1", "brief": "Fix service code." }
    }));
    check(
        "live_agy_swarm_backend_missing_scope_deny",
        agy_swarm_be_bad.get("decision").and_then(|v| v.as_str()) == Some("deny"),
        format!("got {agy_swarm_be_bad}"),
    );

    // 4. Telemetry round-trip (guard write -> ops summarize-friction parse)
    let log_opts = GuardOptions {
        root: Some(main_wt.clone()),
        sandbox: false,
        env_role: Some("implementer".to_string()),
        state_role: Some(String::new()),
        ..Default::default()
    };
    let _ = evaluate_boundary_checks_detailed(
        &[json!({
            "tool_name": "Bash",
            "tool_input": { "command": "rg -n foo backend/ && dotnet test backend/CogainSolution.sln" }
        })],
        &log_opts,
    );
    let fric_path = main_wt.join(".agent/reports/agent-friction.jsonl");
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&fric_path) {
        let _ = writeln!(
            f,
            "{}",
            json!({
                "timestamp": "2026-12-02T00:52:40Z",
                "kind": "harness_bug",
                "summary": "synthetic round-trip check"
            })
        );
    }
    let guard_log_path = main_wt.join(".agent/reports/boundary-guard.log");
    let guard_raw = fs::read_to_string(&guard_log_path).unwrap_or_default();
    let fric_raw = fs::read_to_string(&fric_path).unwrap_or_default();
    let parsed_deny = guard_raw.lines().filter(|l| l.contains(" DENY role=implementer rule=R1-test-runner ")).count();
    let parsed_fric_lines = fric_raw.lines().filter(|l| !l.trim().is_empty()).count();
    let uncat = fric_raw
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| {
            ["rule_id", "category", "type", "kind", "skill"]
                .iter()
                .all(|k| e.get(*k).and_then(|v| v.as_str()).unwrap_or("").is_empty())
        })
        .count();
    check(
        "live_telemetry_roundtrip",
        parsed_deny >= 1 && parsed_fric_lines >= 2 && uncat == 0,
        format!("parsed_deny={parsed_deny} fric_lines={parsed_fric_lines} uncat={uncat}"),
    );

    (passed, total, failures)
}

pub fn run_bench_static(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast bench-static - Benchmark Tầng 1 (guard matrix, live worktree/role/telemetry, latency, context budget)

Cách dùng:
  cogain-fast bench-static [--root <dir>] [--iterations <N>] [--out <path>] [--json]"
        );
        return EXIT_OK;
    }
    let as_json = args.iter().any(|a| a == "--json");
    let root_arg = flag_val(args, "--root");
    let out_arg = flag_val(args, "--out");
    let iters: usize = flag_val(args, "--iterations")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20)
        .clamp(3, 500);

    let root = match resolve_target_root(root_arg) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("{msg}");
            return code;
        }
    };

    // 1. Load & verify guard-fixtures.json (with duplicate ID check)
    let fixtures_path = root.join(".agent/evals/guard-fixtures.json");
    let fixtures_raw = match fs::read_to_string(&fixtures_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("✖ Không đọc được {}: {e}", fixtures_path.display());
            return EXIT_FAIL;
        }
    };
    let fixtures_val: Value = match serde_json::from_str(&fixtures_raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("✖ JSON lỗi ở {}: {e}", fixtures_path.display());
            return EXIT_FAIL;
        }
    };
    let cases = fixtures_val
        .get("cases")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut seen_ids = HashSet::new();
    let mut duplicate_ids = Vec::new();
    let mut fixture_failures = Vec::new();
    let mut fixture_passed = 0usize;

    let mut compiled_cases: Vec<(String, Value, GuardOptions, String, Option<String>)> = Vec::new();
    for tc in &cases {
        let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !seen_ids.insert(id.clone()) {
            duplicate_ids.push(id.clone());
        }
        let Some(payload) = tc.get("payload").cloned() else { continue };
        let expected_decision = tc
            .get("expected_decision")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let expected_rule = tc
            .get("expected_rule")
            .and_then(|v| v.as_str())
            .map(String::from);
        let tc_opts = tc.get("options");
        let guard_opts = GuardOptions {
            root: Some(root.clone()),
            sandbox: true,
            agent_name: tc_opts.and_then(|o| o.get("agentName")).and_then(|v| v.as_str()).map(String::from),
            role_override: tc_opts.and_then(|o| o.get("roleOverride")).and_then(|v| v.as_str()).map(String::from),
            env_role: tc_opts.and_then(|o| o.get("envRole")).and_then(|v| v.as_str()).map(String::from),
            state_role: tc_opts.and_then(|o| o.get("stateRole")).and_then(|v| v.as_str()).map(String::from),
            cli_mode: tc_opts.and_then(|o| o.get("cliMode")).and_then(|v| v.as_bool()).unwrap_or(false),
            check_fs: tc_opts.and_then(|o| o.get("checkFs")).and_then(|v| v.as_bool()).unwrap_or(false),
            allowlist: tc_opts.and_then(|o| o.get("allowlist")).cloned(),
            checkout_roots: tc_opts
                .and_then(|o| o.get("checkoutRoots"))
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default(),
            conversation_id: None,
            slice_allowed_paths: Vec::new(),
        };
        compiled_cases.push((id, payload, guard_opts, expected_decision, expected_rule));
    }

    for (id, payload, opts, exp_dec, exp_rule) in &compiled_cases {
        let d = evaluate_boundary_payload(payload, opts);
        let got_dec = if d.blocked { "deny" } else { "allow" };
        if got_dec != exp_dec {
            fixture_failures.push(format!("{id}: expected {exp_dec}, got {got_dec} ({:?})", d.rule_id));
        } else if let Some(er) = exp_rule {
            if d.rule_id.as_deref() != Some(er.as_str()) {
                fixture_failures.push(format!("{id}: expected rule {er}, got {:?}", d.rule_id));
            } else {
                fixture_passed += 1;
            }
        } else {
            fixture_passed += 1;
        }
    }

    // 2. Micro-latency in-process guard batch
    let mut batch_ms = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        for (_, payload, opts, _, _) in &compiled_cases {
            let _ = evaluate_boundary_payload(payload, opts);
        }
        batch_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    // 3. End-to-end hook spawn latency (hook agy-pre via current binary)
    let hook_iters = iters.min(10);
    let mut hook_ms = Vec::with_capacity(hook_iters);
    let sample_hook_payload = serde_json::to_string(&json!({
        "toolName": "run_command",
        "cwd": root.to_string_lossy(),
        "tool_input": { "CommandLine": "git status --short" }
    }))
    .unwrap();
    if let Ok(exe) = std::env::current_exe() {
        for _ in 0..hook_iters {
            let t0 = Instant::now();
            if let Ok(mut child) = Command::new(&exe)
                .args(["hook", "agy-pre"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(sample_hook_payload.as_bytes());
                }
                let _ = child.wait();
            }
            hook_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
    }

    // 4. Live-FS Worktree & Role Propagation & Telemetry Round-Trip Matrix
    let (live_passed, live_total, live_failures) = run_live_fs_matrix(&root);

    // 5. Context budget snapshot via current binary
    let context_budget = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            Command::new(exe)
                .args(["report-context", "--json"])
                .current_dir(&root)
                .output()
                .ok()
        })
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .unwrap_or_else(|| json!({}));

    let ok = duplicate_ids.is_empty() && fixture_failures.is_empty() && live_failures.is_empty();
    let result = json!({
        "schemaVersion": 1,
        "ok": ok,
        "guardFixtures": {
            "total": compiled_cases.len(),
            "passed": fixture_passed,
            "duplicateIds": duplicate_ids,
            "failures": fixture_failures,
        },
        "liveMatrix": {
            "total": live_total,
            "passed": live_passed,
            "failures": live_failures,
        },
        "latency": {
            "guardBatchMs": summarize_latencies(batch_ms),
            "hookAgyPreSpawnMs": summarize_latencies(hook_ms),
        },
        "contextBudget": context_budget,
    });

    if let Some(out_p) = out_arg {
        if let Err(e) = write_json_out(out_p, &root, &result) {
            eprintln!("✖ Lỗi ghi {out_p}: {e}");
            return EXIT_FAIL;
        }
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
    } else {
        println!("=== Benchmark Tầng 1 (`bench-static`) ===");
        println!(
            "Guard Fixtures : {}/{} PASS (duplicate IDs: {})",
            fixture_passed,
            compiled_cases.len(),
            result["guardFixtures"]["duplicateIds"].as_array().map(|a| a.len()).unwrap_or(0)
        );
        println!("Live FS Matrix : {live_passed}/{live_total} PASS");
        println!(
            "Latency Batch  : P50={:.2}ms | P95={:.2}ms (toàn bộ {} ca)",
            result["latency"]["guardBatchMs"]["p50_ms"].as_f64().unwrap_or(0.0),
            result["latency"]["guardBatchMs"]["p95_ms"].as_f64().unwrap_or(0.0),
            compiled_cases.len()
        );
        println!(
            "Latency Hook   : P50={:.2}ms | P95={:.2}ms (`hook agy-pre` spawn)",
            result["latency"]["hookAgyPreSpawnMs"]["p50_ms"].as_f64().unwrap_or(0.0),
            result["latency"]["hookAgyPreSpawnMs"]["p95_ms"].as_f64().unwrap_or(0.0),
        );
        if !ok {
            for f in &fixture_failures {
                eprintln!("  ✖ fixture: {f}");
            }
            for f in &live_failures {
                eprintln!("  ✖ live: {f}");
            }
        }
    }

    if ok { EXIT_OK } else { EXIT_FAIL }
}

// ============================================================================
// Tầng 2: Session Operations Benchmark (`session-bench`)
// ============================================================================

fn parse_iso_epoch_secs(iso: &str) -> Option<i64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

fn epoch_secs_to_ymd_offset(secs: i64, tz_offset_secs: i64) -> String {
    let adj = secs + tz_offset_secs;
    let days = adj.div_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{d:02}")
}

#[derive(Clone, Debug, Default)]
struct ParsedSessionMetrics {
    session_id: String,
    harness: String,
    is_top_level: bool,
    first_ts: i64,
    last_ts: i64,
    active_wall_clock_sec: u64,
    user_inputs: u64,
    harness_agent_friction_turns: u64,
    product_iteration_turns: u64,
    multi_step_prompts: u64,
    multi_step_drops: u64,
    exit_plan_mode_count: u64,
    enter_plan_mode_count: u64,
    plan_review_due_interrupts: u64,
    swarm_dispatches: u64,
    subagent_dispatches: u64,
    ask_tool_calls: u64,
    hook_denies: u64,
    premise_checks_fired: u64,
    hook_deny_by_kind: BTreeMap<String, u64>,
    uncached_input_tokens: u64,
    cache_read_tokens: u64,
    output_tokens: u64,
    model_switches: u64,
    model_switch_uncached_tokens: u64,
    files_read: u64,
    duplicate_files_read: u64,
    tool_calls: u64,
    discovery_turns: u64,
    first_edit_ms: Option<u64>,
    validation_status: String,
    friction_samples: Vec<String>,
}

fn extract_user_request_text(raw: &str) -> String {
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let rest = &raw[start + "<USER_REQUEST>".len()..];
        if let Some(end) = rest.find("</USER_REQUEST>") {
            return rest[..end].trim().to_string();
        }
    }
    raw.trim().to_string()
}

fn classify_user_followup(text: &str) -> (bool, bool) {
    let low = text.to_ascii_lowercase();
    let lower_utf = text.to_lowercase();
    let trimmed = lower_utf.trim();

    static APPROVAL_RE: OnceLock<Regex> = OnceLock::new();
    let appr_re = APPROVAL_RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:(?:các\s+)?đề\s*xuất\s*(?:ổn|ok)|ok\s*(?:làm|triển\s*khai)|triển\s*khai\s*(?:đi|luôn)|tiếp\s*tục\s*(?:giúp\s*tôi|nhé|đi)?|gắn\s*tag\s*(?:đi|giúp\s*tôi)?|cấp\s*(?:full\s+)?quyền(?:\s*rồi)?)\b").unwrap()
    });
    if lower_utf.chars().count() < 140 && appr_re.is_match(trimmed) && !low.contains("lỗi") && !low.contains("chưa") && !low.contains("sao ") {
        return (false, false);
    }

    static FRICTION_RE: OnceLock<Regex> = OnceLock::new();
    let fric_re = FRICTION_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:sao không|chưa thấy|chưa tạo|cấp (?:full )?quyền|hình như không lsp|lỗi cogain|fix hẳn hoi|sao dừng|over-?egineer|over-?engineer|nghiên cứu sâu thêm|không sử dụng được hả|hiẻu khôngh|hiểu không)").unwrap()
    });
    static DELIVERY_ONLY_RE: OnceLock<Regex> = OnceLock::new();
    let deliv_re = DELIVERY_ONLY_RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:push hết|chỉ commit|đẩy lên|tạo mr mới)\b").unwrap()
    });
    static PRODUCT_RE: OnceLock<Regex> = OnceLock::new();
    let prod_re = PRODUCT_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\bux\b|\bui\b|tooltip|dialog|scroll|tìm kiếm|search|cột|bổ sung thêm|bỏ ràng buộc|nguồn tham chiếu|đổi thành|gọn hơn|kì lương|kỳ lương|is_supervisor)").unwrap()
    });

    let is_short = lower_utf.chars().count() < 140;
    let is_fric = fric_re.is_match(&lower_utf)
        || (is_short && deliv_re.is_match(trimmed) && !low.contains("lỗi"));
    let is_prod = !is_fric && prod_re.is_match(&lower_utf);
    (is_fric, is_prod)
}

fn classify_guard_deny_kind(err_str: &str) -> &'static str {
    if err_str.contains("invoke_subagent") {
        "invoke_subagent_blocked"
    } else if err_str.contains("đã dùng ở đợt trước") {
        "swarm_dup_name"
    } else if err_str.contains("allowed_paths") || err_str.contains("dispatch-contract") || err_str.contains("dispatch-gate") {
        "swarm_brief_gate"
    } else if err_str.contains("stop-gate") || err_str.contains("còn việc đang mở") {
        "stop_gate"
    } else if err_str.contains("R8-build-runner") || err_str.contains("build/typecheck") {
        "R8-build-runner"
    } else if err_str.contains("R1-test-runner") || err_str.contains("Running test suites") {
        "R1-test-runner"
    } else if err_str.contains("R2-test-write") || err_str.contains("tệp test") {
        "R2-test-write"
    } else if err_str.contains("R3-self-protect") || err_str.contains("vùng cấu hình/guard") {
        "R3-self-protect"
    } else if err_str.contains("R4-main-small-edit-limit") {
        "R4-main-small-edit-limit"
    } else if err_str.contains("R4-gate-readonly-shell") || err_str.contains("chỉ được chạy lệnh read-only") {
        "R4-gate-readonly-shell"
    } else if err_str.contains("R4-") || err_str.contains("write_paths") || err_str.contains("chỉ đọc, không được ghi") {
        "R4-write-boundary"
    } else if err_str.contains("R5-secret-inline") {
        "R5-secret-inline"
    } else if err_str.contains("R5-db-wrapper") || err_str.contains("không gọi psql trực tiếp") {
        "R5-db-wrapper"
    } else if err_str.contains("R5-") || err_str.contains("(R5)") {
        "R5-secret-read"
    } else if err_str.contains("R6-db-destructive") || err_str.contains("phá huỷ dữ liệu DB") {
        "R6-db-destructive"
    } else if err_str.contains("R7-") || err_str.contains("migration EF Core") || err_str.contains("migration/snapshot") {
        "R7-migration"
    } else if err_str.contains("R9-") || err_str.contains("dotnet ef migrations") || err_str.contains("update-db") {
        "R9-migration-runner"
    } else if err_str.contains("R11-") || err_str.contains("(R11)") {
        "R11-db-nondev-write"
    } else if err_str.contains("R10-") || err_str.contains("Asset/module import") || err_str.contains("Static asset") {
        "R10-convention"
    } else {
        "other"
    }
}

fn detect_multi_step_expectations(text: &str) -> Vec<&'static str> {
    let low = text.to_lowercase();
    let mut needs = Vec::new();
    let has_code = low.contains("sửa")
        || low.contains("fix")
        || low.contains("bỏ ràng buộc")
        || low.contains("triển khai")
        || low.contains("bổ sung")
        || low.contains("làm");
    if low.contains("push") || low.contains("đẩy") {
        needs.push("push");
    }
    if low.contains("tạo mr") || low.contains("gắn mr") || low.contains("tạo mr") {
        needs.push("mr");
    }
    if low.contains("gắn tag") || low.contains("gắn tah") || low.contains("tag") && low.contains("mr") {
        needs.push("tag");
    }
    if (low.contains("test") || low.contains("e2e") || low.contains("playwright")) && has_code {
        needs.push("verify");
    }
    if needs.len() >= 2 || (has_code && !needs.is_empty()) {
        needs
    } else {
        Vec::new()
    }
}

fn parse_agy_transcript(path: &Path, tz_offset_secs: i64, date_filter: Option<&str>, since_secs: Option<i64>) -> Option<ParsedSessionMetrics> {
    let session_id = path
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string();
    let f = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut buf = Vec::with_capacity(8192);

    let mut m = ParsedSessionMetrics {
        session_id,
        harness: "agy".to_string(),
        validation_status: "not-run".to_string(),
        ..Default::default()
    };

    let mut first_seen = false;
    let mut prev_ts: Option<i64> = None;
    let mut last_model: Option<String> = None;
    let mut first_edit_seen = false;
    let mut first_user_ts: Option<i64> = None;
    let mut read_set: HashSet<(String, String)> = HashSet::new();

    let mut cur_multi_needs: Vec<&'static str> = Vec::new();
    let mut cur_multi_satisfied: HashSet<&'static str> = HashSet::new();
    let mut cur_turn_had_assistant = false;
    let mut date_matched = date_filter.is_none() && since_secs.is_none();

    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = String::from_utf8_lossy(&buf);
        let line = trimmed.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let stype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if !first_seen {
            first_seen = true;
            m.is_top_level = stype == "USER_INPUT";
        }
        let ts = v
            .get("created_at")
            .and_then(|x| x.as_str())
            .and_then(parse_iso_epoch_secs)
            .unwrap_or(0);
        if ts > 0 {
            if m.first_ts == 0 {
                m.first_ts = ts;
            }
            m.last_ts = ts;
            if let Some(df) = date_filter {
                if epoch_secs_to_ymd_offset(ts, tz_offset_secs) == df {
                    date_matched = true;
                }
            } else if let Some(sc) = since_secs {
                if ts >= sc {
                    date_matched = true;
                }
            }
            if let Some(p) = prev_ts {
                let delta = ts - p;
                if delta > 0 && delta <= 300 {
                    m.active_wall_clock_sec += delta as u64;
                }
            }
            prev_ts = Some(ts);
        }

        let content_str = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
        let status = v.get("status").and_then(|x| x.as_str()).unwrap_or("");

        if stype == "USER_INPUT" {
            // Close previous multi-step tracking before starting new user turn
            if cur_turn_had_assistant && !cur_multi_needs.is_empty() {
                m.multi_step_prompts += 1;
                if cur_multi_needs.iter().any(|k| !cur_multi_satisfied.contains(k)) {
                    m.multi_step_drops += 1;
                }
            }
            cur_turn_had_assistant = false;
            cur_multi_satisfied.clear();
            let req = extract_user_request_text(content_str);
            cur_multi_needs = detect_multi_step_expectations(&req);

            m.user_inputs += 1;
            if m.user_inputs == 1 && first_user_ts.is_none() && ts > 0 {
                first_user_ts = Some(ts);
            } else if m.user_inputs > 1 {
                let (is_fric, is_prod) = classify_user_followup(&req);
                if is_fric {
                    m.harness_agent_friction_turns += 1;
                    if m.friction_samples.len() < 8 {
                        let snip: String = redact_secrets(&req).chars().take(180).collect();
                        if !snip.is_empty() {
                            m.friction_samples.push(snip);
                        }
                    }
                } else if is_prod {
                    m.product_iteration_turns += 1;
                }
            }
        } else if stype == "SYSTEM_MESSAGE" {
            if content_str.contains("[plan review due]") {
                m.plan_review_due_interrupts += 1;
            }
            if content_str.contains("[PREMISE-CHECK]") {
                m.premise_checks_fired += 1;
            }
        } else if stype == "PLANNER_RESPONSE" {
            cur_turn_had_assistant = true;
            if !first_edit_seen {
                m.discovery_turns += 1;
            }
            let inp = v.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            let cr = v.get("cache_read_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            let out = v.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            m.uncached_input_tokens += inp;
            m.cache_read_tokens += cr;
            m.output_tokens += out;

            if let Some(mod_name) = v.get("model").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) {
                if let Some(ref prev_mod) = last_model {
                    if prev_mod != mod_name {
                        m.model_switches += 1;
                        m.model_switch_uncached_tokens += inp;
                    }
                }
                last_model = Some(mod_name.to_string());
            }

            if let Some(tcs) = v.get("tool_calls").and_then(|x| x.as_array()) {
                for tc in tcs {
                    m.tool_calls += 1;
                    let tname = tc.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let args_str = tc.get("args").map(|x| x.to_string()).unwrap_or_default();
                    match tname {
                        "exit_plan_mode" => m.exit_plan_mode_count += 1,
                        "enter_plan_mode" => m.enter_plan_mode_count += 1,
                        "swarm" => {
                            if args_str.contains("\\\"add\\\"") || args_str.contains("\"add\"") {
                                m.swarm_dispatches += 1;
                            }
                        }
                        "invoke_subagent" => m.subagent_dispatches += 1,
                        "ask_question" | "ask" => m.ask_tool_calls += 1,
                        "read_file" => {
                            m.files_read += 1;
                            let path_k = tc.pointer("/args/Path").and_then(|x| x.as_str()).unwrap_or("").to_string();
                            let range_k = format!(
                                "{}-{}",
                                tc.pointer("/args/StartLine").and_then(|x| x.as_str()).unwrap_or(""),
                                tc.pointer("/args/EndLine").and_then(|x| x.as_str()).unwrap_or("")
                            );
                            if !path_k.is_empty() && !read_set.insert((path_k, range_k)) {
                                m.duplicate_files_read += 1;
                            }
                        }
                        "write_file" | "edit_file" => {
                            if !first_edit_seen {
                                first_edit_seen = true;
                                if let Some(u0) = first_user_ts {
                                    if ts >= u0 {
                                        m.first_edit_ms = Some(((ts - u0) as u64) * 1000);
                                    }
                                }
                            }
                        }
                        "run_command" => {
                            if args_str.contains("git push") || args_str.contains("gitlab-mr submit") {
                                cur_multi_satisfied.insert("push");
                            }
                            if args_str.contains("gitlab-mr submit") {
                                cur_multi_satisfied.insert("mr");
                            }
                            if args_str.contains("gitlab-tag") {
                                cur_multi_satisfied.insert("tag");
                            }
                            if args_str.contains("ui-probe")
                                || args_str.contains("run-ui-gate")
                                || args_str.contains("cogain-browser")
                                || args_str.contains("dotnet test")
                                || args_str.contains("vitest")
                                || args_str.contains("playwright")
                            {
                                cur_multi_satisfied.insert("verify");
                                m.validation_status = "pass".to_string();
                            }
                        }
                        _ => {}
                    }
                }
            }
        } else if status == "ERROR" {
            let err_str = v.get("error").and_then(|x| x.as_str()).unwrap_or("");
            if err_str.contains("[boundary-guard]") || err_str.contains("Permission Denied") {
                m.hook_denies += 1;
                let kind = classify_guard_deny_kind(err_str);
                *m.hook_deny_by_kind.entry(kind.to_string()).or_insert(0) += 1;
            }
        }
    }

    if cur_turn_had_assistant && !cur_multi_needs.is_empty() {
        m.multi_step_prompts += 1;
        if cur_multi_needs.iter().any(|k| !cur_multi_satisfied.contains(k)) {
            m.multi_step_drops += 1;
        }
    }

    if !date_matched || m.first_ts == 0 {
        return None;
    }
    Some(m)
}

fn collect_omp_jsonl_files(dir: &Path, is_top_level: bool, out: &mut Vec<(PathBuf, bool)>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect_omp_jsonl_files(&p, false, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            out.push((p, is_top_level));
        }
    }
}

fn parse_omp_transcript(
    path: &Path,
    is_top_level: bool,
    tz_offset_secs: i64,
    date_filter: Option<&str>,
    since_secs: Option<i64>,
) -> Option<ParsedSessionMetrics> {
    let session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("omp-session")
        .to_string();
    let f = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut buf = Vec::with_capacity(8192);
    let mut m = ParsedSessionMetrics {
        session_id,
        harness: "omp".to_string(),
        is_top_level,
        validation_status: "not-run".to_string(),
        ..Default::default()
    };
    let mut date_matched = date_filter.is_none() && since_secs.is_none();
    let mut prev_ts: Option<i64> = None;

    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ts = v
            .get("timestamp")
            .and_then(|x| x.as_str())
            .and_then(parse_iso_epoch_secs)
            .unwrap_or(0);
        if ts > 0 {
            if m.first_ts == 0 {
                m.first_ts = ts;
            }
            m.last_ts = ts;
            if let Some(df) = date_filter {
                if epoch_secs_to_ymd_offset(ts, tz_offset_secs) == df {
                    date_matched = true;
                }
            } else if let Some(sc) = since_secs {
                if ts >= sc {
                    date_matched = true;
                }
            }
            if let Some(p) = prev_ts {
                let d = ts - p;
                if d > 0 && d <= 300 {
                    m.active_wall_clock_sec += d as u64;
                }
            }
            prev_ts = Some(ts);
        }
        if v.get("type").and_then(|x| x.as_str()) != Some("message") {
            continue;
        }
        let Some(msg) = v.get("message").and_then(|x| x.as_object()) else {
            continue;
        };
        let role = msg.get("role").and_then(|x| x.as_str()).unwrap_or("");
        if role == "user" && is_top_level {
            m.user_inputs += 1;
            if m.user_inputs > 1 {
                let text = msg
                    .get("content")
                    .and_then(|x| x.as_array())
                    .and_then(|arr| arr.first())
                    .and_then(|x| x.get("text"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let (is_fric, is_prod) = classify_user_followup(text);
                if is_fric {
                    m.harness_agent_friction_turns += 1;
                    if m.friction_samples.len() < 8 {
                        let snip: String = redact_secrets(text).chars().take(180).collect();
                        if !snip.is_empty() {
                            m.friction_samples.push(snip);
                        }
                    }
                } else if is_prod {
                    m.product_iteration_turns += 1;
                }
            }
        } else if role == "assistant" {
            if let Some(usage) = msg.get("usage").and_then(|x| x.as_object()) {
                m.uncached_input_tokens += usage.get("input").and_then(|x| x.as_u64()).unwrap_or(0);
                m.cache_read_tokens += usage.get("cacheRead").and_then(|x| x.as_u64()).unwrap_or(0);
                m.output_tokens += usage.get("output").and_then(|x| x.as_u64()).unwrap_or(0);
            }
            if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
                for item in arr {
                    if item.get("type").and_then(|x| x.as_str()) == Some("toolCall") {
                        m.tool_calls += 1;
                        let tname = item.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        if tname == "read" || tname == "read_file" {
                            m.files_read += 1;
                        } else if tname == "task" {
                            m.subagent_dispatches += 1;
                        } else if tname == "ask" {
                            m.ask_tool_calls += 1;
                        }
                    }
                }
            }
        } else if role == "toolResult" {
            let is_err = msg.get("isError").and_then(|x| x.as_bool()) == Some(true);
            let txt = msg
                .get("content")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.get("text").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            if txt.contains("[PREMISE-CHECK]") {
                m.premise_checks_fired += 1;
            }
            if (is_err || txt.contains("[boundary-guard]"))
                && (txt.contains("[boundary-guard]") || txt.contains("Permission Denied"))
            {
                m.hook_denies += 1;
                let kind = classify_guard_deny_kind(&txt);
                *m.hook_deny_by_kind.entry(kind.to_string()).or_insert(0) += 1;
            }
        }
    }

    if !date_matched || m.first_ts == 0 || (m.is_top_level && m.user_inputs == 0) {
        return None;
    }
    Some(m)
}

pub(crate) fn encode_claude_workspace_slug(path: &Path) -> String {
    path.to_string_lossy().replace(['/', '\\'], "-")
}

pub(crate) fn encode_omp_workspace_slug(path: &Path, home: &str) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let stripped = if !home.is_empty() {
        raw.strip_prefix(home.trim_end_matches('/'))
            .unwrap_or(&raw)
    } else {
        raw.as_str()
    };
    stripped.replace('/', "-")
}

fn collect_worktree_roots(root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![root.to_path_buf()];
    if let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["worktree", "list", "--porcelain"])
        .stdin(Stdio::null())
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                if let Some(wt) = line.strip_prefix("worktree ") {
                    let p = PathBuf::from(wt.trim());
                    if !roots.contains(&p) {
                        roots.push(p);
                    }
                }
            }
        }
    }
    roots
}

fn agy_transcript_matches_workspace(path: &Path, wt_strings: &[String], repo_name: &str) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut buf = vec![0u8; 256 * 1024];
    let n = f.read(&mut buf).unwrap_or(0);
    if n == 0 {
        return false;
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    if wt_strings.iter().any(|w| head.contains(w.as_str())) {
        return true;
    }
    !repo_name.is_empty() && head.contains(&format!("/{repo_name}"))
}

fn extract_claude_user_text(msg: &serde_json::Map<String, Value>) -> String {
    if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
        return s.trim().to_string();
    }
    let Some(arr) = msg.get("content").and_then(|v| v.as_array()) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in arr {
        if item.get("type").and_then(|v| v.as_str()) == Some("text") {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                let tr = t.trim();
                if !tr.is_empty() && !tr.starts_with("<ide_opened_file>") && !tr.starts_with("<system-reminder>") {
                    parts.push(tr.to_string());
                }
            }
        }
    }
    parts.join(" ")
}

fn parse_claude_transcript(
    path: &Path,
    tz_offset_secs: i64,
    date_filter: Option<&str>,
    since_secs: Option<i64>,
) -> Option<ParsedSessionMetrics> {
    let session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("claude-session")
        .to_string();
    let f = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut buf = Vec::with_capacity(8192);
    let mut m = ParsedSessionMetrics {
        session_id,
        harness: "claude".to_string(),
        is_top_level: true,
        validation_status: "not-run".to_string(),
        ..Default::default()
    };
    let mut date_matched = date_filter.is_none() && since_secs.is_none();
    let mut prev_ts: Option<i64> = None;

    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed_cow = String::from_utf8_lossy(&buf);
        let line = trimmed_cow.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("isSidechain").and_then(|x| x.as_bool()) == Some(true) {
            m.is_top_level = false;
        }
        if let Some(ts) = v.get("timestamp").and_then(|x| x.as_str()).and_then(parse_iso_epoch_secs) {
            if m.first_ts == 0 {
                m.first_ts = ts;
            }
            m.last_ts = ts;
            if let Some(df) = date_filter {
                if epoch_secs_to_ymd_offset(ts, tz_offset_secs) == df {
                    date_matched = true;
                }
            } else if let Some(sc) = since_secs {
                if ts >= sc {
                    date_matched = true;
                }
            }
            if let Some(p) = prev_ts {
                let d = ts - p;
                if d > 0 && d <= 300 {
                    m.active_wall_clock_sec += d as u64;
                }
            }
            prev_ts = Some(ts);
        }

        let etype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if etype == "user" {
            if let Some(msg) = v.get("message").and_then(|x| x.as_object()) {
                let txt = extract_claude_user_text(msg);
                if !txt.is_empty() {
                    m.user_inputs += 1;
                    if m.user_inputs > 1 {
                        let (is_fric, is_prod) = classify_user_followup(&txt);
                        if is_fric {
                            m.harness_agent_friction_turns += 1;
                            if m.friction_samples.len() < 8 {
                                m.friction_samples.push(redact_secrets(&txt).chars().take(180).collect());
                            }
                        } else if is_prod {
                            m.product_iteration_turns += 1;
                        }
                    }
                }
                if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
                    for item in arr {
                        if item.get("type").and_then(|x| x.as_str()) == Some("tool_result") {
                            let raw_item = serde_json::to_string(item).unwrap_or_default();
                            if raw_item.contains("[PREMISE-CHECK]") {
                                m.premise_checks_fired += 1;
                            }
                            if item.get("is_error").and_then(|x| x.as_bool()) == Some(true)
                                && (raw_item.contains("boundary-guard") || raw_item.contains("Permission Denied"))
                            {
                                m.hook_denies += 1;
                                let kind = classify_guard_deny_kind(&raw_item);
                                *m.hook_deny_by_kind.entry(kind.to_string()).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
        } else if etype == "assistant" {
            if let Some(msg) = v.get("message").and_then(|x| x.as_object()) {
                if let Some(usage) = msg.get("usage").and_then(|x| x.as_object()) {
                    m.uncached_input_tokens += usage.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    m.cache_read_tokens += usage.get("cache_read_input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    m.output_tokens += usage.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                }
                if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
                    for item in arr {
                        if item.get("type").and_then(|x| x.as_str()) == Some("tool_use") {
                            m.tool_calls += 1;
                            let tname = item.get("name").and_then(|x| x.as_str()).unwrap_or("");
                            if tname == "Read" {
                                m.files_read += 1;
                            } else if tname == "Agent" || tname == "Task" {
                                m.subagent_dispatches += 1;
                            } else if tname == "AskUserQuestion" {
                                m.ask_tool_calls += 1;
                            } else if tname == "ExitPlanMode" {
                                m.exit_plan_mode_count += 1;
                            } else if tname == "EnterPlanMode" {
                                m.enter_plan_mode_count += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    if !date_matched || m.first_ts == 0 || (m.is_top_level && m.user_inputs == 0) {
        return None;
    }
    Some(m)
}

fn classify_friction_motif(sample: &str) -> (&'static str, &'static str) {
    let low = sample.to_lowercase();
    if low.contains("lsp") {
        ("lsp-diagnostics-drift", "L2")
    } else if low.contains("quyền") || low.contains("r1") || low.contains("r4") {
        ("role-boundary-friction", "L2")
    } else if low.contains("over-engineer")
        || low.contains("over-egineer")
        || low.contains("over quá")
        || low.contains("hình như over")
        || low.contains("vẽ thừa")
        || low.contains("chia quá nhiều file")
        || low.contains("tách quá nhiều file")
        || low.contains("viết quá nhiều file")
        || low.contains("quá phức tạp")
    {
        ("over-engineering-pushback", "L4")
    } else if low.contains("sao không") || low.contains("chưa thấy") || low.contains("chưa tạo") || low.contains("sao dừng") {
        ("incomplete-handoff-or-stop", "L2")
    } else if low.contains("nghiên cứu") || low.contains("hiểu không") {
        ("shallow-research-retry", "L4")
    } else {
        ("user-correction-turn", "L4")
    }
}

fn mine_friction_patterns(sessions: &[ParsedSessionMetrics]) -> Vec<Value> {
    let mut clusters: BTreeMap<String, (HashSet<String>, u64, String, Vec<String>)> = BTreeMap::new();
    for s in sessions {
        for (kind, cnt) in &s.hook_deny_by_kind {
            let key = format!("hook:{kind}");
            let entry = clusters
                .entry(key)
                .or_insert_with(|| (HashSet::new(), 0, "L2".to_string(), Vec::new()));
            entry.0.insert(s.session_id.clone());
            entry.1 += *cnt;
        }
        for smp in &s.friction_samples {
            let (motif, layer) = classify_friction_motif(smp);
            let key = format!("friction:{motif}");
            let entry = clusters
                .entry(key)
                .or_insert_with(|| (HashSet::new(), 0, layer.to_string(), Vec::new()));
            entry.0.insert(s.session_id.clone());
            entry.1 += 1;
            if entry.3.len() < 2 && !entry.3.contains(smp) {
                entry.3.push(smp.clone());
            }
        }
    }
    let mut rows: Vec<(usize, u64, String, String, Vec<String>)> = clusters
        .into_iter()
        .filter(|(_, (sids, _, _, _))| sids.len() >= 2)
        .map(|(k, (sids, occ, layer, samples))| (sids.len(), occ, k, layer, samples))
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    rows.into_iter()
        .map(|(sc, occ, k, layer, samples)| {
            json!({
                "pattern": k,
                "session_count": sc,
                "total_occurrences": occ,
                "suggested_layer": layer,
                "samples": samples,
            })
        })
        .collect()
}

pub fn run_session_bench(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast session-bench - Benchmark Tầng 2 hồi cứu tự động từ transcript AGY + OMP + Claude và log guard

Cách dùng:
  cogain-fast session-bench [--date YYYY-MM-DD | --since YYYY-MM-DD | --days N] [--harness all|agy|omp|claude] [--workspace] [--mine] [--tz-offset-hours 7] [--emit-metrics] [--out <path>] [--compare <baseline.json>] [--json]"
        );
        return EXIT_OK;
    }
    let as_json = args.iter().any(|a| a == "--json");
    let emit_metrics = args.iter().any(|a| a == "--emit-metrics");
    let workspace_only = args.iter().any(|a| a == "--workspace");
    let mine_mode = args.iter().any(|a| a == "--mine");
    let root_arg = flag_val(args, "--root");
    let date_filter = flag_val(args, "--date").map(String::from);
    let since_arg = flag_val(args, "--since");
    let default_days = if mine_mode { 180 } else { 7 };
    let days = flag_val(args, "--days")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(default_days);
    let harness_filter = flag_val(args, "--harness").unwrap_or("all");
    let tz_hours = flag_val(args, "--tz-offset-hours")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(7);
    let tz_offset_secs = tz_hours * 3600;
    let out_arg = flag_val(args, "--out");
    let compare_arg = flag_val(args, "--compare");

    let root = match resolve_target_root(root_arg) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("{msg}");
            return code;
        }
    };

    let worktree_roots = if workspace_only {
        collect_worktree_roots(&root)
    } else {
        vec![root.clone()]
    };
    let wt_strings: Vec<String> = worktree_roots
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    let repo_name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let since_secs = if date_filter.is_some() {
        None
    } else if let Some(s) = since_arg {
        parse_iso_epoch_secs(&format!("{s}T00:00:00Z")).map(|x| x - tz_offset_secs)
    } else {
        Some(now_secs - days * 86400)
    };

    let home = std::env::var("HOME").unwrap_or_default();
    let omp_allowed_slugs: HashSet<String> = worktree_roots
        .iter()
        .map(|p| encode_omp_workspace_slug(p, &home))
        .collect();
    let claude_allowed_slugs: HashSet<String> = worktree_roots
        .iter()
        .map(|p| encode_claude_workspace_slug(p))
        .collect();

    let mut agy_files = Vec::new();
    let mut omp_files: Vec<(PathBuf, bool)> = Vec::new();
    let mut claude_files = Vec::new();

    if !home.is_empty() && (harness_filter == "all" || harness_filter == "agy") {
        let brain_dir = PathBuf::from(&home).join(".gemini/antigravity-cli/brain");
        if let Ok(rd) = fs::read_dir(&brain_dir) {
            for ent in rd.flatten() {
                let p = ent.path().join(".system_generated/logs/transcript.jsonl");
                if p.is_file() {
                    if !workspace_only || agy_transcript_matches_workspace(&p, &wt_strings, &repo_name) {
                        agy_files.push(p);
                    }
                }
            }
        }
    }
    if !home.is_empty() && (harness_filter == "all" || harness_filter == "omp") {
        let omp_dir = PathBuf::from(&home).join(".omp/agent/sessions");
        if let Ok(rd) = fs::read_dir(&omp_dir) {
            for proj in rd.flatten() {
                if proj.path().is_dir() {
                    let dname = proj.file_name().to_string_lossy().into_owned();
                    if workspace_only && !omp_allowed_slugs.contains(&dname) {
                        continue;
                    }
                    collect_omp_jsonl_files(&proj.path(), true, &mut omp_files);
                }
            }
        }
    }
    if !home.is_empty() && (harness_filter == "all" || harness_filter == "claude") {
        let claude_dir = PathBuf::from(&home).join(".claude/projects");
        if let Ok(rd) = fs::read_dir(&claude_dir) {
            for proj in rd.flatten() {
                if proj.path().is_dir() {
                    let dname = proj.file_name().to_string_lossy().into_owned();
                    if workspace_only && !claude_allowed_slugs.contains(&dname) {
                        continue;
                    }
                    if let Ok(prd) = fs::read_dir(proj.path()) {
                        for f in prd.flatten() {
                            let p = f.path();
                            if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                                claude_files.push(p);
                            }
                        }
                    }
                }
            }
        }
    }

    let mut sessions: Vec<ParsedSessionMetrics> = agy_files
        .par_iter()
        .filter_map(|p| parse_agy_transcript(p, tz_offset_secs, date_filter.as_deref(), since_secs))
        .collect();
    let omp_sessions: Vec<ParsedSessionMetrics> = omp_files
        .par_iter()
        .filter_map(|(p, is_top)| parse_omp_transcript(p, *is_top, tz_offset_secs, date_filter.as_deref(), since_secs))
        .collect();
    let claude_sessions: Vec<ParsedSessionMetrics> = claude_files
        .par_iter()
        .filter_map(|p| parse_claude_transcript(p, tz_offset_secs, date_filter.as_deref(), since_secs))
        .collect();
    sessions.extend(omp_sessions);
    sessions.extend(claude_sessions);

    let mined_patterns = if mine_mode {
        mine_friction_patterns(&sessions)
    } else {
        Vec::new()
    };

    let top_sessions: Vec<&ParsedSessionMetrics> = sessions.iter().filter(|s| s.is_top_level).collect();
    let child_sessions_count = sessions.iter().filter(|s| !s.is_top_level).count();

    let total_user_inputs: u64 = top_sessions.iter().map(|s| s.user_inputs).sum();
    let total_friction_turns: u64 = top_sessions.iter().map(|s| s.harness_agent_friction_turns).sum();
    let total_product_turns: u64 = top_sessions.iter().map(|s| s.product_iteration_turns).sum();
    let total_multi_prompts: u64 = top_sessions.iter().map(|s| s.multi_step_prompts).sum();
    let total_multi_drops: u64 = top_sessions.iter().map(|s| s.multi_step_drops).sum();
    let total_exit_plan: u64 = top_sessions.iter().map(|s| s.exit_plan_mode_count).sum();
    let total_enter_plan: u64 = top_sessions.iter().map(|s| s.enter_plan_mode_count).sum();
    let total_plan_interrupts: u64 = top_sessions.iter().map(|s| s.plan_review_due_interrupts).sum();
    let total_swarms: u64 = top_sessions.iter().map(|s| s.swarm_dispatches).sum();
    let total_subagents: u64 = top_sessions.iter().map(|s| s.subagent_dispatches).sum();
    let total_ask_calls: u64 = top_sessions.iter().map(|s| s.ask_tool_calls).sum();
    let total_hook_denies: u64 = sessions.iter().map(|s| s.hook_denies).sum();
    let total_premise_checks: u64 = sessions.iter().map(|s| s.premise_checks_fired).sum();
    let total_uncached: u64 = sessions.iter().map(|s| s.uncached_input_tokens).sum();
    let total_cache_read: u64 = sessions.iter().map(|s| s.cache_read_tokens).sum();
    let total_output: u64 = sessions.iter().map(|s| s.output_tokens).sum();
    let total_model_switches: u64 = top_sessions.iter().map(|s| s.model_switches).sum();
    let total_switch_uncached: u64 = top_sessions.iter().map(|s| s.model_switch_uncached_tokens).sum();
    let total_active_wall_sec: u64 = top_sessions.iter().map(|s| s.active_wall_clock_sec).sum();

    let friction_rate = if total_user_inputs > 0 {
        total_friction_turns as f64 / total_user_inputs as f64
    } else {
        0.0
    };
    let product_iter_rate = if total_user_inputs > 0 {
        total_product_turns as f64 / total_user_inputs as f64
    } else {
        0.0
    };
    let multi_drop_rate = if total_multi_prompts > 0 {
        total_multi_drops as f64 / total_multi_prompts as f64
    } else {
        0.0
    };
    let cache_hit_pct = if total_uncached + total_cache_read > 0 {
        (total_cache_read as f64 / (total_uncached + total_cache_read) as f64) * 100.0
    } else {
        0.0
    };

    // Guard log breakdown for the matching window
    let guard_log_path = root.join(".agent/reports/boundary-guard.log");
    let mut guard_log_denies = 0u64;
    let mut guard_log_rules: BTreeMap<String, u64> = BTreeMap::new();
    if let Ok(raw) = fs::read_to_string(&guard_log_path) {
        for line in raw.lines() {
            if !line.contains(" DENY ") {
                continue;
            }
            let ts_tok = line.split_whitespace().next().unwrap_or("");
            if let Some(ts) = parse_iso_epoch_secs(ts_tok) {
                let matched = if let Some(ref df) = date_filter {
                    epoch_secs_to_ymd_offset(ts, tz_offset_secs) == *df
                } else if let Some(sc) = since_secs {
                    ts >= sc
                } else {
                    true
                };
                if !matched {
                    continue;
                }
            } else {
                continue;
            }
            guard_log_denies += 1;
            if let Some(pos) = line.find("rule=") {
                let rule = line[pos + 5..].split_whitespace().next().unwrap_or("unknown");
                *guard_log_rules.entry(rule.to_string()).or_insert(0) += 1;
            }
        }
    }

    let first_pass_count = top_sessions
        .iter()
        .filter(|s| s.harness_agent_friction_turns == 0 && s.multi_step_drops == 0)
        .count();
    let first_pass_rate = if !top_sessions.is_empty() {
        first_pass_count as f64 / top_sessions.len() as f64
    } else {
        0.0
    };

    if emit_metrics {
        let metrics_path = root.join(".agent/reports/agent-run-metrics.jsonl");
        if let Some(parent) = metrics_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&metrics_path)
        {
            for s in &top_sessions {
                let rec = json!({
                    "task_id": s.session_id,
                    "tier": if s.swarm_dispatches > 0 { "standard" } else { "fast" },
                    "owner": "main",
                    "files_read": s.files_read,
                    "duplicate_files_read": s.duplicate_files_read,
                    "input_tokens": s.uncached_input_tokens,
                    "output_tokens": s.output_tokens,
                    "cache_read_tokens": s.cache_read_tokens,
                    "turns": s.user_inputs,
                    "discovery_turns": s.discovery_turns,
                    "rework_loops": s.harness_agent_friction_turns + s.product_iteration_turns,
                    "tool_calls": s.tool_calls,
                    "duration_ms": s.active_wall_clock_sec * 1000,
                    "validation_status": s.validation_status,
                    "rework_required": s.harness_agent_friction_turns > 0 || s.multi_step_drops > 0,
                    "notes": format!("harness={};exit_plan={};hook_denies={}", s.harness, s.exit_plan_mode_count, s.hook_denies),
                });
                let _ = writeln!(f, "{rec}");
            }
        }
    }

    let session_details: Vec<Value> = top_sessions
        .iter()
        .map(|s| {
            json!({
                "session_id": s.session_id,
                "harness": s.harness,
                "user_inputs": s.user_inputs,
                "harness_agent_friction_turns": s.harness_agent_friction_turns,
                "product_iteration_turns": s.product_iteration_turns,
                "multi_step_prompts": s.multi_step_prompts,
                "multi_step_drops": s.multi_step_drops,
                "exit_plan_mode": s.exit_plan_mode_count,
                "enter_plan_mode": s.enter_plan_mode_count,
                "plan_review_due": s.plan_review_due_interrupts,
                "swarm_dispatches": s.swarm_dispatches,
                "subagent_dispatches": s.subagent_dispatches,
                "ask_tool_calls": s.ask_tool_calls,
                "hook_denies": s.hook_denies,
                "premise_checks": s.premise_checks_fired,
                "uncached_input_tokens": s.uncached_input_tokens,
                "cache_read_tokens": s.cache_read_tokens,
                "output_tokens": s.output_tokens,
                "active_wall_clock_sec": s.active_wall_clock_sec,
            })
        })
        .collect();

    let result = json!({
        "schemaVersion": 1,
        "filter": {
            "date": date_filter,
            "days": days,
            "harness": harness_filter,
            "workspace": workspace_only,
            "mine": mine_mode,
            "tzOffsetHours": tz_hours,
        },
        "counts": {
            "topLevelSessions": top_sessions.len(),
            "childSessions": child_sessions_count,
            "userInputs": total_user_inputs,
            "harnessAgentFrictionTurns": total_friction_turns,
            "productIterationTurns": total_product_turns,
            "multiStepPrompts": total_multi_prompts,
            "multiStepDrops": total_multi_drops,
            "exitPlanMode": total_exit_plan,
            "enterPlanMode": total_enter_plan,
            "planReviewDueInterrupts": total_plan_interrupts,
            "swarmDispatches": total_swarms,
            "subagentDispatches": total_subagents,
            "hookDeniesInTranscripts": total_hook_denies,
            "premiseChecksFired": total_premise_checks,
            "guardLogDenies": guard_log_denies,
            "guardLogByRule": guard_log_rules,
        },
        "kpis": {
            "harness_agent_friction_rate": friction_rate,
            "product_iteration_rate": product_iter_rate,
            "multi_step_drop_rate": multi_drop_rate,
            "first_pass_proxy_rate": first_pass_rate,
            "cache_hit_pct": cache_hit_pct,
            "uncached_input_tokens": total_uncached,
            "cache_read_tokens": total_cache_read,
            "output_tokens": total_output,
            "model_switches": total_model_switches,
            "model_switch_uncached_tokens": total_switch_uncached,
            "active_wall_clock_sec": total_active_wall_sec,
            "avg_wall_clock_sec_per_session": if top_sessions.is_empty() { 0.0 } else { total_active_wall_sec as f64 / top_sessions.len() as f64 },
            "total_ask_tool_calls": total_ask_calls,
            "avg_ask_tool_calls_per_session": if top_sessions.is_empty() { 0.0 } else { total_ask_calls as f64 / top_sessions.len() as f64 },
        },
        "sessions": session_details,
        "mined_patterns": mined_patterns,
    });

    if let Some(out_p) = out_arg {
        if let Err(e) = write_json_out(out_p, &root, &result) {
            eprintln!("✖ Lỗi ghi {out_p}: {e}");
            return EXIT_FAIL;
        }
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
    } else {
        println!("=== Benchmark Tầng 2 (`session-bench`) ===");
        println!(
            "Phiên quét     : {} phiên chính (+ {} phiên con) | {} lượt user",
            top_sessions.len(),
            child_sessions_count,
            total_user_inputs
        );
        println!(
            "Ma sát nhắc    : {total_friction_turns}/{total_user_inputs} ({:.1}%) | Lặp sản phẩm/UX: {total_product_turns}/{total_user_inputs} ({:.1}%)",
            friction_rate * 100.0,
            product_iter_rate * 100.0
        );
        println!(
            "Rơi vế sau     : {total_multi_drops}/{total_multi_prompts} ({:.1}%) | First-pass proxy: {first_pass_count}/{} ({:.1}%)",
            multi_drop_rate * 100.0,
            top_sessions.len(),
            first_pass_rate * 100.0
        );
        println!(
            "Plan-Execute   : exit_plan={total_exit_plan} | enter_plan={total_enter_plan} | ngắt 30-lượt={total_plan_interrupts} | đổi model={total_model_switches} ({} uncached tokens)",
            total_switch_uncached
        );
        println!(
            "Guard & Cache  : {} DENY trong transcript | {} DENY trong guard.log | PremiseCheck={} | Cache Hit={:.1}% | Thời gian làm thực={}s",
            total_hook_denies,
            guard_log_denies,
            total_premise_checks,
            cache_hit_pct,
            total_active_wall_sec
        );
        if mine_mode {
            println!("--- Mẫu ma sát lặp >= 2 phiên (`--mine`) ---");
            if mined_patterns.is_empty() {
                println!("  (Chưa có mẫu lặp ở >= 2 phiên trong cửa sổ {days} ngày)");
            } else {
                for item in &mined_patterns {
                    println!(
                        "  - {} | sessions={} | hits={} | gợi ý={}",
                        item["pattern"].as_str().unwrap_or(""),
                        item["session_count"].as_u64().unwrap_or(0),
                        item["total_occurrences"].as_u64().unwrap_or(0),
                        item["suggested_layer"].as_str().unwrap_or("L4")
                    );
                }
            }
        }
        if let Some(cmp_p) = compare_arg {
            let cmp_path = if Path::new(cmp_p).is_absolute() {
                PathBuf::from(cmp_p)
            } else {
                root.join(cmp_p)
            };
            if let Ok(raw) = fs::read_to_string(&cmp_path) {
                if let Ok(base) = serde_json::from_str::<Value>(&raw) {
                    let b_fric = base.pointer("/kpis/harness_agent_friction_rate").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let b_drop = base.pointer("/kpis/multi_step_drop_rate").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let b_fp = base.pointer("/kpis/first_pass_proxy_rate").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    println!("--- So sánh vs Baseline ({cmp_p}) ---");
                    println!(
                        "  Delta ma sát : {:+.1} điểm % ({:.1}% -> {:.1}%)",
                        (friction_rate - b_fric) * 100.0,
                        b_fric * 100.0,
                        friction_rate * 100.0
                    );
                    println!(
                        "  Delta rơi vế : {:+.1} điểm % ({:.1}% -> {:.1}%)",
                        (multi_drop_rate - b_drop) * 100.0,
                        b_drop * 100.0,
                        multi_drop_rate * 100.0
                    );
                    println!(
                        "  Delta lần đầu: {:+.1} điểm % ({:.1}% -> {:.1}%)",
                        (first_pass_rate - b_fp) * 100.0,
                        b_fp * 100.0,
                        first_pass_rate * 100.0
                    );
                }
            }
        }
    }

    let _ = ops::run_summarize_friction as fn(&[String]) -> i32;
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_workspace_slugs_matches_claude_and_omp_conventions() {
        let fake_home = concat!("/", "tmp/", "tester");
        let repo = PathBuf::from(fake_home).join("proj/cogain-core");
        assert_eq!(encode_omp_workspace_slug(&repo, fake_home), "-proj-cogain-core");
        assert_eq!(
            encode_claude_workspace_slug(&repo),
            format!("{}-proj-cogain-core", fake_home.replace('/', "-"))
        );
    }

    #[test]
    fn parse_claude_transcript_and_mine_patterns_require_multi_session() {
        let dir = TempBenchDir::new("claude-mine").unwrap();
        let f1 = dir.path().join("s1.jsonl");
        let f2 = dir.path().join("s2.jsonl");
        let l_u1 = r#"{"type":"user","timestamp":"2026-12-01T10:00:00Z","message":{"role":"user","content":[{"type":"text","text":"Implement feature A"}]}}"#;
        let l_a1 = r#"{"type":"assistant","timestamp":"2026-12-01T10:01:00Z","message":{"role":"assistant","usage":{"input_tokens":10,"cache_read_input_tokens":20,"output_tokens":5},"content":[{"type":"tool_use","name":"Read","input":{}}]}}"#;
        let l_u2 = r#"{"type":"user","timestamp":"2026-12-01T10:02:00Z","message":{"role":"user","content":[{"type":"text","text":"sao không chạy cogain-lsp kiểm tra?"}]}}"#;
        fs::write(&f1, format!("{l_u1}\n{l_a1}\n{l_u2}\n")).unwrap();
        fs::write(&f2, format!("{l_u1}\n{l_a1}\n{l_u2}\n")).unwrap();

        let s1 = parse_claude_transcript(&f1, 0, None, None).unwrap();
        let s2 = parse_claude_transcript(&f2, 0, None, None).unwrap();
        assert_eq!(s1.harness, "claude");
        assert_eq!(s1.harness_agent_friction_turns, 1);

        let mined = mine_friction_patterns(&[s1.clone()]);
        assert!(mined.is_empty(), "single session occurrence must be filtered out");

        let mined_two = mine_friction_patterns(&[s1, s2]);
        assert_eq!(mined_two.len(), 1);
        assert_eq!(mined_two[0]["session_count"], 2);
        assert_eq!(mined_two[0]["suggested_layer"], "L2");
    }

    #[test]
    fn classify_friction_motif_matches_english_and_vietnamese_over_engineering_pushback() {
        for sample in [
            "đang over-engineering chỗ đó rồi",
            "EnsureCodeNotDuplicatedAsync cái này hình như over rồi",
            "đừng vẽ thừa lớp bọc ở đây",
            "viết quá nhiều file cho 1 chức năng đơn giản",
            "tách quá nhiều file làm quá phức tạp",
        ] {
            assert_eq!(classify_friction_motif(sample), ("over-engineering-pushback", "L4"), "sample={sample}");
        }
        assert_eq!(classify_friction_motif("đổi tên cột tiêu đề giúp mình"), ("user-correction-turn", "L4"));
    }

    #[test]
    fn parse_omp_recursive_children_and_advisors_without_inflating_user_inputs() {
        let dir = TempBenchDir::new("omp-recursive").unwrap();
        let top = dir.path().join("sess1.jsonl");
        let sub_dir = dir.path().join("sess1");
        let adv_dir = sub_dir.join("BeWorker");
        fs::create_dir_all(&adv_dir).unwrap();
        let sub_f = sub_dir.join("BeWorker.jsonl");
        let adv_f = adv_dir.join("__advisor.1.jsonl");

        let top_lines = concat!(
            r#"{"type":"message","timestamp":"2026-12-14T10:00:00Z","message":{"role":"user","content":[{"type":"text","text":"Implement feature"}]}}"#, "\n",
            r#"{"type":"message","timestamp":"2026-12-14T10:00:10Z","message":{"role":"assistant","usage":{"input":100,"cacheRead":1000,"output":50},"content":[{"type":"toolCall","name":"task"}]}}"#, "\n"
        );
        let sub_lines = concat!(
            r#"{"type":"message","timestamp":"2026-12-14T10:00:15Z","message":{"role":"user","content":[{"type":"text","text":"sao không chạy lsp? task prompt should NOT count as human friction"}]}}"#, "\n",
            r#"{"type":"message","timestamp":"2026-12-14T10:00:25Z","message":{"role":"assistant","usage":{"input":200,"cacheRead":5000,"output":80},"content":[{"type":"toolCall","name":"read"}]}}"#, "\n"
        );
        let adv_lines = concat!(
            r#"{"type":"message","timestamp":"2026-12-14T10:00:30Z","message":{"role":"assistant","usage":{"input":50,"cacheRead":500,"output":20},"content":[]}}"#, "\n"
        );
        fs::write(&top, top_lines).unwrap();
        fs::write(&sub_f, sub_lines).unwrap();
        fs::write(&adv_f, adv_lines).unwrap();

        let mut discovered = Vec::new();
        collect_omp_jsonl_files(dir.path(), true, &mut discovered);
        assert_eq!(discovered.len(), 3, "must discover top + subagent + advisor");

        let parsed: Vec<ParsedSessionMetrics> = discovered
            .into_iter()
            .filter_map(|(p, is_top)| parse_omp_transcript(&p, is_top, 7 * 3600, Some("2026-12-14"), None))
            .collect();
        assert_eq!(parsed.len(), 3, "advisor with 0 user msgs must not be dropped");
        let top_cnt = parsed.iter().filter(|s| s.is_top_level).count();
        let child_cnt = parsed.iter().filter(|s| !s.is_top_level).count();
        assert_eq!(top_cnt, 1);
        assert_eq!(child_cnt, 2);
        let human_inputs: u64 = parsed.iter().filter(|s| s.is_top_level).map(|s| s.user_inputs).sum();
        let total_cache: u64 = parsed.iter().map(|s| s.cache_read_tokens).sum();
        assert_eq!(human_inputs, 1, "subagent task prompt must not inflate human userInputs");
        assert_eq!(total_cache, 6500, "all child + advisor cache_read tokens must be counted");
    }
}

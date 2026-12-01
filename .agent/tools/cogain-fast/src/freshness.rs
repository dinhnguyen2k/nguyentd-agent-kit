use crate::common::{resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION};
use ignore::WalkBuilder;
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn print_help() {
    println!(
        "Cogain Runtime Freshness & Benchmark Stats CLI (Rust, chỉ đọc)

Cách dùng:
  cogain-fast runtime-freshness check [--service <Name>] [--port <3001..3007>] [--root <dir>] [--json]
  cogain-fast runtime-freshness bench-stats --input <metrics.json> [--root <dir>] [--json]

Options:
  --service <Name>  Service backend (vd: ServiceDesk, HR, MasterData, ERP)
  --port <port>     Kiểm tra tiến trình dev server đang nghe cổng (vd: 3003)
  --input <file>    JSON chứa {{ \"before\": [n...], \"after\": [n...] }} hoặc {{ \"runs\": [n...] }}
  --root <dir>      Thư mục gốc checkout đích
  --json            Xuất đúng 1 JSON document ra stdout
  -h, --help        Hiển thị trợ giúp và thoát 0"
    );
}

fn find_latest_dll(dir: &Path) -> Option<(PathBuf, u64)> {
    if !dir.exists() {
        return None;
    }
    let mut best: Option<(PathBuf, u64)> = None;
    let walker = WalkBuilder::new(dir)
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(|e| {
            if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                let n = e.file_name().to_str().unwrap_or("");
                return n != "ref" && n != "node_modules";
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let p = entry.into_path();
        if p.extension().and_then(|s| s.to_str()) != Some("dll") {
            continue;
        }
        let s = p.to_string_lossy();
        if !s.contains("/bin/") && !s.contains("\\bin\\") {
            continue;
        }
        if let Ok(md) = fs::metadata(&p) {
            if let Ok(mtime) = md.modified() {
                let ms = mtime.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
                if best.as_ref().map(|(_, bm)| ms > *bm).unwrap_or(true) {
                    best = Some((p, ms));
                }
            }
        }
    }
    best
}

fn format_epoch_iso(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let rem_ms = ms % 1000;
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let h = sod / 3600;
    let m = (sod % 3600) / 60;
    let s = sod % 60;
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.{rem_ms:03}Z")
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m, d)
}

fn summarize_series(val: Option<&Value>) -> Option<(Value, usize, f64, f64)> {
    let arr = val?.as_array()?;
    let mut valid: Vec<f64> = arr
        .iter()
        .filter_map(|v| v.as_f64())
        .filter(|n| n.is_finite())
        .collect();
    if valid.is_empty() {
        return None;
    }
    valid.sort_by(|a, b| a.total_cmp(b));
    let n = valid.len();
    let mid = n / 2;
    let median = if n % 2 == 0 {
        (valid[mid - 1] + valid[mid]) / 2.0
    } else {
        valid[mid]
    };
    let min = valid[0];
    let max = valid[n - 1];
    let p95_idx = ((n as f64) * 0.95).ceil() as usize;
    let p95 = valid[p95_idx.saturating_sub(1).min(n - 1)];
    let spread_pct = if median > 0.0 {
        (((max - min) / median) * 10000.0).round() / 100.0
    } else {
        0.0
    };
    let obj = json!({
        "n": n,
        "min": min,
        "median": median,
        "p95": p95,
        "max": max,
        "spread_pct": spread_pct,
        "compliant_min_7_runs": n >= 7
    });
    Some((obj, n, median, spread_pct))
}

fn run_check(root: &Path, service: Option<&str>, port: Option<u16>) -> Value {
    let mut head_sha: Option<String> = None;
    let mut head_epoch_sec: Option<i64> = None;
    if let Ok(out) = Command::new("git")
        .args(["log", "-1", "--format=%H|%ct"])
        .current_dir(root)
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let mut it = txt.split('|');
            head_sha = it.next().map(|s| s.to_string()).filter(|s| !s.is_empty());
            head_epoch_sec = it.next().and_then(|s| s.parse::<i64>().ok());
        }
    }

    let backend_status = match service {
        None => json!({ "status": "unknown", "note": "Chưa truyền --service" }),
        Some(svc) => {
            let svc_dir = root.join("backend/src/Services").join(svc);
            if !svc_dir.exists() {
                json!({ "status": "unknown", "reason": format!("Không tìm thấy thư mục {svc}") })
            } else if let Some((dll_path, dll_ms)) = find_latest_dll(&svc_dir) {
                let dll_sec = (dll_ms / 1000) as i64;
                let state = match head_epoch_sec {
                    Some(hs) if dll_sec < hs => "stale",
                    _ => "fresh_against_head",
                };
                json!({
                    "status": state,
                    "latest_dll": to_posix_rel(root, &dll_path),
                    "dll_mtime": format_epoch_iso(dll_ms),
                    "head_epoch": head_epoch_sec
                })
            } else {
                json!({ "status": "unknown", "reason": "Chưa tìm thấy DLL biên dịch trong bin/" })
            }
        }
    };

    static VITE_RE: OnceLock<Regex> = OnceLock::new();
    let vite_re = VITE_RE.get_or_init(|| Regex::new(r"\bvite\b").unwrap());
    let port_str = port.map(|p| p.to_string());
    let mut frontend_status = json!({ "status": "unknown", "note": "Chưa kiểm chứng PID dev server" });
    if let Ok(out) = Command::new("ps").args(["-eo", "pid,etimes,args"]).output() {
        if out.status.success() {
            let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| vite_re.is_match(l) && port_str.as_ref().map(|ps| l.contains(ps)).unwrap_or(true))
                .take(5)
                .map(|l| l.trim().to_string())
                .collect();
            if !lines.is_empty() {
                frontend_status = json!({
                    "status": "running_unknown_bundle_freshness",
                    "processes": lines,
                    "note": "Tiến trình Vite đang chạy; kiểm tra thêm thời điểm chỉnh sửa code gần nhất với uptime."
                });
            } else {
                frontend_status = json!({ "status": "not_running" });
            }
        }
    }

    json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "scope": { "mode": "check", "head_sha": head_sha, "service": service, "port": port },
        "findings": [{ "backend": backend_status, "frontend": frontend_status }],
        "changes": [],
        "skipped": [],
        "verification": { "status": "runtime_freshness_probe" }
    })
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(cmd, "check" | "bench-stats") {
        let err = format!("Subcommand không hợp lệ '{cmd}'. Cần: check | bench-stats");
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }

    let mut service: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut input: Option<String> = None;
    let mut root_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--service" if i + 1 < args.len() => {
                i += 1;
                service = Some(args[i].clone());
            }
            "--port" if i + 1 < args.len() => {
                i += 1;
                port = args[i].parse().ok();
            }
            "--input" if i + 1 < args.len() => {
                i += 1;
                input = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                let err = format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}");
                if want_json {
                    println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
                } else {
                    eprintln!("✖ {err}");
                }
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    if cmd == "bench-stats" && input.is_none() {
        let err = "Subcommand 'bench-stats' yêu cầu --input <file.json>.";
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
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

    if cmd == "check" {
        let payload = run_check(&root, service.as_deref(), port);
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
        return EXIT_OK;
    }

    let in_raw = input.unwrap();
    let abs = if Path::new(&in_raw).is_absolute() {
        PathBuf::from(&in_raw)
    } else {
        root.join(&in_raw)
    };
    if !abs.exists() {
        eprintln!("✖ Không tìm thấy file --input: {in_raw}");
        return EXIT_INVALID_ARGS;
    }
    let Ok(txt) = fs::read_to_string(&abs) else {
        return EXIT_FAIL;
    };
    let Ok(raw_json) = serde_json::from_str::<Value>(&txt) else {
        return EXIT_FAIL;
    };

    let b = summarize_series(raw_json.get("before"));
    let a = summarize_series(raw_json.get("after"));
    let r = summarize_series(raw_json.get("runs"));
    let delta_pct = match (&b, &a) {
        (Some((_, _, bm, _)), Some((_, _, am, _))) if *bm > 0.0 => {
            Some((((am - bm) / bm) * 10000.0).round() / 100.0)
        }
        _ => None,
    };

    let mut warnings = Vec::new();
    for (label, stats) in [("before", &b), ("after", &a), ("runs", &r)] {
        if let Some((_, n, _, spread)) = stats {
            if *n < 7 {
                warnings.push(format!("{label}: n={n} < 7 lượt tối thiểu theo giao thức benchmark"));
            }
            if *spread > 15.0 {
                warnings.push(format!("{label}: biên độ trôi {spread}% > 15% (cần loại nhiễu/đo lại)"));
            }
        }
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "scope": { "mode": "bench-stats", "input": in_raw },
        "findings": [{
            "before": b.map(|x| x.0),
            "after": a.map(|x| x.0),
            "runs": r.map(|x| x.0),
            "delta_median_pct": delta_pct,
            "warnings": warnings
        }],
        "changes": [],
        "skipped": [],
        "verification": { "status": "computed_stats" }
    });
    println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    let _ = SystemTime::now();
    EXIT_OK
}

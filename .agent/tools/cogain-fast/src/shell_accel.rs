use crate::common::{sha256_hex, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_help();
        return EXIT_OK;
    }
    match args[0].as_str() {
        "quota" => run_quota(&args[1..]),
        "restore-stamp" => run_restore_stamp(&args[1..]),
        "slnf" => run_slnf(&args[1..]),
        "lpt-sort" => run_lpt_sort(&args[1..]),
        "fe-fingerprints" => run_fe_fingerprints(&args[1..]),
        "health-watch" => run_health_watch(&args[1..]),
        "proc-tick" => run_proc_tick(&args[1..]),
        "proc-report" => run_proc_report(&args[1..]),
        other => {
            eprintln!("✖ sh-accel: action không hợp lệ '{other}'");
            EXIT_INVALID_ARGS
        }
    }
}

fn print_help() {
    println!(
        "cogain-fast sh-accel - Tăng tốc thuần Rust cho các shell script cục bộ

Actions:
  quota           Thống kê token/cost/model/tool từ ~/.omp/agent/sessions
  restore-stamp   Tính closure .csproj + dấu SHA-256 NuGet restore
  slnf            Sinh file .slnf từ danh sách .csproj (kèm ProjectReference)
  lpt-sort        Sắp xếp target FE theo LPT từ summary gần nhất
  fe-fingerprints Tính song song fingerprint 16-hex cho các app Frontend
  health-watch    Dò song song 8 cổng /health backend local
  proc-tick       Đọc /proc 1 pass (delta CPU% + PSS RAM) cho benchmark.sh
  proc-report     Tổng hợp Mean/P50/P95/P99/Peak & xuất báo cáo Markdown"
    );
}

fn atomic_write_str(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("out"),
        pid
    ));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(content.as_bytes())?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn path_to_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn relative_path(target: &Path, base: &Path) -> PathBuf {
    let t_comps: Vec<Component<'_>> = target.components().collect();
    let b_comps: Vec<Component<'_>> = base.components().collect();
    let mut common = 0usize;
    while common < t_comps.len() && common < b_comps.len() && t_comps[common] == b_comps[common] {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for _ in common..b_comps.len() {
        rel.push("..");
    }
    for comp in &t_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        rel
    }
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

// ============================================================================
// 1. QUOTA (benchmark-quota.sh)
// ============================================================================

#[derive(Default, Clone)]
struct ModelStat {
    tokens: u64,
    cost: f64,
    calls: u64,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl ModelStat {
    fn add_assign(&mut self, other: &ModelStat) {
        self.tokens += other.tokens;
        self.cost += other.cost;
        self.calls += other.calls;
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }
}

struct SessionSummary {
    title: String,
    tokens: u64,
    cost: f64,
    calls: u64,
    model: String,
    date: String,
    by_model: HashMap<String, ModelStat>,
    by_tool: HashMap<String, u64>,
}

// Howard Hinnant days_from_civil / civil_from_days (UTC)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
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
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(m <= 2);
    (y, m, d)
}

fn format_ymdh(epoch_secs: i64, tz_offset_secs: i64) -> String {
    let local_secs = epoch_secs + tz_offset_secs;
    let days = local_secs.div_euclid(86400);
    let sod = local_secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

fn format_dm(epoch_secs: i64, with_year: bool) -> String {
    let days = epoch_secs.div_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    if with_year {
        format!("{d:02}/{m:02}/{y:04}")
    } else {
        format!("{d:02}/{m:02}")
    }
}

// Parse ISO-8601 như "2026-12-01T15:30:12.123Z" hoặc "+07:00" -> (utc_epoch_secs, tz_offset_secs)
fn parse_iso_timestamp(s: &str) -> Option<(i64, i64)> {
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut hh = 0i64;
    let mut mm = 0i64;
    let mut ss = 0i64;
    let mut tz_off = 0i64;
    if b.len() >= 16 && (b[10] == b'T' || b[10] == b' ') && b[13] == b':' {
        hh = s.get(11..13)?.parse().ok()?;
        mm = s.get(14..16)?.parse().ok()?;
        let mut idx = 16usize;
        if idx + 3 <= b.len() && b[idx] == b':' {
            ss = s.get(idx + 1..idx + 3)?.parse().ok()?;
            idx += 3;
        }
        if idx < b.len() && b[idx] == b'.' {
            idx += 1;
            while idx < b.len() && b[idx].is_ascii_digit() {
                idx += 1;
            }
        }
        if idx < b.len() {
            let tail = &s[idx..];
            if tail == "Z" || tail == "z" {
                tz_off = 0;
            } else if (tail.starts_with('+') || tail.starts_with('-')) && tail.len() >= 5 {
                let sign = if tail.starts_with('-') { -1 } else { 1 };
                let rest = &tail[1..];
                let (oh, om) = if rest.len() >= 5 && rest.as_bytes()[2] == b':' {
                    (rest[..2].parse::<i64>().ok()?, rest[3..5].parse::<i64>().ok()?)
                } else if rest.len() >= 4 {
                    (rest[..2].parse::<i64>().ok()?, rest[2..4].parse::<i64>().ok()?)
                } else {
                    (0, 0)
                };
                tz_off = sign * (oh * 3600 + om * 60);
            }
        }
    }
    let days = days_from_civil(y, m, d);
    let utc = days * 86400 + hh * 3600 + mm * 60 + ss - tz_off;
    Some((utc, tz_off))
}

fn val_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_i64().map(|x| x.max(0) as u64))
            .or_else(|| n.as_f64().map(|x| x.max(0.0) as u64))
            .unwrap_or(0),
        _ => 0,
    }
}

fn val_f64(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn fmt_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn truncate_display(s: &str, max_chars: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    let trimmed = clean.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let keep = max_chars.saturating_sub(3);
        let prefix: String = trimmed.chars().take(keep).collect();
        format!("{prefix}...")
    }
}

fn pad_left(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s.to_string()
    } else {
        format!("{}{s}", " ".repeat(width - len))
    }
}

fn pad_right(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - len))
    }
}

fn process_quota_file(path: &Path, mtime_secs: i64, cutoff_secs: i64) -> Option<SessionSummary> {
    let f = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, f);
    let mut buf = Vec::with_capacity(8192);

    let mut session_title = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("session.jsonl")
        .to_string();
    let mut session_dt: Option<(i64, i64)> = None;
    let fallback_dt = (mtime_secs, 0i64);

    let mut s_tokens = 0u64;
    let mut s_cost = 0.0f64;
    let mut s_calls = 0u64;
    let mut s_by_model: HashMap<String, ModelStat> = HashMap::new();
    let mut s_by_tool: HashMap<String, u64> = HashMap::new();
    let mut s_last_dt: Option<(i64, i64)> = None;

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
        if !trimmed.contains("\"session\"")
            && !trimmed.contains("\"title\"")
            && !trimmed.contains("\"usage\"")
            && !trimmed.contains("\"toolCall\"")
        {
            continue;
        }
        let Ok(data) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(rec_type) = data.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        match rec_type {
            "session" => {
                if let Some(ts) = data.get("timestamp").and_then(|v| v.as_str()) {
                    if let Some(parsed) = parse_iso_timestamp(ts) {
                        session_dt = Some(parsed);
                    }
                }
            }
            "title" => {
                if let Some(t) = data.get("title").and_then(|v| v.as_str()) {
                    if !t.trim().is_empty() {
                        session_title = t.to_string();
                    }
                }
            }
            "message" => {
                let Some(msg) = data.get("message").and_then(|v| v.as_object()) else {
                    continue;
                };
                let msg_dt = data
                    .get("timestamp")
                    .and_then(|v| v.as_str())
                    .and_then(parse_iso_timestamp)
                    .or_else(|| {
                        msg.get("timestamp")
                            .and_then(|v| v.as_str())
                            .and_then(parse_iso_timestamp)
                    })
                    .or(session_dt)
                    .unwrap_or(fallback_dt);

                if msg_dt.0 < cutoff_secs {
                    continue;
                }
                if s_last_dt.map(|prev| msg_dt.0 > prev.0).unwrap_or(true) {
                    s_last_dt = Some(msg_dt);
                }

                if let Some(contents) = msg.get("content").and_then(|v| v.as_array()) {
                    for item in contents {
                        if item.get("type").and_then(|v| v.as_str()) == Some("toolCall") {
                            let tool_name = item
                                .get("name")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or("unknown");
                            *s_by_tool.entry(tool_name.to_string()).or_insert(0) += 1;
                        }
                    }
                }

                if let Some(usage) = msg.get("usage").and_then(|v| v.as_object()) {
                    let model = msg
                        .get("model")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown")
                        .to_string();
                    let inp = val_u64(usage.get("input"));
                    let out = val_u64(usage.get("output"));
                    let c_read = val_u64(usage.get("cacheRead"));
                    let c_write = val_u64(
                        usage
                            .get("cacheWrite")
                            .or_else(|| usage.get("cacheCreation")),
                    );
                    let mut tot = val_u64(usage.get("totalTokens"));
                    if tot == 0 {
                        tot = inp + out + c_read + c_write;
                    }
                    let cost = usage
                        .get("cost")
                        .and_then(|c| c.get("total"))
                        .map(|v| val_f64(Some(v)))
                        .unwrap_or(0.0);

                    s_tokens += tot;
                    s_cost += cost;
                    s_calls += 1;

                    let me = s_by_model.entry(model).or_default();
                    me.tokens += tot;
                    me.cost += cost;
                    me.calls += 1;
                    me.input += inp;
                    me.output += out;
                    me.cache_read += c_read;
                    me.cache_write += c_write;
                }
            }
            _ => {}
        }
    }

    if s_tokens == 0 && s_by_tool.is_empty() {
        return None;
    }

    let top_model = s_by_model
        .iter()
        .max_by_key(|(_, st)| st.tokens)
        .map(|(m, _)| m.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let disp_dt = s_last_dt.or(session_dt).unwrap_or(fallback_dt);

    Some(SessionSummary {
        title: session_title,
        tokens: s_tokens,
        cost: s_cost,
        calls: s_calls,
        model: top_model,
        date: format_ymdh(disp_dt.0, disp_dt.1),
        by_model: s_by_model,
        by_tool: s_by_tool,
    })
}

fn run_quota(args: &[String]) -> i32 {
    let mut days: i64 = 7;
    let mut sessions_root = env::var("OMP_SESSIONS_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".omp").join("agent").join("sessions"));

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--days" => {
                if i + 1 >= args.len() {
                    eprintln!("❌ --days cần số ngày");
                    return EXIT_INVALID_ARGS;
                }
                days = args[i + 1].parse::<i64>().unwrap_or(7).max(1);
                i += 2;
            }
            "--sessions-dir" => {
                if i + 1 >= args.len() {
                    eprintln!("❌ --sessions-dir cần đường dẫn");
                    return EXIT_INVALID_ARGS;
                }
                let raw = &args[i + 1];
                sessions_root = if let Some(rest) = raw.strip_prefix("~/") {
                    home_dir().join(rest)
                } else {
                    PathBuf::from(raw)
                };
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel quota [--days N] [--sessions-dir PATH]");
                return EXIT_OK;
            }
            other => {
                eprintln!("❌ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
    }

    if !sessions_root.is_dir() {
        println!("⚠️  Không tìm thấy dữ liệu session tại {}", sessions_root.display());
        return EXIT_OK;
    }

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let cutoff_secs = now_secs - days * 86400;

    let mut active_files: Vec<(PathBuf, i64)> = Vec::new();
    if let Ok(top_rd) = fs::read_dir(&sessions_root) {
        for d_ent in top_rd.flatten() {
            let Ok(ft) = d_ent.file_type() else { continue };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            if let Ok(sub_rd) = fs::read_dir(d_ent.path()) {
                for f_ent in sub_rd.flatten() {
                    let Ok(f_ft) = f_ent.file_type() else { continue };
                    if !f_ft.is_file() || f_ft.is_symlink() {
                        continue;
                    }
                    let path = f_ent.path();
                    if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                        continue;
                    }
                    let Ok(meta) = f_ent.metadata() else { continue };
                    let Ok(mod_t) = meta.modified() else { continue };
                    let mtime_secs = mod_t
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    if mtime_secs >= cutoff_secs {
                        active_files.push((path, mtime_secs));
                    }
                }
            }
        }
    }

    if active_files.is_empty() {
        println!(
            "⚠️  Không có phiên nào hoạt động trong {days} ngày qua tại {}",
            sessions_root.display()
        );
        return EXIT_OK;
    }

    let summaries: Vec<SessionSummary> = active_files
        .par_iter()
        .filter_map(|(p, mtime)| process_quota_file(p, *mtime, cutoff_secs))
        .collect();

    let mut by_model: HashMap<String, ModelStat> = HashMap::new();
    let mut by_tool: HashMap<String, u64> = HashMap::new();
    let mut by_session: Vec<SessionSummary> = Vec::with_capacity(summaries.len());
    let mut total_tokens = 0u64;
    let mut total_cost = 0.0f64;
    let mut total_calls = 0u64;

    for s in summaries {
        for (t, cnt) in &s.by_tool {
            *by_tool.entry(t.clone()).or_insert(0) += *cnt;
        }
        for (m, st) in &s.by_model {
            by_model.entry(m.clone()).or_default().add_assign(st);
        }
        total_tokens += s.tokens;
        total_cost += s.cost;
        total_calls += s.calls;
        by_session.push(s);
    }

    by_session.sort_by(|a, b| b.tokens.cmp(&a.tokens));

    let sep96 = "=".repeat(96);
    let dash96 = "-".repeat(96);
    let dash116 = "-".repeat(116);
    println!("{sep96}");
    println!(
        "📊 BÁO CÁO BENCHMARK QUOTA & USAGE TRONG {days} NGÀY QUA ({} - {})",
        format_dm(cutoff_secs, false),
        format_dm(now_secs, true)
    );
    println!("{sep96}");
    println!("🔹 Tổng Token tiêu thụ  : {} tokens", pad_left(&fmt_commas(total_tokens), 15));
    println!("🔹 Tổng Chi phí ước tính: ${:>14.4}", total_cost);
    println!("🔹 Tổng số lượt gọi API : {} turns/calls", pad_left(&fmt_commas(total_calls), 15));
    println!("🔹 Số phiên hoạt động   : {} sessions", pad_left(&fmt_commas(by_session.len() as u64), 15));
    println!("{dash96}");

    println!("\n1️⃣  PHÂN BỔ THEO MODEL (Xếp theo lượng tokens):");
    println!(
        "{:<24} | {:>12} | {:>11} | {:>11} | {:>10} | {:>10} | {:>5} | {:>8} | {:>5}",
        "Model", "Total", "Input", "CacheRead", "CacheWrite", "Output", "Hit%", "Cost", "Calls"
    );
    println!("{dash116}");

    let mut sorted_models: Vec<(&String, &ModelStat)> = by_model.iter().collect();
    sorted_models.sort_by(|a, b| b.1.tokens.cmp(&a.1.tokens));
    for (m, d) in &sorted_models {
        let denom = d.input + d.cache_read + d.cache_write;
        let hit_pct = if denom > 0 {
            (d.cache_read as f64 / denom as f64) * 100.0
        } else {
            0.0
        };
        let m_disp: String = m.chars().take(24).collect();
        println!(
            "{} | {} | {} | {} | {} | {} | {:4.0}% | ${:>7.3} | {:>5}",
            pad_right(&m_disp, 24),
            pad_left(&fmt_commas(d.tokens), 12),
            pad_left(&fmt_commas(d.input), 11),
            pad_left(&fmt_commas(d.cache_read), 11),
            pad_left(&fmt_commas(d.cache_write), 10),
            pad_left(&fmt_commas(d.output), 10),
            hit_pct,
            d.cost,
            d.calls
        );
    }

    println!("\n2️⃣  TOP 10 PHIÊN LÀM VIỆC NGỐN QUOTA NHIỀU NHẤT:");
    println!(
        "{:<17} | {:>12} | {:>8} | {:>5} | {:<20} | Tiêu đề phiên",
        "Thời gian", "Tokens", "Cost", "Calls", "Model chính"
    );
    println!("{dash116}");
    for s in by_session.iter().take(10) {
        let t_disp = truncate_display(&s.title, 40);
        let m_disp: String = s.model.chars().take(20).collect();
        println!(
            "{} | {} | ${:>7.3} | {:>5} | {} | {}",
            pad_right(&s.date, 17),
            pad_left(&fmt_commas(s.tokens), 12),
            s.cost,
            s.calls,
            pad_right(&m_disp, 20),
            t_disp
        );
    }

    println!("\n3️⃣  TẦN SUẤT SỬ DỤNG TOOL (Top 10):");
    let mut sorted_tools: Vec<(&String, &u64)> = by_tool.iter().collect();
    sorted_tools.sort_by(|a, b| b.1.cmp(a.1));
    let top_tools: Vec<(&String, u64)> = sorted_tools.into_iter().take(10).map(|(k, v)| (k, *v)).collect();
    if let Some((_, first_cnt)) = top_tools.first() {
        let max_cnt = (*first_cnt).max(1);
        for (t, cnt) in &top_tools {
            let bars = ((*cnt as f64 / max_cnt as f64) * 30.0) as usize;
            let bar = "█".repeat(bars.min(30));
            println!("   - {:<18} : {:>5} lần  {bar}", t, cnt);
        }
    } else {
        println!("   (Không có toolCall trong cửa sổ thời gian này)");
    }

    println!("\n{sep96}");
    println!("💡 GỢI Ý HƯỚNG TỐI ƯU DỰA TRÊN DỮ LIỆU THỰC TẾ:");
    if let Some((top_t_name, top_t_cnt)) = top_tools.first() {
        println!(
            "  1. Context Amplification: `{}` ({} lần) dẫn đầu số lượt gọi công cụ.",
            top_t_name,
            fmt_commas(*top_t_cnt)
        );
        println!("     -> Gom đọc song song / lọc đúng vùng cần xem và dùng `/compact` khi chuyển task.");
    }
    if !sorted_models.is_empty() {
        let parts: Vec<String> = sorted_models
            .iter()
            .take(2)
            .map(|(m, d)| format!("`{m}` ({} tokens)", fmt_commas(d.tokens)))
            .collect();
        println!("  2. Model Allocation: {} chiếm tỷ trọng lớn nhất.", parts.join(" và "));
        println!("     -> Tách khâu tra cứu/tóm tắt gọn để tránh phình context dài ở các phiên nặng.");
    }
    println!("{sep96}");
    EXIT_OK
}

// ============================================================================
// 2 & 3. RESTORE-STAMP & SLNF (.csproj XML DFS)
// ============================================================================

fn extract_project_refs(raw_bytes: &[u8]) -> Vec<String> {
    static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
    static PROJ_REF_RE: OnceLock<Regex> = OnceLock::new();
    let comment_re = COMMENT_RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    let proj_ref_re = PROJ_REF_RE
        .get_or_init(|| Regex::new(r#"<ProjectReference\b[^>]*\bInclude\s*=\s*["']([^"']+)["']"#).unwrap());
    let text = String::from_utf8_lossy(raw_bytes);
    let cleaned = comment_re.replace_all(&text, "");
    proj_ref_re
        .captures_iter(&cleaned)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_string()))
        .collect()
}

fn collect_slnf_projects(path: &Path) -> Vec<PathBuf> {
    let Ok(txt) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&txt) else {
        return Vec::new();
    };
    let sln_rel = val
        .get("solution")
        .and_then(|s| s.get("path"))
        .and_then(|p| p.as_str())
        .unwrap_or("")
        .replace('\\', "/");
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let sln_abs = normalize_path(&base_dir.join(&sln_rel));
    let sln_dir = sln_abs.parent().unwrap_or(base_dir);
    val.get("solution")
        .and_then(|s| s.get("projects"))
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .map(|p| normalize_path(&sln_dir.join(p.replace('\\', "/"))))
                .collect()
        })
        .unwrap_or_default()
}

fn collect_sln_projects(path: &Path) -> Vec<PathBuf> {
    static SLN_PROJ_RE: OnceLock<Regex> = OnceLock::new();
    let re = SLN_PROJ_RE.get_or_init(|| Regex::new(r#""([^"]+\.csproj)""#).unwrap());
    let sln_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let txt = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    for line in txt.lines() {
        if let Some(cap) = re.captures(line) {
            if let Some(m) = cap.get(1) {
                out.push(normalize_path(&sln_dir.join(m.as_str().replace('\\', "/"))));
            }
        }
    }
    out
}

fn expand_csproj_closure(roots: Vec<PathBuf>) -> (Vec<PathBuf>, HashMap<PathBuf, Vec<u8>>) {
    let mut visited = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut raw_by_path: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    let mut stack: Vec<PathBuf> = roots.into_iter().map(|r| normalize_path(&r)).collect();

    while let Some(cur) = stack.pop() {
        if seen.contains(&cur) || !cur.is_file() {
            continue;
        }
        seen.insert(cur.clone());
        visited.push(cur.clone());
        if let Ok(raw) = fs::read(&cur) {
            let cur_dir = cur.parent().unwrap_or_else(|| Path::new("."));
            for inc in extract_project_refs(&raw) {
                let ref_path = normalize_path(&cur_dir.join(inc.replace('\\', "/")));
                if !seen.contains(&ref_path) {
                    stack.push(ref_path);
                }
            }
            raw_by_path.insert(cur, raw);
        }
    }
    visited.sort();
    (visited, raw_by_path)
}

fn run_restore_stamp(args: &[String]) -> i32 {
    let mut backend_dir_raw = String::new();
    let mut target_raw = String::new();
    let mut leaf_mode = false;
    let mut sdk_ver = String::from("unknown");
    let mut props = String::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--backend-dir" if i + 1 < args.len() => {
                backend_dir_raw = args[i + 1].clone();
                i += 2;
            }
            "--target" if i + 1 < args.len() => {
                target_raw = args[i + 1].clone();
                i += 2;
            }
            "--leaf" if i + 1 < args.len() => {
                leaf_mode = args[i + 1] == "true";
                i += 2;
            }
            "--sdk" if i + 1 < args.len() => {
                sdk_ver = args[i + 1].clone();
                i += 2;
            }
            "--props" if i + 1 < args.len() => {
                props = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel restore-stamp --backend-dir <dir> --target <path> --leaf <bool> --sdk <ver> --props <str>");
                return EXIT_OK;
            }
            other => {
                eprintln!("❌ restore-stamp: tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
    }

    if backend_dir_raw.is_empty() || target_raw.is_empty() {
        eprintln!("❌ restore-stamp: thiếu --backend-dir hoặc --target");
        return EXIT_INVALID_ARGS;
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let backend_dir = normalize_path(&cwd.join(&backend_dir_raw));
    let repo_root = backend_dir.parent().unwrap_or(&backend_dir).to_path_buf();
    let mut target = normalize_path(&cwd.join(&target_raw));

    if target.is_dir() {
        if let Ok(rd) = fs::read_dir(&target) {
            let mut entries: Vec<String> = rd
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect();
            entries.sort();
            let picked = entries
                .iter()
                .find(|e| e.ends_with(".csproj"))
                .or_else(|| entries.iter().find(|e| e.ends_with(".slnf")))
                .or_else(|| entries.iter().find(|e| e.ends_with(".sln")));
            if let Some(p) = picked {
                target = target.join(p);
            }
        }
    }

    let target_str = target.to_string_lossy().to_string();
    let (csprojs, mut raw_by_path) = if leaf_mode {
        let mut raw_map = HashMap::new();
        if target.is_file() {
            if let Ok(raw) = fs::read(&target) {
                raw_map.insert(target.clone(), raw);
            }
        }
        (vec![target.clone()], raw_map)
    } else if target_str.ends_with(".slnf") && target.is_file() {
        expand_csproj_closure(collect_slnf_projects(&target))
    } else if target_str.ends_with(".sln") && target.is_file() {
        expand_csproj_closure(collect_sln_projects(&target))
    } else {
        expand_csproj_closure(vec![target.clone()])
    };

    let mut hasher = Sha256::new();
    let header = format!("v2\0target={target_str}\0leaf={leaf_mode}\0sdk={sdk_ver}\0props={props}\0");
    hasher.update(header.as_bytes());

    let global_files = [
        ("backend/Directory.Build.props", backend_dir.join("Directory.Build.props")),
        ("backend/Directory.Build.targets", backend_dir.join("Directory.Build.targets")),
        ("backend/Directory.Packages.props", backend_dir.join("Directory.Packages.props")),
        ("backend/global.json", backend_dir.join("global.json")),
        ("backend/nuget.config", backend_dir.join("nuget.config")),
        ("backend/NuGet.Config", backend_dir.join("NuGet.Config")),
        ("root/Directory.Build.props", repo_root.join("Directory.Build.props")),
        ("root/Directory.Packages.props", repo_root.join("Directory.Packages.props")),
        ("root/global.json", repo_root.join("global.json")),
        ("root/nuget.config", repo_root.join("nuget.config")),
        ("root/NuGet.Config", repo_root.join("NuGet.Config")),
    ];
    for (label, ep) in &global_files {
        if ep.is_file() {
            if let Ok(bytes) = fs::read(ep) {
                hasher.update(label.as_bytes());
                hasher.update(b"\0");
                hasher.update(&bytes);
            }
        }
    }

    if target.is_file() && !raw_by_path.contains_key(&target) {
        if let Ok(bytes) = fs::read(&target) {
            hasher.update(b"target_file\0");
            hasher.update(&bytes);
        }
    }

    let mut assets_ok = !csprojs.is_empty();
    for p in &csprojs {
        if !p.is_file() {
            assets_ok = false;
            break;
        }
        let rel = path_to_slash(&relative_path(p, &backend_dir));
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        if let Some(raw) = raw_by_path.remove(p) {
            hasher.update(&raw);
        } else if let Ok(raw) = fs::read(p) {
            hasher.update(&raw);
        }
        let assets_path = p
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("obj")
            .join("project.assets.json");
        match fs::metadata(&assets_path) {
            Ok(m) if m.is_file() && m.len() > 0 => {}
            _ => assets_ok = false,
        }
    }

    let digest = hex::encode(hasher.finalize());
    let stamp_key = if leaf_mode {
        format!("leaf:{target_str}")
    } else {
        target_str
    };
    let stamp_id = &sha256_hex(stamp_key.as_bytes())[..16];
    let stamp_file = backend_dir
        .join("obj")
        .join(".fastbuild-stamps")
        .join(format!("{stamp_id}.sha256"));

    let prev_digest = fs::read_to_string(&stamp_file)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let skip = assets_ok && prev_digest == digest;
    println!("SKIP={}", if skip { 1 } else { 0 });
    println!("DIGEST={digest}");
    println!("STAMP_FILE={}", stamp_file.display());
    EXIT_OK
}

fn run_slnf(args: &[String]) -> i32 {
    let mut root_raw = String::new();
    let mut out_raw = String::new();
    let mut entries = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                root_raw = args[i + 1].clone();
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_raw = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel slnf --root <root> --out <slnf_out> <proj1>...");
                return EXIT_OK;
            }
            other => {
                entries.push(other.to_string());
                i += 1;
            }
        }
    }
    if root_raw.is_empty() || out_raw.is_empty() {
        eprintln!("❌ slnf: thiếu --root hoặc --out");
        return EXIT_INVALID_ARGS;
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let root = normalize_path(&cwd.join(&root_raw));
    let slnf_out = normalize_path(&cwd.join(&out_raw));
    let backend_dir = root.join("backend");
    let root_projs: Vec<PathBuf> = entries
        .iter()
        .map(|e| normalize_path(&root.join(e)))
        .filter(|p| p.is_file())
        .collect();
    let (projects, _) = expand_csproj_closure(root_projs);

    let out_dir = slnf_out.parent().unwrap_or(&backend_dir);
    let rel_sln = path_to_slash(&relative_path(&backend_dir.join("CogainSolution.sln"), out_dir));
    let mut rel_projs: Vec<String> = projects
        .iter()
        .map(|p| relative_path(p, &backend_dir).to_string_lossy().replace('/', "\\"))
        .collect();
    rel_projs.sort();

    let payload = serde_json::json!({
        "solution": {
            "path": rel_sln,
            "projects": rel_projs
        }
    });
    let Ok(rendered) = serde_json::to_string_pretty(&payload) else {
        return EXIT_FAIL;
    };
    if let Err(e) = atomic_write_str(&slnf_out, &rendered) {
        eprintln!("❌ slnf: không thể ghi {}: {e}", slnf_out.display());
        return EXIT_FAIL;
    }
    EXIT_OK
}

// ============================================================================
// 4. LPT-SORT & 5. FE-FINGERPRINTS (ci-parity.sh)
// ============================================================================

fn run_lpt_sort(args: &[String]) -> i32 {
    let mut out_dir = String::new();
    let mut run_mode = String::from("full");
    let mut items = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-dir" if i + 1 < args.len() => {
                out_dir = args[i + 1].clone();
                i += 2;
            }
            "--mode" if i + 1 < args.len() => {
                run_mode = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel lpt-sort --out-dir <dir> --mode <mode> <idx:name>...");
                return EXIT_OK;
            }
            other => {
                items.push(other.to_string());
                i += 1;
            }
        }
    }

    let last_name = if run_mode == "full" {
        "last-run.json".to_string()
    } else {
        format!("last-{run_mode}-run.json")
    };
    let mut weights: HashMap<String, i64> = HashMap::new();
    for candidate in [
        Path::new(&out_dir).join(&last_name),
        Path::new(&out_dir).join("last-run.json"),
    ] {
        if !candidate.is_file() {
            continue;
        }
        if let Ok(txt) = fs::read_to_string(&candidate) {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                if let Some(ref_path) = v.get("summary_ref").and_then(|s| s.as_str()) {
                    if let Ok(stxt) = fs::read_to_string(ref_path) {
                        if let Ok(sv) = serde_json::from_str::<Value>(&stxt) {
                            if let Some(targets) = sv.get("targets").and_then(|t| t.as_array()) {
                                for t in targets {
                                    let Some(nm) = t.get("name").and_then(|s| s.as_str()) else {
                                        continue;
                                    };
                                    let ms = t
                                        .get("duration_ms")
                                        .and_then(|d| d.as_i64().or_else(|| d.as_f64().map(|f| f as i64)))
                                        .unwrap_or(0);
                                    if ms > 0 {
                                        let e = weights.entry(nm.to_string()).or_insert(0);
                                        if ms > *e {
                                            *e = ms;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !weights.is_empty() {
            break;
        }
    }

    let mut parsed: Vec<(i64, isize, i64)> = Vec::with_capacity(items.len());
    for (pos, item) in items.iter().enumerate() {
        if let Some((idx_s, name)) = item.split_once(':') {
            if let Ok(idx) = idx_s.parse::<i64>() {
                let w = *weights.get(name).unwrap_or(&0);
                parsed.push((w, -(pos as isize), idx));
            }
        }
    }
    parsed.sort_by(|a, b| b.cmp(a));
    for (_, _, idx) in parsed {
        println!("{idx}");
    }
    EXIT_OK
}

fn hash_roots_git(base_sha: &str, roots: &[String]) -> Result<String, String> {
    let mut diff_cmd = Command::new("git");
    diff_cmd
        .args(["-c", "core.quotepath=false", "diff", "--binary", base_sha, "--"])
        .args(roots);
    let diff_out = diff_cmd
        .output()
        .map_err(|e| format!("git diff failed: {e}"))?;
    if !diff_out.status.success() {
        return Err(String::from_utf8_lossy(&diff_out.stderr).to_string());
    }

    let mut ls_cmd = Command::new("git");
    ls_cmd
        .args([
            "-c",
            "core.quotepath=false",
            "ls-files",
            "-z",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(roots);
    let ls_out = ls_cmd
        .output()
        .map_err(|e| format!("git ls-files failed: {e}"))?;

    let mut untracked: Vec<Vec<u8>> = ls_out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_vec())
        .collect();
    untracked.sort();
    untracked.dedup();

    let file_hashes: Vec<(Vec<u8>, String)> = untracked
        .into_par_iter()
        .map(|raw_path| {
            let path_str = String::from_utf8_lossy(&raw_path).to_string();
            let digest = fs::read(&path_str)
                .map(|bytes| sha256_hex(&bytes))
                .unwrap_or_default();
            (raw_path, digest)
        })
        .collect();

    let mut hasher = Sha256::new();
    hasher.update(&diff_out.stdout);
    for (raw_path, digest) in file_hashes {
        hasher.update(digest.as_bytes());
        hasher.update(b"  ");
        hasher.update(&raw_path);
        hasher.update(b"\n");
    }
    Ok(hex::encode(hasher.finalize()))
}

fn run_fe_fingerprints(args: &[String]) -> i32 {
    let mut base_sha = String::new();
    let mut version = String::from("9");
    let mut mode = String::from("full");
    let mut strict = String::from("0");
    let mut prod = String::from("0");
    let mut node_v = String::new();
    let mut pnpm_v = String::new();
    let mut tsgo_v = String::new();
    let mut toolchain_digest = String::new();
    let mut shared_inputs: Vec<String> = Vec::new();
    let mut apps: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" if i + 1 < args.len() => { base_sha = args[i + 1].clone(); i += 2; }
            "--version" if i + 1 < args.len() => { version = args[i + 1].clone(); i += 2; }
            "--mode" if i + 1 < args.len() => { mode = args[i + 1].clone(); i += 2; }
            "--strict" if i + 1 < args.len() => { strict = args[i + 1].clone(); i += 2; }
            "--prod" if i + 1 < args.len() => { prod = args[i + 1].clone(); i += 2; }
            "--node" if i + 1 < args.len() => { node_v = args[i + 1].clone(); i += 2; }
            "--pnpm" if i + 1 < args.len() => { pnpm_v = args[i + 1].clone(); i += 2; }
            "--tsgo" if i + 1 < args.len() => { tsgo_v = args[i + 1].clone(); i += 2; }
            "--toolchain" if i + 1 < args.len() => { toolchain_digest = args[i + 1].clone(); i += 2; }
            "--shared-inputs" if i + 1 < args.len() => {
                shared_inputs = args[i + 1].split_whitespace().map(|s| s.to_string()).collect();
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel fe-fingerprints --base <sha> ... <app1>...");
                return EXIT_OK;
            }
            other => {
                apps.push(other.to_string());
                i += 1;
            }
        }
    }

    if base_sha.is_empty() || apps.is_empty() {
        eprintln!("❌ fe-fingerprints: thiếu --base hoặc danh sách app");
        return EXIT_INVALID_ARGS;
    }

    let shared_fp = match hash_roots_git(&base_sha, &shared_inputs) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("❌ fe-fingerprints shared: {e}");
            return EXIT_FAIL;
        }
    };

    let results: Vec<Result<(String, String), String>> = apps
        .into_par_iter()
        .map(|app| {
            let app_root = vec![format!("frontend/{app}/")];
            let app_hash = hash_roots_git(&base_sha, &app_root)?;
            let payload = format!(
                "v{version} {base_sha} mode={mode} strict={strict} prod={prod} node={node_v} toolchain={toolchain_digest}\npnpm={pnpm_v} tsgo={tsgo_v} shared={shared_fp} app_hash={app_hash}\n"
            );
            let fp = sha256_hex(payload.as_bytes())[..16].to_string();
            Ok((app, fp))
        })
        .collect();

    for res in results {
        match res {
            Ok((app, fp)) => println!("{app} {fp}"),
            Err(e) => {
                eprintln!("❌ fe-fingerprints: {e}");
                return EXIT_FAIL;
            }
        }
    }
    EXIT_OK
}

// ============================================================================
// 6. HEALTH-WATCH (backend/dev.sh & backend/benchmark.sh)
// ============================================================================

struct HealthTarget {
    name: &'static str,
    host: &'static str,
    port: u16,
}

// Giữ nguyên 127.0.0.2:5004 cho ServiceDesk.API (workaround WSL2 mirrored networking trong AppHost.cs)
const HEALTH_TARGETS: [HealthTarget; 7] = [
    HealthTarget { name: "OcelotApiGw", host: "127.0.0.1", port: 5000 },
    HealthTarget { name: "HR.API", host: "127.0.0.1", port: 5001 },
    HealthTarget { name: "WorkFlow.API", host: "127.0.0.1", port: 5002 },
    HealthTarget { name: "MasterData.API", host: "127.0.0.1", port: 5003 },
    HealthTarget { name: "ServiceDesk.API", host: "127.0.0.2", port: 5004 },
    HealthTarget { name: "ERP.API", host: "127.0.0.1", port: 5006 },
    HealthTarget { name: "CRM.API", host: "127.0.0.1", port: 5007 },
];

fn probe_http_health(t: &HealthTarget) -> bool {
    let Ok(addr) = format!("{}:{}", t.host, t.port).parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let req = format!("GET /health HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n", t.host);
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    if n == 0 {
        return false;
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .map(|code| (200..300).contains(&code))
        .unwrap_or(false)
}

fn proc_alive(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    Path::new(&format!("/proc/{pid}")).exists()
}

fn wall_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn run_health_watch(args: &[String]) -> i32 {
    let mut parent_pid: u32 = 0;
    let mut start_ns: u128 = wall_ns();
    let mut build_sec: f64 = 0.0;
    let mut timeout_sec: f64 = 120.0;
    let mut quiet_summary = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--parent-pid" if i + 1 < args.len() => {
                parent_pid = args[i + 1].parse().unwrap_or(0);
                i += 2;
            }
            "--start-ns" if i + 1 < args.len() => {
                start_ns = args[i + 1].parse().unwrap_or(start_ns);
                i += 2;
            }
            "--build-sec" if i + 1 < args.len() => {
                build_sec = args[i + 1].parse().unwrap_or(0.0);
                i += 2;
            }
            "--timeout" if i + 1 < args.len() => {
                timeout_sec = args[i + 1].parse().unwrap_or(120.0);
                i += 2;
            }
            "--quiet-summary" => {
                quiet_summary = true;
                i += 1;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel health-watch [--parent-pid PID] [--start-ns NS] [--build-sec SEC] [--timeout SEC] [--quiet-summary]");
                return EXIT_OK;
            }
            other => {
                eprintln!("❌ health-watch: tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
    }

    let mut ready = [false; 7];
    let mut ready_count = 0usize;
    let total = HEALTH_TARGETS.len();
    let t0 = Instant::now();

    while ready_count < total {
        if !proc_alive(parent_pid) {
            return EXIT_OK;
        }
        if t0.elapsed().as_secs_f64() >= timeout_sec {
            let pending_names: Vec<&str> = HEALTH_TARGETS
                .iter()
                .enumerate()
                .filter(|(idx, _)| !ready[*idx])
                .map(|(_, t)| t.name)
                .collect();
            println!(
                "⚠️  Health watcher timeout sau {}s; chưa sẵn sàng: {}",
                timeout_sec as u64,
                pending_names.join(", ")
            );
            return EXIT_FAIL;
        }

        let results: Vec<bool> = std::thread::scope(|s| {
            let handles: Vec<_> = HEALTH_TARGETS
                .iter()
                .enumerate()
                .map(|(idx, t)| {
                    let skip = ready[idx];
                    s.spawn(move || if skip { true } else { probe_http_health(t) })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap_or(false)).collect()
        });

        let sec = wall_ns().saturating_sub(start_ns) as f64 / 1e9;
        for (idx, ok) in results.into_iter().enumerate() {
            if !ready[idx] && ok {
                ready[idx] = true;
                ready_count += 1;
                println!(
                    "🟢 [timing] {} sẵn sàng (+{:.1}s) — {ready_count}/{total}",
                    HEALTH_TARGETS[idx].name, sec
                );
            }
        }
        if ready_count < total {
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    if !quiet_summary {
        let startup_sec = wall_ns().saturating_sub(start_ns) as f64 / 1e9;
        let total_sec = build_sec + startup_sec;
        println!("{}", "=".repeat(60));
        println!(
            "✅ Tất cả {total}/{total} service đã sẵn sàng! Startup: {startup_sec:.1}s | Tổng (build + startup): {total_sec:.1}s"
        );
        println!("{}", "=".repeat(60));
    }
    EXIT_OK
}

// ============================================================================
// 7. PROC-TICK & PROC-REPORT (backend/benchmark.sh)
// ============================================================================

#[derive(Serialize, Deserialize, Default)]
struct BenchState {
    measure_start_ns: u128,
    prev_t_ns: u128,
    prev_ticks: HashMap<u32, u64>,
    mem_kind_seen: String,
    total_host_cpu: Vec<f64>,
    total_core_cpu: Vec<f64>,
    total_ram_mb: Vec<f64>,
    svc_host_cpu: BTreeMap<String, Vec<f64>>,
    svc_core_cpu: BTreeMap<String, Vec<f64>>,
    svc_ram_mb: BTreeMap<String, Vec<f64>>,
}

struct ProcRaw {
    ppid: u32,
    pgrp: u32,
    ticks: u64,
    rss_pages: u64,
}

fn resolve_service_name(cmd: &str) -> String {
    const KNOWN: [(&str, &str); 11] = [
        ("LocalOrchestrator", "Aspire Orchestrator"),
        ("HR.API", "HR.API"),
        ("WorkFlow.API", "WorkFlow.API"),
        ("MasterData.API", "MasterData.API"),
        ("ServiceDesk.API", "ServiceDesk.API"),
        ("ERP.API", "ERP.API"),
        ("CRM.API", "CRM.API"),
        ("OcelotApiGw", "OcelotApiGw"),
        ("VBCSCompiler", "Roslyn Compiler"),
        ("OmniSharp", "OmniSharp"),
        ("dotnet-watch", "dotnet-watch"),
    ];
    for (needle, label) in KNOWN {
        if cmd.contains(needle) {
            return label.to_string();
        }
    }
    static DLL_RE: OnceLock<Regex> = OnceLock::new();
    let re = DLL_RE.get_or_init(|| Regex::new(r"([A-Za-z0-9._-]+)\.(?:dll|csproj)").unwrap());
    if let Some(cap) = re.captures(cmd) {
        if let Some(m) = cap.get(1) {
            return m.as_str().to_string();
        }
    }
    let mut parts = cmd.split_whitespace();
    let Some(first) = parts.next() else {
        return "Unknown Process".to_string();
    };
    let proc_name = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first);
    if proc_name == "dotnet" {
        if let Some(last) = cmd.split_whitespace().last() {
            let base = Path::new(last)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(last);
            return base.strip_suffix(".dll").unwrap_or(base).to_string();
        }
    }
    proc_name.to_string()
}

fn read_proc_tree(root_pid: u32, root_pgid: u32) -> Vec<(u32, u64, f64, &'static str, String)> {
    let mut procs: HashMap<u32, ProcRaw> = HashMap::new();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let Ok(rd) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    for ent in rd.flatten() {
        let Ok(name) = ent.file_name().into_string() else {
            continue;
        };
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(stat_line) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(rparen) = stat_line.rfind(')') else {
            continue;
        };
        let rest: Vec<&str> = stat_line[rparen + 2..].split_whitespace().collect();
        if rest.len() < 22 {
            continue;
        }
        let Ok(ppid) = rest[1].parse::<u32>() else { continue };
        let Ok(pgrp) = rest[2].parse::<u32>() else { continue };
        let Ok(utime) = rest[11].parse::<u64>() else { continue };
        let Ok(stime) = rest[12].parse::<u64>() else { continue };
        let Ok(rss_pages) = rest[21].parse::<u64>() else { continue };
        procs.insert(
            pid,
            ProcRaw {
                ppid,
                pgrp,
                ticks: utime + stime,
                rss_pages,
            },
        );
        children.entry(ppid).or_default().push(pid);
    }

    let mut targets: HashSet<u32> = HashSet::new();
    if root_pid > 0 {
        let mut stack = vec![root_pid];
        while let Some(cur) = stack.pop() {
            if !procs.contains_key(&cur) || !targets.insert(cur) {
                continue;
            }
            if let Some(ch) = children.get(&cur) {
                stack.extend(ch.iter().copied());
            }
        }
    }
    if root_pgid > 0 {
        for (pid, p) in &procs {
            if p.pgrp == root_pgid {
                targets.insert(*pid);
            }
        }
    }
    if targets.is_empty() && root_pid == 0 && root_pgid == 0 {
        // Hỗ trợ chế độ benchmark sample toàn bộ tiến trình đang sống (tối đa 15 PID đầu theo thứ tự)
        let mut all_pids: Vec<u32> = procs.keys().copied().collect();
        all_pids.sort_unstable();
        targets.extend(all_pids.into_iter().take(15));
    }

    let mut sorted_pids: Vec<u32> = targets.into_iter().collect();
    sorted_pids.sort_unstable();

    let mut out = Vec::with_capacity(sorted_pids.len());
    for pid in sorted_pids {
        let Some(p) = procs.get(&pid) else { continue };
        let cmd = fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| {
                let s: String = String::from_utf8_lossy(&b)
                    .chars()
                    .map(|c| if c == '\0' { ' ' } else { c })
                    .collect();
                s.trim().to_string()
            })
            .unwrap_or_default();
        if cmd.contains("OmniSharp") || cmd.contains("sonarlint") {
            continue;
        }
        let mut mem_kb = (p.rss_pages * 4) as f64;
        let mut mem_kind = "RSS";
        if let Ok(smaps) = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")) {
            for line in smaps.lines() {
                if let Some(rest) = line.strip_prefix("Pss:") {
                    if let Some(kb_str) = rest.split_whitespace().next() {
                        if let Ok(kb) = kb_str.parse::<f64>() {
                            mem_kb = kb;
                            mem_kind = "PSS";
                            break;
                        }
                    }
                }
            }
        }
        let _ = p.ppid;
        out.push((pid, p.ticks, mem_kb / 1024.0, mem_kind, resolve_service_name(&cmd)));
    }
    out
}

fn nproc_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

fn clk_tck() -> f64 {
    100.0
}

struct Stats {
    mean: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
}

fn calc_stats(vals: &[f64]) -> Stats {
    if vals.is_empty() {
        return Stats { mean: 0.0, p50: 0.0, p95: 0.0, p99: 0.0, max: 0.0 };
    }
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pct = |q: f64| -> f64 {
        if s.len() == 1 {
            return s[0];
        }
        let k = (s.len() - 1) as f64 * q;
        let f = k.floor() as usize;
        let c = k.ceil() as usize;
        if f == c {
            s[f]
        } else {
            s[f] + (s[c] - s[f]) * (k - f as f64)
        }
    };
    Stats {
        mean: s.iter().sum::<f64>() / s.len() as f64,
        p50: pct(0.50),
        p95: pct(0.95),
        p99: pct(0.99),
        max: *s.last().unwrap_or(&0.0),
    }
}

fn run_proc_tick(args: &[String]) -> i32 {
    let mut root_pid: u32 = 0;
    let mut root_pgid: u32 = 0;
    let mut state_file = String::new();
    let mut mode_label = String::from("LocalOrchestrator.dll");
    let mut no_clear = false;
    let mut quiet = false;
    let mut sample_only = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root-pid" if i + 1 < args.len() => { root_pid = args[i + 1].parse().unwrap_or(0); i += 2; }
            "--pgid" if i + 1 < args.len() => { root_pgid = args[i + 1].parse().unwrap_or(0); i += 2; }
            "--state-file" if i + 1 < args.len() => { state_file = args[i + 1].clone(); i += 2; }
            "--mode-label" if i + 1 < args.len() => { mode_label = args[i + 1].clone(); i += 2; }
            "--no-clear" => { no_clear = true; i += 1; }
            "--quiet" => { quiet = true; i += 1; }
            "--sample-only" => { sample_only = true; i += 1; }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel proc-tick --root-pid PID --pgid PGID [--state-file PATH] [--mode-label STR] [--no-clear] [--quiet] [--sample-only]");
                return EXIT_OK;
            }
            other => {
                eprintln!("❌ proc-tick: tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
    }

    let now_ns = wall_ns();
    let snap = read_proc_tree(root_pid, root_pgid);
    if sample_only {
        if !quiet {
            println!("sampled {} pids", snap.len());
        }
        return EXIT_OK;
    }

    let state_path = Path::new(&state_file);
    let mut state: BenchState = if state_path.is_file() {
        fs::read_to_string(state_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    } else {
        BenchState::default()
    };

    if state.measure_start_ns == 0 {
        state.measure_start_ns = now_ns;
        state.prev_t_ns = now_ns;
        state.mem_kind_seen = "PSS".to_string();
        for (pid, ticks, _, _, _) in &snap {
            state.prev_ticks.insert(*pid, *ticks);
        }
        if let Ok(json_str) = serde_json::to_string(&state) {
            let _ = atomic_write_str(state_path, &json_str);
        }
        return EXIT_OK;
    }

    let dt = (now_ns.saturating_sub(state.prev_t_ns) as f64 / 1e9).max(1e-6);
    let nproc = nproc_count() as f64;
    let hz = clk_tck();

    let mut tick_core = 0.0f64;
    let mut tick_ram = 0.0f64;
    let mut tick_svc_core: HashMap<String, f64> = HashMap::new();
    let mut tick_svc_ram: HashMap<String, f64> = HashMap::new();
    let mut rows: Vec<(u32, f64, f64, f64, String)> = Vec::with_capacity(snap.len());
    let mut next_ticks: HashMap<u32, u64> = HashMap::with_capacity(snap.len());

    for (pid, ticks, mem_mb, mem_kind, name) in snap {
        if mem_kind == "RSS" {
            state.mem_kind_seen = "RSS".to_string();
        }
        let core_pct = if let Some(&prev) = state.prev_ticks.get(&pid) {
            let d_ticks = ticks.saturating_sub(prev) as f64;
            (d_ticks / (hz * dt)) * 100.0
        } else {
            0.0
        };
        tick_core += core_pct;
        tick_ram += mem_mb;
        *tick_svc_core.entry(name.clone()).or_insert(0.0) += core_pct;
        *tick_svc_ram.entry(name.clone()).or_insert(0.0) += mem_mb;
        next_ticks.insert(pid, ticks);
        rows.push((pid, core_pct, core_pct / nproc, mem_mb, name));
    }

    state.prev_ticks = next_ticks;
    state.prev_t_ns = now_ns;

    let tick_host = tick_core / nproc;
    state.total_core_cpu.push(tick_core);
    state.total_host_cpu.push(tick_host);
    state.total_ram_mb.push(tick_ram);

    let all_svcs: HashSet<String> = tick_svc_ram.keys().chain(tick_svc_core.keys()).cloned().collect();
    for name in all_svcs {
        let c = *tick_svc_core.get(&name).unwrap_or(&0.0);
        let r = *tick_svc_ram.get(&name).unwrap_or(&0.0);
        state.svc_core_cpu.entry(name.clone()).or_default().push(c);
        state.svc_host_cpu.entry(name.clone()).or_default().push(c / nproc);
        state.svc_ram_mb.entry(name).or_default().push(r);
    }

    if let Ok(json_str) = serde_json::to_string(&state) {
        let _ = atomic_write_str(state_path, &json_str);
    }

    if !quiet {
        let host_s = calc_stats(&state.total_host_cpu);
        let ram_s = calc_stats(&state.total_ram_mb);
        let elapsed_real = now_ns.saturating_sub(state.measure_start_ns) as f64 / 1e9;
        if !no_clear {
            print!("\x1b[2J\x1b[H");
        }
        println!("{}", "=".repeat(72));
        println!("📊 HỆ THỐNG GIÁM SÁT HIỆU NĂNG BACKEND ({} cores | {})", nproc as usize, state.mem_kind_seen);
        println!("{}", "=".repeat(72));
        println!("⚙️  Chế độ: {mode_label}");
        println!("📄 Log: backend/logs/aspire_run.log | Nhấn [Ctrl+C] để dừng và xuất báo cáo.");
        println!("{}", "-".repeat(72));
        println!("⏱️  Mẫu: {} | Thời gian đo thực: {elapsed_real:.1}s", state.total_host_cpu.len());
        println!(
            "📈 CPU Host%: hiện tại {tick_host:5.1}% (Core {tick_core:5.1}%) | TB {:5.1}% | P95 {:5.1}% | Đỉnh {:5.1}%",
            host_s.mean, host_s.p95, host_s.max
        );
        println!(
            "💾 RAM {}: hiện tại {tick_ram:6.1} MB | TB {:6.1} MB | P95 {:6.1} MB | Đỉnh {:6.1} MB",
            state.mem_kind_seen, ram_s.mean, ram_s.p95, ram_s.max
        );
        println!("{}", "-".repeat(72));
        println!("  {:<7} | {:>6} | {:>6} | {:>8} | Tên Service / Tiến trình", "PID", "Host%", "Core%", "RAM(MB)");
        println!("  {:-<7}-+-{:-<6}-+-{:-<6}-+-{:-<8}-+--------------------------------", "", "", "", "");
        rows.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal))
        });
        for (pid, c_pct, h_pct, m_mb, name) in rows {
            println!("  {pid:<7} | {h_pct:5.1}% | {c_pct:5.1}% | {m_mb:8.1} | {name}");
        }
        println!("{}", "=".repeat(72));
    }
    EXIT_OK
}

fn run_proc_report(args: &[String]) -> i32 {
    let mut state_file = String::new();
    let mut report_file = String::new();
    let mut mode_label = String::from("LocalOrchestrator.dll");
    let mut interval_sec: f64 = 3.0;
    let mut use_watch = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--state-file" if i + 1 < args.len() => { state_file = args[i + 1].clone(); i += 2; }
            "--report-file" if i + 1 < args.len() => { report_file = args[i + 1].clone(); i += 2; }
            "--mode-label" if i + 1 < args.len() => { mode_label = args[i + 1].clone(); i += 2; }
            "--interval" if i + 1 < args.len() => { interval_sec = args[i + 1].parse().unwrap_or(3.0); i += 2; }
            "--watch" => { use_watch = true; i += 1; }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel proc-report --state-file PATH --report-file PATH --mode-label STR [--interval SEC] [--watch]");
                return EXIT_OK;
            }
            other => {
                eprintln!("❌ proc-report: tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
    }

    let state: BenchState = fs::read_to_string(&state_file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let nproc = nproc_count();
    let duration = state.prev_t_ns.saturating_sub(state.measure_start_ns) / 1_000_000_000;
    let h = duration / 3600;
    let m = (duration % 3600) / 60;
    let s = duration % 60;
    let dur_fmt = format!("{h:02}h:{m:02}m:{s:02}s");
    let mem_kind = if state.mem_kind_seen.is_empty() { "PSS" } else { &state.mem_kind_seen };

    let host_s = calc_stats(&state.total_host_cpu);
    let core_s = calc_stats(&state.total_core_cpu);
    let ram_s = calc_stats(&state.total_ram_mb);

    let cpu_status = if host_s.p95 > 80.0 {
        "⚠️ Quá tải CPU (P95 Host > 80%)"
    } else if host_s.p95 > 50.0 {
        "Khá cao (Phù hợp máy dev)"
    } else {
        "Bình thường"
    };
    let ram_status = if ram_s.max > 3000.0 {
        "⚠️ Rất cao (>3GB)"
    } else if ram_s.max > 1500.0 {
        "Trung bình (~1.5GB-3GB)"
    } else {
        "Tốt"
    };

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut lines = vec![
        "# 📊 BÁO CÁO HIỆU NĂNG BACKEND COGAIN-CORE".to_string(),
        format!("Ngày thực hiện (UTC): {}", format_ymdh(now_secs, 0)),
        format!("Chế độ chạy: `{mode_label}` ({nproc} CPU cores, đo RAM theo `{mem_kind}`)"),
        format!("Thời gian đo thực tế (sau warmup): `{dur_fmt}`"),
        format!("Số mẫu thu thập: `{} samples` (chu kỳ `{interval_sec:.1}s`)", state.total_host_cpu.len()),
        String::new(),
        "## 📈 THÔNG SỐ TỔNG HỢP".to_string(),
        "| Chỉ số | Mean | P50 | P95 | P99 | Peak | Trạng thái đánh giá |".to_string(),
        "| :--- | ---: | ---: | ---: | ---: | ---: | :--- |".to_string(),
        format!("| **CPU Host%** | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {cpu_status} |", host_s.mean, host_s.p50, host_s.p95, host_s.p99, host_s.max),
        format!("| **CPU Core%** | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {:.1}% | 100% = 1 CPU core |", core_s.mean, core_s.p50, core_s.p95, core_s.p99, core_s.max),
        format!("| **RAM ({mem_kind})** | {:.1} MB | {:.1} MB | {:.1} MB | {:.1} MB | {:.1} MB | {ram_status} |", ram_s.mean, ram_s.p50, ram_s.p95, ram_s.p99, ram_s.max),
        String::new(),
        "## 🔍 CHI TIẾT TÀI NGUYÊN TỪNG SERVICE (gộp các tiến trình cùng service)".to_string(),
        "| Tên Service / Tiến trình | CPU Host Mean | CPU Host P95 | CPU Core Peak | RAM Mean (MB) | RAM P95 (MB) | RAM Peak (MB) |".to_string(),
        "| :--- | ---: | ---: | ---: | ---: | ---: | ---: |".to_string(),
    ];

    let mut ranked: Vec<String> = state.svc_ram_mb.keys().cloned().collect();
    ranked.sort_by(|a, b| {
        let ha = state.svc_host_cpu.get(a).map(|v| calc_stats(v).mean).unwrap_or(0.0);
        let hb = state.svc_host_cpu.get(b).map(|v| calc_stats(v).mean).unwrap_or(0.0);
        hb.partial_cmp(&ha).unwrap_or(std::cmp::Ordering::Equal)
    });
    for name in ranked {
        let hs = calc_stats(state.svc_host_cpu.get(&name).map(|v| v.as_slice()).unwrap_or(&[]));
        let cs = calc_stats(state.svc_core_cpu.get(&name).map(|v| v.as_slice()).unwrap_or(&[]));
        let rs = calc_stats(state.svc_ram_mb.get(&name).map(|v| v.as_slice()).unwrap_or(&[]));
        lines.push(format!(
            "| {name} | {:.1}% | {:.1}% | {:.1}% | {:.1} | {:.1} | {:.1} |",
            hs.mean, hs.p95, cs.max, rs.mean, rs.p95, rs.max
        ));
    }

    lines.push(String::new());
    lines.push("## 💡 ĐỀ XUẤT TỐI ƯU HÓA".to_string());
    if use_watch && host_s.p95 > 50.0 {
        lines.push("- **Đang chạy `--watch`**: `dotnet watch` tốn thêm CPU cho Roslyn/watcher; dùng mặc định `LocalOrchestrator.dll` để đo sát runtime.".to_string());
    }
    if ram_s.max > 2000.0 {
        lines.push("- **RAM cao (>2GB)**: Khi chạy đồng thời 8 microservices trên WSL2, có thể cân nhắc đặt `memory=6GB` trở lên trong `~/.wslconfig`.".to_string());
    }
    lines.push("- Kiểm tra query N+1 hoặc vòng lặp vô hạn nếu `CPU Host P95` của một API vượt trội khi test tải.".to_string());

    if !report_file.is_empty() {
        if let Err(e) = atomic_write_str(Path::new(&report_file), &(lines.join("\n") + "\n")) {
            eprintln!("❌ proc-report: không thể ghi {report_file}: {e}");
            return EXIT_FAIL;
        }
    }

    println!("\n{}", "=".repeat(60));
    println!("📊 BÁO CÁO HIỆU NĂNG TÓM TẮT (BENCHMARK RESULTS)");
    println!("{}", "=".repeat(60));
    println!("⏱️  Thời gian đo     : {dur_fmt} ({} mẫu)", state.total_host_cpu.len());
    println!("📈 CPU Host% (Mean/P95/Peak): {:.1}% / {:.1}% / {:.1}%", host_s.mean, host_s.p95, host_s.max);
    println!("💾 RAM {mem_kind} (Mean/P95/Peak) : {:.1} / {:.1} / {:.1} MB", ram_s.mean, ram_s.p95, ram_s.max);
    println!("{}", "-".repeat(60));
    println!("📂 Báo cáo chi tiết: {report_file}");
    println!("{}", "=".repeat(60));
    EXIT_OK
}

use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const MS_PER_DAY: u128 = 86_400_000;
const LOG_MAX_LINES: usize = 500;

fn lifecycle_block_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)^```(?:json[ \t]+)?task-lifecycle[ \t]*\r?\n([\s\S]*?)^```[ \t]*\r?$").unwrap()
    })
}

fn status_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:status|trạng\s+thái)\s*:\s*(active|closed|completed|archived|paused|superseded)\b").unwrap()
    })
}

fn guard_ts_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d{4}-\d{2}-\d{2})T").unwrap())
}

struct Options {
    root: Option<String>,
    days: u64,
    check_only: bool,
    include_treehouse: bool,
    json: bool,
}

#[derive(Default, Clone)]
struct BucketStats {
    deleted_files: usize,
    deleted_bytes: u64,
    deleted_entries: usize,
    kept_files: usize,
}

struct RootStats {
    root: String,
    deleted_files: usize,
    deleted_bytes: u64,
    deleted_entries: usize,
    kept_files: usize,
    trimmed_guard_lines: usize,
    remaining_guard_lines: usize,
    trimmed_friction_lines: usize,
    remaining_friction_lines: usize,
    categories: BTreeMap<String, BucketStats>,
}

struct PlanLifecycle {
    is_active: bool,
    legacy_pins: Vec<PathBuf>,
}

fn print_help() {
    println!(
        "Thu gọn và thống nhất các tệp phân tích, kế hoạch, báo cáo và bản nháp cũ quá N ngày (mặc định 10 ngày).

Cách dùng:
  cogain-fast prune-state [--days 10] [--check|--dry-run] [--no-treehouse] [--json] [--root <dir>]"
    );
}

fn parse_args(args: &[String]) -> Result<Option<Options>, (String, i32)> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }
    let mut opts = Options {
        root: None,
        days: 10,
        check_only: false,
        include_treehouse: true,
        json: false,
    };
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--check" || a == "--dry-run" {
            opts.check_only = true;
        } else if a == "--no-treehouse" {
            opts.include_treehouse = false;
        } else if a == "--json" {
            opts.json = true;
        } else if a == "--all" {
            opts.include_treehouse = true;
        } else if a == "--days" && i + 1 < args.len() {
            i += 1;
            let val: u64 = args[i].parse().unwrap_or(0);
            if val < 1 {
                return Err((format!("Số ngày không hợp lệ: {}", args[i]), EXIT_INVALID_ARGS));
            }
            opts.days = val;
        } else if let Some(v) = a.strip_prefix("--days=") {
            let val: u64 = v.parse().unwrap_or(0);
            if val < 1 {
                return Err((format!("Số ngày không hợp lệ: {v}"), EXIT_INVALID_ARGS));
            }
            opts.days = val;
        } else if a == "--root" && i + 1 < args.len() {
            i += 1;
            opts.root = Some(args[i].clone());
        } else {
            return Err((format!("Tham số không hợp lệ: {a}"), EXIT_INVALID_ARGS));
        }
        i += 1;
    }
    Ok(Some(opts))
}

fn mtime_ms(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn measure_tree(path: &Path) -> (usize, u64, u128) {
    let Ok(st) = fs::symlink_metadata(path) else {
        return (0, 0, 0);
    };
    if st.file_type().is_symlink() {
        return (0, 0, 0);
    }
    if st.is_file() {
        return (1, st.len(), mtime_ms(&st));
    }
    if !st.is_dir() {
        return (0, 0, 0);
    }
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut newest = 0u128;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let (f, b, nm) = measure_tree(&entry.path());
            files += f;
            bytes += b;
            if nm > newest {
                newest = nm;
            }
        }
    }
    (files, bytes, newest)
}

fn remove_path(
    target: &Path,
    check_only: bool,
    stats: &mut RootStats,
    cat: &str,
) -> bool {
    let Ok(st) = fs::symlink_metadata(target) else {
        return false;
    };
    if st.file_type().is_symlink() {
        return false;
    }
    let (files, bytes, _) = measure_tree(target);
    if !check_only {
        if st.is_dir() {
            let _ = fs::remove_dir_all(target);
        } else {
            let _ = fs::remove_file(target);
        }
    }
    stats.deleted_files += files;
    stats.deleted_bytes += bytes;
    stats.deleted_entries += 1;
    let b = stats.categories.entry(cat.to_string()).or_default();
    b.deleted_files += files;
    b.deleted_bytes += bytes;
    b.deleted_entries += 1;
    true
}

fn add_kept(stats: &mut RootStats, cat: &str, count: usize) {
    stats.kept_files += count;
    stats.categories.entry(cat.to_string()).or_default().kept_files += count;
}

fn prune_old_files_recursive(
    dir: &Path,
    cutoff_ms: u128,
    check_only: bool,
    stats: &mut RootStats,
    cat: &str,
    protected: &HashSet<&str>,
) {
    let Ok(st) = fs::symlink_metadata(dir) else {
        return;
    };
    if st.file_type().is_symlink() || !st.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if protected.contains(name.as_str()) {
            continue;
        }
        let full = entry.path();
        let Ok(cst) = fs::symlink_metadata(&full) else {
            continue;
        };
        if cst.file_type().is_symlink() {
            continue;
        }
        if cst.is_dir() {
            let empty_set = HashSet::new();
            prune_old_files_recursive(&full, cutoff_ms, check_only, stats, cat, &empty_set);
            let is_empty = fs::read_dir(&full)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if is_empty {
                if !check_only {
                    let _ = fs::remove_dir_all(&full);
                }
                stats.deleted_entries += 1;
                stats.categories.entry(cat.to_string()).or_default().deleted_entries += 1;
            }
        } else if cst.is_file() {
            if mtime_ms(&cst) < cutoff_ms {
                remove_path(&full, check_only, stats, cat);
            } else {
                add_kept(stats, cat, 1);
            }
        }
    }
}

fn prune_dir_by_newest(
    container: &Path,
    cutoff_ms: u128,
    check_only: bool,
    stats: &mut RootStats,
    cat: &str,
    skip_names: &HashSet<&str>,
) {
    let Ok(st) = fs::symlink_metadata(container) else {
        return;
    };
    if st.file_type().is_symlink() || !st.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(container) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if skip_names.contains(name.as_str()) {
            continue;
        }
        let full = entry.path();
        let Ok(cst) = fs::symlink_metadata(&full) else {
            continue;
        };
        if cst.file_type().is_symlink() {
            continue;
        }
        let (files, _, newest) = measure_tree(&full);
        if files == 0 || newest < cutoff_ms {
            remove_path(&full, check_only, stats, cat);
        } else {
            add_kept(stats, cat, files);
        }
    }
}

fn parse_iso_date_ms(ymd: &str) -> Option<u128> {
    let parts: Vec<&str> = ymd.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant days_from_civil algorithm
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    if days < 0 {
        None
    } else {
        Some((days as u128) * MS_PER_DAY)
    }
}

fn prune_timestamped_log(file_path: &Path, cutoff_ms: u128, is_json: bool, check_only: bool) -> (usize, usize, u64) {
    let Ok(st) = fs::symlink_metadata(file_path) else {
        return (0, 0, 0);
    };
    if st.file_type().is_symlink() || !st.is_file() {
        return (0, 0, 0);
    }
    let Ok(raw_bytes) = fs::read(file_path) else {
        return (0, 0, 0);
    };
    let raw = String::from_utf8_lossy(&raw_bytes);
    let mut kept = Vec::new();
    let mut trimmed = 0usize;

    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let ts_ms = if !is_json {
            guard_ts_re()
                .captures(line)
                .and_then(|c| parse_iso_date_ms(&c[1]))
        } else if let Ok(v) = serde_json::from_str::<Value>(line) {
            v.get("at")
                .or_else(|| v.get("ts"))
                .or_else(|| v.get("timestamp"))
                .and_then(|s| s.as_str())
                .and_then(|s| s.get(..10))
                .and_then(parse_iso_date_ms)
        } else {
            None
        };

        if let Some(ts) = ts_ms {
            if ts < cutoff_ms {
                trimmed += 1;
                continue;
            }
        }
        kept.push(line.to_string());
    }

    if kept.len() > LOG_MAX_LINES {
        trimmed += kept.len() - LOG_MAX_LINES;
        kept = kept.split_off(kept.len() - LOG_MAX_LINES);
    }

    let mut freed_bytes = 0u64;
    if trimmed > 0 {
        let mut next_text = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        freed_bytes = raw_bytes.len().saturating_sub(next_text.len()) as u64;
        if !check_only {
            if let Ok(disk_now) = fs::read(file_path) {
                if disk_now.len() > raw_bytes.len() {
                    next_text.push_str(&String::from_utf8_lossy(&disk_now[raw_bytes.len()..]));
                }
            }
            if let Some(parent) = file_path.parent() {
                let name = file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("log");
                let tmp = parent.join(format!(".{name}.prune.{}.tmp", std::process::id()));
                if fs::write(&tmp, next_text.as_bytes()).is_ok() {
                    let _ = fs::rename(&tmp, file_path);
                }
            }
        }
    }
    (trimmed, kept.len(), freed_bytes)
}

fn read_plan_lifecycle(repo_root: &Path, plan_dir: &Path) -> PlanLifecycle {
    let ov_path = plan_dir.join("00-OVERVIEW.md");
    let Ok(text) = fs::read_to_string(&ov_path) else {
        return PlanLifecycle {
            is_active: false,
            legacy_pins: Vec::new(),
        };
    };
    if let Some(caps) = lifecycle_block_re().captures(&text) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&caps[1]) {
            let status = parsed
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let archived = parsed.get("archived").and_then(|v| v.as_bool()).unwrap_or(false);
            let superseded = parsed
                .get("superseded_by")
                .map(|v| !v.is_null())
                .unwrap_or(false);
            let is_active = status == "active" && !archived && !superseded;
            let mut pins = Vec::new();
            if let Some(arr) = parsed.get("legacy_evidence").and_then(|v| v.as_array()) {
                for ev in arr {
                    if let Some(p) = ev.get("path").and_then(|v| v.as_str()) {
                        let t = p.trim();
                        if !t.is_empty() {
                            if let Ok(canon) = fs::canonicalize(repo_root.join(t)) {
                                pins.push(canon);
                            }
                        }
                    }
                }
            }
            return PlanLifecycle {
                is_active,
                legacy_pins: pins,
            };
        }
    }
    if let Some(caps) = status_line_re().captures(&text) {
        return PlanLifecycle {
            is_active: caps[1].eq_ignore_ascii_case("active"),
            legacy_pins: Vec::new(),
        };
    }
    PlanLifecycle {
        is_active: false,
        legacy_pins: Vec::new(),
    }
}

fn prune_ui_evidence_slug(
    slug_dir: &Path,
    is_active_plan: bool,
    cutoff_ms: u128,
    check_only: bool,
    stats: &mut RootStats,
) {
    let (files, _, newest) = measure_tree(slug_dir);
    if files == 0 || (!is_active_plan && newest < cutoff_ms) {
        remove_path(slug_dir, check_only, stats, "reports");
        return;
    }
    let Ok(entries) = fs::read_dir(slug_dir) else {
        return;
    };
    let mut all_names = Vec::new();
    let mut run_dirs: Vec<(u64, String)> = Vec::new();
    let mut after_dirs: Vec<(u64, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        all_names.push(name.clone());
        let sub = entry.path();
        let Ok(st) = fs::symlink_metadata(&sub) else {
            continue;
        };
        if st.file_type().is_symlink() || !st.is_dir() {
            continue;
        }
        if let Some(num_s) = name.strip_prefix('r') {
            if !num_s.is_empty() && num_s.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(n) = num_s.parse::<u64>() {
                    run_dirs.push((n, name.clone()));
                }
            }
        }
        if let Some(num_s) = name.strip_prefix("after") {
            if num_s.is_empty() || num_s.chars().all(|c| c.is_ascii_digit()) {
                let n = if num_s.is_empty() {
                    1
                } else {
                    num_s.parse::<u64>().unwrap_or(1)
                };
                after_dirs.push((n, name));
            }
        }
    }
    run_dirs.sort_by_key(|x| x.0);
    after_dirs.sort_by_key(|x| x.0);

    let mut obsolete = HashSet::new();
    if !is_active_plan {
        if run_dirs.len() > 1 {
            for (_, name) in &run_dirs[..run_dirs.len() - 1] {
                obsolete.insert(name.clone());
            }
        }
        if after_dirs.len() > 1 {
            for (_, name) in &after_dirs[..after_dirs.len() - 1] {
                obsolete.insert(name.clone());
            }
        }
    }

    for name in all_names {
        let sub = slug_dir.join(&name);
        let Ok(st) = fs::symlink_metadata(&sub) else {
            continue;
        };
        if st.file_type().is_symlink() {
            continue;
        }
        if obsolete.contains(&name) {
            remove_path(&sub, check_only, stats, "reports");
        } else if st.is_dir() {
            let (sf, _, sn) = measure_tree(&sub);
            if sf == 0 || (!is_active_plan && sn < cutoff_ms) {
                remove_path(&sub, check_only, stats, "reports");
            } else {
                add_kept(stats, "reports", sf);
            }
        } else if st.is_file() {
            add_kept(stats, "reports", 1);
        }
    }
}

fn has_tracked_files_under(repo_root: &Path, rel_dir: &str) -> bool {
    Command::new("git")
        .args(["-C", &repo_root.to_string_lossy(), "ls-files", rel_dir])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(true)
}

fn prune_single_root(
    target_root: &Path,
    cutoff_ms: u128,
    check_only: bool,
    is_primary: bool,
) -> RootStats {
    let mut stats = RootStats {
        root: target_root.display().to_string(),
        deleted_files: 0,
        deleted_bytes: 0,
        deleted_entries: 0,
        kept_files: 0,
        trimmed_guard_lines: 0,
        remaining_guard_lines: 0,
        trimmed_friction_lines: 0,
        remaining_friction_lines: 0,
        categories: BTreeMap::new(),
    };

    // 1. .agent/archive
    let archive_dir = target_root.join(".agent").join("archive");
    if let Ok(st) = fs::symlink_metadata(&archive_dir) {
        if !st.file_type().is_symlink() {
            remove_path(&archive_dir, check_only, &mut stats, "archive");
        }
    }

    // 2. .github untracked
    let github_dir = target_root.join(".github");
    if let Ok(st) = fs::symlink_metadata(&github_dir) {
        if !st.file_type().is_symlink()
            && st.is_dir()
            && !has_tracked_files_under(target_root, ".github")
        {
            let empty_prot = HashSet::new();
            prune_old_files_recursive(
                &github_dir,
                cutoff_ms,
                check_only,
                &mut stats,
                "github",
                &empty_prot,
            );
            let empty = fs::read_dir(&github_dir)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if empty {
                if !check_only {
                    let _ = fs::remove_dir_all(&github_dir);
                }
                stats.deleted_entries += 1;
                stats
                    .categories
                    .entry("github".to_string())
                    .or_default()
                    .deleted_entries += 1;
            }
        }
    }

    // 3. .planning (preserve codebase & errors)
    let planning_dir = target_root.join(".planning");
    let skip_planning: HashSet<&str> = ["codebase", "errors"].into_iter().collect();
    prune_dir_by_newest(
        &planning_dir,
        cutoff_ms,
        check_only,
        &mut stats,
        "planning",
        &skip_planning,
    );

    // 4. .agent/planning/<slug>
    let agent_planning_dir = target_root.join(".agent").join("planning");
    let mut active_slugs = HashSet::new();
    let mut kept_pins: HashSet<PathBuf> = HashSet::new();
    let mut pruned_plan_dirs: HashSet<PathBuf> = HashSet::new();
    if let Ok(st) = fs::symlink_metadata(&agent_planning_dir) {
        if !st.file_type().is_symlink() && st.is_dir() {
            if let Ok(entries) = fs::read_dir(&agent_planning_dir) {
                for entry in entries.flatten() {
                    let slug = entry.file_name().to_string_lossy().to_string();
                    let full = entry.path();
                    let Ok(cst) = fs::symlink_metadata(&full) else {
                        continue;
                    };
                    if cst.file_type().is_symlink() {
                        continue;
                    }
                    if cst.is_dir() {
                        let lc = read_plan_lifecycle(target_root, &full);
                        let (files, _, newest) = measure_tree(&full);
                        if lc.is_active {
                            active_slugs.insert(slug);
                            kept_pins.extend(lc.legacy_pins);
                            add_kept(&mut stats, "agent-planning", files);
                        } else if files == 0 || newest < cutoff_ms {
                            remove_path(&full, check_only, &mut stats, "agent-planning");
                            pruned_plan_dirs.insert(full);
                        } else {
                            kept_pins.extend(lc.legacy_pins);
                            add_kept(&mut stats, "agent-planning", files);
                        }
                    } else if cst.is_file() {
                        if mtime_ms(&cst) < cutoff_ms {
                            remove_path(&full, check_only, &mut stats, "agent-planning");
                        } else {
                            add_kept(&mut stats, "agent-planning", 1);
                        }
                    }
                }
            }
        }
    }

    // 5. .agent/artifacts
    let empty_skip = HashSet::new();
    prune_dir_by_newest(
        &target_root.join(".agent").join("artifacts"),
        cutoff_ms,
        check_only,
        &mut stats,
        "artifacts",
        &empty_skip,
    );

    // 6. .agent/task-manifests
    let manifests_dir = target_root.join(".agent").join("task-manifests");
    if let Ok(st) = fs::symlink_metadata(&manifests_dir) {
        if !st.file_type().is_symlink() && st.is_dir() {
            if let Ok(entries) = fs::read_dir(&manifests_dir) {
                for entry in entries.flatten() {
                    let full = entry.path();
                    let Ok(cst) = fs::symlink_metadata(&full) else {
                        continue;
                    };
                    if cst.file_type().is_symlink() || !cst.is_file() {
                        continue;
                    }
                    let resolved = fs::canonicalize(&full).unwrap_or_else(|_| full.clone());
                    if kept_pins.contains(&resolved) {
                        add_kept(&mut stats, "task-manifests", 1);
                        continue;
                    }
                    let mut belongs_to_active = false;
                    let mut missing_or_pruned = false;
                    if let Ok(raw) = fs::read_to_string(&full) {
                        if let Ok(mf) = serde_json::from_str::<Value>(&raw) {
                            if let Some(cref) = mf.get("contract_ref").and_then(|v| v.as_str()) {
                                let cpath = target_root.join(cref);
                                if let Some(pdir) = cpath.parent() {
                                    if pruned_plan_dirs.contains(pdir) || !cpath.exists() {
                                        missing_or_pruned = true;
                                    } else {
                                        belongs_to_active =
                                            read_plan_lifecycle(target_root, pdir).is_active;
                                    }
                                } else {
                                    missing_or_pruned = true;
                                }
                            } else {
                                missing_or_pruned = true;
                            }
                        } else {
                            missing_or_pruned = mtime_ms(&cst) < cutoff_ms;
                        }
                    } else {
                        missing_or_pruned = mtime_ms(&cst) < cutoff_ms;
                    }
                    if !belongs_to_active && (missing_or_pruned || mtime_ms(&cst) < cutoff_ms) {
                        remove_path(&full, check_only, &mut stats, "task-manifests");
                    } else {
                        add_kept(&mut stats, "task-manifests", 1);
                    }
                }
            }
        }
    }

    // 7. .agent/reports (never touch ci-parity)
    let reports_dir = target_root.join(".agent").join("reports");
    if let Ok(st) = fs::symlink_metadata(&reports_dir) {
        if !st.file_type().is_symlink() && st.is_dir() {
            let (gt, gr, gb) = prune_timestamped_log(
                &reports_dir.join("boundary-guard.log"),
                cutoff_ms,
                false,
                check_only,
            );
            let (ft, fr, fb) = prune_timestamped_log(
                &reports_dir.join("agent-friction.jsonl"),
                cutoff_ms,
                true,
                check_only,
            );
            if is_primary {
                stats.trimmed_guard_lines = gt;
                stats.remaining_guard_lines = gr;
                stats.trimmed_friction_lines = ft;
                stats.remaining_friction_lines = fr;
            }
            stats.deleted_bytes += gb + fb;
            stats
                .categories
                .entry("reports".to_string())
                .or_default()
                .deleted_bytes += gb + fb;

            let ui_ev_dir = reports_dir.join("ui-evidence");
            if let Ok(ust) = fs::symlink_metadata(&ui_ev_dir) {
                if !ust.file_type().is_symlink() && ust.is_dir() {
                    if let Ok(entries) = fs::read_dir(&ui_ev_dir) {
                        for entry in entries.flatten() {
                            let slug = entry.file_name().to_string_lossy().to_string();
                            let sdir = entry.path();
                            let Ok(sst) = fs::symlink_metadata(&sdir) else {
                                continue;
                            };
                            if sst.file_type().is_symlink() {
                                continue;
                            }
                            if sst.is_dir() {
                                prune_ui_evidence_slug(
                                    &sdir,
                                    active_slugs.contains(&slug),
                                    cutoff_ms,
                                    check_only,
                                    &mut stats,
                                );
                            } else if sst.is_file() && mtime_ms(&sst) < cutoff_ms {
                                remove_path(&sdir, check_only, &mut stats, "reports");
                            }
                        }
                    }
                }
            }

            let skip_rep: HashSet<&str> = [
                "boundary-guard.log",
                "boundary-guard.log.1",
                "agent-friction.jsonl",
                "agent-friction.jsonl.1",
                "ci-parity",
                "ui-evidence",
                "learning-baseline",
            ]
            .into_iter()
            .collect();
            prune_dir_by_newest(
                &reports_dir,
                cutoff_ms,
                check_only,
                &mut stats,
                "reports",
                &skip_rep,
            );
        }
    }

    // 8. .agent/scratch (hard-protect .runtime and build-speed-upgrade, then prune runtime subdirs)
    let scratch_dir = target_root.join(".agent").join("scratch");
    let prot_scratch: HashSet<&str> = [".runtime", "build-speed-upgrade"].into_iter().collect();
    prune_old_files_recursive(
        &scratch_dir,
        cutoff_ms,
        check_only,
        &mut stats,
        "scratch",
        &prot_scratch,
    );
    let empty_set = HashSet::new();
    for rt_sub in ["workflow-state", "workflow-sessions", "agy-sessions", "mr-compile-gate"] {
        let rt_dir = scratch_dir.join(".runtime").join(rt_sub);
        prune_old_files_recursive(
            &rt_dir,
            cutoff_ms,
            check_only,
            &mut stats,
            "runtime-temp",
            &empty_set,
        );
    }

    stats
}

fn discover_treehouse_worktrees(primary_root: &Path) -> Vec<PathBuf> {
    let Ok(home) = env::var("HOME") else {
        return Vec::new();
    };
    let base = PathBuf::from(home).join(".treehouse");
    if !base.exists() {
        return Vec::new();
    }
    let skip_walk: HashSet<&str> = [
        ".git",
        "node_modules",
        ".agent",
        ".planning",
        "backend",
        "frontend",
        ".omp",
        ".agents",
        ".claude",
    ]
    .into_iter()
    .collect();
    let mut found = Vec::new();

    fn walk(
        dir: &Path,
        depth: usize,
        primary: &Path,
        skip: &HashSet<&str>,
        out: &mut Vec<PathBuf>,
    ) {
        if depth > 6 {
            return;
        }
        let Ok(st) = fs::symlink_metadata(dir) else {
            return;
        };
        if st.file_type().is_symlink() || !st.is_dir() {
            return;
        }
        let has_agent = fs::symlink_metadata(dir.join(".agent"))
            .map(|s| !s.file_type().is_symlink() && s.is_dir())
            .unwrap_or(false);
        let has_plan = fs::symlink_metadata(dir.join(".planning"))
            .map(|s| !s.file_type().is_symlink() && s.is_dir())
            .unwrap_or(false);
        if has_agent || has_plan {
            if dir != primary {
                out.push(dir.to_path_buf());
            }
            return;
        }
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if skip.contains(name.as_str())
                    || name.starts_with("harness-shared-backup.")
                    || name.starts_with("harness-sync-backup.")
                {
                    continue;
                }
                walk(&entry.path(), depth + 1, primary, skip, out);
            }
        }
    }

    walk(&base, 0, primary_root, &skip_walk, &mut found);
    found.sort();
    found.dedup();
    found
}

pub fn run(args: &[String]) -> i32 {
    let opts = match parse_args(args) {
        Ok(None) => {
            print_help();
            return EXIT_OK;
        }
        Ok(Some(o)) => o,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    let root = match resolve_target_root(opts.root.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let cutoff_ms = now_ms.saturating_sub((opts.days as u128) * MS_PER_DAY);

    let mut targets = vec![root.clone()];
    if opts.include_treehouse {
        targets.extend(discover_treehouse_worktrees(&root));
    }

    let per_root: Vec<RootStats> = targets
        .iter()
        .enumerate()
        .map(|(i, t)| prune_single_root(t, cutoff_ms, opts.check_only, i == 0))
        .collect();

    if opts.json {
        let roots_json: Vec<Value> = per_root
            .iter()
            .map(|r| {
                let cats: serde_json::Map<String, Value> = r
                    .categories
                    .iter()
                    .map(|(k, b)| {
                        (
                            k.clone(),
                            json!({
                                "deletedFiles": b.deleted_files,
                                "deletedBytes": b.deleted_bytes,
                                "deletedEntries": b.deleted_entries,
                                "keptFiles": b.kept_files,
                            }),
                        )
                    })
                    .collect();
                json!({
                    "root": r.root,
                    "deletedFiles": r.deleted_files,
                    "deletedBytes": r.deleted_bytes,
                    "deletedEntries": r.deleted_entries,
                    "keptFiles": r.kept_files,
                    "trimmedGuardLines": r.trimmed_guard_lines,
                    "remainingGuardLines": r.remaining_guard_lines,
                    "trimmedFrictionLines": r.trimmed_friction_lines,
                    "remainingFrictionLines": r.remaining_friction_lines,
                    "categories": cats,
                })
            })
            .collect();
        let summary = json!({
            "ok": true,
            "mode": if opts.check_only { "check" } else { "apply" },
            "days": opts.days,
            "totalDeletedFiles": per_root.iter().map(|r| r.deleted_files).sum::<usize>(),
            "totalDeletedBytes": per_root.iter().map(|r| r.deleted_bytes).sum::<u64>(),
            "totalDeletedEntries": per_root.iter().map(|r| r.deleted_entries).sum::<usize>(),
            "totalKeptFiles": per_root.iter().map(|r| r.kept_files).sum::<usize>(),
            "trimmedGuardLines": per_root.first().map(|r| r.trimmed_guard_lines).unwrap_or(0),
            "remainingGuardLines": per_root.first().map(|r| r.remaining_guard_lines).unwrap_or(0),
            "trimmedFrictionLines": per_root.first().map(|r| r.trimmed_friction_lines).unwrap_or(0),
            "remainingFrictionLines": per_root.first().map(|r| r.remaining_friction_lines).unwrap_or(0),
            "roots": roots_json,
        });
        println!("{}", serde_json::to_string_pretty(&summary).unwrap_or_default());
        return EXIT_OK;
    }

    let mode_label = if opts.check_only { "KIỂM TRA" } else { "ĐÃ DỌN" };
    println!("=== Dọn trạng thái & tài liệu quá {} ngày ({mode_label}) ===", opts.days);
    for r in &per_root {
        let mb = r.deleted_bytes as f64 / (1024.0 * 1024.0);
        println!(
            "- {}: xóa {} tệp ({mb:.2} MB, {} mục) | giữ {} tệp",
            r.root, r.deleted_files, r.deleted_entries, r.kept_files
        );
        if r.trimmed_guard_lines > 0 || r.trimmed_friction_lines > 0 {
            println!(
                "  log cắt >{} ngày: guard -{} dòng (còn {}), friction -{} dòng (còn {})",
                opts.days,
                r.trimmed_guard_lines,
                r.remaining_guard_lines,
                r.trimmed_friction_lines,
                r.remaining_friction_lines
            );
        }
    }
    let _ = EXIT_FAIL;
    EXIT_OK
}

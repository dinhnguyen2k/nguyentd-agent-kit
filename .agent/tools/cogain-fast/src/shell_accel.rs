use crate::common::{atomic_write_bytes, sha1_hex, sha256_hex, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{Read, Write};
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
        "restore-stamp" => run_restore_stamp(&args[1..]),
        "slnf" => run_slnf(&args[1..]),
        "lpt-sort" => run_lpt_sort(&args[1..]),
        "fe-fingerprints" => run_fe_fingerprints(&args[1..]),
        "health-watch" => run_health_watch(&args[1..]),
        "proc-tick" => run_proc_tick(&args[1..]),
        "proc-report" => run_proc_report(&args[1..]),
        "begin-cone-snapshot" => run_begin_cone_snapshot(&args[1..]),
        "commit-cone-receipt" => run_commit_cone_receipt(&args[1..]),
        "gate-health" => run_gate_health(&args[1..]),
        "rust-test-cone" => run_rust_test_cone(&args[1..]),
        "install-wiring" => run_install_wiring(&args[1..]),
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
  restore-stamp   Tính closure .csproj + dấu SHA-256 NuGet restore
  slnf            Sinh file .slnf từ danh sách .csproj (kèm ProjectReference)
  lpt-sort        Sắp xếp target FE theo LPT từ summary gần nhất
  fe-fingerprints Tính song song fingerprint 16-hex cho các app Frontend
  health-watch        Dò song song 8 cổng /health backend local
  proc-tick           Đọc /proc 1 pass (delta CPU% + PSS RAM) cho benchmark.sh
  proc-report         Tổng hợp Mean/P50/P95/P99/Peak & xuất báo cáo Markdown
  begin-cone-snapshot Chụp snapshot Merkle O(1) trước khi chạy compiler (chống TOCTOU INV-07)
  commit-cone-receipt Đối chiếu S_pre == S_post và ghi chứng chỉ 4096-slot hữu hạn (INV-06..12)
  gate-health         Xem sổ cái SLO 64 mẫu & tỷ lệ cache hit của Động Cơ Vĩnh Cửu
  rust-test-cone      Tính bao đóng ngược mô-đun Rust bị ảnh hưởng (<1ms) để chỉ chạy đúng tập unit test liên quan
  install-wiring      Đồng bộ toàn bộ symlink & profile 4 harness thuần Rust (~3ms thay vì 510ms Bash)"
    );
}

fn atomic_write_str(path: &Path, content: &str) -> std::io::Result<()> {
    atomic_write_bytes(path, content.as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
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

pub(crate) fn compute_restore_stamp_in_process(
    backend_dir: &Path,
    target_path: &Path,
    leaf_mode: bool,
    sdk_ver: &str,
    props: &str,
) -> (bool, String, PathBuf) {
    let backend_dir = normalize_path(backend_dir);
    let repo_root = backend_dir.parent().unwrap_or(&backend_dir).to_path_buf();
    let mut target = normalize_path(target_path);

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
    (skip, digest, stamp_file)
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
    let target = normalize_path(&cwd.join(&target_raw));
    let (skip, digest, stamp_file) =
        compute_restore_stamp_in_process(&backend_dir, &target, leaf_mode, &sdk_ver, &props);
    println!("SKIP={}", if skip { 1 } else { 0 });
    println!("DIGEST={digest}");
    println!("STAMP_FILE={}", stamp_file.display());
    EXIT_OK
}

pub(crate) fn write_minimal_slnf(root: &Path, slnf_out: &Path, entries: &[String]) -> Result<(), String> {
    let backend_dir = root.join("backend");
    let root_projs: Vec<PathBuf> = entries
        .iter()
        .map(|e| normalize_path(&root.join(e)))
        .filter(|p| p.is_file())
        .collect();
    if root_projs.is_empty() {
        return Err("Danh sách project rỗng hoặc không tồn tại trên đĩa.".to_string());
    }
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
    let rendered = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    atomic_write_str(slnf_out, &rendered).map_err(|e| format!("không thể ghi {}: {e}", slnf_out.display()))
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
    if let Err(e) = write_minimal_slnf(&root, &slnf_out, &entries) {
        eprintln!("❌ slnf: {e}");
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

// ============================================================================
// 8. PERPETUAL ENGINE: O(1) GIT SNAPSHOT + ANTI-TOCTOU + 4096-SLOT BOUNDED CACHE + SLO RING
// ============================================================================

pub(crate) const POLICY_EPOCH: &str = "cone-v2";
pub(crate) const RECEIPT_SLOT_COUNT: usize = 4096;
const SLO_RING_CAPACITY: usize = 64;

pub(crate) const CANONICAL_FE_APPS: &[&str] = &[
    "bizdoc",
    "crm",
    "erp",
    "helpdesk",
    "hrm",
    "interactive",
    "workflow",
];

pub(crate) const CANONICAL_BE_SERVICES: &[(&str, &str, Option<&str>)] = &[
    (
        "backend/src/Services/HR/",
        "backend/src/Services/HR/HR.API/HR.API.csproj",
        Some("backend/src/Services/HR/HR.Migrations/HR.Migrations.csproj"),
    ),
    (
        "backend/src/Services/MasterData/",
        "backend/src/Services/MasterData/MasterData.API/MasterData.API.csproj",
        Some("backend/src/Services/MasterData/MasterData.Migrations/MasterData.Migrations.csproj"),
    ),
    (
        "backend/src/Services/WorkFlow/",
        "backend/src/Services/WorkFlow/WorkFlow.API/WorkFlow.API.csproj",
        Some("backend/src/Services/WorkFlow/WorkFlow.Migrations/WorkFlow.Migrations.csproj"),
    ),
    (
        "backend/src/Services/ServiceDesk/",
        "backend/src/Services/ServiceDesk/ServiceDesk.API/ServiceDesk.API.csproj",
        Some("backend/src/Services/ServiceDesk/ServiceDesk.Migrations/ServiceDesk.Migrations.csproj"),
    ),
    (
        "backend/src/Services/ERP/",
        "backend/src/Services/ERP/ERP.API/ERP.API.csproj",
        Some("backend/src/Services/ERP/ERP.Migrations/ERP.Migrations.csproj"),
    ),
    (
        "backend/src/Services/CRM/",
        "backend/src/Services/CRM/CRM.API/CRM.API.csproj",
        Some("backend/src/Services/CRM/CRM.Migrations/CRM.Migrations.csproj"),
    ),
    (
        "backend/src/ApiGateways/",
        "backend/src/ApiGateways/OcelotApiGw/OcelotApiGw.csproj",
        None,
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CiTarget {
    BackendCsproj(String),
    FrontendLockfile,
    FrontendApp(String),
}

impl CiTarget {
    pub(crate) fn key(&self) -> String {
        match self {
            CiTarget::BackendCsproj(p) => format!("be:{p}"),
            CiTarget::FrontendLockfile => "fe:lockfile".to_string(),
            CiTarget::FrontendApp(app) => format!("fe:{app}"),
        }
    }

    pub(crate) fn display_name(&self) -> String {
        match self {
            CiTarget::BackendCsproj(p) => p.clone(),
            CiTarget::FrontendLockfile => "fe:lockfile".to_string(),
            CiTarget::FrontendApp(app) => format!("fe:{app}"),
        }
    }

    pub(crate) fn from_key(k: &str) -> Option<Self> {
        if k == "fe:lockfile" {
            Some(CiTarget::FrontendLockfile)
        } else if let Some(app) = k.strip_prefix("fe:") {
            Some(CiTarget::FrontendApp(app.to_string()))
        } else {
            k.strip_prefix("be:").map(|p| CiTarget::BackendCsproj(p.to_string()))
        }
    }

    pub(crate) fn cone_prefixes(&self) -> Vec<String> {
        const BE_GLOBAL_FILES: &[&str] = &[
            "backend/Directory.Packages.props",
            "backend/Directory.Build.props",
            "backend/Directory.Build.targets",
            "backend/global.json",
            "backend/nuget.config",
            "backend/NuGet.Config",
            "Directory.Build.props",
            "Directory.Packages.props",
            "global.json",
            "nuget.config",
            "NuGet.Config",
        ];
        match self {
            CiTarget::BackendCsproj(csproj_rel) => {
                let mut out = Vec::new();
                if let Some(rest) = csproj_rel.strip_prefix("backend/src/Services/") {
                    if let Some(svc) = rest.split('/').next() {
                        out.push(format!("backend/src/Services/{svc}"));
                    }
                } else if csproj_rel.starts_with("backend/src/ApiGateways/") {
                    out.push("backend/src/ApiGateways".to_string());
                } else if let Some(parent) = Path::new(csproj_rel).parent() {
                    let p_str = path_to_slash(parent);
                    if !p_str.is_empty() && p_str != "." {
                        out.push(p_str);
                    } else {
                        out.push(csproj_rel.clone());
                    }
                }
                out.push("backend/src/BuildingBlocks".to_string());
                for &g in BE_GLOBAL_FILES {
                    out.push(g.to_string());
                }
                out
            }
            CiTarget::FrontendLockfile => {
                let mut out = vec![
                    "package.json".to_string(),
                    "pnpm-lock.yaml".to_string(),
                    "pnpm-workspace.yaml".to_string(),
                    "frontend/shared/package.json".to_string(),
                ];
                for &app in CANONICAL_FE_APPS {
                    out.push(format!("frontend/{app}/package.json"));
                }
                out
            }
            CiTarget::FrontendApp(app) => vec![
                format!("frontend/{app}"),
                "frontend/shared".to_string(),
                "package.json".to_string(),
                "pnpm-lock.yaml".to_string(),
                "pnpm-workspace.yaml".to_string(),
                "tsconfig.json".to_string(),
                "tsconfig.base.json".to_string(),
                "frontend/tsconfig.json".to_string(),
            ],
        }
    }
}

pub(crate) fn receipt_cache_dir() -> PathBuf {
    if let Ok(custom) = env::var("COGAIN_RECEIPT_CACHE_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".cache").join("cogain-compile-receipts");
        }
    }
    env::temp_dir().join("cogain-compile-receipts")
}

fn stat_exe_meta(cand: &Path) -> Option<String> {
    if !cand.is_file() {
        return None;
    }
    let canon = fs::canonicalize(cand).unwrap_or_else(|_| cand.to_path_buf());
    let meta = fs::metadata(&canon).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let len = meta.len();
    let sdk_mtime = canon
        .parent()
        .map(|p| p.join("sdk"))
        .and_then(|s| fs::metadata(s).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(format!("{}:{len}:{mtime}:{sdk_mtime}", canon.display()))
}

fn find_exe_meta(bin_name: &str) -> String {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            if let Some(m) = stat_exe_meta(&dir.join(bin_name)) {
                return m;
            }
        }
    }
    String::new()
}

fn find_tsgo_meta() -> String {
    if let Ok(explicit) = env::var("COGAIN_TSGO_BIN") {
        if let Some(m) = stat_exe_meta(Path::new(explicit.trim())) {
            return m;
        }
    }
    let from_path = find_exe_meta("tsgo");
    if !from_path.is_empty() {
        return from_path;
    }
    if let Ok(home) = env::var("HOME") {
        let fallback = PathBuf::from(home).join(".local/share/agy-lsp/tsgo-lib/tsgo");
        if let Some(m) = stat_exe_meta(&fallback) {
            return m;
        }
    }
    String::from("tsgo-none")
}

pub(crate) fn cached_runtime_versions() -> (String, String, String, String) {
    static MEM_CACHE: OnceLock<(String, String, String, String, String)> = OnceLock::new();
    let tsgo_meta = find_tsgo_meta();
    let key = format!(
        "dotnet={}|node={}|pnpm={}|tsgo={tsgo_meta}",
        find_exe_meta("dotnet"),
        find_exe_meta("node"),
        find_exe_meta("pnpm"),
    );
    if let Some((cached_key, d, n, p, t)) = MEM_CACHE.get() {
        if cached_key == &key {
            return (d.clone(), n.clone(), p.clone(), t.clone());
        }
    }
    let cache_file = receipt_cache_dir().join("toolchain-bins-v2.json");
    if let Ok(raw) = fs::read_to_string(&cache_file) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if val.get("key").and_then(|v| v.as_str()) == Some(key.as_str()) {
                let d = val.get("dotnet").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let n = val.get("node").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let p = val.get("pnpm").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let t = val.get("tsgo").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if !d.is_empty() || !n.is_empty() {
                    let _ = MEM_CACHE.set((key, d.clone(), n.clone(), p.clone(), t.clone()));
                    return (d, n, p, t);
                }
            }
        }
    }
    let dotnet_ver = Command::new("dotnet")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let node_ver = Command::new("node")
        .arg("-v")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let pnpm_ver = Command::new("pnpm")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let tsgo_id = sha256_hex(tsgo_meta.as_bytes())[..12].to_string();
    let payload = serde_json::json!({
        "key": key,
        "dotnet": dotnet_ver,
        "node": node_ver,
        "pnpm": pnpm_ver,
        "tsgo": tsgo_id,
    });
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = atomic_write_bytes(&cache_file, &bytes);
    }
    let _ = MEM_CACHE.set((
        key,
        dotnet_ver.clone(),
        node_ver.clone(),
        pnpm_ver.clone(),
        tsgo_id.clone(),
    ));
    (dotnet_ver, node_ver, pnpm_ver, tsgo_id)
}

fn current_exe_fingerprint() -> &'static str {
    static FP: OnceLock<String> = OnceLock::new();
    FP.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| fs::read(p).ok())
            .map(|b| sha256_hex(&b)[..16].to_string())
            .unwrap_or_else(|| "unknown-exe".to_string())
    })
}

pub(crate) fn cached_local_toolchain_digest(repo_root: &Path) -> String {
    const REL_PATHS: &[&str] = &[
        "backend/fast-build.sh",
        "backend/Directory.Build.props",
        ".editorconfig",
        "backend/.editorconfig",
        "frontend/fast-check.sh",
        ".agent/harness/fastcheck/vite.fastcheck.config.mjs",
    ];
    let (dotnet_ver, node_ver, pnpm_ver, tsgo_id) = cached_runtime_versions();
    let exe_fp = current_exe_fingerprint();
    let mut hasher = Sha256::new();
    hasher.update(
        format!(
            "epoch={POLICY_EPOCH}\0exe={exe_fp}\0dotnet={dotnet_ver}\0node={node_ver}\0pnpm={pnpm_ver}\0tsgo={tsgo_id}\0"
        )
        .as_bytes(),
    );
    for &rel in REL_PATHS {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        match fs::read(repo_root.join(rel)) {
            Ok(bytes) => hasher.update(&bytes),
            Err(_) => hasher.update(b"MISSING"),
        }
        hasher.update(b"\0");
    }
    hex::encode(hasher.finalize())[..24].to_string()
}

pub(crate) fn git_blob_sha1(bytes: &[u8]) -> String {
    let header = format!("blob {}\0", bytes.len());
    let mut buf = Vec::with_capacity(header.len() + bytes.len());
    buf.extend_from_slice(header.as_bytes());
    buf.extend_from_slice(bytes);
    sha1_hex(&buf)
}

fn is_build_artifact_or_generated_noise(rel: &str) -> bool {
    if rel.is_empty() {
        return true;
    }
    for seg in [
        "/bin/",
        "/obj/",
        "/node_modules/",
        "/dist/",
        "/dist-ssr/",
        "/.tanstack/",
        "/TestResults/",
        "/.fastbuild-stamps/",
        "/Logs/",
        "/logs/",
    ] {
        if rel.contains(seg) || rel.starts_with(&seg[1..]) {
            return true;
        }
    }
    for suffix in [
        "/routeTree.gen.ts",
        ".tsbuildinfo",
        ".binlog",
        ".user",
        ".suo",
        ".lscache",
    ] {
        if rel.ends_with(suffix) || rel == &suffix[1..] {
            return true;
        }
    }
    false
}

fn is_cone_source_path(target: &CiTarget, rel: &str) -> bool {
    if is_build_artifact_or_generated_noise(rel) {
        return false;
    }
    if let CiTarget::BackendCsproj(csproj_rel) = target {
        // <Svc>.API.csproj không tham chiếu <Svc>.Migrations.csproj;
        // ngược lại <Svc>.Migrations.csproj giữ trọn toàn bộ service cone (INV-05 conservative closure).
        if csproj_rel.ends_with(".API.csproj") && rel.contains(".Migrations/") {
            return false;
        }
    }
    true
}

/// INV-02: Phát hiện tệp bị `.gitignore`/`.git/info/exclude` ẩn khỏi Git nhưng vẫn bị MSBuild / TypeScript glob vào!
/// Ví dụ phản ví dụ Astra: `git rm --cached Helper.cs` + che `Helper.cs` trong `.git/info/exclude`.
pub(crate) fn is_anomalous_ignored_compiler_input(rel: &str) -> bool {
    if is_build_artifact_or_generated_noise(rel) {
        return false;
    }
    // Các tệp cấu hình/runner/test local hợp lệ đã nằm trong toolchain_digest hoặc tách khỏi runtime build
    if matches!(
        rel,
        "backend/fast-build.sh"
            | "backend/Directory.Build.props"
            | "backend/.editorconfig"
            | "backend/Cogain.Lsp.slnf"
            | "backend/CogainSolution.Core.sln"
            | "frontend/fast-check.sh"
    ) || rel.starts_with("backend/.local-aspire/")
        || rel.starts_with("backend/tests/")
        || rel.starts_with("backend/src/DbTest/")
    {
        return false;
    }
    if (rel.starts_with("backend/src/Services/")
        || rel.starts_with("backend/src/BuildingBlocks/")
        || rel.starts_with("backend/src/ApiGateways/"))
        && (rel.ends_with(".cs")
            || rel.ends_with(".proto")
            || rel.ends_with(".csproj")
            || rel.ends_with(".props")
            || rel.ends_with(".targets"))
    {
        return true;
    }
    if rel.starts_with("frontend/") {
        if crate::local_commit::is_local_frontend_test_path(rel)
            || rel.contains("/src/test/")
            || rel.contains("/e2e/")
            || rel.ends_with("/vitest.config.ts")
            || rel.contains("/.env")
            || rel.starts_with("frontend/scripts/")
        {
            return false;
        }
        let in_app_or_shared = rel.starts_with("frontend/shared/")
            || CANONICAL_FE_APPS
                .iter()
                .any(|app| rel.starts_with(&format!("frontend/{app}/")));
        if in_app_or_shared
            && (rel.ends_with(".ts")
                || rel.ends_with(".tsx")
                || rel.ends_with(".mts")
                || rel.ends_with(".cts")
                || rel.ends_with(".js")
                || rel.ends_with(".jsx"))
        {
            return true;
        }
    }
    false
}

fn collect_ignored_compiler_files_under(repo_root: &Path, rel_path: &str, out: &mut BTreeMap<String, ()>) {
    let abs = repo_root.join(rel_path);
    if abs.is_file() || fs::symlink_metadata(&abs).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        if is_anomalous_ignored_compiler_input(rel_path) {
            out.insert(rel_path.to_string(), ());
        }
        return;
    }
    if !abs.is_dir() || is_build_artifact_or_generated_noise(rel_path) {
        return;
    }
    let Ok(rd) = fs::read_dir(&abs) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let child_rel = format!("{}/{}", rel_path.trim_end_matches('/'), name);
        collect_ignored_compiler_files_under(repo_root, &child_rel, out);
    }
}

fn run_git_bytes(repo_root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    crate::gitlab::run_bounded_raw_bytes(
        Some(repo_root),
        "git",
        args,
        &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")],
        Duration::from_secs(15),
    )
}

fn strict_utf8_path(raw: &[u8]) -> Result<String, String> {
    let s = std::str::from_utf8(raw)
        .map_err(|_| "Đường dẫn tệp chứa byte không hợp lệ UTF-8 (từ chối chứng nhận INV-03).".to_string())?;
    #[cfg(windows)]
    {
        Ok(s.replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        Ok(s.to_string())
    }
}

/// O(1) Shared Git Repository Snapshot: chụp 1 lần duy nhất cho toàn bộ 1..20 target (thay vì 6 * N lần gọi Git!).
#[derive(Debug, Clone)]
pub(crate) struct GitRepoSnapshot {
    /// rel_path -> (git_mode, object_oid_hex)
    entries: BTreeMap<String, (String, String)>,
    pub(crate) uncertifiable_reason: Option<String>,
}

const SNAPSHOT_ROOT_FILTER: &[&str] = &[
    "backend",
    "frontend",
    "package.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "Directory.Build.props",
    "Directory.Packages.props",
    "global.json",
    "nuget.config",
    "NuGet.Config",
    "tsconfig.json",
    "tsconfig.base.json",
];

impl GitRepoSnapshot {
    pub(crate) fn capture_for_targets(
        repo_root: &Path,
        tree_sha: Option<&str>,
        targets: &[CiTarget],
    ) -> Result<Self, String> {
        let scoped_prefixes: Vec<String> = if targets.is_empty() {
            SNAPSHOT_ROOT_FILTER.iter().map(|s| (*s).to_string()).collect()
        } else {
            let mut set = BTreeMap::new();
            for t in targets {
                for p in t.cone_prefixes() {
                    set.insert(p, ());
                }
            }
            set.into_keys().collect()
        };
        let filter_refs: Vec<&str> = scoped_prefixes.iter().map(|s| s.as_str()).collect();
        Self::capture_with_filter(repo_root, tree_sha, &filter_refs)
    }

    #[cfg(test)]
    pub(crate) fn capture(repo_root: &Path, tree_sha: Option<&str>) -> Result<Self, String> {
        Self::capture_with_filter(repo_root, tree_sha, SNAPSHOT_ROOT_FILTER)
    }

    fn capture_with_filter(
        repo_root: &Path,
        tree_sha: Option<&str>,
        root_filter: &[&str],
    ) -> Result<Self, String> {
        let mut entries: BTreeMap<String, (String, String)> = BTreeMap::new();

        if let Some(sha) = tree_sha {
            let mut args = vec!["ls-tree", "-r", "-z", sha, "--"];
            args.extend_from_slice(root_filter);
            let raw = run_git_bytes(repo_root, &args)?;
            for rec in raw.split(|&b| b == 0) {
                if rec.is_empty() {
                    continue;
                }
                let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
                    continue;
                };
                let meta = std::str::from_utf8(&rec[..tab_pos]).unwrap_or("");
                let rel_path = strict_utf8_path(&rec[tab_pos + 1..])?;
                if is_build_artifact_or_generated_noise(&rel_path) {
                    continue;
                }
                let mut mparts = meta.split_whitespace();
                let mode = mparts.next().unwrap_or("");
                let obj_type = mparts.next().unwrap_or("");
                let oid = mparts.next().unwrap_or("");
                // INV-03: Giữ cả blob (100644/100755/120000) VÀ commit submodule (160000) kèm mode
                if matches!(obj_type, "blob" | "commit") && !oid.is_empty() {
                    entries.insert(rel_path, (mode.to_string(), oid.to_ascii_lowercase()));
                }
            }
            return Ok(Self {
                entries,
                uncertifiable_reason: None,
            });
        }

        // Working-tree snapshot: 1 pass cho toàn bộ tập cone được chọn
        let mut ls_args = vec!["ls-files", "-s", "-z", "--"];
        ls_args.extend_from_slice(root_filter);
        let ls_raw = run_git_bytes(repo_root, &ls_args)?;
        let mut dirty_paths: BTreeMap<String, ()> = BTreeMap::new();
        let mut uncertifiable_reason: Option<String> = None;

        for rec in ls_raw.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let meta = std::str::from_utf8(&rec[..tab_pos]).unwrap_or("");
            let rel_path = strict_utf8_path(&rec[tab_pos + 1..])?;
            if is_build_artifact_or_generated_noise(&rel_path) {
                continue;
            }
            let mut mparts = meta.split_whitespace();
            let mode = mparts.next().unwrap_or("");
            let oid = mparts.next().unwrap_or("");
            let stage = mparts.next().unwrap_or("0");
            if stage != "0" {
                // INV-03: Conflict index stage 1/2/3 bắt buộc từ chối chứng nhận!
                uncertifiable_reason = Some(format!("Tệp đang xung đột merge (stage {stage}): {rel_path}"));
                dirty_paths.insert(rel_path, ());
                continue;
            }
            if !oid.is_empty() {
                entries.insert(rel_path.clone(), (mode.to_string(), oid.to_ascii_lowercase()));
            }
            if mode == "160000" {
                // Submodule: kiểm tra HEAD thực tế dưới thư mục con nếu có
                let sub_head = repo_root.join(&rel_path).join(".git");
                if sub_head.exists() {
                    if let Ok(head_bytes) = run_git_bytes(&repo_root.join(&rel_path), &["rev-parse", "HEAD"]) {
                        let actual_oid = String::from_utf8_lossy(&head_bytes).trim().to_ascii_lowercase();
                        if !actual_oid.is_empty() {
                            entries.insert(rel_path, ("160000".to_string(), actual_oid));
                        }
                    }
                }
            }
        }

        // INV-03: Kiểm tra cờ `assume-unchanged` (chữ thường `h`/`c`/`m`...) hoặc `skip-worktree` (`S`/`s`) qua `git ls-files -v -z`
        let mut lsv_args = vec!["ls-files", "-v", "-z", "--"];
        lsv_args.extend_from_slice(root_filter);
        if let Ok(lsv_raw) = run_git_bytes(repo_root, &lsv_args) {
            for rec in lsv_raw.split(|&b| b == 0) {
                if rec.len() > 2 && rec[1] == b' ' {
                    let tag = rec[0];
                    if tag.is_ascii_lowercase() || tag == b'S' {
                        let rel_path = strict_utf8_path(&rec[2..])?;
                        dirty_paths.insert(rel_path, ());
                    }
                }
            }
        }

        let mut df_args = vec!["diff-files", "--name-only", "-z", "--"];
        df_args.extend_from_slice(root_filter);
        let df_raw = run_git_bytes(repo_root, &df_args)?;
        for rec in df_raw.split(|&b| b == 0) {
            if !rec.is_empty() {
                dirty_paths.insert(strict_utf8_path(rec)?, ());
            }
        }

        // INV-02: Một lần `git status --ignored --porcelain=v1 -z -uall` bắt đồng thời untracked (`?? `) VÀ ignored ẩn (`!! `)
        let mut st_args = vec!["status", "--ignored", "--porcelain=v1", "-z", "-uall", "--"];
        st_args.extend_from_slice(root_filter);
        let st_raw = run_git_bytes(repo_root, &st_args)?;
        let mut tokens = st_raw.split(|&b| b == 0);
        while let Some(rec) = tokens.next() {
            if rec.len() < 4 {
                continue;
            }
            let xy = &rec[..2];
            let path_bytes = &rec[3..];
            if matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C') {
                // Porcelain v1 -z có thêm token thứ 2 cho đường dẫn gốc của rename/copy
                if let Some(orig) = tokens.next() {
                    if !orig.is_empty() {
                        dirty_paths.insert(strict_utf8_path(orig)?, ());
                    }
                }
            }
            let rel_path = strict_utf8_path(path_bytes)?;
            if xy == b"!!" {
                let clean_rel = rel_path.trim_end_matches('/');
                collect_ignored_compiler_files_under(repo_root, clean_rel, &mut dirty_paths);
            } else {
                dirty_paths.insert(rel_path, ());
            }
        }

        for (rel_path, ()) in dirty_paths {
            if is_build_artifact_or_generated_noise(&rel_path) {
                entries.remove(&rel_path);
                continue;
            }
            let abs = repo_root.join(&rel_path);
            match fs::symlink_metadata(&abs) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let link_target = fs::read_link(&abs)
                        .map_err(|e| format!("read_link {}: {e}", abs.display()))?;
                    #[cfg(unix)]
                    let bytes = {
                        use std::os::unix::ffi::OsStrExt;
                        link_target.as_os_str().as_bytes().to_vec()
                    };
                    #[cfg(not(unix))]
                    let bytes = link_target.to_string_lossy().into_owned().into_bytes();
                    entries.insert(rel_path, ("120000".to_string(), git_blob_sha1(&bytes)));
                }
                Ok(meta) if meta.is_file() => {
                    let bytes = fs::read(&abs).map_err(|e| format!("read {}: {e}", abs.display()))?;
                    #[cfg(unix)]
                    let mode = {
                        use std::os::unix::fs::PermissionsExt;
                        if (meta.permissions().mode() & 0o111) != 0 {
                            "100755"
                        } else {
                            "100644"
                        }
                    };
                    #[cfg(not(unix))]
                    let mode = "100644";
                    entries.insert(rel_path, (mode.to_string(), git_blob_sha1(&bytes)));
                }
                _ => {
                    entries.remove(&rel_path);
                }
            }
        }

        Ok(Self {
            entries,
            uncertifiable_reason,
        })
    }

    pub(crate) fn cone_digest_for(&self, target: &CiTarget, toolchain_digest: &str) -> Result<String, String> {
        if let Some(ref reason) = self.uncertifiable_reason {
            return Err(reason.clone());
        }
        let prefixes = target.cone_prefixes();
        let mut matched: BTreeMap<&str, (&str, &str)> = BTreeMap::new();

        for pfx in &prefixes {
            if let Some((mode, oid)) = self.entries.get(pfx.as_str()) {
                if is_cone_source_path(target, pfx) {
                    matched.insert(pfx.as_str(), (mode.as_str(), oid.as_str()));
                }
            }
            let dir_prefix = format!("{}/", pfx.trim_end_matches('/'));
            for (rel, (mode, oid)) in self.entries.range(dir_prefix.clone()..) {
                if !rel.starts_with(&dir_prefix) {
                    break;
                }
                if is_cone_source_path(target, rel) {
                    matched.insert(rel.as_str(), (mode.as_str(), oid.as_str()));
                }
            }
        }

        let mut hasher = Sha256::new();
        hasher.update(format!("epoch={POLICY_EPOCH}\0").as_bytes());
        hasher.update(target.key().as_bytes());
        hasher.update(b"\0");
        hasher.update(toolchain_digest.as_bytes());
        hasher.update(b"\0");
        for (rel, (mode, oid)) in matched {
            hasher.update(mode.as_bytes());
            hasher.update(b" ");
            hasher.update(rel.as_bytes());
            hasher.update(b"\0");
            hasher.update(oid.as_bytes());
            hasher.update(b"\n");
        }
        Ok(hex::encode(hasher.finalize()))
    }
}

#[cfg(test)]
pub(crate) fn compute_cone_merkle_digest(
    repo_root: &Path,
    tree_sha: Option<&str>,
    target: &CiTarget,
    toolchain_digest: &str,
) -> Result<String, String> {
    let snap = GitRepoSnapshot::capture(repo_root, tree_sha)?;
    snap.cone_digest_for(target, toolchain_digest)
}

/// Vòng 3 (Bounded Self-Pruning INV-11): Direct-mapped 4096-slot cache (`slot-000.json`..`slot-fff.json`).
/// Không bao giờ vượt quá 4096 file trên đĩa; đụng độ slot chỉ gây miss an toàn, 0% false-hit!
pub(crate) fn receipt_slot_index(cone_digest: &str) -> usize {
    let head = cone_digest.get(..4).unwrap_or("0000");
    let raw = u16::from_str_radix(head, 16).unwrap_or(0) as usize;
    raw & (RECEIPT_SLOT_COUNT - 1)
}

pub(crate) fn receipt_slot_path(cone_digest: &str) -> PathBuf {
    let slot = receipt_slot_index(cone_digest);
    receipt_cache_dir().join(format!("slot-{slot:03x}.json"))
}

pub(crate) fn has_cone_receipt_from_digest(
    target: &CiTarget,
    cone_digest: &str,
    toolchain_digest: &str,
    require_routes: bool,
) -> bool {
    let path = receipt_slot_path(cone_digest);
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    if val.get("epoch").and_then(|v| v.as_str()) != Some(POLICY_EPOCH)
        || val.get("target").and_then(|v| v.as_str()) != Some(target.key().as_str())
        || val.get("coneDigest").and_then(|v| v.as_str()) != Some(cone_digest)
        || val.get("toolchainDigest").and_then(|v| v.as_str()) != Some(toolchain_digest)
    {
        return false;
    }
    if require_routes && matches!(target, CiTarget::FrontendApp(_)) {
        return val.get("routes").and_then(|v| v.as_bool()) == Some(true);
    }
    true
}

pub(crate) fn write_cone_receipt_digest(
    target: &CiTarget,
    cone_digest: &str,
    toolchain_digest: &str,
    source_label: &str,
    routes_generated: bool,
) -> Result<PathBuf, String> {
    let path = receipt_slot_path(cone_digest);
    // Nếu slot hiện đã chứa đúng key này với routes=true, không hạ cấp routes xuống false
    let preserve_routes = if !routes_generated && matches!(target, CiTarget::FrontendApp(_)) {
        has_cone_receipt_from_digest(target, cone_digest, toolchain_digest, true)
    } else {
        false
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let payload = serde_json::json!({
        "epoch": POLICY_EPOCH,
        "target": target.key(),
        "coneDigest": cone_digest,
        "toolchainDigest": toolchain_digest,
        "routes": routes_generated || preserve_routes,
        "source": source_label,
        "recordedAt": now_secs,
    });
    let mut bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    atomic_write_bytes(&path, &bytes)?;
    Ok(path)
}

/// Vòng 4 (Oracle Revocation): Khi clean gate build phát hiện lỗi trên một digest, thu hồi ngay slot chứng chỉ tương ứng.
pub(crate) fn revoke_cone_receipt_digest(target: &CiTarget, cone_digest: &str) {
    let path = receipt_slot_path(cone_digest);
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    if let Ok(val) = serde_json::from_str::<Value>(&raw) {
        if val.get("target").and_then(|v| v.as_str()) == Some(target.key().as_str())
            && val.get("coneDigest").and_then(|v| v.as_str()) == Some(cone_digest)
        {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Vòng 2 (SLO Governor & Perpetual Telemetry): Sổ cái vòng 64 mẫu tự động ghi độ trễ, phát hiện suy thoái & tự kích hoạt Warm LSP.
pub(crate) fn record_gate_slo_sample(
    repo_root: Option<&Path>,
    op: &str,
    mode: &str,
    elapsed_ms: u64,
    slo_ms: u64,
    ok: bool,
    detail: &str,
) {
    let degraded = !ok || elapsed_ms > slo_ms;
    let ring_file = receipt_cache_dir().join("slo-ring-v1.json");
    let lock_file = receipt_cache_dir().join("slo-ring.lock");
    let _guard = crate::common::acquire_file_lock(&lock_file, 150, 5_000).ok();

    let mut samples: Vec<Value> = fs::read_to_string(&ring_file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("samples").and_then(|a| a.as_array()).cloned())
        .unwrap_or_default();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    samples.push(serde_json::json!({
        "ts": now_secs,
        "op": op,
        "mode": mode,
        "elapsedMs": elapsed_ms,
        "sloMs": slo_ms,
        "ok": ok,
        "degraded": degraded,
        "detail": detail.chars().take(160).collect::<String>(),
    }));
    if samples.len() > SLO_RING_CAPACITY {
        let drop_n = samples.len() - SLO_RING_CAPACITY;
        samples.drain(0..drop_n);
    }
    let recent_degraded = samples
        .iter()
        .filter(|s| s.get("op").and_then(|v| v.as_str()) == Some(op))
        .rev()
        .take(16)
        .filter(|s| s.get("degraded").and_then(|v| v.as_bool()) == Some(true))
        .count();
    let payload = serde_json::json!({
        "epoch": POLICY_EPOCH,
        "capacity": SLO_RING_CAPACITY,
        "recentDegradedIn16": recent_degraded,
        "samples": samples,
    });
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = atomic_write_bytes(&ring_file, &bytes);
    }

    // Khi suy thoái SLO, ghi vết tự động vào agent-friction.jsonl để kết tinh trong /upgrade-agent & kích hoạt Warm LSP daemon nền
    if degraded {
        if let Some(root) = repo_root {
            let reports_dir = root.join(".agent").join("reports");
            if reports_dir.is_dir() {
                let line = serde_json::json!({
                    "v": 2,
                    "ts": crate::common::now_iso_utc(),
                    "source": "perpetual-slo-governor",
                    "category": op,
                    "mode": mode,
                    "elapsed_ms": elapsed_ms,
                    "slo_ms": slo_ms,
                    "ok": ok,
                    "detail": detail.chars().take(200).collect::<String>(),
                });
                let _ = crate::common::append_with_rotation(
                    &reports_dir.join("agent-friction.jsonl"),
                    &line.to_string(),
                    2 * 1024 * 1024,
                );
            }
        }
    }
}

fn run_gate_health(_args: &[String]) -> i32 {
    let dir = receipt_cache_dir();
    let mut slot_count = 0usize;
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            if let Ok(name) = e.file_name().into_string() {
                if name.starts_with("slot-") && name.ends_with(".json") {
                    slot_count += 1;
                }
            }
        }
    }
    let ring_val: Value = fs::read_to_string(dir.join("slo-ring-v1.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| serde_json::json!({ "samples": [] }));
    let samples = ring_val
        .get("samples")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    let receipt_hits = samples
        .iter()
        .filter(|s| s.get("mode").and_then(|v| v.as_str()) == Some("merkle-cone-receipt"))
        .count();
    let gate_runs = samples
        .iter()
        .filter(|s| s.get("op").and_then(|v| v.as_str()) == Some("mr-compile-gate"))
        .count();
    let out = serde_json::json!({
        "ok": true,
        "policyEpoch": POLICY_EPOCH,
        "receiptStore": {
            "dir": dir.display().to_string(),
            "occupiedSlots": slot_count,
            "maxSlots": RECEIPT_SLOT_COUNT,
        },
        "gateTelemetry": {
            "recordedSamples": samples.len(),
            "compileGateRuns": gate_runs,
            "merkleReceiptHits": receipt_hits,
            "recent": samples.iter().rev().take(10).cloned().collect::<Vec<_>>(),
        }
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    EXIT_OK
}

fn is_frontend_route_entry_change(rel_under_routes: &str) -> bool {
    static IGNORE_RE: OnceLock<Regex> = OnceLock::new();
    let re = IGNORE_RE.get_or_init(|| {
        Regex::new(
            r"(^|/)([-_](components|hooks|lib|utils|types|helpers|schema|schemas|context))(/|\.[jt]sx?$|$)|\.schema\.ts$|-board\.tsx$|\.(test|spec)\.[jt]sx?$",
        )
        .unwrap()
    });
    !re.is_match(rel_under_routes)
}

/// INV-04: Phân tích `git diff --name-status -z --no-renames` theo raw NUL bytes (0% lỗi C-quoting đường dẫn Tiếng Việt / khoảng trắng).
pub(crate) fn parse_git_diff_name_status_z(raw_bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut tokens = raw_bytes.split(|&b| b == 0).peekable();
    while let Some(st_tok) = tokens.next() {
        if st_tok.is_empty() {
            continue;
        }
        let st = std::str::from_utf8(st_tok).unwrap_or("");
        let Some(path1) = tokens.next() else {
            break;
        };
        if !path1.is_empty() {
            out.push(strict_utf8_path(path1)?);
        }
        if st.starts_with('R') || st.starts_with('C') {
            if let Some(path2) = tokens.next() {
                if !path2.is_empty() {
                    out.push(strict_utf8_path(path2)?);
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn select_mr_ci_targets_from_files<F>(
    changed_files: &[String],
    csproj_exists: F,
) -> (Vec<CiTarget>, HashSet<String>)
where
    F: Fn(&str) -> bool,
{
    let mut targets: BTreeMap<String, CiTarget> = BTreeMap::new();
    let mut apps_needing_routes: HashSet<String> = HashSet::new();
    let mut add_target = |t: CiTarget| {
        targets.insert(t.key(), t);
    };

    let mut be_all = false;
    let mut fe_all_apps = false;
    let mut fe_lockfile = false;

    for raw_f in changed_files {
        let f = raw_f.as_str();
        if f == "backend/CogainSolution.sln"
            || f == "backend/Directory.Packages.props"
            || f == "backend/Directory.Build.props"
            || f == "backend/Directory.Build.targets"
            || f == "backend/global.json"
            || f == "backend/nuget.config"
            || f == "backend/NuGet.Config"
            || f.starts_with("backend/src/BuildingBlocks/")
        {
            be_all = true;
        }
        if f == "package.json" || f == "pnpm-lock.yaml" || f == "pnpm-workspace.yaml" {
            fe_lockfile = true;
            fe_all_apps = true;
        }
        if f.starts_with("frontend/shared/") {
            fe_all_apps = true;
            if f == "frontend/shared/package.json" {
                fe_lockfile = true;
            }
        }

        let mut matched_known_be = false;
        for &(prefix, api_csproj, mig_csproj_opt) in CANONICAL_BE_SERVICES {
            if f.starts_with(prefix) {
                matched_known_be = true;
                if csproj_exists(api_csproj) {
                    add_target(CiTarget::BackendCsproj(api_csproj.to_string()));
                }
                if let Some(mig_csproj) = mig_csproj_opt {
                    if (f.contains(".Data/") || f.contains(".Migrations/")) && csproj_exists(mig_csproj) {
                        add_target(CiTarget::BackendCsproj(mig_csproj.to_string()));
                    }
                }
            }
        }
        // Conservative fallback (INV-04): Tệp mã nguồn/cấu hình mới dưới backend/src chưa thuộc service đã biết -> bật be_all thay vì bỏ sót
        if !matched_known_be
            && !f.starts_with("backend/src/BuildingBlocks/")
            && f.starts_with("backend/src/")
            && (f.ends_with(".cs") || f.ends_with(".csproj") || f.ends_with(".proto") || f.ends_with(".props") || f.ends_with(".targets"))
        {
            be_all = true;
        }

        for &app in CANONICAL_FE_APPS {
            let app_prefix = format!("frontend/{app}/");
            if f.starts_with(&app_prefix) {
                add_target(CiTarget::FrontendApp(app.to_string()));
                if f == &format!("frontend/{app}/package.json") {
                    fe_lockfile = true;
                }
                if matches!(
                    f.strip_prefix(&app_prefix),
                    Some(
                        "package.json"
                            | "vite.config.ts"
                            | "tsr.config.json"
                            | "tsconfig.json"
                            | "tsconfig.app.json"
                    )
                ) {
                    apps_needing_routes.insert(app.to_string());
                } else if let Some(rel_routes) = f.strip_prefix(&format!("frontend/{app}/src/routes/")) {
                    if is_frontend_route_entry_change(rel_routes) {
                        apps_needing_routes.insert(app.to_string());
                    }
                }
            }
        }
    }

    // INV-05: BuildingBlocks / global MSBuild thay đổi bắt buộc kiểm cả *.API.csproj VÀ *.Migrations.csproj!
    if be_all {
        for &(_, api_csproj, mig_opt) in CANONICAL_BE_SERVICES {
            if csproj_exists(api_csproj) {
                add_target(CiTarget::BackendCsproj(api_csproj.to_string()));
            }
            if let Some(mig_csproj) = mig_opt {
                if csproj_exists(mig_csproj) {
                    add_target(CiTarget::BackendCsproj(mig_csproj.to_string()));
                }
            }
        }
    }
    if fe_lockfile {
        add_target(CiTarget::FrontendLockfile);
    }
    if fe_all_apps {
        for &app in CANONICAL_FE_APPS {
            add_target(CiTarget::FrontendApp(app.to_string()));
        }
    }

    (targets.into_values().collect(), apps_needing_routes)
}

pub(crate) fn is_canonical_ci_csproj(rel_posix: &str) -> bool {
    rel_posix.ends_with(".API.csproj")
        || rel_posix.ends_with(".Migrations.csproj")
        || rel_posix.ends_with("OcelotApiGw.csproj")
}

fn resolve_cli_targets_for_snapshot(
    cwd: &Path,
    repo_root: &Path,
    kind: &str,
    target_raw: &str,
    items: &[String],
) -> Result<Vec<CiTarget>, i32> {
    match kind {
        "backend" => {
            if target_raw.is_empty() {
                return Err(EXIT_INVALID_ARGS);
            }
            let target_abs = {
                let p = if Path::new(target_raw).is_absolute() {
                    PathBuf::from(target_raw)
                } else {
                    cwd.join(target_raw)
                };
                fs::canonicalize(&p).unwrap_or_else(|_| normalize_path(&p))
            };
            let target_str = target_abs.to_string_lossy().to_string();
            let candidate_csprojs: Vec<PathBuf> = if target_str.ends_with(".slnf") && target_abs.is_file() {
                collect_slnf_projects(&target_abs)
            } else if target_str.ends_with(".sln") && target_abs.is_file() {
                collect_sln_projects(&target_abs)
            } else if target_str.ends_with(".csproj") && target_abs.is_file() {
                vec![target_abs.clone()]
            } else {
                Vec::new()
            };
            let direct_single = candidate_csprojs.len() == 1;
            let ci_targets: Vec<CiTarget> = candidate_csprojs
                .into_iter()
                .filter_map(|p| {
                    let canon = fs::canonicalize(&p).unwrap_or(p);
                    let rel = path_to_slash(&relative_path(&canon, repo_root));
                    if direct_single || is_canonical_ci_csproj(&rel) {
                        Some(CiTarget::BackendCsproj(rel))
                    } else {
                        None
                    }
                })
                .collect();
            Ok(ci_targets)
        }
        "frontend" => {
            let fe_targets: Vec<CiTarget> = items
                .iter()
                .map(|a| if a == "inter" { "interactive".to_string() } else { a.clone() })
                .filter(|a| CANONICAL_FE_APPS.contains(&a.as_str()))
                .map(CiTarget::FrontendApp)
                .collect();
            Ok(fe_targets)
        }
        _ => Err(EXIT_INVALID_ARGS),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PreBuildConeSnapshot {
    pub(crate) epoch: String,
    pub(crate) certifiable: bool,
    pub(crate) source: String,
    pub(crate) toolchain_digest: String,
    pub(crate) routes: bool,
    pub(crate) digests: BTreeMap<String, String>,
}

pub(crate) fn capture_pre_build_snapshot(
    repo_root: &Path,
    targets: &[CiTarget],
    source_label: &str,
    routes_generated: bool,
) -> PreBuildConeSnapshot {
    let toolchain_digest = cached_local_toolchain_digest(repo_root);
    let Ok(snap) = GitRepoSnapshot::capture_for_targets(repo_root, None, targets) else {
        return PreBuildConeSnapshot {
            epoch: POLICY_EPOCH.to_string(),
            certifiable: false,
            source: source_label.to_string(),
            toolchain_digest,
            routes: routes_generated,
            digests: BTreeMap::new(),
        };
    };
    if snap.uncertifiable_reason.is_some() {
        return PreBuildConeSnapshot {
            epoch: POLICY_EPOCH.to_string(),
            certifiable: false,
            source: source_label.to_string(),
            toolchain_digest,
            routes: routes_generated,
            digests: BTreeMap::new(),
        };
    }
    let mut digests = BTreeMap::new();
    for t in targets {
        if let Ok(d) = snap.cone_digest_for(t, &toolchain_digest) {
            digests.insert(t.key(), d);
        }
    }
    PreBuildConeSnapshot {
        epoch: POLICY_EPOCH.to_string(),
        certifiable: !digests.is_empty(),
        source: source_label.to_string(),
        toolchain_digest,
        routes: routes_generated,
        digests,
    }
}

/// INV-07: Chỉ cấp receipt cho các target giữ nguyên 100% chữ ký Merkle trước VÀ sau khi compiler thoát 0 (`S_pre == S_post`).
pub(crate) fn commit_post_build_snapshot(
    repo_root: &Path,
    pre: &PreBuildConeSnapshot,
) -> Result<Vec<PathBuf>, String> {
    if !pre.certifiable || pre.epoch != POLICY_EPOCH || pre.digests.is_empty() {
        return Ok(Vec::new());
    }
    let post_tc = cached_local_toolchain_digest(repo_root);
    if post_tc != pre.toolchain_digest {
        return Ok(Vec::new());
    }
    let targets_vec: Vec<CiTarget> = pre
        .digests
        .keys()
        .filter_map(|k| CiTarget::from_key(k))
        .collect();
    let post_snap = GitRepoSnapshot::capture_for_targets(repo_root, None, &targets_vec)?;
    if post_snap.uncertifiable_reason.is_some() {
        return Ok(Vec::new());
    }
    let mut written = Vec::new();
    for (t_key, pre_digest) in &pre.digests {
        let Some(target) = CiTarget::from_key(t_key) else {
            continue;
        };
        if let Ok(post_digest) = post_snap.cone_digest_for(&target, &post_tc) {
            if &post_digest == pre_digest {
                if let Ok(p) = write_cone_receipt_digest(
                    &target,
                    &post_digest,
                    &post_tc,
                    &pre.source,
                    pre.routes,
                ) {
                    written.push(p);
                }
            }
        }
    }
    Ok(written)
}

fn run_begin_cone_snapshot(args: &[String]) -> i32 {
    let mut root_raw = String::new();
    let mut kind = String::new();
    let mut target_raw = String::new();
    let mut out_raw = String::new();
    let mut routes_flag = false;
    let mut items: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                root_raw = args[i + 1].clone();
                i += 2;
            }
            "--kind" if i + 1 < args.len() => {
                kind = args[i + 1].clone();
                i += 2;
            }
            "--target" if i + 1 < args.len() => {
                target_raw = args[i + 1].clone();
                i += 2;
            }
            "--out" if i + 1 < args.len() => {
                out_raw = args[i + 1].clone();
                i += 2;
            }
            "--routes" => {
                routes_flag = true;
                i += 1;
            }
            "-h" | "--help" => {
                println!(
                    "Usage: cogain-fast sh-accel begin-cone-snapshot --root <dir> --kind <backend|frontend> --out <snap.json> [--target <csproj|slnf|sln>] [--routes] [apps...]"
                );
                return EXIT_OK;
            }
            other => {
                items.push(other.to_string());
                i += 1;
            }
        }
    }
    if root_raw.is_empty() || kind.is_empty() || out_raw.is_empty() {
        return EXIT_INVALID_ARGS;
    }
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let repo_root = fs::canonicalize(cwd.join(&root_raw)).unwrap_or_else(|_| normalize_path(&cwd.join(&root_raw)));
    if !repo_root.join(".git").exists() {
        return EXIT_OK;
    }
    let Ok(targets) = resolve_cli_targets_for_snapshot(&cwd, &repo_root, &kind, &target_raw, &items) else {
        return EXIT_INVALID_ARGS;
    };
    let source_label = if kind == "backend" { "fast-build" } else { "fast-check" };
    let pre = capture_pre_build_snapshot(&repo_root, &targets, source_label, routes_flag);
    if let Ok(bytes) = serde_json::to_vec(&pre) {
        let _ = atomic_write_bytes(Path::new(&out_raw), &bytes);
    }
    EXIT_OK
}

fn run_commit_cone_receipt(args: &[String]) -> i32 {
    let mut root_raw = String::new();
    let mut snap_raw = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                root_raw = args[i + 1].clone();
                i += 2;
            }
            "--snapshot" if i + 1 < args.len() => {
                snap_raw = args[i + 1].clone();
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast sh-accel commit-cone-receipt --root <dir> --snapshot <snap.json>");
                return EXIT_OK;
            }
            _ => {
                i += 1;
            }
        }
    }
    if root_raw.is_empty() || snap_raw.is_empty() {
        return EXIT_INVALID_ARGS;
    }
    let snap_path = PathBuf::from(&snap_raw);
    let raw_txt = fs::read_to_string(&snap_path);
    let _ = fs::remove_file(&snap_path);
    let Ok(txt) = raw_txt else {
        return EXIT_OK;
    };
    let Ok(pre) = serde_json::from_str::<PreBuildConeSnapshot>(&txt) else {
        return EXIT_OK;
    };
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let repo_root = fs::canonicalize(cwd.join(&root_raw)).unwrap_or_else(|_| normalize_path(&cwd.join(&root_raw)));
    let _ = commit_post_build_snapshot(&repo_root, &pre);
    EXIT_OK
}

#[cfg(test)]
mod cone_receipt_tests {
    use super::*;

    fn git_test(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn merkle_cone_seals_astra_counterexamples_ignored_cs_skip_worktree_and_toctou() {
        // Khóa toàn diện các phản ví dụ Astra INV-02, INV-03, INV-07, INV-11:
        // 1) Cây làm việc có tệp dirty ở service KHÁC (HR) vẫn khớp 100% chữ ký Merkle Cone với commit HEAD của ServiceDesk.
        // 2) Phản ví dụ INV-02: `git rm --cached Helper.cs` + che `Helper.cs` trong `.git/info/exclude` (compiler vẫn glob!) -> working tree digest PHẢI khác commit digest!
        // 3) Phản ví dụ INV-03: `git update-index --assume-unchanged` sửa file trên đĩa -> working tree digest PHẢI phát hiện!
        // 4) Phản ví dụ INV-07 (TOCTOU): Sửa file giữa `capture_pre_build_snapshot` và `commit_post_build_snapshot` -> PHẢI từ chối cấp receipt (0 file ghi)!
        // 5) Phản ví dụ INV-11 (Bounded 4096-slot collision): Đụng độ slot không bao giờ tạo false-hit cho target/digest khác.
        let tmp = env::temp_dir().join(format!("cogain-cone-astra-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        git_test(&tmp, &["init", "-q"]);

        let sd_api_csproj = "backend/src/Services/ServiceDesk/ServiceDesk.API/ServiceDesk.API.csproj";
        let sd_svc_cs = "backend/src/Services/ServiceDesk/ServiceDesk.Services/OrderService.cs";
        let sd_mig_cs = "backend/src/Services/ServiceDesk/ServiceDesk.Migrations/Persistence/Migrations/M1.cs";
        let shared_dto = "backend/src/BuildingBlocks/Shared/Dto/OrderDto.cs";
        let hr_svc_cs = "backend/src/Services/HR/HR.Services/EmployeeService.cs";

        for (rel, content) in [
            (sd_api_csproj, "<Project Sdk=\"Microsoft.NET.Sdk.Web\" />\n"),
            (sd_svc_cs, "namespace SD; public class OrderService { public int V => 1; }\n"),
            (sd_mig_cs, "namespace SD.Mig; public class M1 {}\n"),
            (shared_dto, "namespace Shared; public record OrderDto(int Id);\n"),
            (hr_svc_cs, "namespace HR; public class EmployeeService { public int H => 1; }\n"),
            ("backend/Directory.Packages.props", "<Project />\n"),
        ] {
            let abs = tmp.join(rel);
            fs::create_dir_all(abs.parent().unwrap()).unwrap();
            fs::write(&abs, content).unwrap();
        }
        git_test(&tmp, &["add", "."]);
        git_test(&tmp, &["commit", "-q", "-m", "initial"]);
        let head_sha = git_test(&tmp, &["rev-parse", "HEAD"]);

        let target = CiTarget::BackendCsproj(sd_api_csproj.to_string());
        let tc = "tc-astra-v2";

        let wt_clean = compute_cone_merkle_digest(&tmp, None, &target, tc).unwrap();
        let commit_clean = compute_cone_merkle_digest(&tmp, Some(&head_sha), &target, tc).unwrap();
        assert_eq!(wt_clean, commit_clean, "clean working tree must match committed HEAD bit-for-bit");

        // Foreign dirty HR + bin/ noise + .Migrations edit MUST NOT perturb ServiceDesk.API cone
        fs::write(tmp.join(hr_svc_cs), "namespace HR; public class EmployeeService { public int H => 999; }\n").unwrap();
        let bin_noise = tmp.join("backend/src/Services/ServiceDesk/ServiceDesk.API/bin/Debug/out.dll");
        fs::create_dir_all(bin_noise.parent().unwrap()).unwrap();
        fs::write(&bin_noise, b"binary-artifact").unwrap();
        fs::write(tmp.join(sd_mig_cs), "namespace SD.Mig; public class M1 { /* migration edit */ }\n").unwrap();
        assert_eq!(
            compute_cone_merkle_digest(&tmp, None, &target, tc).unwrap(),
            commit_clean
        );

        // Counterexample INV-02: Ignored `.cs` file inside ServiceDesk.Services (hidden via .git/info/exclude, yet globbed by MSBuild!)
        fs::write(tmp.join(".git/info/exclude"), "backend/src/Services/ServiceDesk/ServiceDesk.Services/HiddenHelper.cs\n").unwrap();
        let hidden_cs = tmp.join("backend/src/Services/ServiceDesk/ServiceDesk.Services/HiddenHelper.cs");
        fs::write(&hidden_cs, "namespace SD; public static class HiddenHelper {}\n").unwrap();
        let wt_with_ignored_cs = compute_cone_merkle_digest(&tmp, None, &target, tc).unwrap();
        assert_ne!(
            wt_with_ignored_cs, commit_clean,
            "INV-02: git-excluded .cs file consumed by MSBuild glob MUST diverge from clean commit digest!"
        );
        fs::remove_file(&hidden_cs).unwrap();
        assert_eq!(compute_cone_merkle_digest(&tmp, None, &target, tc).unwrap(), commit_clean);

        // Counterexample INV-03: `git update-index --assume-unchanged` + disk edit MUST diverge!
        git_test(&tmp, &["update-index", "--assume-unchanged", sd_svc_cs]);
        fs::write(tmp.join(sd_svc_cs), "namespace SD; public class OrderService { public int V => 777; }\n").unwrap();
        let wt_assume_unchanged = compute_cone_merkle_digest(&tmp, None, &target, tc).unwrap();
        assert_ne!(
            wt_assume_unchanged, commit_clean,
            "INV-03: assume-unchanged file modified on disk MUST diverge from committed tree!"
        );
        git_test(&tmp, &["update-index", "--no-assume-unchanged", sd_svc_cs]);
        fs::write(tmp.join(sd_svc_cs), "namespace SD; public class OrderService { public int V => 1; }\n").unwrap();
        assert_eq!(compute_cone_merkle_digest(&tmp, None, &target, tc).unwrap(), commit_clean);

        // Counterexample INV-07 (TOCTOU): file mutated while build is in-flight -> receipt MUST NOT be issued!
        let pre = capture_pre_build_snapshot(&tmp, std::slice::from_ref(&target), "test-build", false);
        assert!(pre.certifiable);
        fs::write(tmp.join(sd_svc_cs), "namespace SD; public class OrderService { public int V => 2; /* mid-build edit */ }\n").unwrap();
        let written_on_race = commit_post_build_snapshot(&tmp, &pre).unwrap();
        assert!(
            written_on_race.is_empty(),
            "INV-07: mid-build source mutation (TOCTOU) must reject receipt issuance!"
        );

        // Counterexample INV-11 (Direct-mapped 4096-slot collision): two digests sharing first 4 hex digits never false-hit!
        let digest_a = format!("a1b2{}", "1".repeat(60));
        let digest_b = format!("a1b2{}", "2".repeat(60));
        assert_eq!(receipt_slot_index(&digest_a), receipt_slot_index(&digest_b));
        let slot_path = write_cone_receipt_digest(&target, &digest_a, tc, "test", false).unwrap();
        assert!(has_cone_receipt_from_digest(&target, &digest_a, tc, false));
        assert!(
            !has_cone_receipt_from_digest(&target, &digest_b, tc, false),
            "INV-11: colliding slot must never false-hit another digest"
        );
        // Overwriting slot with digest_b evicts digest_a cleanly while keeping total slots <= 4096
        let _ = write_cone_receipt_digest(&target, &digest_b, tc, "test", false).unwrap();
        assert!(!has_cone_receipt_from_digest(&target, &digest_a, tc, false));
        assert!(has_cone_receipt_from_digest(&target, &digest_b, tc, false));
        // Oracle revocation (Loop 4) immediately invalidates digest_b
        revoke_cone_receipt_digest(&target, &digest_b);
        assert!(!has_cone_receipt_from_digest(&target, &digest_b, tc, false));
        let _ = fs::remove_file(slot_path);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mr_target_selection_handles_nul_vietnamese_paths_and_buildingblocks_migrations() {
        // Bất biến INV-04 & INV-05:
        // 1) `git diff --name-status -z` giải mã chính xác đường dẫn Tiếng Việt Unicode không dính C-quote.
        // 2) Đổi 2 service (HR + ServiceDesk.Data) chỉ chọn đúng 3 target cần thiết (HR.API, ServiceDesk.API, ServiceDesk.Migrations).
        // 3) Đổi `BuildingBlocks/Shared/...` bắt buộc chọn cả *.API.csproj LẪN *.Migrations.csproj (INV-05).
        let raw_z = b"M\0backend/src/Services/ServiceDesk/ServiceDesk.Data/Entities/\xC4\x90\xC6\xA1nH\xC3\xA0ng.cs\0M\0backend/src/Services/HR/HR.Services/EmployeeService.cs\0A\0frontend/hrm/src/routes/_app/employees/health-profile.tsx\0M\0frontend/crm/src/routes/_app/leads/-components/LeadCard.tsx\0";
        let files = parse_git_diff_name_status_z(raw_z).unwrap();
        let (targets, route_apps) = select_mr_ci_targets_from_files(&files, |_| true);
        assert_eq!(
            targets,
            vec![
                CiTarget::BackendCsproj("backend/src/Services/HR/HR.API/HR.API.csproj".to_string()),
                CiTarget::BackendCsproj("backend/src/Services/ServiceDesk/ServiceDesk.API/ServiceDesk.API.csproj".to_string()),
                CiTarget::BackendCsproj("backend/src/Services/ServiceDesk/ServiceDesk.Migrations/ServiceDesk.Migrations.csproj".to_string()),
                CiTarget::FrontendApp("crm".to_string()),
                CiTarget::FrontendApp("hrm".to_string()),
            ]
        );
        assert!(route_apps.contains("hrm"));
        assert!(!route_apps.contains("crm"));

        // INV-05: BuildingBlocks change must include Migrations too!
        let bb_files = vec!["backend/src/BuildingBlocks/Shared/Helpers/MigrationSqlHelper.cs".to_string()];
        let (bb_targets, _) = select_mr_ci_targets_from_files(&bb_files, |_| true);
        assert!(
            bb_targets.contains(&CiTarget::BackendCsproj(
                "backend/src/Services/ServiceDesk/ServiceDesk.Migrations/ServiceDesk.Migrations.csproj".to_string()
            )),
            "INV-05: BuildingBlocks edit must validate *.Migrations.csproj as well as *.API.csproj"
        );
    }

    #[test]
    fn rust_test_cone_computes_exact_reverse_import_closure_and_escalates_on_core() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = env::temp_dir().join(format!("cogain-rust-cone-{uniq}"));
        let src = tmp.join(".agent/tools/cogain-fast/src");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("common.rs"),
            "#[test]\nfn t_common() {}\n",
        )
        .unwrap();
        fs::write(
            src.join("leaf_a.rs"),
            "#[test]\nfn t_a() {}\n",
        )
        .unwrap();
        fs::write(
            src.join("mid_b.rs"),
            "use crate::leaf_a;\n#[test]\nfn t_b() {}\n",
        )
        .unwrap();
        fs::write(
            src.join("top_c.rs"),
            "use crate::mid_b;\n#[test]\nfn t_c() {}\n",
        )
        .unwrap();
        fs::write(
            src.join("isolated_d.rs"),
            "#[test]\nfn t_d() {}\n",
        )
        .unwrap();

        // 1. Touching isolated_d ONLY runs isolated_d (skips leaf_a, mid_b, top_c, common!)
        let cone_d = compute_rust_affected_test_modules(
            &tmp,
            &[".agent/tools/cogain-fast/src/isolated_d.rs".to_string()],
        );
        assert_eq!(cone_d, Some(vec!["isolated_d".to_string()]));

        // 2. Touching leaf_a transitively includes mid_b and top_c, while still skipping isolated_d & common!
        let cone_a = compute_rust_affected_test_modules(
            &tmp,
            &[".agent/tools/cogain-fast/src/leaf_a.rs".to_string()],
        );
        assert_eq!(
            cone_a,
            Some(vec![
                "leaf_a".to_string(),
                "mid_b".to_string(),
                "top_c".to_string()
            ])
        );

        // 3. Touching common.rs or Cargo.toml escalates to None (FullSuite) -> 0% blind spot!
        assert_eq!(
            compute_rust_affected_test_modules(
                &tmp,
                &[".agent/tools/cogain-fast/src/common.rs".to_string()]
            ),
            None
        );
        assert_eq!(
            compute_rust_affected_test_modules(
                &tmp,
                &[".agent/tools/cogain-fast/Cargo.toml".to_string()]
            ),
            None
        );

        // 4. Manifest delta works even when .agent/ is gitignored (0 git dependency!)
        let mf_path = tmp.join("bin.manifest");
        let snap1 = capture_agent_rust_manifest(&tmp);
        write_agent_rust_manifest(&mf_path, &snap1).unwrap();
        assert_eq!(diff_agent_rust_manifest(&tmp, &mf_path), Some(Vec::new()));

        fs::write(src.join("isolated_d.rs"), "#[test]\nfn t_d() { assert!(true); }\n").unwrap();
        assert_eq!(
            diff_agent_rust_manifest(&tmp, &mf_path),
            Some(vec![".agent/tools/cogain-fast/src/isolated_d.rs".to_string()])
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}

// ============================================================================
// 4. RUST-TEST-CONE & NATIVE HARNESS WIRING ACCELERATORS (~150x faster)
// ============================================================================

pub fn compute_rust_affected_test_modules(
    root: &Path,
    changed_files: &[String],
) -> Option<Vec<String>> {
    if changed_files.is_empty() {
        return Some(Vec::new());
    }
    let src_dir = root.join(".agent/tools/cogain-fast/src");
    if !src_dir.is_dir() {
        return None;
    }

    static CRATE_DEP_RE: OnceLock<Regex> = OnceLock::new();
    let dep_re = CRATE_DEP_RE.get_or_init(|| Regex::new(r"\bcrate::([a-z0-9_]+)\b").unwrap());

    let mut all_modules: HashSet<String> = HashSet::new();
    let mut modules_with_tests: HashSet<String> = HashSet::new();
    let mut rev_deps: HashMap<String, HashSet<String>> = HashMap::new();

    if let Ok(rd) = fs::read_dir(&src_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|s| s.to_str()) != Some("rs") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem == "main" {
                continue;
            }
            let mod_name = stem.to_string();
            all_modules.insert(mod_name.clone());
            let Ok(raw) = fs::read_to_string(&p) else {
                continue;
            };
            if raw.contains("#[test]") {
                modules_with_tests.insert(mod_name.clone());
            }
            for cap in dep_re.captures_iter(&raw) {
                let target = cap[1].to_string();
                if target != mod_name {
                    rev_deps
                        .entry(target)
                        .or_default()
                        .insert(mod_name.clone());
                }
            }
        }
    }

    if modules_with_tests.is_empty() {
        return None;
    }

    let mut seeds: HashSet<String> = HashSet::new();
    for raw_f in changed_files {
        let f = raw_f.trim().trim_start_matches("./").replace('\\', "/");
        if f.is_empty() {
            continue;
        }
        if f == ".agent/tools/cogain-fast/Cargo.toml"
            || f == ".agent/tools/cogain-fast/Cargo.lock"
            || f == ".agent/tools/cogain-fast/src/common.rs"
            || f == ".agent/tools/cogain-fast/src/main.rs"
        {
            return None;
        }
        if let Some(rs_file) = f.strip_prefix(".agent/tools/cogain-fast/src/") {
            if let Some(stem) = rs_file.strip_suffix(".rs") {
                if !stem.contains('/') && all_modules.contains(stem) {
                    seeds.insert(stem.to_string());
                } else {
                    return None;
                }
            }
        } else if f.starts_with(".agent/harness/") {
            for m in ["hook_runner", "validate_system"] {
                if all_modules.contains(m) {
                    seeds.insert(m.to_string());
                }
            }
        } else if f.starts_with(".agent/contracts/") || f.starts_with(".agent/evals/") {
            for m in ["guard", "contracts", "transforms", "error_log", "validate_system", "hook_runner"] {
                if all_modules.contains(m) {
                    seeds.insert(m.to_string());
                }
            }
        }
    }

    if seeds.is_empty() {
        return Some(Vec::new());
    }

    let mut visited = seeds.clone();
    let mut queue: Vec<String> = seeds.into_iter().collect();
    while let Some(cur) = queue.pop() {
        if let Some(callers) = rev_deps.get(&cur) {
            for caller in callers {
                if visited.insert(caller.clone()) {
                    queue.push(caller.clone());
                }
            }
        }
    }

    let mut affected_tests: Vec<String> = visited
        .iter()
        .filter(|m| modules_with_tests.contains(*m))
        .cloned()
        .collect();
    // Bất biến TLA+: Nếu tệp .rs vừa sửa thuộc mô-đun chưa có #[test] riêng (vd lean_ops.rs),
    // vẫn phải trả tên mô-đun đó thay vì mảng rỗng để `cargo test -- lean_ops::` kiểm biên dịch #[cfg(test)]!
    if affected_tests.is_empty() {
        affected_tests = visited.into_iter().collect();
    }
    affected_tests.sort();

    if affected_tests.len() >= modules_with_tests.len() {
        None
    } else {
        Some(affected_tests)
    }
}

fn collect_git_changed_agent_files(root: &Path) -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "status",
            "--porcelain",
            "-z",
            "-uall",
            "--",
            ".agent/tools/cogain-fast",
            ".agent/contracts",
            ".agent/evals",
            ".agent/harness",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut files = Vec::new();
    let mut entries = out.stdout.split(|&b| b == 0).peekable();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let xy = &entry[..2];
        let path_bytes = &entry[3..];
        if matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C') {
            let _ = entries.next();
        }
        if let Ok(s) = std::str::from_utf8(path_bytes) {
            files.push(s.to_string());
        }
    }
    Some(files)
}

fn capture_agent_rust_manifest(root: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut add_file = |rel: &str| {
        let p = root.join(rel);
        if let Ok(bytes) = fs::read(&p) {
            map.insert(rel.to_string(), sha256_hex(&bytes));
        }
    };
    add_file(".agent/tools/cogain-fast/Cargo.toml");
    add_file(".agent/tools/cogain-fast/Cargo.lock");
    add_file(".agent/harness/agy/hooks.json");
    add_file(".agent/harness/claude/settings.json");

    for dir_rel in [
        ".agent/tools/cogain-fast/src",
        ".agent/contracts",
        ".agent/evals",
        ".agent/evals/cases",
        ".agent/harness/omp/hooks/pre",
    ] {
        let abs = root.join(dir_rel);
        let Ok(rd) = fs::read_dir(&abs) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if name.ends_with(".rs") || name.ends_with(".json") || name.ends_with(".ts") {
                add_file(&format!("{dir_rel}/{name}"));
            }
        }
    }
    map
}

fn write_agent_rust_manifest(
    manifest_path: &Path,
    snap: &BTreeMap<String, String>,
) -> std::io::Result<()> {
    let mut out = String::with_capacity(snap.len() * 96);
    for (rel, digest) in snap {
        out.push_str(rel);
        out.push('\t');
        out.push_str(digest);
        out.push('\n');
    }
    atomic_write_str(manifest_path, &out)
}

fn diff_agent_rust_manifest(root: &Path, manifest_path: &Path) -> Option<Vec<String>> {
    let raw = fs::read_to_string(manifest_path).ok()?;
    let mut prev = BTreeMap::new();
    for line in raw.lines() {
        if let Some((rel, hash)) = line.split_once('\t') {
            prev.insert(rel.trim().to_string(), hash.trim().to_string());
        }
    }
    if prev.is_empty() {
        return None;
    }
    let cur = capture_agent_rust_manifest(root);
    let mut changed = BTreeMap::new();
    for (k, v) in &cur {
        if prev.get(k) != Some(v) {
            changed.insert(k.clone(), ());
        }
    }
    for k in prev.keys() {
        if !cur.contains_key(k) {
            changed.insert(k.clone(), ());
        }
    }
    Some(changed.into_keys().collect())
}

fn run_rust_test_cone(args: &[String]) -> i32 {
    let mut root_arg: Option<String> = None;
    let mut manifest_arg: Option<String> = None;
    let mut write_manifest_arg: Option<String> = None;
    let mut explicit_files: Vec<String> = Vec::new();
    let mut want_json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => want_json = true,
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--manifest" if i + 1 < args.len() => {
                i += 1;
                manifest_arg = Some(args[i].clone());
            }
            "--write-manifest" if i + 1 < args.len() => {
                i += 1;
                write_manifest_arg = Some(args[i].clone());
            }
            "--files" if i + 1 < args.len() => {
                i += 1;
                for f in args[i].split(',') {
                    let ft = f.trim();
                    if !ft.is_empty() {
                        explicit_files.push(ft.to_string());
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    let Ok(root) = crate::common::resolve_target_root(root_arg.as_deref()) else {
        return EXIT_FAIL;
    };
    if let Some(ref wm) = write_manifest_arg {
        let snap = capture_agent_rust_manifest(&root);
        if let Err(e) = write_agent_rust_manifest(Path::new(wm), &snap) {
            eprintln!("✖ Không ghi được rust manifest {wm}: {e}");
            return EXIT_FAIL;
        }
        if manifest_arg.is_none() && explicit_files.is_empty() {
            return EXIT_OK;
        }
    }
    let changed = if !explicit_files.is_empty() {
        Some(explicit_files)
    } else if let Some(ref mf) = manifest_arg {
        diff_agent_rust_manifest(&root, Path::new(mf))
            .or_else(|| collect_git_changed_agent_files(&root))
    } else {
        collect_git_changed_agent_files(&root)
    };
    let Some(changed_list) = changed else {
        if want_json {
            println!("{{\"mode\":\"full\",\"filters\":[]}}");
        } else {
            println!("__FULL__");
        }
        return EXIT_OK;
    };
    match compute_rust_affected_test_modules(&root, &changed_list) {
        None => {
            if want_json {
                println!("{{\"mode\":\"full\",\"filters\":[]}}");
            } else {
                println!("__FULL__");
            }
        }
        Some(mods) if mods.is_empty() => {
            if want_json {
                println!("{{\"mode\":\"none\",\"filters\":[]}}");
            } else {
                println!("__NONE__");
            }
        }
        Some(mods) => {
            let filters: Vec<String> = mods.iter().map(|m| format!("{m}::")).collect();
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({
                        "mode": "scoped",
                        "modules": mods,
                        "filters": filters,
                    }))
                    .unwrap()
                );
            } else {
                println!("{}", filters.join(" "));
            }
        }
    }
    EXIT_OK
}

fn has_paths_frontmatter_fast(content: &str) -> bool {
    let mut lines = content.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    if first.trim_end() != "---" {
        return false;
    }
    let mut found = false;
    let mut closed = false;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        if line.starts_with("paths:") {
            found = true;
        }
    }
    closed && found
}

fn extract_body_after_frontmatter(content: &str) -> &str {
    let bytes = content.as_bytes();
    if !content.starts_with("---") {
        return content;
    }
    let mut seen = 0usize;
    let mut offset = 0usize;
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        offset += line.len();
        if trimmed == "---" {
            seen += 1;
            if seen == 2 {
                return std::str::from_utf8(&bytes[offset..]).unwrap_or("");
            }
        } else if seen == 0 {
            return content;
        }
    }
    ""
}

pub(crate) fn resolve_git_info_exclude_fast(root: &Path) -> PathBuf {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return dot_git.join("info/exclude");
    }
    if dot_git.is_file() {
        if let Ok(raw) = fs::read_to_string(&dot_git) {
            if let Some(rest) = raw.trim().strip_prefix("gitdir:") {
                let gd_raw = rest.trim();
                let gd = if Path::new(gd_raw).is_absolute() {
                    PathBuf::from(gd_raw)
                } else {
                    root.join(gd_raw)
                };
                if gd.join("commondir").is_file() {
                    if let Ok(cd_raw) = fs::read_to_string(gd.join("commondir")) {
                        let cd = gd.join(cd_raw.trim());
                        return cd.join("info/exclude");
                    }
                }
                return gd.join("info/exclude");
            }
        }
    }
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if Path::new(&p).is_absolute() {
                PathBuf::from(p)
            } else {
                root.join(p)
            }
        })
        .unwrap_or_else(|| dot_git.join("info/exclude"))
}

fn run_install_wiring(args: &[String]) -> i32 {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let mut check_only = false;
    let mut quiet = false;
    let mut root_arg: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => check_only = true,
            "--quiet" | "-q" => quiet = true,
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            _ => {}
        }
        i += 1;
    }
    let Ok(root) = crate::common::resolve_target_root(root_arg.as_deref()) else {
        return EXIT_FAIL;
    };

    let mut fail = false;
    macro_rules! say {
        ($($arg:tt)*) => {
            if !quiet {
                println!($($arg)*);
            }
        };
    }

    let ensure_link = |link_rel: &str, target_rel: &str, fail_ref: &mut bool| {
        let abs_link = root.join(link_rel);
        let parent = abs_link.parent().unwrap_or(&root);
        match fs::symlink_metadata(&abs_link) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(cur) = fs::read_link(&abs_link) {
                    if cur == Path::new(target_rel) {
                        say!("  ok      {link_rel} -> {target_rel}");
                        return;
                    }
                    say!(
                        "  DIFF    {link_rel} -> {} (mong đợi {target_rel})",
                        cur.display()
                    );
                }
            }
            Ok(_) => {
                say!("  FILE    {link_rel} là file thật, không phải symlink");
                *fail_ref = true;
                return;
            }
            Err(_) => {
                say!("  MISSING {link_rel}");
            }
        }
        if check_only {
            *fail_ref = true;
            return;
        }
        let _ = fs::create_dir_all(parent);
        let resolved = parent.join(target_rel);
        if !resolved.exists() {
            say!("  ERROR   target không tồn tại: {}", resolved.display());
            *fail_ref = true;
            return;
        }
        let _ = fs::remove_file(&abs_link);
        if symlink(target_rel, &abs_link).is_err() {
            *fail_ref = true;
            return;
        }
        say!("  linked  {link_rel} -> {target_rel}");
    };

    let render_file = |out_rel: &str, expected_no_trailing_nl: &str, fail_ref: &mut bool| {
        let abs_out = root.join(out_rel);
        let expected_full = format!("{expected_no_trailing_nl}\n");
        if let Ok(meta) = fs::symlink_metadata(&abs_out) {
            if meta.file_type().is_symlink() {
                say!("  LINK    {out_rel} là symlink, mong đợi file sinh");
                *fail_ref = true;
                return;
            }
            if meta.is_file() {
                if let Ok(cur) = fs::read_to_string(&abs_out) {
                    if cur == expected_full {
                        say!("  ok      {out_rel}");
                        return;
                    }
                }
                say!("  DIFF    {out_rel}");
            }
        } else {
            say!("  MISSING {out_rel}");
        }
        if check_only {
            *fail_ref = true;
            return;
        }
        let _ = atomic_write_str(&abs_out, &expected_full);
        say!("  wrote   {out_rel}");
    };

    let render_agents_dir = |header_rel: &str, out_rel: &str, fail_ref: &mut bool| {
        let hdr_dir = root.join(header_rel);
        let out_dir = root.join(out_rel);
        let mut valid_names = HashSet::new();
        if let Ok(rd) = fs::read_dir(&hdr_dir) {
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for ent in entries {
                let p = ent.path();
                if !p.is_file() || p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().to_string();
                valid_names.insert(name.clone());
                let hdr_raw = fs::read_to_string(&p).unwrap_or_default();
                let hdr_trimmed = hdr_raw.trim_end_matches('\n');
                let shared_p = root.join(".agent/agents").join(&name);
                let combined = if let Ok(shared_raw) = fs::read_to_string(&shared_p) {
                    let body = extract_body_after_frontmatter(&shared_raw).trim_end_matches('\n');
                    format!("{hdr_trimmed}\n{body}")
                } else {
                    hdr_trimmed.to_string()
                };
                render_file(&format!("{out_rel}/{name}"), &combined, fail_ref);
            }
        }
        if let Ok(rd) = fs::read_dir(&out_dir) {
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for ent in entries {
                let p = ent.path();
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let name = ent.file_name().to_string_lossy().to_string();
                if !valid_names.contains(&name) {
                    let rel = format!("{out_rel}/{name}");
                    if check_only {
                        say!("  STALE   {rel}");
                        *fail_ref = true;
                    } else {
                        let _ = fs::remove_file(&p);
                        say!("  removed {rel}");
                    }
                }
            }
        }
    };

    say!("== claude ==");
    ensure_link(".claude/settings.json", "../.agent/harness/claude/settings.json", &mut fail);
    ensure_link(".claude/skills", "../.agent/skills", &mut fail);
    let claude_rules = root.join(".claude/rules");
    match fs::symlink_metadata(&claude_rules) {
        Ok(m) if m.file_type().is_symlink() => {
            if check_only {
                say!("  LINK    .claude/rules là symlink cả thư mục");
                fail = true;
            } else {
                let _ = fs::remove_file(&claude_rules);
                let _ = fs::create_dir_all(&claude_rules);
                say!("  replaced symlink .claude/rules -> thư mục chứa symlink có paths:");
            }
        }
        Ok(m) if !m.is_dir() => {
            say!("  FILE    .claude/rules tồn tại nhưng không phải thư mục");
            fail = true;
        }
        Err(_) => {
            if check_only {
                say!("  MISSING .claude/rules");
                fail = true;
            } else {
                let _ = fs::create_dir_all(&claude_rules);
            }
        }
        _ => {}
    }
    if claude_rules.is_dir()
        && !fs::symlink_metadata(&claude_rules)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    {
        let mut expected_rules = HashSet::new();
        if let Ok(rd) = fs::read_dir(root.join(".agent/rules")) {
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for ent in entries {
                let p = ent.path();
                if !p.is_file() || p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&p) {
                    if has_paths_frontmatter_fast(&raw) {
                        let name = ent.file_name().to_string_lossy().to_string();
                        expected_rules.insert(name.clone());
                        ensure_link(
                            &format!(".claude/rules/{name}"),
                            &format!("../../.agent/rules/{name}"),
                            &mut fail,
                        );
                    }
                }
            }
        }
        if let Ok(rd) = fs::read_dir(&claude_rules) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if !expected_rules.contains(&name) {
                    let rel = format!(".claude/rules/{name}");
                    if check_only {
                        say!("  STALE   {rel}");
                        fail = true;
                    } else {
                        let _ = fs::remove_file(ent.path());
                        say!("  removed {rel}");
                    }
                }
            }
        }
    }
    let claude_cmds = root.join(".claude/commands");
    if !check_only
        && claude_cmds.is_dir()
        && !fs::symlink_metadata(&claude_cmds)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    {
        let _ = fs::remove_dir_all(&claude_cmds);
        say!("  removed directory .claude/commands -> thay bằng symlink");
    }
    ensure_link(".claude/commands", "../.agent/workflows", &mut fail);
    for agent in [
        "verifier",
        "test-author",
        "researcher",
        "reviewer",
        "backend-specialist",
        "frontend-specialist",
    ] {
        ensure_link(
            &format!(".claude/agents/{agent}.md"),
            &format!("../../.agent/agents/{agent}.md"),
            &mut fail,
        );
    }
    for stale in ["tech-lead", "orchestrator", "command-agent-creator"] {
        let p = root.join(format!(".claude/agents/{stale}.md"));
        if fs::symlink_metadata(&p).is_ok() {
            if check_only {
                say!("  STALE   .claude/agents/{stale}.md");
                fail = true;
            } else {
                let _ = fs::remove_file(&p);
                say!("  removed .claude/agents/{stale}.md");
            }
        }
    }

    say!("== codex ==");
    ensure_link(".codex/config.toml", "../.agent/harness/codex/config.toml", &mut fail);
    ensure_link(".codex/hooks.json", "../.agent/harness/codex/hooks.json", &mut fail);
    ensure_link(".codex/agents", "../.agent/agents", &mut fail);
    ensure_link(".codex/skills", "../.agent/skills", &mut fail);
    ensure_link(".codex/workflows", "../.agent/workflows", &mut fail);

    say!("== antigravity / generic (.agents) ==");
    ensure_link(".agents/hooks.json", "../.agent/harness/agy/hooks.json", &mut fail);
    ensure_link(".agents/skills", "../.agent/skills", &mut fail);
    ensure_link(".agents/workflows", "../.agent/workflows", &mut fail);
    let agy_agents = root.join(".agents/agents");
    if fs::symlink_metadata(&agy_agents)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        if check_only {
            say!("  LINK    .agents/agents là symlink, mong đợi thư mục chứa file sinh");
            fail = true;
        } else {
            let _ = fs::remove_file(&agy_agents);
            let _ = fs::create_dir_all(&agy_agents);
            say!("  replaced symlink .agents/agents -> thư mục chứa file sinh");
        }
    }
    if !fs::symlink_metadata(&agy_agents)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        render_agents_dir(".agent/harness/agy/agents", ".agents/agents", &mut fail);
    }
    let agy_mcp_cfg = env::var("AGY_MCP_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".gemini/config/mcp_config.json")
        });
    if agy_mcp_cfg.is_file() {
        let ui_ux_ok = fs::read_to_string(&agy_mcp_cfg)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .is_some_and(|v| {
                v.pointer("/mcpServers/ui-ux").is_some()
                    && v.pointer("/mcpServers/ui-ux/disabled").and_then(|d| d.as_bool())
                        != Some(true)
            });
        if !ui_ux_ok {
            if check_only {
                say!(
                    "  MISSING ui-ux trong {} (chạy bash .agent/harness/ui-ux/install-ui-ux-mcp.sh)",
                    agy_mcp_cfg.display()
                );
                fail = true;
            } else {
                let installer = root.join(".agent/harness/ui-ux/install-ui-ux-mcp.sh");
                if installer.is_file() {
                    let _ = Command::new("bash").arg(&installer).current_dir(&root).status();
                }
            }
        }
    }

    say!("== omp ==");
    for stale_omp in [".agent/harness/omp/RULES.md", ".omp/RULES.md"] {
        let p = root.join(stale_omp);
        if fs::symlink_metadata(&p).is_ok() {
            if check_only {
                say!("  STALE   {stale_omp}");
                fail = true;
            } else {
                let _ = fs::remove_file(&p);
                say!("  removed {stale_omp}");
            }
        }
    }
    let mut omp_subs = Vec::new();
    if let Ok(rd) = fs::read_dir(root.join(".agent/harness/omp/agents")) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if stem != "main" {
                        omp_subs.push(stem.to_string());
                    }
                }
            }
        }
    }
    omp_subs.sort();
    if omp_subs.is_empty() {
        say!("  ERROR   Không tìm thấy subagent nào trong .agent/harness/omp/agents/*.md");
        fail = true;
    } else {
        let csv = omp_subs.join(", ");
        let ai_rules = fs::read_to_string(root.join("AI_RULES.md"))
            .unwrap_or_default()
            .trim_end_matches('\n')
            .to_string();
        let sub_rule = format!(
            "---\ndescription: \"Luật cốt lõi AI_RULES.md nạp duy nhất 1 lần cho subagent OMP (subagent không đọc AGENTS.md; file sinh tự động từ AI_RULES.md và .agent/harness/omp/agents/*.md bởi install-harness-wiring.sh).\"\nalwaysApply: true\nagents: [{csv}]\n---\n\n\n{ai_rules}"
        );
        render_file(".agent/harness/omp/rules/subagent-core-rules.md", &sub_rule, &mut fail);
    }
    ensure_link(".omp/WATCHDOG.md", "../.agent/harness/omp/WATCHDOG.md", &mut fail);
    ensure_link(".omp/WATCHDOG.yml", "../.agent/harness/omp/WATCHDOG.yml", &mut fail);
    ensure_link(".omp/config.yml", "../.agent/harness/omp/config.yml", &mut fail);
    ensure_link(".omp/lsp.json", "../.agent/harness/omp/lsp.json", &mut fail);
    ensure_link(".omp/rules", "../.agent/harness/omp/rules", &mut fail);
    ensure_link(".omp/hooks", "../.agent/harness/omp/hooks", &mut fail);
    render_agents_dir(".agent/harness/omp/agents", ".omp/agents", &mut fail);

    say!("== git hooks cục bộ (làm nóng cache biên dịch) ==");
    let git_exclude = resolve_git_info_exclude_fast(&root);
    let mut exclude_text = fs::read_to_string(&git_exclude).unwrap_or_default();
    let mut exclude_dirty = false;
    for hook in ["post-merge", "post-rewrite", "post-checkout"] {
        let out_rel = format!(".husky/{hook}");
        let body = if hook == "post-merge" {
            "[ -x .agent/scripts/warm-build-cache.sh ] && .agent/scripts/warm-build-cache.sh post-merge \"$@\" || true\nCOGAIN_FAST_CMD=\"\"\nXDG_BIN=\"${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast\"\nif [ -x \"$XDG_BIN\" ]; then\n  COGAIN_FAST_CMD=\"$XDG_BIN\"\nelif [ -x \"$HOME/.local/bin/cogain-fast\" ]; then\n  COGAIN_FAST_CMD=\"$HOME/.local/bin/cogain-fast\"\nelif command -v cogain-fast >/dev/null 2>&1; then\n  COGAIN_FAST_CMD=\"cogain-fast\"\nfi\nif [ -n \"$COGAIN_FAST_CMD\" ]; then\n  \"$COGAIN_FAST_CMD\" docs-sync --post-merge || true\nfi".to_string()
        } else {
            format!("[ -x .agent/scripts/warm-build-cache.sh ] && .agent/scripts/warm-build-cache.sh {hook} \"$@\" || true")
        };
        render_file(&out_rel, &body, &mut fail);
        let abs_out = root.join(&out_rel);
        if let Ok(meta) = fs::metadata(&abs_out) {
            if meta.permissions().mode() & 0o111 == 0 {
                if check_only {
                    say!("  NOEXEC  {out_rel}");
                    fail = true;
                } else {
                    let _ = fs::set_permissions(&abs_out, fs::Permissions::from_mode(0o755));
                }
            }
        }
        if root.join(".git").exists() && !exclude_text.lines().any(|l| l.trim() == out_rel) {
            if check_only {
                say!("  MISSING {out_rel} trong {}", git_exclude.display());
                fail = true;
            } else {
                if !exclude_text.is_empty() && !exclude_text.ends_with('\n') {
                    exclude_text.push('\n');
                }
                exclude_text.push_str(&out_rel);
                exclude_text.push('\n');
                exclude_dirty = true;
            }
        }
    }
    for pat in crate::local_commit::LOCAL_FRONTEND_TEST_EXCLUDES {
        if root.join(".git").exists() && !exclude_text.lines().any(|l| l.trim() == *pat) {
            if check_only {
                say!("  MISSING {pat} trong {}", git_exclude.display());
                fail = true;
            } else {
                if !exclude_text.is_empty() && !exclude_text.ends_with('\n') {
                    exclude_text.push('\n');
                }
                exclude_text.push_str(pat);
                exclude_text.push('\n');
                exclude_dirty = true;
            }
        }
    }
    if exclude_dirty && !check_only {
        if let Some(p) = git_exclude.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _ = fs::write(&git_exclude, &exclude_text);
    }

    say!("== entry files ==");
    for f in ["CLAUDE.md", "GEMINI.md", "ANTIGRAVITY.md"] {
        ensure_link(f, "AGENTS.md", &mut fail);
    }
    let dot_gemini = root.join(".agent/GEMINI.md");
    if !check_only
        && dot_gemini.exists()
        && !fs::symlink_metadata(&dot_gemini)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    {
        let _ = fs::remove_file(&dot_gemini);
    }
    ensure_link(".agent/GEMINI.md", "../AGENTS.md", &mut fail);

    if fail {
        say!("\nKHÔNG ĐỒNG BỘ. Chạy lại không kèm --check để sửa.");
        EXIT_FAIL
    } else {
        say!("\nWiring đồng bộ.");
        EXIT_OK
    }
}

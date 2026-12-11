use crate::common::{
    lexically_normalize, resolve_target_root, sha256_hex, to_posix_rel, EXIT_DEGRADED, EXIT_FAIL,
    EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_SPECS_DIR_REL: &str = ".planning/formal-specs";
const DEFAULT_TIMEOUT_SECS: u64 = 60;
const DEFAULT_MAX_STATES: usize = 200;
const DEFAULT_TLA2TOOLS_VERSION: &str = "v1.8.0";
const DEFAULT_TLA2TOOLS_URL: &str =
    "https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar";
const DEFAULT_TLA2TOOLS_SHA256: &str =
    "28db9aefb82351b746c3d87cfab58a9c82ae704ebcc9ee7544b79e68462d6f1b";

fn spec_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_]*$").unwrap())
}

pub(crate) fn validate_spec_name(name: &str) -> Result<(), String> {
    if spec_name_re().is_match(name) {
        Ok(())
    } else {
        Err(format!(
            "Tên module TLA+ '{name}' không hợp lệ (chỉ dùng [A-Za-z][A-Za-z0-9_]*)."
        ))
    }
}

fn default_tla_jar_dest() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_DATA_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg.trim()).join("cogain-agent/tools/tla2tools.jar"));
        }
    }
    env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h.trim()).join(".local/share/cogain-agent/tools/tla2tools.jar"))
}

fn resolve_tlc_jar(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = explicit {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(p);
        }
    }
    for env_key in ["COGAIN_TLA2TOOLS_JAR", "TLA2TOOLS_JAR"] {
        if let Ok(val) = env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    if let Some(def) = default_tla_jar_dest() {
        if def.is_file() {
            return Some(def);
        }
    }
    let sys_p = PathBuf::from("/usr/local/share/tla2tools/tla2tools.jar");
    if sys_p.is_file() {
        return Some(sys_p);
    }
    None
}

fn check_java_available() -> Option<String> {
    let out = Command::new("java")
        .arg("-version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    combined
        .lines()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn run_cmd_with_timeout(
    mut cmd: Command,
    timeout_secs: u64,
) -> Result<(i32, String, String, bool, u128), String> {
    let start = Instant::now();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Không khởi chạy được tiến trình TLC: {e}"))?;

    // Drain stdout/stderr concurrently to avoid 64 KB pipe buffer deadlocks on large TLC counterexamples/dumps.
    let stdout_handle = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
            buf
        })
    });

    let deadline = start + Duration::from_secs(timeout_secs.max(1));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait();
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(e);
            }
        }
    };
    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let elapsed_ms = start.elapsed().as_millis();
    let exit_status = status.map_err(|e| format!("Lỗi chờ tiến trình TLC: {e}"))?;
    let code = exit_status.code().unwrap_or(if timed_out { 124 } else { 1 });
    Ok((
        code,
        String::from_utf8_lossy(&stdout_bytes).into_owned(),
        String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
        elapsed_ms,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TlcParsedOutcome {
    pub status: String,
    pub states_generated: Option<u64>,
    pub distinct_states: Option<u64>,
    pub depth: Option<u64>,
    pub violated_invariant: Option<String>,
    pub counterexample: Vec<Value>,
}

pub(crate) fn parse_tlc_output(stdout: &str, stderr: &str, exit_code: i32, timed_out: bool) -> TlcParsedOutcome {
    let combined = if stderr.trim().is_empty() {
        stdout.to_string()
    } else if stdout.trim().is_empty() {
        stderr.to_string()
    } else {
        format!("{stdout}\n{stderr}")
    };

    static STATS_RE: OnceLock<Regex> = OnceLock::new();
    let stats_re = STATS_RE.get_or_init(|| {
        Regex::new(r"(\d+)\s+states\s+generated,\s+(\d+)\s+distinct\s+states\s+found").unwrap()
    });
    let mut states_generated = None;
    let mut distinct_states = None;
    for cap in stats_re.captures_iter(&combined) {
        states_generated = cap[1].parse::<u64>().ok();
        distinct_states = cap[2].parse::<u64>().ok();
    }

    static DEPTH_RE: OnceLock<Regex> = OnceLock::new();
    let depth_re = DEPTH_RE.get_or_init(|| {
        Regex::new(r"The\s+depth\s+of\s+the\s+complete\s+state\s+graph\s+search\s+is\s+(\d+)").unwrap()
    });
    let depth = depth_re
        .captures(&combined)
        .and_then(|c| c[1].parse::<u64>().ok());

    static INV_RE: OnceLock<Regex> = OnceLock::new();
    let inv_re = INV_RE.get_or_init(|| Regex::new(r"Error:\s*Invariant\s+([^\s]+)\s+is\s+violated\.").unwrap());
    let violated_invariant = inv_re.captures(&combined).map(|c| c[1].to_string());

    static STATE_HDR_RE: OnceLock<Regex> = OnceLock::new();
    let state_hdr_re = STATE_HDR_RE.get_or_init(|| Regex::new(r"^State\s+(\d+):\s*(.*)$").unwrap());
    let mut counterexample: Vec<Value> = Vec::new();
    let mut cur_step: Option<u64> = None;
    let mut cur_label = String::new();
    let mut cur_lines: Vec<String> = Vec::new();
    let flush_step = |step_opt: &mut Option<u64>, label: &mut String, lines: &mut Vec<String>, out: &mut Vec<Value>| {
        if let Some(step) = step_opt.take() {
            out.push(json!({
                "step": step,
                "label": label.trim(),
                "state": lines.join("\n").trim().to_string(),
            }));
            label.clear();
            lines.clear();
        }
    };
    for line in combined.lines() {
        let t = line.trim();
        if let Some(cap) = state_hdr_re.captures(t) {
            flush_step(&mut cur_step, &mut cur_label, &mut cur_lines, &mut counterexample);
            cur_step = cap[1].parse::<u64>().ok();
            cur_label = cap[2].trim().to_string();
            continue;
        }
        if cur_step.is_some() {
            if t.starts_with("Finished in ") || t.starts_with("Error:") || t.is_empty() && cur_lines.is_empty() {
                if t.starts_with("Finished in ") || t.starts_with("Error:") {
                    flush_step(&mut cur_step, &mut cur_label, &mut cur_lines, &mut counterexample);
                }
                continue;
            }
            cur_lines.push(t.to_string());
        }
    }
    flush_step(&mut cur_step, &mut cur_label, &mut cur_lines, &mut counterexample);

    let status = if timed_out {
        "timeout"
    } else if violated_invariant.is_some() {
        "invariant_violation"
    } else if combined.contains("Error: Deadlock reached.") {
        "deadlock"
    } else if combined.contains("Temporal properties were violated")
        || combined.contains("Error: Temporal")
    {
        "temporal_violation"
    } else if combined.contains("Parsing or semantic analysis failed")
        || combined.contains("Fatal errors while parsing")
        || combined.contains("SANY") && exit_code != 0
    {
        "parse_error"
    } else if exit_code == 0 && combined.contains("Model checking completed. No error has been found.") {
        "pass"
    } else if exit_code == 0 {
        "pass"
    } else {
        "error"
    };

    TlcParsedOutcome {
        status: status.to_string(),
        states_generated,
        distinct_states,
        depth,
        violated_invariant,
        counterexample,
    }
}

#[allow(dead_code)]
pub(crate) fn dot_to_mermaid_state_diagram(dot: &str, max_states: usize) -> (String, usize, usize, bool) {
    dot_to_mermaid_state_diagram_with_view(dot, max_states, &[])
}

fn project_state_label(raw_label: &str, view_vars: &[String]) -> String {
    let normalized = raw_label
        .replace("\\\"", "'")
        .replace('"', "'")
        .replace("/\\\\", "")
        .replace("/\\", "");
    if view_vars.is_empty() {
        return normalized
            .replace("\\n", " | ")
            .replace('\\', "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect();
    }
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for seg in normalized.split("\\n") {
        let cleaned = seg.trim().trim_start_matches('\\').trim();
        if let Some((k, v)) = cleaned.split_once('=') {
            let key = k.trim().trim_start_matches('\\').trim().to_string();
            let val = v.trim().to_string();
            if !key.is_empty() {
                kv.insert(key, val);
            }
        }
    }
    let mut parts = Vec::new();
    for var in view_vars {
        if let Some(val) = kv.get(var) {
            parts.push(format!("{var}={val}"));
        }
    }
    if parts.is_empty() {
        return normalized
            .replace("\\n", " | ")
            .replace('\\', "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect();
    }
    parts.join(" | ").chars().take(120).collect()
}

pub(crate) fn dot_to_mermaid_state_diagram_with_view(
    dot: &str,
    max_states: usize,
    view_vars: &[String],
) -> (String, usize, usize, bool) {
    static NODE_RE: OnceLock<Regex> = OnceLock::new();
    static EDGE_RE: OnceLock<Regex> = OnceLock::new();
    let node_re = NODE_RE.get_or_init(|| {
        Regex::new(r#"^\s*"?(-?[A-Za-z0-9_]+)"?\s*\[(.*)\]\s*;?\s*$"#).unwrap()
    });
    let edge_re = EDGE_RE.get_or_init(|| {
        Regex::new(r#"^\s*"?(-?[A-Za-z0-9_]+)"?\s*->\s*"?(-?[A-Za-z0-9_]+)"?(?:\s*\[(.*)\])?\s*;?\s*$"#).unwrap()
    });
    static LABEL_RE: OnceLock<Regex> = OnceLock::new();
    let label_re = LABEL_RE.get_or_init(|| Regex::new(r#"label\s*=\s*"((?:\\"|[^"])*)""#).unwrap());

    let mut raw_labels: BTreeMap<String, String> = BTreeMap::new();
    let mut raw_initials: BTreeSet<String> = BTreeSet::new();
    let mut raw_edges: Vec<(String, String, Option<String>)> = Vec::new();
    let mut raw_nodes: BTreeSet<String> = BTreeSet::new();

    for line in dot.lines() {
        if let Some(cap) = edge_re.captures(line) {
            let from = cap[1].to_string();
            let to = cap[2].to_string();
            let attrs = cap.get(3).map(|m| m.as_str()).unwrap_or("");
            let lbl = label_re
                .captures(attrs)
                .map(|c| c[1].replace("\\n", " ").replace('"', "'").trim().to_string())
                .filter(|s| !s.is_empty());
            raw_nodes.insert(from.clone());
            raw_nodes.insert(to.clone());
            raw_edges.push((from, to, lbl));
        } else if let Some(cap) = node_re.captures(line) {
            let nid = cap[1].to_string();
            if matches!(
                nid.to_ascii_lowercase().as_str(),
                "node" | "edge" | "graph" | "digraph" | "subgraph"
            ) {
                continue;
            }
            let attrs = cap.get(2).map(|m| m.as_str()).unwrap_or("");
            if attrs.contains("style = filled") || attrs.contains("style=filled") {
                raw_initials.insert(nid.clone());
            }
            if let Some(lcap) = label_re.captures(attrs) {
                raw_labels.insert(nid.clone(), project_state_label(&lcap[1], view_vars));
            }
            raw_nodes.insert(nid);
        }
    }

    // Khi có --view: gộp các trạng thái có cùng nhãn chiếu vào 1 nút trừu tượng để đồ thị dễ đọc
    let mut labels: BTreeMap<String, String> = BTreeMap::new();
    let mut initial_nodes: BTreeSet<String> = BTreeSet::new();
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut dedup_edges: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
    let mut all_nodes: BTreeSet<String> = BTreeSet::new();

    if view_vars.is_empty() {
        labels = raw_labels;
        initial_nodes = raw_initials;
        all_nodes = raw_nodes;
        for (from, to, lbl) in raw_edges {
            adj.entry(from.clone()).or_default().insert(to.clone());
            dedup_edges.insert((from, to, lbl));
        }
    } else {
        let mut node_to_key: BTreeMap<String, String> = BTreeMap::new();
        for nid in &raw_nodes {
            let key = raw_labels
                .get(nid)
                .cloned()
                .unwrap_or_else(|| nid.clone());
            node_to_key.insert(nid.clone(), key.clone());
            labels.insert(key.clone(), key.clone());
            all_nodes.insert(key);
        }
        for init_id in &raw_initials {
            if let Some(k) = node_to_key.get(init_id) {
                initial_nodes.insert(k.clone());
            }
        }
        for (from, to, lbl) in raw_edges {
            let fk = node_to_key.get(&from).cloned().unwrap_or(from);
            let tk = node_to_key.get(&to).cloned().unwrap_or(to);
            if fk == tk && lbl.is_none() {
                continue;
            }
            adj.entry(fk.clone()).or_default().insert(tk.clone());
            dedup_edges.insert((fk, tk, lbl));
        }
    }

    // Cắt giới hạn max_states bằng BFS từ initial_nodes (tất định, luôn giữ liên thông từ trạng thái khởi đầu)
    let total_nodes = all_nodes.len();
    let truncated = total_nodes > max_states;
    let mut ordered_kept: Vec<String> = Vec::new();
    let mut kept_set: BTreeSet<String> = BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();

    for init_id in &initial_nodes {
        if ordered_kept.len() >= max_states {
            break;
        }
        if kept_set.insert(init_id.clone()) {
            ordered_kept.push(init_id.clone());
            queue.push_back(init_id.clone());
        }
    }
    while let Some(cur) = queue.pop_front() {
        if ordered_kept.len() >= max_states {
            break;
        }
        if let Some(nbrs) = adj.get(&cur) {
            for nxt in nbrs {
                if ordered_kept.len() >= max_states {
                    break;
                }
                if kept_set.insert(nxt.clone()) {
                    ordered_kept.push(nxt.clone());
                    queue.push_back(nxt.clone());
                }
            }
        }
    }
    // Nếu không có initial_nodes hoặc còn chỗ cho thành phần rời
    for nid in &all_nodes {
        if ordered_kept.len() >= max_states {
            break;
        }
        if kept_set.insert(nid.clone()) {
            ordered_kept.push(nid.clone());
        }
    }

    let mut alias_map: BTreeMap<String, String> = BTreeMap::new();
    for (idx, nid) in ordered_kept.iter().enumerate() {
        alias_map.insert(nid.clone(), format!("s{idx}"));
    }

    let mut out = vec!["stateDiagram-v2".to_string()];
    for nid in &ordered_kept {
        let alias = &alias_map[nid];
        let lbl = labels.get(nid).map(|s| s.as_str()).unwrap_or(nid.as_str());
        out.push(format!("  state \"{lbl}\" as {alias}"));
    }
    for init_id in &initial_nodes {
        if let Some(alias) = alias_map.get(init_id) {
            out.push(format!("  [*] --> {alias}"));
        }
    }
    let mut edge_count = 0usize;
    for (from, to, lbl) in &dedup_edges {
        if let (Some(fa), Some(ta)) = (alias_map.get(from), alias_map.get(to)) {
            if let Some(l) = lbl {
                out.push(format!("  {fa} --> {ta} : {l}"));
            } else {
                out.push(format!("  {fa} --> {ta}"));
            }
            edge_count += 1;
        }
    }
    (out.join("\n"), ordered_kept.len(), edge_count, truncated)
}

fn stage_tlc_workdir(spec_abs: &Path, cfg_abs: &Path, work_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    if let Some(parent) = spec_abs.parent() {
        if let Ok(rd) = fs::read_dir(parent) {
            for ent in rd.flatten() {
                let p = ent.path();
                if !p.is_file() {
                    continue;
                }
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.contains("_TTrace_") {
                    continue;
                }
                if name.ends_with(".tla") || name.ends_with(".cfg") {
                    let _ = fs::copy(&p, work_dir.join(name));
                }
            }
        }
    }
    let spec_name = spec_abs
        .file_name()
        .ok_or_else(|| "Tên file .tla không hợp lệ".to_string())?;
    let cfg_name = cfg_abs
        .file_name()
        .ok_or_else(|| "Tên file .cfg không hợp lệ".to_string())?;
    let staged_spec = work_dir.join(spec_name);
    let staged_cfg = work_dir.join(cfg_name);
    fs::copy(spec_abs, &staged_spec).map_err(|e| format!("Không thể stage .tla: {e}"))?;
    fs::copy(cfg_abs, &staged_cfg).map_err(|e| format!("Không thể stage .cfg: {e}"))?;
    Ok((staged_spec, staged_cfg))
}

pub(crate) fn render_spec_graph_for_docs(
    root: &Path,
    spec_rel: &str,
    cfg_rel: Option<&str>,
    max_states: usize,
    view_vars: &[String],
) -> Result<(String, usize, usize, bool), String> {
    if check_java_available().is_none() {
        return Err("Chưa có `java` trong PATH".to_string());
    }
    let Some(jar) = resolve_tlc_jar(None) else {
        return Err("Chưa tìm thấy tla2tools.jar".to_string());
    };
    let (spec_abs, cfg_abs) =
        resolve_spec_and_cfg(root, spec_rel, cfg_rel).map_err(|(m, _)| m)?;
    let tmp_dir = temp_workdir("cogain-tlc-docs");
    let (staged_spec, staged_cfg) = stage_tlc_workdir(&spec_abs, &cfg_abs, &tmp_dir)?;
    let dot_path = tmp_dir.join("states.dot");
    let meta_dir = tmp_dir.join("meta");
    let mut cmd = Command::new("java");
    cmd.arg("-XX:+UseParallelGC")
        .arg("-cp")
        .arg(&jar)
        .args(["tlc2.TLC", "-workers", "1", "-cleanup", "-noGenerateSpecTE", "-metadir"])
        .arg(&meta_dir)
        .arg("-dump")
        .arg("dot")
        .arg(&dot_path)
        .arg("-config")
        .arg(&staged_cfg)
        .arg(&staged_spec)
        .current_dir(&tmp_dir);
    let res = run_cmd_with_timeout(cmd, DEFAULT_TIMEOUT_SECS);
    let dot_str = fs::read_to_string(&dot_path).unwrap_or_default();
    let _ = fs::remove_dir_all(&tmp_dir);
    let (code, stdout, stderr, timed_out, _) = res?;
    if timed_out || code != 0 {
        return Err(format!(
            "TLC trả mã lỗi trước khi hoàn tất đồ thị (timed_out={timed_out}, exit={code}): {} {}",
            stderr.trim(),
            stdout.trim()
        ));
    }
    if dot_str.trim().is_empty() {
        return Err(format!(
            "TLC không xuất được DOT (timed_out={timed_out}, exit={code}): {} {}",
            stderr.trim(),
            stdout.trim()
        ));
    }
    Ok(dot_to_mermaid_state_diagram_with_view(&dot_str, max_states, view_vars))
}

fn resolve_spec_and_cfg(
    root: &Path,
    spec_raw: &str,
    cfg_raw: Option<&str>,
) -> Result<(PathBuf, PathBuf), (String, i32)> {
    let p = Path::new(spec_raw);
    let spec_abs = if p.is_absolute() {
        lexically_normalize(p)
    } else {
        lexically_normalize(&root.join(p))
    };
    if !spec_abs.is_file() {
        return Err((format!("Không tìm thấy tệp TLA+ '{spec_raw}'."), EXIT_INVALID_ARGS));
    }
    let cfg_abs = if let Some(c) = cfg_raw {
        let cp = Path::new(c);
        if cp.is_absolute() {
            lexically_normalize(cp)
        } else {
            lexically_normalize(&root.join(cp))
        }
    } else {
        spec_abs.with_extension("cfg")
    };
    if !cfg_abs.is_file() {
        return Err((
            format!("Không tìm thấy tệp cấu hình TLC (.cfg): {}", cfg_abs.display()),
            EXIT_INVALID_ARGS,
        ));
    }
    Ok((spec_abs, cfg_abs))
}

fn temp_workdir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn run_status(args: &[String]) -> i32 {
    let mut dir_arg = DEFAULT_SPECS_DIR_REL.to_string();
    let mut jar_arg: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut want_json = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" if i + 1 < args.len() => {
                i += 1;
                dir_arg = args[i].clone();
            }
            "--jar" if i + 1 < args.len() => {
                i += 1;
                jar_arg = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    let java_ver = check_java_available();
    let jar_path = resolve_tlc_jar(jar_arg.as_deref());
    let specs_dir = root.join(&dir_arg);
    let mut specs = Vec::new();
    if specs_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&specs_dir) {
            for ent in rd.flatten() {
                let p = ent.path();
                let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if fname.contains("_TTrace_") {
                    continue;
                }
                if p.extension().and_then(|e| e.to_str()) == Some("tla") {
                    specs.push(json!({
                        "path": to_posix_rel(&root, &p),
                        "has_cfg": p.with_extension("cfg").is_file(),
                    }));
                }
            }
        }
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "java": { "available": java_ver.is_some(), "version": java_ver },
        "tlc": {
            "available": jar_path.is_some(),
            "jar": jar_path.as_ref().map(|p| p.display().to_string()),
            "default_version": DEFAULT_TLA2TOOLS_VERSION,
            "install_hint": "cogain-fast spec install-tlc",
        },
        "specs_dir": dir_arg,
        "specs": specs,
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("=== cogain-fast spec status ===");
        println!("Java   : {}", payload["java"]["version"].as_str().unwrap_or("Chưa có"));
        println!(
            "TLC    : {}",
            payload["tlc"]["jar"].as_str().unwrap_or("Chưa cài (chạy: cogain-fast spec install-tlc)")
        );
        println!("Specs  : {} tệp trong {}", specs.len(), payload["specs_dir"].as_str().unwrap_or(""));
    }
    EXIT_OK
}

fn run_init(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("✖ Thiếu tên module TLA+. Ví dụ: cogain-fast spec init ProbationFlow");
        return EXIT_INVALID_ARGS;
    }
    let name = args[0].as_str();
    if let Err(e) = validate_spec_name(name) {
        eprintln!("✖ {e}");
        return EXIT_INVALID_ARGS;
    }
    let mut dir_arg = DEFAULT_SPECS_DIR_REL.to_string();
    let mut root_arg: Option<String> = None;
    let mut force = false;
    let mut want_json = false;
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" if i + 1 < args.len() => {
                i += 1;
                dir_arg = args[i].clone();
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--force" => force = true,
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    let dir = root.join(&dir_arg);
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("✖ Không tạo được thư mục {}: {e}", dir.display());
        return EXIT_FAIL;
    }
    let tla_path = dir.join(format!("{name}.tla"));
    let cfg_path = dir.join(format!("{name}.cfg"));
    if !force && (tla_path.exists() || cfg_path.exists()) {
        eprintln!("✖ Tệp spec đã tồn tại (dùng --force để ghi đè).");
        return EXIT_FAIL;
    }

    let tla_content = format!(
        "---- MODULE {name} ----\nEXTENDS Naturals, FiniteSets\n\nVARIABLES status\n\nInit ==\n    status = \"Draft\"\n\nAdvance ==\n    /\\ status = \"Draft\"\n    /\\ status' = \"Closed\"\n\nStutter ==\n    UNCHANGED status\n\nNext ==\n    Advance \\/ Stutter\n\nTypeInvariant ==\n    status \\in {{\"Draft\", \"Closed\"}}\n\nSpec == Init /\\ [][Next]_<<status>>\n====\n"
    );
    let cfg_content = "SPECIFICATION Spec\nINVARIANT TypeInvariant\nCHECK_DEADLOCK TRUE\n";
    if fs::write(&tla_path, tla_content).is_err() || fs::write(&cfg_path, cfg_content).is_err() {
        eprintln!("✖ Lỗi ghi tệp spec/cfg.");
        return EXIT_FAIL;
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "created",
        "tla": to_posix_rel(&root, &tla_path),
        "cfg": to_posix_rel(&root, &cfg_path),
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("✓ Đã tạo {} và {}", payload["tla"], payload["cfg"]);
    }
    EXIT_OK
}

fn run_install_tlc(args: &[String]) -> i32 {
    let mut url = DEFAULT_TLA2TOOLS_URL.to_string();
    let mut expected_sha: Option<String> = None;
    let mut custom_url = false;
    let mut dest_arg: Option<String> = None;
    let mut want_json = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--url" if i + 1 < args.len() => {
                i += 1;
                url = args[i].clone();
                custom_url = true;
            }
            "--sha256" if i + 1 < args.len() => {
                i += 1;
                expected_sha = Some(args[i].trim().to_ascii_lowercase());
            }
            "--dest" if i + 1 < args.len() => {
                i += 1;
                dest_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }

    let want_sha = match expected_sha {
        Some(s) => s,
        None if !custom_url => DEFAULT_TLA2TOOLS_SHA256.to_string(),
        None => {
            eprintln!("✖ Khi dùng --url tùy chỉnh bắt buộc truyền kèm --sha256 <hex>.");
            return EXIT_INVALID_ARGS;
        }
    };

    if check_java_available().is_none() {
        eprintln!("✖ Máy chưa có `java` để kiểm chứng tla2tools.jar.");
        return EXIT_DEGRADED;
    }
    let Some(dest) = dest_arg.map(PathBuf::from).or_else(default_tla_jar_dest) else {
        eprintln!("✖ Không xác định được đường dẫn đích cho tla2tools.jar.");
        return EXIT_FAIL;
    };
    if let Some(parent) = dest.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = dest.with_extension(format!("jar.{}.tmp", std::process::id()));
    let curl_out = Command::new("curl")
        .args(["-fsSL", "--max-time", "120", "-o"])
        .arg(&tmp)
        .arg(&url)
        .stdin(Stdio::null())
        .output();
    match curl_out {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let _ = fs::remove_file(&tmp);
            eprintln!("✖ Lỗi tải tla2tools.jar: {}", String::from_utf8_lossy(&o.stderr).trim());
            return EXIT_DEGRADED;
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            eprintln!("✖ Không chạy được curl: {e}");
            return EXIT_FAIL;
        }
    }

    let Ok(bytes) = fs::read(&tmp) else {
        let _ = fs::remove_file(&tmp);
        return EXIT_FAIL;
    };
    let actual_sha = sha256_hex(&bytes);
    if actual_sha != want_sha {
        let _ = fs::remove_file(&tmp);
        eprintln!("✖ SHA-256 không khớp! Mong đợi {want_sha}, thực tế {actual_sha}");
        return EXIT_FAIL;
    }

    let verify = Command::new("java")
        .arg("-cp")
        .arg(&tmp)
        .args(["tlc2.TLC", "-h"])
        .stdin(Stdio::null())
        .output();
    if !verify.map(|o| o.status.success() || !o.stdout.is_empty()).unwrap_or(false) {
        let _ = fs::remove_file(&tmp);
        eprintln!("✖ Kiểm thử `java -cp ... tlc2.TLC -h` thất bại.");
        return EXIT_FAIL;
    }
    if let Err(e) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        eprintln!("✖ Lỗi lưu tệp đích: {e}");
        return EXIT_FAIL;
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "installed",
        "version": DEFAULT_TLA2TOOLS_VERSION,
        "sha256": actual_sha,
        "jar": dest.display().to_string(),
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("✓ Đã cài và xác minh SHA-256 tla2tools.jar tại {}", dest.display());
    }
    EXIT_OK
}

fn run_check(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("✖ Thiếu đường dẫn file .tla.");
        return EXIT_INVALID_ARGS;
    }
    let spec_arg = args[0].as_str();
    let mut cfg_arg: Option<String> = None;
    let mut jar_arg: Option<String> = None;
    let mut workers = "auto".to_string();
    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    let mut root_arg: Option<String> = None;
    let mut want_json = false;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--cfg" if i + 1 < args.len() => {
                i += 1;
                cfg_arg = Some(args[i].clone());
            }
            "--jar" if i + 1 < args.len() => {
                i += 1;
                jar_arg = Some(args[i].clone());
            }
            "--workers" if i + 1 < args.len() => {
                i += 1;
                workers = args[i].clone();
            }
            "--timeout" if i + 1 < args.len() => {
                i += 1;
                timeout_secs = args[i].parse().unwrap_or(DEFAULT_TIMEOUT_SECS).max(5);
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    if check_java_available().is_none() {
        let p = json!({ "schema_version": SCHEMA_VERSION, "status": "missing_java", "error": "Chưa có `java` trong PATH." });
        println!("{}", serde_json::to_string_pretty(&p).unwrap_or_default());
        return EXIT_DEGRADED;
    }
    let Some(jar) = resolve_tlc_jar(jar_arg.as_deref()) else {
        let p = json!({
            "schema_version": SCHEMA_VERSION,
            "status": "missing_tlc",
            "error": "Chưa tìm thấy tla2tools.jar. Hãy chạy `cogain-fast spec install-tlc` hoặc truyền --jar.",
        });
        println!("{}", serde_json::to_string_pretty(&p).unwrap_or_default());
        return EXIT_DEGRADED;
    };

    let (spec_abs, cfg_abs) = match resolve_spec_and_cfg(&root, spec_arg, cfg_arg.as_deref()) {
        Ok(pair) => pair,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let work_dir = temp_workdir("cogain-tlc-check");
    let (staged_spec, staged_cfg) = match stage_tlc_workdir(&spec_abs, &cfg_abs, &work_dir) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = fs::remove_dir_all(&work_dir);
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    let meta_dir = work_dir.join("meta");
    let mut cmd = Command::new("java");
    cmd.arg("-XX:+UseParallelGC")
        .arg("-cp")
        .arg(&jar)
        .args(["tlc2.TLC", "-workers", &workers, "-cleanup", "-noGenerateSpecTE", "-metadir"])
        .arg(&meta_dir)
        .arg("-config")
        .arg(&staged_cfg)
        .arg(&staged_spec)
        .current_dir(&work_dir);

    let run_res = run_cmd_with_timeout(cmd, timeout_secs);
    let _ = fs::remove_dir_all(&work_dir);

    let (exit_code, stdout, stderr, timed_out, elapsed_ms) = match run_res {
        Ok(v) => v,
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    let parsed = parse_tlc_output(&stdout, &stderr, exit_code, timed_out);
    let ok = parsed.status == "pass";
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": parsed.status,
        "spec": to_posix_rel(&root, &spec_abs),
        "cfg": to_posix_rel(&root, &cfg_abs),
        "elapsed_ms": elapsed_ms,
        "states_generated": parsed.states_generated,
        "distinct_states": parsed.distinct_states,
        "depth": parsed.depth,
        "violated_invariant": parsed.violated_invariant,
        "counterexample": parsed.counterexample,
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!(
            "=== cogain-fast spec check: {} -> {} ({elapsed_ms}ms) ===",
            payload["spec"].as_str().unwrap_or(""),
            parsed.status
        );
        if let Some(inv) = &parsed.violated_invariant {
            println!("Vi phạm invariant: {inv}");
        }
        if !parsed.counterexample.is_empty() {
            println!("Đường dẫn ngắn nhất ({} bước):", parsed.counterexample.len());
            for step in &parsed.counterexample {
                println!("  Step {} ({}): {}", step["step"], step["label"].as_str().unwrap_or(""), step["state"].as_str().unwrap_or(""));
            }
        }
    }
    if ok { EXIT_OK } else { EXIT_FAIL }
}

fn run_graph(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("✖ Thiếu đường dẫn file .tla.");
        return EXIT_INVALID_ARGS;
    }
    let spec_arg = args[0].as_str();
    let mut cfg_arg: Option<String> = None;
    let mut jar_arg: Option<String> = None;
    let mut max_states = DEFAULT_MAX_STATES;
    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    let mut out_arg: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut view_vars: Vec<String> = Vec::new();
    let mut want_json = false;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--cfg" if i + 1 < args.len() => {
                i += 1;
                cfg_arg = Some(args[i].clone());
            }
            "--jar" if i + 1 < args.len() => {
                i += 1;
                jar_arg = Some(args[i].clone());
            }
            "--max-states" if i + 1 < args.len() => {
                i += 1;
                max_states = args[i].parse().unwrap_or(DEFAULT_MAX_STATES).clamp(1, 1000);
            }
            "--view" if i + 1 < args.len() => {
                i += 1;
                for v in args[i].split(',') {
                    let t = v.trim();
                    if !t.is_empty() {
                        view_vars.push(t.to_string());
                    }
                }
            }
            "--timeout" if i + 1 < args.len() => {
                i += 1;
                timeout_secs = args[i].parse().unwrap_or(DEFAULT_TIMEOUT_SECS).max(5);
            }
            "--out" if i + 1 < args.len() => {
                i += 1;
                out_arg = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    if check_java_available().is_none() {
        eprintln!("✖ Chưa có `java` trong PATH.");
        return EXIT_DEGRADED;
    }
    let Some(jar) = resolve_tlc_jar(jar_arg.as_deref()) else {
        eprintln!("✖ Chưa tìm thấy tla2tools.jar. Chạy `cogain-fast spec install-tlc` hoặc truyền --jar.");
        return EXIT_DEGRADED;
    };
    let (spec_abs, cfg_abs) = match resolve_spec_and_cfg(&root, spec_arg, cfg_arg.as_deref()) {
        Ok(pair) => pair,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let tmp_dir = temp_workdir("cogain-tlc-dot");
    let (staged_spec, staged_cfg) = match stage_tlc_workdir(&spec_abs, &cfg_abs, &tmp_dir) {
        Ok(pair) => pair,
        Err(e) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    let dot_path = tmp_dir.join("states.dot");
    let meta_dir = tmp_dir.join("meta");
    let mut cmd = Command::new("java");
    cmd.arg("-XX:+UseParallelGC")
        .arg("-cp")
        .arg(&jar)
        .args(["tlc2.TLC", "-workers", "1", "-cleanup", "-noGenerateSpecTE", "-metadir"])
        .arg(&meta_dir)
        .arg("-dump")
        .arg("dot")
        .arg(&dot_path)
        .arg("-config")
        .arg(&staged_cfg)
        .arg(&staged_spec)
        .current_dir(&tmp_dir);

    let res = run_cmd_with_timeout(cmd, timeout_secs);
    let dot_str = fs::read_to_string(&dot_path).unwrap_or_default();
    let _ = fs::remove_dir_all(&tmp_dir);

    let (code, stdout, stderr, timed_out, _) = match res {
        Ok(v) => v,
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    if dot_str.trim().is_empty() {
        eprintln!("✖ TLC không xuất được DOT (timed_out={timed_out}, exit={code}): {} {}", stderr.trim(), stdout.trim());
        return EXIT_FAIL;
    }

    let (mermaid, node_count, edge_count, truncated) =
        dot_to_mermaid_state_diagram_with_view(&dot_str, max_states, &view_vars);
    if let Some(out_p) = &out_arg {
        let abs_out = if Path::new(out_p).is_absolute() {
            PathBuf::from(out_p)
        } else {
            root.join(out_p)
        };
        if let Some(parent) = abs_out.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let md = format!("```mermaid\n{mermaid}\n```\n");
        if let Err(e) = fs::write(&abs_out, md) {
            eprintln!("✖ Không ghi được {}: {e}", abs_out.display());
            return EXIT_FAIL;
        }
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "nodes": node_count,
        "edges": edge_count,
        "truncated": truncated,
        "mermaid": mermaid,
        "out": out_arg,
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("{mermaid}");
    }
    EXIT_OK
}

fn resolve_formal_index_path(root: &Path) -> Option<PathBuf> {
    for rel in [".planning/formal-specs/index.json", "docs/formal-specs/index.json"] {
        let p = root.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub(crate) fn path_matches_covered_pattern(file_rel: &str, pattern: &str) -> bool {
    let f = file_rel.trim().replace('\\', "/");
    let f = f.trim_start_matches("./").trim_start_matches('/');
    let p = pattern.trim().replace('\\', "/");
    let p = p.trim_start_matches("./").trim_start_matches('/');
    if f.is_empty() || p.is_empty() {
        return false;
    }
    if p.ends_with("/**") {
        let prefix = p.trim_end_matches("/**");
        return f == prefix || f.starts_with(&format!("{prefix}/"));
    }
    if p.ends_with('/') {
        return f.starts_with(p);
    }
    if p.contains('*') {
        let mut re_s = String::from("^");
        for ch in p.chars() {
            match ch {
                '*' => re_s.push_str(".*"),
                '?' => re_s.push('.'),
                '.' | '+' | '(' | ')' | '|' | '^' | '$' | '{' | '}' | '[' | ']' | '\\' => {
                    re_s.push('\\');
                    re_s.push(ch);
                }
                _ => re_s.push(ch),
            }
        }
        re_s.push('$');
        return Regex::new(&re_s).map(|r| r.is_match(f)).unwrap_or(false);
    }
    f == p || f.starts_with(&format!("{p}/"))
}

pub(crate) fn match_covered_flows(root: &Path, paths: &[String]) -> Value {
    let Some(idx_path) = resolve_formal_index_path(root) else {
        return json!({
            "schema_version": SCHEMA_VERSION,
            "index": null,
            "matched": [],
        });
    };
    let Ok(raw) = fs::read_to_string(&idx_path) else {
        return json!({
            "schema_version": SCHEMA_VERSION,
            "index": to_posix_rel(root, &idx_path),
            "matched": [],
        });
    };
    let Ok(idx_json) = serde_json::from_str::<Value>(&raw) else {
        return json!({
            "schema_version": SCHEMA_VERSION,
            "index": to_posix_rel(root, &idx_path),
            "error": "index.json không hợp lệ",
            "matched": [],
        });
    };
    let norm_paths: Vec<String> = paths
        .iter()
        .map(|s| {
            let abs = if Path::new(s).is_absolute() {
                PathBuf::from(s)
            } else {
                root.join(s)
            };
            to_posix_rel(root, &abs)
        })
        .collect();

    let mut matched = Vec::new();
    for flow in idx_json.get("flows").and_then(|v| v.as_array()).into_iter().flatten() {
        let id = flow.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let model = flow.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let config = flow.get("config").and_then(|v| v.as_str()).unwrap_or("");
        let covered: Vec<String> = flow
            .get("covered_files")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let mut hit_files = BTreeSet::new();
        for p in &norm_paths {
            let direct_spec = (!model.is_empty() && path_matches_covered_pattern(p, model))
                || (!config.is_empty() && path_matches_covered_pattern(p, config));
            if direct_spec || covered.iter().any(|pat| path_matches_covered_pattern(p, pat)) {
                hit_files.insert(p.clone());
            }
        }
        if !hit_files.is_empty() {
            matched.push(json!({
                "id": id,
                "model": model,
                "config": config,
                "mode": flow.get("mode").and_then(|v| v.as_str()).unwrap_or("warn"),
                "invariants": flow.get("invariants").cloned().unwrap_or_else(|| json!([])),
                "hit_files": hit_files.into_iter().collect::<Vec<_>>(),
            }));
        }
    }
    json!({
        "schema_version": SCHEMA_VERSION,
        "index": to_posix_rel(root, &idx_path),
        "matched": matched,
    })
}

fn collect_git_diff_paths(root: &Path, base_ref: &str, head_ref: &str) -> Result<Vec<String>, String> {
    let range = format!("{base_ref}...{head_ref}");
    let out = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "diff", "--name-status", "-z", &range])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Không chạy được git diff: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let tokens: Vec<&str> = raw.split('\0').filter(|t| !t.is_empty()).collect();
    let mut paths = BTreeSet::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let st = tokens[i];
        if (st.starts_with('R') || st.starts_with('C')) && i + 2 < tokens.len() {
            paths.insert(tokens[i + 1].to_string());
            paths.insert(tokens[i + 2].to_string());
            i += 3;
        } else if i + 1 < tokens.len() {
            paths.insert(tokens[i + 1].to_string());
            i += 2;
        } else {
            i += 1;
        }
    }
    Ok(paths.into_iter().collect())
}

pub(crate) fn inspect_mr_spec_drift(root: &Path, base_sha: &str, head_sha: &str) -> Option<Value> {
    resolve_formal_index_path(root)?;
    let changed = collect_git_diff_paths(root, base_sha, head_sha).ok()?;
    if changed.is_empty() {
        return None;
    }
    let matched_val = match_covered_flows(root, &changed);
    let hits = matched_val
        .get("matched")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if hits.is_empty() {
        return None;
    }
    Some(json!({
        "status": "drift_check_recommended",
        "index": matched_val.get("index").cloned().unwrap_or(Value::Null),
        "matched_flows": hits,
        "hint": "Diff chạm vùng được phủ bởi mô hình hình thức; chạy `cogain-fast spec check <model>` trước khi hoàn tất."
    }))
}

fn run_covered(args: &[String]) -> i32 {
    let mut root_arg: Option<String> = None;
    let mut want_json = false;
    let mut paths = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            arg => paths.push(arg.to_string()),
        }
        i += 1;
    }
    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    let payload = match_covered_flows(&root, &paths);
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        let count = payload.get("matched").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
        println!("=== cogain-fast spec covered: {count} flow khớp ===");
        for f in payload["matched"].as_array().into_iter().flatten() {
            println!(
                "- {} ({}) -> {}",
                f["id"].as_str().unwrap_or(""),
                f["mode"].as_str().unwrap_or("warn"),
                f["model"].as_str().unwrap_or("")
            );
        }
    }
    EXIT_OK
}

fn collect_working_tree_paths(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "status", "--porcelain", "-z"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Không chạy được git status: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let entries: Vec<&str> = raw.split('\0').filter(|t| !t.is_empty()).collect();
    let mut paths = BTreeSet::new();
    let mut i = 0usize;
    while i < entries.len() {
        let rec = entries[i];
        if rec.len() >= 4 {
            let status = &rec[..2];
            let p1 = rec[3..].trim();
            if !p1.is_empty() {
                paths.insert(p1.to_string());
            }
            if (status.contains('R') || status.contains('C')) && i + 1 < entries.len() {
                let p2 = entries[i + 1].trim();
                if !p2.is_empty() {
                    paths.insert(p2.to_string());
                }
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    Ok(paths.into_iter().collect())
}

fn run_drift(args: &[String]) -> i32 {
    let mut base_ref = "origin/develop".to_string();
    let mut head_ref = "HEAD".to_string();
    let mut include_working_tree = false;
    let mut root_arg: Option<String> = None;
    let mut want_json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--base" if i + 1 < args.len() => {
                i += 1;
                base_ref = args[i].clone();
            }
            "--head" if i + 1 < args.len() => {
                i += 1;
                head_ref = args[i].clone();
            }
            "--working-tree" | "--worktree" => include_working_tree = true,
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }
    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };
    if resolve_formal_index_path(&root).is_none() {
        let payload = json!({
            "schema_version": SCHEMA_VERSION,
            "status": "not-applicable",
            "reason": "Chưa có .planning/formal-specs/index.json hoặc docs/formal-specs/index.json",
            "matched": [],
        });
        if want_json {
            println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        } else {
            println!("not-applicable: chưa cấu hình index.json");
        }
        return EXIT_OK;
    }
    let mut changed_set: BTreeSet<String> = match collect_git_diff_paths(&root, &base_ref, &head_ref) {
        Ok(c) => c.into_iter().collect(),
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    if include_working_tree {
        match collect_working_tree_paths(&root) {
            Ok(wt) => changed_set.extend(wt),
            Err(e) => {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
        }
    }
    let changed: Vec<String> = changed_set.into_iter().collect();
    let matched_val = match_covered_flows(&root, &changed);
    let hits = matched_val
        .get("matched")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let status = if hits.is_empty() { "not-applicable" } else { "drift_detected" };
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": status,
        "base": base_ref,
        "head": head_ref,
        "working_tree": include_working_tree,
        "index": matched_val.get("index").cloned().unwrap_or(Value::Null),
        "matched": hits,
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else if hits.is_empty() {
        println!("not-applicable: diff không chạm luồng nào trong index.json");
    } else {
        println!("drift_detected: {} flow bị chạm, cần chạy `cogain-fast spec check`:", hits.len());
        for f in &hits {
            println!("  - {}: {}", f["id"].as_str().unwrap_or(""), f["model"].as_str().unwrap_or(""));
        }
    }
    EXIT_OK
}

fn print_help() {
    println!(
        "cogain-fast spec - Kiểm chứng mô hình TLA+ / TLC và xuất biểu đồ trạng thái Mermaid

Cách dùng:
  cogain-fast spec <status|init|check|graph|covered|drift|install-tlc> [options]

Subcommands:
  status        Kiểm tra java, tla2tools.jar và danh sách .tla trong .planning/formal-specs/
  init <Name>   Tạo bộ khung <Name>.tla và <Name>.cfg chuẩn
  check <tla>   Chạy bộ kiểm TLC tìm vi phạm invariant / liveness / deadlock và phản ví dụ ngắn nhất
  graph <tla>   Xuất biểu đồ Mermaid stateDiagram-v2 từ không gian trạng thái TLC (--view v1,v2 --max-states N)
  covered <p..> Đối chiếu tệp sửa đổi với index.json (không cần Java)
  drift         Quét git diff --name-status (thêm --working-tree để quét cả tệp chưa commit) đối chiếu với index.json (không cần Java)
  install-tlc   Tải tla2tools.jar ({DEFAULT_TLA2TOOLS_VERSION}) có xác minh SHA-256 vào thư mục công cụ"
    );
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_help();
        return EXIT_OK;
    }
    if args.len() > 1 && args[1..].iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }
    match args[0].as_str() {
        "status" => run_status(&args[1..]),
        "init" => run_init(&args[1..]),
        "check" => run_check(&args[1..]),
        "graph" => run_graph(&args[1..]),
        "covered" => run_covered(&args[1..]),
        "drift" => run_drift(&args[1..]),
        "install-tlc" => run_install_tlc(&args[1..]),
        other => {
            eprintln!("✖ Subcommand spec không hợp lệ '{other}'. Dùng: status | init | check | graph | covered | drift | install-tlc");
            EXIT_INVALID_ARGS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_spec_name_accepts_valid_identifiers_and_rejects_bad() {
        assert!(validate_spec_name("ProbationFlow").is_ok());
        assert!(validate_spec_name("Order_V2").is_ok());
        assert!(validate_spec_name("1Bad").is_err());
        assert!(validate_spec_name("../escape").is_err());
    }

    #[test]
    fn parse_tlc_output_handles_pass_invariant_and_deadlock() {
        let pass_out = "Model checking completed. No error has been found.\n12 states generated, 5 distinct states found, 0 states left on queue.\nThe depth of the complete state graph search is 3.\nFinished in 01s";
        let p = parse_tlc_output(pass_out, "", 0, false);
        assert_eq!(p.status, "pass");
        assert_eq!(p.states_generated, Some(12));
        assert_eq!(p.distinct_states, Some(5));
        assert_eq!(p.depth, Some(3));

        let viol_out = "Error: Invariant NoDoubleCharge is violated.\nState 1: <Initial predicate>\n/\\ charged = 0\nState 2: <Charge>\n/\\ charged = 2\n20 states generated, 8 distinct states found";
        let v = parse_tlc_output(viol_out, "", 12, false);
        assert_eq!(v.status, "invariant_violation");
        assert_eq!(v.violated_invariant.as_deref(), Some("NoDoubleCharge"));
        assert_eq!(v.counterexample.len(), 2);
        assert_eq!(v.counterexample[1]["step"], 2);

        let dl_out = "Error: Deadlock reached.\nState 1: <Initial>\nstatus = \"Held\"\n5 states generated, 3 distinct states found";
        let d = parse_tlc_output(dl_out, "", 11, false);
        assert_eq!(d.status, "deadlock");
        assert_eq!(d.counterexample.len(), 1);
    }

    #[test]
    fn dot_to_mermaid_renders_valid_state_diagram() {
        let dot = r#"digraph DiskGraph {
node [shape=box];
edge [color=black];
"101" [label="status = \"Draft\"", style = filled];
"202" [label="status = \"Closed\""];
"101" -> "202" [label="Close"];
}"#;
        let (m, nodes, edges, trunc) = dot_to_mermaid_state_diagram(dot, 50);
        assert_eq!(nodes, 2);
        assert_eq!(edges, 1);
        assert!(!trunc);
        assert!(m.starts_with("stateDiagram-v2"));
        assert!(!m.contains("state \"node\""));
        assert!(!m.contains("state \"edge\""));
        assert!(m.contains("[*] --> s0"));
        assert!(m.contains("s0 --> s1 : Close"));
    }

    #[test]
    fn dot_to_mermaid_view_projection_and_bfs_truncation_keep_connected_graph() {
        let dot = r#"digraph DiskGraph {
"-900" [label="hrStatus = \"Submitted\"\nmdExists = FALSE\nnoise = 1", style = filled];
"-100" [label="hrStatus = \"Submitted\"\nmdExists = FALSE\nnoise = 2"];
"500" [label="hrStatus = \"Accepted\"\nmdExists = TRUE\nnoise = 1"];
"999" [label="hrStatus = \"Closed\"\nmdExists = TRUE\nnoise = 1"];
"-900" -> "-100" [label="Retry"];
"-900" -> "500" [label="Accept"];
"-100" -> "500" [label="Accept"];
"500" -> "999" [label="Close"];
}"#;
        let view = vec!["hrStatus".to_string(), "mdExists".to_string()];
        let (m, nodes, edges, trunc) = dot_to_mermaid_state_diagram_with_view(dot, 20, &view);
        assert_eq!(nodes, 3);
        assert!(!trunc);
        assert!(edges >= 2);
        assert!(m.contains("hrStatus='Submitted' | mdExists=FALSE"));
        assert!(m.contains("hrStatus='Accepted' | mdExists=TRUE"));
        assert!(m.contains("[*] --> s0"));

        // Kiểm tra BFS truncation từ initial node luôn giữ trạng thái đầu tiên và hàng xóm trực tiếp
        let (m2, nodes2, edges2, trunc2) = dot_to_mermaid_state_diagram_with_view(dot, 2, &view);
        assert_eq!(nodes2, 2);
        assert_eq!(edges2, 2);
        assert!(trunc2);
        assert!(m2.contains("[*] --> s0"));
    }

    #[test]
    fn parse_tlc_output_detects_temporal_violation_and_covered_matches_index() {
        let temp_out = "Error: Temporal properties were violated.\nState 1: <Init>\nstatus = \"NeedsReview\"\n10 states generated, 4 distinct states found";
        let t = parse_tlc_output(temp_out, "", 13, false);
        assert_eq!(t.status, "temporal_violation");
        assert_eq!(t.counterexample.len(), 1);

        let root = temp_workdir("cogain-spec-covered");
        fs::create_dir_all(root.join(".planning/formal-specs")).unwrap();
        fs::write(
            root.join(".planning/formal-specs/index.json"),
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "flows": [{
                    "id": "insurance-accept",
                    "model": ".planning/formal-specs/InsuranceAccept.tla",
                    "config": ".planning/formal-specs/InsuranceAccept.cfg",
                    "covered_files": ["backend/src/Services/HR/HR.Services/Implement/HR/EmploymentInsuranceDeclaration/EmploymentInsuranceDeclarationService.cs"],
                    "mode": "warn",
                    "invariants": ["NoOrphanWorkItem"]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let res = match_covered_flows(
            &root,
            &["backend/src/Services/HR/HR.Services/Implement/HR/EmploymentInsuranceDeclaration/EmploymentInsuranceDeclarationService.cs".to_string()],
        );
        let _ = fs::remove_dir_all(&root);
        assert_eq!(res["matched"].as_array().map(|a| a.len()), Some(1));
        assert_eq!(res["matched"][0]["id"], "insurance-accept");
    }
}

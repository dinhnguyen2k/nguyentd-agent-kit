use crate::common::{resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_OK, EXIT_POLICY_DENY};
use crate::guard::evaluate_boundary_checks;
use crate::guard::GuardOptions;
use crate::ui_audit::{audit_tsx_ux_with_options, format_findings_compact};
use crate::ui_evidence::validate_ui_evidence_files;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const WORKFLOW_STATE_REL: &str = ".agent/scratch/.runtime/workflow-state.json";
pub const LSP_CIRCUIT_REL: &str = ".agent/scratch/.runtime/lsp-circuit.json";
pub const STATE_TTL_MS: u128 = 24 * 60 * 60 * 1000;
pub const LSP_CIRCUIT_TTL_MS: u128 = 4 * 60 * 1000;
pub const LSP_PROBE_TIMEOUT_MS: u64 = 30 * 1000;

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn normalize_slash(s: &str) -> String {
    s.replace('\\', "/").trim().to_string()
}

pub fn split_apply_patch_into_file_checks(text: &str) -> Vec<Value> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut checks: Vec<Value> = Vec::new();

    // V4A style: *** Update File: path / *** Add File: path / *** Delete File: path
    let mut cur_file: Option<String> = None;
    let mut added_lines: Vec<String> = Vec::new();
    let mut is_v4a = false;

    for line in text.lines() {
        if let Some(p) = line
            .strip_prefix("*** Update File:")
            .or_else(|| line.strip_prefix("*** Add File:"))
            .or_else(|| line.strip_prefix("*** Delete File:"))
            .or_else(|| line.strip_prefix("*** Move to:"))
        {
            is_v4a = true;
            if let Some(prev) = cur_file.take() {
                checks.push(json!({
                    "tool_name": "Write",
                    "tool_input": {
                        "file_path": prev,
                        "new_content": added_lines.join("\n")
                    }
                }));
                added_lines.clear();
            }
            let cleaned = p.trim().to_string();
            if !cleaned.is_empty() {
                cur_file = Some(cleaned);
            }
            continue;
        }
        if is_v4a && cur_file.is_some() {
            if line.starts_with("*** End Patch") {
                if let Some(prev) = cur_file.take() {
                    checks.push(json!({
                        "tool_name": "Write",
                        "tool_input": {
                            "file_path": prev,
                            "new_content": added_lines.join("\n")
                        }
                    }));
                    added_lines.clear();
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix('+') {
                if !rest.starts_with("++") {
                    added_lines.push(rest.to_string());
                }
            }
        }
    }
    if let Some(prev) = cur_file.take() {
        checks.push(json!({
            "tool_name": "Write",
            "tool_input": {
                "file_path": prev,
                "new_content": added_lines.join("\n")
            }
        }));
    }
    if !checks.is_empty() {
        return checks;
    }

    // Unified diff fallback (`+++ b/path`)
    let mut uni_file: Option<String> = None;
    let mut uni_added: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("+++ ") {
            if let Some(prev) = uni_file.take() {
                checks.push(json!({
                    "tool_name": "Write",
                    "tool_input": {
                        "file_path": prev,
                        "new_content": uni_added.join("\n")
                    }
                }));
                uni_added.clear();
            }
            let clean = p
                .trim()
                .strip_prefix("b/")
                .unwrap_or(p.trim())
                .to_string();
            if !clean.is_empty() && clean != "/dev/null" {
                uni_file = Some(clean);
            }
            continue;
        }
        if uni_file.is_some() {
            if let Some(rest) = line.strip_prefix('+') {
                if !rest.starts_with("++") {
                    uni_added.push(rest.to_string());
                }
            }
        }
    }
    if let Some(prev) = uni_file.take() {
        checks.push(json!({
            "tool_name": "Write",
            "tool_input": {
                "file_path": prev,
                "new_content": uni_added.join("\n")
            }
        }));
    }
    checks
}

pub fn normalize_tool_checks(tool_name: &str, tool_input: &Value, cwd: &Path) -> Vec<Value> {
    let mut checks = Vec::new();
    let Some(obj) = tool_input.as_object() else {
        return checks;
    };

    if matches!(
        tool_name,
        "Bash" | "bash" | "RunCommand" | "run_command" | "shell"
    ) {
        if let Some(cmd) = obj.get("command").or_else(|| obj.get("CommandLine")).and_then(|v| v.as_str()) {
            if !cmd.trim().is_empty() {
                checks.push(json!({
                    "tool_name": "Bash",
                    "tool_input": { "command": cmd }
                }));
            }
        }
        return checks;
    }

    if tool_name == "apply_patch" || tool_name == "edit" {
        if let Some(patch_str) = obj
            .get("patch")
            .or_else(|| obj.get("input"))
            .or_else(|| obj.get("diff"))
            .and_then(|v| v.as_str())
        {
            let mut parsed = split_apply_patch_into_file_checks(patch_str);
            for chk in &mut parsed {
                if let Some(fp) = chk["tool_input"]["file_path"].as_str().map(|s| s.to_string()) {
                    let abs = if Path::new(&fp).is_absolute() {
                        PathBuf::from(&fp)
                    } else {
                        cwd.join(&fp)
                    };
                    chk["tool_input"]["file_path"] = json!(abs.to_string_lossy());
                }
            }
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }

    let path_val = obj
        .get("file_path")
        .or_else(|| obj.get("TargetFile"))
        .or_else(|| obj.get("path"))
        .or_else(|| obj.get("AbsolutePath"))
        .and_then(|v| v.as_str());

    if let Some(raw_p) = path_val {
        let abs = if Path::new(raw_p).is_absolute() {
            PathBuf::from(raw_p)
        } else {
            cwd.join(raw_p)
        };
        let mut new_content = obj
            .get("new_content")
            .or_else(|| obj.get("content"))
            .or_else(|| obj.get("CodeContent"))
            .or_else(|| obj.get("Replacement"))
            .or_else(|| obj.get("new_string"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        if new_content.is_none() {
            if let Some(chunks) = obj.get("ReplacementChunks").and_then(|v| v.as_array()) {
                let mut combined = Vec::new();
                for ch in chunks {
                    if let Some(rc) = ch.get("ReplacementContent").and_then(|v| v.as_str()) {
                        combined.push(rc.to_string());
                    }
                }
                if !combined.is_empty() {
                    new_content = Some(combined.join("\n"));
                }
            }
        }

        let mut ti = serde_json::Map::new();
        ti.insert("file_path".to_string(), json!(abs.to_string_lossy()));
        if let Some(nc) = new_content {
            ti.insert("new_content".to_string(), json!(nc));
        }
        if let Some(sl) = obj.get("StartLine").or_else(|| obj.get("start_line")).cloned() {
            ti.insert("StartLine".to_string(), sl);
        }
        if let Some(el) = obj.get("EndLine").or_else(|| obj.get("end_line")).cloned() {
            ti.insert("EndLine".to_string(), el);
        }
        checks.push(json!({
            "tool_name": "Write",
            "tool_input": Value::Object(ti)
        }));
    }

    checks
}

pub fn build_changed_lines_map_from_checks(
    root: &Path,
    checks: &[Value],
) -> HashMap<String, HashSet<usize>> {
    let mut map: HashMap<String, HashSet<usize>> = HashMap::new();
    for chk in checks {
        let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) else {
            continue;
        };
        let sl = chk
            .pointer("/tool_input/StartLine")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let el = chk
            .pointer("/tool_input/EndLine")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        if let (Some(s), Some(e)) = (sl, el) {
            let abs = if Path::new(fp).is_absolute() {
                PathBuf::from(fp)
            } else {
                root.join(fp)
            };
            let rel = to_posix_rel(root, &abs);
            let set = map.entry(rel).or_default();
            let lo = s.min(e);
            let hi = s.max(e).saturating_add(5);
            for ln in lo..=hi {
                set.insert(ln);
            }
        }
    }
    map
}

pub fn run_post_edit_tsx_ux_check(
    root: &Path,
    checks: &[Value],
    changed_lines: Option<&HashMap<String, HashSet<usize>>>,
) -> Option<String> {
    let mut tsx_paths: Vec<String> = Vec::new();
    for chk in checks {
        if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
            let lower = fp.to_ascii_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") {
                tsx_paths.push(fp.to_string());
            }
        }
    }
    if tsx_paths.is_empty() {
        return None;
    }
    let audit = audit_tsx_ux_with_options(root, &tsx_paths, changed_lines, true, 5);
    let compact = format_findings_compact(&audit, 5);
    if compact.is_empty() {
        None
    } else {
        Some(compact)
    }
}

// ===== Session State Store =====

fn state_path(root: &Path) -> PathBuf {
    root.join(WORKFLOW_STATE_REL)
}

fn read_all_sessions(root: &Path) -> Value {
    let p = state_path(root);
    let Ok(raw) = fs::read_to_string(&p) else {
        return json!({ "sessions": {} });
    };
    let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "sessions": {} }));
    let now = now_ms();
    if let Some(sess) = val.get_mut("sessions").and_then(|v| v.as_object_mut()) {
        let stale_keys: Vec<String> = sess
            .iter()
            .filter_map(|(k, v)| {
                let ts = v.get("updatedAt").and_then(|x| x.as_u64()).unwrap_or(0) as u128;
                if ts > 0 && now.saturating_sub(ts) > STATE_TTL_MS {
                    Some(k.clone())
                } else {
                    None
                }
            })
            .collect();
        for k in stale_keys {
            sess.remove(&k);
        }
    } else {
        val["sessions"] = json!({});
    }
    val
}

fn write_all_sessions(root: &Path, data: &Value) {
    let p = state_path(root);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = p.with_extension(format!("json.{}.tmp", std::process::id()));
    if let Ok(mut f) = OpenOptions::new().create(true).truncate(true).write(true).open(&tmp) {
        let _ = f.write_all(serde_json::to_string_pretty(data).unwrap().as_bytes());
        let _ = f.write_all(b"\n");
        let _ = fs::rename(&tmp, &p);
    }
}

fn ensure_session<'a>(data: &'a mut Value, session_id: &str) -> &'a mut serde_json::Map<String, Value> {
    let sid = if session_id.trim().is_empty() {
        "default"
    } else {
        session_id.trim()
    };
    if !data.get("sessions").map(|v| v.is_object()).unwrap_or(false) {
        data["sessions"] = json!({});
    }
    let sessions = data.get_mut("sessions").unwrap().as_object_mut().unwrap();
    let entry = sessions.entry(sid.to_string()).or_insert_with(|| {
        json!({
            "sessionId": sid,
            "updatedAt": now_ms() as u64,
            "dirtyFiles": [],
            "frontendEdited": false,
            "backendEdited": false,
            "dispatchedAgents": [],
            "completedSlices": [],
            "todoOpenCount": 0,
            "planDir": null,
            "continuationArmed": false,
            "uiEvidencePaths": [],
            "userPrompt": ""
        })
    });
    entry["updatedAt"] = json!(now_ms() as u64);
    entry.as_object_mut().unwrap()
}

pub fn record_session_edit(root: &Path, session_id: &str, file_path: &str) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    let abs = if Path::new(file_path).is_absolute() {
        PathBuf::from(file_path)
    } else {
        root.join(file_path)
    };
    let rel = to_posix_rel(root, &abs);
    if rel.starts_with("frontend/") {
        sess.insert("frontendEdited".to_string(), json!(true));
    }
    if rel.starts_with("backend/") {
        sess.insert("backendEdited".to_string(), json!(true));
    }
    let dirty = sess.entry("dirtyFiles").or_insert_with(|| json!([]));
    if let Some(arr) = dirty.as_array_mut() {
        if !arr.iter().any(|v| v.as_str() == Some(&rel)) {
            arr.push(json!(rel));
        }
    }
    write_all_sessions(root, &data);
}

pub fn mark_session_files_checked(root: &Path, session_id: &str, checked_paths: Option<&[String]>) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    if let Some(paths) = checked_paths {
        let clean: HashSet<String> = paths
            .iter()
            .map(|p| {
                let abs = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    root.join(p)
                };
                to_posix_rel(root, &abs)
            })
            .collect();
        if let Some(arr) = sess.get_mut("dirtyFiles").and_then(|v| v.as_array_mut()) {
            arr.retain(|v| v.as_str().map(|s| !clean.contains(s)).unwrap_or(true));
        }
    } else {
        sess.insert("dirtyFiles".to_string(), json!([]));
    }
    write_all_sessions(root, &data);
}

pub fn record_session_dispatch(
    root: &Path,
    session_id: &str,
    agent_name: &str,
    contract_ref: Option<&str>,
) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    let arr = sess
        .entry("dispatchedAgents")
        .or_insert_with(|| json!([]))
        .as_array_mut();
    if let Some(list) = arr {
        list.push(json!({
            "agent": agent_name,
            "contractRef": contract_ref,
            "at": now_ms() as u64
        }));
    }
    write_all_sessions(root, &data);
}

pub fn reset_session_turn_counters(root: &Path, session_id: &str, user_prompt: Option<&str>) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    sess.insert("continuationArmed".to_string(), json!(false));
    if let Some(p) = user_prompt {
        sess.insert("userPrompt".to_string(), json!(p));
    }
    write_all_sessions(root, &data);
}

pub fn update_session_todo_state(root: &Path, session_id: &str, open_count: usize) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    sess.insert("todoOpenCount".to_string(), json!(open_count));
    write_all_sessions(root, &data);
}

pub fn record_session_slice_completed(root: &Path, session_id: &str, slice_ref: &str) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    if let Some(arr) = sess
        .entry("completedSlices")
        .or_insert_with(|| json!([]))
        .as_array_mut()
    {
        if !arr.iter().any(|v| v.as_str() == Some(slice_ref)) {
            arr.push(json!(slice_ref));
        }
    }
    write_all_sessions(root, &data);
}

pub fn arm_session_continuation(root: &Path, session_id: &str, armed: bool) {
    let mut data = read_all_sessions(root);
    let sess = ensure_session(&mut data, session_id);
    sess.insert("continuationArmed".to_string(), json!(armed));
    write_all_sessions(root, &data);
}

pub fn get_compaction_summary(root: &Path, session_id: &str) -> String {
    let data = read_all_sessions(root);
    let Some(sess) = data.pointer(&format!("/sessions/{session_id}")) else {
        return String::new();
    };
    let dirty = sess
        .get("dirtyFiles")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let dispatches = sess
        .get("dispatchedAgents")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    format!("[cogain-lifecycle] dirtyFiles={dirty}, dispatches={dispatches}")
}

pub fn inspect_plan_dir_remaining(
    root: &Path,
    plan_dir: &str,
    completed_refs: &[String],
    dispatched_refs: &[String],
) -> Vec<String> {
    let abs = if Path::new(plan_dir).is_absolute() {
        PathBuf::from(plan_dir)
    } else {
        root.join(plan_dir)
    };
    if !abs.is_dir() {
        return Vec::new();
    }
    let completed: HashSet<String> = completed_refs.iter().cloned().collect();
    let dispatched: HashSet<String> = dispatched_refs.iter().cloned().collect();
    let mut remaining = Vec::new();
    if let Ok(rd) = fs::read_dir(&abs) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with("TASK-") && name.ends_with(".md") {
                let rel = to_posix_rel(root, &ent.path());
                if !completed.contains(&rel) && !dispatched.contains(&rel) {
                    remaining.push(rel);
                }
            }
        }
    }
    remaining.sort();
    remaining
}

// ===== Stop Gates =====

fn strip_fenced_blocks(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut fence_ch = b'`';
    let mut fence_len = 0usize;

    for line in text.lines() {
        let trimmed = line.trim_start_matches(' ');
        let leading_spaces = line.len() - trimmed.len();
        if !in_fence {
            if leading_spaces <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
                let ch = trimmed.as_bytes()[0];
                let count = trimmed.bytes().take_while(|&b| b == ch).count();
                if count >= 3 {
                    let info = &trimmed[count..];
                    if ch == b'~' || !info.contains('`') {
                        in_fence = true;
                        fence_ch = ch;
                        fence_len = count;
                        continue;
                    }
                }
            }
            out.push(line);
        } else if leading_spaces <= 3 {
            let count = trimmed.bytes().take_while(|&b| b == fence_ch).count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                in_fence = false;
            }
        }
    }
    out.join("\n")
}

pub fn evaluate_main_stop_gate(
    root: &Path,
    session_id: &str,
    assistant_text: &str,
    stop_hook_active: bool,
) -> Option<String> {
    if stop_hook_active {
        return None;
    }
    let data = read_all_sessions(root);
    let sess = data
        .pointer(&format!("/sessions/{session_id}"))
        .cloned()
        .unwrap_or_else(|| json!({}));

    let stripped = strip_fenced_blocks(assistant_text);
    let frontend_edited = sess
        .get("frontendEdited")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // Check UI_GATE: PASS claim vs actual evidence file if user prompt or frontend changes require visual gate
    let claims_ui_gate = Regex::new(r"(?im)^\s*UI_GATE\s*:\s*PASS\b")
        .unwrap()
        .is_match(&stripped);
    if claims_ui_gate && frontend_edited {
        let ev_paths: Vec<String> = sess
            .get("uiEvidencePaths")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if !ev_paths.is_empty() {
            if let Err(errs) = validate_ui_evidence_files(root, &ev_paths) {
                return Some(format!(
                    "[stop-gate] Khẳng định `UI_GATE: PASS` không hợp lệ: {}",
                    errs.join("; ")
                ));
            }
        }
    }

    let open_todos = sess
        .get("todoOpenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if open_todos > 0 && sess.get("continuationArmed").and_then(|v| v.as_bool()) == Some(true) {
        return Some(format!(
            "[stop-gate] Còn {open_todos} mục todo đang mở; tiếp tục xử lý hoặc đóng gọn trước khi kết thúc."
        ));
    }
    None
}

pub fn check_subagent_stop_gate(
    root: &Path,
    agent_name: &str,
    session_id: &str,
    output_text: &str,
) -> Option<String> {
    let data = read_all_sessions(root);
    let sess = data
        .pointer(&format!("/sessions/{session_id}"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let dirty_len = sess
        .get("dirtyFiles")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    if agent_name == "verifier" && dirty_len > 0 {
        return Some("[subagent-stop-gate] Verifier không được để lại file dirty.".to_string());
    }
    let stripped = strip_fenced_blocks(output_text);
    let claims_ui = Regex::new(r"(?im)^\s*UI_GATE\s*:\s*PASS\b")
        .unwrap()
        .is_match(&stripped);
    if claims_ui {
        let ev_dir = root.join(".agent/reports/ui-evidence");
        if !ev_dir.exists() {
            return Some(
                "[subagent-stop-gate] Chưa có bằng chứng trong `.agent/reports/ui-evidence/` cho `UI_GATE: PASS`."
                    .to_string(),
            );
        }
    }
    None
}

// ===== Warm LSP Circuit Breaker + TCP Client =====

pub fn check_lsp_circuit(root: &Path) -> Value {
    let p = root.join(LSP_CIRCUIT_REL);
    let Ok(raw) = fs::read_to_string(&p) else {
        return json!({ "state": "CLOSED", "failures": 0 });
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return json!({ "state": "CLOSED", "failures": 0 });
    };
    let state = val.get("state").and_then(|v| v.as_str()).unwrap_or("CLOSED");
    let opened_at = val.get("openedAt").and_then(|v| v.as_u64()).unwrap_or(0) as u128;
    if state == "OPEN" && opened_at > 0 && now_ms().saturating_sub(opened_at) > LSP_CIRCUIT_TTL_MS {
        return json!({ "state": "HALF_OPEN", "failures": val["failures"] });
    }
    val
}

pub fn record_lsp_outcome(root: &Path, ok: bool, reason: Option<&str>) {
    let p = root.join(LSP_CIRCUIT_REL);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut cur = check_lsp_circuit(root);
    let next = if ok {
        json!({ "state": "CLOSED", "failures": 0, "updatedAt": now_ms() as u64 })
    } else {
        let fails = cur.get("failures").and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        let state = if fails >= 2 { "OPEN" } else { "HALF_OPEN" };
        cur["state"] = json!(state);
        cur["failures"] = json!(fails);
        cur["lastError"] = json!(reason.unwrap_or("lsp-error"));
        cur["openedAt"] = json!(now_ms() as u64);
        cur["updatedAt"] = json!(now_ms() as u64);
        cur
    };
    let _ = fs::write(&p, format!("{}\n", serde_json::to_string_pretty(&next).unwrap()));
}

pub fn query_warm_lsp_check(root: &Path, files: &[String]) -> Result<Value, String> {
    let circuit = check_lsp_circuit(root);
    if circuit.get("state").and_then(|v| v.as_str()) == Some("OPEN") {
        return Err("LSP circuit OPEN".to_string());
    }
    let port: u16 = std::env::var("COGAIN_LSP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(48991);
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(400))
        .map_err(|e| format!("warm lsp unreachable: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(LSP_PROBE_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(3000)));

    let body = serde_json::to_string(&json!({
        "root": root.to_string_lossy(),
        "files": files
    }))
    .unwrap();
    let req = format!(
        "POST /check HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut resp_bytes = Vec::new();
    stream.read_to_end(&mut resp_bytes).map_err(|e| e.to_string())?;
    let resp_str = String::from_utf8_lossy(&resp_bytes);
    let json_body = resp_str
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(&resp_str);
    let val: Value = serde_json::from_str(json_body).map_err(|e| e.to_string())?;
    record_lsp_outcome(root, true, None);
    Ok(val)
}

pub fn format_warm_lsp_errors(lsp_resp: &Value, limit: usize) -> String {
    let Some(errs) = lsp_resp.get("errors").and_then(|v| v.as_array()) else {
        return String::new();
    };
    if errs.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = errs
        .iter()
        .take(limit)
        .map(|e| {
            let file = e.get("file").and_then(|v| v.as_str()).unwrap_or("");
            let line = e.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
            let msg = e.get("message").and_then(|v| v.as_str()).unwrap_or("");
            format!("- {file}:{line}: {msg}")
        })
        .collect();
    lines.join("\n")
}

// ===== Staged Diff Gate =====

pub fn evaluate_staged_diff(root: &Path) -> Result<Vec<String>, String> {
    let root_s = root.to_string_lossy().to_string();
    let out = Command::new("git")
        .args(["-C", &root_s, "diff", "--cached", "--name-only", "--diff-filter=ACM"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("Không đọc được `git diff --cached`".to_string());
    }
    let files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| normalize_slash(s))
        .filter(|s| !s.is_empty())
        .collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let opts = GuardOptions {
        root: Some(root.to_path_buf()),
        ..Default::default()
    };
    let mut violations = Vec::new();
    let mut tsx_files = Vec::new();
    for rel in &files {
        let abs = root.join(rel);
        let content = fs::read_to_string(&abs).unwrap_or_default();
        let chk = json!({
            "tool_name": "Write",
            "tool_input": {
                "file_path": abs.to_string_lossy(),
                "new_content": content
            }
        });
        if let Some(reason) = evaluate_boundary_checks(&[chk], &opts) {
            violations.push(format!("{rel}: {reason}"));
        }
        let lower = rel.to_ascii_lowercase();
        if lower.ends_with(".tsx") || lower.ends_with(".jsx") {
            tsx_files.push(rel.clone());
        }
    }
    if !tsx_files.is_empty() {
        let ui_res = audit_tsx_ux_with_options(root, &tsx_files, None, true, 10);
        if let Some(arr) = ui_res.get("findings").and_then(|v| v.as_array()) {
            for f in arr {
                if f.get("severity").and_then(|v| v.as_str()) == Some("broken") {
                    violations.push(format!(
                        "{}:{} ({}): {}",
                        f["file"].as_str().unwrap_or(""),
                        f["line"].as_u64().unwrap_or(0),
                        f["rule_id"].as_str().unwrap_or(""),
                        f["message"].as_str().unwrap_or("")
                    ));
                }
            }
        }
    }
    let _ = BTreeSet::<String>::new();
    Ok(violations)
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast lifecycle - Kiểm tra staged diff, LSP circuit & session state\n\nDùng:\n  cogain-fast lifecycle [--root <dir>] [--check-staged | --circuit-status]"
        );
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut check_staged = false;
    let mut circuit_status = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--check-staged" => check_staged = true,
            "--circuit-status" => circuit_status = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("{msg}");
            return code;
        }
    };

    if circuit_status {
        println!(
            "{}",
            serde_json::to_string_pretty(&check_lsp_circuit(&root)).unwrap()
        );
        return EXIT_OK;
    }

    if check_staged {
        match evaluate_staged_diff(&root) {
            Ok(v) if v.is_empty() => return EXIT_OK,
            Ok(v) => {
                for item in v {
                    eprintln!("✖ {item}");
                }
                return EXIT_POLICY_DENY;
            }
            Err(e) => {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({ "ok": true, "circuit": check_lsp_circuit(&root) }))
            .unwrap()
    );
    EXIT_OK
}

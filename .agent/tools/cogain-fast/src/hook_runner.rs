use crate::common::{resolve_target_root, to_posix_rel, EXIT_OK};
use crate::contracts::prepare_dispatch_assignment;
use crate::guard::{evaluate_boundary_checks_detailed, GuardOptions};
use crate::lifecycle::{
    arm_session_continuation, bind_session_parent, build_changed_lines_map_from_checks,
    check_lsp_circuit, check_subagent_stop_gate, detect_recent_other_sessions,
    drain_session_notices, enqueue_session_notices, evaluate_main_stop_gate,
    format_warm_lsp_errors, get_compaction_summary, inspect_plan_dir_remaining,
    mark_session_files_checked, normalize_tool_checks, query_warm_lsp_check, record_lsp_outcome,
    record_main_direct_edit, record_session_bg_task, record_session_check_outcome,
    record_session_dispatch, record_session_edit, record_session_slice_completed,
    record_session_swarm_active, record_session_ui_evidence, reset_session_turn_counters,
    run_post_edit_tsx_ux_check, safe_session_filename, update_session_todo_state, CheckOutcome,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const AGY_SESSIONS_REL: &str = ".agent/scratch/.runtime/agy-sessions.json";
const AGY_SESSIONS_DIR_REL: &str = ".agent/scratch/.runtime/agy-sessions";
const AGY_SESSION_TTL_MS: u128 = 16 * 60 * 60 * 1000;

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn find_repo_root_from(start: Option<&str>) -> Option<PathBuf> {
    if let Some(s) = start {
        if !s.trim().is_empty() {
            let mut cur = PathBuf::from(s);
            if cur.is_file() {
                cur.pop();
            }
            for _ in 0..16 {
                if cur.join(".agent/contracts/agent-registry.json").exists() {
                    return Some(cur);
                }
                if !cur.pop() {
                    break;
                }
            }
        }
    }
    resolve_target_root(None).ok()
}

fn infer_role_from_swarm_name(name: &str, brief: &str) -> Option<&'static str> {
    let n = name.trim().to_ascii_lowercase();
    if !n.is_empty() {
        if n == "verifier"
            || n.starts_with("verifier-")
            || n.starts_with("ver-")
            || n.starts_with("verify-")
            || (n.starts_with("ver")
                && n[3..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        {
            return Some("verifier");
        }
        if n == "test-author"
            || n.starts_with("test-author-")
            || n.starts_with("test-")
            || n.starts_with("tests-")
            || (n.starts_with("test")
                && n[4..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
            || (n.starts_with("ta")
                && n[2..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        {
            return Some("test-author");
        }
        if n == "researcher"
            || n.starts_with("research-")
            || (n.starts_with("res")
                && n[3..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
            || (n.starts_with("gap")
                && n[3..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
            || (n.starts_with("exp")
                && n[3..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        {
            return Some("researcher");
        }
        if n == "reviewer"
            || n == "code-reviewer"
            || n.starts_with("review-")
            || (n.starts_with("rev")
                && n[3..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
            || n.starts_with("risk")
            || n.starts_with("audit")
        {
            return Some("reviewer");
        }
        if n == "backend-specialist"
            || n.starts_with("backend-")
            || n.starts_with("be-")
            || (n.starts_with("be")
                && n[2..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        {
            return Some("backend-specialist");
        }
        if n == "frontend-specialist"
            || n.starts_with("frontend-")
            || n.starts_with("fe-")
            || (n.starts_with("fe")
                && n[2..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        {
            return Some("frontend-specialist");
        }
    }
    let head: String = brief.chars().take(1200).collect::<String>().to_ascii_lowercase();
    static ROLE_TAG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let role_re = ROLE_TAG_RE.get_or_init(|| Regex::new(r"\[role:\s*([a-z-]+)\]").unwrap());
    if let Some(cap) = role_re.captures(&head) {
        return match &cap[1] {
            "backend-specialist" => Some("backend-specialist"),
            "frontend-specialist" => Some("frontend-specialist"),
            "test-author" => Some("test-author"),
            "verifier" => Some("verifier"),
            "researcher" => Some("researcher"),
            "reviewer" | "code-reviewer" => Some("reviewer"),
            _ => None,
        };
    }
    None
}

fn read_transcript_head_lines(
    path: &Path,
    max_lines: usize,
    max_total_bytes: usize,
) -> Vec<String> {
    let Ok(f) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut reader = BufReader::new(f);
    let mut lines = Vec::new();
    let mut total_bytes = 0usize;
    for _ in 0..max_lines {
        let mut line = String::new();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        total_bytes = total_bytes.saturating_add(n);
        let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
        if !trimmed.is_empty() {
            lines.push(trimmed);
        }
        if total_bytes >= max_total_bytes {
            break;
        }
    }
    lines
}

fn agy_conv_path(root: &Path, conv_id: &str) -> PathBuf {
    root.join(AGY_SESSIONS_DIR_REL)
        .join(format!("{}.json", safe_session_filename(conv_id)))
}

fn load_agy_conv_state(root: &Path, conv_id: &str) -> Value {
    let cid = conv_id.trim();
    if cid.is_empty() {
        return json!({ "usedSwarmNames": [] });
    }
    let now = now_ms();
    let p = agy_conv_path(root, cid);
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if val.is_object() {
                let ts = val.get("updatedAt").and_then(|x| x.as_u64()).unwrap_or(0) as u128;
                if ts > 0 && now.saturating_sub(ts) > AGY_SESSION_TTL_MS {
                    let _ = fs::remove_file(&p);
                    return json!({ "usedSwarmNames": [] });
                }
                return val;
            }
        }
    }
    // Legacy fallback from shared agy-sessions.json
    let legacy_p = root.join(AGY_SESSIONS_REL);
    if let Ok(raw) = fs::read_to_string(&legacy_p) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let mut out = val
                .pointer(&format!("/conversations/{cid}"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(names) = val.pointer(&format!("/usedSwarmNames/{cid}/names")).cloned() {
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("usedSwarmNames".to_string(), names);
                }
            }
            let ts = out.get("updatedAt").and_then(|x| x.as_u64()).unwrap_or(0) as u128;
            if !(ts > 0 && now.saturating_sub(ts) > AGY_SESSION_TTL_MS) && !out.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                return out;
            }
        }
    }
    json!({ "usedSwarmNames": [] })
}

fn save_agy_conv_state(root: &Path, conv_id: &str, val: &Value) {
    let p = agy_conv_path(root, conv_id);
    let mut bytes = serde_json::to_vec_pretty(val).unwrap_or_default();
    bytes.push(b'\n');
    let _ = crate::common::atomic_write_bytes(&p, &bytes);
}

fn agy_conv_lock_path(root: &Path, conv_id: &str) -> PathBuf {
    root.join(AGY_SESSIONS_DIR_REL)
        .join(format!(".{}.lock", safe_session_filename(conv_id)))
}

fn mutate_agy_conv_state<F, R>(root: &Path, conv_id: &str, f: F) -> R
where
    F: FnOnce(&mut Map<String, Value>) -> R,
{
    let lock_p = agy_conv_lock_path(root, conv_id);
    let _guard = crate::common::acquire_file_lock(&lock_p, 2_000, 15_000).ok();
    let mut state = load_agy_conv_state(root, conv_id);
    if !state.is_object() {
        state = json!({ "usedSwarmNames": [] });
    }
    let out = f(state.as_object_mut().unwrap());
    save_agy_conv_state(root, conv_id, &state);
    out
}

fn cache_agy_conv_role(root: &Path, conv_id: &str, role: &str, worker_name: Option<&str>) {
    mutate_agy_conv_state(root, conv_id, |obj| {
        obj.insert("role".to_string(), json!(role));
        obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
        if let Some(wn) = worker_name {
            obj.insert("workerName".to_string(), json!(wn));
        }
    });
}

fn clean_agy_transcript_arg_str(val: Option<&Value>) -> String {
    let Some(raw) = val.and_then(|v| v.as_str()) else {
        return String::new();
    };
    if raw.starts_with('"') {
        if let Ok(decoded) = serde_json::from_str::<String>(raw) {
            return decoded;
        }
    }
    raw.trim_matches('"').to_string()
}

fn read_transcript_tail_lines(path: &Path, max_bytes: u64) -> Vec<String> {
    let Ok(mut f) = fs::File::open(path) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max_bytes {
        let _ = f.seek(SeekFrom::End(-(max_bytes as i64)));
    }
    let mut buf = String::new();
    if f.read_to_string(&mut buf).is_err() {
        return Vec::new();
    }
    let mut iter = buf.lines();
    if len > max_bytes {
        let _ = iter.next(); // bỏ dòng đầu có thể bị cắt dở giữa chừng
    }
    iter.map(|l| l.trim())
        .filter(|l| l.starts_with('{'))
        .map(|l| l.to_string())
        .collect()
}

pub(crate) fn infer_subagent_role_from_parent_lines(
    parent_lines: &[String],
    child_cid: &str,
    child_sys_content: &str,
) -> Option<String> {
    let mut pending_calls: std::collections::VecDeque<(String, String)> =
        std::collections::VecDeque::new();
    let mut all_invoke_calls: Vec<(String, String)> = Vec::new();
    let mut last_wave_roles: Vec<String> = Vec::new();

    for line in parent_lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
            "PLANNER_RESPONSE" => {
                pending_calls.clear();
                let mut wave_roles = Vec::new();
                if let Some(tcs) = v.get("tool_calls").and_then(|x| x.as_array()) {
                    for tc in tcs {
                        let tname = tc
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let args = tc.get("args");
                        let tn = clean_agy_transcript_arg_str(
                            args.and_then(|a| a.get("TypeName").or_else(|| a.get("typeName"))),
                        )
                        .to_ascii_lowercase();
                        let pr = clean_agy_transcript_arg_str(
                            args.and_then(|a| a.get("Prompt").or_else(|| a.get("prompt"))),
                        );
                        pending_calls.push_back((tname.clone(), tn.clone()));
                        if tname == "invoke_subagent" && is_known_role(&tn) {
                            wave_roles.push(tn.clone());
                            all_invoke_calls.push((tn, pr));
                        }
                    }
                }
                if !wave_roles.is_empty() {
                    last_wave_roles = wave_roles;
                }
            }
            "GENERIC" => {
                if let Some((tname, tn)) = pending_calls.pop_front() {
                    if tname == "invoke_subagent" && is_known_role(&tn) && !child_cid.is_empty() {
                        let g_content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
                        if g_content.contains(child_cid) {
                            return Some(tn);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Pass 2: đối sánh tiền tố Prompt khi các lệnh invoke_subagent song song đang khởi chạy (trước khi GENERIC ghi xong)
    let child_body = child_sys_content
        .split_once("content=")
        .map(|(_, rest)| rest)
        .unwrap_or(child_sys_content)
        .trim_end()
        .strip_suffix("</SYSTEM_MESSAGE>")
        .unwrap_or(child_sys_content)
        .trim();
    let child_prefix: String = child_body.chars().take(80).collect();
    if child_prefix.chars().count() >= 12 {
        for (tn, pr) in all_invoke_calls.iter().rev() {
            let pr_prefix: String = pr.trim().chars().take(80).collect();
            if pr_prefix == child_prefix {
                return Some(tn.clone());
            }
        }
    }

    // Pass 3: nếu đợt invoke_subagent cuối cùng đồng nhất 1 TypeName duy nhất (ví dụ 3 backend-specialist song song)
    if !last_wave_roles.is_empty() {
        let first = &last_wave_roles[0];
        if last_wave_roles.iter().all(|r| r == first) {
            return Some(first.clone());
        }
    }
    None
}

fn resolve_role_and_parent_from_brain(
    brain_dir: &Path,
    child_cid: &str,
    transcript: &Path,
) -> (Option<String>, Option<(String, Option<String>)>) {
    static BOARD_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SENDER_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let board_re = BOARD_RE.get_or_init(|| {
        Regex::new(r"recorded on the board as #\d+ for @([a-z0-9_-]+)").unwrap()
    });
    let sender_re = SENDER_RE.get_or_init(|| {
        Regex::new(r"\bsender=([A-Za-z0-9_-]{4,128})\b").unwrap()
    });
    let mut detected_parent: Option<String> = None;
    for line in read_transcript_head_lines(transcript, 5, 256 * 1024) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let step_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if step_type == "USER_INPUT" {
            return (None, Some(("main".to_string(), None)));
        }
        if step_type == "SYSTEM_MESSAGE" {
            let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
            if detected_parent.is_none() {
                if let Some(sc) = sender_re.captures(content).and_then(|c| c.get(1)) {
                    let p = sc.as_str().to_string();
                    if p != child_cid && !p.contains('/') {
                        detected_parent = Some(p);
                    }
                }
            }
            if let Some(cap) = board_re.captures(content) {
                let wname = cap[1].to_string();
                if let Some(role) = infer_role_from_swarm_name(&wname, content) {
                    return (detected_parent, Some((role.to_string(), Some(wname))));
                }
            }
            if let Some(role) = infer_role_from_swarm_name("", content) {
                return (detected_parent, Some((role.to_string(), None)));
            }
            if let Some(ref pcid) = detected_parent {
                let parent_transcript = brain_dir
                    .join(pcid)
                    .join(".system_generated/logs/transcript.jsonl");
                let tail = read_transcript_tail_lines(&parent_transcript, 256 * 1024);
                if let Some(role) = infer_subagent_role_from_parent_lines(&tail, child_cid, content) {
                    return (detected_parent, Some((role, None)));
                }
            }
        }
    }
    (detected_parent, None)
}

#[cfg(test)]
fn resolve_role_from_transcript_path(transcript: &Path) -> Option<(String, Option<String>)> {
    let dummy_brain = transcript.parent().unwrap_or_else(|| Path::new("/nonexistent"));
    resolve_role_and_parent_from_brain(dummy_brain, "", transcript).1
}

fn resolve_agy_conversation_role(root: &Path, conv_id: &str) -> Option<String> {
    if conv_id.is_empty() {
        return None;
    }
    let state = load_agy_conv_state(root, conv_id);
    if let Some(cached) = state.get("role").and_then(|v| v.as_str()) {
        if cached == "main" {
            return None;
        }
        if is_known_role(cached) {
            if let Some(pcid) = state.get("parentCid").and_then(|v| v.as_str()) {
                bind_session_parent(root, conv_id, pcid);
            }
            return Some(cached.to_string());
        }
    }
    let home = std::env::var("HOME").ok()?;
    let brain_dir = PathBuf::from(home).join(".gemini/antigravity-cli/brain");
    let transcript = brain_dir
        .join(conv_id)
        .join(".system_generated/logs/transcript.jsonl");
    let (parent_opt, role_opt) =
        resolve_role_and_parent_from_brain(&brain_dir, conv_id, &transcript);
    if let Some(ref pcid) = parent_opt {
        bind_session_parent(root, conv_id, pcid);
    }
    match role_opt {
        Some((role, _)) if role == "main" => {
            cache_agy_conv_role(root, conv_id, "main", None);
            None
        }
        Some((role, wname)) => {
            mutate_agy_conv_state(root, conv_id, |obj| {
                obj.insert("role".to_string(), json!(&role));
                obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
                if let Some(ref wn) = wname {
                    obj.insert("workerName".to_string(), json!(wn));
                }
                if let Some(ref pcid) = parent_opt {
                    obj.insert("parentCid".to_string(), json!(pcid));
                }
            });
            Some(role)
        }
        None => None,
    }
}

fn record_hook_friction(root: &Path, kind: &str, role: &str, rule_id: &str, target: &str, summary: &str) {
    if std::env::var_os("COGAIN_GUARD_NO_LOG").is_some()
        || (cfg!(test) && !root.starts_with(std::env::temp_dir()))
    {
        return;
    }
    let reports_dir = root.join(".agent/reports");
    let _ = fs::create_dir_all(&reports_dir);
    let fric_path = reports_dir.join("agent-friction.jsonl");
    let keep_ok = fs::metadata(&fric_path)
        .map(|m| m.len() < 2 * 1024 * 1024)
        .unwrap_or(true);
    if !keep_ok {
        return;
    }
    let ts_iso = crate::common::now_iso_utc();
    let snip_target: String = target.chars().take(240).collect();
    let snip_summary: String = summary.chars().take(240).collect();
    let entry = json!({
        "v": 2,
        "ts": ts_iso,
        "kind": kind,
        "role": role,
        "rule_id": rule_id,
        "target": snip_target,
        "summary": snip_summary,
    });
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&fric_path) {
        let _ = writeln!(f, "{entry}");
    }
}

fn is_coding_specialist(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "backend-specialist" | "frontend-specialist" | "test-author"
    )
}

fn is_known_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "implementer"
            | "test-author"
            | "verifier"
            | "researcher"
            | "reviewer"
            | "code-reviewer"
            | "maintainer"
            | "backend-specialist"
            | "frontend-specialist"
    )
}

fn extract_agy_tool(payload: &Value) -> (String, Value) {
    if let Some(tc) = payload.get("toolCall").and_then(|v| v.as_object()) {
        let name = tc
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let args = tc.get("args").cloned().unwrap_or_else(|| json!({}));
        return (name, args);
    }
    let name = payload
        .get("tool_name")
        .or_else(|| payload.get("toolName"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let args = payload
        .get("tool_input")
        .or_else(|| payload.get("tool_info"))
        .or_else(|| payload.get("input"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    (name, args)
}

fn extract_contract_ref_and_ver(text: &str) -> (Option<String>, Option<u64>) {
    static REF_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static VER_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let ref_re = REF_RE.get_or_init(|| Regex::new(r"(?m)^contract_ref:[ \t]*(\S+)").unwrap());
    let ver_re =
        VER_RE.get_or_init(|| Regex::new(r"(?m)^contract_version:[ \t]*([1-9]\d*)").unwrap());
    let cref = ref_re
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let cver = ver_re
        .captures(text)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u64>().ok());
    (cref, cver)
}

fn check_dispatch_gate_text(root: &Path, text: &str) -> Result<(), String> {
    static FENCE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let (cref_opt, cver_opt) = extract_contract_ref_and_ver(text);
    let has_fence = FENCE_RE
        .get_or_init(|| Regex::new(r"(?m)^```(?:json[ \t]+)?dispatch-contract[ \t]*\r?$").unwrap())
        .is_match(text);
    if let (Some(cref), Some(cver)) = (cref_opt, cver_opt) {
        if !has_fence {
            let res = prepare_dispatch_assignment(
                root,
                &json!({ "contract_ref": cref, "contract_version": cver }),
            );
            if res["ok"].as_bool() != Some(true) {
                return Err(res["error"]
                    .as_str()
                    .unwrap_or("dispatch-contract invalid")
                    .to_string());
            }
            return Ok(());
        }
    }
    crate::dispatch_check::validate_coding_dispatch_brief_text(text)
}

fn compute_swarm_names(args: &Value) -> Vec<String> {
    let base = args
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() {
        return Vec::new();
    }
    let count = args
        .get("tasks")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .or_else(|| args.get("n").and_then(|v| v.as_u64()).map(|n| n as usize))
        .unwrap_or(1);
    if count <= 1 && args.get("tasks").is_none() && args.get("n").is_none() {
        vec![base]
    } else {
        (1..=count.max(1)).map(|k| format!("{base}-{k}")).collect()
    }
}

fn is_lsp_tool_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l == "lsp"
        || l.starts_with("mcp__lsp")
        || matches!(
            l.as_str(),
            "find_definition"
                | "find_references"
                | "rename_symbol"
                | "rename_symbol_strict"
                | "get_diagnostics"
                | "get_hover"
                | "find_workspace_symbols"
                | "find_implementation"
                | "prepare_call_hierarchy"
                | "get_incoming_calls"
                | "get_outgoing_calls"
        )
}

pub fn evaluate_agy_pre(payload: &Value) -> Value {
    let (tool_name, args) = extract_agy_tool(payload);
    if tool_name.trim().is_empty() {
        return json!({ "decision": "allow" });
    }
    let lower = tool_name.to_ascii_lowercase();
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let ws_s = payload
        .get("workspacePaths")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s).or_else(|| find_repo_root_from(ws_s)) else {
        return json!({ "decision": "allow" });
    };

    if is_lsp_tool_name(&lower) {
        let circ = check_lsp_circuit(&root);
        if circ.get("state").and_then(|v| v.as_str()) == Some("OPEN") {
            return json!({
                "decision": "deny",
                "reason": "[boundary-guard] LSP circuit breaker đang OPEN (server lỗi liên tiếp); hãy dùng `rg` hoặc chờ TTL 4 phút."
            });
        }
        return json!({ "decision": "allow" });
    }

    if lower == "invoke_subagent" {
        let ws_mode = args
            .get("workspace")
            .or_else(|| args.get("Workspace"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if ws_mode == "branch" {
            return json!({
                "decision": "deny",
                "reason": "[boundary-guard] Không dùng workspace: 'branch' vì tệp hook .agents/ bị gitignore nên bản clone độc lập thiếu hook bảo vệ."
            });
        }
        let tn = args
            .get("TypeName")
            .or_else(|| args.get("typeName"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let conv_id = payload
            .get("conversationId")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        let prompt = args
            .get("Prompt")
            .or_else(|| args.get("prompt"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if tn.eq_ignore_ascii_case("research") {
            let reason = "Không gọi subagent built-in 'research' (thiếu bộ luật và cổng Cogain). Hãy dùng TypeName: 'researcher' của Cogain.".to_string();
            record_hook_friction(&root, "dispatch-gate-deny", "main", "builtin-subagent-research", tn, &reason);
            return json!({
                "decision": "deny",
                "reason": format!("[boundary-guard] {reason}")
            });
        }
        if is_coding_specialist(tn) {
            if let Err(reason) = check_dispatch_gate_text(&root, prompt) {
                record_hook_friction(&root, "dispatch-gate-deny", "main", "dispatch-gate", tn, &reason);
                return json!({
                    "decision": "deny",
                    "reason": format!("[boundary-guard] {reason}")
                });
            }
        }
        if is_known_role(tn) {
            let (cref, _) = extract_contract_ref_and_ver(prompt);
            record_session_dispatch(&root, conv_id, tn, cref.as_deref());
        }
        return json!({ "decision": "allow" });
    }

    if lower == "swarm"
        && args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .eq_ignore_ascii_case("add")
    {
        let ws_mode = args
            .get("workspace")
            .or_else(|| args.get("Workspace"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if ws_mode == "branch" {
            return json!({
                "decision": "deny",
                "reason": "[boundary-guard] Không dùng workspace: 'branch' trong swarm."
            });
        }
        let conv_id = payload
            .get("conversationId")
            .and_then(|v| v.as_str())
            .unwrap_or("default");
        let names = compute_swarm_names(&args);
        if !names.is_empty() {
            let state = load_agy_conv_state(&root, conv_id);
            let dup = state
                .get("usedSwarmNames")
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    names
                        .iter()
                        .find(|n| arr.iter().any(|x| x.as_str() == Some(n.as_str())))
                })
                .cloned();
            if let Some(d) = dup {
                let msg = format!(
                    "[boundary-guard] Tên worker swarm '{d}' đã dùng ở đợt trước trong phiên này. Hãy đổi tiền tố tên theo đợt mới."
                );
                record_hook_friction(&root, "swarm-name-deny", "main", "swarm-dup-name", &d, &msg);
                return json!({
                    "decision": "deny",
                    "reason": msg
                });
            }
            let base_name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let brief = args.get("brief").and_then(|v| v.as_str()).unwrap_or("");
            let inferred_role = infer_role_from_swarm_name(base_name, brief);
            let needs_coding_scope = match inferred_role {
                Some(r) => is_coding_specialist(r),
                None => !crate::dispatch_check::is_explicit_readonly_brief(brief),
            };
            if needs_coding_scope {
                if let Err(reason) = check_dispatch_gate_text(&root, brief) {
                    record_hook_friction(&root, "dispatch-gate-deny", "main", "dispatch-gate", base_name, &reason);
                    return json!({
                        "decision": "deny",
                        "reason": format!("[boundary-guard] {reason}")
                    });
                }
            }
        }
        return json!({ "decision": "allow" });
    }

    let base_cwd = cwd_s
        .or(ws_s)
        .map(PathBuf::from)
        .unwrap_or_else(|| root.clone());
    let checks = normalize_tool_checks(&tool_name, &args, &base_cwd);
    if checks.is_empty() {
        return json!({ "decision": "allow" });
    }

    let conv_id = payload
        .get("conversationId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let agent_name = payload
        .get("agentName")
        .or_else(|| payload.get("agent_type"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| resolve_agy_conversation_role(&root, conv_id));

    let opts = GuardOptions {
        root: Some(root),
        sandbox: false,
        agent_name,
        check_fs: true,
        conversation_id: if conv_id.is_empty() {
            None
        } else {
            Some(conv_id.to_string())
        },
        ..Default::default()
    };
    let decision = evaluate_boundary_checks_detailed(&checks, &opts);
    if decision.blocked {
        json!({
            "decision": "deny",
            "reason": format!("[boundary-guard] {}", decision.reason.unwrap_or_default())
        })
    } else if decision.warn_only {
        let rid = decision.rule_id.as_deref().unwrap_or("R10");
        if !conv_id.is_empty() {
            if let Some(ref r) = opts.root {
                enqueue_session_notices(
                    r,
                    conv_id,
                    &[format!(
                        "[boundary-guard WARN {rid}] {}",
                        decision.reason.unwrap_or_default()
                    )],
                );
            }
        }
        json!({ "decision": "allow" })
    } else {
        json!({ "decision": "allow" })
    }
}

fn is_app_source_for_main_limit(rel: &str) -> bool {
    let r = rel.trim_start_matches("./");
    if !(r.starts_with("backend/src/") || r.starts_with("frontend/")) {
        return false;
    }
    if r.contains("/__tests__/") || r.contains(".test.") || r.contains(".spec.") {
        return false;
    }
    true
}

fn count_edit_delta_lines(chk: &Value) -> u64 {
    let ti = chk.get("tool_input").unwrap_or(chk);
    let new_text = ["new_content", "content", "Content", "new_string", "CodeContent", "Replacement"]
        .iter()
        .find_map(|k| ti.get(*k).and_then(|v| v.as_str()));
    let old_text = ["old_content", "old_string", "Target", "TargetContent"]
        .iter()
        .find_map(|k| ti.get(*k).and_then(|v| v.as_str()));
    if let Some(nc) = new_text {
        return crate::guard::count_changed_lines(old_text, nc);
    }
    let mut best = 0u64;
    if let Some(arr) = ti.get("ReplacementChunks").and_then(|v| v.as_array()) {
        for ch in arr {
            if let Some(rc) = ch.get("ReplacementContent").and_then(|v| v.as_str()) {
                let tc = ch.get("TargetContent").and_then(|v| v.as_str());
                best = best.saturating_add(crate::guard::count_changed_lines(tc, rc));
            }
        }
    }
    best.max(1)
}

fn collect_ui_evidence_json_paths(dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_ui_evidence_json_paths(&p, depth + 1, out);
        } else if meta.is_file() && p.extension().and_then(|s| s.to_str()) == Some("json") {
            out.push(p.to_string_lossy().to_string());
        }
    }
}

fn maybe_record_ui_evidence(root: &Path, session_id: &str, tool_name: &str, args: &Value) {
    let lower = tool_name.to_ascii_lowercase();
    if !matches!(lower.as_str(), "run_command" | "bash" | "shell") {
        return;
    }
    let cmd = args
        .get("CommandLine")
        .or_else(|| args.get("command"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !cmd.contains("run-ui-gate.cjs") && !cmd.contains("cogain-browser.cjs") {
        return;
    }
    let ev_dir = root.join(".agent/reports/ui-evidence");
    if !ev_dir.is_dir() {
        return;
    }
    let mut paths = Vec::new();
    collect_ui_evidence_json_paths(&ev_dir, 0, &mut paths);
    paths.sort();
    if !paths.is_empty() {
        record_session_ui_evidence(root, session_id, &paths);
    }
}

fn has_payload_error(payload: &Value) -> bool {
    match payload.get("error") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(_) => true,
    }
}

fn extract_tool_output_text(payload: &Value) -> String {
    let Some(val) = payload
        .get("toolResult")
        .or_else(|| payload.get("tool_result"))
        .or_else(|| payload.get("tool_response"))
        .or_else(|| payload.get("toolResponse"))
        .or_else(|| payload.get("tool_output"))
        .or_else(|| payload.get("toolOutput"))
        .or_else(|| payload.get("result"))
        .or_else(|| payload.get("output"))
        .or_else(|| payload.pointer("/toolCall/result"))
        .or_else(|| payload.pointer("/toolCall/output"))
    else {
        return String::new();
    };
    match val {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            for key in ["output", "text", "stdout", "content"] {
                if let Some(s) = map.get(key).and_then(|v| v.as_str()) {
                    if !s.is_empty() {
                        return s.to_string();
                    }
                }
            }
            serde_json::to_string(val).unwrap_or_default()
        }
        Value::Null => String::new(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn determine_agy_check_outcome(payload: &Value, tool_out: &str) -> CheckOutcome {
    if has_payload_error(payload)
        || payload.get("isError").and_then(|v| v.as_bool()) == Some(true)
        || payload
            .pointer("/toolResult/exitCode")
            .or_else(|| payload.pointer("/toolResult/exit_code"))
            .and_then(|v| v.as_i64())
            .is_some_and(|c| c != 0)
    {
        return CheckOutcome::Failed;
    }
    // Lệnh đang chạy nền chưa hoàn tất -> tuyệt đối không coi là PASS.
    if extract_bg_task_id(tool_out).is_some() {
        return CheckOutcome::Unknown;
    }
    if payload
        .pointer("/toolResult/exitCode")
        .or_else(|| payload.pointer("/toolResult/exit_code"))
        .and_then(|v| v.as_i64())
        == Some(0)
        || payload.get("isError").and_then(|v| v.as_bool()) == Some(false)
    {
        return CheckOutcome::Passed;
    }
    CheckOutcome::Unknown
}

fn determine_claude_check_outcome(payload: &Value) -> CheckOutcome {
    if has_payload_error(payload)
        || payload.get("is_error").and_then(|v| v.as_bool()) == Some(true)
        || payload
            .pointer("/tool_response/exitCode")
            .or_else(|| payload.pointer("/tool_response/exit_code"))
            .and_then(|v| v.as_i64())
            .is_some_and(|c| c != 0)
    {
        return CheckOutcome::Failed;
    }
    if payload
        .pointer("/tool_response/exitCode")
        .or_else(|| payload.pointer("/tool_response/exit_code"))
        .and_then(|v| v.as_i64())
        == Some(0)
        || payload.get("is_error").and_then(|v| v.as_bool()) == Some(false)
    {
        return CheckOutcome::Passed;
    }
    CheckOutcome::Unknown
}

fn determine_omp_check_outcome(payload: &Value) -> CheckOutcome {
    if payload.get("isError").and_then(|v| v.as_bool()) == Some(true)
        || payload.get("exitCode").and_then(|v| v.as_i64()).is_some_and(|c| c != 0)
    {
        return CheckOutcome::Failed;
    }
    if payload.get("isError").and_then(|v| v.as_bool()) == Some(false)
        || payload.get("exitCode").and_then(|v| v.as_i64()) == Some(0)
    {
        return CheckOutcome::Passed;
    }
    CheckOutcome::Unknown
}

fn extract_bg_task_id(output: &str) -> Option<String> {
    static BG_TASK_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = BG_TASK_RE.get_or_init(|| {
        Regex::new(r"(?i)background task with task id:\s*([^\s\x22'<>]+)").unwrap()
    });
    re.captures(output)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_user_request_tag_inner(raw: &str) -> String {
    if let Some((_, after_open)) = raw.split_once("<USER_REQUEST>") {
        if let Some((inner, _)) = after_open.split_once("</USER_REQUEST>") {
            return inner.trim().to_string();
        }
    }
    raw.trim().to_string()
}

fn extract_latest_agy_user_turn(
    conv_id: &str,
    override_transcript: Option<&str>,
) -> Option<(Option<u64>, String, String)> {
    let path = if let Some(ov) = override_transcript.filter(|s| !s.trim().is_empty()) {
        PathBuf::from(ov)
    } else {
        if conv_id.is_empty() || conv_id == "default" {
            return None;
        }
        let home = std::env::var("HOME").ok()?;
        PathBuf::from(home)
            .join(".gemini/antigravity-cli/brain")
            .join(conv_id)
            .join(".system_generated/logs/transcript.jsonl")
    };
    for line in read_transcript_tail_lines(&path, 128 * 1024).into_iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v.get("type").and_then(|x| x.as_str()) != Some("USER_INPUT") {
            continue;
        }
        if let Some(src) = v.get("source").and_then(|x| x.as_str()) {
            if src != "USER_EXPLICIT" {
                continue;
            }
        }
        let step_idx = v.get("step_index").and_then(|x| x.as_u64());
        let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("");
        let extracted = extract_user_request_tag_inner(content);
        if !extracted.is_empty() {
            let digest = crate::common::sha256_hex(line.as_bytes());
            return Some((step_idx, digest[..16].to_string(), extracted));
        }
    }
    None
}

fn read_last_assistant_text_from_transcript(conv_id: &str) -> String {
    if conv_id.is_empty() {
        return String::new();
    }
    let Ok(home) = std::env::var("HOME") else {
        return String::new();
    };
    let path = PathBuf::from(home)
        .join(".gemini/antigravity-cli/brain")
        .join(conv_id)
        .join(".system_generated/logs/transcript.jsonl");
    let Ok(mut f) = fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let tail_bytes: u64 = 64 * 1024;
    let seeked = len > tail_bytes;
    if seeked && f.seek(SeekFrom::Start(len - tail_bytes)).is_err() {
        return String::new();
    }
    let mut buf = String::new();
    if f.read_to_string(&mut buf).is_err() {
        return String::new();
    }
    let mut lines = buf.lines();
    if seeked {
        let _ = lines.next();
    }
    for line in lines.collect::<Vec<_>>().into_iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let is_model = v.get("type").and_then(|x| x.as_str()) == Some("PLANNER_RESPONSE")
            || v.get("source").and_then(|x| x.as_str()) == Some("MODEL");
        if !is_model {
            continue;
        }
        for key in ["content", "text", "response"] {
            if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
                if !s.trim().is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    String::new()
}

fn has_active_bg_task_in_transcript_str(text: &str) -> bool {
    static STARTED_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static FINISHED_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static KILLED_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static STATUS_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SUB_CREATED_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SUB_MSG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let started_re = STARTED_RE.get_or_init(|| {
        Regex::new(r"(?i)Tool is running as a background task with task id:\s*([a-z0-9-]+/task-\d+|task-\d+)").unwrap()
    });
    let finished_re = FINISHED_RE.get_or_init(|| {
        Regex::new(r#"(?i)Task id "([^"]+)" (?:finished|was canceled)"#).unwrap()
    });
    let killed_re = KILLED_RE.get_or_init(|| {
        Regex::new(r#"(?i)Task "([^"]+)" cancelled"#).unwrap()
    });
    let status_re = STATUS_RE.get_or_init(|| {
        Regex::new(r"(?i)Task:\s*([^\s\r\n]+)\r?\nStatus:\s*(?:DONE|FAILED|CANCELLED|ERROR)").unwrap()
    });
    let sub_created_re = SUB_CREATED_RE.get_or_init(|| {
        Regex::new(r#"(?s)Created the following subagent:\s*\{\s*"conversationId"\s*:\s*"([A-Za-z0-9_-]{4,128})""#)
            .unwrap()
    });
    let sub_msg_re = SUB_MSG_RE.get_or_init(|| {
        Regex::new(r"\bsender=([A-Za-z0-9_-]{4,128})\b").unwrap()
    });

    let mut active: HashSet<String> = HashSet::new();
    let mut active_subs: HashSet<String> = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('{') {
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let entry_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if !matches!(entry_type, "GENERIC" | "SYSTEM_MESSAGE") {
                continue;
            }
            let Some(content) = v.get("content").and_then(|x| x.as_str()) else {
                continue;
            };
            if entry_type == "GENERIC" {
                for caps in started_re.captures_iter(content) {
                    if let Some(m) = caps.get(1) {
                        active.insert(m.as_str().to_string());
                    }
                }
                for caps in sub_created_re.captures_iter(content) {
                    if let Some(m) = caps.get(1) {
                        active_subs.insert(m.as_str().to_string());
                    }
                }
                if content.contains("Terminated") || content.contains("Killed") || content.contains("terminated") {
                    active_subs.retain(|cid| !content.contains(cid.as_str()));
                }
            } else if entry_type == "SYSTEM_MESSAGE" {
                for caps in sub_msg_re.captures_iter(content) {
                    if let Some(m) = caps.get(1) {
                        active_subs.remove(m.as_str());
                    }
                }
            }
            for re in [&finished_re, &killed_re, &status_re] {
                for caps in re.captures_iter(content) {
                    if let Some(m) = caps.get(1) {
                        active.remove(m.as_str());
                    }
                }
            }
        } else {
            for caps in started_re.captures_iter(trimmed) {
                if let Some(m) = caps.get(1) {
                    active.insert(m.as_str().to_string());
                }
            }
            for re in [&finished_re, &killed_re, &status_re] {
                for caps in re.captures_iter(trimmed) {
                    if let Some(m) = caps.get(1) {
                        active.remove(m.as_str());
                    }
                }
            }
        }
    }
    !active.is_empty() || !active_subs.is_empty()
}

fn has_active_bg_task_in_transcript(conv_id: &str) -> bool {
    if conv_id.is_empty() {
        return false;
    }
    let Ok(home) = std::env::var("HOME") else {
        return false;
    };
    let path = PathBuf::from(home)
        .join(".gemini/antigravity-cli/brain")
        .join(conv_id)
        .join(".system_generated/logs/transcript.jsonl");
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let tail_bytes: u64 = 1024 * 1024;
    let seeked = len > tail_bytes;
    if seeked && f.seek(SeekFrom::Start(len - tail_bytes)).is_err() {
        return false;
    }
    let mut buf = String::new();
    if f.read_to_string(&mut buf).is_err() {
        return false;
    }
    let slice = if seeked {
        buf.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        buf.as_str()
    };
    has_active_bg_task_in_transcript_str(slice)
}

fn is_git_fetch_or_pull_cmd(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    lower.contains("git fetch") || lower.contains("git pull") || lower.contains("git merge")
}

/// Kiểm tra nhanh (<10ms, 0 mạng) xem các file rule/gate gốc trên `origin/develop` có thay đổi so với mốc đồng bộ hay không.
/// Chống lặp thông báo trong cùng phiên theo cặp `(status, synced_commit, current_commit)`.
fn maybe_collect_upstream_rule_drift_notice(root: &Path, conv_id: &str) -> Option<String> {
    if !root.join(".git").exists() {
        return None;
    }
    let (fp, notice) = crate::intel_engine::maybe_upstream_rule_drift_notice(root)?;
    let should_emit = mutate_agy_conv_state(root, conv_id, |obj| {
        let prev = obj
            .get("lastUpstreamRuleDriftFp")
            .and_then(|v| v.as_str());
        if prev == Some(fp.as_str()) {
            false
        } else {
            obj.insert("lastUpstreamRuleDriftFp".to_string(), json!(fp));
            obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
            true
        }
    });
    if should_emit {
        Some(notice)
    } else {
        None
    }
}

/// Kiểm tra nhanh (<1ms) linked worktree thiếu symlink harness hoặc phiên AGY mất `workspacePaths`.
/// Chỉ nhắc đúng 1 lần mỗi phiên để tránh lặp.
fn maybe_collect_worktree_wiring_notice(
    root: &Path,
    conv_id: &str,
    empty_ws: bool,
) -> Option<String> {
    let mut issues: Vec<String> = Vec::new();
    // Linked git worktree có `.git` là regular file (trỏ về gitdir gốc), không phải thư mục.
    if root.join(".git").is_file() {
        let mut missing = Vec::new();
        if !root.join(".agents/hooks.json").exists() {
            missing.push(".agents/hooks.json");
        }
        if !root.join(".omp/hooks").exists() {
            missing.push(".omp/hooks");
        }
        if !missing.is_empty() {
            issues.push(format!(
                "[WORKTREE-WIRING] Linked worktree `{}` chưa nối đủ harness ({}). Hãy chạy `cogain-fast treehouse --all` từ checkout chính để kích hoạt đầy đủ hook và bộ agent.",
                root.display(),
                missing.join(", ")
            ));
        }
    }
    if empty_ws {
        issues.push(
            "[WORKSPACE-MISSING] Phiên AGY không gắn workspacePaths; hãy mở phiên kèm workspace `cogain-core` để nạp đủ rules, agents và hooks."
                .to_string(),
        );
    }
    if issues.is_empty() {
        return None;
    }
    let notice = issues.join("\n");
    let should_emit = mutate_agy_conv_state(root, conv_id, |obj| {
        if obj.get("worktreeWiringWarned").and_then(|v| v.as_bool()) == Some(true) {
            false
        } else {
            obj.insert("worktreeWiringWarned".to_string(), json!(true));
            obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
            true
        }
    });
    if should_emit {
        Some(notice)
    } else {
        None
    }
}

pub fn evaluate_agy_lifecycle(payload: &Value) -> Value {
    let event_name = payload
        .get("hookEventName")
        .or_else(|| payload.get("event"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let ws_s = payload
        .get("workspacePaths")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s).or_else(|| find_repo_root_from(ws_s)) else {
        return json!({});
    };
    let conv_id = payload
        .get("conversationId")
        .or_else(|| payload.get("session_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    match event_name {
        "PostToolUse" => {
            let (tool_name, args) = extract_agy_tool(payload);
            let tool_lower = tool_name.to_ascii_lowercase();
            if tool_lower == "invoke_subagent" {
                let tn = args
                    .get("TypeName")
                    .or_else(|| args.get("typeName"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let tool_out = extract_tool_output_text(payload);
                static CHILD_CID_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
                let cid_re = CHILD_CID_RE.get_or_init(|| {
                    Regex::new(r#""conversationId"\s*:\s*"([A-Za-z0-9_-]{4,128})""#).unwrap()
                });
                if let Some(child_cid) = cid_re
                    .captures(&tool_out)
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str())
                {
                    bind_session_parent(&root, child_cid, conv_id);
                    if is_known_role(tn) {
                        mutate_agy_conv_state(&root, child_cid, |obj| {
                            obj.insert("role".to_string(), json!(tn));
                            obj.insert("parentCid".to_string(), json!(conv_id));
                            obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
                        });
                    }
                }
            }
            if tool_lower == "swarm" {
                let sw_action = args
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if sw_action.eq_ignore_ascii_case("add") {
                    let tool_out = extract_tool_output_text(payload);
                    let has_err = has_payload_error(payload)
                        || tool_out.contains("initialized by another opener")
                        || tool_out.contains("Encountered error");
                    if !has_err {
                        let names = compute_swarm_names(&args);
                        if !names.is_empty() {
                            record_session_swarm_active(&root, conv_id, &names, true);
                            mutate_agy_conv_state(&root, conv_id, |obj| {
                                if let Some(arr) = obj
                                    .entry("usedSwarmNames")
                                    .or_insert_with(|| json!([]))
                                    .as_array_mut()
                                {
                                    for n in names {
                                        if !arr.iter().any(|v| v.as_str() == Some(&n)) {
                                            arr.push(json!(n));
                                        }
                                    }
                                }
                                obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
                            });
                        }
                    }
                } else if sw_action.eq_ignore_ascii_case("kill") {
                    if let Some(kname) = args.get("name").and_then(|v| v.as_str()) {
                        record_session_swarm_active(&root, conv_id, &[kname.to_string()], false);
                    }
                }
            }
            if tool_lower == "update_steps" {
                if let Some(steps) = args.get("steps").and_then(|v| v.as_array()) {
                    let open_count = steps
                        .iter()
                        .filter(|s| {
                            matches!(
                                s.get("status").and_then(|v| v.as_str()),
                                Some("pending" | "in_progress")
                            )
                        })
                        .count();
                    update_session_todo_state(&root, conv_id, open_count);
                    arm_session_continuation(&root, conv_id, open_count > 0);
                }
            }
            maybe_record_ui_evidence(&root, conv_id, &tool_name, &args);
            let mut notices = Vec::new();
            if matches!(tool_lower.as_str(), "run_command" | "bash" | "schedule") {
                let tool_out = extract_tool_output_text(payload);
                let cmd_opt = args
                    .get("CommandLine")
                    .or_else(|| args.get("command"))
                    .and_then(|v| v.as_str());
                if let Some(tid) = extract_bg_task_id(&tool_out) {
                    crate::lifecycle::record_session_bg_task_with_cmd(
                        &root, conv_id, &tid, true, cmd_opt,
                    );
                }
                if matches!(tool_lower.as_str(), "run_command" | "bash") {
                    let outcome = determine_agy_check_outcome(payload, &tool_out);
                    if let Some(cmd) = cmd_opt {
                        if let Some(premise) = record_session_check_outcome(&root, conv_id, cmd, outcome) {
                            notices.push(premise);
                        }
                        if is_git_fetch_or_pull_cmd(cmd) {
                            if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, conv_id) {
                                notices.push(drift_notice);
                            }
                        }
                    }
                }
            } else if tool_lower == "manage_task" {
                let act = args
                    .get("Action")
                    .or_else(|| args.get("action"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let tid = args
                    .get("TaskId")
                    .or_else(|| args.get("taskId"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !tid.is_empty() {
                    let tool_out = extract_tool_output_text(payload);
                    let terminal = act.eq_ignore_ascii_case("kill")
                        || (act.eq_ignore_ascii_case("status")
                            && (tool_out.contains("Status: DONE")
                                || tool_out.contains("Status: FAILED")
                                || tool_out.contains("Status: CANCELLED")
                                || tool_out.contains("Status: ERROR")));
                    if terminal {
                        record_session_bg_task(&root, conv_id, tid, false);
                    }
                }
            }
            let base_cwd = cwd_s
                .or(ws_s)
                .map(PathBuf::from)
                .unwrap_or_else(|| root.clone());
            let checks = normalize_tool_checks(&tool_name, &args, &base_cwd);
            let mut touched_files = Vec::new();
            let role_for_edit = resolve_agy_conversation_role(&root, conv_id);
            let is_main_direct = role_for_edit
                .as_deref()
                .map(|r| r == "implementer")
                .unwrap_or(true);
            for chk in &checks {
                if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
                    let Some(rel) = crate::lifecycle::resolve_repo_rel_edit_path(&root, fp) else {
                        continue;
                    };
                    record_session_edit(&root, conv_id, fp);
                    if is_main_direct && is_app_source_for_main_limit(&rel) {
                        let delta = count_edit_delta_lines(chk);
                        record_main_direct_edit(&root, conv_id, &rel, delta);
                    }
                    touched_files.push(fp.to_string());
                }
            }
            if !touched_files.is_empty() {
                if let Some(warn) = detect_recent_other_sessions(&root, conv_id, 20 * 60 * 1000, true) {
                    notices.push(warn);
                }
            }
            if !checks.is_empty() {
                let changed = build_changed_lines_map_from_checks(&root, &checks);
                if let Some(ux) = run_post_edit_tsx_ux_check(&root, &checks, Some(&changed)) {
                    notices.push(format!("[ui-ux-ast]\n{ux}"));
                }
                let lsp_targets: Vec<String> = touched_files
                    .iter()
                    .filter(|p| {
                        let Some(rel) = crate::lifecycle::resolve_repo_rel_edit_path(&root, p)
                        else {
                            return false;
                        };
                        let l = rel.to_ascii_lowercase();
                        ((l.ends_with(".ts") || l.ends_with(".tsx")) && l.starts_with("frontend/"))
                            || (l.ends_with(".cs") && l.starts_with("backend/"))
                    })
                    .cloned()
                    .collect();
                if !lsp_targets.is_empty() {
                    if let Ok(resp) = query_warm_lsp_check(&root, &lsp_targets) {
                        let errs = format_warm_lsp_errors(&resp, 5);
                        if !errs.is_empty() {
                            notices.push(format!("[warm-lsp]\n{errs}"));
                        }
                        let warming_files: Vec<String> = resp
                            .get("warmingFiles")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !warming_files.is_empty() {
                            notices.push(format!(
                                "[warm-lsp] Đang nạp workspace (chưa kiểm): {}",
                                warming_files.join(", ")
                            ));
                        }
                        let clean_files: Vec<String> = resp
                            .get("cleanFiles")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !clean_files.is_empty() {
                            mark_session_files_checked(&root, conv_id, Some(&clean_files));
                        } else {
                            let is_ok = resp.get("ok").and_then(|v| v.as_bool()) == Some(true);
                            let checked_cnt =
                                resp.get("checked").and_then(|v| v.as_u64()).unwrap_or(0);
                            if is_ok && checked_cnt > 0 && warming_files.is_empty() {
                                mark_session_files_checked(&root, conv_id, Some(&lsp_targets));
                            }
                        }
                    }
                }
            }
            if !notices.is_empty() {
                enqueue_session_notices(&root, conv_id, &notices);
            }
            json!({})
        }
        "PreInvocation" => {
            // Đồng bộ vòng học liên tục trên AGY Main: tự động bắt lượt USER_INPUT mới từ transcript (hoặc payload.userPrompt)
            // trước khi rút hàng đợi pendingNotices để tiêm ngay [AUTO-RATCHET] ở Turn 0.
            let is_subagent = resolve_agy_conversation_role(&root, conv_id).is_some();
            if !is_subagent {
                if let Some(direct_prompt) = payload
                    .get("userPrompt")
                    .or_else(|| payload.get("prompt"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    reset_session_turn_counters(&root, conv_id, Some(direct_prompt));
                } else {
                    let ov_transcript = payload.get("transcriptPath").and_then(|v| v.as_str());
                    if let Some((step_idx_opt, step_hash, prompt_text)) =
                        extract_latest_agy_user_turn(conv_id, ov_transcript)
                    {
                        let is_new_turn = mutate_agy_conv_state(&root, conv_id, |obj| {
                            let last_idx = obj.get("lastUserStepIndex").and_then(|v| v.as_u64());
                            let last_hash = obj.get("lastUserStepHash").and_then(|v| v.as_str());
                            let should_fire = match (step_idx_opt, last_idx) {
                                (Some(cur), Some(prev)) => cur > prev,
                                (Some(_), None) => true,
                                (None, _) => last_hash != Some(step_hash.as_str()),
                            };
                            if should_fire {
                                if let Some(cur) = step_idx_opt {
                                    obj.insert("lastUserStepIndex".to_string(), json!(cur));
                                }
                                obj.insert("lastUserStepHash".to_string(), json!(step_hash));
                                obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
                            }
                            should_fire
                        });
                        if is_new_turn {
                            reset_session_turn_counters(&root, conv_id, Some(&prompt_text));
                        }
                    }
                }
            }
            let mut drained = drain_session_notices(&root, conv_id);
            if !is_subagent {
                if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, conv_id) {
                    drained.push(drift_notice);
                }
                let empty_ws = payload
                    .get("workspacePaths")
                    .and_then(|v| v.as_array())
                    .is_some_and(|a| a.is_empty());
                if let Some(wt_notice) = maybe_collect_worktree_wiring_notice(&root, conv_id, empty_ws) {
                    drained.push(wt_notice);
                }
            }
            // Zero-Turn Subagent Auto-Hydration: trên lượt đầu của subagent/swarm worker, biên dịch gói X-Ray tất định (<20ms, <=3.5KB)
            let inv_num = payload
                .get("invocationNum")
                .and_then(|v| v.as_u64())
                .unwrap_or(1);
            if inv_num <= 1 && !conv_id.is_empty() && conv_id != "default" {
                let role_opt = resolve_agy_conversation_role(&root, conv_id);
                if let Some(role) = role_opt {
                    let first_brief = mutate_agy_conv_state(&root, conv_id, |obj| {
                        let already = obj
                            .get("autoBriefed")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if !already {
                            obj.insert("autoBriefed".to_string(), json!(true));
                            obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
                            true
                        } else {
                            false
                        }
                    });
                    if first_brief {
                        if let Ok(home) = std::env::var("HOME") {
                            let transcript = PathBuf::from(home)
                                .join(".gemini/antigravity-cli/brain")
                                .join(conv_id)
                                .join(".system_generated/logs/transcript.jsonl");
                            let head_lines = read_transcript_head_lines(&transcript, 4, 256 * 1024);
                            let mut init_brief = String::new();
                            for hl in head_lines {
                                if let Ok(v) = serde_json::from_str::<Value>(&hl) {
                                    if v.get("type").and_then(|x| x.as_str()) == Some("SYSTEM_MESSAGE") {
                                        if let Some(c) = v.get("content").and_then(|x| x.as_str()) {
                                            init_brief.push_str(c);
                                            init_brief.push('\n');
                                        }
                                    }
                                }
                            }
                            if let Some(briefing) = crate::transforms::compile_subagent_auto_briefing(
                                &root,
                                &role,
                                &init_brief,
                            ) {
                                drained.insert(0, briefing);
                            }
                        }
                    }
                }
            }
            if drained.is_empty() {
                json!({})
            } else {
                json!({
                    "injectSteps": [{
                        "systemMessage": {
                            "systemMessage": drained.join("\n\n")
                        }
                    }]
                })
            }
        }
        "Stop" => {
            let term_reason = payload
                .get("terminationReason")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !term_reason.is_empty() && term_reason != "NO_TOOL_CALL" {
                return json!({});
            }
            if payload.get("fullyIdle").and_then(|v| v.as_bool()) == Some(false) {
                return json!({});
            }
            if has_active_bg_task_in_transcript(conv_id) {
                return json!({});
            }
            let txt_raw = payload
                .get("lastAssistantMessage")
                .or_else(|| payload.get("last_assistant_message"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let txt_owned = if txt_raw.trim().is_empty() {
                read_last_assistant_text_from_transcript(conv_id)
            } else {
                txt_raw.to_string()
            };
            let active = payload
                .get("continuationActive")
                .or_else(|| payload.get("stopHookActive"))
                .or_else(|| payload.get("stop_hook_active"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Some(reason) = evaluate_main_stop_gate(&root, conv_id, &txt_owned, active) {
                json!({ "decision": "continue", "reason": reason })
            } else {
                json!({})
            }
        }
        _ => json!({}),
    }
}

pub fn evaluate_claude_hook(payload: &Value) -> Value {
    let event_name = payload
        .get("hook_event_name")
        .or_else(|| payload.get("hookEventName"))
        .and_then(|v| v.as_str())
        .unwrap_or("PreToolUse");
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s) else {
        return json!({});
    };
    let session_id = payload
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    match event_name {
        "PreToolUse" => {
            let (tool_name, args) = extract_agy_tool(payload);
            let lower = tool_name.to_ascii_lowercase();
            if is_lsp_tool_name(&lower) {
                let circ = check_lsp_circuit(&root);
                if circ.get("state").and_then(|v| v.as_str()) == Some("OPEN") {
                    return json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "deny",
                            "permissionDecisionReason": "[boundary-guard] LSP circuit breaker đang OPEN; dùng rg hoặc đợi TTL."
                        }
                    });
                }
                return json!({});
            }
            if lower == "agent" || lower == "task" || lower == "spawn_agent" {
                let sub_type = args
                    .get("subagent_type")
                    .or_else(|| args.get("agent_type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if is_coding_specialist(sub_type) {
                    let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                    if let Err(reason) = check_dispatch_gate_text(&root, prompt) {
                        return json!({
                            "hookSpecificOutput": {
                                "hookEventName": "PreToolUse",
                                "permissionDecision": "deny",
                                "permissionDecisionReason": format!("[dispatch-gate] {reason}")
                            }
                        });
                    }
                }
                return json!({});
            }
            let base_cwd = cwd_s.map(PathBuf::from).unwrap_or_else(|| root.clone());
            let checks = normalize_tool_checks(&tool_name, &args, &base_cwd);
            if checks.is_empty() {
                return json!({});
            }
            let agent_name = payload
                .get("agent_type")
                .or_else(|| payload.get("subagent_type"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let opts = GuardOptions {
                root: Some(root),
                agent_name,
                check_fs: true,
                ..Default::default()
            };
            let decision = evaluate_boundary_checks_detailed(&checks, &opts);
            if decision.blocked {
                let reason = decision.reason.unwrap_or_default();
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "deny",
                        "permissionDecisionReason": reason
                    },
                    "systemMessage": format!("[boundary-guard] {reason}")
                })
            } else if decision.warn_only {
                let rid = decision.rule_id.as_deref().unwrap_or("R10");
                json!({
                    "systemMessage": format!("[boundary-guard WARN {rid}] {}", decision.reason.unwrap_or_default())
                })
            } else {
                json!({})
            }
        }
        "UserPromptSubmit" => {
            let prompt = payload
                .get("prompt")
                .or_else(|| payload.get("user_prompt"))
                .or_else(|| payload.get("userPrompt"))
                .and_then(|v| v.as_str());
            reset_session_turn_counters(&root, session_id, prompt);
            let mut notices = drain_session_notices(&root, session_id);
            if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, session_id) {
                notices.push(drift_notice);
            }
            if notices.is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "UserPromptSubmit",
                        "additionalContext": notices.join("\n\n")
                    }
                })
            }
        }
        "PostToolUse" => {
            let (tool_name, args) = extract_agy_tool(payload);
            maybe_record_ui_evidence(&root, session_id, &tool_name, &args);
            let mut notices = Vec::new();
            if tool_name.eq_ignore_ascii_case("Bash") {
                let outcome = determine_claude_check_outcome(payload);
                if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                    if let Some(premise) = record_session_check_outcome(&root, session_id, cmd, outcome) {
                        notices.push(premise);
                    }
                    if is_git_fetch_or_pull_cmd(cmd) {
                        if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, session_id) {
                            notices.push(drift_notice);
                        }
                    }
                }
            }
            let base_cwd = cwd_s.map(PathBuf::from).unwrap_or_else(|| root.clone());
            let checks = normalize_tool_checks(&tool_name, &args, &base_cwd);
            let mut edited_any = false;
            for chk in &checks {
                if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
                    if crate::lifecycle::resolve_repo_rel_edit_path(&root, fp).is_some() {
                        record_session_edit(&root, session_id, fp);
                        edited_any = true;
                    }
                }
            }
            if edited_any {
                if let Some(warn) =
                    detect_recent_other_sessions(&root, session_id, 20 * 60 * 1000, true)
                {
                    notices.push(warn);
                }
            }
            let changed = build_changed_lines_map_from_checks(&root, &checks);
            if let Some(ux) = run_post_edit_tsx_ux_check(&root, &checks, Some(&changed)) {
                notices.push(format!("[ui-ux-ast]\n{ux}"));
            }
            for queued in drain_session_notices(&root, session_id) {
                if !notices.contains(&queued) {
                    notices.push(queued);
                }
            }
            if notices.is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PostToolUse",
                        "additionalContext": notices.join("\n\n")
                    }
                })
            }
        }
        "PreCompact" => {
            let summary = get_compaction_summary(&root, session_id);
            if summary.is_empty() {
                json!({})
            } else {
                json!({ "systemMessage": summary })
            }
        }
        "Stop" => {
            let txt = payload
                .get("last_assistant_message")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let active = payload
                .get("stop_hook_active")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Some(reason) = evaluate_main_stop_gate(&root, session_id, txt, active) {
                json!({ "decision": "block", "reason": reason })
            } else {
                json!({})
            }
        }
        "SubagentStop" => {
            let agent = payload
                .get("agent_type")
                .or_else(|| payload.get("subagent_type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let out = payload
                .get("last_assistant_message")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(reason) = check_subagent_stop_gate(&root, agent, session_id, out) {
                json!({ "decision": "block", "reason": reason })
            } else {
                json!({})
            }
        }
        _ => json!({}),
    }
}

pub fn evaluate_codex_hook(payload: &Value) -> Value {
    let mut claude_shape = payload.clone();
    if let Some(m) = claude_shape.as_object_mut() {
        m.entry("hook_event_name")
            .or_insert_with(|| json!("PreToolUse"));
    }
    evaluate_claude_hook(&claude_shape)
}

pub fn evaluate_omp_guard(payload: &Value) -> Value {
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s) else {
        return json!({});
    };
    let tool_name = payload
        .get("toolName")
        .or_else(|| payload.get("tool_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
    let panel_mode = payload
        .get("panelMode")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || std::env::var("COGAIN_PANEL_MODE").ok().as_deref() == Some("1");
    let is_sub = panel_mode || payload.get("isSub").and_then(|v| v.as_bool()).unwrap_or(false);
    let agent_name = if panel_mode {
        Some("reviewer".to_string())
    } else if is_sub {
        payload
            .get("agentName")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    } else {
        None
    };

    if is_sub && is_lsp_tool_name(tool_name) {
        let circ = check_lsp_circuit(&root);
        if circ.get("state").and_then(|v| v.as_str()) == Some("OPEN") {
            return json!({
                "block": true,
                "reason": "[boundary-guard] LSP circuit breaker đang OPEN."
            });
        }
    }

    let base_cwd = cwd_s.map(PathBuf::from).unwrap_or_else(|| root.clone());
    let mut checks = if let Some(arr) = payload.get("checks").and_then(|v| v.as_array()) {
        arr.clone()
    } else {
        normalize_tool_checks(tool_name, &input, &base_cwd)
    };
    for chk in &mut checks {
        if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()).map(|s| s.to_string()) {
            let abs = if Path::new(&fp).is_absolute() {
                PathBuf::from(&fp)
            } else {
                base_cwd.join(&fp)
            };
            chk["tool_input"]["file_path"] = json!(abs.to_string_lossy());
        }
    }
    if checks.is_empty() {
        return json!({});
    }
    let slice_allowed_paths: Vec<String> = payload
        .get("sliceAllowedPaths")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let opts = GuardOptions {
        root: Some(root),
        agent_name,
        check_fs: true,
        slice_allowed_paths,
        conversation_id: payload
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string()),
        ..Default::default()
    };
    let decision = evaluate_boundary_checks_detailed(&checks, &opts);
    if decision.blocked {
        json!({
            "block": true,
            "reason": format!("[boundary-guard] {}", decision.reason.unwrap_or_default())
        })
    } else if decision.warn_only {
        let rid = decision.rule_id.as_deref().unwrap_or("R10");
        json!({
            "systemMessage": format!("[boundary-guard WARN {rid}] {}", decision.reason.unwrap_or_default())
        })
    } else {
        json!({})
    }
}

pub fn evaluate_omp_dispatch(payload: &Value) -> Value {
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s) else {
        return json!({});
    };
    let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
    let items: Vec<Value> = if let Some(arr) = input.get("tasks").and_then(|v| v.as_array()) {
        arr.clone()
    } else {
        vec![input.clone()]
    };
    for item in items {
        let agent = item.get("agent").and_then(|v| v.as_str()).unwrap_or("");
        if agent.eq_ignore_ascii_case("scout") {
            let reason = "Không gọi agent built-in 'scout' (lệch bộ luật Cogain). Hãy dùng agent: 'researcher' của Cogain.".to_string();
            record_hook_friction(&root, "dispatch-gate-deny", "main", "builtin-subagent-scout", agent, &reason);
            return json!({
                "block": true,
                "reason": format!("[dispatch-gate] {reason}")
            });
        }
        if is_coding_specialist(agent) {
            let task_text = item.get("task").and_then(|v| v.as_str()).unwrap_or("");
            if let Err(reason) = check_dispatch_gate_text(&root, task_text) {
                return json!({
                    "block": true,
                    "reason": format!("[dispatch-gate] {reason}")
                });
            }
        }
    }
    json!({})
}

pub fn evaluate_omp_lifecycle(payload: &Value) -> Value {
    let op = payload.get("op").and_then(|v| v.as_str()).unwrap_or("");
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s) else {
        return json!({});
    };
    let sid = payload
        .get("sessionId")
        .and_then(|v| v.as_str())
        .unwrap_or("default");

    match op {
        "reset_turn" => {
            let prompt = payload.get("userPrompt").and_then(|v| v.as_str());
            reset_session_turn_counters(&root, sid, prompt);
            let mut notices = drain_session_notices(&root, sid);
            if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, sid) {
                notices.push(drift_notice);
            }
            if let Some(wt_notice) = maybe_collect_worktree_wiring_notice(&root, sid, false) {
                notices.push(wt_notice);
            }
            let mut resp = json!({ "ok": true });
            if let Some(warn) = detect_recent_other_sessions(&root, sid, 20 * 60 * 1000, true) {
                resp["concurrentWarning"] = json!(warn);
            }
            if !notices.is_empty() {
                resp["notices"] = json!(notices);
            }
            resp
        }
        "plan_remaining" => {
            let plan_dir = payload.get("planDir").and_then(|v| v.as_str()).unwrap_or("");
            let completed: Vec<String> = payload
                .get("completedRefs")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            let dispatched: Vec<String> = payload
                .get("dispatchedRefs")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            let rem = inspect_plan_dir_remaining(&root, plan_dir, &completed, &dispatched);
            json!({ "remainingSlices": rem })
        }
        "subagent_brief" => {
            let agent = payload.get("agentName").and_then(|v| v.as_str()).unwrap_or("");
            let prompt = payload.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
            let contract_extra = payload
                .get("contractText")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let mut combined = prompt.to_string();
            if !contract_extra.trim().is_empty() {
                combined.push('\n');
                combined.push_str(contract_extra);
            }
            if let (Some(cref), _) = extract_contract_ref_and_ver(&combined) {
                let cp = root.join(&cref);
                if cp.is_file() {
                    if let Ok(disk_c) = fs::read_to_string(&cp) {
                        combined.push('\n');
                        combined.push_str(&disk_c);
                    }
                }
            }
            if let Some(briefing) =
                crate::transforms::compile_subagent_auto_briefing(&root, agent, &combined)
            {
                json!({ "ok": true, "briefing": briefing })
            } else {
                json!({ "ok": true })
            }
        }
        "tool_result" => {
            let tool_name = payload.get("toolName").and_then(|v| v.as_str()).unwrap_or("");
            let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
            let outcome = determine_omp_check_outcome(payload);
            let mut notices = Vec::new();
            if let Some(hint) = crate::lifecycle::track_omp_raw_search(&root, sid, tool_name, &input) {
                notices.push(hint);
            }
            if tool_name == "bash" {
                if let Some(cmd) = input.get("command").and_then(|v| v.as_str()) {
                    if let Some(premise) = record_session_check_outcome(&root, sid, cmd, outcome) {
                        notices.push(premise);
                    }
                    if is_git_fetch_or_pull_cmd(cmd) {
                        if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, sid) {
                            notices.push(drift_notice);
                        }
                    }
                }
            }
            let base_cwd = cwd_s.map(PathBuf::from).unwrap_or_else(|| root.clone());
            let checks = normalize_tool_checks(tool_name, &input, &base_cwd);
            let is_sub = payload.get("isSub").and_then(|v| v.as_bool()).unwrap_or(false);
            let mut edited_any = false;
            for chk in &checks {
                if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
                    if crate::lifecycle::resolve_repo_rel_edit_path(&root, fp).is_some() {
                        record_session_edit(&root, sid, fp);
                        edited_any = true;
                        if !is_sub {
                            let abs = if Path::new(fp).is_absolute() {
                                PathBuf::from(fp)
                            } else {
                                root.join(fp)
                            };
                            let rel = to_posix_rel(&root, &abs);
                            if is_app_source_for_main_limit(&rel) {
                                let delta = count_edit_delta_lines(chk);
                                record_main_direct_edit(&root, sid, &rel, delta);
                            }
                        }
                    }
                }
            }
            if edited_any {
                if let Some(warn) =
                    detect_recent_other_sessions(&root, sid, 20 * 60 * 1000, true)
                {
                    notices.push(warn);
                }
            }
            if !checks.is_empty() {
                let changed = build_changed_lines_map_from_checks(&root, &checks);
                if let Some(ux) = run_post_edit_tsx_ux_check(&root, &checks, Some(&changed)) {
                    notices.push(format!("[ui-ux-ast]\n{ux}"));
                }
                // Đồng bộ với AGY PostToolUse: Warm LSP sau mỗi lần sửa .ts/.tsx (frontend) và .cs (backend),
                // để OMP nhận lỗi biên dịch ngay mà không phải bật `task.enableLsp` (tránh nhân đôi tiến trình LSP).
                let lsp_targets: Vec<String> = checks
                    .iter()
                    .filter_map(|c| c.pointer("/tool_input/file_path").and_then(|v| v.as_str()))
                    .filter(|p| {
                        let Some(rel) = crate::lifecycle::resolve_repo_rel_edit_path(&root, p) else {
                            return false;
                        };
                        let l = rel.to_ascii_lowercase();
                        ((l.ends_with(".ts") || l.ends_with(".tsx")) && l.starts_with("frontend/"))
                            || (l.ends_with(".cs") && l.starts_with("backend/"))
                    })
                    .map(|p| p.to_string())
                    .collect();
                if !lsp_targets.is_empty() {
                    if let Ok(resp) = query_warm_lsp_check(&root, &lsp_targets) {
                        let errs = format_warm_lsp_errors(&resp, 5);
                        if !errs.is_empty() {
                            notices.push(format!("[warm-lsp]\n{errs}"));
                        }
                        let clean_files: Vec<String> = resp
                            .get("cleanFiles")
                            .and_then(|v| v.as_array())
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                            .unwrap_or_default();
                        if !clean_files.is_empty() {
                            mark_session_files_checked(&root, sid, Some(&clean_files));
                        }
                    }
                }
            }
            for queued in drain_session_notices(&root, sid) {
                if !notices.contains(&queued) {
                    notices.push(queued);
                }
            }
            let _ = HashMap::<String, HashSet<usize>>::new();
            json!({ "ok": true, "notices": notices })
        }
        "todo_snapshot" => {
            let open_cnt = payload
                .get("openCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            update_session_todo_state(&root, sid, open_cnt);
            arm_session_continuation(&root, sid, open_cnt > 0);
            json!({ "ok": true })
        }
        "record_dispatch" => {
            let agent = payload.get("agentType").and_then(|v| v.as_str()).unwrap_or("");
            let cref = payload.get("contractRef").and_then(|v| v.as_str());
            record_session_dispatch(&root, sid, agent, cref);
            if let Some(pd) = payload.get("planDir").and_then(|v| v.as_str()) {
                let _ = pd;
                arm_session_continuation(&root, sid, true);
            }
            json!({ "ok": true })
        }
        "slice_completed" => {
            if let Some(sr) = payload.get("sliceRef").and_then(|v| v.as_str()) {
                record_session_slice_completed(&root, sid, sr);
            }
            json!({ "ok": true })
        }
        "compaction_summary" => {
            json!({ "summary": get_compaction_summary(&root, sid) })
        }
        "lsp_outcome" => {
            let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
            let reason = payload.get("reason").and_then(|v| v.as_str());
            record_lsp_outcome(&root, ok, reason);
            json!({ "ok": true })
        }
        "subagent_stop_gate" => {
            let active = payload
                .get("stopHookActive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if active {
                return json!({});
            }
            let agent_name = payload
                .get("agentName")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let txt = payload
                .get("lastAssistantText")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Some(reason) = check_subagent_stop_gate(&root, agent_name, sid, txt) {
                json!({ "decision": "block", "reason": reason })
            } else {
                json!({})
            }
        }
        "stop_gate" => {
            let txt = payload
                .get("lastAssistantText")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let active = payload
                .get("stopHookActive")
                .and_then(|v| v.as_bool())
                .or_else(|| payload.get("signalAborted").and_then(|v| v.as_bool()))
                .unwrap_or(false);
            if let Some(reason) = evaluate_main_stop_gate(&root, sid, txt, active) {
                json!({ "decision": "block", "reason": reason })
            } else {
                json!({})
            }
        }
        _ => json!({ "ok": true }),
    }
}

pub fn evaluate_hook_value(kind: &str, payload: &Value) -> Value {
    match kind {
        "agy-pre" => evaluate_agy_pre(payload),
        "agy-lifecycle" => evaluate_agy_lifecycle(payload),
        "claude" => evaluate_claude_hook(payload),
        "codex" => evaluate_codex_hook(payload),
        "omp-guard" => evaluate_omp_guard(payload),
        "omp-dispatch" => evaluate_omp_dispatch(payload),
        "omp-lifecycle" | "omp-stop" => evaluate_omp_lifecycle(payload),
        _ => json!({}),
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast hook <agy-pre|agy-lifecycle|claude|codex|omp-guard|omp-dispatch|omp-lifecycle>"
        );
        return EXIT_OK;
    }
    let kind = args[0].as_str();
    let mut stdin_buf = String::new();
    if std::io::stdin().read_to_string(&mut stdin_buf).is_err() || stdin_buf.trim().is_empty() {
        return EXIT_OK;
    }
    let payload: Value = match serde_json::from_str(&stdin_buf) {
        Ok(v) => v,
        Err(_) => return EXIT_OK,
    };
    let resp = evaluate_hook_value(kind, &payload);
    if !resp.as_object().map(|m| m.is_empty()).unwrap_or(true) {
        let mut s = serde_json::to_string(&resp).unwrap();
        s.push('\n');
        let _ = std::io::stdout().write_all(s.as_bytes());
    }
    let _ = (to_posix_rel, Map::<String, Value>::new());
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_transcript(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "cogain-fast-hook-test-{}-{}-{name}.jsonl",
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn infer_role_supports_wave_prefixes_and_role_marker() {
        assert_eq!(infer_role_from_swarm_name("ta1-e2e", ""), Some("test-author"));
        assert_eq!(infer_role_from_swarm_name("test-e2e", ""), Some("test-author"));
        assert_eq!(infer_role_from_swarm_name("ver1-check", ""), Some("verifier"));
        assert_eq!(infer_role_from_swarm_name("be1-seed", ""), Some("backend-specialist"));
        assert_eq!(infer_role_from_swarm_name("fe2-ui", ""), Some("frontend-specialist"));
        let padded_brief = format!("{}[role: test-author]\nallowed_paths: foo", "a".repeat(300));
        assert_eq!(infer_role_from_swarm_name("custom-worker", &padded_brief), Some("test-author"));
    }

    #[test]
    fn resolve_role_reads_second_line_for_agy_swarm_worker() {
        let path = unique_temp_transcript("swarm-worker");
        let line1 = json!({
            "step_index": 0,
            "type": "SYSTEM_MESSAGE",
            "content": "<SYSTEM_MESSAGE>\n[Message] content=[swarm] new board message #1\n</SYSTEM_MESSAGE>"
        });
        let line2 = json!({
            "step_index": 1,
            "type": "SYSTEM_MESSAGE",
            "content": "You have just started. Your assignment (recorded on the board as #1 for @ta1-e2e):\n\n[role: test-author]"
        });
        fs::write(&path, format!("{line1}\n{line2}\n")).unwrap();
        let resolved = resolve_role_from_transcript_path(&path);
        let _ = fs::remove_file(&path);
        assert_eq!(resolved, Some(("test-author".to_string(), Some("ta1-e2e".to_string()))));
    }

    #[test]
    fn resolve_role_detects_main_on_user_input() {
        let path = unique_temp_transcript("main-user");
        let line1 = json!({
            "step_index": 0,
            "type": "USER_INPUT",
            "content": "hello"
        });
        fs::write(&path, format!("{line1}\n")).unwrap();
        let resolved = resolve_role_from_transcript_path(&path);
        let _ = fs::remove_file(&path);
        assert_eq!(resolved, Some(("main".to_string(), None)));
    }

    fn unique_temp_repo(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "cogain-fast-repo-test-{}-{}-{name}",
            std::process::id(),
            nanos
        ));
        let _ = fs::create_dir_all(root.join(".agent/contracts"));
        fs::write(root.join(".agent/contracts/agent-registry.json"), "{}").unwrap();
        root
    }

    #[test]
    fn has_payload_error_ignores_empty_string_and_false() {
        assert!(!has_payload_error(&json!({})));
        assert!(!has_payload_error(&json!({ "error": null })));
        assert!(!has_payload_error(&json!({ "error": "" })));
        assert!(!has_payload_error(&json!({ "error": "   " })));
        assert!(!has_payload_error(&json!({ "error": false })));
        assert!(has_payload_error(&json!({ "error": true })));
        assert!(has_payload_error(&json!({ "error": "boom" })));
    }

    #[test]
    fn agy_lifecycle_exempts_stop_gate_while_background_task_running_and_resumes_after_done() {
        let root = unique_temp_repo("bg-task");
        let conv = "conv-bg-test";
        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "toolCall": {
                "name": "update_steps",
                "args": { "steps": [{ "title": "Wait seed", "status": "in_progress" }] }
            }
        }));
        let blocked_before = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": false,
            "lastAssistantMessage": "working"
        }));
        assert_eq!(blocked_before.get("decision").and_then(|v| v.as_str()), Some("continue"));

        let canceled_stop = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "terminationReason": "USER_CANCELED",
            "fullyIdle": true,
            "continuationActive": false,
            "lastAssistantMessage": "working"
        }));
        assert!(canceled_stop.as_object().map(|m| m.is_empty()).unwrap_or(false));

        let busy_stop = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": false,
            "continuationActive": false,
            "lastAssistantMessage": "working"
        }));
        assert!(busy_stop.as_object().map(|m| m.is_empty()).unwrap_or(false));

        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "error": "",
            "toolCall": { "name": "run_command", "args": { "CommandLine": "node seed.cjs" } },
            "toolResult": "Tool is running as a background task with task id: conv-bg-test/task-1037\n"
        }));
        let allowed_while_running = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "lastAssistantMessage": "waiting for background seed"
        }));
        assert!(allowed_while_running.as_object().map(|m| m.is_empty()).unwrap_or(false));

        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "toolCall": {
                "name": "manage_task",
                "args": { "Action": "status", "TaskId": "conv-bg-test/task-1037" }
            },
            "toolResult": "Task: conv-bg-test/task-1037\nStatus: DONE\n"
        }));
        let blocked_after_done = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": false,
            "lastAssistantMessage": "still need next steps"
        }));
        let _ = fs::remove_dir_all(&root);
        assert_eq!(blocked_after_done.get("decision").and_then(|v| v.as_str()), Some("continue"));
    }

    #[test]
    fn agy_post_tool_queues_notices_for_pre_invocation_drain_once() {
        let root = unique_temp_repo("preinv-queue");
        let conv = "conv-preinv-test";
        let post = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "error": "exit status 1",
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": "bash frontend/fast-check.sh bizdoc --quick" }
            }
        }));
        assert!(post.get("additionalContext").is_none());

        enqueue_session_notices(&root, conv, &["[PREMISE-CHECK] sample notice".to_string()]);
        let pre1 = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PreInvocation",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "invocationNum": 1
        }));
        let msg = pre1
            .pointer("/injectSteps/0/systemMessage/systemMessage")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(msg.contains("[PREMISE-CHECK]"));

        let pre2 = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PreInvocation",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "invocationNum": 2
        }));
        let _ = fs::remove_dir_all(&root);
        assert!(pre2.as_object().map(|m| m.is_empty()).unwrap_or(false));
    }

    #[test]
    fn agy_lifecycle_swarm_add_with_empty_error_records_active_worker() {
        let root = unique_temp_repo("swarm-err");
        let conv = "conv-swarm-test";
        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "error": "",
            "toolCall": {
                "name": "swarm",
                "args": { "action": "add", "name": "be1-seed", "brief": "[role: backend-specialist]" }
            },
            "toolResult": { "output": "{\"status\":\"added\",\"name\":\"be1-seed\"}" }
        }));
        let sessions = crate::lifecycle::read_all_active_sessions(&root);
        let workers = sessions
            .get(conv)
            .and_then(|s| s.get("activeSwarmWorkers"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(workers.iter().any(|v| v.as_str() == Some("be1-seed")));

        record_hook_friction(&root, "guard-deny", "main", "R1-test-runner", "dotnet test", "blocked");
        let fric_raw = fs::read_to_string(root.join(".agent/reports/agent-friction.jsonl")).unwrap();
        let fric_val: Value = serde_json::from_str(fric_raw.lines().last().unwrap()).unwrap();
        assert_eq!(fric_val.get("v").and_then(|v| v.as_u64()), Some(2));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn transcript_bg_task_active_when_unclosed() {
        let log = concat!(
            r#"{"type":"PLANNER_RESPONSE","content":"docs: Tool is running as a background task with task id: conv-1/task-999"}"#,
            "\n",
            r#"{"type":"GENERIC","content":"Created At: 2026-12-04\nTool is running as a background task with task id: conv-1/task-100\nTask logs..."}"#,
            "\n"
        );
        assert!(has_active_bg_task_in_transcript_str(log));
    }

    #[test]
    fn transcript_bg_task_cleared_when_finished_or_canceled() {
        let finished = concat!(
            r#"{"type":"GENERIC","content":"Tool is running as a background task with task id: conv-1/task-101\n"}"#,
            "\n",
            r#"{"type":"SYSTEM_MESSAGE","content":"[Message] content=Task id \"conv-1/task-101\" finished with result:\nexit 0"}"#,
            "\n",
            r#"{"type":"GENERIC","content":"Tool is running as a background task with task id: conv-1/task-102\n"}"#,
            "\n",
            r#"{"type":"GENERIC","content":"Task \"conv-1/task-102\" cancelled."}"#,
            "\n"
        );
        assert!(!has_active_bg_task_in_transcript_str(finished));
    }

    #[test]
    fn agy_pretooluse_hook_fails_closed_when_guard_binary_and_script_missing() {
        let repo_root = resolve_target_root(None).unwrap();
        let hooks_raw = fs::read_to_string(repo_root.join(".agent/harness/agy/hooks.json")).unwrap();
        let hooks_val: Value = serde_json::from_str(&hooks_raw).unwrap();
        let cmd_str = hooks_val
            .pointer("/cogain-boundary-guard/PreToolUse/0/hooks/0/command")
            .and_then(|v| v.as_str())
            .expect("PreToolUse command must exist");

        let empty_dir = std::env::temp_dir().join(format!(
            "cogain-hook-missing-guard-{}",
            std::process::id()
        ));
        let nested = empty_dir.join("child");
        fs::create_dir_all(&nested).unwrap();

        let out = std::process::Command::new("sh")
            .args(["-c", cmd_str])
            .current_dir(&nested)
            .env("COGAIN_FAST_BIN", "/nonexistent/cogain-fast-missing")
            .output()
            .expect("sh must run PreToolUse command");
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let parsed: Value = serde_json::from_str(stdout.trim()).expect("hook output must be valid JSON");
        assert_eq!(parsed.get("decision").and_then(|v| v.as_str()), Some("deny"));
        assert!(parsed
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("ensure-rust-tools.sh"));
        let _ = fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn check_outcome_never_treats_unknown_or_bg_task_or_fake_stdout_as_wrong_status() {
        // Payload thiếu metadata exitCode/isError -> Unknown (không được biến thành Passed)
        assert_eq!(
            determine_agy_check_outcome(&json!({ "toolResult": { "output": "Exit code: 1\n" } }), "Exit code: 1\n"),
            CheckOutcome::Unknown
        );
        // Lệnh có stdout "Exit code: 1\n" nhưng exitCode thật = 0 -> Passed (không bị regex stdout lừa)
        assert_eq!(
            determine_agy_check_outcome(
                &json!({ "toolResult": { "exitCode": 0, "output": "Exit code: 1\n" } }),
                "Exit code: 1\n"
            ),
            CheckOutcome::Passed
        );
        // Lệnh fail thật exitCode = 1 -> Failed
        assert_eq!(
            determine_agy_check_outcome(
                &json!({ "toolResult": { "exitCode": 1, "output": "" } }),
                ""
            ),
            CheckOutcome::Failed
        );
        // Lệnh đang chạy nền -> Unknown (không xóa dirtyFiles / checkFailures)
        assert_eq!(
            determine_agy_check_outcome(
                &json!({ "error": "", "toolResult": "Tool is running as a background task with task id: c1/task-9\n" }),
                "Tool is running as a background task with task id: c1/task-9\n"
            ),
            CheckOutcome::Unknown
        );
        // Claude / OMP không có metadata -> Unknown
        assert_eq!(determine_claude_check_outcome(&json!({})), CheckOutcome::Unknown);
        assert_eq!(determine_claude_check_outcome(&json!({ "tool_response": { "exitCode": 0 } })), CheckOutcome::Passed);
        assert_eq!(determine_claude_check_outcome(&json!({ "is_error": true })), CheckOutcome::Failed);
        assert_eq!(determine_omp_check_outcome(&json!({})), CheckOutcome::Unknown);
        assert_eq!(determine_omp_check_outcome(&json!({ "isError": false })), CheckOutcome::Passed);
        assert_eq!(determine_omp_check_outcome(&json!({ "isError": true })), CheckOutcome::Failed);
    }

    #[test]
    fn omp_ts_prefilter_is_superset_of_rust_check_classifier() {
        let repo_root = resolve_target_root(None).unwrap();
        let ts_src = fs::read_to_string(
            repo_root.join(".agent/harness/omp/hooks/pre/workflow-context.ts"),
        )
        .expect("workflow-context.ts must exist");
        let regex_re = Regex::new(r"return /([^/\n]+)/\.test\(cmd\);").unwrap();
        let ts_pat = regex_re
            .captures(&ts_src)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .expect("shouldRunToolResultHook bash regex must exist");
        let ts_re = Regex::new(ts_pat).expect("TS bash prefilter regex must compile in Rust");

        let corpus = [
            "cogain-lsp check frontend/bizdoc/src/a.tsx",
            "lsp-cli check backend/src/A.cs",
            "bash frontend/fast-check.sh bizdoc --quick",
            "bash backend/fast-build.sh backend/src/Services/ERP/ERP.API/ERP.API.csproj",
            "dotnet build backend/src/Services/ERP/ERP.API/ERP.API.csproj",
            "dotnet test backend/tests/Architecture.Tests/Architecture.Tests.csproj --filter X",
            "pnpm --dir frontend/bizdoc exec vitest run __tests__/cogain-invariants.test.ts",
            ".agent/scripts/ci-parity.sh",
            "cogain-fast check-i18n --baseline HEAD --file frontend/bizdoc/src/a.tsx",
            "cogain-fast gitlab-mr verify-gate --target develop",
            "cogain-fast validate-system --show-warnings",
            "bash -n frontend/fast-check.sh",
            "cargo test --manifest-path .agent/tools/cogain-fast/Cargo.toml",
            "cargo build --manifest-path .agent/tools/cogain-fast/Cargo.toml",
            "cargo check --manifest-path .agent/tools/cogain-fast/Cargo.toml",
        ];
        for cmd in corpus {
            assert!(
                crate::lifecycle::classify_check_scope(cmd).is_some(),
                "Rust classifier must recognize: {cmd}"
            );
            assert!(
                ts_re.is_match(cmd),
                "INV-08 violation: TS prefilter /{ts_pat}/ dropped command classified by Rust: {cmd}"
            );
        }
    }

    #[test]
    fn omp_guard_panel_mode_forces_reviewer_even_under_host_maintainer_state() {
        let root = resolve_target_root(None).unwrap();
        // Panel mode MUST block R5 secret read and R4 mutating bash even if host workspace is in maintainer mode
        let r5 = evaluate_omp_guard(&json!({
            "cwd": root.to_string_lossy(),
            "toolName": "read",
            "panelMode": true,
            "isSub": false,
            "input": { "path": ".env.nonexistent-probe" },
            "checks": [{ "tool_name": "Read", "tool_input": { "path": ".env.nonexistent-probe" } }]
        }));
        assert_eq!(r5["block"].as_bool(), Some(true), "panelMode must block R5: {r5}");

        let r4_mut = evaluate_omp_guard(&json!({
            "cwd": root.to_string_lossy(),
            "toolName": "bash",
            "panelMode": true,
            "isSub": false,
            "input": { "command": "cogain-fast pg-dev-exec --file /tmp/x.sql" },
            "checks": [{ "tool_name": "Bash", "tool_input": { "command": "cogain-fast pg-dev-exec --file /tmp/x.sql" } }]
        }));
        assert_eq!(r4_mut["block"].as_bool(), Some(true), "panelMode must block mutating bash: {r4_mut}");

        let r4_ok = evaluate_omp_guard(&json!({
            "cwd": root.to_string_lossy(),
            "toolName": "bash",
            "panelMode": true,
            "isSub": false,
            "input": { "command": "cogain-fast inventory --mode callers --symbol BaseService" },
            "checks": [{ "tool_name": "Bash", "tool_input": { "command": "cogain-fast inventory --mode callers --symbol BaseService" } }]
        }));
        assert_ne!(r4_ok["block"].as_bool(), Some(true), "panelMode must allow local fast readonly bash: {r4_ok}");
    }

    #[test]
    fn omp_boundary_guard_ts_distinguishes_empty_allow_from_fail_closed_error() {
        let root = resolve_target_root(None).unwrap();
        let ts_src = fs::read_to_string(
            root.join(".agent/harness/omp/hooks/pre/boundary-guard.ts"),
        )
        .expect("boundary-guard.ts must exist");
        // Empty stdout on exit 0 means ALLOW (`{}`), NEVER `null` (which means guard crash/unavailable)
        assert!(
            ts_src.contains("if (!out) return {};"),
            "boundary-guard.ts must return `{{}}` on empty stdout so panel fail-closed does not block ALLOW"
        );
        assert!(
            ts_src.contains("if (isPanel && decision === null)"),
            "boundary-guard.ts must fail closed in panel mode when omp-guard crashes or fails"
        );
        for tok in ["toolName === \"glob\"", "toolName === \"ast_grep\"", "COGAIN_PANEL_MODE === \"1\"", "panelMode: true"] {
            assert!(
                ts_src.contains(tok),
                "boundary-guard.ts missing required panel/R5 guard invariant token: {tok}"
            );
        }
    }

    #[test]
    fn invoke_subagent_allows_scoped_coding_specialist_and_suppresses_sibling_warning() {
        let root = unique_temp_repo("invoke-sub");
        let denied = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-conv",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "backend-specialist",
                    "Role": "HR Builder",
                    "Prompt": "Sửa HR service giúp tôi"
                }
            }
        }));
        assert_eq!(denied["decision"].as_str(), Some("deny"), "missing allowed_paths/acceptance must deny");

        let allowed = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-conv",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "backend-specialist",
                    "Role": "HR Builder",
                    "Prompt": "allowed_paths: backend/src/Services/HR/**\nacceptance: fast-build HR.API.csproj pass"
                }
            }
        }));
        assert_eq!(allowed["decision"].as_str(), Some("allow"), "scoped coding specialist must allow via invoke_subagent: {allowed}");

        // PostToolUse binds child role and parentSessionId
        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-conv",
            "toolCall": {
                "name": "invoke_subagent",
                "args": { "TypeName": "test-author", "Prompt": "allowed_paths: backend/tests/**\nacceptance: pass" }
            },
            "toolResult": "{\"conversationId\":\"child-ta-001\"}"
        }));
        assert_eq!(
            resolve_agy_conversation_role(&root, "child-ta-001").as_deref(),
            Some("test-author")
        );
        crate::lifecycle::record_session_edit(&root, "child-ta-001", "backend/tests/SampleTests.cs");
        let false_warn = crate::lifecycle::detect_recent_other_sessions(&root, "parent-conv", 20 * 60 * 1000, false);
        assert!(false_warn.is_none(), "child session must not trigger concurrent-session-warning on parent: {false_warn:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn semantic_dispatch_gate_replays_live_sessions_and_blocks_vague_prompts() {
        let root = unique_temp_repo("semantic-dispatch");

        // 1. Exact replay of rejected c05ffa3f BE & FE briefs + natural headings + swarm readonly worker -> MUST ALLOW
        let live_valid_briefs = [
            "### `allowed_paths`\n- `backend/scripts/seed_dev_delivery_acceptance_report.cjs`\n- `backend/src/Services/ServiceDesk/ServiceDesk.Services/Implement/SalesOrders/SalesOrderService.cs`\n### Yêu cầu Thực thi Chi tiết & Bất biến Phải Khóa\n- Xóa 2 endpoint thừa Approve và Process; giữ bất biến 1-1 Báo giá -> SalesOrder.\n### Kiểm chứng Bắt buộc Trước Khi Báo Cáo (`permitted_checks`)\n- `bash backend/fast-build.sh ServiceDesk.API.csproj`",
            "### Allowed Paths\n- frontend/bizdoc/src/routes/_app/sale/sale-order/-components/sale-order-form.tsx\n### Yêu cầu thay đổi\n- Bỏ form.watch('details') ở gốc form, bật disableEntryAnimation.\n### Validation:\n- bash frontend/fast-check.sh bizdoc --quick",
            "Phạm vi sửa:\n- backend/src/Services/HR/HR.Services/Implement/EmployeeService.cs\nBất biến cần khóa: giữ nguyên nullability mã nhân viên và chạy cogain-fast verify xanh.",
        ];
        for (idx, prompt) in live_valid_briefs.iter().enumerate() {
            let res = evaluate_agy_pre(&json!({
                "cwd": root.to_string_lossy(),
                "conversationId": "parent-replay",
                "toolCall": {
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": if idx == 1 { "frontend-specialist" } else { "backend-specialist" },
                        "Role": "Replay Worker",
                        "Prompt": prompt
                    }
                }
            }));
            assert_eq!(
                res["decision"].as_str(),
                Some("allow"),
                "live valid brief #{idx} must NEVER be falsely denied: {res}"
            );
        }

        // Custom swarm audit worker explicitly marked read-only -> MUST ALLOW without allowed_paths
        let ro_swarm = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-replay",
            "toolCall": {
                "name": "swarm",
                "args": {
                    "action": "add",
                    "name": "custom-opus-check",
                    "brief": "Nhiệm vụ CHỈ ĐỌC, CẤM sửa file. Kiểm toán luồng giao dịch SalesOrder và trả phản ví dụ."
                }
            }
        }));
        assert_eq!(ro_swarm["decision"].as_str(), Some("allow"), "read-only swarm worker must allow: {ro_swarm}");

        // 2. Genuinely unscoped or criteria-free lazy prompts -> MUST DENY with specific actionable hint
        let bad_no_scope = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-replay",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "backend-specialist",
                    "Role": "Lazy Worker",
                    "Prompt": "Bất biến cần khóa: giữ nguyên API và chạy bash backend/fast-build.sh HR.API.csproj pass"
                }
            }
        }));
        assert_eq!(bad_no_scope["decision"].as_str(), Some("deny"));
        assert!(bad_no_scope["reason"].as_str().unwrap_or("").contains("thiếu phạm vi đường dẫn"));

        let bad_no_criteria = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-replay",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "frontend-specialist",
                    "Role": "Lazy Worker",
                    "Prompt": "Sửa nhanh giao diện tệp frontend/bizdoc/src/App.tsx giúp tôi nhé"
                }
            }
        }));
        assert_eq!(bad_no_criteria["decision"].as_str(), Some("deny"));
        assert!(bad_no_criteria["reason"].as_str().unwrap_or("").contains("thiếu tiêu chí nghiệm thu"));

        // 3. Active invoke_subagent child in transcript blocks premature Stop-gate until sender=<cid> arrives
        let sub_running_log = concat!(
            r#"{"type":"GENERIC","content":"Created At: 2026-12-14\nCreated the following subagent:\n{\n  \"conversationId\":  \"592e9404-1720-430e-9ec4-d3c18fa88913\"\n}"}"#,
            "\n"
        );
        assert!(has_active_bg_task_in_transcript_str(sub_running_log));
        let sub_finished_log = format!(
            "{sub_running_log}{}\n",
            r#"{"type":"SYSTEM_MESSAGE","content":"<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-14T17:00:00Z sender=592e9404-1720-430e-9ec4-d3c18fa88913 content=Done\n</SYSTEM_MESSAGE>"}"#
        );
        assert!(!has_active_bg_task_in_transcript_str(&sub_finished_log));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn agy_parent_transcript_resolves_parallel_subagents_without_cross_role_poisoning_and_omp_auto_briefs() {
        let brain = std::env::temp_dir().join(format!("cogain-agy-brain-{}", std::process::id()));
        let _ = fs::remove_dir_all(&brain);
        let parent_cid = "c05ffa3f-parent";
        let be_cid = "2008bf4c-be";
        let ta_cid = "6f16a395-ta";

        let parent_log = brain.join(parent_cid).join(".system_generated/logs/transcript.jsonl");
        let be_log = brain.join(be_cid).join(".system_generated/logs/transcript.jsonl");
        let ta_log = brain.join(ta_cid).join(".system_generated/logs/transcript.jsonl");
        fs::create_dir_all(parent_log.parent().unwrap()).unwrap();
        fs::create_dir_all(be_log.parent().unwrap()).unwrap();
        fs::create_dir_all(ta_log.parent().unwrap()).unwrap();

        let be_prompt = "Chuẩn hóa toàn bộ câu thông báo lỗi trả về cho client trên 10 tệp Backend sang Tiếng Việt.";
        // Phản ví dụ thực tế sáng 15/12: test-author có nhắc chữ "backend-specialist" ở cuối prompt nhưng KHÔNG được nhận nhầm thành backend-specialist!
        let ta_prompt = "Đồng bộ các kiểm thử đơn vị và kiểm thử kiến trúc. Khi backend-specialist hoàn tất sửa production thì chạy dotnet test.";

        let planner_step = json!({
            "step_index": 644,
            "type": "PLANNER_RESPONSE",
            "tool_calls": [
                { "name": "update_steps", "args": { "steps": "[]" } },
                {
                    "name": "invoke_subagent",
                    "args": {
                        "Model": "\"inherit\"",
                        "TypeName": "\"backend-specialist\"",
                        "Prompt": serde_json::to_string(be_prompt).unwrap()
                    }
                },
                {
                    "name": "invoke_subagent",
                    "args": {
                        "Model": "\"inherit\"",
                        "TypeName": "\"test-author\"",
                        "Prompt": serde_json::to_string(ta_prompt).unwrap()
                    }
                }
            ]
        });

        // 1. In-flight race test (BEFORE GENERIC results are written to parent transcript!)
        fs::write(&parent_log, format!("{planner_step}\n")).unwrap();
        fs::write(
            &be_log,
            format!(
                "{}\n",
                json!({
                    "step_index": 0,
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("<SYSTEM_MESSAGE>\n[Message] sender={parent_cid} content={be_prompt}\n</SYSTEM_MESSAGE>")
                })
            ),
        )
        .unwrap();
        fs::write(
            &ta_log,
            format!(
                "{}\n",
                json!({
                    "step_index": 0,
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("<SYSTEM_MESSAGE>\n[Message] sender={parent_cid} content={ta_prompt}\n</SYSTEM_MESSAGE>")
                })
            ),
        )
        .unwrap();

        let (p1, r_be_inflight) = resolve_role_and_parent_from_brain(&brain, be_cid, &be_log);
        assert_eq!(p1.as_deref(), Some(parent_cid));
        assert_eq!(r_be_inflight.map(|x| x.0).as_deref(), Some("backend-specialist"));

        let (p2, r_ta_inflight) = resolve_role_and_parent_from_brain(&brain, ta_cid, &ta_log);
        assert_eq!(p2.as_deref(), Some(parent_cid));
        assert_eq!(
            r_ta_inflight.map(|x| x.0).as_deref(),
            Some("test-author"),
            "test-author mentioning backend-specialist must NEVER be cross-poisoned"
        );

        // 2. Post-GENERIC exact conversationId match + snake_case tool_result extraction
        let g0 = json!({ "step_index": 645, "type": "GENERIC", "content": "OK" });
        let g1 = json!({ "step_index": 646, "type": "GENERIC", "content": format!("Created the following subagent:\n{{\n  \"conversationId\": \"{be_cid}\"\n}}") });
        let g2 = json!({ "step_index": 647, "type": "GENERIC", "content": format!("Created the following subagent:\n{{\n  \"conversationId\": \"{ta_cid}\"\n}}") });
        fs::write(&parent_log, format!("{planner_step}\n{g0}\n{g1}\n{g2}\n")).unwrap();

        let (_, r_ta_exact) = resolve_role_and_parent_from_brain(&brain, ta_cid, &ta_log);
        assert_eq!(r_ta_exact.map(|x| x.0).as_deref(), Some("test-author"));

        assert!(extract_tool_output_text(&json!({
            "tool_result": format!("Created the following subagent: {{\"conversationId\":\"{be_cid}\"}}")
        }))
        .contains(be_cid));

        // 3. OMP virtual local:// URI never pollutes dirtyFiles & OMP subagent_brief compiles AUTO-XRAY + flags exact same-file collision
        let root = unique_temp_repo("omp-live-gaps");
        fs::create_dir_all(root.join("backend/src/Services/ServiceDesk")).unwrap();
        fs::write(
            root.join("backend/src/Services/ServiceDesk/SalesOrderRefSourceRegistry.cs"),
            "public sealed class SalesOrderRefSourceRegistry {\n    public Task ResolveAsync() => Task.CompletedTask;\n}\n",
        )
        .unwrap();

        let _ = evaluate_omp_lifecycle(&json!({
            "op": "tool_result",
            "cwd": root.to_string_lossy(),
            "sessionId": "omp-sess-1",
            "toolName": "write",
            "input": { "path": "local://so-ref-cache-contract.md", "content": "# contract" }
        }));
        let sessions = crate::lifecycle::read_all_active_sessions(&root);
        let omp_dirty = sessions
            .get("omp-sess-1")
            .and_then(|s| s.get("dirtyFiles"))
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        assert_eq!(omp_dirty, 0, "local:// virtual URI must never enter dirtyFiles");

        let brief_res = evaluate_omp_lifecycle(&json!({
            "op": "subagent_brief",
            "cwd": root.to_string_lossy(),
            "sessionId": "omp-sub-1",
            "agentName": "backend-specialist",
            "prompt": "Thực thi theo local://so-ref-cache-contract.md",
            "contractText": "allowed_paths:\n- backend/src/Services/ServiceDesk/SalesOrderRefSourceRegistry.cs"
        }));
        assert!(
            brief_res["briefing"]
                .as_str()
                .unwrap_or("")
                .contains("[COGAIN AUTO-XRAY BRIEFING"),
            "OMP subagent must receive AUTO-XRAY briefing from local:// contract: {brief_res}"
        );

        // Concurrent same-file collision between AGY and OMP
        crate::lifecycle::record_session_edit(
            &root,
            "agy-sess-1",
            "backend/src/Services/ServiceDesk/SalesOrderRefSourceRegistry.cs",
        );
        let omp_edit_res = evaluate_omp_lifecycle(&json!({
            "op": "tool_result",
            "cwd": root.to_string_lossy(),
            "sessionId": "omp-sess-1",
            "toolName": "write",
            "input": {
                "path": "backend/src/Services/ServiceDesk/SalesOrderRefSourceRegistry.cs",
                "content": "// updated"
            }
        }));
        let notices_str = serde_json::to_string(&omp_edit_res["notices"]).unwrap();
        assert!(
            notices_str.contains("XUNG ĐỘT TRÙNG TỆP") && notices_str.contains("SalesOrderRefSourceRegistry.cs"),
            "OMP must immediately warn on direct same-file concurrent edit: {notices_str}"
        );

        let _ = fs::remove_dir_all(&brain);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inv_learn_cross_harness_agy_and_omp_deliver_auto_ratchet_and_learned_recall() {
        let root = unique_temp_repo("cross-harness-learn");
        fs::create_dir_all(root.join(".planning/errors")).unwrap();
        fs::write(root.join(".planning/errors/FEEDBACK.jsonl"), "").unwrap();
        fs::create_dir_all(root.join("frontend/bizdoc/src")).unwrap();
        fs::write(
            root.join("frontend/bizdoc/src/SaleOrderForm.tsx"),
            "export function SaleOrderForm() { return null; }\n",
        )
        .unwrap();

        // 1. AGY PreInvocation reads <USER_REQUEST> from transcript and delivers [AUTO-RATCHET] on Turn 0!
        let tr_path = unique_temp_transcript("agy-learn-turn");
        let user_step = json!({
            "step_index": 42,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>\nmày sửa sao mà frontend/bizdoc/src/SaleOrderForm.tsx có lỗi này 1 phiên khác đang làm phải sửa cho mày nè? mày có thực sự test không?\n</USER_REQUEST>"
        });
        fs::write(&tr_path, format!("{user_step}\n")).unwrap();

        let agy_pre_res = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PreInvocation",
            "cwd": root.to_string_lossy(),
            "conversationId": "agy-main-learn",
            "invocationNum": 1,
            "transcriptPath": tr_path.to_string_lossy()
        }));
        let injected = agy_pre_res
            .pointer("/injectSteps/0/systemMessage/systemMessage")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(
            injected.contains("[AUTO-RATCHET]") && injected.contains("SaleOrderForm.tsx"),
            "AGY PreInvocation must capture user correction and inject [AUTO-RATCHET] immediately: {agy_pre_res}"
        );

        // 2. OMP reset_turn captures user correction AND returns [AUTO-RATCHET] in resp.notices!
        let omp_reset = evaluate_omp_lifecycle(&json!({
            "op": "reset_turn",
            "cwd": root.to_string_lossy(),
            "sessionId": "omp-main-learn",
            "userPrompt": "vấn đề nằm ở việc học liên tục tôi không muốn xuất hiện lỗi như vậy nữa đâu nhé"
        }));
        let omp_notices = serde_json::to_string(&omp_reset["notices"]).unwrap();
        assert!(
            omp_notices.contains("[AUTO-RATCHET]"),
            "OMP reset_turn must drain and return [AUTO-RATCHET] notices: {omp_reset}"
        );

        // 3. OMP subagent_brief & edit-time recall automatically surface open learned invariants for SaleOrderForm.tsx!
        let sub_brief = evaluate_omp_lifecycle(&json!({
            "op": "subagent_brief",
            "cwd": root.to_string_lossy(),
            "sessionId": "omp-sub-learn",
            "agentName": "frontend-specialist",
            "prompt": "allowed_paths: frontend/bizdoc/src/SaleOrderForm.tsx\nacceptance: fast-check"
        }));
        let brief_txt = sub_brief["briefing"].as_str().unwrap_or("");
        assert!(
            brief_txt.contains("FEEDBACK.jsonl") && brief_txt.contains("OPEN-DEBT"),
            "Turn-0 subagent auto-briefing must inject active learned invariants from FEEDBACK.jsonl: {brief_txt}"
        );

        let omp_edit = evaluate_omp_lifecycle(&json!({
            "op": "tool_result",
            "cwd": root.to_string_lossy(),
            "sessionId": "omp-worker-edit",
            "toolName": "edit",
            "input": { "path": "frontend/bizdoc/src/SaleOrderForm.tsx" }
        }));
        let edit_notices = serde_json::to_string(&omp_edit["notices"]).unwrap();
        assert!(
            edit_notices.contains("[LEARNED-INVARIANT]"),
            "Editing a file with open feedback debt must immediately emit [LEARNED-INVARIANT]: {omp_edit}"
        );

        let _ = fs::remove_file(&tr_path);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn blocks_builtin_research_and_scout_and_warns_unwired_worktree() {
        let root = std::env::temp_dir().join(format!(
            "cogain-dispatch-wt-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contracts/agent-registry.json"),
            root.join(".agent/contracts/agent-registry.json"),
        )
        .unwrap();
        // Simulate linked git worktree (`.git` as a file) without `.agents/hooks.json` or `.omp/hooks`
        fs::write(root.join(".git"), "gitdir: /tmp/fake-main/.git/worktrees/wt1\n").unwrap();

        // 1. AGY blocks built-in `research`, allows Cogain `researcher`
        let agy_deny = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "c-builtin-1",
            "toolCall": {
                "name": "invoke_subagent",
                "args": { "TypeName": "research", "Role": "Scout", "Prompt": "check files" }
            }
        }));
        assert_eq!(agy_deny["decision"], "deny");
        assert!(agy_deny["reason"].as_str().unwrap_or("").contains("researcher"));

        let agy_allow = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "c-builtin-1",
            "toolCall": {
                "name": "invoke_subagent",
                "args": { "TypeName": "researcher", "Role": "Investigator", "Prompt": "check files" }
            }
        }));
        assert_eq!(agy_allow["decision"], "allow");

        // 2. OMP blocks built-in `scout`, allows Cogain `researcher`
        let omp_block = evaluate_omp_dispatch(&json!({
            "cwd": root.to_string_lossy(),
            "toolName": "task",
            "input": { "tasks": [{ "agent": "scout", "task": "explore repo" }] }
        }));
        assert_eq!(omp_block["block"], true);
        assert!(omp_block["reason"].as_str().unwrap_or("").contains("researcher"));

        let omp_ok = evaluate_omp_dispatch(&json!({
            "cwd": root.to_string_lossy(),
            "toolName": "task",
            "input": { "tasks": [{ "agent": "researcher", "task": "explore repo" }] }
        }));
        assert!(omp_ok.get("block").is_none());

        // 3. Unwired linked worktree + empty workspacePaths emits warning once per session
        let first_notice = maybe_collect_worktree_wiring_notice(&root, "wt-sess-1", true);
        let msg = first_notice.expect("unwired worktree + empty workspace must warn");
        assert!(msg.contains("[WORKTREE-WIRING]") && msg.contains("cogain-fast treehouse --all"));
        assert!(msg.contains("[WORKSPACE-MISSING]"));
        assert!(
            maybe_collect_worktree_wiring_notice(&root, "wt-sess-1", true).is_none(),
            "must not repeat warning in same session"
        );

        // Once wired, no worktree warning fires for a fresh session
        fs::create_dir_all(root.join(".agents")).unwrap();
        fs::write(root.join(".agents/hooks.json"), "{}").unwrap();
        fs::create_dir_all(root.join(".omp/hooks")).unwrap();
        assert!(maybe_collect_worktree_wiring_notice(&root, "wt-sess-2", false).is_none());

        let _ = fs::remove_dir_all(&root);
    }
}

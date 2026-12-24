use crate::common::{resolve_target_root, to_posix_rel, EXIT_OK};
use crate::dispatch_check::{check_coding_assignment, extract_contract_ref_and_ver};
use crate::guard::{evaluate_boundary_checks_detailed, GuardOptions};
use crate::lifecycle::track_subagent_blocker;
use crate::lifecycle::{
    arm_session_continuation, bind_session_parent, build_changed_lines_map_from_checks,
    check_lsp_circuit, check_subagent_stop_gate, detect_recent_other_sessions,
    drain_session_notices, enqueue_session_notices, evaluate_main_stop_gate,
    format_warm_lsp_errors, get_compaction_summary, inspect_plan_dir_remaining,
    mark_session_files_checked, normalize_tool_checks, query_warm_lsp_check, record_lsp_outcome,
    record_session_bg_task, record_session_check_outcome,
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

use crate::gate_worker::{self, GateOutcome};
use crate::lifecycle::{claim_session_once, resolve_repo_rel_edit_path};

/// Gate Node của team trên các tệp vừa sửa: vi phạm thành `[gate]`; không kiểm được thì báo một lần mỗi phiên.
fn post_write_gate_notice(root: &Path, session_id: &str, checks: &[Value]) -> Option<String> {
    post_write_gate_notice_with(|r, files| gate_worker::check_gate(r, files, "HEAD"), root, session_id, checks)
}

/// Bản nhận hàm kiểm gate để test; hàm kiểm chỉ được gọi khi có tệp trong phạm vi gate.
fn post_write_gate_notice_with<F>(check: F, root: &Path, session_id: &str, checks: &[Value]) -> Option<String>
where
    F: FnOnce(&Path, &[String]) -> GateOutcome,
{
    let files: Vec<String> = checks
        .iter()
        .filter_map(|c| c.pointer("/tool_input/file_path").and_then(|v| v.as_str()))
        .filter_map(|fp| resolve_repo_rel_edit_path(root, fp))
        .filter(|rel| gate_worker::is_gate_scope(rel))
        .collect();
    if files.is_empty() {
        return None;
    }
    match check(root, &files) {
        GateOutcome::Checked(v) if v.is_empty() => None,
        GateOutcome::Checked(v) => {
            let body: Vec<String> = v
                .iter()
                .map(|x| {
                    let tag = if x.warn { "cảnh báo" } else { "lỗi" };
                    format!("  - [{tag}] {} {}:{} - {}", x.rule, x.file, x.line, x.message)
                })
                .collect();
            Some(format!("[gate]\n{}", body.join("\n")))
        }
        GateOutcome::Unavailable(reason) => claim_session_once(root, session_id, "gateUnavailableNotified")
            .then(|| format!("[gate] không kiểm được: {reason}")),
    }
}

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
        if n == "tester"
            || n.starts_with("tester-")
            || n == "verifier"
            || n.starts_with("verifier-")
            || n.starts_with("ver-")
            || n.starts_with("verify-")
            || (n.starts_with("ver")
                && n[3..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
            || n == "test-author"
            || n.starts_with("test-author-")
            || n.starts_with("test-")
            || n.starts_with("tests-")
            || (n.starts_with("test")
                && n[4..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
            || (n.starts_with("ta")
                && n[2..].chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-'))
        {
            return Some("tester");
        }
        if n == "researcher"
            || n == "scout"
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
        if n == "ui-designer"
            || n.starts_with("ui-design-")
            || n.starts_with("uid-")
        {
            return Some("ui-designer");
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
            "tester" | "test-author" | "verifier" => Some("tester"),
            "researcher" => Some("researcher"),
            "ui-designer" => Some("ui-designer"),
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
                            return Some(canonical_agent_role(&tn).to_string());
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
                return Some(canonical_agent_role(tn).to_string());
            }
        }
    }

    // Pass 3: nếu đợt invoke_subagent cuối cùng đồng nhất 1 TypeName duy nhất (ví dụ 3 backend-specialist song song)
    if !last_wave_roles.is_empty() {
        let first = canonical_agent_role(&last_wave_roles[0]);
        if last_wave_roles.iter().all(|r| canonical_agent_role(r) == first) {
            return Some(first.to_string());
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
            return Some(canonical_agent_role(cached).to_string());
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
        "backend-specialist"
            | "frontend-specialist"
            | "tester"
            | "test-author"
            | "harness-maintainer"
    )
}

fn canonical_agent_role(role: &str) -> &str {
    match role.to_ascii_lowercase().as_str() {
        "test-author" | "verifier" => "tester",
        _ => role,
    }
}

fn is_known_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "implementer"
            | "tester"
            | "test-author"
            | "verifier"
            | "researcher"
            | "scout"
            | "reviewer"
            | "code-reviewer"
            | "maintainer"
            | "architect"
            | "ui-designer"
            | "harness-maintainer"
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

    let conv_id = payload
        .get("conversationId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let resolve_caller_role = |r: &Path, cid: &str| -> Option<String> {
        payload
            .get("agentName")
            .or_else(|| payload.get("agent_type"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| resolve_agy_conversation_role(r, cid))
    };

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
        let conv_id = if conv_id.is_empty() { "default" } else { conv_id };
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
        let model_arg = args
            .get("Model")
            .or_else(|| args.get("model"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if is_known_role(tn)
            && !tn.eq_ignore_ascii_case("architect")
            && !model_arg.to_ascii_lowercase().contains("helium")
        {
            let reason = format!(
                "Trên AGY, subagent task/gate ('{tn}') bắt buộc truyền `Model: \"Gemini Helium (High)\"` (hoặc mức Helium phù hợp), không được bỏ trống hay dùng `inherit`/`flash`/`Hydrogen`; chỉ `architect` dùng `\"inherit\"`."
            );
            record_hook_friction(&root, "dispatch-gate-deny", "main", "agy-subagent-helium", tn, &reason);
            return json!({
                "decision": "deny",
                "reason": format!("[boundary-guard] {reason}")
            });
        }
        if audit_wave_capped(&root, conv_id, tn) {
            return json!({ "decision": "deny", "reason": audit_cap_msg() });
        }
        if is_coding_specialist(tn) {
            if let Err(reason) = check_coding_assignment(&root, None, Some(tn), "", prompt) {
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
            if inferred_role.is_some_and(|r| audit_wave_capped(&root, conv_id, r)) {
                return json!({ "decision": "deny", "reason": audit_cap_msg() });
            }
            let needs_coding_scope = match inferred_role {
                Some(r) => is_coding_specialist(r),
                None => !crate::dispatch_check::is_explicit_readonly_brief(brief),
            };
            if needs_coding_scope {
                if let Err(reason) = check_coding_assignment(&root, None, inferred_role, "", brief) {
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

    let agent_name = resolve_caller_role(&root, conv_id);
    let is_architect = agent_name
        .as_deref()
        .is_some_and(|r| r.eq_ignore_ascii_case("architect"));
    if is_architect && matches!(lower.as_str(), "run_command" | "runcommand" | "bash" | "shell" | "exec_command") {
        let reason = "[architect-no-shell] Role `architect` không được tự chạy lệnh shell (`run_command`) để dò dữ liệu; hãy giao `researcher` qua `invoke_subagent` (kèm `Model: \"Gemini Helium (High)\"`). Tự đọc đoạn mã quyết định bằng `read_file`.".to_string();
        record_hook_friction(&root, "architect-no-shell-deny", "architect", "R4-architect-no-shell", &tool_name, &reason);
        return json!({
            "decision": "deny",
            "reason": format!("[boundary-guard] {reason}")
        });
    }

    let base_cwd = cwd_s
        .or(ws_s)
        .map(PathBuf::from)
        .unwrap_or_else(|| root.clone());
    let checks = normalize_tool_checks(&tool_name, &args, &base_cwd);
    if checks.is_empty() {
        return json!({ "decision": "allow" });
    }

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

fn extract_out_arg(cmd: &str) -> Option<String> {
    let toks: Vec<&str> = cmd.split_whitespace().collect();
    for i in 0..toks.len() {
        if toks[i] == "--out" {
            if let Some(val) = toks.get(i + 1) {
                return Some(val.trim_matches(|c| c == '"' || c == '\'').to_string());
            }
        } else if let Some(val) = toks[i].strip_prefix("--out=") {
            return Some(val.trim_matches(|c| c == '"' || c == '\'').to_string());
        }
    }
    None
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
    let is_ui_probe = cmd.contains("ui-probe.cjs") || cmd.contains("run-ui-gate.cjs");
    let is_browser = cmd.contains("cogain-browser.cjs");
    if !is_ui_probe && !is_browser {
        return;
    }
    let Some(out_raw) = extract_out_arg(cmd) else {
        return;
    };
    let out_path = if Path::new(&out_raw).is_absolute() {
        PathBuf::from(&out_raw)
    } else {
        root.join(&out_raw)
    };
    let mut chosen = Vec::new();
    if is_ui_probe {
        let tel = out_path.join("telemetry.json");
        if tel.is_file() {
            chosen.push(crate::common::to_posix_rel(root, &tel));
        } else if out_path.join("batch-summary.json").is_file() {
            // Batch mode: ONLY scan immediate non-symlink subdirs inside `--out`
            if let Ok(rd) = fs::read_dir(&out_path) {
                let mut sub_tels: Vec<String> = rd
                    .flatten()
                    .filter_map(|ent| {
                        let p = ent.path();
                        let meta = fs::symlink_metadata(&p).ok()?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return None;
                        }
                        let st = p.join("telemetry.json");
                        if st.is_file() {
                            Some(crate::common::to_posix_rel(root, &st))
                        } else {
                            None
                        }
                    })
                    .collect();
                sub_tels.sort();
                chosen.extend(sub_tels);
            }
        }
    } else if out_path.is_file()
        && out_path.extension().and_then(|s| s.to_str()) == Some("json")
    {
        chosen.push(crate::common::to_posix_rel(root, &out_path));
    }
    if !chosen.is_empty() {
        record_session_ui_evidence(root, session_id, &chosen);
        match crate::verification_evidence::validate_ui_probe_evidence(root, &chosen) {
            Ok(proofs) => {
                for p in proofs {
                    if let Err(e) = crate::verification_evidence::append_proof_record(root, &p) {
                        eprintln!("[ui-probe-proof-rejected] ghi ledger lỗi: {e}");
                    }
                }
            }
            Err(errs) => {
                eprintln!("[ui-probe-proof-rejected] {}", errs.join("; "));
            }
        }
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

fn maybe_collect_debt_digest_notice(root: &Path, conv_id: &str) -> Option<String> {
    let (fp, notice) = crate::debt::maybe_debt_digest_notice(root)?;
    let should_emit = mutate_agy_conv_state(root, conv_id, |obj| {
        let prev = obj.get("lastDebtDigestFp").and_then(|v| v.as_str());
        if prev == Some(fp.as_str()) {
            false
        } else {
            obj.insert("lastDebtDigestFp".to_string(), json!(fp));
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

/// Tên subagent của một lần giao việc (OMP `task` gồm `tasks[]`, AGY `invoke_subagent` dùng `TypeName`, Claude `Task` dùng `subagent_type`).
fn dispatch_agent_names(tool: &str, args: &Value) -> Vec<String> {
    if !matches!(tool.to_ascii_lowercase().as_str(), "task" | "invoke_subagent" | "agent") {
        return Vec::new();
    }
    let items: Vec<&Value> = match args.get("tasks").and_then(|v| v.as_array()) {
        Some(arr) => arr.iter().collect(),
        None => vec![args],
    };
    const KEYS: [&str; 7] = ["agent", "agentType", "agent_type", "subagent_type", "subagentType", "TypeName", "typeName"];
    items
        .into_iter()
        .filter_map(|it| KEYS.iter().find_map(|k| it.get(*k).and_then(|v| v.as_str())))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Notice định tuyến blocker từ kết quả một lần giao subagent; không phải lệnh giao việc thì trả None.
fn dispatch_blocker_notice(root: &Path, session_id: &str, tool: &str, args: &Value, output: &str) -> Option<String> {
    let agents = dispatch_agent_names(tool, args);
    if agents.is_empty() {
        return None;
    }
    track_subagent_blocker(root, session_id, &agents, output)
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
                        let canonical_tn = canonical_agent_role(&tn.to_ascii_lowercase()).to_string();
                        mutate_agy_conv_state(&root, child_cid, |obj| {
                            obj.insert("role".to_string(), json!(canonical_tn));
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
            if let Some(n) = dispatch_blocker_notice(&root, conv_id, &tool_name, &args, &extract_tool_output_text(payload)) {
                notices.push(n);
            }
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
            for chk in &checks {
                if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
                    if crate::lifecycle::resolve_repo_rel_edit_path(&root, fp).is_none() {
                        continue;
                    }
                    record_session_edit(&root, conv_id, fp);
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
                if let Some(g) = post_write_gate_notice(&root, &conv_id, &checks) {
                    notices.push(g);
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
                if let Some(debt_notice) = maybe_collect_debt_digest_notice(&root, conv_id) {
                    drained.push(debt_notice);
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
            crate::plain_language::record_assistant_text(&root, conv_id, &txt_owned, "agy");
            let active = payload
                .get("continuationActive")
                .or_else(|| payload.get("stopHookActive"))
                .or_else(|| payload.get("stop_hook_active"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let reason = if let Some(sub_role) = resolve_agy_conversation_role(&root, conv_id) {
                if active {
                    None
                } else {
                    check_subagent_stop_gate(&root, &sub_role, conv_id, &txt_owned)
                }
            } else {
                evaluate_main_stop_gate(&root, conv_id, &txt_owned, active)
            };
            if let Some(reason) = reason {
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
                if audit_wave_capped(&root, session_id, sub_type) {
                    return json!({
                        "hookSpecificOutput": {
                            "hookEventName": "PreToolUse",
                            "permissionDecision": "deny",
                            "permissionDecisionReason": audit_cap_msg()
                        }
                    });
                }
                if is_coding_specialist(sub_type) {
                    let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                    if let Err(reason) = check_coding_assignment(&root, None, Some(sub_type), "", prompt) {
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
            if let Some(debt_notice) = maybe_collect_debt_digest_notice(&root, session_id) {
                notices.push(debt_notice);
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
            if let Some(n) = dispatch_blocker_notice(&root, session_id, &tool_name, &args, &extract_tool_output_text(payload)) {
                notices.push(n);
            }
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
            if let Some(g) = post_write_gate_notice(&root, session_id, &checks) {
                notices.push(g);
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
            crate::plain_language::record_assistant_text(&root, session_id, txt, "claude");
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

const MAX_REWORK_CONTINUATIONS_PER_HANDLE: u64 = 2;
const MAX_AUDIT_WAVES_PER_USER_TURN: u64 = 2;
pub(crate) const AUDIT_AGENTS: [&str; 1] = ["reviewer"];

fn audit_cap_msg() -> String {
    format!("[audit-loop-cap] Đã chạm trần {MAX_AUDIT_WAVES_PER_USER_TURN} đợt kiểm toán trong lượt này; hãy chạy cogain-fast verify và bàn giao.")
}

/// Đợt kiểm toán vượt trần của lượt: true khi `agent` thuộc AUDIT_AGENTS và đã đủ trần (mỗi lần gọi tính một đợt).
fn audit_wave_capped(root: &Path, session_id: &str, agent: &str) -> bool {
    AUDIT_AGENTS.contains(&agent) && !crate::lifecycle::claim_audit_wave(root, session_id, MAX_AUDIT_WAVES_PER_USER_TURN)
}

/// Đích `agent://<x>` có phải agent con thật để đếm vòng sửa tiếp không (không tính main, pid, `all`, `/model`, `/effort`).
pub fn is_rework_target(target: &str) -> bool {
    if target.is_empty() || target == "all" || target == "main" {
        return false;
    }
    if target.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    !(target.ends_with("/model") || target.ends_with("/effort"))
}

fn omp_write_gate(root: &Path, session_id: &str, path: &str) -> Value {
    let Some(target) = path.strip_prefix("agent://") else {
        return json!({});
    };
    if !is_rework_target(target) {
        return json!({});
    }
    if !crate::lifecycle::claim_rework_continuation(root, session_id, target, MAX_REWORK_CONTINUATIONS_PER_HANDLE) {
        return json!({
            "block": true,
            "reason": format!("[handle-retirement-cap] Handle '{target}' đã chạm trần {MAX_REWORK_CONTINUATIONS_PER_HANDLE} vòng gửi sửa tiếp; hãy mở specialist mới ngữ cảnh sạch.")
        });
    }
    json!({})
}

pub fn evaluate_omp_dispatch(payload: &Value) -> Value {
    let cwd_s = payload.get("cwd").and_then(|v| v.as_str());
    let Some(root) = find_repo_root_from(cwd_s) else {
        return json!({});
    };
    let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
    let session_id = payload.get("sessionId").and_then(|v| v.as_str()).unwrap_or("omp-main");
    if payload.get("toolName").and_then(|v| v.as_str()) == Some("write") {
        let path = input.get("path").and_then(|v| v.as_str()).unwrap_or("");
        return omp_write_gate(&root, session_id, path);
    }
    let items: Vec<Value> = if let Some(arr) = input.get("tasks").and_then(|v| v.as_array()) {
        arr.clone()
    } else {
        vec![input.clone()]
    };
    // `context` là phần brief dùng chung của cả lô: gate đọc gộp để vị trí thông tin không đổi quyết định (I1).
    let shared_context = input.get("context").and_then(|v| v.as_str()).unwrap_or("");
    let local_root = payload.get("localRoot").and_then(|v| v.as_str()).map(PathBuf::from);
    let audit = items.iter().any(|it| {
        it.get("agent")
            .and_then(|v| v.as_str())
            .is_some_and(|a| AUDIT_AGENTS.contains(&a))
    });
    if audit && !crate::lifecycle::claim_audit_wave(&root, session_id, MAX_AUDIT_WAVES_PER_USER_TURN) {
            return json!({
            "block": true,
            "reason": audit_cap_msg()
        });
    }
    for item in &items {
        let agent = item.get("agent").and_then(|v| v.as_str()).unwrap_or("");
        if is_coding_specialist(agent) {
            let task_text = item.get("task").and_then(|v| v.as_str()).unwrap_or("");
            if let Err(reason) =
                check_coding_assignment(&root, local_root.as_deref(), Some(agent), shared_context, task_text)
            {
                let target = item.get("name").and_then(|v| v.as_str()).unwrap_or(agent);
                record_hook_friction(&root, "dispatch-gate-deny", "main", "dispatch-gate", target, &reason);
                return json!({
                    "block": true,
                    "reason": format!("[dispatch-gate] {target}: {reason}")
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
        "assistant_text" => {
            // Đo thuật ngữ nội bộ của câu trả lời Main (subagent không tính).
            if !payload.get("isSub").and_then(|v| v.as_bool()).unwrap_or(false) {
                if let Some(text) = payload.get("text").and_then(|v| v.as_str()) {
                    crate::plain_language::record_assistant_text(&root, sid, text, "omp");
                }
            }
            json!({ "ok": true })
        }
        "search_pressure_gate" => {
            let agent = payload.get("agentName").and_then(|v| v.as_str()).unwrap_or("");
            let tool = payload.get("toolName").and_then(|v| v.as_str()).unwrap_or("");
            let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
            match crate::lifecycle::search_pressure_gate(&root, sid, agent, tool, &input) {
                Some(reason) => json!({ "block": true, "reason": reason }),
                None => json!({}),
            }
        }
        "reset_turn" => {
            let prompt = payload.get("userPrompt").and_then(|v| v.as_str());
            reset_session_turn_counters(&root, sid, prompt);
            let mut notices = drain_session_notices(&root, sid);
            if let Some(drift_notice) = maybe_collect_upstream_rule_drift_notice(&root, sid) {
                notices.push(drift_notice);
            }
            if let Some(debt_notice) = maybe_collect_debt_digest_notice(&root, sid) {
                notices.push(debt_notice);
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
            if payload.get("isSub").and_then(|v| v.as_bool()) != Some(true) {
                let out = payload.get("outputText").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(n) = dispatch_blocker_notice(&root, sid, tool_name, &input, out) {
                    notices.push(n);
                }
            }
            if let Some(hint) = crate::lifecycle::track_omp_raw_search(&root, sid, tool_name, &input) {
                notices.push(hint);
            }
            if let Some(nudge) = crate::lifecycle::search_pressure_nudge(&root, sid) {
                notices.push(nudge);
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
            let mut edited_any = false;
            for chk in &checks {
                if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
                    if crate::lifecycle::resolve_repo_rel_edit_path(&root, fp).is_some() {
                        record_session_edit(&root, sid, fp);
                        edited_any = true;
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
                if let Some(g) = post_write_gate_notice(&root, &sid, &checks) {
                    notices.push(g);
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
    use crate::intel_engine::LintViolation;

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
        assert_eq!(infer_role_from_swarm_name("ta1-e2e", ""), Some("tester"));
        assert_eq!(infer_role_from_swarm_name("test-e2e", ""), Some("tester"));
        assert_eq!(infer_role_from_swarm_name("ver1-check", ""), Some("tester"));
        assert_eq!(infer_role_from_swarm_name("tester-1", ""), Some("tester"));
        assert_eq!(infer_role_from_swarm_name("be1-seed", ""), Some("backend-specialist"));
        assert_eq!(infer_role_from_swarm_name("fe2-ui", ""), Some("frontend-specialist"));
        let padded_brief = format!("{}[role: test-author]\nallowed_paths: foo", "a".repeat(300));
        assert_eq!(infer_role_from_swarm_name("custom-worker", &padded_brief), Some("tester"));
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
        assert_eq!(resolved, Some(("tester".to_string(), Some("ta1-e2e".to_string()))));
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
    fn agy_stop_routes_subagent_to_subagent_gate_without_deadlocking_on_main_feedback() {
        let root = unique_temp_repo("agy-subagent-stop");
        let conv = "conv-hm-sub";
        mutate_agy_conv_state(&root, conv, |obj| {
            obj.insert("role".to_string(), json!("harness-maintainer"));
        });
        fs::create_dir_all(root.join(".planning/errors")).unwrap();
        fs::write(
            root.join(".planning/errors/FEEDBACK.jsonl"),
            serde_json::json!({
                "v": 1,
                "id": "FB-20261221-02",
                "at": "2026-12-21T03:00:00Z",
                "source": "user-correction",
                "escaped": true,
                "repeated": true,
                "recurrence_key": "audit-finding-needs-repro",
                "scope": { "paths": [".agent/agents/architect.md"], "archetype": null },
                "symptom": "Open debt on architect.md",
                "status": "triaged"
            })
            .to_string()
                + "\n",
        )
        .unwrap();
        crate::lifecycle::record_session_edit(&root, conv, ".agent/agents/architect.md");

        let res = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": false,
            "lastAssistantMessage": "Goal: sync\nChecks: cargo test -> pass"
        }));
        let _ = fs::remove_dir_all(&root);
        assert!(
            res.as_object().map(|m| m.is_empty()).unwrap_or(false),
            "subagent unable to write .planning/ must route to subagent_stop_gate and not deadlock on Main FEEDBACK.jsonl: {res}"
        );
    }

    #[test]
    fn env_blocker_detector_matches_env_class_and_legacy_markers_only() {
        use crate::lifecycle::detect_env_blocker;
        assert_eq!(detect_env_blocker("BLOCKER: env-build | tried: x | owner: y").as_deref(), Some("env-build"));
        assert_eq!(detect_env_blocker("Backend chưa sẵn sàng (needs_build)").as_deref(), Some("env-build"));
        assert_eq!(detect_env_blocker("BLOCKER: data-seed | tried: x").as_deref(), Some("data-seed"));
        assert_eq!(detect_env_blocker("BLOCKER: business | cần chốt công thức lương"), None);
        assert_eq!(detect_env_blocker("BLOCKER: red-zone | migration"), None);
        assert_eq!(detect_env_blocker("```\nneeds_build\n```\nPASS 5/5"), None);
        assert_eq!(detect_env_blocker("PASS 5/5 không có blocker"), None);
    }

    #[test]
    fn omp_env_blocker_blocks_main_stop_until_blocked_agent_is_redispatched() {
        let root = unique_temp_repo("env-blocker-omp");
        let sid = "omp-env-blocker";
        let cwd = root.to_string_lossy().to_string();
        let report = evaluate_omp_lifecycle(&json!({
            "op": "tool_result", "cwd": cwd, "sessionId": sid, "isSub": false,
            "toolName": "task", "input": { "agent": "tester", "task": "ui-probe" },
            "outputText": "Backend chưa sẵn sàng (needs_build). BLOCKER: env-build | tried: ui-probe --ensure-stack | owner: backend-specialist"
        }));
        let notices = report.get("notices").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert!(notices.iter().any(|n| n.as_str().is_some_and(|s| s.contains("[BLOCKER-ROUTE]"))), "{report}");

        let hoi = "Hộp thư Quyết định: (1) chạy build (2) bỏ qua";
        let blocked = evaluate_main_stop_gate(&root, sid, hoi, false);
        assert!(blocked.as_deref().is_some_and(|r| r.contains("[BLOCKER-ROUTE]")), "{blocked:?}");

        let _ = evaluate_omp_lifecycle(&json!({
            "op": "tool_result", "cwd": cwd, "sessionId": sid, "isSub": false,
            "toolName": "task", "input": { "agent": "backend-specialist" }, "outputText": "Build OK"
        }));
        assert!(evaluate_main_stop_gate(&root, sid, hoi, false).is_some(), "owner xong nhưng tester chưa giao lại");

        let _ = evaluate_omp_lifecycle(&json!({
            "op": "tool_result", "cwd": cwd, "sessionId": sid, "isSub": false,
            "toolName": "task", "input": { "agent": "tester" }, "outputText": "PASS 5/5"
        }));
        assert_eq!(evaluate_main_stop_gate(&root, sid, "Đã xong", false), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn env_blocker_stop_gate_is_bounded_and_ignores_business_and_non_dispatch() {
        let root = unique_temp_repo("env-blocker-bounds");
        let cwd = root.to_string_lossy().to_string();
        let _ = evaluate_omp_lifecycle(&json!({
            "op": "tool_result", "cwd": cwd, "sessionId": "bounded", "isSub": false,
            "toolName": "task", "input": { "agent": "tester" }, "outputText": "BLOCKER: permission | tried: x"
        }));
        for _ in 0..3 {
            assert!(evaluate_main_stop_gate(&root, "bounded", "x", false).is_some());
        }
        assert_eq!(evaluate_main_stop_gate(&root, "bounded", "x", false), None, "phải nhường sau 3 lần chặn");

        let _ = evaluate_omp_lifecycle(&json!({
            "op": "tool_result", "cwd": cwd, "sessionId": "business", "isSub": false,
            "toolName": "task", "input": { "agent": "tester" }, "outputText": "BLOCKER: business | công thức lương"
        }));
        assert_eq!(evaluate_main_stop_gate(&root, "business", "Hộp thư Quyết định", false), None);

        let _ = evaluate_omp_lifecycle(&json!({
            "op": "tool_result", "cwd": cwd, "sessionId": "bash-only", "isSub": false,
            "toolName": "bash", "input": { "command": "echo needs_build" }, "outputText": "needs_build"
        }));
        assert_eq!(evaluate_main_stop_gate(&root, "bash-only", "x", false), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn claude_and_agy_env_blocker_block_their_main_stop() {
        let root = unique_temp_repo("env-blocker-runtimes");
        let cwd = root.to_string_lossy().to_string();
        let _ = evaluate_claude_hook(&json!({
            "hook_event_name": "PostToolUse", "cwd": cwd, "session_id": "claude-env",
            "tool_name": "Task", "tool_input": { "subagent_type": "tester" },
            "tool_response": "BLOCKER: env-stack | tried: ui-probe --ensure-stack"
        }));
        let claude = evaluate_claude_hook(&json!({
            "hook_event_name": "Stop", "cwd": cwd, "session_id": "claude-env",
            "stop_hook_active": false, "last_assistant_message": "Chọn 1 hoặc 2"
        }));
        assert_eq!(claude.get("decision").and_then(|v| v.as_str()), Some("block"), "{claude}");

        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse", "cwd": cwd, "conversationId": "agy-env",
            "toolCall": { "name": "invoke_subagent", "args": { "TypeName": "tester" } },
            "tool_result": "Backend chưa sẵn sàng (needs_build)"
        }));
        let agy = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop", "cwd": cwd, "conversationId": "agy-env",
            "terminationReason": "NO_TOOL_CALL", "fullyIdle": true, "continuationActive": false,
            "lastAssistantMessage": "Chọn 1 hoặc 2"
        }));
        assert_eq!(agy.get("decision").and_then(|v| v.as_str()), Some("continue"), "{agy}");
        let _ = fs::remove_dir_all(&root);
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

    /// Probe 19/12: OMP `edit` (dòng mở tệp `@@` `:open`) từng lọt guard hoàn toàn và `task` bị coi là Main khi `write`.
    #[test]
    fn omp_guard_parses_omp_edit_format_and_never_treats_subagent_as_main() {
        let root = resolve_target_root(None).unwrap();
        let guard = |agent: &str, tool: &str, input: Value| {
            evaluate_omp_guard(&json!({ "cwd": root.to_string_lossy(), "toolName": tool, "isSub": true, "agentName": agent, "input": input }))
        };
        let omp_edit = |path: &str| json!({ "input": format!("@@:open {path}\n@@:find\na\n@@:rep\nb\n") });
        let blocked = |v: &Value| v["block"].as_bool() == Some(true);
        let mig = guard("backend-specialist", "edit", omp_edit("backend/src/Services/Hrm/Migrations/X.cs"));
        assert!(blocked(&mig), "Migrations qua OMP edit phải bị chặn: {mig}");
        let ro = guard("researcher", "edit", omp_edit("frontend/bizdoc/src/x.ts"));
        assert!(blocked(&ro), "researcher sửa frontend qua OMP edit phải bị chặn: {ro}");
        assert!(!blocked(&guard("frontend-specialist", "edit", omp_edit("frontend/bizdoc/src/x.ts"))));
        assert!(!blocked(&guard("researcher", "edit", omp_edit("local://notes.md"))));
        let task_write = guard("task", "write", json!({ "path": ".agent/agents/x.md", "content": "x" }));
        assert!(!task_write.to_string().contains("R4-main-small-edit-limit"), "{task_write}");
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
                    "Model": "Gemini Helium (High)",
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
                    "Model": "Gemini Helium (High)",
                    "Role": "HR Builder",
                    "Prompt": "allowed_paths: backend/src/Services/HR/**\nacceptance: fast-build HR.API.csproj pass\ntest_plan: none - chỉ đổi log, không đổi hành vi"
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
            Some("tester")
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
            let prompt = format!("{prompt}\ntest_plan: none - replay brief cũ, không đổi hành vi");
            let res = evaluate_agy_pre(&json!({
                "cwd": root.to_string_lossy(),
                "conversationId": "parent-replay",
                "toolCall": {
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": if idx == 1 { "frontend-specialist" } else { "backend-specialist" },
                        "Model": "Gemini Helium (High)",
                        "Role": "Replay Worker",
                        "Prompt": prompt
                    }
                }
            }));
            if idx == 2 {
                // Brief `Phạm vi sửa:` + văn xuôi không có mục nghiệm thu: chặn đúng theo luật bảng khóa.
                assert_eq!(res["decision"].as_str(), Some("deny"), "brief #2 thiếu nghiệm thu phải bị chặn: {res}");
                assert!(res["reason"].as_str().unwrap_or("").contains("nghiệm thu"), "{res}");
            } else {
                assert_eq!(
                    res["decision"].as_str(),
                    Some("allow"),
                    "live valid brief #{idx} must NEVER be falsely denied: {res}"
                );
            }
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
                    "Model": "Gemini Helium (High)",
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
                    "Model": "Gemini Helium (High)",
                    "Role": "Lazy Worker",
                    "Prompt": "allowed_paths: frontend/bizdoc/src/App.tsx\nSửa nhanh giao diện giúp tôi nhé"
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
            Some("tester"),
            "test-author mentioning backend-specialist must NEVER be cross-poisoned"
        );

        // 2. Post-GENERIC exact conversationId match + snake_case tool_result extraction
        let g0 = json!({ "step_index": 645, "type": "GENERIC", "content": "OK" });
        let g1 = json!({ "step_index": 646, "type": "GENERIC", "content": format!("Created the following subagent:\n{{\n  \"conversationId\": \"{be_cid}\"\n}}") });
        let g2 = json!({ "step_index": 647, "type": "GENERIC", "content": format!("Created the following subagent:\n{{\n  \"conversationId\": \"{ta_cid}\"\n}}") });
        fs::write(&parent_log, format!("{planner_step}\n{g0}\n{g1}\n{g2}\n")).unwrap();

        let (_, r_ta_exact) = resolve_role_and_parent_from_brain(&brain, ta_cid, &ta_log);
        assert_eq!(r_ta_exact.map(|x| x.0).as_deref(), Some("tester"));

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
    fn audit_wave_cap_applies_to_claude_task_and_agy_invoke() {
        let root = unique_temp_repo("audit-cap-hosts");
        let cwd = root.to_string_lossy().to_string();
        let claude = |i: usize| {
            evaluate_claude_hook(&json!({
                "hook_event_name": "PreToolUse",
                "cwd": cwd,
                "session_id": "claude-audit",
                "toolCall": { "name": "Task", "args": { "subagent_type": "reviewer", "prompt": format!("review {i}") } }
            }))
        };
        assert!(claude(1)["hookSpecificOutput"]["permissionDecision"].is_null());
        assert!(claude(2)["hookSpecificOutput"]["permissionDecision"].is_null());
        assert_eq!(claude(3)["hookSpecificOutput"]["permissionDecision"].as_str(), Some("deny"), "wave 3 must be capped");
        let agy = |i: usize| {
            evaluate_agy_pre(&json!({
                "cwd": cwd,
                "conversationId": "agy-audit",
                "toolCall": { "name": "invoke_subagent", "args": { "TypeName": "reviewer", "Model": "Gemini Helium (High)", "Prompt": format!("review {i}") } }
            }))
        };
        assert_eq!(agy(1)["decision"].as_str(), Some("allow"));
        assert_eq!(agy(2)["decision"].as_str(), Some("allow"));
        assert_eq!(agy(3)["decision"].as_str(), Some("deny"), "agy wave 3 must be capped");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rework_target_and_caps_are_enforced_in_rust() {
        assert!(!is_rework_target(""));
        assert!(!is_rework_target("all"));
        assert!(!is_rework_target("main"));
        assert!(!is_rework_target("1234"));
        assert!(!is_rework_target("HroImpl/model"));
        assert!(!is_rework_target("HroImpl/effort"));
        assert!(is_rework_target("HroImpl"));

        let root = std::env::temp_dir().join(format!("cogain-caps-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::write(root.join(".agent/contracts/agent-registry.json"), "{}").unwrap();
        let cwd = root.to_string_lossy().to_string();
        let audit = |sid: &str| {
            evaluate_omp_dispatch(&json!({
                "cwd": cwd, "sessionId": sid, "toolName": "task",
                "input": { "tasks": [{ "agent": "reviewer", "task": "audit" }] }
            }))
        };
        assert!(audit("caps-s1").get("block").is_none());
        assert!(audit("caps-s1").get("block").is_none());
        let third = audit("caps-s1");
        assert_eq!(third["block"], true);
        assert!(third["reason"].as_str().unwrap_or("").contains("[audit-loop-cap]"));

        let write = |sid: &str| {
            evaluate_omp_dispatch(&json!({
                "cwd": cwd, "sessionId": sid, "toolName": "write",
                "input": { "path": "agent://HroImpl", "content": "fix" }
            }))
        };
        assert!(write("caps-s2").get("block").is_none());
        assert!(write("caps-s2").get("block").is_none());
        let third_write = write("caps-s2");
        assert_eq!(third_write["block"], true);
        assert!(third_write["reason"].as_str().unwrap_or("").contains("[handle-retirement-cap]"));
        let config_write = evaluate_omp_dispatch(&json!({
            "cwd": cwd, "sessionId": "caps-s2", "toolName": "write",
            "input": { "path": "agent://HroImpl/model", "content": "x" }
        }));
        assert!(config_write.get("block").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scout_dispatches_as_read_only_and_warns_unwired_worktree() {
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
                "args": { "TypeName": "researcher", "Model": "Gemini Helium (High)", "Role": "Investigator", "Prompt": "check files" }
            }
        }));
        assert_eq!(agy_allow["decision"], "allow");

        // 2. OMP blocks built-in `scout`, allows Cogain `researcher`
        let omp_block = evaluate_omp_dispatch(&json!({
            "cwd": root.to_string_lossy(),
            "toolName": "task",
            "input": { "tasks": [{ "agent": "scout", "task": "explore repo" }] }
        }));
        assert!(omp_block.get("block").is_none(), "scout is read-only, must dispatch: {omp_block}");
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

    fn dispatch_repo(name: &str) -> PathBuf {
        let root = unique_temp_repo(name);
        fs::create_dir_all(root.join("backend")).unwrap();
        fs::create_dir_all(root.join("frontend")).unwrap();
        fs::write(
            root.join(".agent/contracts/agent-registry.json"),
            json!({
                "shared_write_paths": [".agent/reports/**"],
                "test_paths": ["backend/tests/**", "frontend/**/__tests__/**", "frontend/**/*.test.ts", "frontend/**/*.test.tsx"],
                "agents": [
                    { "name": "backend-specialist", "write_paths": ["backend/**"], "deny_write_paths": ["backend/**/Migrations/**"] },
                    { "name": "frontend-specialist", "write_paths": ["frontend/**"], "deny_write_paths": ["frontend/**/__tests__/**", "frontend/**/*.test.ts", "frontend/*/e2e/**"] },
                    { "name": "tester", "write_paths": ["backend/tests/**", "frontend/**/*.test.ts"], "deny_write_paths": ["backend/src/**"] }
                ]
            })
            .to_string(),
        )
        .unwrap();
        root
    }

    fn dispatch(root: &Path, context: &str, agent: &str, task: &str, local_root: Option<&Path>) -> Value {
        let mut payload = json!({
            "cwd": root.to_string_lossy(),
            "input": { "context": context, "tasks": [{ "agent": agent, "task": task }] }
        });
        if let Some(lr) = local_root {
            payload["localRoot"] = json!(lr.to_string_lossy());
        }
        evaluate_omp_dispatch(&payload)
    }

    /// I1: quyết định của gate không phụ thuộc block thông tin nằm ở `context` hay `task`.
    /// Phản ví dụ thật: 21/29 lần chặn "thiếu phạm vi" trong 14 ngày có path nằm ở `context`.
    #[test]
    fn dispatch_gate_verdict_is_invariant_to_context_task_split() {
        let root = dispatch_repo("dispatch-split");
        let briefs: [(&[&str], bool); 4] = [
            (
                &[
                    "# Goal\nBỏ watch gốc form để giảm re-render.",
                    "# Target\n- frontend/bizdoc/src/routes/_app/sale/sale-order-form.tsx",
                    "# Acceptance\n- bash frontend/fast-check.sh bizdoc --quick xanh, không còn form.watch('details') ở gốc.",
                    "Ghi chú: đọc tham khảo backend/src/Services/Sale/SaleOrderService.cs.",
                    "test_plan: none - tối ưu re-render, không đổi hành vi",
                ],
                true,
            ),
            (
                &[
                    "# Goal\nSửa lỗi nullable mã nhân viên.",
                    "allowed_paths:\n- backend/src/Services/HR/HR.Services/Implement/EmployeeService.cs",
                    "acceptance: bash backend/fast-build.sh HR.API.csproj pass và test-be HR.UnitTests --filter Employee xanh",
                    "test_plan: none - sửa nullable, giữ hành vi",
                ],
                true,
            ),
            (
                &["# Goal\nSửa giao diện.", "# Target\n- frontend/bizdoc/src/App.tsx"],
                false,
            ),
            (
                &["# Goal\nĐổi thông báo lỗi.", "# Acceptance\n- bash backend/fast-build.sh HR.API.csproj pass, thông báo hiển thị Tiếng Việt"],
                false,
            ),
        ];
        for (blocks, expect_allow) in briefs {
            let agent = if blocks.iter().any(|b| b.contains("frontend/")) { "frontend-specialist" } else { "backend-specialist" };
            for mask in 0u32..(1 << blocks.len()) {
                let pick = |in_ctx: bool| {
                    blocks
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| ((mask >> i) & 1 == 1) == in_ctx)
                        .map(|(_, b)| *b)
                        .collect::<Vec<_>>()
                        .join("\n\n")
                };
                let res = dispatch(&root, &pick(true), agent, &pick(false), None);
                assert_eq!(
                    res.get("block").is_none(),
                    expect_allow,
                    "mask={mask:#b} brief={blocks:?} -> {res}"
                );
            }
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// I2: `contract_ref` luôn phải giải quyết được; fence `dispatch-contract` không còn là đường vòng.
    #[test]
    fn dispatch_gate_resolves_every_contract_ref() {
        let root = dispatch_repo("dispatch-ref");
        let local = root.join("session-local");
        fs::create_dir_all(&local).unwrap();
        let fenced = |cref: &str| {
            format!("```json dispatch-contract\n{{}}\n```\ncontract_ref: {cref}\n# Target\n- backend/A.cs\n# Acceptance\n- bash backend/fast-build.sh HR.API.csproj pass")
        };
        let missing = dispatch(&root, "", "backend-specialist", &fenced("local://KHONG-TON-TAI.md"), Some(&local));
        assert!(missing["reason"].as_str().unwrap_or("").contains("không tồn tại"), "{missing}");
        let traversal = dispatch(&root, "", "backend-specialist", &fenced("local://../x.md"), Some(&local));
        assert_eq!(traversal["block"], true, "{traversal}");
        let repo_missing = dispatch(&root, "", "backend-specialist", &fenced(".planning/contracts/TASK-none.md"), None);
        assert_eq!(repo_missing["block"], true, "{repo_missing}");

        // Nội dung TASK `local://` được gộp vào brief: phạm vi/nghiệm thu chỉ nằm trong tệp vẫn qua gate.
        fs::write(local.join("task.md"), "# Target\n- backend/src/A.cs\n# Acceptance\n- bash backend/fast-build.sh HR.API.csproj pass, không đổi API").unwrap();
        let ok = dispatch(&root, "# Goal\nSửa A.\ntest_plan: none - refactor nội bộ", "backend-specialist", "contract_ref: local://task.md", Some(&local));
        assert!(ok.get("block").is_none(), "{ok}");
        let wrong_role = dispatch(&root, "", "frontend-specialist", "contract_ref: local://task.md", Some(&local));
        assert!(wrong_role["reason"].as_str().unwrap_or("").contains("write_paths"), "{wrong_role}");

        // TASK repo: owner phải khớp agent được giao, `scope_files` nằm trong write_paths.
        fs::write(
            root.join("TASK-FE.md"),
            "```json\n{\"contract_version\":1,\"task_id\":\"TASK-FE\",\"role\":\"frontend-specialist\",\"scope_files\":[\"frontend/A.tsx\"],\"shared_read_paths\":[],\"allowed_tools\":[\"edit\"],\"expected_checks\":[\"fast-check\"],\"acceptance\":\"ok\",\"verification_mode\":\"verifier-subagent\"}\n```",
        )
        .unwrap();
        let fe_ok = dispatch(&root, "", "frontend-specialist", "contract_ref: TASK-FE.md\ncontract_version: 1", None);
        assert!(fe_ok.get("block").is_none(), "{fe_ok}");
        let owner_mismatch = dispatch(&root, "", "backend-specialist", "contract_ref: TASK-FE.md", None);
        assert!(owner_mismatch["reason"].as_str().unwrap_or("").contains("owner"), "{owner_mismatch}");
        let bad_version = dispatch(&root, "", "frontend-specialist", "contract_ref: TASK-FE.md\ncontract_version: 2", None);
        assert_eq!(bad_version["block"], true, "{bad_version}");
        let _ = fs::remove_dir_all(&root);
    }

    /// I3: phạm vi ghi khai báo phải nằm trong `write_paths` của role ngay lúc giao; path chỉ đọc không bị tính.
    #[test]
    fn dispatch_gate_rejects_scope_outside_role_write_paths() {
        let root = dispatch_repo("dispatch-scope");
        let acc = "# Acceptance\n- bash frontend/fast-check.sh bizdoc --quick xanh, không đổi hành vi form\ntest_plan: none - chỉ kiểm phạm vi";
        let cross = dispatch(&root, "", "backend-specialist", &format!("allowed_paths: frontend/bizdoc/src/**\n{acc}"), None);
        assert!(cross["reason"].as_str().unwrap_or("").contains("write_paths"), "{cross}");
        let deny = dispatch(&root, "", "backend-specialist", &format!("# Target\n- backend/src/HR/Migrations/**\n{acc}"), None);
        assert!(deny["reason"].as_str().unwrap_or("").contains("deny_write_paths"), "{deny}");
        let ta = dispatch(&root, "", "tester", &format!("# Target\n- frontend/bizdoc/src/App.tsx\n{acc}"), None);
        assert_eq!(ta["block"], true, "tester không được sửa production: {ta}");
        let read_ref = dispatch(
            &root,
            "Đọc tham khảo backend/src/Services/Sale/SaleOrderService.cs",
            "frontend-specialist",
            &format!("# Target\n- frontend/bizdoc/src/App.tsx\n{acc}"),
            None,
        );
        assert!(read_ref.get("block").is_none(), "path chỉ đọc không được chặn: {read_ref}");
        // Phản ví dụ từ replay 14 ngày: brace glob, câu mô tả trong block phạm vi, glob khác đuôi với deny.
        for scope in [
            "allowed_paths:\n- frontend/{bizdoc,hrm}/src/routes/_app/admin/**\n- không chạy pnpm install\n- (trong phạm vi slice)",
            "# Target\n- frontend/bizdoc/src/locales/{vi,en}/kiosk.json\n- frontend/bizdoc/src/locales/vi/*.json",
            "# Target\n- frontend/shared/hooks/master-data/use-unit*.tsx\n- giữ key/invalidation và import/export",
            "# Target\nPhạm vi ghi: `frontend/bizdoc/src/routes/kiosk/**`, `frontend/bizdoc/src/a.tsx:~190`. Không sửa `frontend/shared/**`, backend, `.agent/**`.",
        ] {
            let res = dispatch(&root, "", "frontend-specialist", &format!("{scope}\n{acc}"), None);
            assert!(res.get("block").is_none(), "{scope} -> {res}");
        }
        // Tệp test chỉ thuộc test-author: gate chặn ngay lúc giao, khớp guard R2.
        let be_test = dispatch(&root, "", "backend-specialist", &format!("# Target\n- backend/tests/HR.UnitTests/A.cs\n- /tmp/bench\n{acc}"), None);
        assert_eq!(be_test["block"], true, "{be_test}");
        let fe_test = dispatch(&root, "", "frontend-specialist", &format!("# Target\n- frontend/hrm/src/a.test.tsx\n{acc}"), None);
        assert_eq!(fe_test["block"], true, "{fe_test}");
        let brace_cross = dispatch(&root, "", "frontend-specialist", &format!("allowed_paths: {{frontend,backend}}/src/**\n{acc}"), None);
        assert!(brace_cross["reason"].as_str().unwrap_or("").contains("'backend/src/**'"), "{brace_cross}");
        let deny_glob = dispatch(&root, "", "tester", &format!("# Target\n- frontend/bizdoc/src/**/*.test.ts\n{acc}"), None);
        assert!(deny_glob.get("block").is_none(), "{deny_glob}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn agy_invoke_subagent_blocks_inherit_on_task_roles_and_allows_helium() {
        let root = unique_temp_repo("agy-helium-model");

        let missing_model = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-conv",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "researcher",
                    "Prompt": "Investigate Foo"
                }
            }
        }));
        assert_eq!(missing_model["decision"].as_str(), Some("deny"), "researcher without Model must deny: {missing_model}");
        assert!(
            missing_model["reason"].as_str().unwrap_or("").contains("Gemini Helium (High)"),
            "deny reason must mention Gemini Helium (High): {missing_model}"
        );

        for bad_model in ["", "inherit", "flash", "Gemini Hydrogen (High)"] {
            let denied = evaluate_agy_pre(&json!({
                "cwd": root.to_string_lossy(),
                "conversationId": "parent-conv",
                "toolCall": {
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": "researcher",
                        "Model": bad_model,
                        "Prompt": "Investigate Foo"
                    }
                }
            }));
            assert_eq!(
                denied["decision"].as_str(),
                Some("deny"),
                "researcher with Model={bad_model:?} must deny: {denied}"
            );
            assert!(
                denied["reason"].as_str().unwrap_or("").contains("Gemini Helium (High)"),
                "deny reason for Model={bad_model:?} must mention Gemini Helium (High): {denied}"
            );
        }

        let allowed_helium = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-conv",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "researcher",
                    "Model": "Gemini Helium (High)",
                    "Prompt": "Investigate Foo"
                }
            }
        }));
        assert_eq!(allowed_helium["decision"].as_str(), Some("allow"), "researcher with Helium must allow: {allowed_helium}");

        let allowed_arch = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": "parent-conv",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "architect",
                    "Model": "inherit",
                    "Prompt": "Design Foo"
                }
            }
        }));
        assert_eq!(allowed_arch["decision"].as_str(), Some("allow"), "architect with inherit must allow: {allowed_arch}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn install_harness_wiring_does_not_force_flash_or_hydrogen_on_agy_task_roles() {
        let script_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/install-harness-wiring.sh");
        let src = fs::read_to_string(&script_path)
            .expect("install-harness-wiring.sh must be readable from CARGO_MANIFEST_DIR/../..");

        let mut in_model_for = false;
        let mut agy_task_line = None;
        for line in src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("model_for()") {
                in_model_for = true;
                continue;
            }
            if in_model_for {
                if trimmed == "}" {
                    break;
                }
                if trimmed.starts_with("agy:research|agy:execute|agy:gate)") {
                    agy_task_line = Some(trimmed.to_string());
                }
            }
        }
        let agy_line = agy_task_line.expect("model_for() must contain agy:research|agy:execute|agy:gate branch");
        let lower = agy_line.to_ascii_lowercase();
        assert!(
            !lower.contains("flash") && !lower.contains("hydrogen"),
            "agy:research|agy:execute|agy:gate must not emit flash or hydrogen: {agy_line}"
        );
        let with_model_fn = extract_shell_function(&src, "with_model");
        let sample = unique_temp_repo("with-model-sample").join("sample.md");
        fs::write(
            &sample,
            "---\nname: sample\nmodel: old\n---\nbody line\n",
        )
        .unwrap();
        let run_with_model = |model: &str, tools: &str| -> String {
            let out = std::process::Command::new("bash")
                .arg("-c")
                .arg(format!("{with_model_fn}\nwith_model \"$1\" \"$2\" \"$3\""))
                .arg("bash")
                .arg(&sample)
                .arg(model)
                .arg(tools)
                .output()
                .expect("bash must run with_model");
            assert!(out.status.success(), "with_model failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };

        let blank = run_with_model("", "");
        assert!(
            !blank.lines().any(|l| l.starts_with("model:")),
            "empty model must drop the old model line and print none: {blank}"
        );
        assert!(blank.contains("body line"), "body must be preserved: {blank}");

        let set = run_with_model("opus", "");
        let model_lines: Vec<&str> = set.lines().filter(|l| l.starts_with("model:")).collect();
        assert_eq!(model_lines, vec!["model: opus"], "non-empty model must print exactly one model line: {set}");
        let _ = fs::remove_dir_all(sample.parent().unwrap());
    }

    /// Lấy thân một hàm shell `name() { ... }` (đến dòng `}` đầu tiên tại cột 0) từ nguồn script.
    fn extract_shell_function(src: &str, name: &str) -> String {
        let header = format!("{name}() {{");
        let mut body = String::new();
        let mut inside = false;
        for line in src.lines() {
            if !inside {
                if line.starts_with(&header) {
                    inside = true;
                    body.push_str(line);
                    body.push('\n');
                }
                continue;
            }
            body.push_str(line);
            body.push('\n');
            if line == "}" {
                return body;
            }
        }
        panic!("function {name}() not found in install-harness-wiring.sh");
    }

    #[test]
    fn agy_pre_blocks_architect_run_command_and_allows_delegation_read_and_design_write() {
        let root = unique_temp_repo("agy-architect-no-shell");
        fs::write(
            root.join(".agent/contracts/agent-registry.json"),
            serde_json::to_string_pretty(&json!({
                "version": 3,
                "agents": [
                    {
                        "name": "architect",
                        "kind": "worker",
                        "write_paths": [".planning/design/**"],
                        "deny_write_paths": ["backend/**", "frontend/**"],
                        "tools": ["Read", "Grep", "Glob", "Bash", "Write", "Task"]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        let conv = "conv-architect-test";

        // 1. architect calling run_command (even first call, or empty command, or bash) -> deny
        for (tool, args) in [
            ("run_command", json!({ "CommandLine": "rg foo backend/" })),
            ("RunCommand", json!({ "CommandLine": "cogain-fast pg-readonly tables --service HR" })),
            ("bash", json!({ "command": "ls -la" })),
            ("run_command", json!({})),
        ] {
            let res = evaluate_agy_pre(&json!({
                "cwd": root.to_string_lossy(),
                "conversationId": conv,
                "agentName": "architect",
                "toolCall": { "name": tool, "args": args }
            }));
            assert_eq!(
                res["decision"].as_str(),
                Some("deny"),
                "architect calling {tool} must be blocked immediately: {res}"
            );
            let reason = res["reason"].as_str().unwrap_or("");
            assert!(
                reason.contains("researcher") && reason.contains("invoke_subagent"),
                "deny reason for {tool} must direct delegation to researcher via invoke_subagent: {reason}"
            );
        }

        // 2. architect calling invoke_subagent (researcher with Helium) -> allow
        let sub_res = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "agentName": "architect",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "researcher",
                    "Model": "Gemini Helium (High)",
                    "Prompt": "Thu thập caller cho FooService"
                }
            }
        }));
        assert_eq!(sub_res["decision"].as_str(), Some("allow"), "architect invoke_subagent researcher must allow: {sub_res}");
        // Architect không có cổng dò: grep không bị đếm hay chặn (dò giao researcher).
        for i in 0..20 {
            let g = evaluate_agy_pre(&json!({
                "cwd": root.to_string_lossy(),
                "conversationId": conv,
                "agentName": "architect",
                "toolCall": { "name": "grep", "args": { "pattern": "foo" } }
            }));
            assert_eq!(g["decision"].as_str(), Some("allow"), "grep #{} must allow: {g}", i + 1);
        }

        // 3. architect calling read_file -> allow
        let read_res = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "agentName": "architect",
            "toolCall": {
                "name": "read_file",
                "args": { "Path": root.join("backend/src/Foo.cs").to_string_lossy() }
            }
        }));
        assert_eq!(read_res["decision"].as_str(), Some("allow"), "architect read_file must allow: {read_res}");

        // 4. architect calling write_file in .planning/design/** -> allow
        let write_design = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "agentName": "architect",
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": root.join(".planning/design/foo-arch.md").to_string_lossy(),
                    "Content": "# Design\n"
                }
            }
        }));
        assert_eq!(write_design["decision"].as_str(), Some("allow"), "architect write_file to .planning/design/ must allow: {write_design}");

        // 5. architect calling write_file outside .planning/design/** -> deny
        let write_code = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": conv,
            "agentName": "architect",
            "toolCall": {
                "name": "write_file",
                "args": {
                    "Path": root.join("backend/src/Foo.cs").to_string_lossy(),
                    "Content": "class Foo {}\n"
                }
            }
        }));
        assert_eq!(write_code["decision"].as_str(), Some("deny"), "architect write_file to backend/src/ must deny: {write_code}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ui_designer_agy_pre_requires_helium_and_allows_without_coding_contract() {
        let root = unique_temp_repo("agy-ui-designer-pre");
        let arch_conv = "conv-arch-uid";

        // 1. Non-Helium model -> deny
        let bad = evaluate_agy_pre(&json!({
            "cwd": root.to_string_lossy(),
            "conversationId": arch_conv,
            "agentName": "architect",
            "toolCall": {
                "name": "invoke_subagent",
                "args": {
                    "TypeName": "ui-designer",
                    "Model": "inherit",
                    "Prompt": "[UI-DESIGN] Thiết kế Capacity Dashboard"
                }
            }
        }));
        assert_eq!(bad["decision"].as_str(), Some("deny"), "ui-designer with inherit must deny: {bad}");

        // 2. Helium model without # Target / allowed_paths -> allow, even on 3rd call (no AUDIT_AGENTS wave cap)
        for i in 1..=3 {
            let ok = evaluate_agy_pre(&json!({
                "cwd": root.to_string_lossy(),
                "conversationId": arch_conv,
                "agentName": "architect",
                "toolCall": {
                    "name": "invoke_subagent",
                    "args": {
                        "TypeName": "ui-designer",
                        "Model": "Gemini Helium (High)",
                        "Prompt": format!("[UI-DESIGN] Lần {i}: nghiên cứu Capacity Dashboard")
                    }
                }
            }));
            assert_eq!(ok["decision"].as_str(), Some("allow"), "ui-designer call #{i} must allow without coding contract or wave cap: {ok}");
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ui_designer_agy_nested_architect_preserves_role_and_stop_gate() {
        let root = unique_temp_repo("agy-ui-designer-nested");
        let brain = root.join("brain");
        let arch_cid = "c-arch-001";
        let ui_cid = "c-ui-001";
        let arch_dir = brain.join(arch_cid).join(".system_generated/logs");
        let ui_dir = brain.join(ui_cid).join(".system_generated/logs");
        fs::create_dir_all(&arch_dir).unwrap();
        fs::create_dir_all(&ui_dir).unwrap();

        let prompt = "[UI-DESIGN] Nghiên cứu và xuất UI spec cho Capacity Dashboard";
        let arch_log = arch_dir.join("transcript.jsonl");
        let ui_log = ui_dir.join("transcript.jsonl");
        let planner_step = json!({
            "step_index": 10,
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{
                "name": "invoke_subagent",
                "args": { "TypeName": "ui-designer", "Model": "Gemini Helium (High)", "Prompt": prompt }
            }]
        });
        let generic_step = json!({
            "step_index": 11,
            "type": "GENERIC",
            "content": format!("Created the following subagent:\n{{\n  \"conversationId\": \"{ui_cid}\"\n}}")
        });
        fs::write(&arch_log, format!("{planner_step}\n{generic_step}\n")).unwrap();
        fs::write(
            &ui_log,
            format!(
                "{}\n",
                json!({
                    "step_index": 0,
                    "type": "SYSTEM_MESSAGE",
                    "content": format!("<SYSTEM_MESSAGE>\n[Message] sender={arch_cid} content={prompt}\n</SYSTEM_MESSAGE>")
                })
            ),
        )
        .unwrap();

        let (parent, role) = resolve_role_and_parent_from_brain(&brain, ui_cid, &ui_log);
        assert_eq!(parent.as_deref(), Some(arch_cid));
        assert_eq!(role.map(|x| x.0).as_deref(), Some("ui-designer"));

        // PostToolUse caches role -> resolve_agy_conversation_role returns Some("ui-designer")
        let _ = evaluate_agy_lifecycle(&json!({
            "hookEventName": "PostToolUse",
            "cwd": root.to_string_lossy(),
            "conversationId": arch_cid,
            "toolCall": {
                "name": "invoke_subagent",
                "args": { "TypeName": "ui-designer", "Prompt": prompt }
            },
            "toolResult": format!("{{\"conversationId\":\"{ui_cid}\"}}")
        }));
        assert_eq!(resolve_agy_conversation_role(&root, ui_cid).as_deref(), Some("ui-designer"));

        // Stop goes through subagent stop gate (returns {} on allow without Goal:/Checks:/dirtyFiles)
        let stop = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": ui_cid,
            "lastAssistantMessage": "Đã xuất `.planning/design/capacity-dashboard-ui-spec.md` đủ 8 mục."
        }));
        assert!(stop.get("decision").is_none(), "ui-designer stop must pass subagent gate: {stop}");

        // Proves Stop went through check_subagent_stop_gate (blocks UI_GATE: PASS without evidence)
        let stop_gate_token = evaluate_agy_lifecycle(&json!({
            "hookEventName": "Stop",
            "cwd": root.to_string_lossy(),
            "conversationId": ui_cid,
            "lastAssistantMessage": "UI_GATE: PASS"
        }));
        assert_eq!(stop_gate_token["decision"].as_str(), Some("continue"), "subagent stop gate must catch fake UI_GATE: PASS: {stop_gate_token}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ui_designer_swarm_infers_role() {
        assert_eq!(infer_role_from_swarm_name("ui-designer", ""), Some("ui-designer"));
        assert_eq!(infer_role_from_swarm_name("ui-design-1", ""), Some("ui-designer"));
        assert_eq!(infer_role_from_swarm_name("uid-dashboard", ""), Some("ui-designer"));
        assert_eq!(infer_role_from_swarm_name("worker-x", "[role: ui-designer] do spec"), Some("ui-designer"));
    }

    #[test]
    fn ui_probe_batch_records_only_its_own_subdir_telemetries() {
        let root = unique_temp_repo("ui-probe-batch-ev");
        let batch_dir = root.join(".agent/reports/ui-evidence/batch-run");
        let other_dir = root.join(".agent/reports/ui-evidence/other-session");
        fs::create_dir_all(batch_dir.join("01-route-a")).unwrap();
        fs::create_dir_all(batch_dir.join("02-route-b")).unwrap();
        fs::create_dir_all(&other_dir).unwrap();
        fs::write(batch_dir.join("batch-summary.json"), "{}").unwrap();
        fs::write(batch_dir.join("01-route-a/telemetry.json"), "{}").unwrap();
        fs::write(batch_dir.join("02-route-b/telemetry.json"), "{}").unwrap();
        fs::write(other_dir.join("telemetry.json"), "{}").unwrap();

        let sid = "sess-batch-01";
        maybe_record_ui_evidence(
            &root,
            sid,
            "run_command",
            &json!({
                "CommandLine": "node .agent/skills/playwright-skill/ui-probe.cjs --url /a --url /b --out .agent/reports/ui-evidence/batch-run --no-auth"
            }),
        );
        let sess = crate::lifecycle::read_single_session(&root, sid);
        let sess_raw = sess.to_string();
        assert!(sess_raw.contains("batch-run/01-route-a/telemetry.json"), "must include route-a: {sess_raw}");
        assert!(sess_raw.contains("batch-run/02-route-b/telemetry.json"), "must include route-b: {sess_raw}");
        assert!(!sess_raw.contains("other-session"), "must NEVER leak other session evidence: {sess_raw}");

        let _ = fs::remove_dir_all(&root);
    }

    fn gate_notice_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let root = std::env::temp_dir().join(format!("cogain-fast-gate-notice-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn gate_notice_checks() -> Vec<Value> {
        vec![json!({ "tool_input": { "file_path": "frontend/app/src/a.ts" } })]
    }

    #[test]
    fn post_write_gate_unavailable_notifies_once_per_session() {
        let root = gate_notice_root("unavailable");
        let checks = gate_notice_checks();
        let unavailable = |_: &Path, _: &[String]| GateOutcome::Unavailable("worker chết".to_string());
        let first = post_write_gate_notice_with(unavailable, &root, "sid-gate-1", &checks);
        let again = |_: &Path, _: &[String]| GateOutcome::Unavailable("worker chết".to_string());
        let second = post_write_gate_notice_with(again, &root, "sid-gate-1", &checks);
        let _ = fs::remove_dir_all(&root);
        let first = first.expect("lần đầu phải báo không kiểm được");
        assert!(first.starts_with("[gate] không kiểm được"), "{first}");
        assert!(second.is_none(), "lần hai cùng phiên không được báo lại: {second:?}");
    }

    #[test]
    fn post_write_gate_violation_prints_gate_label() {
        let root = gate_notice_root("violation");
        let checks = gate_notice_checks();
        let hit = LintViolation {
            rule: "fe-x".to_string(),
            file: "frontend/app/src/a.ts".to_string(),
            line: 3,
            message: "msg".to_string(),
            warn: false,
        };
        let out = post_write_gate_notice_with(move |_, _| GateOutcome::Checked(vec![hit]), &root, "sid-gate-2", &checks);
        let _ = fs::remove_dir_all(&root);
        let out = out.expect("vi phạm phải được báo");
        assert!(out.starts_with("[gate]"), "{out}");
        assert!(out.contains("fe-x frontend/app/src/a.ts:3"), "{out}");
    }
}

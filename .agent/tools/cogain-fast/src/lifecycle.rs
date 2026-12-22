use crate::common::{
    append_with_rotation, resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_OK,
    EXIT_POLICY_DENY,
};
use crate::guard::evaluate_boundary_checks;
use crate::guard::GuardOptions;
use crate::ui_audit::{audit_tsx_ux_with_options, format_findings_compact};
use crate::verification_evidence::{
    append_proof_record, record_test_run_proof, validate_ui_probe_evidence,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const WORKFLOW_STATE_REL: &str = ".agent/scratch/.runtime/workflow-state.json";
pub const WORKFLOW_SESSIONS_DIR_REL: &str = ".agent/scratch/.runtime/workflow-sessions";
pub const LSP_CIRCUIT_REL: &str = ".agent/scratch/.runtime/lsp-circuit.json";
pub const WARM_LSP_CIRCUIT_REL: &str = ".agent/scratch/.runtime/warm-lsp-circuit.json";
pub const STATE_TTL_MS: u128 = 24 * 60 * 60 * 1000;
pub const LSP_CIRCUIT_TTL_MS: u128 = 4 * 60 * 1000;
pub const LSP_PROBE_TIMEOUT_MS: u64 = 2_500;
/// Bộ đếm dò thô của `main`: nhắc ở lượt NUDGE, chặn từ lượt BLOCK cho tới khi có `task`.
const SEARCH_PRESSURE_COUNT_KEY: &str = "searchPressureCount";
const SEARCH_PRESSURE_NUDGE_KEY: &str = "searchPressureNudgeAgent";

/// Ngưỡng dò thô (nhắc, chặn) theo vai: chỉ Main 6/10 để giao subagent sớm; architect không có cổng dò (chỉ `read`/`write`/`edit`/`task`/`wait`).
fn search_pressure_limits(agent_name: &str) -> Option<(u64, u64)> {
    match agent_name.to_ascii_lowercase().as_str() {
        "main" => Some((6, 10)),
        _ => None,
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn normalize_slash(s: &str) -> String {
    s.replace('\\', "/").trim().to_string()
}

/// Định dạng `edit` của OMP (dòng mở tệp `@@` + `:open path`, rồi find/rep/repn/before/after): mỗi tệp thành 1 check Edit.
/// Thiếu bước này thì mọi lệnh `edit` của OMP lọt qua boundary-guard (probe 19/12: reviewer/researcher/task đều không bị chặn).
pub fn split_omp_edit_into_file_checks(text: &str) -> Vec<Value> {
    let mut files: Vec<(String, Vec<&str>, Vec<&str>)> = Vec::new();
    // Tệp đang mở (None: chưa mở hoặc là URL như local://, không thuộc repo).
    let mut cur: Option<usize> = None;
    let mut new_side = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("@@:") {
            let (head, arg) = rest.split_once(' ').unwrap_or((rest, ""));
            match head.trim() {
                "open" => {
                    let p = arg.trim();
                    cur = (!p.is_empty() && !p.contains("://")).then(|| {
                        files.iter().position(|(f, _, _)| f == p).unwrap_or_else(|| {
                            files.push((p.to_string(), Vec::new(), Vec::new()));
                            files.len() - 1
                        })
                    });
                    new_side = false;
                }
                "find" => new_side = false,
                _ => new_side = true,
            }
            continue;
        }
        let row = match line.strip_prefix('\\') {
            Some(r) if r.trim_start_matches('\\').starts_with("@@:") => r,
            _ => line,
        };
        if let Some((_, old, new)) = cur.and_then(|i| files.get_mut(i)) {
            if new_side { new.push(row) } else { old.push(row) }
        }
    }
    files
        .into_iter()
        .map(|(path, old, new)| {
            json!({
                "tool_name": "Edit",
                "tool_input": { "file_path": path, "old_content": old.join("\n"), "new_content": new.join("\n") }
            })
        })
        .collect()
}

pub fn split_apply_patch_into_file_checks(text: &str) -> Vec<Value> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut checks: Vec<Value> = Vec::new();

    // V4A style: *** Update File: path / *** Add File: path / *** Delete File: path
    let mut cur_file: Option<String> = None;
    let mut cur_is_update = false;
    let mut added_lines: Vec<String> = Vec::new();
    let mut removed_lines: Vec<String> = Vec::new();
    let mut is_v4a = false;

    let flush_v4a = |checks: &mut Vec<Value>,
                     cur_file: &mut Option<String>,
                     cur_is_update: &mut bool,
                     added_lines: &mut Vec<String>,
                     removed_lines: &mut Vec<String>| {
        if let Some(prev) = cur_file.take() {
            if *cur_is_update {
                checks.push(json!({
                    "tool_name": "Edit",
                    "tool_input": {
                        "file_path": prev,
                        "old_content": removed_lines.join("\n"),
                        "new_content": added_lines.join("\n")
                    }
                }));
            } else {
                checks.push(json!({
                    "tool_name": "Write",
                    "tool_input": {
                        "file_path": prev,
                        "new_content": added_lines.join("\n")
                    }
                }));
            }
            added_lines.clear();
            removed_lines.clear();
            *cur_is_update = false;
        }
    };

    for line in text.lines() {
        let (matched_path, is_update) = if let Some(p) = line.strip_prefix("*** Update File:") {
            (Some(p), true)
        } else if let Some(p) = line.strip_prefix("*** Move to:") {
            // Rename target immediately following *** Update File: keeps Edit semantics
            (Some(p), cur_is_update)
        } else if let Some(p) = line
            .strip_prefix("*** Add File:")
            .or_else(|| line.strip_prefix("*** Delete File:"))
        {
            (Some(p), false)
        } else {
            (None, false)
        };
        if let Some(p) = matched_path {
            is_v4a = true;
            flush_v4a(
                &mut checks,
                &mut cur_file,
                &mut cur_is_update,
                &mut added_lines,
                &mut removed_lines,
            );
            let cleaned = p.trim().to_string();
            if !cleaned.is_empty() {
                cur_file = Some(cleaned);
                cur_is_update = is_update;
            }
            continue;
        }
        if is_v4a && cur_file.is_some() {
            if line.starts_with("*** End Patch") {
                flush_v4a(
                    &mut checks,
                    &mut cur_file,
                    &mut cur_is_update,
                    &mut added_lines,
                    &mut removed_lines,
                );
                continue;
            }
            // V4A patches never emit unified diff `+++`/`---` headers inside hunks, so keep lines like `+++i;` / `---i;`.
            if let Some(rest) = line.strip_prefix('+') {
                added_lines.push(rest.to_string());
            } else if let Some(rest) = line.strip_prefix('-') {
                removed_lines.push(rest.to_string());
            }
        }
    }
    flush_v4a(
        &mut checks,
        &mut cur_file,
        &mut cur_is_update,
        &mut added_lines,
        &mut removed_lines,
    );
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

fn is_readonly_tool_name(tool_name: &str, obj: &serde_json::Map<String, Value>) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "read_file"
            | "view_file"
            | "view_file_outline"
            | "view_code_item"
            | "list_dir"
            | "find_by_name"
            | "grep_search"
            | "read"
            | "glob"
            | "grep"
            | "ls"
            | "list_resources"
            | "read_resource"
    ) {
        return true;
    }
    if lower == "call_mcp_tool" {
        let mcp_tool = obj
            .get("ToolName")
            .or_else(|| obj.get("tool_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !mcp_tool.is_empty()
            && (mcp_tool.starts_with("read_")
                || mcp_tool.starts_with("get_")
                || mcp_tool.starts_with("list_")
                || mcp_tool.starts_with("find_")
                || mcp_tool.starts_with("search_")
                || mcp_tool.starts_with("query_")
                || mcp_tool.contains("diagnostics")
                || mcp_tool.contains("hover")
                || mcp_tool.contains("definition")
                || mcp_tool.contains("references")
                || mcp_tool.contains("call_hierarchy"))
        {
            return true;
        }
        return false;
    }
    if lower.starts_with("mcp__") || lower.starts_with("mcp_") {
        return lower.contains("read")
            || lower.contains("list")
            || lower.contains("get_")
            || lower.contains("search")
            || lower.contains("find")
            || lower.contains("hover")
            || lower.contains("diagnostics")
            || lower.contains("definition")
            || lower.contains("references");
    }
    false
}

pub fn normalize_tool_checks(tool_name: &str, tool_input: &Value, cwd: &Path) -> Vec<Value> {
    let mut checks = Vec::new();
    let Some(obj) = tool_input.as_object() else {
        return checks;
    };

    let lower = tool_name.to_ascii_lowercase();
    if lower == "call_mcp_tool" {
        let nested_name = obj.get("ToolName").or_else(|| obj.get("tool_name")).and_then(Value::as_str);
        let nested_input = obj.get("Arguments").or_else(|| obj.get("arguments")).or_else(|| obj.get("args"));
        if let (Some(name), Some(input)) = (nested_name, nested_input) {
            if name != tool_name {
                let parsed = input.as_str().and_then(|text| serde_json::from_str::<Value>(text).ok());
                return normalize_tool_checks(name, parsed.as_ref().unwrap_or(input), cwd);
            }
        }
    }
    if matches!(lower.as_str(), "read" | "read_file" | "view_file" | "grep" | "grep_search")
        || (lower.contains("filesystem") && lower.contains("read"))
    {
        checks.push(json!({ "tool_name": "Read", "tool_input": tool_input }));
        return checks;
    }
    if lower == "eval" {
        checks.push(json!({ "tool_name": "Eval", "tool_input": tool_input }));
    }
    if is_readonly_tool_name(tool_name, obj) {
        return checks;
    }

    if matches!(
        tool_name,
        "Bash" | "bash" | "RunCommand" | "run_command" | "shell" | "exec_command"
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
            if parsed.is_empty() && tool_name == "edit" {
                parsed = split_omp_edit_into_file_checks(patch_str);
            }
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
        .or_else(|| obj.get("Path"))
        .or_else(|| obj.get("AbsolutePath"))
        .and_then(|v| v.as_str());

    if let Some(raw_p) = path_val.filter(|p| !p.contains("://")) {
        let abs = if Path::new(raw_p).is_absolute() {
            PathBuf::from(raw_p)
        } else {
            cwd.join(raw_p)
        };
        let mut new_content = obj
            .get("new_content")
            .or_else(|| obj.get("content"))
            .or_else(|| obj.get("Content"))
            .or_else(|| obj.get("CodeContent"))
            .or_else(|| obj.get("Replacement"))
            .or_else(|| obj.get("new_string"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let mut old_content = obj
            .get("old_content")
            .or_else(|| obj.get("old_string"))
            .or_else(|| obj.get("Target"))
            .or_else(|| obj.get("TargetContent"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        if new_content.is_none() {
            if let Some(chunks) = obj.get("ReplacementChunks").and_then(|v| v.as_array()) {
                let mut combined_new = Vec::new();
                let mut combined_old = Vec::new();
                for ch in chunks {
                    if let Some(rc) = ch.get("ReplacementContent").and_then(|v| v.as_str()) {
                        combined_new.push(rc.to_string());
                    }
                    if let Some(tc) = ch.get("TargetContent").and_then(|v| v.as_str()) {
                        combined_old.push(tc.to_string());
                    }
                }
                if !combined_new.is_empty() {
                    new_content = Some(combined_new.join("\n"));
                }
                if old_content.is_none() && !combined_old.is_empty() {
                    old_content = Some(combined_old.join("\n"));
                }
            }
        }

        let mut ti = serde_json::Map::new();
        ti.insert("file_path".to_string(), json!(abs.to_string_lossy()));
        if let Some(nc) = new_content {
            ti.insert("new_content".to_string(), json!(nc));
        }
        if let Some(oc) = old_content {
            ti.insert("old_content".to_string(), json!(oc));
        }
        if let Some(sl) = obj.get("StartLine").or_else(|| obj.get("start_line")).cloned() {
            ti.insert("StartLine".to_string(), sl);
        }
        if let Some(el) = obj.get("EndLine").or_else(|| obj.get("end_line")).cloned() {
            ti.insert("EndLine".to_string(), el);
        }
        let lower_tool = tool_name.to_ascii_lowercase();
        let is_full_write = matches!(
            lower_tool.as_str(),
            "write" | "write_file" | "write_to_file" | "create_file"
        );
        checks.push(json!({
            "tool_name": "Write",
            "is_full_write": is_full_write,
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
        let abs = if Path::new(fp).is_absolute() {
            PathBuf::from(fp)
        } else {
            root.join(fp)
        };
        let rel = to_posix_rel(root, &abs);
        let sl = chk
            .pointer("/tool_input/StartLine")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let el = chk
            .pointer("/tool_input/EndLine")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        if let (Some(s), Some(e)) = (sl, el) {
            let set = map.entry(rel).or_default();
            let lo = s.min(e);
            let hi = s.max(e).saturating_add(5);
            for ln in lo..=hi {
                set.insert(ln);
            }
            continue;
        }
        let is_full_write = chk
            .get("is_full_write")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_full_write {
            continue;
        }
        if let Some(nc) = chk
            .pointer("/tool_input/new_content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            if let Ok(disk_raw) = fs::read_to_string(&abs) {
                let disk_norm = disk_raw.replace("\r\n", "\n");
                let nc_norm = nc.replace("\r\n", "\n");
                if let Some(pos) = disk_norm.find(&nc_norm) {
                    let start_line = disk_norm[..pos].bytes().filter(|&b| b == b'\n').count() + 1;
                    let line_cnt = nc_norm.lines().count().max(1);
                    let set = map.entry(rel).or_default();
                    for ln in start_line..=start_line + line_cnt + 1 {
                        set.insert(ln);
                    }
                }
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
    let mut has_full_write = false;
    let mut total_added_lines = 0usize;
    for chk in checks {
        if let Some(fp) = chk.pointer("/tool_input/file_path").and_then(|v| v.as_str()) {
            let lower = fp.to_ascii_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") || lower.ends_with(".ts") {
                tsx_paths.push(fp.to_string());
                if lower.ends_with(".ts") {
                    continue;
                }
                if chk.get("is_full_write").and_then(|v| v.as_bool()) == Some(true) {
                    has_full_write = true;
                }
                if let Some(nc) = chk.pointer("/tool_input/new_content").and_then(|v| v.as_str()) {
                    total_added_lines += nc.lines().count();
                }
            }
        }
    }
    if tsx_paths.is_empty() {
        return None;
    }
    let mut audit = audit_tsx_ux_with_options(root, &tsx_paths, changed_lines, false, 16);
    if let Some(arr) = audit.get("findings").and_then(|v| v.as_array()).cloned() {
        let mut kept: Vec<Value> = Vec::new();
        let mut heuristic_kept = 0usize;
        for f in arr {
            let rule_id = f.get("rule_id").and_then(|v| v.as_str()).unwrap_or("");
            let conf = f.get("confidence").and_then(|v| v.as_str()).unwrap_or("");
            if rule_id == "god-component-size" && !has_full_write && total_added_lines < 100 {
                continue;
            }
            if conf != "confirmed" {
                if heuristic_kept >= 2 {
                    continue;
                }
                heuristic_kept += 1;
            }
            kept.push(f);
            if kept.len() >= 6 {
                break;
            }
        }
        audit["findings"] = json!(kept);
    }
    let compact = format_findings_compact(&audit, 6);
    if compact.is_empty() {
        None
    } else {
        Some(compact)
    }
}

// ===== Session State Store (Per-Session Files + Legacy Fallback) =====

fn normalized_sid(session_id: &str) -> String {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn safe_session_filename(session_id: &str) -> String {
    let sid = normalized_sid(session_id);
    let cleaned: String = sid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "default".to_string()
    } else if cleaned != sid {
        let h = crate::common::sha256_hex(sid.as_bytes());
        format!("{cleaned}-{}", &h[..8])
    } else {
        cleaned
    }
}

fn session_lock_path(root: &Path, session_id: &str) -> PathBuf {
    sessions_dir(root).join(format!(".{}.lock", safe_session_filename(session_id)))
}

fn mutate_single_session<F, R>(root: &Path, session_id: &str, f: F) -> R
where
    F: FnOnce(&mut serde_json::Map<String, Value>) -> R,
{
    let lock_p = session_lock_path(root, session_id);
    let _lock = crate::common::acquire_file_lock(&lock_p, 2_000, 15_000).ok();
    let mut val = read_single_session(root, session_id);
    let out = {
        let sess = ensure_session_obj(&mut val, session_id);
        f(sess)
    };
    write_single_session(root, session_id, &val);
    out
}

pub fn resolve_repo_rel_edit_path(root: &Path, file_path: &str) -> Option<String> {
    let raw = file_path.trim();
    if raw.is_empty() {
        return None;
    }
    let trimmed = raw.strip_prefix("file://").unwrap_or(raw);
    if trimmed.contains("://") {
        return None;
    }
    let abs = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        root.join(trimmed)
    };
    let rel = to_posix_rel(root, &abs);
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with("../")
        || rel == ".."
        || rel.contains("://")
        || rel.starts_with(".agent/scratch/")
        || rel.starts_with(".agent/reports/")
    {
        return None;
    }
    Some(rel)
}

fn sessions_dir(root: &Path) -> PathBuf {
    root.join(WORKFLOW_SESSIONS_DIR_REL)
}

fn session_file_path(root: &Path, session_id: &str) -> PathBuf {
    sessions_dir(root).join(format!("{}.json", safe_session_filename(session_id)))
}

fn default_session_value(sid: &str) -> Value {
    json!({
        "sessionId": sid,
        "updatedAt": now_ms() as u64,
        "dirtyFiles": [],
        "editedFiles": [],
        "editRevision": 0,
        "concurrentWarned": false,
        "frontendEdited": false,
        "backendEdited": false,
        "dispatchedAgents": [],
        "completedSlices": [],
        "todoOpenCount": 0,
        "planDir": null,
        "continuationArmed": false,
        "uiEvidencePaths": [],
        "checkFailures": {},
        "pendingNotices": [],
        "premiseFiredCount": 0,
        "userPrompt": ""
    })
}

fn is_session_expired(sess: &Value, now: u128) -> bool {
    let ts = sess.get("updatedAt").and_then(|x| x.as_u64()).unwrap_or(0) as u128;
    ts > 0 && now.saturating_sub(ts) > STATE_TTL_MS
}

pub fn read_single_session(root: &Path, session_id: &str) -> Value {
    let sid = normalized_sid(session_id);
    let p = session_file_path(root, &sid);
    let now = now_ms();
    if let Ok(raw) = fs::read_to_string(&p) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if val.is_object() {
                if is_session_expired(&val, now) {
                    let _ = fs::remove_file(&p);
                    return default_session_value(&sid);
                }
                return val;
            }
        }
    }
    let legacy_p = root.join(WORKFLOW_STATE_REL);
    if let Ok(raw) = fs::read_to_string(&legacy_p) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(found) = val.pointer(&format!("/sessions/{sid}")) {
                if found.is_object() && !is_session_expired(found, now) {
                    return found.clone();
                }
            }
        }
    }
    default_session_value(&sid)
}

pub fn write_single_session(root: &Path, session_id: &str, sess: &Value) {
    let p = session_file_path(root, session_id);
    let mut bytes = serde_json::to_vec_pretty(sess).unwrap_or_default();
    bytes.push(b'\n');
    let _ = crate::common::atomic_write_bytes(&p, &bytes);
}

pub fn read_all_active_sessions(root: &Path) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    let now = now_ms();
    let dir = sessions_dir(root);
    if let Ok(rd) = fs::read_dir(&dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if !val.is_object() {
                continue;
            }
            if is_session_expired(&val, now) {
                let _ = fs::remove_file(&p);
                continue;
            }
            let sid = val
                .get("sessionId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| p.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| "default".to_string());
            map.insert(sid, val);
        }
    }
    let legacy_p = root.join(WORKFLOW_STATE_REL);
    if let Ok(raw) = fs::read_to_string(&legacy_p) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            if let Some(sess) = val.get("sessions").and_then(|v| v.as_object()) {
                for (k, v) in sess {
                    if !map.contains_key(k) && v.is_object() && !is_session_expired(v, now) {
                        map.insert(k.clone(), v.clone());
                    }
                }
            }
        }
    }
    map
}

fn ensure_session_obj<'a>(val: &'a mut Value, session_id: &str) -> &'a mut serde_json::Map<String, Value> {
    if !val.is_object() {
        *val = default_session_value(&normalized_sid(session_id));
    }
    let obj = val.as_object_mut().unwrap();
    obj.entry("sessionId")
        .or_insert_with(|| json!(normalized_sid(session_id)));
    obj.insert("updatedAt".to_string(), json!(now_ms() as u64));
    obj
}

fn slugify_rel_for_invariant(rel: &str) -> String {
    let s: String = rel
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    s.split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn detect_and_record_sibling_repair_escape(root: &Path, session_id: &str, rel: &str) {
    let sid = normalized_sid(session_id);
    if sid == "default" || rel.starts_with(".planning/") {
        return;
    }
    let sessions = read_all_active_sessions(root);
    let Some(cur_sess) = sessions.get(&sid) else {
        return;
    };
    let already_logged = cur_sess
        .get("siblingRepairLogged")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some(rel)));
    if already_logged {
        return;
    }
    let cur_root = cur_sess
        .get("rootSessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(sid.as_str());
    let cur_parent = cur_sess
        .get("parentSessionId")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let cur_has_failures = cur_sess
        .get("checkFailures")
        .and_then(|v| v.as_object())
        .is_some_and(|m| !m.is_empty());
    if !cur_has_failures {
        return;
    }

    let now = now_ms();
    let window_ms: u128 = 90 * 60 * 1000;
    let mut culprit_sid: Option<String> = None;

    for (other_id, other_sess) in &sessions {
        if other_id == &sid {
            continue;
        }
        let other_root = other_sess
            .get("rootSessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(other_id.as_str());
        let other_parent = other_sess
            .get("parentSessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if other_root == cur_root
            || other_parent == sid
            || (!cur_parent.is_empty() && other_id == cur_parent)
        {
            continue;
        }
        let edited_this_file = other_sess
            .get("editedFiles")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some(rel)))
            || other_sess
                .get("dirtyFiles")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some(rel)));
        if !edited_this_file {
            continue;
        }
        let other_file_ts = other_sess
            .pointer(&format!("/fileEditAt/{}", rel.replace('~', "~0").replace('/', "~1")))
            .and_then(|v| v.as_u64())
            .or_else(|| other_sess.get("updatedAt").and_then(|v| v.as_u64()))
            .unwrap_or(0) as u128;
        if other_file_ts == 0 || now.saturating_sub(other_file_ts) > window_ms {
            continue;
        }
        // Bất biến chống dương tính giả thực nghiệm:
        // Hai phiên làm 2 tính năng song song cùng chạm 1 entity (checkFailures rỗng) là xung đột concurrent edit, KHÔNG phải vá lỗi lọt cổng!
        // Chỉ ghi nhận Escaped Sibling Repair khi phiên hiện tại THỰC SỰ VẤP LỖI ĐỎ (`cur_has_failures == true`) rồi phải sửa đè tệp của phiên kia.
        if cur_has_failures {
            culprit_sid = Some(other_id.clone());
            break;
        }
    }

    let Some(origin_sid) = culprit_sid else {
        return;
    };

    mutate_single_session(root, &sid, |sess| {
        if let Some(arr) = sess
            .entry("siblingRepairLogged")
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            if !arr.iter().any(|x| x.as_str() == Some(rel)) {
                arr.push(json!(rel));
            }
        }
    });

    let inv_key = format!("escaped-sibling-repair:{}", slugify_rel_for_invariant(rel));
    // Chống tự đầu độc FEEDBACK.jsonl: các phiên con chạy nối tiếp trên cùng tính năng (như OMP Kiosk v1..v4)
    // không tự bơm `repeated: true` vào FEEDBACK.jsonl trừ khi bật rõ COGAIN_AUTO_SIBLING_FEEDBACK=1.
    let auto_fb = std::env::var_os("COGAIN_AUTO_SIBLING_FEEDBACK").is_some();
    if auto_fb {
        let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
        if fb_path.exists() {
            let already_open = crate::error_log::read_feedback_records_pub(&fb_path)
                .ok()
                .is_some_and(|(recs, _)| {
                    recs.iter().any(|r| {
                        r.get("status").and_then(|v| v.as_str()) == Some("open")
                            && r.get("recurrence_key").and_then(|v| v.as_str())
                                == Some(inv_key.as_str())
                    })
                });
            if !already_open {
                let _ = crate::error_log::run_feedback(&[
                    "add".to_string(),
                    "--source".to_string(),
                    "merge-gate".to_string(),
                    "--escaped".to_string(),
                    "--repeated".to_string(),
                    "--path".to_string(),
                    rel.to_string(),
                    "--invariant".to_string(),
                    inv_key.clone(),
                    "--event-ref".to_string(),
                    format!("sibling-repair:{origin_sid}->{sid}"),
                    "--symptom".to_string(),
                    format!(
                        "Phiên độc lập '{sid}' phải sửa đè tệp '{rel}' vừa được phiên '{origin_sid}' chỉnh sửa trong <=90 phút (lỗi lọt cổng kiểm chứng giữa các phiên)."
                    ),
                    "--root".to_string(),
                    root.to_string_lossy().to_string(),
                    "--quiet".to_string(),
                ]);
            }
        }
    }

    let fric_path = root.join(".agent/reports/agent-friction.jsonl");
    let ts_iso = crate::common::now_iso_utc();
    let entry = json!({
        "v": 2,
        "ts": ts_iso,
        "kind": "escaped-sibling-repair",
        "role": "lifecycle",
        "rule_id": inv_key,
        "target": rel,
        "summary": format!("session {sid} repaired {rel} shortly after {origin_sid}"),
    });
    let _ = append_with_rotation(&fric_path, &entry.to_string(), 2 * 1024 * 1024);

    if auto_fb {
        let alert_repairer = format!(
            "[CONTINUOUS-LEARNING ESCAPE] Tệp `{rel}` vừa được phiên khác (`{origin_sid}`) sửa gần đây nhưng phiên này phải vá lại (`key={inv_key}`). Hãy kiểm chứng đầy đủ nhánh chạy thật và khóa bất biến L0-L3 để lỗi không tái diễn."
        );
        let alert_origin = format!(
            "[CONTINUOUS-LEARNING ESCAPE] Phiên độc lập `{sid}` vừa phải sửa đè tệp `{rel}` mà phiên của bạn chỉnh sửa trước đó (`key={inv_key}`). Bắt buộc rà nguyên nhân lọt kiểm chứng và khóa bằng test/guard L0-L3."
        );
        enqueue_session_notices(root, &sid, std::slice::from_ref(&alert_repairer));
        enqueue_session_notices(root, &origin_sid, std::slice::from_ref(&alert_origin));
    }
}

pub fn record_session_edit(root: &Path, session_id: &str, file_path: &str) {
    let Some(rel) = resolve_repo_rel_edit_path(root, file_path) else {
        return;
    };
    let should_check_recall = mutate_single_session(root, session_id, |sess| {
        if rel.starts_with("frontend/") {
            sess.insert("frontendEdited".to_string(), json!(true));
        }
        if rel.starts_with("backend/") {
            sess.insert("backendEdited".to_string(), json!(true));
        }
        let dirty = sess.entry("dirtyFiles").or_insert_with(|| json!([]));
        if let Some(arr) = dirty.as_array_mut() {
            if !arr.iter().any(|v| v.as_str() == Some(&rel)) {
                arr.push(json!(rel.clone()));
            }
        }
        let edited = sess.entry("editedFiles").or_insert_with(|| json!([]));
        if let Some(arr) = edited.as_array_mut() {
            if !arr.iter().any(|v| v.as_str() == Some(&rel)) {
                arr.push(json!(rel.clone()));
                if arr.len() > 80 {
                    let excess = arr.len() - 80;
                    arr.drain(0..excess);
                }
            }
        }
        if let Some(ts_map) = sess
            .entry("fileEditAt")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        {
            ts_map.insert(rel.clone(), json!(now_ms() as u64));
            if ts_map.len() > 80 {
                if let Some(oldest_k) = ts_map
                    .iter()
                    .min_by_key(|(_, v)| v.as_u64().unwrap_or(0))
                    .map(|(k, _)| k.clone())
                {
                    ts_map.remove(&oldest_k);
                }
            }
        }
        let prev_rev = sess
            .get("editRevision")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        sess.insert(
            "editRevision".to_string(),
            json!(prev_rev.saturating_add(1)),
        );
        let warned = sess
            .entry("recallWarnedFiles")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(wlist) = warned {
            if wlist.iter().any(|x| x.as_str() == Some(&rel)) {
                false
            } else {
                wlist.push(json!(rel.clone()));
                true
            }
        } else {
            false
        }
    });

    if should_check_recall && !rel.starts_with(".planning/") {
        let open_lessons = crate::error_log::query_active_learned_invariants(
            root,
            std::slice::from_ref(&rel),
            true,
            2,
        );
        if !open_lessons.is_empty() {
            let msg = format!(
                "[LEARNED-INVARIANT] Tệp `{rel}` có bài học mở trong FEEDBACK.jsonl cần tuân thủ:\n- {}",
                open_lessons.join("\n- ")
            );
            enqueue_session_notices(root, session_id, &[msg]);
        }
    }

    detect_and_record_sibling_repair_escape(root, session_id, &rel);
}

pub fn enqueue_session_notices(root: &Path, session_id: &str, notices: &[String]) {
    if notices.is_empty() {
        return;
    }
    mutate_single_session(root, session_id, |sess| {
        let arr = sess
            .entry("pendingNotices")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(list) = arr {
            for n in notices {
                let trimmed = n.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !list.iter().any(|v| v.as_str() == Some(trimmed)) {
                    list.push(json!(trimmed));
                    if list.len() > 8 {
                        let excess = list.len() - 8;
                        list.drain(0..excess);
                    }
                }
            }
        }
    });
}

/// Ghi khóa đo thuật ngữ của câu trả lời vừa xét; trả `false` nếu đúng khóa đó đã được đo trước đó.
pub fn claim_plain_language_key(root: &Path, session_id: &str, key: &str) -> bool {
    mutate_single_session(root, session_id, |sess| {
        if sess.get("plainLanguageKey").and_then(|v| v.as_str()) == Some(key) {
            return false;
        }
        sess.insert("plainLanguageKey".to_string(), json!(key));
        true
    })
}

pub fn drain_session_notices(root: &Path, session_id: &str) -> Vec<String> {
    let p = session_file_path(root, &normalized_sid(session_id));
    if !p.exists() {
        return Vec::new();
    }
    let lock_p = session_lock_path(root, session_id);
    let _lock = crate::common::acquire_file_lock(&lock_p, 2_000, 15_000).ok();
    let mut val = read_single_session(root, session_id);
    let drained: Vec<String> = val
        .get("pendingNotices")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .filter(|s| !s.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    if drained.is_empty() {
        return drained;
    }
    let sess = ensure_session_obj(&mut val, session_id);
    sess.insert("pendingNotices".to_string(), json!([]));
    write_single_session(root, session_id, &val);
    drained
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    Passed,
    Failed,
    Unknown,
}

fn split_shell_clauses(command: &str) -> Vec<String> {
    let mut clauses = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cur.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            cur.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            cur.push(ch);
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if ch == ';' || ch == '\n' {
                let t = cur.trim();
                if !t.is_empty() {
                    clauses.push(t.to_string());
                }
                cur.clear();
                i += 1;
                continue;
            }
            if (ch == '&' && chars.get(i + 1) == Some(&'&'))
                || (ch == '|' && chars.get(i + 1) == Some(&'|'))
            {
                let t = cur.trim();
                if !t.is_empty() {
                    clauses.push(t.to_string());
                }
                cur.clear();
                i += 2;
                continue;
            }
            if ch == '|' {
                let t = cur.trim();
                if !t.is_empty() {
                    clauses.push(t.to_string());
                }
                cur.clear();
                i += 1;
                continue;
            }
        }
        cur.push(ch);
        i += 1;
    }
    let t = cur.trim();
    if !t.is_empty() {
        clauses.push(t.to_string());
    }
    clauses
}

fn path_basename(raw: &str) -> String {
    let norm = normalize_slash(raw);
    norm.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(&norm)
        .to_string()
}

fn classify_single_clause_scope(clause: &str, cwd_target: Option<&str>) -> Option<String> {
    let raw_tokens: Vec<String> = clause
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '"' || c == '\'' || c == '`').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if raw_tokens.is_empty() {
        return None;
    }
    // Bỏ tiền tố gán biến môi trường và wrapper thực thi (`env`, `bash`, `sh`, `timeout <n>`)
    let mut idx = 0usize;
    let mut pkg_dir: Option<String> = None;
    while idx < raw_tokens.len() {
        let tok = raw_tokens[idx].as_str();
        if tok.contains('=') && !tok.starts_with('-') && !tok.contains('/') {
            idx += 1;
            continue;
        }
        let base = path_basename(tok);
        if matches!(base.as_str(), "bash" | "sh")
            && raw_tokens.get(idx + 1).map(|s| s.as_str()) == Some("-n")
        {
            if let Some(script_arg) = raw_tokens.get(idx + 2).filter(|t| !t.starts_with('-')) {
                return Some(format!("sh-syntax:{}", path_basename(script_arg)));
            }
            return None;
        }
        if matches!(base.as_str(), "env" | "bash" | "sh" | "npx" | "pnpx" | "bunx") {
            idx += 1;
            continue;
        }
        if base == "timeout" {
            idx += 1;
            if idx < raw_tokens.len() && raw_tokens[idx].starts_with('-') {
                idx += 1;
            }
            if idx < raw_tokens.len() {
                idx += 1;
            }
            continue;
        }
        if matches!(base.as_str(), "pnpm" | "npm" | "yarn") {
            idx += 1;
            while idx < raw_tokens.len() {
                let flag = raw_tokens[idx].as_str();
                if matches!(flag, "--dir" | "-C" | "--prefix" | "--filter") && idx + 1 < raw_tokens.len() {
                    pkg_dir = Some(path_basename(&raw_tokens[idx + 1]));
                    idx += 2;
                    continue;
                }
                if matches!(flag, "exec" | "dlx" | "run") {
                    idx += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        break;
    }
    if idx >= raw_tokens.len() {
        return None;
    }
    let cmd = path_basename(&raw_tokens[idx]);
    let rest = &raw_tokens[idx + 1..];
    if rest.iter().any(|t| t == "-h" || t == "--help" || t == "--version") {
        return None;
    }

    if cmd == "dotnet" {
        let sub = rest.first().map(|s| s.as_str()).unwrap_or("");
        if sub == "test" || sub == "build" {
            let kind = if sub == "test" { "dotnet-test" } else { "dotnet-build" };
            let mut target: Option<String> = None;
            let mut filter_target: Option<String> = None;
            let mut j = 1usize;
            while j < rest.len() {
                let t = rest[j].as_str();
                if (t == "--filter" || t == "-f") && j + 1 < rest.len() {
                    filter_target = Some(rest[j + 1].clone());
                    j += 2;
                    continue;
                }
                if t.starts_with('-') {
                    j += 1;
                    continue;
                }
                if t.ends_with(".csproj") || t.ends_with(".sln") || t.ends_with(".slnf") {
                    target = Some(path_basename(t));
                    break;
                }
                if target.is_none() {
                    target = Some(path_basename(t));
                }
                j += 1;
            }
            let scope_target = target.or(filter_target).unwrap_or_else(|| "default".to_string());
            return Some(format!("{kind}:{scope_target}"));
        }
        return None;
    }
    if cmd == "fast-build.sh" {
        let is_leaf = rest.iter().any(|t| t == "--leaf");
        let target = rest
            .iter()
            .find(|t| !t.starts_with('-'))
            .map(|t| path_basename(t))
            .unwrap_or_else(|| "default".to_string());
        return Some(if is_leaf {
            format!("dotnet-build:{target}:leaf")
        } else {
            format!("dotnet-build:{target}")
        });
    }
    if cmd == "cargo" {
        let sub = rest.first().map(|s| s.as_str()).unwrap_or("");
        if matches!(sub, "test" | "build" | "check") {
            let kind = if sub == "test" { "cargo-test" } else { "cargo-build" };
            let mut target: Option<String> = None;
            let mut j = 1usize;
            while j < rest.len() {
                let t = rest[j].as_str();
                if matches!(t, "-p" | "--package" | "--test" | "--bin") && j + 1 < rest.len() {
                    target = Some(rest[j + 1].clone());
                    break;
                }
                if t == "--manifest-path" && j + 1 < rest.len() {
                    let norm = normalize_slash(&rest[j + 1]);
                    let parent = norm.rsplit('/').nth(1).unwrap_or("manifest");
                    target = Some(parent.to_string());
                    j += 2;
                    continue;
                }
                j += 1;
            }
            // `cd <crate> && cargo test` và `cargo test --manifest-path <crate>/Cargo.toml` cùng khóa theo tên crate.
            let scope_target = target.or_else(|| cwd_target.map(String::from)).unwrap_or_else(|| "default".to_string());
            return Some(format!("{kind}:{scope_target}"));
        }
        return None;
    }
    if cmd == "vitest" {
        let test_file = rest
            .iter()
            .find(|t| {
                let l = t.to_ascii_lowercase();
                !t.starts_with('-') && (l.contains(".test.") || l.contains(".spec."))
            })
            .map(|t| path_basename(t));
        let target = test_file.or(pkg_dir).unwrap_or_else(|| "default".to_string());
        return Some(format!("vitest:{target}"));
    }
    if cmd == "fast-check.sh"
        || ((cmd == "cogain-fast" || cmd == "cogain-fast.sh")
            && rest.first().map(|s| s.as_str()) == Some("check-fe"))
    {
        let args_slice = if cmd == "fast-check.sh" {
            rest
        } else {
            &rest[1..]
        };
        let is_quick = args_slice.iter().any(|t| t == "--quick" || t == "-q");
        let has_routes = args_slice.iter().any(|t| t == "--routes" || t == "-r");
        let target = if args_slice.iter().any(|t| t == "--all" || t == "-a") {
            "all".to_string()
        } else {
            let mut apps: Vec<String> = args_slice
                .iter()
                .filter(|t| !t.starts_with('-'))
                .map(|t| {
                    let b = path_basename(t).to_ascii_lowercase();
                    if b == "inter" {
                        "interactive".to_string()
                    } else {
                        b
                    }
                })
                .filter(|t| !t.is_empty())
                .collect();
            apps.sort();
            apps.dedup();
            if apps.is_empty() {
                "default".to_string()
            } else {
                apps.join(",")
            }
        };
        let mut scope = if is_quick {
            format!("fe-check:{target}")
        } else {
            format!("fe-check:{target}:full")
        };
        if has_routes {
            scope.push_str(":routes");
        }
        return Some(scope);
    }
    if cmd == "cogain-lsp" || cmd == "lsp-cli" {
        if rest.first().map(|s| s.as_str()) == Some("check") {
            let mut files: Vec<String> = rest[1..]
                .iter()
                .flat_map(|t| t.split(','))
                .map(|t| t.trim())
                .filter(|t| !t.is_empty() && !t.starts_with('-'))
                .map(path_basename)
                .collect();
            files.sort();
            files.dedup();
            let target = if files.is_empty() {
                "default".to_string()
            } else {
                files.into_iter().take(6).collect::<Vec<_>>().join(",")
            };
            return Some(format!("lsp:{target}"));
        }
        return None;
    }
    if cmd == "cogain-fast" || cmd == "cogain-fast.sh" {
        let sub = rest.first().map(|s| s.as_str()).unwrap_or("");
        if sub == "build-be" {
            let be_args = &rest[1..];
            let is_leaf = be_args.iter().any(|t| t == "--leaf" || t == "--no-dependencies");
            let target = be_args
                .iter()
                .find(|t| t.ends_with(".csproj") || t.ends_with(".sln") || t.ends_with(".slnf"))
                .map(|t| path_basename(t))
                .unwrap_or_else(|| "default".to_string());
            return Some(if is_leaf {
                format!("dotnet-build:{target}:leaf")
            } else {
                format!("dotnet-build:{target}")
            });
        }
        if sub == "verify" {
            if rest.iter().any(|t| t == "--ratchets-only") {
                return Some("verify:ratchets".to_string());
            }
            let is_build = rest.iter().any(|t| t == "--build");
            let has_explicit_files = rest.iter().any(|t| {
                t == "--files"
                    || (!t.starts_with('-')
                        && t != "verify"
                        && (t.ends_with(".cs") || t.ends_with(".ts") || t.ends_with(".tsx")))
            });
            if has_explicit_files {
                return Some(if is_build {
                    "verify:files:build".to_string()
                } else {
                    "verify:files".to_string()
                });
            }
            return Some(if is_build {
                "verify:all:build".to_string()
            } else {
                "verify:all".to_string()
            });
        }
        if sub == "gitlab-mr"
            && matches!(
                rest.get(1).map(|s| s.as_str()),
                Some("verify-gate" | "submit")
            )
        {
            return Some("mr-gate:compile".to_string());
        }
        if sub == "validate-system" {
            return Some("validate-system:all".to_string());
        }
        if sub == "check-i18n" {
            let mut target: Option<String> = None;
            let mut j = 1usize;
            while j < rest.len() {
                if rest[j] == "--file" && j + 1 < rest.len() {
                    target = Some(path_basename(&rest[j + 1]));
                    break;
                }
                j += 1;
            }
            let scope_target = target.unwrap_or_else(|| "default".to_string());
            return Some(format!("i18n:{scope_target}"));
        }
        return None;
    }
    if cmd == "ci-parity.sh" {
        return Some("ci-parity:all".to_string());
    }
    None
}

/// Quan hệ thống trị dàn (Lattice Dominance `green ⊒ red`, INV-LEARN-01):
/// Một phép kiểm chứng XANH chỉ xóa được nợ kiểm chứng ĐỎ nếu phạm vi, nhánh thực thi (ví dụ `>=2` app song song)
/// và chế độ kiểm (`full` vs `--quick`, `full build` vs `--leaf`, `verify --build` vs `--ratchets-only`) của lệnh XANH
/// bao phủ hoàn toàn lệnh ĐỎ.
pub fn check_scope_dominates(green: &str, red: &str) -> bool {
    if green == red {
        return true;
    }
    if green == "ci-parity:all" {
        return red.starts_with("fe-check:")
            || red.starts_with("dotnet-build:")
            || red.starts_with("verify:")
            || red.starts_with("i18n:")
            || red == "mr-gate:compile";
    }
    if let (Some(g_rest), Some(r_rest)) =
        (green.strip_prefix("fe-check:"), red.strip_prefix("fe-check:"))
    {
        fn parse_fe(s: &str) -> (std::collections::BTreeSet<&str>, bool, bool, bool, bool) {
            let (s_no_routes, has_routes) = match s.strip_suffix(":routes") {
                Some(t) => (t, true),
                None => (s, false),
            };
            let (target_part, is_full) = match s_no_routes.strip_suffix(":full") {
                Some(t) => (t, true),
                None => (s_no_routes, false),
            };
            if target_part == "all" {
                (std::collections::BTreeSet::new(), true, true, is_full, has_routes)
            } else {
                let set: std::collections::BTreeSet<&str> =
                    target_part.split(',').filter(|x| !x.is_empty()).collect();
                let is_multi = set.len() >= 2;
                (set, false, is_multi, is_full, has_routes)
            }
        }
        let (g_apps, g_all, g_multi, g_full, g_routes) = parse_fe(g_rest);
        let (r_apps, r_all, r_multi, r_full, r_routes) = parse_fe(r_rest);
        if r_routes && !g_routes {
            return false;
        }
        if r_full && !g_full {
            return false;
        }
        if r_multi && !g_multi {
            return false;
        }
        if g_all {
            return true;
        }
        if r_all {
            return false;
        }
        return r_apps.is_subset(&g_apps);
    }
    if let (Some(g_rest), Some(r_rest)) = (
        green.strip_prefix("dotnet-build:"),
        red.strip_prefix("dotnet-build:"),
    ) {
        let (g_target, g_leaf) = match g_rest.strip_suffix(":leaf") {
            Some(t) => (t, true),
            None => (g_rest, false),
        };
        let (r_target, r_leaf) = match r_rest.strip_suffix(":leaf") {
            Some(t) => (t, true),
            None => (r_rest, false),
        };
        if g_leaf && !r_leaf {
            return false;
        }
        // Bất biến TLA+ (SessionLifecycleAndDominance.tla - InvNoLostRedDebt):
        // `dotnet-build:default` (`fast-build.sh` không đối số = chỉ build git diff changed, thoát 0 trong 0ms nếu không có diff)
        // TUYỆT ĐỐI KHÔNG ĐƯỢC xóa nợ của một `.csproj` cụ thể! Chỉ đúng target hoặc `.sln` mới thống trị.
        return g_target == r_target || g_target.ends_with(".sln");
    }
    if green.starts_with("verify:") && red.starts_with("verify:") {
        return match green {
            "verify:all:build" => true,
            "verify:all" => matches!(red, "verify:all" | "verify:files" | "verify:ratchets"),
            "verify:files:build" => {
                matches!(red, "verify:files:build" | "verify:files" | "verify:ratchets")
            }
            "verify:files" => matches!(red, "verify:files" | "verify:ratchets"),
            _ => false,
        };
    }
    if let (Some(g_rest), Some(r_rest)) = (green.strip_prefix("lsp:"), red.strip_prefix("lsp:")) {
        if g_rest != "default" && r_rest != "default" {
            let g_set: std::collections::BTreeSet<&str> = g_rest.split(',').collect();
            let r_set: std::collections::BTreeSet<&str> = r_rest.split(',').collect();
            if g_set.len() < 6 {
                return r_set.is_subset(&g_set);
            }
        }
    }
    false
}

pub fn classify_check_scopes(command: &str) -> Vec<String> {
    let mut scopes = Vec::new();
    let mut cwd_target: Option<String> = None;
    for clause in split_shell_clauses(command) {
        let mut words = clause.split_whitespace();
        if words.next() == Some("cd") {
            cwd_target = words
                .next()
                .map(|d| path_basename(d.trim_matches(|c| c == '"' || c == '\'')))
                .filter(|b| !b.is_empty() && b != "." && b != "..");
            continue;
        }
        if let Some(scope) = classify_single_clause_scope(&clause, cwd_target.as_deref()) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
    }
    scopes
}

#[cfg(test)]
pub fn classify_check_scope(command: &str) -> Option<String> {
    let scopes = classify_check_scopes(command);
    match scopes.len() {
        0 => None,
        1 => Some(scopes[0].clone()),
        _ => Some(format!("multi:{}", scopes.join("+"))),
    }
}

fn clause_is_adhoc_inline_script(clause: &str) -> bool {
    let raw_tokens: Vec<String> = clause
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '"' || c == '\'' || c == '`').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let mut idx = 0usize;
    while idx < raw_tokens.len() {
        let tok = raw_tokens[idx].as_str();
        if tok.contains('=') && !tok.starts_with('-') && !tok.contains('/') {
            idx += 1;
            continue;
        }
        let base = path_basename(tok);
        if matches!(base.as_str(), "env" | "npx" | "pnpx" | "bunx") {
            idx += 1;
            continue;
        }
        if base == "timeout" {
            idx += 1;
            if idx < raw_tokens.len() && raw_tokens[idx].starts_with('-') {
                idx += 1;
            }
            if idx < raw_tokens.len() {
                idx += 1;
            }
            continue;
        }
        break;
    }
    if idx >= raw_tokens.len() {
        return false;
    }
    let cmd = path_basename(&raw_tokens[idx]);
    let rest = &raw_tokens[idx + 1..];
    if matches!(cmd.as_str(), "node" | "bun") {
        for tok in rest {
            if tok == "-e" || tok == "--eval" {
                return true;
            }
            if !tok.starts_with('-') {
                break;
            }
        }
    } else if matches!(cmd.as_str(), "python" | "python3") {
        for tok in rest {
            if tok == "-c" {
                return true;
            }
            if !tok.starts_with('-') {
                break;
            }
        }
    }
    false
}

fn detect_adhoc_inline_script_hint(
    root: &Path,
    session_id: &str,
    command: &str,
) -> Option<String> {
    if !split_shell_clauses(command)
        .iter()
        .any(|cl| clause_is_adhoc_inline_script(cl))
    {
        return None;
    }
    let fric_path = root.join(".agent/reports/agent-friction.jsonl");
    let ts_iso = crate::common::now_iso_utc();
    let preview: String = command.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(220).collect();
    let entry = json!({
        "v": 2,
        "ts": ts_iso,
        "kind": "ad-hoc-inline-script",
        "role": "lifecycle",
        "rule_id": "INV-LEARN-04-rust-first",
        "target": session_id,
        "summary": preview,
    });
    let _ = append_with_rotation(&fric_path, &entry.to_string(), 2 * 1024 * 1024);

    let should_warn = mutate_single_session(root, session_id, |sess| {
        if sess.get("adHocScriptWarned").and_then(|v| v.as_bool()) == Some(true) {
            false
        } else {
            sess.insert("adHocScriptWarned".to_string(), json!(true));
            true
        }
    });
    if !should_warn {
        return None;
    }
    let lower = command.to_ascii_lowercase();
    if command.contains("shared-hook-debt") || command.contains("check-shared-hook-debt") {
        Some(
            "[RUST-FIRST ACCEL] Phát hiện `node -e` quét shared-hook-debt (~2.7s/lần). Hãy dùng thẳng lệnh Rust đa luồng `cogain-fast hook-debt new` / `cogain-fast hook-debt resolved` / `cogain-fast hook-debt check` (~25ms, nhanh gấp ~100x, khớp 100% AST)."
                .to_string(),
        )
    } else if lower.contains(".xlsx")
        || lower.contains(".xlsm")
        || lower.contains(".docx")
        || lower.contains("sharedstrings")
        || lower.contains("openpyxl")
        || lower.contains("python-docx")
        || (lower.contains("zipfile") && (lower.contains("xl/") || lower.contains("word/")))
    {
        Some(
            "[RUST-FIRST ACCEL] Phát hiện lệnh inline đọc tệp Office (.xlsx/.docx). Hãy dùng lệnh Rust có sẵn `cogain-fast run office <file> [--sheets | --sheet <tên|số|all> | --headings | --limit 100]` (<20ms, không cần `python3 -c`)."
                .to_string(),
        )
    } else {
        Some(
            "[RUST-FIRST ACCEL] Đã ghi nhận lệnh `node -e` / `python3 -c` ad-hoc vào agent-friction.jsonl để nâng cấp công cụ. Trong phiên làm việc, hãy ưu tiên binary Rust đa luồng `cogain-fast` (`context`, `check`, `run office`, `slice`, `hook-debt`, `query-key-graph`, `arch-graph`, `xform`, `codemod`) + `rg`/`jq` để chạy nhanh gấp 50-100x."
                .to_string(),
        )
    }
}

fn is_raw_search_only_command(command: &str) -> bool {
    command_runs_bin(command, |bin| {
        matches!(bin, "rg" | "grep" | "egrep" | "fgrep" | "find" | "fd")
    })
}

/// Có mệnh đề shell nào chạy binary thỏa `pred` (bỏ qua tiền tố `VAR=...`); bộ kit `cogain-*` không tính.
fn command_runs_bin(command: &str, pred: impl Fn(&str) -> bool) -> bool {
    let lower = command.to_ascii_lowercase();
    if lower.contains("cogain-fast") || lower.contains("cogain-lsp") {
        return false;
    }
    let clauses = split_shell_clauses(command);
    if clauses.is_empty() {
        return false;
    }
    clauses.iter().any(|cl| {
        let toks: Vec<&str> = cl.split_whitespace().collect();
        let mut idx = 0;
        while idx < toks.len()
            && toks[idx].contains('=')
            && !toks[idx].starts_with('-')
            && !toks[idx].contains('/')
        {
            idx += 1;
        }
        if idx >= toks.len() {
            return false;
        }
        pred(path_basename(toks[idx]).as_str())
    })
}

fn track_raw_search_streak(root: &Path, session_id: &str, command: &str) -> Option<String> {
    let lower = command.to_ascii_lowercase();
    if lower.contains("cogain-fast") || lower.contains("cogain-lsp") {
        mutate_single_session(root, session_id, |sess| {
            if sess.get("rawSearchStreak").and_then(|v| v.as_u64()).unwrap_or(0) > 0 {
                sess.insert("rawSearchStreak".to_string(), json!(0));
            }
        });
        return None;
    }
    if !is_raw_search_only_command(command) {
        return None;
    }
    let should_warn = mutate_single_session(root, session_id, |sess| {
        if sess.get("rawSearchWarned").and_then(|v| v.as_bool()) == Some(true) {
            return false;
        }
        let streak = sess
            .get("rawSearchStreak")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            + 1;
        sess.insert("rawSearchStreak".to_string(), json!(streak));
        if streak >= 4 {
            sess.insert("rawSearchWarned".to_string(), json!(true));
            true
        } else {
            false
        }
    });
    if should_warn {
        Some(
            "[KIT-ACCEL] Đã chạy 4 lệnh tìm kiếm bash thô liên tiếp (rg/find) mà chưa dùng bộ kit. Ưu tiên 1 lệnh `cogain-lsp symbols <Query>` hoặc `rg -n -w <Symbol>` hoặc MCP `lsp:find_references` / `find_definition` để giảm số bước và quota."
                .to_string(),
        )
    } else {
        None
    }
}

/// OMP không có `run_command`: tool `grep`/`glob` và `eval` (tool.grep / tool.bash rg|find) cũng là tìm kiếm thô.
/// Quy về cùng bộ đếm `[KIT-ACCEL]` của AGY để cảnh báo hoạt động đồng nhất giữa 2 harness.
pub fn track_omp_raw_search(
    root: &Path,
    session_id: &str,
    tool_name: &str,
    input: &Value,
) -> Option<String> {
    let is_search = match tool_name {
        "grep" | "glob" | "ast_grep" => true,
        "eval" => input
            .get("code")
            .and_then(|v| v.as_str())
            .map(|code| {
                let c = code.to_ascii_lowercase();
                c.contains("tool.grep")
                    || c.contains("tool.glob")
                    || ["rg ", "grep ", "find ", "fd "].iter().any(|k| c.contains(k))
            })
            .unwrap_or(false),
        _ => false,
    };
    if !is_search {
        return None;
    }
    track_raw_search_streak(root, session_id, "rg <omp-search>")
}

/// Tool được Main đếm: read/grep/glob/ast_grep/eval và bash không phải lệnh xác minh.
fn is_search_pressure_tool(tool_name: &str, input: &Value) -> bool {
    let tool = tool_name.to_ascii_lowercase();
    match tool.as_str() {
        "read" | "grep" | "glob" | "ast_grep" | "eval" => true,
        "bash" => !input
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(|c| !classify_check_scopes(c).is_empty()),
        _ => false,
    }
}

fn pressure_block_message(n: u64, block_at: u64) -> String {
    format!(
        "[main-search-cap] Main đã đọc/dò {n} lần liên tiếp mà chưa giao subagent (ngưỡng chặn {block_at}). Giao ngay 1 lô `task` song song: `scout`/`researcher` để dò rộng, `architect` để quyết định kỹ thuật; Main không tự đọc thêm."
    )
}

/// Gọi ở `tool_call`: đếm lệnh dò của `main`; `task`/`invoke_subagent` đặt lại và hủy nhắc đang chờ. Trả lý do chặn khi đủ ngưỡng chặn.
pub fn search_pressure_gate(root: &Path, session_id: &str, agent_name: &str, tool_name: &str, input: &Value) -> Option<String> {
    let (nudge_at, block_at) = search_pressure_limits(agent_name)?;
    if matches!(tool_name.to_ascii_lowercase().as_str(), "task" | "invoke_subagent") {
        mutate_single_session(root, session_id, |sess| {
            sess.remove(SEARCH_PRESSURE_COUNT_KEY);
            sess.remove(SEARCH_PRESSURE_NUDGE_KEY);
        });
        return None;
    }
    if !is_search_pressure_tool(tool_name, input) {
        return None;
    }
    let agent = agent_name.to_ascii_lowercase();
    let n = mutate_single_session(root, session_id, |sess| {
        let n = sess.get(SEARCH_PRESSURE_COUNT_KEY).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        sess.insert(SEARCH_PRESSURE_COUNT_KEY.to_string(), json!(n));
        if n == nudge_at {
            sess.insert(SEARCH_PRESSURE_NUDGE_KEY.to_string(), json!(agent));
        }
        n
    });
    (n >= block_at).then(|| pressure_block_message(n, block_at))
}

/// Gọi ở `tool_result`: trả nhắc đúng một lần khi gate vừa đặt cờ ở lượt NUDGE. Cờ được tiêu thụ trong khóa phiên nên hook song song không làm mất nhắc.
pub fn search_pressure_nudge(root: &Path, session_id: &str) -> Option<String> {
    read_single_session(root, session_id).get(SEARCH_PRESSURE_NUDGE_KEY)?;
    mutate_single_session(root, session_id, |sess| {
        let agent = sess.remove(SEARCH_PRESSURE_NUDGE_KEY)?;
        let agent = agent.as_str()?.to_string();
        let (nudge_at, block_at) = search_pressure_limits(&agent)?;
        Some(format!(
            "[{agent}-search-nudge] Đã dò tìm thô {nudge_at} lần mà chưa giao subagent. Từ đây giao `scout`/`researcher` (dò rộng) hoặc `architect` (quyết định) qua 1 lô `task`/`invoke_subagent` song song; lượt thứ {block_at} sẽ bị chặn."
        ))
    })
}

pub fn record_session_check_outcome(
    root: &Path,
    session_id: &str,
    command: &str,
    outcome: CheckOutcome,
) -> Option<String> {
    if let Some(adhoc_hint) = detect_adhoc_inline_script_hint(root, session_id, command) {
        return Some(adhoc_hint);
    }
    if let Some(search_hint) = track_raw_search_streak(root, session_id, command) {
        return Some(search_hint);
    }
    // INV: Trạng thái Unknown tuyệt đối không được xóa lịch sử lỗi hoặc đánh dấu file đã kiểm.
    if outcome == CheckOutcome::Unknown {
        return None;
    }
    let scopes = classify_check_scopes(command);
    if scopes.is_empty() {
        return None;
    }
    let composite_key = if scopes.len() == 1 {
        scopes[0].clone()
    } else {
        format!("multi:{}", scopes.join("+"))
    };

    if outcome == CheckOutcome::Passed {
        mutate_single_session(root, session_id, |sess| {
            if let Some(cf) = sess.get_mut("checkFailures").and_then(|v| v.as_object_mut()) {
                cf.retain(|red_key, _| {
                    if red_key == &composite_key {
                        return false;
                    }
                    if let Some(rest) = red_key.strip_prefix("multi:") {
                        let red_parts: Vec<&str> = rest.split('+').collect();
                        !red_parts
                            .iter()
                            .all(|rp| scopes.iter().any(|gs| check_scope_dominates(gs, rp)))
                    } else {
                        !scopes.iter().any(|gs| check_scope_dominates(gs, red_key))
                    }
                });
            }
        });
        mark_session_checked_from_command(root, session_id, command);
        let cmd_low = command.to_ascii_lowercase();
        let is_test_runner = cmd_low.contains("dotnet test")
            || cmd_low.contains("vitest")
            || cmd_low.contains("cargo test")
            || cmd_low.contains("playwright test")
            || cmd_low.contains("cogain-fast test-be")
            || cmd_low.contains("test-be ");
        if is_test_runner {
            let _ = record_test_run_proof(root, command, 0, 1, &composite_key);
        }
        return None;
    }

    let should_fire_opt = mutate_single_session(root, session_id, |sess| {
        let current_rev = sess
            .get("editRevision")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let mut count = 1u64;
        let mut is_new_attempt = true;
        {
            let cf_map = sess
                .entry("checkFailures")
                .or_insert_with(|| json!({}))
                .as_object_mut();
            if let Some(map) = cf_map {
                let prev_entry = map.get(&composite_key);
                let prev = prev_entry
                    .and_then(|v| v.get("count"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let prev_rev = prev_entry
                    .and_then(|v| v.get("lastEditRevision"))
                    .and_then(|v| v.as_u64());
                if prev == 0 || prev_rev != Some(current_rev) {
                    count = prev + 1;
                } else {
                    count = prev;
                    is_new_attempt = false;
                }
                map.insert(
                    composite_key.clone(),
                    json!({
                        "count": count,
                        "lastEditRevision": current_rev,
                        "updatedAt": now_ms() as u64,
                    }),
                );
            }
        }
        let should_fire = is_new_attempt && count >= 2;
        if should_fire {
            let fired = sess
                .get("premiseFiredCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            sess.insert("premiseFiredCount".to_string(), json!(fired + 1));
            Some(count)
        } else {
            None
        }
    });

    if let Some(count) = should_fire_opt {
        Some(format!(
            "[PREMISE-CHECK] Kiểm tra '{composite_key}' tiếp tục thất bại sau {count} lượt chỉnh sửa khác nhau. Phân biệt lỗi môi trường với phản ví dụ của giải pháp và kiểm lại giả thuyết gốc (có thể dùng `cogain-fast why`) trước khi sửa tiếp."
        ))
    } else {
        None
    }
}

pub fn mark_session_checked_from_command(root: &Path, session_id: &str, command: &str) {
    if !(command.contains("cogain-lsp")
        || command.contains("lsp-cli")
        || command.contains("fast-check.sh")
        || command.contains("dotnet build")
        || command.contains("fast-build.sh")
        || command.contains("ci-parity.sh")
        || command.contains(".sh")
        || (command.contains("cogain-fast")
            && (command.contains("verify") || command.contains("validate-system"))))
    {
        return;
    }
    let sess = read_single_session(root, session_id);
    let dirty_files: Vec<String> = sess
        .get("dirtyFiles")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if dirty_files.is_empty() {
        return;
    }

    static CLAUSE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let clause_re = CLAUSE_RE.get_or_init(|| Regex::new(r"\s*(?:&&|\|\||;|\|)\s*").unwrap());
    let clauses = clause_re.split(command);
    let mut matched: Vec<String> = Vec::new();
    let mut clear_all = false;
    let fe_apps = [
        "bizdoc",
        "crm",
        "erp",
        "helpdesk",
        "hrm",
        "interactive",
        "workflow",
        "shared",
    ];

    for clause in clauses {
        let tokens: Vec<String> = clause
            .split_whitespace()
            .map(|t| t.trim_matches(|c| c == '"' || c == '\'' || c == '`').to_string())
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() {
            continue;
        }
        if tokens.iter().any(|t| t == "-h" || t == "--help" || t == "--version") {
            continue;
        }
        let joined = tokens.join(" ");
        if joined.contains("ci-parity.sh") {
            clear_all = true;
            break;
        }
        // Scoped verify: không bao giờ xóa toàn bộ dirtyFiles khi chạy --help, --ratchets-only hoặc chỉ truyền --files A.tsx!
        if joined.contains("cogain-fast")
            && tokens.iter().any(|t| t == "verify")
            && !tokens.iter().any(|t| t == "--ratchets-only")
        {
            let mut explicit_verify_files: Vec<String> = Vec::new();
            let mut k = 0usize;
            while k < tokens.len() {
                if tokens[k] == "--files" && k + 1 < tokens.len() {
                    for f in tokens[k + 1].split(',') {
                        let ft = f.trim();
                        if !ft.is_empty() {
                            explicit_verify_files.push(ft.to_string());
                        }
                    }
                    k += 2;
                    continue;
                }
                let tok = &tokens[k];
                if !tok.starts_with('-')
                    && tok != "verify"
                    && (tok.ends_with(".cs") || tok.ends_with(".ts") || tok.ends_with(".tsx"))
                {
                    explicit_verify_files.push(tok.clone());
                }
                k += 1;
            }
            if explicit_verify_files.is_empty() {
                clear_all = true;
                break;
            } else {
                matched.extend(explicit_verify_files);
            }
        }
        if joined.contains("cogain-fast") && tokens.iter().any(|t| t == "validate-system") {
            for df in &dirty_files {
                if df.ends_with(".sh") || df.starts_with(".agent/") {
                    matched.push(df.clone());
                }
            }
        }
        for tok in &tokens {
            if tok.ends_with(".sh") && !tok.starts_with('-') {
                let base = path_basename(tok);
                for df in &dirty_files {
                    if df.ends_with(".sh") && (df == tok || path_basename(df) == base) {
                        matched.push(df.clone());
                    }
                }
            }
        }
        if joined.contains("cogain-lsp check") || joined.contains("lsp-cli check") {
            for tok in &tokens {
                if tok.starts_with('-') {
                    continue;
                }
                for part in tok.split(',') {
                    let pt = part.trim();
                    let lower = pt.to_ascii_lowercase();
                    if lower.ends_with(".ts") || lower.ends_with(".tsx") || lower.ends_with(".cs") {
                        matched.push(pt.to_string());
                    }
                }
            }
        }
        if joined.contains("fast-check.sh")
            || (joined.contains("cogain-fast") && tokens.iter().any(|t| t == "check-fe"))
        {
            if tokens.iter().any(|t| t == "--all" || t == "-a") {
                for df in &dirty_files {
                    if df.starts_with("frontend/") {
                        matched.push(df.clone());
                    }
                }
            } else {
                for app in fe_apps {
                    let matches_app =
                        tokens.iter().any(|t| t == app || (app == "interactive" && t == "inter"));
                    if matches_app {
                        let prefix = format!("frontend/{app}/");
                        for df in &dirty_files {
                            if df.starts_with(&prefix) {
                                matched.push(df.clone());
                            }
                        }
                    }
                }
            }
        }
        if joined.contains("dotnet build")
            || joined.contains("fast-build.sh")
            || (joined.contains("cogain-fast") && tokens.iter().any(|t| t == "build-be"))
        {
            let mut specific_service_prefixes: Vec<String> = Vec::new();
            for tok in &tokens {
                if tok.ends_with(".csproj") {
                    let norm = normalize_slash(tok);
                    if let Some(rest) = norm.split("Services/").nth(1) {
                        if let Some(svc) = rest.split('/').next() {
                            specific_service_prefixes
                                .push(format!("backend/src/Services/{svc}/"));
                        }
                    }
                }
            }
            if !specific_service_prefixes.is_empty() {
                for df in &dirty_files {
                    if specific_service_prefixes
                        .iter()
                        .any(|p| df.starts_with(p.as_str()))
                    {
                        matched.push(df.clone());
                    }
                }
            } else {
                for df in &dirty_files {
                    if df.starts_with("backend/") {
                        matched.push(df.clone());
                    }
                }
            }
        }
    }

    if clear_all {
        mark_session_files_checked(root, session_id, None);
    } else if !matched.is_empty() {
        mark_session_files_checked(root, session_id, Some(&matched));
    }
}

pub fn bind_session_parent(root: &Path, child_session_id: &str, parent_session_id: &str) {
    let child_sid = normalized_sid(child_session_id);
    let parent_sid = normalized_sid(parent_session_id);
    if child_sid == parent_sid || child_sid == "default" {
        return;
    }
    let parent_val = read_single_session(root, &parent_sid);
    let root_sid = parent_val
        .get("rootSessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&parent_sid)
        .to_string();
    mutate_single_session(root, &child_sid, |sess| {
        sess.insert("parentSessionId".to_string(), json!(parent_sid));
        sess.insert("rootSessionId".to_string(), json!(root_sid));
    });
}

pub fn detect_recent_other_sessions(
    root: &Path,
    current_session_id: &str,
    window_ms: u128,
    mark_warned: bool,
) -> Option<String> {
    let sessions = read_all_active_sessions(root);
    let sid = normalized_sid(current_session_id);
    let already_warned = sessions
        .get(&sid)
        .and_then(|s| s.get("concurrentWarned"))
        .and_then(|v| v.as_bool())
        == Some(true);

    let mut cur_touched: HashSet<String> = HashSet::new();
    if let Some(cur_sess) = sessions.get(&sid) {
        for key in ["dirtyFiles", "editedFiles"] {
            if let Some(arr) = cur_sess.get(key).and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(p) = item.as_str() {
                        if !p.contains("://") && !p.starts_with('/') {
                            cur_touched.insert(p.to_string());
                        }
                    }
                }
            }
        }
    }

    let cur_root = sessions
        .get(&sid)
        .and_then(|s| s.get("rootSessionId"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(sid.as_str())
        .to_string();
    let cur_parent = sessions
        .get(&sid)
        .and_then(|s| s.get("parentSessionId"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let now = now_ms();
    let mut active_lines: Vec<String> = Vec::new();
    let mut direct_overlaps: Vec<String> = Vec::new();
    for (other_id, sess) in &sessions {
        if other_id == &sid {
            continue;
        }
        let other_root = sess
            .get("rootSessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(other_id.as_str());
        let other_parent = sess
            .get("parentSessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if other_root == cur_root || other_parent == sid || (!cur_parent.is_empty() && other_id == &cur_parent) {
            continue;
        }
        let updated = sess.get("updatedAt").and_then(|v| v.as_u64()).unwrap_or(0) as u128;
        if updated == 0 || now.saturating_sub(updated) > window_ms {
            continue;
        }
        let mut files: Vec<String> = Vec::new();
        for key in ["dirtyFiles", "editedFiles"] {
            if let Some(arr) = sess.get(key).and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(p) = item.as_str() {
                        if p.starts_with('/')
                            || p.starts_with("../")
                            || p.contains("://")
                            || p.starts_with(".agent/scratch/")
                            || p.starts_with(".agent/reports/")
                        {
                            continue;
                        }
                        if !files.iter().any(|x| x == p) {
                            files.push(p.to_string());
                        }
                    }
                }
            }
        }
        if files.is_empty() {
            continue;
        }
        for f in &files {
            if cur_touched.contains(f) && !direct_overlaps.contains(f) {
                direct_overlaps.push(f.clone());
            }
        }
        let mins = now.saturating_sub(updated) / 60_000;
        let sample: Vec<&str> = files.iter().take(5).map(|s| s.as_str()).collect();
        active_lines.push(format!(
            "- Phiên `{other_id}` (cách đây {mins} phút): {}",
            sample.join(", ")
        ));
    }
    if active_lines.is_empty() || (mark_warned && already_warned && direct_overlaps.is_empty()) {
        return None;
    }
    if mark_warned {
        mutate_single_session(root, &sid, |cur| {
            cur.insert("concurrentWarned".to_string(), json!(true));
        });
    }
    let overlap_banner = if direct_overlaps.is_empty() {
        String::new()
    } else {
        format!(
            "\n⚠ XUNG ĐỘT TRÙNG TỆP ĐANG SỬA ĐỒNG THỜI: {}",
            direct_overlaps.join(", ")
        )
    };
    Some(format!(
        "[concurrent-session-warning] Phát hiện phiên khác vừa sửa mã trong 20 phút gần đây trên cùng workspace:\n{}{overlap_banner}\nHãy cân nhắc tách worktree bằng `cogain-fast treehouse` và TUYỆT ĐỐI KHÔNG tự ý `git stash` hoặc hoàn tác tệp của phiên khác.",
        active_lines.join("\n")
    ))
}

pub fn mark_session_files_checked(root: &Path, session_id: &str, checked_paths: Option<&[String]>) {
    mutate_single_session(root, session_id, |sess| {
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
    });
}

pub fn record_session_dispatch(
    root: &Path,
    session_id: &str,
    agent_name: &str,
    contract_ref: Option<&str>,
) {
    mutate_single_session(root, session_id, |sess| {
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
    });
}

fn strip_standing_directive_boilerplate(prompt: &str) -> String {
    static BOILERPLATE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = BOILERPLATE_RE.get_or_init(|| {
        Regex::new(
            r"(?im)nếu\s+tôi\s+phải\s+sửa\s+bạn\s+lần\s+thứ\s+hai\s+vì\s+cùng\s+một\s+vấn\s+đề[^\n.]*|hãy\s+tìm\s+cách\s+biến\s+lời\s+sửa\s+đó\s+thành\s+một\s+cơ\s+chế\s+kiểm\s+tra\s+tự\s+động[^\n.]*|biến\s+mọi\s+lỗi\s+từng\s+được\s+sửa\s+thành\s+thuộc\s+tính\s+có\s+thể\s+kiểm\s+thử[^\n.]*|hãy\s+tìm\s+cách\s+loại\s+bỏ\s+một\s+nửa\s+độ\s+phức\s+tạp[^\n.]*|tôi\s+tin\s+rằng\s+có\s+thể\s+đạt\s+được\s+kết\s+quả\s+tốt\s+hơn\s+hiện\s+tại\s+100\s+lần[^\n.]*",
        )
        .unwrap()
    });
    re.replace_all(prompt, " ").to_string()
}

fn extract_prompt_and_session_paths(root: &Path, session_id: &str, prompt: &str) -> Vec<String> {
    static PATH_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = PATH_RE.get_or_init(|| {
        Regex::new(r"((?:backend|frontend|\.agent)/[A-Za-z0-9_./$-]+\.[A-Za-z0-9]{1,8})").unwrap()
    });
    let mut out: Vec<String> = Vec::new();
    for cap in re.captures_iter(prompt) {
        let p = cap[1].trim().to_string();
        if !p.starts_with(".agent/scratch/")
            && !p.starts_with(".agent/reports/")
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    let sess = read_single_session(root, session_id);
    for key in ["dirtyFiles", "editedFiles"] {
        if let Some(arr) = sess.get(key).and_then(|v| v.as_array()) {
            for item in arr.iter().rev().take(6) {
                if let Some(p) = item.as_str() {
                    if !p.starts_with(".planning/") && !out.iter().any(|x| x == p) {
                        out.push(p.to_string());
                    }
                }
            }
        }
    }
    out.truncate(6);
    out
}

pub(crate) fn fold_vietnamese_ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
            | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' => 'a',
            'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
            'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
            'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
            | 'ớ' | 'ở' | 'ỡ' | 'ợ' => 'o',
            'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
            'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
            'đ' => 'd',
            _ => c,
        })
        .collect()
}

pub(crate) fn detect_repeated_correction_key(prompt: &str, bound_paths: &[String]) -> Option<String> {
    let stripped = strip_standing_directive_boilerplate(prompt);
    let lower = stripped.to_lowercase();
    let triggers = [
        "đã nhắc",
        "nhắc lần",
        "lần thứ hai",
        "lần thứ 2",
        "sửa bạn lần thứ hai",
        "sửa lần 2",
        "phiên trước đã",
        "lại dính lỗi",
        "lặp lại lỗi",
        "không muốn xuất hiện lỗi như vậy",
        "không muốn lặp lại",
        "phải sửa cho mày",
        "phải sửa cho bạn",
        "phiên khác đang làm phải sửa",
        "sửa sao mà có lỗi",
        "có thực sự test không",
        "trhwjc sự test không",
        "chưa test thật",
        "thường xuyên gặp lỗi",
        "trước đó tôi chỉ nói",
        "trước đó tôi đã nói",
        "đã dặn trước đó",
        "vẫn còn lỗi cũ",
    ];
    if !triggers.iter().any(|t| lower.contains(t)) {
        return None;
    }
    // Mã UX-* ghi tường minh trong câu thắng nhánh tên tệp (feedback-hooks.md §2).
    if let Some(id) = crate::ui_ux::ux_ids(&stripped).into_iter().next() {
        return Some(id);
    }
    if let Some(first_path) = bound_paths.first() {
        let stem = slugify_rel_for_invariant(&path_basename(first_path));
        if !stem.is_empty() {
            return Some(format!("auto-{stem}"));
        }
    }
    let folded = fold_vietnamese_ascii(&lower);
    let topic_map: &[(&str, &str)] = &[
        (".uuid()", "auto-zod4-guid"),
        ("zod", "auto-zod4-guid"),
        ("excel", "auto-excel-export"),
        ("export", "auto-excel-export"),
        ("autofilter", "auto-autofilter"),
        ("combobox", "auto-combobox"),
        ("dialog", "auto-dialog-ux"),
        ("migration", "auto-migration"),
        ("fastmut", "auto-fastmut"),
        ("giao viec", "auto-dispatch"),
    ];
    for (needle, canonical) in topic_map {
        if folded.contains(needle) {
            return Some((*canonical).to_string());
        }
    }
    // Chủ đề UX đứng trước nhánh `test`, theo bảng feedback-hooks.md §2.
    if let Some(id) = crate::ui_ux::topic_key(&folded) {
        return Some(id.to_string());
    }
    if folded.contains("test") {
        return Some("auto-missing-verification".to_string());
    }
    const STOP_WORDS: &[&str] = &[
        "toi", "da", "nhac", "lan", "thu", "hai", "ban", "may", "nhu", "nay", "viec", "van",
        "con", "khong", "duoc", "cua", "trong", "cho", "phai", "sua", "lai", "lam", "roi",
        "nhe", "ne", "dau", "hinh", "thi", "chi", "noi", "la", "co", "that", "khac", "dang",
        "minh", "nha", "de", "no", "nam", "o", "ma", "voi", "mot", "cai", "se", "bi",
        "ra", "di", "ve", "ta", "em", "cu", "va", "hay", "hoac", "bi", "bi",
    ];
    let slug: String = folded
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| w.len() >= 2 && !STOP_WORDS.contains(w))
        .take(4)
        .collect::<Vec<_>>()
        .join("-");
    Some(if slug.is_empty() {
        "auto-repeated-user-correction".to_string()
    } else {
        format!("auto-{slug}")
    })
}

pub fn auto_capture_repeated_user_correction(
    root: &Path,
    session_id: &str,
    prompt: &str,
) -> Option<String> {
    let trimmed = prompt.trim();
    if trimmed.len() < 12 || trimmed.len() > 6000 {
        return None;
    }
    let bound_paths = extract_prompt_and_session_paths(root, session_id, trimmed);
    let rk = detect_repeated_correction_key(trimmed, &bound_paths)?;
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    if !fb_path.exists() {
        return None;
    }
    let raw = fs::read_to_string(&fb_path).unwrap_or_default();
    let cleaned_for_symptom = strip_standing_directive_boilerplate(trimmed);
    let compact_symptom: String = cleaned_for_symptom
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect();
    let snippet = if compact_symptom.len() >= 12 {
        compact_symptom
    } else {
        trimmed.chars().take(240).collect()
    };
    if raw.contains(&snippet) {
        return None;
    }
    let mut fb_args = vec![
        "add".to_string(),
        "--source".to_string(),
        "user-correction".to_string(),
        "--symptom".to_string(),
        snippet,
        "--invariant".to_string(),
        rk.clone(),
        "--repeated".to_string(),
        "--event-ref".to_string(),
        format!("session:{session_id}"),
        "--root".to_string(),
        root.to_string_lossy().to_string(),
        "--quiet".to_string(),
    ];
    if !bound_paths.is_empty() {
        fb_args.push("--path".to_string());
        fb_args.push(bound_paths.join(","));
    }
    let _ = crate::error_log::run_feedback(&fb_args);
    let notice = format!(
        "[AUTO-RATCHET] Đã tự động ghi nhận phản hồi/lỗi lặp của người dùng (key='{rk}', repeated=true, paths={:?}) vào FEEDBACK.jsonl. Bắt buộc khóa bằng cơ chế tự động L0-L3 (test / guard / ast-ratchets.json) kèm `cogain-fast feedback add --invariant <khóa-chuẩn>` + `feedback triage --status done`, cấm đóng bằng văn bản (.md).",
        bound_paths
    );
    enqueue_session_notices(root, session_id, std::slice::from_ref(&notice));
    Some(rk)
}

pub fn reset_session_turn_counters(root: &Path, session_id: &str, user_prompt: Option<&str>) {
    mutate_single_session(root, session_id, |sess| {
        sess.insert("continuationArmed".to_string(), json!(false));
        if let Some(p) = user_prompt {
            sess.insert("userPrompt".to_string(), json!(p));
            sess.insert("auditWaves".to_string(), json!(0));
            sess.remove(SEARCH_PRESSURE_COUNT_KEY);
            sess.remove(SEARCH_PRESSURE_NUDGE_KEY);
        }
    });
    if let Some(p) = user_prompt {
        let _ = auto_capture_repeated_user_correction(root, session_id, p);
    }
}

/// Đếm một đợt kiểm toán trong lượt user hiện tại; `false` khi đã chạm trần.
pub fn claim_audit_wave(root: &Path, session_id: &str, cap: u64) -> bool {
    mutate_single_session(root, session_id, |sess| {
        let used = sess.get("auditWaves").and_then(|v| v.as_u64()).unwrap_or(0);
        if used >= cap {
            return false;
        }
        sess.insert("auditWaves".to_string(), json!(used + 1));
        true
    })
}

/// Đếm một vòng gửi sửa tiếp cho handle `target`; `false` khi đã chạm trần (không reset theo lượt).
pub fn claim_rework_continuation(root: &Path, session_id: &str, target: &str, cap: u64) -> bool {
    mutate_single_session(root, session_id, |sess| {
        let counts = sess
            .entry("reworkContinuations".to_string())
            .or_insert_with(|| json!({}));
        let Some(map) = counts.as_object_mut() else {
            return false;
        };
        let used = map.get(target).and_then(|v| v.as_u64()).unwrap_or(0);
        if used >= cap {
            return false;
        }
        map.insert(target.to_string(), json!(used + 1));
        true
    })
}

pub fn update_session_todo_state(root: &Path, session_id: &str, open_count: usize) {
    mutate_single_session(root, session_id, |sess| {
        sess.insert("todoOpenCount".to_string(), json!(open_count));
    });
}

pub fn record_session_slice_completed(root: &Path, session_id: &str, slice_ref: &str) {
    mutate_single_session(root, session_id, |sess| {
        if let Some(arr) = sess
            .entry("completedSlices")
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            if !arr.iter().any(|v| v.as_str() == Some(slice_ref)) {
                arr.push(json!(slice_ref));
            }
        }
    });
}

pub fn arm_session_continuation(root: &Path, session_id: &str, armed: bool) {
    mutate_single_session(root, session_id, |sess| {
        sess.insert("continuationArmed".to_string(), json!(armed));
    });
}

pub fn record_session_swarm_active(
    root: &Path,
    session_id: &str,
    names: &[String],
    active: bool,
) {
    if names.is_empty() {
        return;
    }
    mutate_single_session(root, session_id, |sess| {
        let arr = sess
            .entry("activeSwarmWorkers")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(list) = arr {
            if active {
                for n in names {
                    let norm = n.trim().to_ascii_lowercase();
                    if !norm.is_empty() && !list.iter().any(|v| v.as_str() == Some(&norm)) {
                        list.push(json!(norm));
                    }
                }
            } else {
                let drop_set: HashSet<String> = names
                    .iter()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
                list.retain(|v| v.as_str().map(|s| !drop_set.contains(s)).unwrap_or(true));
            }
        }
    });
}

pub fn record_session_bg_task_with_cmd(
    root: &Path,
    session_id: &str,
    task_id: &str,
    active: bool,
    command: Option<&str>,
) {
    if task_id.trim().is_empty() {
        return;
    }
    mutate_single_session(root, session_id, |sess| {
        let now = now_ms();
        let cutoff = now.saturating_sub(30 * 60 * 1000);
        let arr = sess
            .entry("activeBackgroundTasks")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(list) = arr {
            list.retain(|item| {
                let ts = item.get("updatedAt").and_then(|x| x.as_u64()).unwrap_or(0) as u128;
                let keep_id = item.get("id").and_then(|x| x.as_str()).unwrap_or("");
                ts >= cutoff && !keep_id.is_empty() && keep_id != task_id
            });
            if active {
                let mut entry = json!({
                    "id": task_id,
                    "updatedAt": now as u64,
                });
                if let Some(cmd) = command {
                    entry["command"] = json!(cmd);
                }
                list.push(entry);
            }
        }
    });
}

pub fn record_session_bg_task(root: &Path, session_id: &str, task_id: &str, active: bool) {
    record_session_bg_task_with_cmd(root, session_id, task_id, active, None);
}

pub fn get_compaction_summary(root: &Path, session_id: &str) -> String {
    let sess = read_single_session(root, session_id);
    let dirty_list: Vec<String> = sess
        .get("dirtyFiles")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let dispatches_arr = sess.get("dispatchedAgents").and_then(|v| v.as_array());
    let dispatches = dispatches_arr.map(|a| a.len()).unwrap_or(0);
    let mut parts = vec![format!(
        "[cogain-lifecycle] dirtyFiles={}, dispatches={}",
        dirty_list.len(),
        dispatches
    )];
    if !dirty_list.is_empty() {
        let sample: Vec<&str> = dirty_list.iter().take(5).map(|s| s.as_str()).collect();
        parts.push(format!("unchecked=[{}]", sample.join(", ")));
    }
    if let Some(cf) = sess.get("checkFailures").and_then(|v| v.as_object()) {
        let mut failing: Vec<String> = cf
            .iter()
            .map(|(k, v)| {
                let c = v.get("count").and_then(|n| n.as_u64()).unwrap_or(1);
                format!("{k}(x{c})")
            })
            .collect();
        failing.sort();
        if !failing.is_empty() {
            parts.push(format!("failingChecks=[{}]", failing.join(", ")));
        }
    }
    if let Some(arr) = dispatches_arr {
        let mut contracts: Vec<String> = Vec::new();
        for item in arr.iter().rev() {
            if let Some(cref) = item
                .get("contractRef")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                if !contracts.iter().any(|x| x == cref) {
                    contracts.push(cref.to_string());
                    if contracts.len() >= 4 {
                        break;
                    }
                }
            }
        }
        if !contracts.is_empty() {
            parts.push(format!("contracts=[{}]", contracts.join(", ")));
        }
    }
    let todo_open = sess
        .get("todoOpenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if todo_open > 0 {
        parts.push(format!("todoOpen={todo_open}"));
    }
    if let Some(swarm) = sess.get("activeSwarmWorkers").and_then(|v| v.as_array()) {
        let names: Vec<&str> = swarm.iter().filter_map(|v| v.as_str()).collect();
        if !names.is_empty() {
            parts.push(format!("activeSwarm=[{}]", names.join(", ")));
        }
    }
    parts.join(" | ")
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

fn collect_ui_evidence_json_rel(root: &Path, dir: &Path, depth: usize, found: &mut Vec<String>) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_ui_evidence_json_rel(root, &path, depth + 1, found);
        } else if meta.is_file() && path.extension().and_then(|s| s.to_str()) == Some("json") {
            found.push(to_posix_rel(root, &path));
        }
    }
}

fn ui_evidence_files_present(root: &Path) -> Vec<String> {
    let ev_dir = root.join(".agent/reports/ui-evidence");
    if !ev_dir.is_dir() {
        return Vec::new();
    }
    let mut found = Vec::new();
    collect_ui_evidence_json_rel(root, &ev_dir, 0, &mut found);
    found.sort();
    found
}

pub fn record_session_ui_evidence(root: &Path, session_id: &str, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    mutate_single_session(root, session_id, |sess| {
        let arr = sess
            .entry("uiEvidencePaths")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(list) = arr {
            for p in paths {
                let abs = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    root.join(p)
                };
                let rel = to_posix_rel(root, &abs);
                if !list.iter().any(|v| v.as_str() == Some(&rel)) {
                    list.push(json!(rel));
                }
            }
        }
    });
}

/// Blocker môi trường/điều kiện mà Main phải tự giao owner gỡ, không hỏi người dùng.
/// Nhận dạng dòng `BLOCKER: <loại>` hoặc dấu hiệu cũ của backend; `business`/`red-zone` không thuộc đây (được phép hỏi người dùng).
pub fn detect_env_blocker(output: &str) -> Option<String> {
    static STRUCT_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)\bBLOCKER\s*:\s*(env-build|env-stack|data-seed|permission)\b").unwrap()
    });
    static LEGACY_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)needs_build|backend chưa sẵn sàng|không có quyền build").unwrap()
    });
    let text = strip_fenced_blocks(output);
    if let Some(caps) = STRUCT_RE.captures(&text) {
        return Some(caps[1].to_ascii_lowercase());
    }
    LEGACY_RE.is_match(&text).then(|| "env-build".to_string())
}

fn blocker_route_notice(class: &str, agent: &str) -> String {
    format!(
        "[BLOCKER-ROUTE] `{agent}` báo blocker `{class}`. Main KHÔNG hỏi người dùng: giao owner theo `blocker_routing` trong .agent/contracts/agent-registry.json, rồi giao lại `{agent}` kèm bằng chứng. Chỉ `business`/`red-zone` mới được đưa vào Hộp thư Quyết định."
    )
}

/// Ghi blocker mở khi subagent báo blocker; xóa khi chính agent đó được giao lại và báo cáo không còn blocker.
/// Trả notice định tuyến khi báo cáo vừa có blocker.
pub fn track_subagent_blocker(
    root: &Path,
    session_id: &str,
    agents: &[String],
    output: &str,
) -> Option<String> {
    if let Some(class) = detect_env_blocker(output) {
        let agent = agents.first().cloned().unwrap_or_default();
        let notice = blocker_route_notice(&class, &agent);
        mutate_single_session(root, session_id, |sess| {
            sess.insert(
                "openEnvBlocker".to_string(),
                json!({ "class": class, "agent": agent, "stopBlocks": 0, "at": now_ms() as u64 }),
            );
        });
        return Some(notice);
    }
    let open_agent = read_single_session(root, session_id)
        .get("openEnvBlocker")?
        .get("agent")?
        .as_str()?
        .to_string();
    if agents.iter().any(|a| *a == open_agent) {
        mutate_single_session(root, session_id, |sess| {
            sess.remove("openEnvBlocker");
        });
    }
    None
}

/// Chặn Main kết thúc lượt khi blocker môi trường chưa được giao lại; tối đa 3 lần chặn để tránh lặp vô hạn.
fn env_blocker_stop_reason(root: &Path, session_id: &str) -> Option<String> {
    const MAX_STOP_BLOCKS: u64 = 3;
    let open = read_single_session(root, session_id).get("openEnvBlocker")?.clone();
    let blocks = open.get("stopBlocks").and_then(|v| v.as_u64()).unwrap_or(0);
    if blocks >= MAX_STOP_BLOCKS {
        return None;
    }
    mutate_single_session(root, session_id, |sess| {
        if let Some(b) = sess.get_mut("openEnvBlocker").and_then(|v| v.as_object_mut()) {
            b.insert("stopBlocks".to_string(), json!(blocks + 1));
        }
    });
    let class = open.get("class").and_then(|v| v.as_str()).unwrap_or("env");
    let agent = open.get("agent").and_then(|v| v.as_str()).unwrap_or("");
    Some(format!(
        "[BLOCKER-ROUTE] Chưa kết thúc lượt: blocker `{class}` của `{agent}` chưa được giao lại. Giao owner gỡ rồi giao lại `{agent}`; CẤM trả lời bằng lựa chọn cho người dùng."
    ))
}

pub fn evaluate_main_stop_gate(
    root: &Path,
    session_id: &str,
    assistant_text: &str,
    stop_hook_active: bool,
) -> Option<String> {
    if let Some(reason) = env_blocker_stop_reason(root, session_id) {
        return Some(reason);
    }
    if stop_hook_active {
        return None;
    }
    let sess = read_single_session(root, session_id);

    let stripped = strip_fenced_blocks(assistant_text);
    let mut frontend_edited = sess
        .get("frontendEdited")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !frontend_edited {
        let all_sess = read_all_active_sessions(root);
        let cutoff = now_ms().saturating_sub(2 * 60 * 60 * 1000);
        frontend_edited = all_sess.values().any(|s| {
            s.get("frontendEdited").and_then(|v| v.as_bool()) == Some(true)
                && s.get("updatedAt").and_then(|v| v.as_u64()).unwrap_or(0) as u128 >= cutoff
        });
    }

    // Check UI_GATE: PASS claim vs actual evidence file if user prompt or frontend changes require visual gate
    static CLAIMS_UI_GATE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let claims_ui_gate = CLAIMS_UI_GATE_RE
        .get_or_init(|| Regex::new(r"(?im)^\s*UI_GATE\s*:\s*PASS\b").unwrap())
        .is_match(&stripped);
    if claims_ui_gate && frontend_edited {
        let mut ev_paths: Vec<String> = sess
            .get("uiEvidencePaths")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if ev_paths.is_empty() {
            ev_paths = ui_evidence_files_present(root);
        }
        if ev_paths.is_empty() {
            return Some(
                "[stop-gate] Khẳng định `UI_GATE: PASS` nhưng chưa có bằng chứng video/telemetry trong `.agent/reports/ui-evidence/`."
                    .to_string(),
            );
        }
        match validate_ui_probe_evidence(root, &ev_paths) {
            Ok(proofs) => {
                for p in proofs {
                    let _ = append_proof_record(root, &p);
                }
            }
            Err(errs) => {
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
    static DECISION_INBOX_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let has_explicit_blocker = stripped.contains("[blocked]")
        || DECISION_INBOX_RE
            .get_or_init(|| Regex::new(r"(?im)^(?:#{1,3}\s*|\*\*)?Hộp thư Quyết định\b").unwrap())
            .is_match(&stripped);
    let active_swarm = sess
        .get("activeSwarmWorkers")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let now = now_ms();
    let has_active_bg_task = sess
        .get("activeBackgroundTasks")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter().any(|item| {
                let ts = item.get("updatedAt").and_then(|x| x.as_u64()).unwrap_or(0) as u128;
                ts > 0 && now.saturating_sub(ts) <= 30 * 60 * 1000
            })
        })
        .unwrap_or(false);
    if !has_explicit_blocker && !active_swarm && !has_active_bg_task {
        let dirty_vec: Vec<String> = sess
            .get("dirtyFiles")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let repeated_debt = crate::error_log::check_open_repeated_feedback(root, &dirty_vec);
        if !repeated_debt.is_empty() {
            return Some(format!(
                "[stop-gate] Còn lỗi lặp (repeated: true) đang mở/triaged giao với phạm vi vừa sửa: {}. Hãy đóng bằng kiểm tra tự động (L0-L3 `--status done`) hoặc `wontfix` / `blocked-non-automatable`.",
                repeated_debt.join(" | ")
            ));
        }
        if let Some(cf) = sess.get("checkFailures").and_then(|v| v.as_object()) {
            if !cf.is_empty() {
                let mut failing: Vec<String> = cf.keys().cloned().collect();
                failing.sort();
                let preview = failing.into_iter().take(4).collect::<Vec<_>>().join(", ");
                return Some(format!(
                    "[stop-gate] Còn kiểm chứng đỏ chưa được chạy xanh lại ở phạm vi tương đương hoặc rộng hơn: {preview}. Lệnh hạ cấp phạm vi (như 1-app thay cho >=2-app song song, `--quick` thay cho `full`, `--leaf` thay cho full build) không xóa được nợ kiểm chứng đỏ. Hãy sửa triệt để và chạy xanh lại đúng phạm vi, hoặc báo rõ `[blocked]`."
                ));
            }
        }
        let last_edit_ts = sess
            .get("lastEditAt")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u128;
        let unchecked_code: Vec<String> = sess
            .get("dirtyFiles")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .filter(|rel| {
                        let lower = rel.to_ascii_lowercase();
                        let is_code = (lower.ends_with(".cs")
                            || lower.ends_with(".ts")
                            || lower.ends_with(".tsx")
                            || lower.ends_with(".sh"))
                            && root.join(rel).is_file();
                        is_code
                            && !crate::verification_evidence::file_verified_by_proof_ledger(
                                root,
                                rel,
                                last_edit_ts,
                            )
                    })
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        if !unchecked_code.is_empty() {
            let preview = unchecked_code
                .into_iter()
                .take(4)
                .collect::<Vec<_>>()
                .join(" ");
            return Some(format!(
                "[stop-gate] Tệp mã/script vừa sửa trực tiếp chưa qua kiểm chứng thực tế: {preview}. Hãy chạy kiểm tra tương ứng (`cogain-lsp check`, `fast-check.sh`, `fast-build.sh`, `bash -n` / `validate-system`) trước khi kết thúc, hoặc báo rõ `[blocked]`."
            ));
        }
        if open_todos > 0 && sess.get("continuationArmed").and_then(|v| v.as_bool()) == Some(true) {
            return Some(format!(
                "[stop-gate] Còn {open_todos} mục todo đang mở; tiếp tục xử lý hoặc đóng gọn trước khi kết thúc."
            ));
        }
    }
    None
}

pub fn check_subagent_stop_gate(
    root: &Path,
    agent_name: &str,
    session_id: &str,
    output_text: &str,
) -> Option<String> {
    let sess = read_single_session(root, session_id);
    let dirty_list: Vec<String> = sess
        .get("dirtyFiles")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    if agent_name == "verifier" && !dirty_list.is_empty() {
        return Some("[subagent-stop-gate] Verifier không được để lại file dirty.".to_string());
    }
    if agent_name == "tester" {
        let non_test_dirty: Vec<&String> = dirty_list
            .iter()
            .filter(|rel| {
                let low = rel.to_ascii_lowercase();
                !(low.starts_with("backend/tests/")
                    || low.contains("/__tests__/")
                    || low.ends_with(".test.ts")
                    || low.ends_with(".test.tsx")
                    || low.ends_with(".spec.ts")
                    || low.ends_with(".spec.tsx")
                    || low.contains("/e2e/")
                    || low.starts_with(".agent/reports/")
                    || low.starts_with(".agent/scratch/"))
            })
            .collect();
        if !non_test_dirty.is_empty() {
            return Some(format!(
                "[subagent-stop-gate] Tester không được sửa mã sản phẩm: {:?}",
                non_test_dirty
            ));
        }
    }
    let stripped = strip_fenced_blocks(output_text);
    static SUB_CLAIMS_UI_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let claims_ui = SUB_CLAIMS_UI_RE
        .get_or_init(|| Regex::new(r"(?im)^\s*UI_GATE\s*:\s*PASS\b").unwrap())
        .is_match(&stripped);
    if claims_ui {
        let ev_paths = ui_evidence_files_present(root);
        if ev_paths.is_empty() {
            return Some(
                "[subagent-stop-gate] Chưa có bằng chứng hợp lệ trong `.agent/reports/ui-evidence/` cho `UI_GATE: PASS`."
                    .to_string(),
            );
        }
        match validate_ui_probe_evidence(root, &ev_paths) {
            Ok(proofs) => {
                for p in proofs {
                    let _ = append_proof_record(root, &p);
                }
            }
            Err(errs) => {
                return Some(format!(
                    "[subagent-stop-gate] Bằng chứng `UI_GATE: PASS` không hợp lệ: {}",
                    errs.join("; ")
                ));
            }
        }
    }
    if matches!(
        agent_name,
        "frontend-specialist" | "backend-specialist" | "test-author" | "tester"
    ) {
        static SUB_INBOX_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        static SUB_EXEMPT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let is_exempt = stripped.contains("[blocked]")
            || SUB_INBOX_RE
                .get_or_init(|| Regex::new(r"(?im)^(?:#{1,3}\s*|\*\*)?Hộp thư Quyết định\b").unwrap())
                .is_match(&stripped)
            || SUB_EXEMPT_RE
                .get_or_init(|| {
                    Regex::new(r"(?i)\[(?:blocked|partial|incomplete|out[-_ ]of[-_ ]scope)\]|(?:^|\n)\s*(?:[-*]\s*)?\*{0,2}(?:status|trạng thái)\*{0,2}\s*:\s*(?:blocked|partial|incomplete|out[-_ ]of[-_ ]scope|ngoài\s+phạm\s+vi)\b")
                        .unwrap()
                })
                .is_match(&stripped);
        if !is_exempt {
            if let Some(cf) = sess.get("checkFailures").and_then(|v| v.as_object()) {
                if !cf.is_empty() {
                    let mut failing: Vec<String> = cf.keys().cloned().collect();
                    failing.sort();
                    let preview = failing.into_iter().take(4).collect::<Vec<_>>().join(", ");
                    return Some(format!(
                        "[subagent-stop-gate] Còn kiểm chứng đỏ chưa được chạy xanh lại ở phạm vi tương đương hoặc rộng hơn: {preview}. Không được hạ cấp lệnh kiểm tra để bỏ qua lỗi; nếu bị chặn hãy ghi rõ `[blocked]` hoặc `partial`."
                    ));
                }
            }
            if matches!(agent_name, "frontend-specialist" | "backend-specialist") {
                let dirty_files: Vec<String> = sess
                    .get("dirtyFiles")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .filter(|rel| {
                                let lower = rel.to_ascii_lowercase();
                                let ext_match = if agent_name == "frontend-specialist" {
                                    lower.ends_with(".ts")
                                        || lower.ends_with(".tsx")
                                        || lower.ends_with(".sh")
                                } else {
                                    lower.ends_with(".cs") || lower.ends_with(".sh")
                                };
                                ext_match && root.join(rel).is_file()
                            })
                            .map(|s| s.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                if !dirty_files.is_empty() {
                    let files_arg: String = dirty_files
                        .iter()
                        .take(5)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if agent_name == "frontend-specialist" {
                        let app_hint = dirty_files
                            .iter()
                            .find_map(|p| {
                                p.strip_prefix("frontend/").and_then(|r| r.split('/').next())
                            })
                            .unwrap_or("<app>");
                        return Some(format!(
                            "[subagent-stop-gate] Tệp TS/TSX vừa sửa chưa qua kiểm tra kiểu/LSP: {files_arg}. Hãy chạy `cogain-lsp check {files_arg}` hoặc `bash frontend/fast-check.sh {app_hint} --quick` (kèm `cogain-fast check-i18n --baseline HEAD --file {files_arg}` nếu sửa text/UI) trước khi bàn giao; nếu bị chặn/dừng dở hãy ghi rõ `[blocked]` hoặc `partial`."
                        ));
                    }
                    return Some(format!(
                        "[subagent-stop-gate] Tệp C# vừa sửa chưa qua kiểm tra biên dịch/LSP: {files_arg}. Hãy chạy `cogain-lsp check {files_arg}` hoặc `bash backend/fast-build.sh <Svc>.API.csproj` trước khi bàn giao; nếu bị chặn/dừng dở hãy ghi rõ `[blocked]` hoặc `partial`."
                    ));
                }
            }
            if let Some(missing) = missing_report_fields(output_text) {
                return Some(format!(
                    "[subagent-stop-gate] Báo cáo bàn giao thiếu {missing}. Mở đầu bằng `Goal: <mục tiêu theo lời bạn>` và liệt kê `Checks: <lệnh đã chạy sau lần sửa cuối> -> <kết quả>`; điểm chưa chạy thật ghi `candidate`."
                ));
            }
        }
    }
    None
}

/// Hợp đồng báo cáo của worker viết code (I6): nhắc lại mục tiêu để main bắt lệch ý định,
/// và nêu lệnh kiểm chứng kèm kết quả để main không phải gửi vòng sửa tiếp chỉ để đòi bằng chứng.
fn missing_report_fields(report: &str) -> Option<String> {
    static GOAL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?im)^\s*(?:[-*]\s*)?(?:#{1,4}\s*)?\*{0,2}(?:goal|mục\s+tiêu)\*{0,2}\s*:|"goal"\s*:\s*"\S"#).unwrap()
    });
    static CHECKS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?im)^\s*(?:[-*]\s*)?(?:#{1,4}\s*)?\*{0,2}(?:checks?|kiểm\s+chứng)\*{0,2}\s*(?::|$)|"checks"\s*:\s*\[\s*\{"#).unwrap()
    });
    let mut missing = Vec::new();
    if !GOAL_RE.is_match(report) {
        missing.push("`Goal:`");
    }
    if !CHECKS_RE.is_match(report) {
        missing.push("`Checks:`");
    }
    (!missing.is_empty()).then(|| missing.join(" và "))
}

// ===== Warm LSP Circuit Breaker + TCP Client =====

fn check_circuit_at(root: &Path, rel: &str) -> Value {
    let p = root.join(rel);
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

fn record_circuit_outcome_at(root: &Path, rel: &str, ok: bool, reason: Option<&str>) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut cur = check_circuit_at(root, rel);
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

pub fn check_lsp_circuit(root: &Path) -> Value {
    check_circuit_at(root, LSP_CIRCUIT_REL)
}

pub fn record_lsp_outcome(root: &Path, ok: bool, reason: Option<&str>) {
    record_circuit_outcome_at(root, LSP_CIRCUIT_REL, ok, reason);
}

fn detect_warm_lsp_lang(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".cs") {
        Some("csharp")
    } else if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".js")
        || lower.ends_with(".jsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
    {
        Some("ts")
    } else {
        None
    }
}

fn evaluate_circuit_entry(val: &Value) -> Value {
    let state = val.get("state").and_then(|v| v.as_str()).unwrap_or("CLOSED");
    let opened_at = val.get("openedAt").and_then(|v| v.as_u64()).unwrap_or(0) as u128;
    if state == "OPEN" && opened_at > 0 && now_ms().saturating_sub(opened_at) > LSP_CIRCUIT_TTL_MS {
        return json!({ "state": "HALF_OPEN", "failures": val["failures"] });
    }
    val.clone()
}

pub(crate) fn check_warm_circuit_lang(root: &Path, lang: &str) -> Value {
    let p = root.join(WARM_LSP_CIRCUIT_REL);
    let Ok(raw) = fs::read_to_string(&p) else {
        return json!({ "state": "CLOSED", "failures": 0 });
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return json!({ "state": "CLOSED", "failures": 0 });
    };
    if let Some(entry) = val.get("langs").and_then(|m| m.get(lang)) {
        evaluate_circuit_entry(entry)
    } else {
        json!({ "state": "CLOSED", "failures": 0 })
    }
}

pub(crate) fn record_warm_circuit_lang(root: &Path, lang: &str, ok: bool, reason: Option<&str>) {
    let p = root.join(WARM_LSP_CIRCUIT_REL);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut doc = fs::read_to_string(&p)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|v| v.get("langs").and_then(|l| l.as_object()).is_some())
        .unwrap_or_else(|| json!({ "version": 2, "langs": {} }));

    let mut cur = check_warm_circuit_lang(root, lang);
    let now = now_ms() as u64;
    let next = if ok {
        json!({ "state": "CLOSED", "failures": 0, "updatedAt": now })
    } else {
        let fails = cur.get("failures").and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        let state = if fails >= 2 { "OPEN" } else { "HALF_OPEN" };
        cur["state"] = json!(state);
        cur["failures"] = json!(fails);
        cur["lastError"] = json!(reason.unwrap_or("lsp-error"));
        cur["openedAt"] = json!(now);
        cur["updatedAt"] = json!(now);
        cur
    };
    if let Some(langs_obj) = doc.get_mut("langs").and_then(|v| v.as_object_mut()) {
        langs_obj.insert(lang.to_string(), next);
    }
    doc["version"] = json!(2);
    doc["updatedAt"] = json!(now);
    let _ = fs::write(&p, format!("{}\n", serde_json::to_string_pretty(&doc).unwrap()));
}

fn record_warm_lsp_friction(root: &Path, lang: &str, target: &str, summary: &str) {
    let fric_path = root.join(".agent/reports/agent-friction.jsonl");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let entry = json!({
        "v": 2,
        "ts": format!("{ts}"),
        "kind": "lsp-error",
        "role": "warm-lsp",
        "rule_id": format!("warm-lsp-check:{lang}"),
        "target": target,
        "summary": summary,
    });
    let _ = append_with_rotation(&fric_path, &entry.to_string(), 2 * 1024 * 1024);
}

fn query_warm_lsp_lang_bucket(
    root: &Path,
    port: u16,
    lang: &str,
    files: &[String],
) -> Result<Value, String> {
    let circuit = check_warm_circuit_lang(root, lang);
    if circuit.get("state").and_then(|v| v.as_str()) == Some("OPEN") {
        return Err(format!("Warm LSP circuit OPEN ({lang})"));
    }
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(400)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            // Daemon chưa khởi động -> không làm bẩn cầu chì Warm LSP hay MCP LSP
            return Err("warm lsp not running".to_string());
        }
        Err(e) => {
            let msg = format!("warm lsp unreachable: {e}");
            record_warm_circuit_lang(root, lang, false, Some(&msg));
            return Err(msg);
        }
    };
    let probe = (|| -> Result<Value, String> {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(LSP_PROBE_TIMEOUT_MS)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(3000)));

        let body = serde_json::to_string(&json!({
            "root": root.to_string_lossy(),
            "files": files,
            "mode": "hook"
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
        serde_json::from_str(json_body).map_err(|e| e.to_string())
    })();
    match probe {
        Ok(val) => {
            let ok = val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let checked = val.get("checked").and_then(|v| v.as_u64()).unwrap_or(0);
            let warming = val.get("warming").and_then(|v| v.as_bool()).unwrap_or(false);
            let errs = val
                .get("errors")
                .and_then(|v| v.as_array())
                .map(|a| a.as_slice())
                .unwrap_or(&[]);
            let infra_err = errs.iter().find_map(|e| {
                let line = e.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
                let msg = e.get("message").and_then(|v| v.as_str()).unwrap_or("");
                if line == 0
                    && (msg.contains("LSP server exited")
                        || msg.contains("LSP timeout")
                        || msg.contains("LSP warmup timeout")
                        || msg.contains("Spawn ")
                        || msg.contains("connect failed"))
                {
                    Some(msg.to_string())
                } else {
                    None
                }
            });
            // Đang nạp workspace (trong hạn grace) không phải lỗi hỏng server: không cộng lỗi breaker.
            if warming && checked == 0 && errs.is_empty() {
                return Ok(val);
            }
            let is_infra_failure = (!ok && checked == 0 && !warming) || infra_err.is_some();
            if is_infra_failure {
                let reason = infra_err
                    .or_else(|| {
                        val.get("error")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| "warm lsp checked=0".to_string());
                record_warm_circuit_lang(root, lang, false, Some(&reason));
                record_warm_lsp_friction(
                    root,
                    lang,
                    files.first().map(|s| s.as_str()).unwrap_or(""),
                    &reason,
                );
                Err(reason)
            } else {
                record_warm_circuit_lang(root, lang, true, None);
                Ok(val)
            }
        }
        Err(err) => {
            record_warm_circuit_lang(root, lang, false, Some(&err));
            record_warm_lsp_friction(
                root,
                lang,
                files.first().map(|s| s.as_str()).unwrap_or(""),
                &err,
            );
            Err(err)
        }
    }
}

pub fn query_warm_lsp_check(root: &Path, files: &[String]) -> Result<Value, String> {
    let port: u16 = std::env::var("COGAIN_LSP_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(48991);
    query_warm_lsp_check_on_port(root, port, files)
}

pub(crate) fn query_warm_lsp_check_on_port(
    root: &Path,
    port: u16,
    files: &[String],
) -> Result<Value, String> {
    let mut ts_files: Vec<String> = Vec::new();
    let mut cs_files: Vec<String> = Vec::new();
    for f in files {
        match detect_warm_lsp_lang(f) {
            Some("csharp") => cs_files.push(f.clone()),
            Some("ts") => ts_files.push(f.clone()),
            _ => {}
        }
    }
    let mut total_checked: u64 = 0;
    let mut merged_errors: Vec<Value> = Vec::new();
    let mut merged_warming: Vec<String> = Vec::new();
    let mut merged_clean: Vec<String> = Vec::new();
    let mut any_ok_call = false;
    let mut last_err: Option<String> = None;

    for (lang, bucket) in [("ts", ts_files), ("csharp", cs_files)] {
        if bucket.is_empty() {
            continue;
        }
        match query_warm_lsp_lang_bucket(root, port, lang, &bucket) {
            Ok(val) => {
                any_ok_call = true;
                total_checked += val.get("checked").and_then(|v| v.as_u64()).unwrap_or(0);
                if let Some(arr) = val.get("errors").and_then(|v| v.as_array()) {
                    merged_errors.extend(arr.iter().cloned());
                }
                if let Some(arr) = val.get("warmingFiles").and_then(|v| v.as_array()) {
                    for s in arr.iter().filter_map(|x| x.as_str()) {
                        merged_warming.push(s.to_string());
                    }
                }
                if let Some(arr) = val.get("cleanFiles").and_then(|v| v.as_array()) {
                    for s in arr.iter().filter_map(|x| x.as_str()) {
                        merged_clean.push(s.to_string());
                    }
                }
            }
            Err(e) => {
                if e == "warm lsp not running" {
                    return Err(e);
                }
                last_err = Some(e);
            }
        }
    }

    if !any_ok_call {
        return Err(last_err.unwrap_or_else(|| "warm lsp no matching files".to_string()));
    }
    if let Some(bucket_err) = &last_err {
        merged_errors.push(json!({
            "file": "",
            "line": 0,
            "severity": "error",
            "message": bucket_err
        }));
    }
    Ok(json!({
        "ok": merged_errors.is_empty() && total_checked > 0 && merged_warming.is_empty() && last_err.is_none(),
        "checked": total_checked,
        "warming": !merged_warming.is_empty(),
        "warmingFiles": merged_warming,
        "cleanFiles": merged_clean,
        "errors": merged_errors
    }))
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

fn extract_staged_added_diff(root_s: &str, rel: &str) -> (String, HashSet<usize>) {
    let out = Command::new("git")
        .args(["-C", root_s, "diff", "--cached", "-U0", "--", rel])
        .output();
    let Ok(out) = out else {
        return (String::new(), HashSet::new());
    };
    if !out.status.success() {
        return (String::new(), HashSet::new());
    }
    let diff = String::from_utf8_lossy(&out.stdout);
    let mut added_lines = Vec::new();
    let mut changed_lines = HashSet::new();
    let mut cur_new_line = 0usize;
    static HUNK_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let hunk_re = HUNK_RE.get_or_init(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").unwrap());
    for line in diff.lines() {
        if let Some(cap) = hunk_re.captures(line) {
            cur_new_line = cap.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
            continue;
        }
        if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with("index ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            added_lines.push(rest.to_string());
            if cur_new_line > 0 {
                changed_lines.insert(cur_new_line);
                cur_new_line += 1;
            }
        }
    }
    (added_lines.join("\n"), changed_lines)
}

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
        check_fs: true,
        ..Default::default()
    };
    let mut violations = Vec::new();
    let mut tsx_files = Vec::new();
    let mut tsx_changed_map: HashMap<String, HashSet<usize>> = HashMap::new();
    for rel in &files {
        let abs = root.join(rel);
        let (added_content, changed_set) = extract_staged_added_diff(&root_s, rel);
        let chk = json!({
            "tool_name": "Write",
            "tool_input": {
                "file_path": abs.to_string_lossy(),
                "new_content": added_content
            }
        });
        if let Some(reason) = evaluate_boundary_checks(&[chk], &opts) {
            violations.push(format!("{rel}: {reason}"));
        }
        let lower = rel.to_ascii_lowercase();
        if (lower.ends_with(".tsx") || lower.ends_with(".jsx") || lower.ends_with(".ts")) && !changed_set.is_empty() {
            tsx_changed_map.insert(rel.clone(), changed_set);
            tsx_files.push(rel.clone());
        }
    }
    if !tsx_files.is_empty() {
        let ui_res = audit_tsx_ux_with_options(root, &tsx_files, Some(&tsx_changed_map), true, 10);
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
    let repeated_debt = crate::error_log::check_open_repeated_feedback(root, &files);
    for msg in repeated_debt {
        violations.push(format!("FEEDBACK-REPEATED-OPEN: {msg}"));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_lifecycle_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cogain-lifecycle-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn subagent_stop_gate_requires_fe_be_check_and_exempts_blocked() {
        let root = temp_lifecycle_root("stop-gate");
        let tsx_rel = "frontend/bizdoc/src/sample.tsx";
        fs::create_dir_all(root.join("frontend/bizdoc/src")).unwrap();
        fs::write(root.join(tsx_rel), "export const x = 1;\n").unwrap();

        record_session_edit(&root, "fe-1", tsx_rel);
        let blk = check_subagent_stop_gate(&root, "frontend-specialist", "fe-1", "Done.");
        assert!(blk.is_some(), "unchecked tsx must block handoff");

        let exempt = check_subagent_stop_gate(&root, "frontend-specialist", "fe-1", "[blocked] Missing API");
        assert!(exempt.is_none(), "[blocked] handoff must be exempt");

        let loose_red_zone = check_subagent_stop_gate(
            &root,
            "frontend-specialist",
            "fe-1",
            "Không chạm Vùng Đỏ hay allowed_paths nào khác, đã xong.",
        );
        assert!(
            loose_red_zone.is_some(),
            "loose mention of Vùng Đỏ / allowed_paths must NOT bypass stop gate"
        );

        mark_session_checked_from_command(&root, "fe-1", "bash frontend/fast-check.sh bizdoc --quick");
        let report = "Goal: bỏ watch gốc form\nChecks:\n- bash frontend/fast-check.sh bizdoc --quick -> pass";
        let after = check_subagent_stop_gate(&root, "frontend-specialist", "fe-1", report);
        assert!(after.is_none(), "fast-check command must clear dirty tsx files: {after:?}");
        // I6: đã kiểm sạch nhưng báo cáo không nhắc lại mục tiêu / không nêu lệnh kiểm thì vẫn chặn.
        let bare = check_subagent_stop_gate(&root, "frontend-specialist", "fe-1", "Done.").unwrap_or_default();
        assert!(bare.contains("`Goal:`") && bare.contains("`Checks:`"), "{bare}");
        let no_checks = check_subagent_stop_gate(&root, "test-author", "fe-1", "Goal: khóa round-trip QR").unwrap_or_default();
        assert!(no_checks.contains("`Checks:`") && !no_checks.contains("`Goal:`"), "{no_checks}");
        let structured = r#"{"status":"implemented","goal":"khóa round-trip QR","changed_files":[],"checks":[{"command":"vitest run x","result":"pass"}]}"#;
        assert!(check_subagent_stop_gate(&root, "test-author", "fe-1", structured).is_none());
        let empty_checks = r#"{"status":"implemented","goal":"x","changed_files":[],"checks":[]}"#;
        assert!(check_subagent_stop_gate(&root, "test-author", "fe-1", empty_checks).is_some());

        let cs_rel = "backend/src/Services/ERP/ERP.API/Sample.cs";
        fs::create_dir_all(root.join("backend/src/Services/ERP/ERP.API")).unwrap();
        fs::write(root.join(cs_rel), "class Sample {}\n").unwrap();
        record_session_edit(&root, "be-1", cs_rel);
        assert!(check_subagent_stop_gate(&root, "backend-specialist", "be-1", "Done.").is_some());
        mark_session_checked_from_command(
            &root,
            "be-1",
            "dotnet build backend/src/Services/ERP/ERP.API/ERP.API.csproj --no-restore",
        );
        assert!(check_subagent_stop_gate(&root, "backend-specialist", "be-1", report).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_session_warning_fires_once_per_session() {
        let root = temp_lifecycle_root("concurrent");
        record_session_edit(&root, "other-sess", "frontend/hrm/src/emp.tsx");
        let w1 = detect_recent_other_sessions(&root, "cur-sess", 20 * 60 * 1000, true);
        assert!(w1.is_some(), "first check must warn about recent other session");
        assert!(w1.unwrap().contains("frontend/hrm/src/emp.tsx"));

        let w2 = detect_recent_other_sessions(&root, "cur-sess", 20 * 60 * 1000, true);
        assert!(w2.is_none(), "second check in same session must not repeat warning");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn premise_trigger_uses_edit_revision_isolates_kind_target_and_ignores_unknown() {
        let root = temp_lifecycle_root("premise");
        let cmd = "bash frontend/fast-check.sh bizdoc --quick";
        let f_rel = "frontend/bizdoc/src/sample.tsx";
        fs::create_dir_all(root.join("frontend/bizdoc/src")).unwrap();
        fs::write(root.join(f_rel), "export const v = 1;\n").unwrap();
        record_session_edit(&root, "p1", f_rel);

        // Lần fail 1: count = 1, chưa nổ
        assert!(record_session_check_outcome(&root, "p1", cmd, CheckOutcome::Failed).is_none());
        // Lặp lại cùng lệnh khi chưa sửa tiếp (cùng editRevision): không tăng giả, không nổ
        assert!(record_session_check_outcome(&root, "p1", cmd, CheckOutcome::Failed).is_none());
        // Trạng thái Unknown tuyệt đối không được xóa lịch sử lỗi hay đánh dấu file đã kiểm
        assert!(record_session_check_outcome(&root, "p1", cmd, CheckOutcome::Unknown).is_none());
        let sess_after_unknown = read_single_session(&root, "p1");
        assert!(sess_after_unknown["checkFailures"].get("fe-check:bizdoc").is_some());
        assert_eq!(sess_after_unknown["dirtyFiles"].as_array().unwrap().len(), 1);

        // Sửa tiếp ngay trong cùng 1ms (không phụ thuộc mtime 1s hay giới hạn 30 tệp) -> editRevision tăng -> fail 2 nổ [PREMISE-CHECK]
        for idx in 0..35 {
            record_session_edit(&root, "p1", &format!("frontend/bizdoc/src/f{idx}.tsx"));
        }
        let notice = record_session_check_outcome(&root, "p1", cmd, CheckOutcome::Failed);
        assert!(notice.is_some());
        let ntxt = notice.unwrap();
        assert!(ntxt.contains("[PREMISE-CHECK]"));
        assert!(ntxt.contains("fe-check:bizdoc"));

        // INV-05: cargo test fail không được bị xóa bởi cargo build PASS
        assert!(record_session_check_outcome(&root, "p1", "cargo test -p cogain-fast", CheckOutcome::Failed).is_none());
        assert!(record_session_check_outcome(&root, "p1", "cargo build -p cogain-fast", CheckOutcome::Passed).is_none());
        let sess_cargo = read_single_session(&root, "p1");
        assert!(sess_cargo["checkFailures"].get("cargo-test:cogain-fast").is_some());

        // INV-05: dotnet build ServiceA fail + edit + dotnet build ServiceB fail không bắn [PREMISE-CHECK] nhầm
        assert!(record_session_check_outcome(&root, "p1", "dotnet build backend/src/Services/A/A.API.csproj", CheckOutcome::Failed).is_none());
        record_session_edit(&root, "p1", "backend/src/Services/B/B.cs");
        assert!(record_session_check_outcome(&root, "p1", "dotnet build backend/src/Services/B/B.API.csproj", CheckOutcome::Failed).is_none());

        // INV-07: echo "dotnet build" không bị nhận nhầm là lệnh check; lệnh ghép dùng key multi:
        assert!(classify_check_scopes(r#"echo "dotnet build""#).is_empty());
        assert_eq!(
            classify_check_scope("dotnet build A.csproj && dotnet test A.UnitTests.csproj"),
            Some("multi:dotnet-build:A.csproj+dotnet-test:A.UnitTests.csproj".to_string())
        );

        // INV-10: compaction summary giữ nghĩa vụ mở (unchecked, failingChecks, contracts)
        record_session_dispatch(&root, "p1", "backend-specialist", Some(".agent/planning/2026-12-14-demo/TASK-01.md"));
        let summary = get_compaction_summary(&root, "p1");
        assert!(summary.contains("failingChecks=["));
        assert!(summary.contains("cargo-test:cogain-fast"));
        assert!(summary.contains("contracts=[.agent/planning/2026-12-14-demo/TASK-01.md]"));

        // Chạy xanh đúng scope thì reset bộ đếm của riêng scope đó
        assert!(record_session_check_outcome(&root, "p1", cmd, CheckOutcome::Passed).is_none());
        assert!(record_session_check_outcome(&root, "p1", cmd, CheckOutcome::Failed).is_none());

        // `cd <crate> && cargo test` và `cargo test --manifest-path <crate>/Cargo.toml` cùng khóa; `-p` thắng `cd`
        assert_eq!(classify_check_scopes("cd .agent/tools/cogain-fast && cargo test --release"), vec!["cargo-test:cogain-fast"]);
        assert_eq!(
            classify_check_scopes("cargo test --manifest-path .agent/tools/cogain-fast/Cargo.toml --release"),
            vec!["cargo-test:cogain-fast"]
        );
        assert_eq!(classify_check_scopes("cd backend && cargo test -p other"), vec!["cargo-test:other"]);
        // Fail ở dạng cd bị xóa bởi pass ở dạng --manifest-path (cùng scope)
        assert!(record_session_check_outcome(&root, "p2", "cd .agent/tools/cogain-fast && cargo test --release", CheckOutcome::Failed).is_none());
        assert!(record_session_check_outcome(&root, "p2", "cargo test --manifest-path .agent/tools/cogain-fast/Cargo.toml", CheckOutcome::Passed).is_none());
        assert!(read_single_session(&root, "p2")["checkFailures"].get("cargo-test:cogain-fast").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn warm_lsp_circuit_is_isolated_per_language() {
        let root = temp_lifecycle_root("warm-circuit-lang");

        // Fail csharp twice -> csharp OPEN, ts stays CLOSED
        record_warm_circuit_lang(&root, "csharp", false, Some("LSP timeout (textDocument/diagnostic)"));
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "HALF_OPEN");
        assert_eq!(check_warm_circuit_lang(&root, "ts")["state"], "CLOSED");

        record_warm_circuit_lang(&root, "csharp", false, Some("LSP timeout (textDocument/diagnostic)"));
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "OPEN");
        assert_eq!(check_warm_circuit_lang(&root, "ts")["state"], "CLOSED");
        assert_eq!(check_warm_circuit_lang(&root, "ts")["failures"], 0);

        // Success on ts must NOT clear csharp OPEN
        record_warm_circuit_lang(&root, "ts", true, None);
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "OPEN");
        assert_eq!(check_warm_circuit_lang(&root, "ts")["state"], "CLOSED");

        // Success on csharp closes csharp cleanly
        record_warm_circuit_lang(&root, "csharp", true, None);
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "CLOSED");
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["failures"], 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn warm_lsp_warming_does_not_trip_breaker_and_ts_survives_csharp_open() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let root = temp_lifecycle_root("warm-lsp-mock");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cs_calls = Arc::new(AtomicUsize::new(0));
        let cs_calls_srv = Arc::clone(&cs_calls);

        let server = std::thread::spawn(move || {
            // Serve 6 requests:
            // 1-2: csharp warming (does not trip breaker)
            // 3-4: mixed batch -> ts ok + csharp warming
            // 5-6: csharp persistent timeout x2 (opens csharp circuit)
            // 7: ts ok while csharp is OPEN (csharp request must NOT even reach server!)
            for _ in 0..7 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body = req_str.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("{}");
                let parsed: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({}));
                assert_eq!(parsed["mode"], "hook", "hook client must send mode=hook");
                let first = parsed["files"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let resp = if first.ends_with(".cs") {
                    let c = cs_calls_srv.fetch_add(1, Ordering::SeqCst);
                    if c < 3 {
                        json!({
                            "ok": false,
                            "checked": 0,
                            "warming": true,
                            "warmingFiles": [first],
                            "cleanFiles": [],
                            "errors": []
                        })
                    } else {
                        json!({
                            "ok": false,
                            "checked": 0,
                            "warming": false,
                            "warmingFiles": [],
                            "cleanFiles": [],
                            "errors": [{
                                "file": first,
                                "line": 0,
                                "severity": "error",
                                "message": "LSP warmup timeout (csharp)"
                            }]
                        })
                    }
                } else {
                    json!({
                        "ok": true,
                        "checked": 1,
                        "warming": false,
                        "warmingFiles": [],
                        "cleanFiles": [first],
                        "errors": []
                    })
                };
                let payload = serde_json::to_string(&resp).unwrap();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(http.as_bytes());
            }
        });

        // 1-2. Two consecutive cold .cs edits return warming=true and keep csharp circuit CLOSED
        for _ in 0..2 {
            let res = query_warm_lsp_check_on_port(&root, port, &["backend/A.cs".to_string()])
                .expect("warming response must not be treated as error");
            assert_eq!(res["warming"], true);
            assert_eq!(res["checked"], 0);
            assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "CLOSED");
            assert_eq!(check_warm_circuit_lang(&root, "csharp")["failures"], 0);
        }

        // 3-4. Mixed edit (.ts + .cs): ts checked cleanly while csharp still warming
        let mixed = query_warm_lsp_check_on_port(
            &root,
            port,
            &["frontend/a.ts".to_string(), "backend/A.cs".to_string()],
        )
        .expect("mixed batch must return ts clean result");
        assert_eq!(mixed["checked"], 1);
        assert_eq!(mixed["cleanFiles"], json!(["frontend/a.ts"]));
        assert_eq!(mixed["warmingFiles"], json!(["backend/A.cs"]));
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "CLOSED");

        // 5-6. Persistent csharp warmup failure x2 opens ONLY csharp breaker
        assert!(query_warm_lsp_check_on_port(&root, port, &["backend/A.cs".to_string()]).is_err());
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "HALF_OPEN");
        assert!(query_warm_lsp_check_on_port(&root, port, &["backend/A.cs".to_string()]).is_err());
        assert_eq!(check_warm_circuit_lang(&root, "csharp")["state"], "OPEN");
        assert_eq!(check_warm_circuit_lang(&root, "ts")["state"], "CLOSED");

        // 7. Mixed batch while csharp OPEN: csharp skipped by breaker, ts STILL checked cleanly!
        let ts_only = query_warm_lsp_check_on_port(
            &root,
            port,
            &["frontend/b.ts".to_string(), "backend/B.cs".to_string()],
        )
        .expect("ts must still succeed when csharp breaker is OPEN");
        assert_eq!(ts_only["checked"], 1);
        assert_eq!(ts_only["cleanFiles"], json!(["frontend/b.ts"]));

        server.join().unwrap();
        assert_eq!(cs_calls.load(Ordering::SeqCst), 5, "OPEN csharp breaker must skip 6th csharp call");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_capture_second_correction_writes_repeated_feedback_and_verify_clears_dirty() {
        let root = temp_lifecycle_root("auto-ratchet");
        let fb_dir = root.join(".planning/errors");
        fs::create_dir_all(&fb_dir).unwrap();
        let fb_file = fb_dir.join("FEEDBACK.jsonl");
        fs::write(&fb_file, "").unwrap();

        reset_session_turn_counters(
            &root,
            "s-ratchet",
            Some("Tôi đã nhắc lần thứ hai không được dùng .uuid() trong Zod 4!"),
        );
        let written = fs::read_to_string(&fb_file).unwrap();
        assert!(
            written.contains("\"repeated\":true") && written.contains("\"user-correction\""),
            "2nd user correction must auto-append repeated=true record: {written}"
        );
        let drained = drain_session_notices(&root, "s-ratchet");
        assert!(
            drained.iter().any(|n| n.contains("[AUTO-RATCHET]")),
            "session must receive [AUTO-RATCHET] notice: {drained:?}"
        );

        assert_eq!(
            classify_check_scope("cogain-fast verify"),
            Some("verify:all".to_string())
        );
        record_session_edit(&root, "s-ratchet", "frontend/hrm/src/a.tsx");
        record_session_check_outcome(&root, "s-ratchet", "cogain-fast verify", CheckOutcome::Passed);
        let sess = read_single_session(&root, "s-ratchet");
        assert_eq!(sess["dirtyFiles"], json!([]));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn proof_cannot_exceed_actual_coverage_and_concurrent_edits_linearizable() {
        let root = temp_lifecycle_root("proof-linear");
        fs::create_dir_all(root.join("frontend/bizdoc/src")).unwrap();
        fs::create_dir_all(root.join("backend/src")).unwrap();
        for i in 0..8 {
            fs::write(root.join(format!("frontend/bizdoc/src/f{i}.tsx")), "export const x = 1;\n").unwrap();
        }
        fs::write(root.join("backend/src/Order.cs"), "public class Order {}\n").unwrap();

        // 1. Out-of-repo brain artifact must NEVER pollute dirtyFiles or trigger concurrent warning
        record_session_edit(&root, "s-brain", "/tmp/external-brain-artifact.md");
        assert_eq!(read_single_session(&root, "s-brain")["dirtyFiles"], json!([]));

        // 2. Linearizability: 8 parallel threads recording distinct edits on the same session must lose 0 updates
        std::thread::scope(|s| {
            for i in 0..8 {
                let r_ref = &root;
                s.spawn(move || {
                    record_session_edit(r_ref, "s-conc", &format!("frontend/bizdoc/src/f{i}.tsx"));
                });
            }
        });
        let conc_sess = read_single_session(&root, "s-conc");
        let dirty_arr = conc_sess["dirtyFiles"].as_array().unwrap();
        assert_eq!(dirty_arr.len(), 8, "concurrent edits must not lose any dirtyFile: {dirty_arr:?}");
        assert_eq!(conc_sess["editRevision"].as_u64(), Some(8));

        // 3. BUG-01: verify --help, verify --ratchets-only, and verify --files f0.tsx must NOT clear f1..f7 or Order.cs!
        record_session_edit(&root, "s-conc", "backend/src/Order.cs");
        record_session_check_outcome(&root, "s-conc", "cogain-fast verify --help", CheckOutcome::Passed);
        record_session_check_outcome(&root, "s-conc", "cogain-fast verify --ratchets-only", CheckOutcome::Passed);
        assert_eq!(read_single_session(&root, "s-conc")["dirtyFiles"].as_array().unwrap().len(), 9);

        record_session_check_outcome(
            &root,
            "s-conc",
            "cogain-fast verify --files frontend/bizdoc/src/f0.tsx",
            CheckOutcome::Passed,
        );
        let rem: Vec<String> = read_single_session(&root, "s-conc")["dirtyFiles"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        assert_eq!(rem.len(), 8, "scoped verify --files f0.tsx must leave the other 8 dirty files intact");
        assert!(!rem.contains(&"frontend/bizdoc/src/f0.tsx".to_string()));
        assert!(rem.contains(&"backend/src/Order.cs".to_string()));

        // 4. BUG-06: normal completion phrase "không thay đổi ngoài phạm vi" must NOT bypass SubagentStop!
        let gate_res = check_subagent_stop_gate(
            &root,
            "frontend-specialist",
            "s-conc",
            "Đã hoàn tất công việc, không thay đổi tệp nào ngoài phạm vi allowed_paths.",
        );
        assert!(
            gate_res.is_some(),
            "normal 'ngoài phạm vi' prose must NOT exempt unchecked dirty files!"
        );
        let blocked_res = check_subagent_stop_gate(
            &root,
            "frontend-specialist",
            "s-conc",
            "[blocked] Thiếu endpoint từ backend.",
        );
        assert!(blocked_res.is_none(), "explicit [blocked] marker must exempt stop gate");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inv_learn_01_scope_dominance_lattice_blocks_downgraded_retest_and_allows_superset() {
        let root = temp_lifecycle_root("inv-learn-01");
        fs::create_dir_all(root.join("frontend")).unwrap();
        fs::write(root.join("frontend/fast-check.sh"), "#!/usr/bin/env bash\nexit 0\n").unwrap();

        // 1. Direct edit of runner script (.sh) by Main blocks Stop until verified
        record_session_edit(&root, "s-dom", "frontend/fast-check.sh");
        let sh_dirty_blk = evaluate_main_stop_gate(&root, "s-dom", "Đã sửa xong script.", false);
        assert!(
            sh_dirty_blk.is_some(),
            "Main editing .sh without running bash -n / script / validate-system must block Stop"
        );
        record_session_check_outcome(
            &root,
            "s-dom",
            "bash -n frontend/fast-check.sh",
            CheckOutcome::Passed,
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã kiểm cú pháp.", false).is_none(),
            "bash -n passing must clear .sh dirty state"
        );

        // 2. Exact replay of 7-app parallel Full Mode failure -> 1-app & --quick downgrades MUST NOT clear RedDebt!
        let cmd_7_full =
            "bash frontend/fast-check.sh --routes bizdoc crm erp helpdesk hrm interactive workflow";
        record_session_check_outcome(&root, "s-dom", cmd_7_full, CheckOutcome::Failed);
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã xong.", false).is_some(),
            "7-app full failure must block Stop"
        );

        // Downgrade A: 1-app --quick
        record_session_check_outcome(
            &root,
            "s-dom",
            "bash frontend/fast-check.sh bizdoc --quick",
            CheckOutcome::Passed,
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã retest 1 app quick.", false).is_some(),
            "1-app --quick MUST NEVER clear 7-app full failure"
        );

        // Downgrade B: 1-app full
        record_session_check_outcome(
            &root,
            "s-dom",
            "bash frontend/fast-check.sh bizdoc",
            CheckOutcome::Passed,
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã retest 1 app full.", false).is_some(),
            "1-app full MUST NEVER clear >=2-app parallel failure"
        );

        // Downgrade C: 7-app --quick (misses full Vite bundler!)
        record_session_check_outcome(
            &root,
            "s-dom",
            "bash frontend/fast-check.sh bizdoc crm erp helpdesk hrm interactive workflow --quick",
            CheckOutcome::Passed,
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã retest 7 app quick.", false).is_some(),
            "7-app --quick MUST NEVER clear 7-app full failure"
        );

        // Downgrade D: --all WITHOUT --routes MUST NOT clear a --routes failure!
        record_session_check_outcome(
            &root,
            "s-dom",
            "bash frontend/fast-check.sh --all",
            CheckOutcome::Passed,
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã chạy --all thiếu --routes.", false).is_some(),
            "--all without --routes MUST NEVER clear a --routes failure"
        );

        // Superset: --all --routes full mode dominates 7-app --routes full mode -> clears RedDebt!
        record_session_check_outcome(
            &root,
            "s-dom",
            "bash frontend/fast-check.sh --all --routes",
            CheckOutcome::Passed,
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-dom", "Đã chạy xanh full --routes toàn bộ.", false).is_none(),
            "--all --routes full mode must dominate and clear 7-app --routes full failure"
        );

        // 3. Backend --leaf vs full build & verify --ratchets-only vs --build dominance
        assert!(!check_scope_dominates(
            "dotnet-build:HR.API.csproj:leaf",
            "dotnet-build:HR.API.csproj"
        ));
        assert!(check_scope_dominates(
            "dotnet-build:HR.API.csproj",
            "dotnet-build:HR.API.csproj:leaf"
        ));
        assert!(!check_scope_dominates("verify:ratchets", "verify:all:build"));
        assert!(!check_scope_dominates("verify:all", "verify:all:build"));
        assert!(check_scope_dominates("verify:all:build", "verify:files:build"));
        assert_eq!(
            classify_check_scope("cogain-fast gitlab-mr verify-gate --target develop"),
            Some("mr-gate:compile".to_string())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inv_learn_02_boilerplate_immune_correction_and_cross_session_sibling_repair() {
        let root = temp_lifecycle_root("inv-learn-02");
        let fb_dir = root.join(".planning/errors");
        fs::create_dir_all(&fb_dir).unwrap();
        let fb_file = fb_dir.join("FEEDBACK.jsonl");
        fs::write(&fb_file, "").unwrap();
        fs::create_dir_all(root.join("frontend")).unwrap();
        fs::write(root.join("frontend/fast-check.sh"), "#!/usr/bin/env bash\n").unwrap();

        // 1. Negative corpus (including exact FB-20261215-04 100x boilerplate!) -> 0% false positive
        let negatives = [
            "đề xuất ổn. mục tiêu là refactor ổn định lại nên cần rà soát lại luôn nhé. Hãy diễn đạt lại mục tiêu thực sự của tôi bằng ngôn ngữ của bạn.\nTôi tin rằng có thể đạt được kết quả tốt hơn hiện tại 100 lần.\nNếu tôi phải sửa bạn lần thứ hai vì cùng một vấn đề, hãy tìm cách biến lời sửa đó thành một cơ chế kiểm tra tự động.",
            "bạn tiếp tục nghiên cứu sâu [pre-mr-compile-gate] Kiểm tra biên dịch cô lập cho commit 35853352. Nếu tôi phải sửa bạn lần thứ hai vì cùng một vấn đề, hãy tìm cách biến lời sửa đó thành một cơ chế kiểm tra tự động.",
            "gọi 1 phiên omp astra review sâu cấp độ để tối ưu điên rồ đột phá",
            "đồng bộ về worktree chính giúp tôi",
            "Tạo API quản lý phiếu điều chỉnh lương nhân viên và kiểm tra lỗi đầu vào",
        ];
        for neg in negatives {
            assert!(
                detect_repeated_correction_key(neg, &[]).is_none(),
                "Boilerplate/normal prompt must NOT trigger false positive: {neg}"
            );
        }

        // 2. Positive corpus (real user critiques) -> 100% captured
        let positives = [
            "Edit: frontend/fast-check.sh\nmày sửa sao mà có lỗi này 1 phiên khác đang làm phải sửa cho mày nè? mày có trhwjc sự test không?",
            "vấn đề nó nằm ở việc học liên tục tôi không muốn xuất hiện lỗi như vậy nữa đâu nehs",
            "trong export của hồ sơ công / nhân viên hình như đang làm quá đà. trước đó tôi chỉ nói là gom hồ sơ sức khoẻ đào tạo vào thôi.",
            "Tôi nhìn vô nha. mấy phiên gần đây gần như là thường xuyên gặp lỗi khi giao việc như này luôn.",
        ];
        for pos in positives {
            assert!(
                detect_repeated_correction_key(pos, &[]).is_some(),
                "Real user correction MUST be detected: {pos}"
            );
        }

        // 3. Cross-Session Sibling Repair: mặc định KHÔNG tự đầu độc FEEDBACK.jsonl (chỉ ghi friction ISO-8601)
        record_session_edit(&root, "agy-origin", "frontend/fast-check.sh");
        record_session_check_outcome(
            &root,
            "omp-sibling",
            "bash frontend/fast-check.sh --routes workflow helpdesk",
            CheckOutcome::Failed,
        );
        record_session_edit(&root, "omp-sibling", "frontend/fast-check.sh");

        let (recs_after_escape, _) = crate::error_log::read_feedback_records_pub(&fb_file).unwrap();
        assert_eq!(
            recs_after_escape.len(),
            0,
            "Sibling iterative edit must NOT auto-poison FEEDBACK.jsonl by default"
        );
        let fric_raw = fs::read_to_string(root.join(".agent/reports/agent-friction.jsonl")).unwrap();
        assert!(
            fric_raw.contains("escaped-sibling-repair:frontend-fast-check-sh")
                && fric_raw.contains("T")
                && fric_raw.contains("Z\""),
            "Friction entry must record standardized ISO-8601 UTC timestamp: {fric_raw}"
        );

        // Curated `feedback add` ghi chính xác bản ghi thực chất
        let rc = crate::error_log::run_feedback(&[
            "add".to_string(),
            "--source".to_string(),
            "user-correction".to_string(),
            "--path".to_string(),
            "frontend/fast-check.sh".to_string(),
            "--invariant".to_string(),
            "shell-errexit-tail-trap".to_string(),
            "--repeated".to_string(),
            "--symptom".to_string(),
            "Hàm remove_active_pid kết thúc bằng [ ] && dưới set -e".to_string(),
            "--expected".to_string(),
            "Cấm kết thúc hàm shell bằng [ ] && dưới set -e".to_string(),
            "--root".to_string(),
            root.to_string_lossy().to_string(),
        ]);
        assert_eq!(rc, 0);
        let (recs_coalesced, _) = crate::error_log::read_feedback_records_pub(&fb_file).unwrap();
        assert_eq!(recs_coalesced.len(), 1);
        assert_eq!(
            recs_coalesced[0]["recurrence_key"],
            json!("shell-errexit-tail-trap")
        );
        assert_eq!(recs_coalesced[0]["repeated"], json!(true));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tla_proven_parallel_hooks_never_lose_dirty_files_or_red_debt_and_default_build_does_not_dominate() {
        let root = temp_lifecycle_root("tla-parallel-hooks");
        fs::create_dir_all(root.join("frontend/bizdoc/src")).unwrap();
        for idx in 0..8 {
            let f = format!("frontend/bizdoc/src/Comp{idx}.tsx");
            fs::write(root.join(&f), "export const x = 1;\n").unwrap();
        }

        // 1. Default `fast-build.sh` (0-arg changed mode) MUST NEVER clear explicit `.csproj` failure!
        assert!(
            !check_scope_dominates("dotnet-build:default", "dotnet-build:HR.API.csproj"),
            "InvNoLostRedDebt: dotnet-build:default must never erase dotnet-build:HR.API.csproj"
        );
        assert!(
            check_scope_dominates("dotnet-build:CogainSolution.sln", "dotnet-build:HR.API.csproj"),
            "Explicit .sln build dominates individual .csproj"
        );

        // 2. 16 concurrent threads hammering update_steps + continuation + dispatch + edits + failing checks simultaneously
        std::thread::scope(|sc| {
            for idx in 0..8 {
                let r = &root;
                sc.spawn(move || {
                    record_session_edit(r, "s-tla", &format!("frontend/bizdoc/src/Comp{idx}.tsx"));
                    record_session_check_outcome(
                        r,
                        "s-tla",
                        &format!("dotnet build backend/src/Services/S{idx}/S{idx}.API.csproj"),
                        CheckOutcome::Failed,
                    );
                });
                sc.spawn(move || {
                    for step in 0..10 {
                        update_session_todo_state(r, "s-tla", step % 4);
                        arm_session_continuation(r, "s-tla", step % 2 == 0);
                        record_session_dispatch(r, "s-tla", "backend-specialist", None);
                    }
                });
            }
        });

        let sess = read_single_session(&root, "s-tla");
        let dirty = sess["dirtyFiles"].as_array().unwrap();
        let cf = sess["checkFailures"].as_object().unwrap();
        assert_eq!(
            dirty.len(),
            8,
            "InvStopGateSoundness: parallel update_steps must lose 0 dirtyFiles, got {dirty:?}"
        );
        assert_eq!(
            cf.len(),
            8,
            "InvNoLostRedDebt: parallel update_steps must lose 0 checkFailures, got {cf:?}"
        );
        assert!(
            evaluate_main_stop_gate(&root, "s-tla", "Đã xong.", false).is_some(),
            "InvStopGateSoundness: Stop gate MUST block!"
        );

        // 3. Ad-hoc script detector ignores quoted `--symptom "...node -e..."` while catching real `node --input-type=module -e`
        assert!(!clause_is_adhoc_inline_script(
            r#"cogain-fast feedback add --symptom "chạy node -e 2.72s thay vì Rust""#
        ));
        assert!(clause_is_adhoc_inline_script(
            r#"node --input-type=module -e 'import {scan} from "./check.mjs"'"#
        ));
        assert!(clause_is_adhoc_inline_script(r#"python3 -c "print(1)""#));

        // 4. Concurrent feature edit WITHOUT checkFailures must NOT create false-positive escaped-sibling-repair!
        let fb_dir = root.join(".planning/errors");
        fs::create_dir_all(&fb_dir).unwrap();
        let fb_file = fb_dir.join("FEEDBACK.jsonl");
        fs::write(&fb_file, "").unwrap();
        record_session_edit(&root, "feat-a", "frontend/bizdoc/src/Comp0.tsx");
        record_session_edit(&root, "feat-b", "frontend/bizdoc/src/Comp0.tsx");
        let (recs, _) = crate::error_log::read_feedback_records_pub(&fb_file).unwrap();
        assert!(
            recs.is_empty(),
            "Concurrent feature overlap with 0 checkFailures must NOT pollute FEEDBACK.jsonl: {recs:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fe_check_without_routes_never_dominates_routes_failure_and_proof_ledger_unblocks_stop_gate() {
        let root = temp_lifecycle_root("routes-and-proof");
        // 1. Scope dominance: fe-check:hrm:full (no --routes) MUST NOT dominate fe-check:hrm:full:routes
        assert_eq!(
            classify_check_scope("bash frontend/fast-check.sh --routes hrm"),
            Some("fe-check:hrm:full:routes".to_string())
        );
        assert_eq!(
            classify_check_scope("cogain-fast check-fe --routes hrm"),
            Some("fe-check:hrm:full:routes".to_string())
        );
        assert!(
            !check_scope_dominates("fe-check:hrm:full", "fe-check:hrm:full:routes"),
            "check without --routes must NEVER clear a --routes failure"
        );
        assert!(
            check_scope_dominates("fe-check:hrm:full:routes", "fe-check:hrm:full"),
            "check WITH --routes MUST dominate a non-routes check"
        );
        assert!(
            !check_scope_dominates("fe-check:all:full", "fe-check:hrm:full:routes"),
            "--all without --routes must NEVER dominate :routes failure"
        );
        assert!(
            check_scope_dominates("fe-check:all:full:routes", "fe-check:hrm:full:routes"),
            "--all --routes MUST dominate single-app :routes failure"
        );

        // 2. Content-Hash Proof Ledger unblocks stop-gate even when session dirtyFiles wasn't cleared
        //    AND immediately re-blocks after a 1-byte file edit!
        let f_rel = "frontend/bizdoc/src/proof_demo.tsx";
        let f_abs = root.join(f_rel);
        fs::create_dir_all(f_abs.parent().unwrap()).unwrap();
        fs::write(&f_abs, "export const a = 1;\n").unwrap();
        record_session_edit(&root, "s-proof", f_rel);
        assert!(
            evaluate_main_stop_gate(&root, "s-proof", "Đã xong.", false).is_some(),
            "dirty file with no proof must block stop-gate"
        );

        let hashes = crate::verification_evidence::compute_file_hashes(&root, &[f_rel.to_string()]);
        let rec = crate::verification_evidence::ProofRecord::passed(
            &root,
            crate::verification_evidence::CheckKind::FileDiagnostics,
            "lsp-cli",
            "test-tc",
            hashes,
            vec!["frontend/bizdoc/".to_string()],
        );
        let _ = crate::verification_evidence::append_proof_record(&root, &rec);
        assert!(
            evaluate_main_stop_gate(&root, "s-proof", "Đã xong.", false).is_none(),
            "matching SHA-256 ProofRecord must unblock stop-gate automatically"
        );

        // Mutate 1 byte on disk -> hash mismatch -> stop-gate MUST block again!
        fs::write(&f_abs, "export const a = 2;\n").unwrap();
        assert!(
            evaluate_main_stop_gate(&root, "s-proof", "Đã xong.", false).is_some(),
            "1-byte edit invalidating SHA-256 proof MUST re-block stop-gate immediately"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hints_office_reader_and_tracks_raw_search_streak() {
        let root = std::env::temp_dir().join(format!(
            "cogain-search-office-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".agent/reports")).unwrap();

        // 1. python3 -c reading .xlsx hints `cogain-fast run office`
        let office_hint = record_session_check_outcome(
            &root,
            "s-office",
            "python3 -c \"import zipfile; z = zipfile.ZipFile('test.xlsx')\"",
            CheckOutcome::Passed,
        )
        .expect("office inline script must emit hint");
        assert!(
            office_hint.contains("cogain-fast run office"),
            "unexpected hint: {office_hint}"
        );

        // 2. Raw search streak triggers once on 4th consecutive rg/find, resets on cogain-fast
        for i in 0..3 {
            assert!(
                record_session_check_outcome(&root, "s-srch", &format!("rg Foo{i} backend/"), CheckOutcome::Passed)
                    .is_none()
            );
        }
        // Reset via cogain-fast command -> next 3 rg calls still do not trigger
        assert!(record_session_check_outcome(&root, "s-srch", "cogain-fast check system", CheckOutcome::Passed).is_none());
        for i in 0..3 {
            assert!(
                record_session_check_outcome(&root, "s-srch", &format!("find backend/ -name '*Bar{i}*'"), CheckOutcome::Passed)
                    .is_none()
            );
        }
        // 4th consecutive raw search triggers [KIT-ACCEL] once
        let streak_hint = record_session_check_outcome(&root, "s-srch", "rg Baz frontend/", CheckOutcome::Passed)
            .expect("4th consecutive raw search must emit [KIT-ACCEL]");
        assert!(streak_hint.contains("[KIT-ACCEL]") && streak_hint.contains("cogain-lsp symbols"));
        // 5th does not spam
        assert!(record_session_check_outcome(&root, "s-srch", "rg Qux frontend/", CheckOutcome::Passed).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    /// Đếm nguyên tử: 8 luồng gọi gate song song (mỗi luồng 10 lần) không làm mất lần đếm nào.
    #[test]
    fn main_search_count_is_atomic_under_parallel_hooks() {
        let root = temp_lifecycle_root("main-search-parallel");
        let sid = "s-main-parallel";
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let root = root.clone();
                std::thread::spawn(move || {
                    for _ in 0..10 {
                        search_pressure_gate(&root, sid, "main", "grep", &Value::Null);
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().expect("luồng đếm không được panic");
        }
        let count = read_single_session(&root, sid).get(SEARCH_PRESSURE_COUNT_KEY).and_then(|v| v.as_u64());
        assert_eq!(count, Some(80), "80 lệnh song song phải được đếm đủ");
        let _ = fs::remove_dir_all(&root);
    }

    /// Architect không có cổng dò: mọi lệnh dò (kể cả bash/grep) không bị đếm, nhắc hay chặn.
    #[test]
    fn architect_has_no_search_pressure_gate() {
        let root = temp_lifecycle_root("architect-no-search-gate");
        let sid = "s-architect-no-gate";
        for tool in ["grep", "glob", "bash", "run_command", "read"] {
            for _ in 0..20 {
                assert!(search_pressure_gate(&root, sid, "architect", tool, &Value::Null).is_none());
            }
        }
        assert!(search_pressure_nudge(&root, sid).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn repeated_correction_key_infers_ux_id_before_path_stem() {
        // Có mã UX-* tường minh: thắng cả tên tệp đang mở.
        let bound = vec!["frontend/hrm/src/leave-form.tsx".to_string()];
        assert_eq!(
            detect_repeated_correction_key("Tôi đã nhắc lại UX-TBL-09 ở bảng con", &bound).as_deref(),
            Some("UX-TBL-09")
        );
        // Không có mã: suy từ chủ đề, không phân biệt dấu.
        assert_eq!(
            detect_repeated_correction_key("lại bị nhảy bố cục ở form nghỉ phép, tôi đã nhắc rồi", &[]).as_deref(),
            Some("UX-FRM-05")
        );
        // Chủ đề UX thắng nhánh `test`, nhưng không có chủ đề UX thì vẫn rơi về `test`.
        assert_eq!(
            detect_repeated_correction_key("chưa test thật, tooltip lại sai", &[]).as_deref(),
            Some("UX-OVL-07")
        );
        assert_eq!(
            detect_repeated_correction_key("chưa test thật, lỗi cũ quay lại", &[]).as_deref(),
            Some("auto-missing-verification")
        );
    }

    #[test]
    fn repeated_correction_key_folds_vietnamese_and_stop_gate_blocks_open_repeated_debt() {
        let root = temp_lifecycle_root("repeated-debt-gate");
        let fb_dir = root.join(".planning/errors");
        fs::create_dir_all(&fb_dir).unwrap();
        fs::create_dir_all(root.join("frontend/hrm/src")).unwrap();
        fs::write(root.join("frontend/hrm/src/demo.tsx"), "export const x = 1;\n").unwrap();

        // 1. Key chuẩn hóa: không sinh rác không dấu bị cắt chữ như `ca-h-s`
        let key_export = detect_repeated_correction_key(
            "trong export của hồ sơ công nhân viên trước đó tôi đã nói rồi",
            &[],
        )
        .unwrap();
        assert_eq!(key_export, "auto-excel-export");
        let key_vi = detect_repeated_correction_key(
            "Tôi đã nhắc không làm mất dữ liệu bảng con",
            &[],
        )
        .unwrap();
        assert!(
            key_vi.starts_with("auto-") && !key_vi.contains("kh-ng") && key_vi.contains("du-lieu"),
            "must fold Vietnamese cleanly: {key_vi}"
        );

        // 2. Open repeated feedback giao dirtyFiles -> evaluate_main_stop_gate PHẢI chặn
        fs::write(
            fb_dir.join("FEEDBACK.jsonl"),
            serde_json::json!({
                "v": 1,
                "id": "FB-20261221-01",
                "at": "2026-12-21T01:00:00Z",
                "source": "user-correction",
                "escaped": true,
                "repeated": true,
                "recurrence_key": "rk-demo-debt",
                "scope": { "paths": ["frontend/hrm/src/demo.tsx"], "archetype": null },
                "symptom": "Lặp lỗi cũ",
                "status": "triaged"
            })
            .to_string()
                + "\n",
        )
        .unwrap();
        record_session_edit(&root, "s-debt", "frontend/hrm/src/demo.tsx");
        let proof = crate::verification_evidence::ProofRecord::passed(
            &root,
            crate::verification_evidence::CheckKind::FileDiagnostics,
            "hrm",
            "tc-1",
            crate::verification_evidence::compute_file_hashes(&root, &["frontend/hrm/src/demo.tsx".into()]),
            vec!["frontend/hrm/".into()],
        );
        crate::verification_evidence::append_proof_record(&root, &proof).unwrap();
        let blk = evaluate_main_stop_gate(&root, "s-debt", "Xong rồi.", false);
        assert!(
            blk.as_deref().is_some_and(|s| s.contains("FB-20261221-01")),
            "open/triaged repeated feedback overlapping dirty file must block stop gate: {blk:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }
}

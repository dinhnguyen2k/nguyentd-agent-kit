use crate::common::{
    canonical_json, collect_files, resolve_target_root, sha256_hex, to_posix_rel, EXIT_FAIL,
    EXIT_OK, EXIT_POLICY_DENY,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const TASK_CONTRACT_V1_REQUIRED_FIELDS: &[&str] = &[
    "contract_version",
    "task_id",
    "role",
    "scope_files",
    "shared_read_paths",
    "allowed_tools",
    "expected_checks",
    "acceptance",
    "verification_mode",
];

pub const TASK_CONTRACT_V2_REQUIRED_FIELDS: &[&str] = &[
    "contract_version",
    "task_id",
    "slice_id",
    "lifecycle_ref",
    "goal",
    "mode",
    "owner",
    "allowed_paths",
    "source_paths",
    "acceptance",
    "dependencies",
    "permitted_checks",
    "stop_conditions",
];

fn normalize_slash(s: &str) -> String {
    s.replace('\\', "/").trim().to_string()
}

pub fn normalize_repo_path(root: &Path, raw: &str) -> Result<String, String> {
    let clean = normalize_slash(raw);
    if clean.is_empty() {
        return Err("Đường dẫn rỗng".to_string());
    }
    let abs = if Path::new(&clean).is_absolute() {
        PathBuf::from(&clean)
    } else {
        root.join(&clean)
    };
    let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut existing = abs.clone();
    let mut suffix = Vec::new();
    while !existing.exists() {
        if let Some(name) = existing.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        if !existing.pop() {
            break;
        }
    }
    let mut abs_canon = fs::canonicalize(&existing).unwrap_or(existing);
    for seg in suffix.into_iter().rev() {
        abs_canon.push(seg);
    }
    let rel = to_posix_rel(&root_canon, &abs_canon);
    if rel.starts_with("..") || Path::new(&rel).is_absolute() {
        return Err(format!("Đường dẫn vượt ra ngoài repo: {raw}"));
    }
    Ok(rel.trim_start_matches("./").to_string())
}

fn is_shared_read_allowed(rel: &str) -> bool {
    rel.starts_with(".agent/") || rel.ends_with(".md") || rel.ends_with(".json")
}

pub fn validate_contract_schema(contract: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(obj) = contract.as_object() else {
        errors.push("task-contract phải là JSON object".to_string());
        return errors;
    };
    let is_v2 = obj.contains_key("owner")
        || obj.contains_key("allowed_paths")
        || obj.contains_key("lifecycle_ref")
        || obj.contains_key("permitted_checks");
    let required = if is_v2 {
        TASK_CONTRACT_V2_REQUIRED_FIELDS
    } else {
        TASK_CONTRACT_V1_REQUIRED_FIELDS
    };
    for field in required {
        if !obj.contains_key(*field) {
            errors.push(format!("Thiếu trường bắt buộc `{field}` trong task-contract"));
        }
    }
    if let Some(ver) = obj.get("contract_version") {
        let valid_v = ver.as_u64() == Some(1) || ver.as_u64() == Some(2) || ver.as_str().is_some();
        if !valid_v {
            errors.push("`contract_version` không hợp lệ".to_string());
        }
    }
    for arr_field in [
        "scope_files",
        "shared_read_paths",
        "allowed_tools",
        "expected_checks",
        "allowed_paths",
        "source_paths",
        "dependencies",
        "permitted_checks",
        "stop_conditions",
    ] {
        if let Some(v) = obj.get(arr_field) {
            if !v.is_array() {
                errors.push(format!("`{arr_field}` phải là mảng"));
            }
        }
    }
    if is_v2 {
        if let Some(acc) = obj.get("acceptance") {
            if !acc.is_array() && !acc.is_string() {
                errors.push("`acceptance` phải là mảng hoặc chuỗi".to_string());
            }
        }
    }
    if let Some(shared) = obj.get("shared_read_paths").and_then(|v| v.as_array()) {
        for item in shared {
            if let Some(s) = item.as_str() {
                let norm = normalize_slash(s).trim_start_matches("./").to_string();
                if !is_shared_read_allowed(&norm) {
                    errors.push(format!(
                        "`shared_read_paths` chỉ cho phép `.agent/**`, `*.md`, `*.json`: `{s}`"
                    ));
                }
            }
        }
    }
    errors
}

fn extract_task_contract_json(raw_text: &str, trimmed_path: &str) -> Result<Value, String> {
    if trimmed_path.ends_with(".json") || raw_text.trim_start().starts_with('{') {
        return serde_json::from_str::<Value>(raw_text)
            .map_err(|e| format!("Lỗi parse JSON task-contract `{trimmed_path}`: {e}"));
    }
    let fence_re =
        Regex::new(r"(?ms)^```(?:json[^\n]*|task-contract)?\r?\n(.*?)^```[ \t]*\r?$").unwrap();
    for cap in fence_re.captures_iter(raw_text) {
        let block = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if !block.contains("contract_version") && !block.contains("task_id") {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(block) {
            if v.get("contract_version").is_some() || v.get("task_id").is_some() {
                return Ok(v);
            }
        }
    }
    Err(format!(
        "Không tìm thấy fenced JSON block task-contract hợp lệ trong `{trimmed_path}`"
    ))
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct TaskContract {
    pub raw: Value,
    pub task_id: String,
    pub slice_id: String,
    pub contract_ref: String,
    pub contract_version: Value,
    pub role: String,
    pub verification_mode: String,
    pub scope_files: Vec<String>,
    pub shared_read_paths: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub expected_checks: Vec<String>,
    pub source_paths: Vec<String>,
    pub contract_hash: String,
    pub lifecycle_hash: String,
}

impl TaskContract {
    pub fn to_subject_json(&self, identity: &Value) -> Value {
        let mut obj = Map::new();
        obj.insert("task_id".to_string(), json!(self.task_id));
        obj.insert("slice_id".to_string(), json!(self.slice_id));
        obj.insert("contract_ref".to_string(), json!(self.contract_ref));
        obj.insert("contract_version".to_string(), self.contract_version.clone());
        obj.insert("contract_hash".to_string(), json!(self.contract_hash));
        obj.insert("lifecycle_hash".to_string(), json!(self.lifecycle_hash));
        if let Some(m) = identity.as_object() {
            for (k, v) in m {
                obj.insert(k.clone(), v.clone());
            }
        }
        Value::Object(obj)
    }
}

fn string_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(|s| normalize_slash(s).trim_start_matches("./").to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn read_task_contract(root: &Path, contract_path: &str) -> Result<TaskContract, String> {
    let rel = normalize_repo_path(root, contract_path)?;
    let abs = root.join(&rel);
    let raw_text = fs::read_to_string(&abs)
        .map_err(|e| format!("Không đọc được task contract `{rel}`: {e}"))?;
    let val = extract_task_contract_json(&raw_text, &rel)?;
    let schema_errs = validate_contract_schema(&val);
    if !schema_errs.is_empty() {
        return Err(schema_errs.join("; "));
    }

    let task_id = val.get("task_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let slice_id = val
        .get("slice_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            Path::new(&rel)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&task_id)
                .to_string()
        });
    let role = val
        .get("owner")
        .or_else(|| val.get("role"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let verification_mode = val
        .get("verification_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("verifier-subagent")
        .to_string();
    let contract_version = val.get("contract_version").cloned().unwrap_or(json!(1));
    let allowed_paths_v = string_vec(val.get("allowed_paths"));
    let scope_files = if !allowed_paths_v.is_empty() {
        allowed_paths_v
    } else {
        string_vec(val.get("scope_files"))
    };
    let shared_read_paths = string_vec(val.get("shared_read_paths"));
    let allowed_tools = string_vec(val.get("allowed_tools"));
    let permitted_checks_v = string_vec(val.get("permitted_checks"));
    let expected_checks = if !permitted_checks_v.is_empty() {
        permitted_checks_v
    } else {
        string_vec(val.get("expected_checks"))
    };

    let mut source_set: BTreeSet<String> = BTreeSet::new();
    for p in string_vec(val.get("source_paths")) {
        source_set.insert(p);
    }
    for p in &scope_files {
        source_set.insert(p.clone());
    }
    for p in &shared_read_paths {
        source_set.insert(p.clone());
    }
    let source_paths: Vec<String> = source_set.into_iter().collect();

    let contract_hash = sha256_hex(canonical_json(&val).as_bytes());
    let lifecycle = read_task_lifecycle(&raw_text);
    let lifecycle_hash = sha256_hex(canonical_json(&lifecycle).as_bytes());

    Ok(TaskContract {
        raw: val,
        task_id,
        slice_id,
        contract_ref: rel,
        contract_version,
        role,
        verification_mode,
        scope_files,
        shared_read_paths,
        allowed_tools,
        expected_checks,
        source_paths,
        contract_hash,
        lifecycle_hash,
    })
}

pub fn read_task_lifecycle(raw_text: &str) -> Value {
    let fence_re = Regex::new(r"(?ms)^```(?:json[^\n]*)?\r?\n(.*?)^```[ \t]*\r?$").unwrap();
    for cap in fence_re.captures_iter(raw_text) {
        let block = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if let Ok(v) = serde_json::from_str::<Value>(block) {
            if v.get("lifecycle").is_some()
                || v.get("state").is_some()
                || v.get("superseded_by").is_some()
                || v.get("status").is_some()
            {
                if v.get("contract_version").is_none() {
                    return v;
                }
            }
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(raw_text) {
        if let Some(lc) = v.get("lifecycle") {
            return lc.clone();
        }
    }
    json!({ "status": "active" })
}

#[allow(dead_code)]
pub fn read_legacy_evidence(root: &Path, evidence_rel: &str) -> Option<Value> {
    let rel = normalize_repo_path(root, evidence_rel).ok()?;
    let abs = root.join(&rel);
    let raw = fs::read_to_string(&abs).ok()?;
    serde_json::from_str::<Value>(&raw).ok()
}

pub fn derive_task_manifest(contract: &TaskContract) -> Value {
    json!({
        "manifest_version": 2,
        "task_id": contract.task_id,
        "slice_id": contract.slice_id,
        "contract_ref": contract.contract_ref,
        "contract_version": contract.contract_version,
        "contract_hash": contract.contract_hash,
        "lifecycle_hash": contract.lifecycle_hash,
        "role": contract.role,
        "verification_mode": contract.verification_mode,
        "scope_files": contract.scope_files,
        "shared_read_paths": contract.shared_read_paths,
        "allowed_tools": contract.allowed_tools,
        "expected_checks": contract.expected_checks,
        "source_paths": contract.source_paths,
    })
}

fn git_repo_and_worktree_ids(root: &Path) -> (String, String) {
    let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let common_raw = Command::new("git")
        .args(["-C", &root_canon.to_string_lossy(), "rev-parse", "--git-common-dir"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| ".git".to_string());
    let common_abs = if Path::new(&common_raw).is_absolute() {
        PathBuf::from(&common_raw)
    } else {
        root_canon.join(&common_raw)
    };
    let common_canon = fs::canonicalize(&common_abs).unwrap_or(common_abs);

    let wt_raw = Command::new("git")
        .args(["-C", &root_canon.to_string_lossy(), "rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let wt_canon = wt_raw
        .map(PathBuf::from)
        .and_then(|p| fs::canonicalize(&p).ok())
        .unwrap_or(root_canon);

    (
        sha256_hex(common_canon.to_string_lossy().as_bytes()),
        sha256_hex(wt_canon.to_string_lossy().as_bytes()),
    )
}

fn hash_file_entry(root: &Path, rel: &str) -> Value {
    let abs = root.join(rel);
    match fs::symlink_metadata(&abs) {
        Err(_) => json!({ "path": rel, "kind": "deleted" }),
        Ok(md) => {
            if md.file_type().is_symlink() {
                let target = fs::read_link(&abs)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                json!({ "path": rel, "kind": "symlink", "target": target })
            } else if md.is_file() {
                let executable = (md.permissions().mode() & 0o111) != 0;
                let hash = fs::read(&abs)
                    .map(|b| sha256_hex(&b))
                    .unwrap_or_default();
                json!({
                    "path": rel,
                    "kind": "file",
                    "executable": executable,
                    "hash": hash
                })
            } else {
                json!({ "path": rel, "kind": "other" })
            }
        }
    }
}

pub fn compute_source_snapshot(
    root: &Path,
    source_paths: &[String],
    explicit_files: Option<&[String]>,
) -> Value {
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut sp_sorted: Vec<String> = source_paths
        .iter()
        .map(|s| normalize_slash(s).trim_start_matches("./").to_string())
        .filter(|s| !s.is_empty())
        .collect();
    sp_sorted.sort();
    sp_sorted.dedup();

    if let Some(ex) = explicit_files {
        for f in ex {
            let n = normalize_slash(f).trim_start_matches("./").to_string();
            if !n.is_empty() {
                files.insert(n);
            }
        }
    } else {
        for sp in &sp_sorted {
            let abs = root.join(sp);
            if abs.is_dir() {
                for f in collect_files(&abs, &[], true) {
                    files.insert(to_posix_rel(root, &f));
                }
            } else {
                files.insert(sp.clone());
            }
        }
    }

    let entries: Vec<Value> = files.iter().map(|rel| hash_file_entry(root, rel)).collect();
    let payload = json!({
        "source_paths": sp_sorted,
        "entries": entries,
    });
    let fingerprint = sha256_hex(canonical_json(&payload).as_bytes());
    json!({
        "source_fingerprint": fingerprint,
        "source_paths": sp_sorted,
        "entries": entries,
    })
}

pub fn compute_source_identity(
    root: &Path,
    source_paths: &[String],
    explicit_files: Option<&[String]>,
) -> Value {
    let (repo_id, worktree_id) = git_repo_and_worktree_ids(root);
    let snap = compute_source_snapshot(root, source_paths, explicit_files);
    json!({
        "repo_id": repo_id,
        "worktree_id": worktree_id,
        "source_fingerprint": snap["source_fingerprint"],
        "source_paths": snap["source_paths"],
    })
}

pub fn gate_state_path(root: &Path, subject_or_contract_hash: &Value) -> PathBuf {
    let key = subject_or_contract_hash
        .get("contract_hash")
        .or_else(|| subject_or_contract_hash.get("task_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let clean: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    root.join(".agent/scratch/.runtime/task-gates")
        .join(format!("{clean}.json"))
}

pub fn update_gate_state<F, R>(state_path: &Path, initial: Option<Value>, f: F) -> Result<R, String>
where
    F: FnOnce(&mut Value) -> Result<R, String>,
{
    let lock_file = state_path.with_extension("json.lockfile");
    let _guard = crate::common::acquire_file_lock(&lock_file, 3_000, 30_000)?;

    let mut current: Value = match fs::read_to_string(state_path) {
        Ok(s) => serde_json::from_str(&s)
            .map_err(|e| format!("Corrupt gate state JSON {}: {e}", state_path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            initial.unwrap_or_else(|| json!({}))
        }
        Err(e) => return Err(format!("Read gate state {}: {e}", state_path.display())),
    };
    let r = f(&mut current)?;
    let mut payload = serde_json::to_vec_pretty(&current).map_err(|e| e.to_string())?;
    payload.push(b'\n');
    crate::common::atomic_write_bytes(state_path, &payload)?;
    Ok(r)
}

#[allow(dead_code)]
pub fn capture_task_dispatch(
    root: &Path,
    contract_path: &str,
    dispatcher: &str,
) -> Result<Value, String> {
    let contract = read_task_contract(root, contract_path)?;
    let identity = compute_source_identity(root, &contract.source_paths, None);
    let subj = contract.to_subject_json(&identity);
    let spath = gate_state_path(root, &subj);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    update_gate_state(&spath, Some(json!({})), |state| {
        if !state.is_object() {
            *state = json!({});
        }
        let dispatches = state
            .as_object_mut()
            .unwrap()
            .entry("dispatches")
            .or_insert_with(|| json!([]));
        if let Some(arr) = dispatches.as_array_mut() {
            arr.push(json!({
                "dispatcher": dispatcher,
                "captured_at": ts,
                "contract_ref": contract.contract_ref,
                "contract_hash": contract.contract_hash,
                "source_fingerprint": identity["source_fingerprint"]
            }));
        }
        state["last_subject"] = subj.clone();
        Ok(subj.clone())
    })
}

pub fn freeze_task_set(root: &Path, contract_paths: &[String]) -> Result<Value, String> {
    let mut subjects = Vec::new();
    let mut union_paths: BTreeSet<String> = BTreeSet::new();
    for cp in contract_paths {
        let c = read_task_contract(root, cp)?;
        let id = compute_source_identity(root, &c.source_paths, None);
        for p in &c.source_paths {
            union_paths.insert(p.clone());
        }
        subjects.push(c.to_subject_json(&id));
    }
    subjects.sort_by(|a, b| {
        a["slice_id"]
            .as_str()
            .unwrap_or("")
            .cmp(b["slice_id"].as_str().unwrap_or(""))
            .then_with(|| {
                a["contract_ref"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["contract_ref"].as_str().unwrap_or(""))
            })
    });
    // Ensure unique slice_ids
    let mut seen_slices = BTreeSet::new();
    for s in &subjects {
        let sid = s["slice_id"].as_str().unwrap_or("").to_string();
        if !seen_slices.insert(sid.clone()) {
            return Err(format!("Trùng `slice_id` trong task set: `{sid}`"));
        }
    }
    let union_vec: Vec<String> = union_paths.into_iter().collect();
    let union_id = compute_source_identity(root, &union_vec, None);
    let frozen = json!({
        "freeze_version": 2,
        "subjects": subjects,
        "source_union": {
            "source_fingerprint": union_id["source_fingerprint"],
            "source_paths": union_vec
        }
    });
    if let Some(first) = frozen["subjects"].as_array().and_then(|a| a.first()) {
        let sp = gate_state_path(root, first);
        let frozen_copy = frozen.clone();
        update_gate_state(&sp, Some(json!({})), |state| {
            state["frozen_set"] = frozen_copy;
            Ok(())
        })?;
    }
    Ok(frozen)
}

pub fn verify_frozen_task_set(
    root: &Path,
    contract_paths: &[String],
    expected_before: Option<&Value>,
) -> Result<Value, String> {
    let mut subjects = Vec::new();
    let mut union_paths: BTreeSet<String> = BTreeSet::new();
    for cp in contract_paths {
        let c = read_task_contract(root, cp)?;
        let id = compute_source_identity(root, &c.source_paths, None);
        for p in &c.source_paths {
            union_paths.insert(p.clone());
        }
        subjects.push(c.to_subject_json(&id));
    }
    subjects.sort_by(|a, b| {
        a["slice_id"]
            .as_str()
            .unwrap_or("")
            .cmp(b["slice_id"].as_str().unwrap_or(""))
            .then_with(|| {
                a["contract_ref"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["contract_ref"].as_str().unwrap_or(""))
            })
    });
    let union_vec: Vec<String> = union_paths.into_iter().collect();
    let union_id = compute_source_identity(root, &union_vec, None);
    let current = json!({
        "freeze_version": 2,
        "subjects": subjects,
        "source_union": {
            "source_fingerprint": union_id["source_fingerprint"],
            "source_paths": union_vec
        }
    });

    if let Some(before) = expected_before {
        if canonical_json(before) != canonical_json(&current) {
            return Err("TASK_SET_CHANGED_AFTER_FREEZE".to_string());
        }
    } else if let Some(first) = current["subjects"].as_array().and_then(|a| a.first()) {
        let sp = gate_state_path(root, first);
        if let Ok(raw) = fs::read_to_string(&sp) {
            if let Ok(state) = serde_json::from_str::<Value>(&raw) {
                if let Some(frozen) = state.get("frozen_set") {
                    if canonical_json(frozen) != canonical_json(&current) {
                        return Err("FROZEN_TASK_SET_STALE".to_string());
                    }
                }
            }
        }
    }
    Ok(current)
}

#[allow(dead_code)]
pub fn completion_view(state: &Value, contract: &TaskContract) -> Value {
    let last_subj = state.get("last_subject");
    let stale = last_subj
        .and_then(|s| s.get("contract_hash"))
        .and_then(|v| v.as_str())
        .map(|h| h != contract.contract_hash)
        .unwrap_or(false);
    json!({
        "task_id": contract.task_id,
        "slice_id": contract.slice_id,
        "contract_ref": contract.contract_ref,
        "contract_hash": contract.contract_hash,
        "stale": stale,
        "dispatches": state.get("dispatches").cloned().unwrap_or_else(|| json!([])),
    })
}

#[allow(dead_code)]
pub fn inspect_task_completion(root: &Path, contract_path: &str) -> Result<Value, String> {
    let c = read_task_contract(root, contract_path)?;
    let sp = gate_state_path(root, &json!({ "contract_hash": c.contract_hash }));
    let state: Value = fs::read_to_string(&sp)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    Ok(completion_view(&state, &c))
}

// ===== Dispatch Contract =====

pub fn validate_dispatch_contract(root: &Path, assignment: &Value) -> Result<Value, String> {
    let contract_ref = assignment
        .get("contract_ref")
        .or_else(|| assignment.get("contractRef"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Thiếu `contract_ref` trong dispatch assignment".to_string())?;

    let contract = read_task_contract(root, contract_ref)?;

    if let Some(expected_ver) = assignment
        .get("contract_version")
        .or_else(|| assignment.get("contractVersion"))
    {
        // TASK có thể ghi version dạng số (`3`) hoặc chuỗi số (`"3"`): so theo giá trị số.
        let as_num = |v: &Value| match v {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.trim().parse::<u64>().ok(),
            _ => None,
        };
        let same = match (as_num(expected_ver), as_num(&contract.contract_version)) {
            (Some(x), Some(y)) => x == y,
            _ => expected_ver == &contract.contract_version,
        };
        if !same {
            return Err(format!(
                "`contract_version` mismatch: giao {expected_ver} nhưng TASK có {}",
                contract.contract_version
            ));
        }
    }

    if let Some(extra) = assignment.get("extraNote").and_then(|v| v.as_str()) {
        if extra.chars().count() > 800 {
            return Err(format!(
                "`extraNote` vượt quá 800 ký tự ({} > 800)",
                extra.chars().count()
            ));
        }
    }

    Ok(derive_task_manifest(&contract))
}

pub fn prepare_dispatch_assignment(root: &Path, payload: &Value) -> Value {
    let mut enriched = payload.clone();
    if let Some(obj) = enriched.as_object_mut() {
        let has_ref = obj
            .get("contract_ref")
            .or_else(|| obj.get("contractRef"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .is_some();

        if has_ref {
            match validate_dispatch_contract(root, &Value::Object(obj.clone())) {
                Ok(manifest) => {
                    obj.entry("contract_version")
                        .or_insert_with(|| manifest["contract_version"].clone());
                    obj.insert("dispatch_validated".to_string(), json!(true));
                    obj.insert("contract_hash".to_string(), manifest["contract_hash"].clone());
                }
                Err(err) => {
                    return json!({
                        "ok": false,
                        "error": err,
                        "assignment": enriched
                    });
                }
            }
        }
        if let Some(ev) = obj.get("evidence").and_then(|v| v.as_array()) {
            let clean: Vec<Value> = ev.iter().take(20).cloned().collect();
            obj.insert("evidence".to_string(), Value::Array(clean));
        }
    }
    json!({
        "ok": true,
        "assignment": enriched
    })
}

pub fn run_task_contract_cli(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast task-contract - Đọc, suy xuất manifest v2, identity & freeze\n\nDùng:\n  cogain-fast task-contract <manifest|identity|freeze> [flags]"
        );
        return EXIT_OK;
    }

    let sub = args[0].as_str();
    let mut root_arg: Option<String> = None;
    let mut contracts: Vec<String> = Vec::new();
    let mut output_arg: Option<String> = None;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--contract" if i + 1 < args.len() => {
                i += 1;
                contracts.push(args[i].clone());
            }
            "--output" | "-o" if i + 1 < args.len() => {
                i += 1;
                output_arg = Some(args[i].clone());
            }
            s if !s.starts_with("--") => contracts.push(s.to_string()),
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

    let res: Result<Value, String> = match sub {
        "manifest" => {
            let Some(first) = contracts.first() else {
                eprintln!("Thiếu --contract <TASK>");
                return EXIT_FAIL;
            };
            read_task_contract(&root, first).map(|c| derive_task_manifest(&c))
        }
        "identity" => {
            let mut items = Vec::new();
            for cp in &contracts {
                match read_task_contract(&root, cp) {
                    Ok(c) => {
                        let id = compute_source_identity(&root, &c.source_paths, None);
                        items.push(c.to_subject_json(&id));
                    }
                    Err(e) => {
                        eprintln!("✖ {e}");
                        return EXIT_FAIL;
                    }
                }
            }
            Ok(Value::Array(items))
        }
        "freeze" => freeze_task_set(&root, &contracts),
        _ => Err(format!("Lệnh task-contract không hợp lệ: {sub}")),
    };

    match res {
        Ok(val) => {
            let rendered = serde_json::to_string_pretty(&val).unwrap();
            if let Some(out) = output_arg {
                let p = if Path::new(&out).is_absolute() {
                    PathBuf::from(out)
                } else {
                    root.join(out)
                };
                if let Some(parent) = p.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Err(e) = fs::write(&p, format!("{rendered}\n")) {
                    eprintln!("✖ Không ghi được output {}: {e}", p.display());
                    return EXIT_FAIL;
                }
            }
            println!("{rendered}");
            EXIT_OK
        }
        Err(err) => {
            eprintln!("✖ {err}");
            EXIT_FAIL
        }
    }
}

pub fn run_dispatch_contract_cli(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast dispatch-contract - Kiểm tra assignment khớp task-contract trước khi dispatch\n\nDùng:\n  cogain-fast dispatch-contract [--root <dir>] --contract <TASK> [--extra-note <text>]"
        );
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut contract_ref: Option<String> = None;
    let mut extra_note: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--contract" if i + 1 < args.len() => {
                i += 1;
                contract_ref = Some(args[i].clone());
            }
            "--extra-note" if i + 1 < args.len() => {
                i += 1;
                extra_note = Some(args[i].clone());
            }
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

    let mut map = Map::new();
    if let Some(c) = contract_ref {
        map.insert("contract_ref".to_string(), json!(c));
    }
    if let Some(n) = extra_note {
        map.insert("extraNote".to_string(), json!(n));
    }
    let res = prepare_dispatch_assignment(&root, &Value::Object(map));
    println!("{}", serde_json::to_string_pretty(&res).unwrap());
    if res["ok"].as_bool() == Some(true) {
        EXIT_OK
    } else {
        EXIT_FAIL
    }
}

// ===== CI-Parity Evidence Engine (replaces inline node script in ci-parity.sh) =====

fn ci_is_ignored_path(p: &str) -> bool {
    if p.is_empty() {
        return true;
    }
    let evidence_roots = [".agent/reports", ".agent/scratch", ".agent/task-manifests"];
    if evidence_roots
        .iter()
        .any(|prefix| p == *prefix || p.starts_with(&format!("{prefix}/")))
    {
        return true;
    }
    if p == "backend/logs"
        || p == ".dotnet/.dotnet"
        || p == ".nuget/packages"
        || p.ends_with("/.nuget/packages")
    {
        return true;
    }
    p.split('/').any(|seg| {
        matches!(
            seg.to_ascii_lowercase().as_str(),
            "bin" | "obj" | "dist" | "node_modules"
        )
    })
}

fn ci_top_source_bucket(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if path.starts_with(".agent/") && parts.len() >= 2 {
        format!("{}/{}", parts[0], parts[1])
    } else {
        parts[0].to_string()
    }
}

fn ci_legacy_unbound_identity(root: &Path) -> Value {
    let mut paths = BTreeSet::new();
    let collect = |dir: &Path, acc: &mut BTreeSet<String>| {
        for f in collect_files(dir, &[], true) {
            let rel = to_posix_rel(root, &f);
            if !ci_is_ignored_path(&rel) {
                acc.insert(rel);
            }
        }
    };
    collect(root, &mut paths);
    let source_files: Vec<String> = paths.into_iter().collect();
    let mut buckets: BTreeSet<String> = BTreeSet::new();
    for p in &source_files {
        buckets.insert(ci_top_source_bucket(p));
    }
    let sp: Vec<String> = buckets.into_iter().collect();
    compute_source_identity(root, &sp, Some(&source_files))
}

fn ci_unbound_identity(root: &Path) -> Value {
    let (repo_id, worktree_id) = git_repo_and_worktree_ids(root);
    let root_s = root.to_string_lossy().to_string();
    let head_out = Command::new("git")
        .args(["-C", &root_s, "rev-parse", "HEAD"])
        .output();
    let Ok(head_out) = head_out else {
        return ci_legacy_unbound_identity(root);
    };
    if !head_out.status.success() {
        return ci_legacy_unbound_identity(root);
    }
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let status_out = Command::new("git")
        .args([
            "-C",
            &root_s,
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ])
        .output();
    let Ok(status_out) = status_out else {
        return ci_legacy_unbound_identity(root);
    };
    if !status_out.status.success() {
        return ci_legacy_unbound_identity(root);
    }

    let mut dirty = BTreeSet::new();
    let tokens: Vec<&[u8]> = status_out.stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let raw = String::from_utf8_lossy(tokens[idx]);
        if raw.len() >= 3 {
            let code = &raw[..2];
            let fpath = &raw[3..];
            if !fpath.is_empty() && !ci_is_ignored_path(fpath) {
                dirty.insert(fpath.to_string());
            }
            if (code.contains('R') || code.contains('C')) && idx + 1 < tokens.len() {
                let old_path = String::from_utf8_lossy(tokens[idx + 1]).to_string();
                if !old_path.is_empty() && !ci_is_ignored_path(&old_path) {
                    dirty.insert(old_path);
                }
                idx += 1;
            }
        }
        idx += 1;
    }

    if let Ok(local_out) = Command::new("git")
        .args([
            "-C",
            &root_s,
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--",
            ".agent/scripts",
            ".agent/contracts",
            ".agent/harness/fastcheck",
            "backend/Directory.Build.props",
            ".editorconfig",
            "backend/.editorconfig",
            "backend/fast-build.sh",
            "frontend/fast-check.sh",
        ])
        .output()
    {
        for tok in local_out.stdout.split(|&b| b == 0) {
            let s = String::from_utf8_lossy(tok).to_string();
            if !s.is_empty() && !ci_is_ignored_path(&s) {
                dirty.insert(s);
            }
        }
    }

    let entries: Vec<Value> = dirty.iter().map(|rel| hash_file_entry(root, rel)).collect();
    let mut sp_set = BTreeSet::new();
    sp_set.insert("git:HEAD".to_string());
    for p in &dirty {
        sp_set.insert(ci_top_source_bucket(p));
    }
    let source_paths: Vec<String> = sp_set.into_iter().collect();
    let fp = sha256_hex(
        canonical_json(&json!({
            "head": head,
            "source_paths": source_paths,
            "entries": entries
        }))
        .as_bytes(),
    );
    json!({
        "repo_id": repo_id,
        "worktree_id": worktree_id,
        "source_fingerprint": fp,
        "source_paths": source_paths
    })
}

fn ci_identity(root: &Path, contract_paths: &[String]) -> Result<Value, String> {
    if contract_paths.is_empty() {
        Ok(ci_unbound_identity(root))
    } else {
        let mut arr = Vec::new();
        for cp in contract_paths {
            let c = read_task_contract(root, cp)?;
            let id = compute_source_identity(root, &c.source_paths, None);
            arr.push(c.to_subject_json(&id));
        }
        arr.sort_by(|a, b| {
            a["slice_id"]
                .as_str()
                .unwrap_or("")
                .cmp(b["slice_id"].as_str().unwrap_or(""))
                .then_with(|| {
                    a["contract_ref"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["contract_ref"].as_str().unwrap_or(""))
                })
        });
        Ok(Value::Array(arr))
    }
}

fn ci_confined(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let logs_dir = root.join(".agent/reports/ci-parity/logs");
    let logs_canon = fs::canonicalize(&logs_dir).unwrap_or(logs_dir.clone());
    let abs = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    if !abs.exists() {
        return Err("INVALID_EVIDENCE_REF".to_string());
    }
    let canon = fs::canonicalize(&abs).map_err(|_| "INVALID_EVIDENCE_REF".to_string())?;
    if !canon.starts_with(&logs_canon) {
        return Err("INVALID_EVIDENCE_REF".to_string());
    }
    Ok(canon)
}

fn ci_atomic_write(path: &Path, value: &Value, immutable: bool) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    let content = format!("{}\n", serde_json::to_string_pretty(value).unwrap());
    let write_res = (|| {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
        if immutable {
            fs::hard_link(&tmp, path).map_err(|e| e.to_string())?;
        } else {
            fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if tmp.exists() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn ci_validate_task_set_summary(s: &Value) -> bool {
    if s.get("summary_version").and_then(|v| v.as_u64()) != Some(3)
        || s.get("binding").and_then(|v| v.as_str()) != Some("task-set-bound")
    {
        return false;
    }
    let (Some(subs), Some(after)) = (
        s.get("subjects").and_then(|v| v.as_array()),
        s.get("subjects_after").and_then(|v| v.as_array()),
    ) else {
        return false;
    };
    if subs.is_empty() || subs.len() != after.len() {
        return false;
    }
    let mut prev: Option<&str> = None;
    let mut seen = BTreeSet::new();
    for (i, item) in subs.iter().enumerate() {
        if canonical_json(item) != canonical_json(&after[i]) {
            return false;
        }
        let Some(sid) = item.get("slice_id").and_then(|v| v.as_str()) else {
            return false;
        };
        if !seen.insert(sid) {
            return false;
        }
        if let Some(p) = prev {
            if p >= sid {
                return false;
            }
        }
        prev = Some(sid);
        if item.get("task_id") != s.get("task_id")
            || item.get("repo_id") != s.get("repo_id")
            || item.get("worktree_id") != s.get("worktree_id")
            || item.get("contract_ref").and_then(|v| v.as_str()).is_none()
            || item.get("source_fingerprint").and_then(|v| v.as_str()).is_none()
            || !item.get("source_paths").map(|v| v.is_array()).unwrap_or(false)
        {
            return false;
        }
    }
    true
}

pub fn run_ci_evidence(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast ci-evidence <ROOT> <preflight|identity|snapshot|cache|target|publish|retain> [args...] --contracts [TASK...]"
        );
        return EXIT_OK;
    }
    if args.len() < 2 {
        eprintln!("ci-evidence evidence: INVALID_EVIDENCE_COMMAND");
        return EXIT_POLICY_DENY;
    }

    let root = fs::canonicalize(&args[0]).unwrap_or_else(|_| PathBuf::from(&args[0]));
    let command = args[1].as_str();
    let rest = &args[2..];
    let Some(marker_idx) = rest.iter().position(|a| a == "--contracts") else {
        eprintln!("ci-parity evidence: INVALID_EVIDENCE_COMMAND");
        return EXIT_POLICY_DENY;
    };
    let cmd_args = &rest[..marker_idx];
    let contract_paths: Vec<String> = rest[marker_idx + 1..].to_vec();
    let task_bound = !contract_paths.is_empty();

    let res: Result<Option<String>, String> = (|| {
        match command {
            "preflight" | "identity" => {
                let subjects = ci_identity(&root, &contract_paths)?;
                if task_bound {
                    let frozen = verify_frozen_task_set(&root, &contract_paths, None)?;
                    if canonical_json(&subjects) != canonical_json(&frozen["subjects"]) {
                        return Err("OUTSTANDING_SUBJECT_MISMATCH".to_string());
                    }
                }
                Ok(Some(serde_json::to_string(&subjects).unwrap()))
            }
            "snapshot" => {
                let dir = cmd_args.first().ok_or("INVALID_EVIDENCE_COMMAND")?;
                let dir_abs = if Path::new(dir).is_absolute() {
                    PathBuf::from(dir)
                } else {
                    root.join(dir)
                };
                let subjects = ci_identity(&root, &contract_paths)?;
                if task_bound {
                    let first = subjects
                        .as_array()
                        .and_then(|a| a.first())
                        .ok_or("EMPTY_TASK_SUBJECTS")?;
                    let sp = gate_state_path(&root, first);
                    update_gate_state(&sp, Some(json!({})), |_| {
                        let frozen = verify_frozen_task_set(&root, &contract_paths, None)?;
                        if canonical_json(&subjects) != canonical_json(&frozen["subjects"]) {
                            return Err("OUTSTANDING_SUBJECT_MISMATCH".to_string());
                        }
                        ci_atomic_write(&dir_abs.join("frozen-before.json"), &frozen, true)?;
                        ci_atomic_write(
                            &dir_abs.join("source-union-before.json"),
                            &frozen["source_union"],
                            true,
                        )?;
                        ci_atomic_write(&dir_abs.join("source-before.json"), &subjects, true)?;
                        Ok(())
                    })?;
                } else {
                    ci_atomic_write(&dir_abs.join("source-before.json"), &subjects, true)?;
                }
                Ok(Some(serde_json::to_string(&subjects).unwrap()))
            }
            "cache" => {
                if cmd_args.len() < 5 {
                    return Err("INVALID_CACHE_ARGS".to_string());
                }
                let marker_rel = &cmd_args[0];
                let name = &cmd_args[1];
                let fingerprint = &cmd_args[2];
                let mode = &cmd_args[3];
                let current_id: Value =
                    serde_json::from_str(&cmd_args[4]).map_err(|_| "CACHE_MISS".to_string())?;
                let marker_abs = root.join(marker_rel);
                let raw = fs::read_to_string(&marker_abs).map_err(|_| "CACHE_MISS".to_string())?;
                let c: Value = serde_json::from_str(&raw).map_err(|_| "CACHE_MISS".to_string())?;
                let expected_status = if marker_rel.ends_with(".ok") {
                    "pass"
                } else {
                    "fail"
                };
                if c.get("cache_version").and_then(|v| v.as_u64()) != Some(2)
                    || c.get("status").and_then(|v| v.as_str()) != Some(expected_status)
                    || c.get("mode").and_then(|v| v.as_str()) != Some(mode.as_str())
                    || c.get("fingerprint").and_then(|v| v.as_str()) != Some(fingerprint.as_str())
                    || c.get("name").and_then(|v| v.as_str()) != Some(name.as_str())
                {
                    return Err("CACHE_MISS".to_string());
                }
                let sum_ref = c["summary_ref"].as_str().ok_or("CACHE_MISS")?;
                let sum_sha = c["summary_sha256"].as_str().ok_or("CACHE_MISS")?;
                let sum_path = ci_confined(&root, sum_ref).map_err(|_| "CACHE_MISS".to_string())?;
                let sum_bytes = fs::read(&sum_path).map_err(|_| "CACHE_MISS".to_string())?;
                if sha256_hex(&sum_bytes) != sum_sha {
                    return Err("CACHE_MISS".to_string());
                }
                let s: Value =
                    serde_json::from_slice(&sum_bytes).map_err(|_| "CACHE_MISS".to_string())?;
                if s.get("source_integrity").and_then(|v| v.as_str()) != Some("unchanged")
                    || s.get("mode").and_then(|v| v.as_str()) != Some(mode.as_str())
                    || s.get("is_merge_parity").and_then(|v| v.as_bool()) != Some(mode == "full")
                {
                    return Err("CACHE_MISS".to_string());
                }
                if task_bound {
                    if !ci_validate_task_set_summary(&s)
                        || canonical_json(&s["subjects"]) != canonical_json(&current_id)
                    {
                        return Err("CACHE_MISS".to_string());
                    }
                    let frozen = verify_frozen_task_set(&root, &contract_paths, None)
                        .map_err(|_| "CACHE_MISS".to_string())?;
                    if canonical_json(&s["source_union"]) != canonical_json(&frozen["source_union"])
                    {
                        return Err("CACHE_MISS".to_string());
                    }
                } else if s.get("summary_version").and_then(|v| v.as_u64()) != Some(2)
                    || s.get("binding").and_then(|v| v.as_str()) != Some("unbound")
                    || s.get("repo_id") != current_id.get("repo_id")
                    || s.get("worktree_id") != current_id.get("worktree_id")
                {
                    return Err("CACHE_MISS".to_string());
                }

                let t = s
                    .get("targets")
                    .and_then(|v| v.as_array())
                    .and_then(|arr| {
                        arr.iter().find(|t| {
                            t.get("cached").and_then(|v| v.as_bool()) == Some(false)
                                && t.get("name").and_then(|v| v.as_str()) == Some(name.as_str())
                                && t.get("fingerprint").and_then(|v| v.as_str())
                                    == Some(fingerprint.as_str())
                                && t.get("status").and_then(|v| v.as_str()) == Some(expected_status)
                        })
                    })
                    .cloned()
                    .ok_or_else(|| "CACHE_MISS".to_string())?;

                if let (Some(lr), Some(lsha)) = (
                    t.get("log_ref").and_then(|v| v.as_str()),
                    t.get("log_sha256").and_then(|v| v.as_str()),
                ) {
                    let lp = ci_confined(&root, lr).map_err(|_| "CACHE_MISS".to_string())?;
                    let lb = fs::read(&lp).map_err(|_| "CACHE_MISS".to_string())?;
                    if sha256_hex(&lb) != lsha {
                        return Err("CACHE_MISS".to_string());
                    }
                } else if expected_status == "fail" {
                    return Err("CACHE_MISS".to_string());
                }

                if let (Some(br), Some(bsha)) = (
                    t.get("binlog_ref").and_then(|v| v.as_str()),
                    t.get("binlog_sha256").and_then(|v| v.as_str()),
                ) {
                    let bp = ci_confined(&root, br).map_err(|_| "CACHE_MISS".to_string())?;
                    let bb = fs::read(&bp).map_err(|_| "CACHE_MISS".to_string())?;
                    if sha256_hex(&bb) != bsha {
                        return Err("CACHE_MISS".to_string());
                    }
                }

                let mut out_t = t.as_object().cloned().unwrap_or_default();
                out_t.insert("cached".to_string(), json!(true));
                out_t.insert("evidence_ref".to_string(), json!(sum_ref));
                out_t.insert("evidence_sha256".to_string(), json!(sum_sha));
                Ok(Some(serde_json::to_string(&Value::Object(out_t)).unwrap()))
            }
            "target" => {
                let file = cmd_args.first().ok_or("INVALID_EVIDENCE_COMMAND")?;
                let name = cmd_args.get(1).ok_or("INVALID_EVIDENCE_COMMAND")?;
                let fingerprint = cmd_args.get(2).ok_or("INVALID_EVIDENCE_COMMAND")?;
                let status = cmd_args.get(3).ok_or("INVALID_EVIDENCE_COMMAND")?;
                let log = cmd_args.get(4).map(|s| s.as_str()).unwrap_or("");
                let seconds: f64 = cmd_args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let duration_ms: Option<f64> = cmd_args
                    .get(6)
                    .filter(|s| !s.is_empty())
                    .and_then(|s| s.parse().ok());
                let binlog = cmd_args.get(7).map(|s| s.as_str()).unwrap_or("");

                let log_abs = root.join(log);
                let has_log = !log.is_empty() && log_abs.exists();
                let binlog_abs = root.join(binlog);
                let has_binlog = !binlog.is_empty() && binlog_abs.exists();
                let file_abs = if Path::new(file).is_absolute() {
                    PathBuf::from(file)
                } else {
                    root.join(file)
                };
                ci_atomic_write(
                    &file_abs,
                    &json!({
                        "name": name,
                        "fingerprint": fingerprint,
                        "status": status,
                        "cached": false,
                        "seconds": seconds,
                        "duration_ms": duration_ms,
                        "log_ref": if has_log { json!(log) } else { Value::Null },
                        "log_sha256": if has_log { json!(sha256_hex(&fs::read(&log_abs).unwrap_or_default())) } else { Value::Null },
                        "binlog_ref": if has_binlog { json!(binlog) } else { Value::Null },
                        "binlog_sha256": if has_binlog { json!(sha256_hex(&fs::read(&binlog_abs).unwrap_or_default())) } else { Value::Null }
                    }),
                    true,
                )?;
                Ok(None)
            }
            "publish" => {
                if cmd_args.len() < 8 {
                    return Err("INVALID_PUBLISH_ARGS".to_string());
                }
                let dir = &cmd_args[0];
                let before_file = &cmd_args[1];
                let base = &cmd_args[2];
                let base_ref = &cmd_args[3];
                let mode = &cmd_args[4];
                let req_status = &cmd_args[5];
                let scopes_file = &cmd_args[6];
                let outside_file = &cmd_args[7];

                let dir_abs = if Path::new(dir).is_absolute() {
                    PathBuf::from(dir)
                } else {
                    root.join(dir)
                };
                let before_abs = if Path::new(before_file).is_absolute() {
                    PathBuf::from(before_file)
                } else {
                    root.join(before_file)
                };
                let before: Value = serde_json::from_str(
                    &fs::read_to_string(&before_abs).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;

                let do_publish = || -> Result<String, String> {
                    let after = ci_identity(&root, &contract_paths)?;
                    let mut unchanged = canonical_json(&before) == canonical_json(&after);
                    let mut summary_obj = Map::new();
                    if task_bound {
                        let frozen_before: Value = serde_json::from_str(
                            &fs::read_to_string(dir_abs.join("frozen-before.json"))
                                .map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?;
                        let frozen_after =
                            verify_frozen_task_set(&root, &contract_paths, Some(&frozen_before))?;
                        let union_before: Value = serde_json::from_str(
                            &fs::read_to_string(dir_abs.join("source-union-before.json"))
                                .map_err(|e| e.to_string())?,
                        )
                        .map_err(|e| e.to_string())?;
                        let union_after = frozen_after["source_union"].clone();
                        unchanged =
                            unchanged && canonical_json(&union_before) == canonical_json(&union_after);
                        summary_obj.insert("summary_version".to_string(), json!(3));
                        summary_obj.insert("binding".to_string(), json!("task-set-bound"));
                        summary_obj.insert("task_id".to_string(), before[0]["task_id"].clone());
                        summary_obj.insert("repo_id".to_string(), before[0]["repo_id"].clone());
                        summary_obj.insert("worktree_id".to_string(), before[0]["worktree_id"].clone());
                        summary_obj.insert("subjects".to_string(), before.clone());
                        summary_obj.insert("subjects_after".to_string(), after.clone());
                        summary_obj.insert("source_union".to_string(), union_before);
                        summary_obj.insert("source_union_after".to_string(), union_after);
                        summary_obj.insert("frozen_before".to_string(), frozen_before);
                        summary_obj.insert("frozen_after".to_string(), frozen_after);
                    } else {
                        summary_obj.insert("summary_version".to_string(), json!(2));
                        summary_obj.insert("binding".to_string(), json!("unbound"));
                        if let Some(bm) = before.as_object() {
                            for (k, v) in bm {
                                summary_obj.insert(k.clone(), v.clone());
                            }
                        }
                        summary_obj.insert("source_after".to_string(), after.clone());
                    }

                    let mut target_files: Vec<PathBuf> = fs::read_dir(&dir_abs)
                        .map_err(|e| e.to_string())?
                        .filter_map(|e| e.ok().map(|x| x.path()))
                        .filter(|p| {
                            p.file_name()
                                .and_then(|s| s.to_str())
                                .map(|n| n.ends_with(".target.json"))
                                .unwrap_or(false)
                        })
                        .collect();
                    target_files.sort();
                    let mut targets = Vec::new();
                    for tf in target_files {
                        if let Ok(raw) = fs::read_to_string(&tf) {
                            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                                targets.push(v);
                            }
                        }
                    }

                    let status = if unchanged {
                        req_status.clone()
                    } else {
                        "source-changed".to_string()
                    };
                    let read_nul_list = |p: &str| -> Vec<String> {
                        let abs = if Path::new(p).is_absolute() {
                            PathBuf::from(p)
                        } else {
                            root.join(p)
                        };
                        fs::read(&abs)
                            .unwrap_or_default()
                            .split(|&b| b == 0)
                            .filter(|s| !s.is_empty())
                            .map(|s| String::from_utf8_lossy(s).to_string())
                            .collect()
                    };
                    let scopes = read_nul_list(scopes_file);
                    let outside = read_nul_list(outside_file);
                    let run_id = Path::new(dir)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_string();

                    summary_obj.insert(
                        "source_integrity".to_string(),
                        json!(if unchanged { "unchanged" } else { "changed" }),
                    );
                    summary_obj.insert("run_id".to_string(), json!(run_id));
                    summary_obj.insert("base".to_string(), json!(base));
                    summary_obj.insert("base_ref".to_string(), json!(base_ref));
                    summary_obj.insert("mode".to_string(), json!(mode));
                    summary_obj.insert("is_merge_parity".to_string(), json!(mode == "full"));
                    summary_obj.insert("status".to_string(), json!(status));
                    summary_obj.insert("log_dir".to_string(), json!(dir));
                    summary_obj.insert("scopes".to_string(), json!(scopes));
                    summary_obj.insert("unscoped_changed_count".to_string(), json!(outside.len()));
                    summary_obj.insert("unscoped_changed_files".to_string(), json!(outside));
                    summary_obj.insert("targets".to_string(), json!(targets));

                    let summary = Value::Object(summary_obj);
                    let summary_rel = format!("{dir}/summary.json");
                    let summary_abs = root.join(&summary_rel);
                    ci_atomic_write(&summary_abs, &summary, true)?;
                    let digest = sha256_hex(&fs::read(&summary_abs).map_err(|e| e.to_string())?);

                    if unchanged {
                        let prefix = if mode == "full" {
                            String::new()
                        } else {
                            format!("{}_", mode.replace('-', "_"))
                        };
                        for t in summary["targets"].as_array().into_iter().flatten() {
                            if t.get("cached").and_then(|v| v.as_bool()) == Some(true) {
                                continue;
                            }
                            let tname = t["name"].as_str().unwrap_or("");
                            let tfp = t["fingerprint"].as_str().unwrap_or("");
                            let tstat = t["status"].as_str().unwrap_or("fail");
                            // Chỉ ghi cache marker cho target thực sự chạy (pass/fail); không ghi negative-cache cho target bị blocked/setup.
                            if tstat != "pass" && tstat != "fail" {
                                continue;
                            }
                            let key = format!(
                                ".agent/reports/ci-parity/cache/{prefix}{}-{tfp}",
                                tname.replace([':', '/'], "_")
                            );
                            let marker_ok = tstat == "pass";
                            let marker_path = root.join(format!("{key}.{}", if marker_ok { "ok" } else { "fail" }));
                            let opp_path = root.join(format!("{key}.{}", if marker_ok { "fail" } else { "ok" }));
                            let _ = ci_atomic_write(
                                &marker_path,
                                &json!({
                                    "cache_version": 2,
                                    "name": tname,
                                    "mode": mode,
                                    "fingerprint": tfp,
                                    "status": tstat,
                                    "summary_ref": summary_rel,
                                    "summary_sha256": digest
                                }),
                                false,
                            );
                            let _ = fs::remove_file(opp_path);
                        }
                    }
                    let last_name = if mode == "full" {
                        "last-run.json".to_string()
                    } else {
                        format!("last-{mode}-run.json")
                    };
                    ci_atomic_write(
                        &root.join(".agent/reports/ci-parity").join(last_name),
                        &json!({
                            "summary_ref": summary_rel,
                            "summary_sha256": digest,
                            "run_id": summary["run_id"],
                            "mode": mode,
                            "status": status
                        }),
                        false,
                    )?;
                    Ok(status)
                };

                let status = if task_bound {
                    let sp = gate_state_path(&root, &before[0]);
                    update_gate_state(&sp, Some(json!({})), |_| do_publish())?
                } else {
                    do_publish()?
                };
                Ok(Some(status))
            }
            "retain" => {
                ci_retain(&root)?;
                Ok(None)
            }
            _ => Err("INVALID_EVIDENCE_COMMAND".to_string()),
        }
    })();

    match res {
        Ok(Some(out)) => {
            println!("{out}");
            EXIT_OK
        }
        Ok(None) => EXIT_OK,
        Err(msg) => {
            if command != "cache" {
                eprintln!("ci-parity evidence: {msg}");
                EXIT_POLICY_DENY
            } else {
                EXIT_FAIL
            }
        }
    }
}

fn ci_retain(root: &Path) -> Result<(), String> {
    let logs = root.join(".agent/reports/ci-parity/logs");
    let _ = fs::create_dir_all(&logs);
    let mut pins: BTreeSet<String> = BTreeSet::new();
    let mut uncertain = false;

    fn visit_ref(
        root: &Path,
        logs: &Path,
        ref_str: &str,
        pins: &mut BTreeSet<String>,
        uncertain: &mut bool,
    ) {
        if !root.join(ref_str).exists() {
            return;
        }
        let Ok(canon) = ci_confined(root, ref_str) else {
            *uncertain = true;
            return;
        };
        let logs_canon = fs::canonicalize(logs).unwrap_or_else(|_| logs.to_path_buf());
        let rel_run = to_posix_rel(&logs_canon, &canon);
        let run = rel_run.split('/').next().unwrap_or("").to_string();
        if run.is_empty() || !pins.insert(run.clone()) {
            return;
        }
        let summary_file = logs.join(&run).join("summary.json");
        let Ok(raw) = fs::read_to_string(&summary_file) else {
            return;
        };
        let Ok(summary) = serde_json::from_str::<Value>(&raw) else {
            *uncertain = true;
            return;
        };
        if summary.get("summary_version").and_then(|v| v.as_u64()) == Some(3)
            && !ci_validate_task_set_summary(&summary)
        {
            *uncertain = true;
            return;
        }
        for t in summary["targets"].as_array().into_iter().flatten() {
            if t.get("cached").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(ev_ref) = t.get("evidence_ref").and_then(|v| v.as_str()) {
                    if root.join(ev_ref).exists() {
                        visit_ref(root, logs, ev_ref, pins, uncertain);
                    }
                }
            }
        }
    }

    fn collect_json_refs(v: &Value, refs: &mut Vec<String>) {
        match v {
            Value::String(s) if s.contains("ci-parity/logs/") => refs.push(s.clone()),
            Value::Array(arr) => {
                for x in arr {
                    collect_json_refs(x, refs);
                }
            }
            Value::Object(m) => {
                for x in m.values() {
                    collect_json_refs(x, refs);
                }
            }
            _ => {}
        }
    }

    fn scan_reports(
        dir: &Path,
        depth: usize,
        root: &Path,
        logs: &Path,
        pins: &mut BTreeSet<String>,
        uncertain: &mut bool,
    ) {
        if !dir.exists() || depth > 5 {
            if depth > 5 {
                *uncertain = true;
            }
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p == *logs {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(md) = fs::symlink_metadata(&p) else {
                continue;
            };
            if md.file_type().is_symlink() {
                *uncertain = true;
                continue;
            }
            if md.is_dir() {
                if name == "ui-evidence" {
                    continue;
                }
                scan_reports(&p, depth + 1, root, logs, pins, uncertain);
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if [".png", ".jpg", ".jpeg", ".webp", ".gif", ".pdf", ".zip", ".ico", ".woff", ".woff2"]
                .iter()
                .any(|ext| lower.ends_with(ext))
            {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let posix = to_posix_rel(root, &p);
            if posix.contains("/ci-parity/cache/") {
                if let Ok(c) = serde_json::from_str::<Value>(&text) {
                    if let Some(sref) = c.get("summary_ref").and_then(|v| v.as_str()) {
                        let sum_p = root.join(sref);
                        if !sum_p.exists() {
                            let _ = fs::remove_file(&p);
                            continue;
                        }
                        if let Some(ssha) = c.get("summary_sha256").and_then(|v| v.as_str()) {
                            if let Ok(b) = fs::read(&sum_p) {
                                if sha256_hex(&b) == ssha {
                                    visit_ref(root, logs, sref, pins, uncertain);
                                    continue;
                                }
                            }
                        }
                    }
                }
                let _ = fs::remove_file(&p);
            } else if text.contains("ci-parity/logs/") {
                let mut refs = Vec::new();
                let mut parsed_any = false;
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    collect_json_refs(&v, &mut refs);
                    parsed_any = true;
                } else {
                    let fence_re =
                        Regex::new(r"(?ms)^```(?:json[^\n]*)?\r?\n(.*?)^```[ \t]*\r?$").unwrap();
                    for cap in fence_re.captures_iter(&text) {
                        let block = cap.get(1).map(|m| m.as_str()).unwrap_or("");
                        if !block.contains("ci-parity/logs/") {
                            continue;
                        }
                        if let Ok(v) = serde_json::from_str::<Value>(block) {
                            collect_json_refs(&v, &mut refs);
                            parsed_any = true;
                        }
                    }
                }
                if !parsed_any || refs.is_empty() {
                    *uncertain = true;
                } else {
                    for r in refs {
                        visit_ref(root, logs, &r, pins, uncertain);
                    }
                }
            }
        }
    }

    scan_reports(&root.join(".agent/reports"), 0, root, &logs, &mut pins, &mut uncertain);
    if !uncertain {
        let mut runs: Vec<(u128, String, PathBuf)> = Vec::new();
        if let Ok(rd) = fs::read_dir(&logs) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    let mtime = fs::metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    let name = ent.file_name().to_string_lossy().to_string();
                    runs.push((mtime, name, p));
                }
            }
        }
        runs.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, name, p) in runs.into_iter().skip(20) {
            if !pins.contains(&name) {
                let _ = fs::remove_dir_all(p);
            }
        }
        let cache = root.join(".agent/reports/ci-parity/cache");
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(rd) = fs::read_dir(&cache) {
            for ent in rd.flatten() {
                let p = ent.path();
                if let Ok(md) = fs::metadata(&p) {
                    if md.is_file() {
                        if let Ok(t) = md.modified() {
                            if let Ok(age) = SystemTime::now().duration_since(t) {
                                if age.as_secs() > 30 * 86400 && now_s > 0 {
                                    let _ = fs::remove_file(p);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = HashMap::<String, String>::new();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cogain_contracts_test_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".agent/contracts")).unwrap();
        fs::create_dir_all(dir.join("backend")).unwrap();
        dir
    }

    #[test]
    fn dispatch_contract_version_compares_numeric_value() {
        let root = temp_repo("version_numeric");
        fs::write(root.join("backend/A.cs"), "class A {}\n").unwrap();
        fs::write(
            root.join("TASK-V.md"),
            "```json\n{\"contract_version\": 2, \"task_id\": \"TASK-V\", \"slice_id\": \"s\", \"role\": \"backend-specialist\", \"scope_files\": [\"backend/A.cs\"], \"shared_read_paths\": [], \"allowed_tools\": [\"edit\"], \"expected_checks\": [\"dotnet build\"], \"acceptance\": \"ok\", \"verification_mode\": \"verifier-subagent\"}\n```\n",
        )
        .unwrap();
        let same_as_string = json!({"contract_ref": "TASK-V.md", "contract_version": "2"});
        assert!(validate_dispatch_contract(&root, &same_as_string).is_ok());
        let other = json!({"contract_ref": "TASK-V.md", "contract_version": "1"});
        assert!(validate_dispatch_contract(&root, &other).unwrap_err().contains("mismatch"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn contract_identity_and_freeze() {
        let root = temp_repo("freeze");
        let task_md = root.join("TASK-1.md");
        fs::write(root.join("backend/A.cs"), "class A {}\n").unwrap();
        fs::write(
            &task_md,
            r#"# Task 1
```json
{
  "contract_version": 1,
  "task_id": "TASK-1",
  "slice_id": "slice-a",
  "role": "backend-specialist",
  "scope_files": ["backend/A.cs"],
  "shared_read_paths": [".agent/contracts/agent-registry.json"],
  "allowed_tools": ["edit", "read"],
  "expected_checks": ["dotnet build"],
  "acceptance": "compiles",
  "verification_mode": "verifier-subagent"
}
```
"#,
        )
        .unwrap();

        let c = read_task_contract(&root, "TASK-1.md").expect("contract should parse");
        let m = derive_task_manifest(&c);
        assert_eq!(m["manifest_version"], 2);
        assert_eq!(m["task_id"], "TASK-1");

        let frozen = freeze_task_set(&root, &["TASK-1.md".to_string()]).expect("freeze succeeds");
        verify_frozen_task_set(&root, &["TASK-1.md".to_string()], Some(&frozen))
            .expect("verify before source mutation");

        fs::write(root.join("backend/A.cs"), "class A { int X; }\n").unwrap();
        assert!(verify_frozen_task_set(&root, &["TASK-1.md".to_string()], Some(&frozen)).is_err());

        let comp = inspect_task_completion(&root, "TASK-1.md").unwrap();
        assert_eq!(comp["task_id"], "TASK-1");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dispatch_contract_validates_extra_note_and_version() {
        let root = temp_repo("dispatch");
        fs::write(
            root.join("TASK-2.md"),
            r#"```json
{
  "contract_version": 1,
  "task_id": "TASK-2",
  "role": "frontend-specialist",
  "scope_files": ["frontend/A.tsx"],
  "shared_read_paths": [],
  "allowed_tools": ["edit"],
  "expected_checks": ["fast-check"],
  "acceptance": "ok",
  "verification_mode": "verifier-subagent"
}
```"#,
        )
        .unwrap();
        let ok = prepare_dispatch_assignment(
            &root,
            &json!({ "contract_ref": "TASK-2.md", "extraNote": "ngắn gọn" }),
        );
        assert_eq!(ok["ok"], true);
        let long_note = "x".repeat(805);
        let bad = prepare_dispatch_assignment(
            &root,
            &json!({ "contract_ref": "TASK-2.md", "extraNote": long_note }),
        );
        assert_eq!(bad["ok"], false);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn v2_contract_schema_is_supported_for_dispatch() {
        let root = temp_repo("v2");
        fs::write(
            root.join("TASK-V2.md"),
            r#"```json task-contract
{
  "task_id": "task-v2-sample",
  "slice_id": "slice-1",
  "contract_version": 1,
  "lifecycle_ref": "00-OVERVIEW.md",
  "goal": "Test v2 schema",
  "mode": "implementation",
  "owner": "backend-specialist",
  "allowed_paths": ["backend/A.cs"],
  "source_paths": ["backend/A.cs"],
  "acceptance": ["Compiles cleanly"],
  "dependencies": [],
  "permitted_checks": [],
  "stop_conditions": ["Stop on error"]
}
```"#,
        )
        .unwrap();
        let c = read_task_contract(&root, "TASK-V2.md").expect("v2 contract should parse");
        assert_eq!(c.role, "backend-specialist");
        assert_eq!(c.scope_files, vec!["backend/A.cs".to_string()]);
        let ok = prepare_dispatch_assignment(
            &root,
            &json!({ "contract_ref": "TASK-V2.md", "contract_version": 1 }),
        );
        assert_eq!(ok["ok"], true);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unbound_ci_cache_survives_unrelated_source_changes() {
        let root = temp_repo("ci-cache-unbound");
        let cache_dir = root.join(".agent/scratch/.runtime/ci-cache");
        let log_dir = root.join(".agent/reports/ci-parity/logs");
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();

        let log_rel = ".agent/reports/ci-parity/logs/fe_bizdoc.log";
        let log_bytes = b"PASS\n";
        fs::write(root.join(log_rel), log_bytes).unwrap();
        let log_sha = sha256_hex(log_bytes);

        let sum_rel = ".agent/reports/ci-parity/logs/summary.json";
        let summary = json!({
            "summary_version": 2,
            "binding": "unbound",
            "repo_id": "repo-1",
            "worktree_id": "wt-1",
            "source_integrity": "unchanged",
            "mode": "fast",
            "is_merge_parity": false,
            "source_fingerprint": "old-global-fp",
            "source_paths": ["frontend/hrm/dirty.tsx"],
            "targets": [{
                "cached": false,
                "name": "fe:bizdoc",
                "fingerprint": "target-fp-1234",
                "status": "pass",
                "log_ref": log_rel,
                "log_sha256": log_sha
            }]
        });
        let sum_bytes = serde_json::to_vec(&summary).unwrap();
        fs::write(root.join(sum_rel), &sum_bytes).unwrap();
        let sum_sha = sha256_hex(&sum_bytes);

        let marker_rel = ".agent/scratch/.runtime/ci-cache/fe_bizdoc-target-fp-1234.ok";
        let marker = json!({
            "cache_version": 2,
            "status": "pass",
            "mode": "fast",
            "fingerprint": "target-fp-1234",
            "name": "fe:bizdoc",
            "summary_ref": sum_rel,
            "summary_sha256": sum_sha
        });
        fs::write(root.join(marker_rel), serde_json::to_vec(&marker).unwrap()).unwrap();

        let current_id = json!({
            "repo_id": "repo-1",
            "worktree_id": "wt-1",
            "source_fingerprint": "new-unrelated-fp",
            "source_paths": ["backend/src/Services/HRM/Foo.cs"]
        });
        let rc = run_ci_evidence(&[
            root.to_string_lossy().to_string(),
            "cache".to_string(),
            marker_rel.to_string(),
            "fe:bizdoc".to_string(),
            "target-fp-1234".to_string(),
            "fast".to_string(),
            current_id.to_string(),
            "--contracts".to_string(),
        ]);
        assert_eq!(rc, EXIT_OK, "unbound cache should hit across unrelated changes");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn node_and_rust_ui_source_identity_match_and_skip_dts() {
        let repo_root = resolve_target_root(None).unwrap();
        let gate_cjs = repo_root.join(".agent/skills/playwright-skill/run-ui-gate.cjs");
        assert!(gate_cjs.is_file(), "missing run-ui-gate.cjs");

        let root = std::env::temp_dir().join(format!(
            "cogain-ui-hash-parity-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let src_dir = root.join("frontend/bizdoc/src");
        fs::create_dir_all(src_dir.join("node_modules/pkg")).unwrap();
        fs::write(src_dir.join("App.tsx"), "export const App = () => <div />;").unwrap();
        fs::write(src_dir.join("vite-env.d.ts"), "/// <reference types=\"vite/client\" />\n").unwrap();
        fs::write(src_dir.join("node_modules/pkg/index.js"), "module.exports = 1;").unwrap();

        let node_fp = |dir: &Path| -> String {
            let script = r#"
                const { computeUiSourceIdentity } = require(process.argv[1]);
                const res = computeUiSourceIdentity(process.argv[2], ['frontend/bizdoc/src']);
                process.stdout.write(res.source_fingerprint);
            "#;
            let out = Command::new("node")
                .args(["-e", script, &gate_cjs.to_string_lossy(), &dir.to_string_lossy()])
                .output()
                .expect("node must run run-ui-gate.cjs");
            assert!(out.status.success(), "node stderr: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        let rust_id_1 = compute_source_identity(&root, &["frontend/bizdoc/src".to_string()], None);
        let rust_fp_1 = rust_id_1["source_fingerprint"].as_str().unwrap().to_string();
        let node_fp_1 = node_fp(&root);
        assert_eq!(rust_fp_1, node_fp_1, "initial Node vs Rust source_fingerprint mismatch");

        // Mutating .d.ts must NOT change fingerprint in either implementation
        fs::write(src_dir.join("vite-env.d.ts"), "declare module '*.svg';\n").unwrap();
        let rust_fp_2 = compute_source_identity(&root, &["frontend/bizdoc/src".to_string()], None)["source_fingerprint"]
            .as_str()
            .unwrap()
            .to_string();
        let node_fp_2 = node_fp(&root);
        assert_eq!(rust_fp_2, rust_fp_1, "Rust must ignore .d.ts changes");
        assert_eq!(node_fp_2, node_fp_1, "Node must ignore .d.ts changes");

        // Mutating real .tsx source MUST change both identically
        fs::write(src_dir.join("App.tsx"), "export const App = () => <main />;").unwrap();
        let rust_fp_3 = compute_source_identity(&root, &["frontend/bizdoc/src".to_string()], None)["source_fingerprint"]
            .as_str()
            .unwrap()
            .to_string();
        let node_fp_3 = node_fp(&root);
        assert_ne!(rust_fp_3, rust_fp_1, "Rust fingerprint must change when .tsx changes");
        assert_eq!(rust_fp_3, node_fp_3, "mutated Node vs Rust source_fingerprint mismatch");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ci_evidence_publish_skips_cache_markers_for_blocked_targets() {
        let root = std::env::temp_dir().join(format!(
            "cogain-ci-blocked-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let log_dir = root.join(".agent/reports/ci-parity/logs/run-1");
        fs::create_dir_all(&log_dir).unwrap();
        let _ = Command::new("git").args(["init", "-q"]).current_dir(&root).status();
        let _ = Command::new("git")
            .args(["config", "user.email", "test@local"])
            .current_dir(&root)
            .status();
        let _ = Command::new("git")
            .args(["config", "user.name", "test"])
            .current_dir(&root)
            .status();
        fs::write(root.join("README.md"), "init\n").unwrap();
        let _ = Command::new("git").args(["add", "README.md"]).current_dir(&root).status();
        let _ = Command::new("git")
            .args(["commit", "-q", "-m", "init"])
            .current_dir(&root)
            .status();
        fs::write(log_dir.join("scopes.bin"), b"").unwrap();
        fs::write(log_dir.join("outside.bin"), b"").unwrap();
        fs::write(log_dir.join("fe_lockfile.log"), b"lockfile error\n").unwrap();
        fs::write(log_dir.join("fe_hrm.log"), b"blocked by fe:lockfile\n").unwrap();

        let snap_code = run_ci_evidence(&[
            root.to_string_lossy().to_string(),
            "snapshot".to_string(),
            ".agent/reports/ci-parity/logs/run-1".to_string(),
            "--contracts".to_string(),
        ]);
        assert_eq!(snap_code, EXIT_OK);

        assert_eq!(
            run_ci_evidence(&[
                root.to_string_lossy().to_string(),
                "target".to_string(),
                ".agent/reports/ci-parity/logs/run-1/fe_lockfile.target.json".to_string(),
                "fe:lockfile".to_string(),
                "fp_lock".to_string(),
                "fail".to_string(),
                ".agent/reports/ci-parity/logs/run-1/fe_lockfile.log".to_string(),
                "1".to_string(),
                "1000".to_string(),
                "".to_string(),
                "--contracts".to_string(),
            ]),
            EXIT_OK
        );
        assert_eq!(
            run_ci_evidence(&[
                root.to_string_lossy().to_string(),
                "target".to_string(),
                ".agent/reports/ci-parity/logs/run-1/fe_hrm.target.json".to_string(),
                "fe:hrm".to_string(),
                "fp_hrm".to_string(),
                "blocked".to_string(),
                ".agent/reports/ci-parity/logs/run-1/fe_hrm.log".to_string(),
                "0".to_string(),
                "0".to_string(),
                "".to_string(),
                "--contracts".to_string(),
            ]),
            EXIT_OK
        );

        let pub_code = run_ci_evidence(&[
            root.to_string_lossy().to_string(),
            "publish".to_string(),
            ".agent/reports/ci-parity/logs/run-1".to_string(),
            ".agent/reports/ci-parity/logs/run-1/source-before.json".to_string(),
            "deadbeef".to_string(),
            "HEAD".to_string(),
            "full".to_string(),
            "fail".to_string(),
            ".agent/reports/ci-parity/logs/run-1/scopes.bin".to_string(),
            ".agent/reports/ci-parity/logs/run-1/outside.bin".to_string(),
            "--contracts".to_string(),
        ]);
        assert_eq!(pub_code, EXIT_OK);

        let cache = root.join(".agent/reports/ci-parity/cache");
        assert!(
            cache.join("fe_lockfile-fp_lock.fail").is_file(),
            "real fail target must still write negative cache marker"
        );
        assert!(
            !cache.join("fe_hrm-fp_hrm.fail").exists() && !cache.join("fe_hrm-fp_hrm.ok").exists(),
            "blocked target must NOT write fake compile .fail/.ok cache marker"
        );

        let _ = fs::remove_dir_all(&root);
    }
}

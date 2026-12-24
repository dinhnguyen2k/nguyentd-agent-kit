use crate::common::{
    canonical_json, lexically_normalize, resolve_target_root, sha256_hex, to_posix_rel, EXIT_FAIL,
    EXIT_INVALID_ARGS, EXIT_OK, EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use crate::contracts::{
    derive_task_manifest, freeze_task_set, prepare_dispatch_assignment, read_task_contract,
    validate_dispatch_contract, verify_frozen_task_set,
};
use crate::guard::{evaluate_boundary_payload, GuardOptions};
use crate::lifecycle::{
    arm_session_continuation, build_changed_lines_map_from_checks, check_lsp_circuit,
    check_subagent_stop_gate, evaluate_main_stop_gate, record_lsp_outcome, record_session_edit,
    record_session_slice_completed, reset_session_turn_counters, update_session_todo_state,
    write_single_session,
};
use crate::ui_audit::audit_tsx_ux_with_options;
use crate::verification_evidence::validate_ui_probe_evidence;
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("{prefix}{}-{seq}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone)]
struct SkillEntry {
    description: String,
}

#[derive(Clone)]
struct AgentEntry {
    file: PathBuf,
}

struct ValidatorCtx {
    root: PathBuf,
    is_standalone_kit: bool,
    skill_root: PathBuf,
    quarantine_skill_root: PathBuf,
    agent_root: PathBuf,
    workflow_root: PathBuf,
    eval_root: PathBuf,
    governance_path: PathBuf,
    contract_root: PathBuf,
    registry_path: PathBuf,
    manifest_schema_path: PathBuf,
    context_budget_path: PathBuf,
    metrics_schema_path: PathBuf,
    skills: BTreeMap<String, SkillEntry>,
    quarantined_skills: BTreeMap<String, PathBuf>,
    quarantined_skill_names: BTreeSet<String>,
    agents: BTreeMap<String, AgentEntry>,
    covered_skills: BTreeSet<String>,
    /// Tên verb trong cli-registry.json (args[0], hoặc id nếu không có args), dùng cho I9.
    cli_verbs: BTreeSet<String>,
    /// Đầu ra `--help` thành công theo verb, dùng cho I9.
    cli_help: BTreeMap<String, String>,
    errors: Vec<String>,
    warnings: Vec<String>,
}

impl ValidatorCtx {
    fn new(root: &Path) -> Self {
        let is_standalone_kit =
            root.join("bin/install.js").exists() && root.join("core/.agent-core").exists();
        let contract_root = root.join(".agent/contracts");
        let mut quarantined_skill_names = BTreeSet::new();
        for s in [
            "webapp-testing",
            "concise-planning",
            "strategic-research",
            "docs-architect",
            "incident-responder",
        ] {
            quarantined_skill_names.insert(s.to_string());
        }
        Self {
            root: root.to_path_buf(),
            is_standalone_kit,
            skill_root: root.join(".agent/skills"),
            quarantine_skill_root: root.join(".agent/quarantine/skills"),
            agent_root: root.join(".agent/agents"),
            workflow_root: root.join(".agent/workflows"),
            eval_root: root.join(".agent/evals/cases"),
            governance_path: root.join(".agent/knowledge/skill-governance.json"),
            registry_path: contract_root.join("agent-registry.json"),
            manifest_schema_path: contract_root.join("task-manifest.schema.json"),
            context_budget_path: contract_root.join("context-budget.json"),
            metrics_schema_path: contract_root.join("agent-run-metrics.schema.json"),
            contract_root,
            skills: BTreeMap::new(),
            quarantined_skills: BTreeMap::new(),
            quarantined_skill_names,
            agents: BTreeMap::new(),
            covered_skills: BTreeSet::new(),
            cli_verbs: BTreeSet::new(),
            cli_help: BTreeMap::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn rel(&self, path: &Path) -> String {
        to_posix_rel(&self.root, path)
    }

    fn read_json(&mut self, path: &Path) -> Option<Value> {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(err) => {
                self.errors
                    .push(format!("{}: invalid JSON ({err})", self.rel(path)));
                return None;
            }
        };
        match serde_json::from_str::<Value>(&raw) {
            Ok(v) => Some(v),
            Err(err) => {
                self.errors
                    .push(format!("{}: invalid JSON ({err})", self.rel(path)));
                None
            }
        }
    }
}

fn walk_matching<F>(dir: &Path, predicate: &F) -> Vec<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    let mut out = Vec::new();
    walk_matching_rec(dir, predicate, &mut out);
    out.sort();
    out
}

fn walk_matching_rec<F>(dir: &Path, predicate: &F, out: &mut Vec<PathBuf>)
where
    F: Fn(&Path) -> bool,
{
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                if name_str == "node_modules" {
                    continue;
                }
                walk_matching_rec(&path, predicate, out);
            } else if ft.is_symlink() {
                if path.is_dir() {
                    if name_str == "node_modules" {
                        continue;
                    }
                    walk_matching_rec(&path, predicate, out);
                } else if predicate(&path) {
                    out.push(path);
                }
            } else if predicate(&path) {
                out.push(path);
            }
        }
    }
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.ends_with(ext))
        .unwrap_or(false)
}

fn strip_outer_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum ContKind {
    List,
    Scalar,
}

fn parse_frontmatter(content: &str) -> (Option<BTreeMap<String, String>>, Vec<String>) {
    static FIELD_RE: OnceLock<Regex> = OnceLock::new();
    static LIST_ITEM_RE: OnceLock<Regex> = OnceLock::new();
    static SCALAR_CONT_RE: OnceLock<Regex> = OnceLock::new();

    let field_re =
        FIELD_RE.get_or_init(|| Regex::new(r"^([A-Za-z][A-Za-z0-9_-]*):\s*(.*)$").unwrap());
    let list_re = LIST_ITEM_RE.get_or_init(|| Regex::new(r"^\s*-\s+").unwrap());
    let scalar_re = SCALAR_CONT_RE.get_or_init(|| Regex::new(r"^\s+\S").unwrap());

    let normalized = content.replace("\r\n", "\n");
    let mut lines = normalized.split('\n');
    let Some(first) = lines.next() else {
        return (None, Vec::new());
    };
    if !first.starts_with("---") || first[3..].chars().any(|c| !c.is_whitespace()) {
        return (None, Vec::new());
    }

    let mut fm_lines = Vec::new();
    let mut found_end = false;
    for line in lines {
        if line.starts_with("---") && line[3..].chars().all(|c| c.is_whitespace()) {
            found_end = true;
            break;
        }
        fm_lines.push(line);
    }
    if !found_end {
        return (None, Vec::new());
    }

    let mut metadata: BTreeMap<String, String> = BTreeMap::new();
    let mut top_keys: Vec<String> = Vec::new();
    let mut cont_key: Option<String> = None;
    let mut cont_kind: Option<ContKind> = None;

    for line in fm_lines {
        if let (Some(ref key), Some(ContKind::List)) = (&cont_key, cont_kind) {
            if list_re.is_match(line) {
                let raw_item = list_re.replace(line, "");
                let item = strip_outer_quotes(raw_item.trim()).to_string();
                if !item.is_empty() {
                    let cur = metadata.entry(key.clone()).or_default();
                    if cur.is_empty() {
                        *cur = item;
                    } else {
                        cur.push(' ');
                        cur.push_str(&item);
                    }
                }
                continue;
            }
        }
        if let (Some(ref key), Some(ContKind::Scalar)) = (&cont_key, cont_kind) {
            if scalar_re.is_match(line) {
                let item = line.trim();
                let cur = metadata.entry(key.clone()).or_default();
                if cur.is_empty() {
                    *cur = item.to_string();
                } else {
                    cur.push(' ');
                    cur.push_str(item);
                }
                continue;
            }
        }
        cont_key = None;
        cont_kind = None;

        let Some(cap) = field_re.captures(line) else {
            continue;
        };
        let key = cap[1].to_string();
        if line.starts_with(&format!("{key}:")) {
            top_keys.push(key.clone());
        }
        let val_raw = cap[2].trim();
        let val = if val_raw == ">" || val_raw == "|" || val_raw.is_empty() {
            String::new()
        } else {
            strip_outer_quotes(val_raw).to_string()
        };
        metadata.insert(key.clone(), val);
        if val_raw == ">" || val_raw == "|" {
            cont_key = Some(key);
            cont_kind = Some(ContKind::Scalar);
        } else if val_raw.is_empty() {
            cont_key = Some(key);
            cont_kind = Some(ContKind::List);
        }
    }

    (Some(metadata), top_keys)
}

fn strip_fenced_blocks(content: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut fence_char = b'`';
    let mut fence_len = 0usize;

    for line in content.split('\n') {
        let trimmed = line.trim_start();
        if !in_fence {
            let first = trimmed.as_bytes().first().copied().unwrap_or(0);
            if first == b'`' || first == b'~' {
                let count = trimmed.bytes().take_while(|&b| b == first).count();
                if count >= 3 {
                    in_fence = true;
                    fence_char = first;
                    fence_len = count;
                    continue;
                }
            }
            out.push(line);
        } else {
            let first = trimmed.as_bytes().first().copied().unwrap_or(0);
            if first == fence_char {
                let count = trimmed.bytes().take_while(|&b| b == fence_char).count();
                if count >= fence_len && trimmed[count..].trim().is_empty() {
                    in_fence = false;
                    continue;
                }
            }
        }
    }
    out.join("\n")
}

fn validate_skills_and_quarantine(ctx: &mut ValidatorCtx) {
    static THIN_ADAPTER_RE: OnceLock<Regex> = OnceLock::new();
    static ACTIVATION_RE: OnceLock<Regex> = OnceLock::new();
    let thin_re = THIN_ADAPTER_RE.get_or_init(|| {
        Regex::new(r"(?i)bộ chuyển tiếp workflow|workflow adapter|làm theo [`']?\.agent/workflows/")
            .unwrap()
    });
    let activation_re = ACTIVATION_RE.get_or_init(|| Regex::new(r"(?i)\buse\b|\bwhen\b").unwrap());
    let allowed_fields: HashSet<&str> = HashSet::from([
        "name",
        "description",
        "license",
        "compatibility",
        "metadata",
        "allowed-tools",
    ]);

    for skill_file in walk_matching(&ctx.skill_root, &|p| {
        p.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
    }) {
        let dir_name = skill_file
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let label = ctx.rel(&skill_file);
        let Ok(content) = fs::read_to_string(&skill_file) else {
            ctx.errors.push(format!("{label}: unreadable SKILL.md"));
            continue;
        };
        let (meta_opt, top_keys) = parse_frontmatter(&content);
        let Some(meta) = meta_opt else {
            ctx.errors.push(format!("{label}: missing YAML frontmatter"));
            continue;
        };

        let name = meta.get("name").cloned().unwrap_or_default();
        let desc = meta.get("description").cloned().unwrap_or_default();
        if name.is_empty() {
            ctx.errors.push(format!("{label}: missing name"));
        }
        if desc.is_empty() {
            ctx.errors.push(format!("{label}: missing description"));
        }
        if !name.is_empty() && name != dir_name {
            ctx.errors.push(format!(
                "{label}: name '{name}' does not match directory '{dir_name}'"
            ));
        }

        for k in top_keys {
            if !allowed_fields.contains(k.as_str()) {
                ctx.warnings.push(format!(
                    "{label}: non-portable top-level frontmatter field '{k}'; move it under metadata"
                ));
            }
        }

        if !name.is_empty() {
            ctx.skills.insert(
                name.clone(),
                SkillEntry {
                    description: desc.clone(),
                },
            );
        }

        let lines = content.split('\n').count();
        let bytes = content.len();
        if lines > 200 || bytes > 12288 {
            ctx.errors.push(format!(
                "{label}: {lines} lines / {bytes} bytes exceeds hard cap (200 lines / 12288 bytes); move detail to references/"
            ));
        } else if lines > 120 || bytes > 8192 {
            ctx.warnings.push(format!(
                "{label}: {lines} lines / {bytes} bytes; consider keeping SKILL.md <= 120 lines / 8192 bytes"
            ));
        }

        let is_thin = ctx.workflow_root.join(format!("{dir_name}.md")).exists()
            && thin_re.is_match(&content);
        if is_thin && (lines > 24 || bytes > 2048) {
            ctx.warnings.push(format!(
                "{label}: thin workflow adapter is {lines} lines / {bytes} bytes (target <= 24 lines / 2048 bytes)"
            ));
        }

        if !desc.is_empty() && !activation_re.is_match(&desc) {
            ctx.warnings.push(format!(
                "{label}: description has no clear activation trigger"
            ));
        }
    }

    for skill_file in walk_matching(&ctx.quarantine_skill_root, &|p| {
        p.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
    }) {
        let dir_name = skill_file
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let label = ctx.rel(&skill_file);
        let Ok(content) = fs::read_to_string(&skill_file) else {
            ctx.errors
                .push(format!("{label}: quarantined skill missing name"));
            continue;
        };
        let (meta_opt, _) = parse_frontmatter(&content);
        let name = meta_opt
            .and_then(|m| m.get("name").cloned())
            .unwrap_or_default();
        if name.is_empty() {
            ctx.errors
                .push(format!("{label}: quarantined skill missing name"));
            continue;
        }
        if name != dir_name {
            ctx.errors.push(format!(
                "{label}: name '{name}' does not match directory '{dir_name}'"
            ));
        }
        ctx.quarantined_skills.insert(name.clone(), skill_file);
        ctx.quarantined_skill_names.insert(name);
    }
}

fn check_skill_references(
    ctx: &mut ValidatorCtx,
    path: &Path,
    content: &str,
    skill_dir: Option<&Path>,
    check_quarantined: bool,
) {
    static SKILL_COLON_RE: OnceLock<Regex> = OnceLock::new();
    static AT_SKILL_RE: OnceLock<Regex> = OnceLock::new();
    static SKILL_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static ANY_SKILL_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static LOCAL_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static MD_LINK_RE: OnceLock<Regex> = OnceLock::new();
    static URL_SCHEME_RE: OnceLock<Regex> = OnceLock::new();

    let sc_re = SKILL_COLON_RE.get_or_init(|| Regex::new(r"\[skill:([a-z0-9-]+)\]").unwrap());
    let at_re = AT_SKILL_RE.get_or_init(|| Regex::new(r"@\[skills/([a-z0-9-]+)\]").unwrap());
    let sp_re =
        SKILL_PATH_RE.get_or_init(|| Regex::new(r"\.agent/skills/([a-z0-9-]+)/SKILL\.md").unwrap());
    let any_sp_re =
        ANY_SKILL_PATH_RE.get_or_init(|| Regex::new(r"\.agent/skills/([a-z0-9-]+)").unwrap());
    let local_re = LOCAL_PATH_RE.get_or_init(|| {
        Regex::new(r"`((?:scripts|resources|references|sub-skills)/[A-Za-z0-9_.-][A-Za-z0-9_./-]*)`")
            .unwrap()
    });
    let md_link_re = MD_LINK_RE.get_or_init(|| Regex::new(r"\[[^\]]*\]\(([^)]+)\)").unwrap());
    let scheme_re = URL_SCHEME_RE.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());

    let label = ctx.rel(path);
    let prose = strip_fenced_blocks(content);

    for cap in sc_re.captures_iter(&prose) {
        let name = &cap[1];
        if !ctx.skills.contains_key(name) {
            ctx.errors.push(format!("{label}: missing [skill:{name}]"));
        }
    }
    for cap in at_re.captures_iter(&prose) {
        let name = &cap[1];
        if !ctx.skills.contains_key(name) {
            ctx.errors
                .push(format!("{label}: missing @[skills/{name}]"));
        }
    }
    for cap in sp_re.captures_iter(&prose) {
        let name = &cap[1];
        if !ctx.skills.contains_key(name) {
            ctx.errors
                .push(format!("{label}: missing skill path '{name}'"));
        }
    }

    if check_quarantined {
        let mut reported_q = HashSet::new();
        for cap in sc_re.captures_iter(&prose) {
            let name = &cap[1];
            if ctx.quarantined_skill_names.contains(name) && reported_q.insert(name.to_string()) {
                ctx.errors.push(format!(
                    "{label}: references quarantined/removed skill '{name}'"
                ));
            }
        }
        for cap in at_re.captures_iter(&prose) {
            let name = &cap[1];
            if ctx.quarantined_skill_names.contains(name) && reported_q.insert(name.to_string()) {
                ctx.errors.push(format!(
                    "{label}: references quarantined/removed skill '{name}'"
                ));
            }
        }
        for cap in any_sp_re.captures_iter(&prose) {
            let m = cap.get(0).unwrap();
            let name = &cap[1];
            let next = prose[m.end()..].chars().next();
            let valid_boundary = match next {
                None => true,
                Some('/') => true,
                Some(c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            };
            if valid_boundary
                && ctx.quarantined_skill_names.contains(name)
                && reported_q.insert(name.to_string())
            {
                ctx.errors.push(format!(
                    "{label}: references quarantined/removed skill '{name}'"
                ));
            }
        }
    }

    if let Some(sdir) = skill_dir {
        for cap in local_re.captures_iter(content) {
            let target = cap[1].trim_end_matches(&['.', ',', ':', ';', ')'][..]);
            if target.contains('*')
                || target.contains('{')
                || target.contains('}')
                || target.contains('<')
                || target.contains('>')
                || target.contains('[')
                || target.contains(']')
            {
                continue;
            }
            if !sdir.join(target).exists() {
                ctx.errors
                    .push(format!("{label}: missing skill-local path '{target}'"));
            }
        }
    }

    let file_dir = path.parent().unwrap_or(&ctx.root);
    for cap in md_link_re.captures_iter(&prose) {
        let raw = &cap[1];
        let target = raw.split('#').next().unwrap_or("").trim();
        if target.is_empty()
            || target.starts_with('#')
            || scheme_re.is_match(target)
            || target.starts_with('/')
        {
            continue;
        }
        let resolved = lexically_normalize(&file_dir.join(target));
        if !resolved.exists() {
            ctx.errors
                .push(format!("{label}: broken relative link '{raw}'"));
        }
    }
}

fn validate_agents_and_workflows(ctx: &mut ValidatorCtx) {
    if let Ok(rd) = fs::read_dir(&ctx.skill_root) {
        let mut dirs: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for skill_dir in dirs {
            let top_skill = skill_dir.join("SKILL.md");
            for md_file in walk_matching(&skill_dir, &|p| has_ext(p, ".md")) {
                let Ok(content) = fs::read_to_string(&md_file) else {
                    ctx.errors.push(format!(
                        "{}: dangling symlink or unreadable markdown file",
                        ctx.rel(&md_file)
                    ));
                    continue;
                };
                let is_top = md_file == top_skill;
                check_skill_references(ctx, &md_file, &content, Some(&skill_dir), is_top);
            }
        }
    }

    for agent_file in walk_matching(&ctx.agent_root, &|p| has_ext(p, ".md")) {
        let label = ctx.rel(&agent_file);
        let Ok(content) = fs::read_to_string(&agent_file) else {
            ctx.errors
                .push(format!("{label}: unreadable agent markdown file"));
            continue;
        };
        let (meta_opt, _) = parse_frontmatter(&content);
        let name = meta_opt
            .as_ref()
            .and_then(|m| m.get("name"))
            .cloned()
            .unwrap_or_default();
        let desc = meta_opt
            .as_ref()
            .and_then(|m| m.get("description"))
            .cloned()
            .unwrap_or_default();
        if name.is_empty() || desc.is_empty() {
            ctx.errors
                .push(format!("{label}: invalid agent frontmatter"));
        }
        if !name.is_empty() {
            ctx.agents.insert(
                name,
                AgentEntry {
                    file: agent_file.clone(),
                },
            );
        }
        if let Some(skills_raw) = meta_opt.as_ref().and_then(|m| m.get("skills")) {
            for sname in skills_raw.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if !ctx.skills.contains_key(sname) {
                    ctx.errors
                        .push(format!("{label}: declares missing skill '{sname}'"));
                }
            }
        }
        check_skill_references(ctx, &agent_file, &content, None, false);
        let lines = content.split('\n').count();
        if lines > 220 {
            ctx.warnings.push(format!(
                "{label}: {lines} lines; specialist profiles should primarily route"
            ));
        }
    }

    for wf_file in walk_matching(&ctx.workflow_root, &|p| has_ext(p, ".md")) {
        let Ok(content) = fs::read_to_string(&wf_file) else {
            continue;
        };
        let is_readme = wf_file.file_name().and_then(|n| n.to_str()) == Some("README.md");
        check_skill_references(ctx, &wf_file, &content, None, !is_readme);
    }
}

fn validate_evals_and_rules(ctx: &mut ValidatorCtx) {
    for eval_file in walk_matching(&ctx.eval_root, &|p| has_ext(p, ".json")) {
        let label = ctx.rel(&eval_file);
        let Some(data) = ctx.read_json(&eval_file) else {
            continue;
        };
        let Some(cases) = data.get("cases").and_then(|v| v.as_array()) else {
            ctx.errors
                .push(format!("{label}: cases must be an array"));
            continue;
        };
        for tc in cases {
            let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let query = tc.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let skills_arr = tc.get("skills").and_then(|v| v.as_array());
            if id.is_empty() || query.is_empty() || skills_arr.is_none() {
                ctx.errors.push(format!(
                    "{label}: each case needs id, query, and skills[]"
                ));
                continue;
            }
            let expected_ok = tc
                .get("expected_behavior")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if !expected_ok {
                ctx.errors.push(format!(
                    "{label}:{id}: expected_behavior must be non-empty"
                ));
            }
            for sk in skills_arr.unwrap() {
                if let Some(sname) = sk.as_str() {
                    ctx.covered_skills.insert(sname.to_string());
                    if !ctx.skills.contains_key(sname) {
                        ctx.errors
                            .push(format!("{label}:{id}: missing skill '{sname}'"));
                    }
                }
            }
        }
    }

    for name in ctx.skills.keys() {
        if name.starts_with("cogain-") && !ctx.covered_skills.contains(name) {
            ctx.errors.push(format!(
                ".agent/evals: project skill '{name}' has no behavior case"
            ));
        }
    }

    let rules_dir = ctx.root.join(".agent/rules");
    for rule_file in walk_matching(&rules_dir, &|p| has_ext(p, ".md")) {
        if let Ok(content) = fs::read_to_string(&rule_file) {
            let chars = content.encode_utf16().count();
            if chars > 12_000 {
                ctx.warnings.push(format!(
                    "{}: {chars} chars; consider progressive disclosure",
                    ctx.rel(&rule_file)
                ));
            }
        }
    }

    // Check dead `.agent/rules/<file>.md` references across core rules, workflows, AGY headers & registry
    static RULE_REF_RE: OnceLock<Regex> = OnceLock::new();
    let rule_ref_re =
        RULE_REF_RE.get_or_init(|| Regex::new(r"\.agent/rules/([A-Za-z0-9_.-]+\.md)").unwrap());
    let mut files_to_scan: Vec<PathBuf> = vec![
        ctx.root.join("AI_RULES.md"),
        ctx.root.join("AGENTS.md"),
        ctx.root.join(".agent/contracts/agent-registry.json"),
    ];
    files_to_scan.extend(walk_matching(&ctx.workflow_root, &|p| has_ext(p, ".md")));
    files_to_scan.extend(walk_matching(
        &ctx.root.join(".agent/harness/agy/agents"),
        &|p| has_ext(p, ".md"),
    ));
    for fpath in files_to_scan {
        let Ok(content) = fs::read_to_string(&fpath) else {
            continue;
        };
        let label = ctx.rel(&fpath);
        for cap in rule_ref_re.captures_iter(&content) {
            let rfile = &cap[1];
            if !rules_dir.join(rfile).exists() {
                ctx.errors.push(format!(
                    "{label}: dead rule reference '.agent/rules/{rfile}'"
                ));
            }
        }
    }
}

fn parse_yaml_string_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let has_comma = inner.contains(',');
    let iter: Box<dyn Iterator<Item = &str>> = if has_comma {
        Box::new(inner.split(','))
    } else {
        Box::new(inner.split_whitespace())
    };
    iter.map(|s| strip_outer_quotes(s.trim()).to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn strip_frontmatter_body(content: &str) -> Option<&str> {
    let normalized_start = if content.starts_with("---\r\n") {
        5
    } else if content.starts_with("---\n") {
        4
    } else {
        return None;
    };
    let rest = &content[normalized_start..];
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare.starts_with("---") && bare[3..].chars().all(|c| c.is_whitespace()) {
            return Some(&rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    None
}

fn validate_core_rule_wiring(ctx: &mut ValidatorCtx) {
    // INV-AI-01: Cấm nạp trùng AI_RULES.md ở OMP (không được tồn tại .omp/RULES.md hay .agent/harness/omp/RULES.md)
    for dup_rules in [".omp/RULES.md", ".agent/harness/omp/RULES.md"] {
        let p = ctx.root.join(dup_rules);
        if p.exists() || fs::symlink_metadata(&p).is_ok() {
            ctx.errors.push(format!(
                "{dup_rules}: vi phạm INV-AI-01 (nạp trùng AI_RULES.md với AGENTS.md trên OMP); chạy install-harness-wiring.sh để gỡ bỏ."
            ));
        }
    }
    // INV-AI-01: OMP chỉ lọc `AGENTS.md` theo tên cho subagent; `CLAUDE.md` lọt qua nên worker nạp AI_RULES.md lần 2.
    if ctx.root.join("CLAUDE.md").exists() {
        for cfg in [".agent/harness/omp/config.yml", ".omp/config.yml"] {
            let p = ctx.root.join(cfg);
            if p.exists() && !fs::read_to_string(&p).unwrap_or_default().contains("context-file:project:CLAUDE.md") {
                ctx.errors.push(format!(
                    "{cfg}: thiếu `disabledExtensions: [context-file:project:CLAUDE.md]`, subagent OMP nạp AI_RULES.md 2 lần (CLAUDE.md + subagent-core-rules) - INV-AI-01."
                ));
            }
        }
    }

    // INV-01 & INV-02: subagent-core-rules.md bắt buộc tồn tại, đọc được, parse YAML agents: hợp lệ (không chứa main), phủ đủ subagent OMP và đồng bộ AI_RULES.md
    let subagent_rules = ctx.root.join(".agent/harness/omp/rules/subagent-core-rules.md");
    let raw = match fs::read_to_string(&subagent_rules) {
        Ok(s) => s,
        Err(e) => {
            ctx.errors.push(format!(
                ".agent/harness/omp/rules/subagent-core-rules.md: thiếu hoặc không đọc được ({e}); chạy bash .agent/scripts/install-harness-wiring.sh để sinh lại."
            ));
            return;
        }
    };
    let (meta_opt, _) = parse_frontmatter(&raw);
    let Some(meta) = meta_opt else {
        ctx.errors.push(
            ".agent/harness/omp/rules/subagent-core-rules.md: thiếu YAML frontmatter hợp lệ."
                .to_string(),
        );
        return;
    };
    let declared_agents: Vec<String> = meta
        .get("agents")
        .map(|v| parse_yaml_string_list(v))
        .unwrap_or_default();
    if declared_agents.is_empty() {
        ctx.errors.push(
            ".agent/harness/omp/rules/subagent-core-rules.md: thiếu danh sách `agents:` trong frontmatter."
                .to_string(),
        );
    } else if declared_agents
        .iter()
        .any(|a| a.eq_ignore_ascii_case("main"))
    {
        ctx.errors.push(
            ".agent/harness/omp/rules/subagent-core-rules.md: frontmatter `agents:` cấm chứa `main` (gây nạp trùng AI_RULES.md ở Main)."
                .to_string(),
        );
    }

    let omp_agents_dir = ctx.root.join(".agent/harness/omp/agents");
    if omp_agents_dir.is_dir() {
        let declared_set: HashSet<&str> = declared_agents.iter().map(|s| s.as_str()).collect();
        let expected_agents: Vec<String> = walk_matching(&omp_agents_dir, &|p| has_ext(p, ".md"))
            .into_iter()
            .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).map(String::from))
            .filter(|name| !name.eq_ignore_ascii_case("main"))
            .collect();
        let missing: Vec<String> = expected_agents
            .into_iter()
            .filter(|a| !declared_set.contains(a.as_str()))
            .collect();
        if !missing.is_empty() {
            ctx.errors.push(format!(
                ".agent/harness/omp/rules/subagent-core-rules.md: `agents:` bỏ sót subagent OMP [{}]; chạy install-harness-wiring.sh để đồng bộ.",
                missing.join(", ")
            ));
        }
    }

    let ai_rules_path = ctx.root.join("AI_RULES.md");
    if let Ok(ai_rules_raw) = fs::read_to_string(&ai_rules_path) {
        let body = strip_frontmatter_body(&raw).unwrap_or("");
        if body.replace("\r\n", "\n").trim() != ai_rules_raw.replace("\r\n", "\n").trim() {
            ctx.errors.push(
                ".agent/harness/omp/rules/subagent-core-rules.md: nội dung lệch AI_RULES.md; chạy bash .agent/scripts/install-harness-wiring.sh để đồng bộ."
                    .to_string(),
            );
        }
    }
}

fn validate_local_test_excludes(ctx: &mut ValidatorCtx) {
    if !ctx.root.join(".git").exists() {
        return;
    }
    let git_exclude = crate::shell_accel::resolve_git_info_exclude_fast(&ctx.root);
    let content = fs::read_to_string(&git_exclude).unwrap_or_default();
    let lines: HashSet<&str> = content.lines().map(str::trim).collect();
    let missing: Vec<&str> = crate::local_commit::LOCAL_FRONTEND_TEST_EXCLUDES
        .iter()
        .copied()
        .filter(|pat| !lines.contains(pat))
        .collect();
    if !missing.is_empty() {
        ctx.errors.push(format!(
            "{}: thiếu mẫu loại trừ test frontend cục bộ [{}]; chạy `.agent/scripts/install-harness-wiring.sh` để đồng bộ.",
            git_exclude.display(),
            missing.join(", ")
        ));
    }
}

fn validate_harness_links(ctx: &mut ValidatorCtx) {
    if ctx.is_standalone_kit {
        return;
    }
    // INV-03: Kiểm tra nguồn luật cốt lõi tách biệt hoàn toàn với canonicalize(skill_root).
    validate_core_rule_wiring(ctx);
    validate_local_test_excludes(ctx);

    let Ok(canon_skill_root) = fs::canonicalize(&ctx.skill_root) else {
        ctx.errors.push(
            ".agent/skills: không resolve được thư mục skill chuẩn khi kiểm tra symlink harness."
                .to_string(),
        );
        return;
    };
    for link in [".agents/skills", ".codex/skills", ".claude/skills"] {
        let p = ctx.root.join(link);
        if !p.exists() {
            ctx.errors
                .push(format!("{link}: missing harness skill link"));
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&p) {
            if !meta.file_type().is_symlink() {
                ctx.warnings.push(format!(
                    "{link}: expected a symlink to canonical .agent/skills"
                ));
            }
        }
        match fs::canonicalize(&p) {
            Ok(resolved) if resolved == canon_skill_root => {}
            _ => {
                ctx.errors
                    .push(format!("{link}: does not resolve to .agent/skills"));
            }
        }
    }
}

/// Agent OMP built-in không nằm trong registry (allowlist có chủ đích cho bất biến I7).
const OMP_BUILTIN_AGENTS: [&str; 1] = ["task"];

/// Khối cấu hình OMP theo tên agent; khóa con thụt 4 khoảng trắng.
const OMP_AGENT_BLOCKS: [&str; 3] = ["agentModelOverrides", "agentAdvisor", "agentSoftRequestBudget"];

/// Lấy các cặp (khối, agent) từ `config.yml`, không cần YAML parser.
fn omp_config_agent_keys(text: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let mut current: Option<&'static str> = None;
    for line in text.lines() {
        if let Some(block) = OMP_AGENT_BLOCKS.iter().find(|b| line.trim_end() == format!("  {b}:")) {
            current = Some(block);
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Some(rest) = line.strip_prefix("    ") else {
            current = None;
            continue;
        };
        if let (Some(block), Some((key, _))) = (current, rest.split_once(':')) {
            if !key.is_empty() && !key.starts_with(' ') {
                out.push((block, key.to_string()));
            }
        }
    }
    out
}

/// I7: mọi tên agent trong `config.yml` và `AUDIT_AGENTS` phải có trong registry (trừ built-in); đồng thời kiểm hợp đồng bảo mật.
fn validate_security_and_agent_names(ctx: &mut ValidatorCtx) {
    ctx.errors.extend(crate::security_scan::validate_contract_files(&ctx.root));

    let registry_path = ctx.registry_path.clone();
    let names: std::collections::HashSet<String> = ctx
        .read_json(&registry_path)
        .and_then(|r| {
            r.get("agents")?.as_array().map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name")?.as_str().map(str::to_string))
                    .collect()
            })
        })
        .unwrap_or_default();

    let config_path = ctx.root.join(".agent/harness/omp/config.yml");
    match std::fs::read_to_string(&config_path) {
        Ok(text) => {
            for (block, agent) in omp_config_agent_keys(&text) {
                if !names.contains(&agent) && !OMP_BUILTIN_AGENTS.contains(&agent.as_str()) {
                    ctx.errors.push(format!(
                        ".agent/harness/omp/config.yml: task.{block} trỏ tới agent '{agent}' không có trong agent-registry.json (I7)"
                    ));
                }
            }
        }
        Err(e) => ctx.errors.push(format!(".agent/harness/omp/config.yml: không đọc được ({e})")),
    }
    for agent in crate::hook_runner::AUDIT_AGENTS {
        if !names.contains(agent) {
            ctx.errors.push(format!(
                ".agent/tools/cogain-fast/src/hook_runner.rs: AUDIT_AGENTS chứa '{agent}' không có trong agent-registry.json (I7)"
            ));
        }
    }
}

fn validate_agent_registry(ctx: &mut ValidatorCtx) {
    if !ctx.registry_path.exists() {
        ctx.errors.push(
            ".agent/contracts/agent-registry.json: missing runtime agent registry".to_string(),
        );
        return;
    }
    let registry_path = ctx.registry_path.clone();
    let Some(registry) = ctx.read_json(&registry_path) else {
        return;
    };
    let ver = registry.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    let agents_arr = registry.get("agents").and_then(|v| v.as_array());
    if (ver != 2 && ver != 3) || agents_arr.is_none() {
        ctx.errors.push(
            ".agent/contracts/agent-registry.json: version 2 or 3 and agents[] are required"
                .to_string(),
        );
        return;
    }

    // INV-AI-02: Mọi mã R10-<id> trích dẫn trong .agent/rules/ hoặc .agent/agents/ phải khớp đúng ID thật trong agent-registry.json
    let mut valid_r10: HashSet<String> = HashSet::new();
    if let Some(checks) = registry
        .pointer("/enforcement/rules/code_conventions/checks")
        .and_then(|v| v.as_array())
    {
        valid_r10.extend(
            checks
                .iter()
                .filter_map(|c| c.get("id").and_then(|s| s.as_str()).map(String::from)),
        );
    }
    if let Some(rules_obj) = registry
        .pointer("/enforcement/rules")
        .and_then(|v| v.as_object())
    {
        for rule_val in rules_obj.values() {
            if let Some(raw_id) = rule_val.get("id").and_then(|s| s.as_str()) {
                if let Some(stripped) = raw_id.strip_prefix("R10-") {
                    valid_r10.insert(stripped.to_string());
                }
            }
        }
    }
    if !valid_r10.is_empty() {
        static R10_REF_RE: OnceLock<Regex> = OnceLock::new();
        let r10_re = R10_REF_RE.get_or_init(|| Regex::new(r"\bR10-([a-z0-9-]+)\b").unwrap());
        let mut scan_files = walk_matching(&ctx.root.join(".agent/rules"), &|p| has_ext(p, ".md"));
        scan_files.extend(walk_matching(&ctx.agent_root, &|p| has_ext(p, ".md")));
        for f in scan_files {
            if let Ok(txt) = fs::read_to_string(&f) {
                let label = ctx.rel(&f);
                for cap in r10_re.captures_iter(&txt) {
                    let id = &cap[1];
                    if !valid_r10.contains(id) {
                        ctx.errors.push(format!(
                            "{label}: vi phạm INV-AI-02 - tham chiếu 'R10-{id}' không tồn tại trong agent-registry.json"
                        ));
                    }
                }
            }
        }
    }

    let mut registered = HashSet::new();
    for entry in agents_arr.unwrap() {
        let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let kind = entry.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let write_paths = entry.get("write_paths").and_then(|v| v.as_array());
        let tools = entry.get("tools").and_then(|v| v.as_array());
        if name.is_empty() || kind.is_empty() || write_paths.is_none() || tools.is_none() {
            ctx.errors.push(
                ".agent/contracts/agent-registry.json: each agent needs name, kind, write_paths[], and tools[]"
                    .to_string(),
            );
            continue;
        }
        if !registered.insert(name.to_string()) {
            ctx.errors.push(format!(
                ".agent/contracts/agent-registry.json: duplicate agent '{name}'"
            ));
        }
        match entry.get("profile") {
            Some(Value::Null) | None => {}
            Some(Value::String(prof)) if ctx.root.join(prof).exists() => {
                if !ctx.agents.contains_key(name) {
                    ctx.errors.push(format!(
                        "{name}: registry entry has no matching agent frontmatter"
                    ));
                }
            }
            other => {
                let disp = other
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("{other:?}"));
                ctx.errors
                    .push(format!("{name}: registry profile '{disp}' does not exist"));
            }
        }
        let wp_len = write_paths.map(|a| a.len()).unwrap_or(0);
        if kind == "gate" && wp_len > 0 {
            ctx.errors
                .push(format!("{name}: gate agents must not declare write paths"));
        }
        if kind == "control" && wp_len > 0 {
            ctx.errors.push(format!(
                "{name}: control agents must not declare write paths"
            ));
        }
    }

    for name in ctx.agents.keys() {
        if !registered.contains(name) {
            ctx.errors.push(format!(
                "{name}: agent profile is not registered in agent-registry.json"
            ));
        }
    }
}

fn json_type_matches(value: &Value, expected: &str) -> bool {
    match expected {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        _ => true,
    }
}

fn validate_against_schema(
    value: &Value,
    root_schema: &Value,
    def: &Value,
    label: &str,
) -> Result<(), String> {
    let resolved = if let Some(r) = def.get("$ref").and_then(|v| v.as_str()) {
        let key = r.split('/').last().unwrap_or("");
        root_schema
            .pointer(&format!("/$defs/{key}"))
            .ok_or_else(|| format!("INVALID_SCHEMA: unknown $ref {r}"))?
    } else {
        def
    };

    if let Some(c) = resolved.get("const") {
        if value != c {
            return Err(format!("INVALID_SCHEMA: {label} must equal {c}"));
        }
    }
    if let Some(en) = resolved.get("enum").and_then(|v| v.as_array()) {
        if !en.contains(value) {
            return Err(format!("INVALID_SCHEMA: {label} has unsupported value"));
        }
    }
    if let Some(t) = resolved.get("type") {
        let ok = match t {
            Value::String(s) => json_type_matches(value, s),
            Value::Array(arr) => arr
                .iter()
                .filter_map(|x| x.as_str())
                .any(|s| json_type_matches(value, s)),
            _ => true,
        };
        if !ok {
            return Err(format!("INVALID_SCHEMA: {label} has invalid type"));
        }
    }
    if let Some(s) = value.as_str() {
        if let Some(min_len) = resolved.get("minLength").and_then(|v| v.as_u64()) {
            if s.trim().chars().count() < min_len as usize {
                return Err(format!("INVALID_SCHEMA: {label} has invalid string"));
            }
        }
        if let Some(pat) = resolved.get("pattern").and_then(|v| v.as_str()) {
            if let Ok(re) = Regex::new(pat) {
                if !re.is_match(s) {
                    return Err(format!("INVALID_SCHEMA: {label} has invalid string"));
                }
            }
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(min_v) = resolved.get("minimum").and_then(|v| v.as_f64()) {
            if n < min_v {
                return Err(format!("INVALID_SCHEMA: {label} below minimum"));
            }
        }
    }
    if let Some(arr) = value.as_array() {
        if let Some(min_items) = resolved.get("minItems").and_then(|v| v.as_u64()) {
            if arr.len() < min_items as usize {
                return Err(format!("INVALID_SCHEMA: {label} is empty"));
            }
        }
        if resolved.get("uniqueItems").and_then(|v| v.as_bool()) == Some(true) {
            let mut seen = HashSet::new();
            for item in arr {
                if !seen.insert(canonical_json(item)) {
                    return Err(format!("INVALID_SCHEMA: {label} has duplicates"));
                }
            }
        }
        if let Some(item_def) = resolved.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                validate_against_schema(item, root_schema, item_def, &format!("{label}[{idx}]"))?;
            }
        }
    } else if let Some(obj) = value.as_object() {
        if let Some(req) = resolved.get("required").and_then(|v| v.as_array()) {
            for k in req.iter().filter_map(|x| x.as_str()) {
                if !obj.contains_key(k) {
                    return Err(format!("INVALID_SCHEMA: {label}.{k} is missing"));
                }
            }
        }
        let props = resolved.get("properties").and_then(|v| v.as_object());
        let add_prop = resolved.get("additionalProperties");
        for (k, v) in obj {
            if let Some(p_def) = props.and_then(|p| p.get(k)) {
                validate_against_schema(v, root_schema, p_def, &format!("{label}.{k}"))?;
            } else if add_prop.and_then(|x| x.as_bool()) == Some(false) {
                return Err(format!("INVALID_SCHEMA: {label}.{k} is unknown"));
            } else if let Some(ap_def) = add_prop.filter(|x| x.is_object()) {
                validate_against_schema(v, root_schema, ap_def, &format!("{label}.{k}"))?;
            }
        }
    }
    Ok(())
}

fn glob_or_prefix_matches(path: &str, input: &str) -> bool {
    if !input.contains('*') && !input.contains('?') {
        let trimmed = input.trim_end_matches('/');
        return path == input || path.starts_with(&format!("{trimmed}/"));
    }
    let chars: Vec<char> = input.chars().collect();
    let mut pat = String::from("^");
    let mut i = 0usize;
    while i < chars.len() {
        if i + 2 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' && chars[i + 2] == '/' {
            pat.push_str("(?:.*/)?");
            i += 3;
        } else if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            pat.push_str(".*");
            i += 2;
        } else if chars[i] == '*' {
            pat.push_str("[^/]*");
            i += 1;
        } else if chars[i] == '?' {
            pat.push_str("[^/]");
            i += 1;
        } else {
            let mut buf = [0u8; 4];
            pat.push_str(&regex::escape(chars[i].encode_utf8(&mut buf)));
            i += 1;
        }
    }
    pat.push('$');
    Regex::new(&pat)
        .map(|re| re.is_match(path))
        .unwrap_or(false)
}

fn extract_fenced_task_block(content: &str, marker: &str, path_label: &str) -> Result<Value, String> {
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    let re = BLOCK_RE.get_or_init(|| {
        Regex::new(r"(?ms)^```(?:json[ \t]+)?(task-contract|task-lifecycle)[ \t]*\r?\n(.*?)^```[ \t]*\r?$").unwrap()
    });
    let mut matches = Vec::new();
    for cap in re.captures_iter(content) {
        if &cap[1] == marker {
            matches.push(cap[2].to_string());
        }
    }
    if matches.len() != 1 {
        return Err(format!(
            "INVALID_BLOCK: {path_label} requires exactly one {marker} block (found {})",
            matches.len()
        ));
    }
    serde_json::from_str::<Value>(&matches[0])
        .map_err(|e| format!("INVALID_JSON: {path_label}: {e}"))
}

fn validate_safe_repo_rel(root: &Path, rel: &str, must_exist: bool) -> Result<PathBuf, String> {
    if rel.is_empty()
        || Path::new(rel).is_absolute()
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.split('/').any(|s| s == "..")
    {
        return Err(format!("INVALID_PATH: invalid repository path {rel}"));
    }
    let abs = root.join(rel);
    if must_exist && !abs.exists() {
        return Err(format!("MISSING_PATH: {rel} does not exist"));
    }
    Ok(abs)
}

fn read_canonical_v2_contract(
    root: &Path,
    schema: &Value,
    contract_rel: &str,
    dispatch: bool,
) -> Result<(Value, Value, String, String), (String, &'static str)> {
    let abs = validate_safe_repo_rel(root, contract_rel, true)
        .map_err(|e| (e, "INVALID_PATH"))?;
    let content = fs::read_to_string(&abs)
        .map_err(|e| (format!("MISSING_PATH: {contract_rel}: {e}"), "MISSING_PATH"))?;
    let mut metadata = extract_fenced_task_block(&content, "task-contract", contract_rel)
        .map_err(|e| (e, "INVALID_BLOCK"))?;
    if let Some(def) = schema.pointer("/$defs/contract") {
        validate_against_schema(&metadata, schema, def, "contract")
            .map_err(|e| (e, "INVALID_SCHEMA"))?;
    }
    let lc_ref = metadata
        .get("lifecycle_ref")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let lc_abs = validate_safe_repo_rel(root, &lc_ref, true)
        .map_err(|e| (e, "INVALID_PATH"))?;
    if lc_abs.parent() != abs.parent() {
        return Err((
            "INVALID_LIFECYCLE: overview must be in the same task root".to_string(),
            "INVALID_LIFECYCLE",
        ));
    }
    let lc_content = fs::read_to_string(&lc_abs)
        .map_err(|e| (format!("INVALID_LIFECYCLE: {lc_ref}: {e}"), "INVALID_LIFECYCLE"))?;
    let lifecycle = extract_fenced_task_block(&lc_content, "task-lifecycle", &lc_ref)
        .map_err(|e| (e, "INVALID_LIFECYCLE"))?;
    if let Some(def) = schema.pointer("/$defs/lifecycle") {
        validate_against_schema(&lifecycle, schema, def, "lifecycle")
            .map_err(|e| (e, "INVALID_SCHEMA"))?;
    }

    if lifecycle.get("task_id") != metadata.get("task_id") {
        return Err((
            "INVALID_LIFECYCLE: task_id mismatch".to_string(),
            "INVALID_LIFECYCLE",
        ));
    }
    let slice_id = metadata
        .get("slice_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let c_ver = metadata.get("contract_version");
    let lc_ver = lifecycle.pointer(&format!("/contract_versions/{slice_id}"));
    if lc_ver != c_ver {
        return Err((
            "INVALID_VERSION: lifecycle contract_versions entry mismatch".to_string(),
            "INVALID_VERSION",
        ));
    }

    let mode = metadata.get("mode").and_then(|v| v.as_str()).unwrap_or("");
    let lc_status = lifecycle.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let lc_archived = lifecycle.get("archived").and_then(|v| v.as_bool()).unwrap_or(false);
    let lc_superseded = !lifecycle.get("superseded_by").map(|v| v.is_null()).unwrap_or(true);
    if dispatch && mode == "implementation" && (lc_archived || lc_status != "active" || lc_superseded) {
        return Err((
            format!("INACTIVE_CONTRACT: implementation cannot dispatch lifecycle {lc_status}, archived={lc_archived}"),
            "INACTIVE_CONTRACT",
        ));
    }

    let allowed: Vec<String> = metadata
        .get("allowed_paths")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let source_paths: Vec<String> = metadata
        .get("source_paths")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    for ap in &allowed {
        if !source_paths.iter().any(|sp| glob_or_prefix_matches(ap, sp)) {
            return Err((
                format!("SOURCE_SCOPE_INCOMPLETE: allowed path is outside source scope: {ap}"),
                "SOURCE_SCOPE_INCOMPLETE",
            ));
        }
    }
    for sp_chk in [contract_rel, lc_ref.as_str()] {
        if source_paths.iter().any(|sp| glob_or_prefix_matches(sp_chk, sp)) {
            return Err((
                format!("SOURCE_SCOPE_INCOMPLETE: contract/lifecycle must be hashed separately: {sp_chk}"),
                "SOURCE_SCOPE_INCOMPLETE",
            ));
        }
    }

    let contract_hash = sha256_hex(canonical_json(&metadata).as_bytes());
    let lifecycle_hash = sha256_hex(canonical_json(&lifecycle).as_bytes());
    if let Some(obj) = metadata.as_object_mut() {
        obj.insert("contract_ref".to_string(), json!(to_posix_rel(root, &abs)));
    }
    Ok((metadata, lifecycle, contract_hash, lifecycle_hash))
}

fn validate_task_manifest_schema(ctx: &mut ValidatorCtx) {
    if !ctx.manifest_schema_path.exists() {
        ctx.errors.push(
            ".agent/contracts/task-manifest.schema.json: missing task manifest schema".to_string(),
        );
        return;
    }
    let schema_path = ctx.manifest_schema_path.clone();
    let Some(schema) = ctx.read_json(&schema_path) else {
        return;
    };
    let required: HashSet<String> = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();

    for field in [
        "manifest_version",
        "tier",
        "task_id",
        "slice_id",
        "contract_ref",
        "contract_version",
        "contract_hash",
        "lifecycle_hash",
        "goal",
        "mode",
        "owner",
        "independent_verification",
        "allowed_paths",
        "source_paths",
        "acceptance_criteria",
        "dependencies",
        "validation_commands",
        "stop_conditions",
    ] {
        if !required.contains(field) {
            ctx.errors.push(format!(
                ".agent/contracts/task-manifest.schema.json: required field '{field}' is missing"
            ));
        }
    }

    if schema.pointer("/properties/manifest_version/const").and_then(|v| v.as_u64()) != Some(2) {
        ctx.errors.push(
            ".agent/contracts/task-manifest.schema.json: manifest_version const must be 2; legacy manifests require migration"
                .to_string(),
        );
    }
    if schema.pointer("/properties/tier/const").and_then(|v| v.as_str()) != Some("governed") {
        ctx.errors.push(
            ".agent/contracts/task-manifest.schema.json: tier const must be governed".to_string(),
        );
    }
    if schema.pointer("/properties/independent_verification/const").and_then(|v| v.as_bool()) != Some(true) {
        ctx.errors.push(
            ".agent/contracts/task-manifest.schema.json: independent_verification const must be true"
                .to_string(),
        );
    }

    static LIFECYCLE_FENCE_RE: OnceLock<Regex> = OnceLock::new();
    let lc_fence_re = LIFECYCLE_FENCE_RE
        .get_or_init(|| Regex::new(r"(?m)^```(?:json[ \t]+)?task-lifecycle[ \t]*\r?$").unwrap());

    let mut legacy_pins: HashMap<PathBuf, (String, String, String)> = HashMap::new();
    let planning_dir = ctx.root.join(".agent/planning");
    for overview in walk_matching(&planning_dir, &|p| {
        p.file_name().and_then(|n| n.to_str()) == Some("00-OVERVIEW.md")
    }) {
        let Ok(raw) = fs::read_to_string(&overview) else {
            continue;
        };
        if !lc_fence_re.is_match(&raw) {
            continue;
        }
        let label = ctx.rel(&overview);
        let lifecycle = match extract_fenced_task_block(&raw, "task-lifecycle", &label) {
            Ok(v) => v,
            Err(e) => {
                ctx.errors.push(format!("{label}: {e}"));
                continue;
            }
        };
        if let Some(def) = schema.pointer("/$defs/lifecycle") {
            if let Err(e) = validate_against_schema(&lifecycle, &schema, def, "lifecycle") {
                ctx.errors.push(format!("{label}: {e}"));
                continue;
            }
        }
        if let Some(entries) = lifecycle.get("legacy_evidence").and_then(|v| v.as_array()) {
            for entry in entries {
                let p_rel = entry.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let expected_hash = entry
                    .get("content_hash")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let reason = entry.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                let abs = match validate_safe_repo_rel(&ctx.root, p_rel, true) {
                    Ok(a) => a,
                    Err(e) => {
                        ctx.errors.push(format!("{label}: {e}"));
                        continue;
                    }
                };
                let canon = fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
                let Ok(bytes) = fs::read(&canon) else {
                    ctx.errors.push(format!("{label}: cannot read legacy pin '{p_rel}'"));
                    continue;
                };
                if sha256_hex(&bytes) != expected_hash {
                    ctx.errors.push(format!(
                        "{label}: INVALID_LEGACY_EVIDENCE: content hash mismatch: {p_rel}"
                    ));
                    continue;
                }
                let Ok(man) = serde_json::from_slice::<Value>(&bytes) else {
                    ctx.errors.push(format!(
                        "{label}: INVALID_LEGACY_EVIDENCE: {p_rel} invalid JSON"
                    ));
                    continue;
                };
                let mv = man.get("manifest_version");
                let valid_legacy = man.get("task_id").is_some()
                    && man.get("tier").and_then(|v| v.as_str()) == Some("governed")
                    && (mv.is_none() || mv.and_then(|v| v.as_u64()) == Some(1));
                if !valid_legacy {
                    ctx.errors.push(format!(
                        "{label}: INVALID_LEGACY_EVIDENCE: {p_rel} is not a legacy governed manifest"
                    ));
                    continue;
                }
                if let Some(rep) = entry.get("replacement_contract").and_then(|v| v.as_str()) {
                    if let Err((msg, _)) = read_canonical_v2_contract(&ctx.root, &schema, rep, false)
                    {
                        ctx.errors.push(format!("{label}: {msg}"));
                        continue;
                    }
                }
                if let Some((_, existing_ov, _)) = legacy_pins.get(&canon) {
                    ctx.errors.push(format!(
                        "{label}: duplicate/conflicting legacy pin '{p_rel}' also owned by {existing_ov}"
                    ));
                } else {
                    legacy_pins.insert(
                        canon,
                        (p_rel.to_string(), label.clone(), reason.to_string()),
                    );
                    ctx.warnings.push(format!(
                        "{p_rel}: historical-not-dispatchable; pinned by {label}; {reason}"
                    ));
                }
            }
        }
    }

    let manifests_dir = ctx.root.join(".agent/task-manifests");
    for path in walk_matching(&manifests_dir, &|p| has_ext(p, ".json")) {
        let Some(manifest) = ctx.read_json(&path) else {
            continue;
        };
        let label = ctx.rel(&path);
        if manifest.get("manifest_version").and_then(|v| v.as_u64()) != Some(2) {
            let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !legacy_pins.contains_key(&canon) {
                ctx.errors.push(format!(
                    "{label}: legacy/unversioned manifest requires explicit hash-pinned historical-only classification or migration; not task-bound evidence"
                ));
            }
            continue;
        }
        if let Err(e) = validate_against_schema(&manifest, &schema, &schema, "manifest") {
            ctx.errors.push(format!("{label}: {e}"));
            continue;
        }
        let contract_ref = manifest
            .get("contract_ref")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        match read_canonical_v2_contract(&ctx.root, &schema, contract_ref, true) {
            Ok((contract, _lc, c_hash, l_hash)) => {
                let expected = json!({
                    "manifest_version": 2,
                    "tier": "governed",
                    "task_id": contract["task_id"],
                    "slice_id": contract["slice_id"],
                    "contract_ref": contract["contract_ref"],
                    "contract_version": contract["contract_version"],
                    "contract_hash": c_hash,
                    "lifecycle_hash": l_hash,
                    "goal": contract["goal"],
                    "mode": contract["mode"],
                    "owner": contract["owner"],
                    "independent_verification": true,
                    "allowed_paths": contract["allowed_paths"],
                    "source_paths": contract["source_paths"],
                    "acceptance_criteria": contract["acceptance"],
                    "dependencies": contract["dependencies"],
                    "validation_commands": contract["permitted_checks"],
                    "stop_conditions": contract["stop_conditions"],
                });
                if let Some(exp_obj) = expected.as_object() {
                    for (k, exp_v) in exp_obj {
                        let got_v = manifest.get(k);
                        if got_v != Some(exp_v) {
                            ctx.errors.push(format!(
                                "{label}: derived field '{k}' differs from canonical contract; regenerate when authorized"
                            ));
                        }
                    }
                }
            }
            Err((msg, "INACTIVE_CONTRACT")) => {
                let lc_rel = Path::new(contract_ref)
                    .parent()
                    .map(|p| p.join("00-OVERVIEW.md"))
                    .unwrap_or_else(|| PathBuf::from("00-OVERVIEW.md"));
                let lc_rel_s = lc_rel.to_string_lossy().replace('\\', "/");
                if let Ok(raw_lc) = fs::read_to_string(ctx.root.join(&lc_rel_s)) {
                    if let Ok(lc) = extract_fenced_task_block(&raw_lc, "task-lifecycle", &lc_rel_s) {
                        let expected_lc_hash = sha256_hex(canonical_json(&lc).as_bytes());
                        if manifest.get("lifecycle_hash").and_then(|v| v.as_str())
                            != Some(expected_lc_hash.as_str())
                        {
                            ctx.errors.push(format!(
                                "{label}: derived field 'lifecycle_hash' differs from canonical lifecycle; regenerate when authorized"
                            ));
                            continue;
                        }
                    }
                }
                ctx.warnings.push(format!("{label}: {msg}"));
            }
            Err((msg, _)) => {
                ctx.errors.push(format!("{label}: {msg}"));
            }
        }
    }
}

/// Khóa ý gốc của luật/prompt: mỗi tệp trong `required_anchors` phải còn đủ các cụm bắt buộc.
/// Sinh ra từ lỗi lặp lại: nén/viết lại văn bản cho vừa ngân sách đã âm thầm làm mất ý gốc (người dùng phải sửa 2 lần).
/// Muốn bỏ một ý có chủ đích thì sửa `required_anchors` trong `context-budget.json` để việc bỏ luôn hiện trong diff.
fn check_required_anchors(root: &Path, budget: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(map) = budget.get("required_anchors").and_then(|v| v.as_object()) else {
        return errors;
    };
    for (rel, anchors) in map {
        let Ok(text) = fs::read_to_string(root.join(rel)) else {
            errors.push(format!("context-budget.json required_anchors: không đọc được '{rel}'"));
            continue;
        };
        for a in anchors.as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            if !text.contains(a) {
                errors.push(format!(
                    "{rel}: mất ý gốc bắt buộc `{a}` (sửa lại văn bản, hoặc bỏ có chủ đích bằng cách sửa required_anchors trong context-budget.json)"
                ));
            }
        }
    }
    errors
}

/// Khóa câu luật để so trùng: bỏ ký hiệu đầu dòng/khoảng trắng thừa, chữ thường; câu ngắn (< 40 ký tự) không tính.
fn rule_line_key(line: &str) -> Option<String> {
    let t = line
        .trim()
        .trim_start_matches(|c: char| matches!(c, '-' | '*' | '>' | '#' | '.' | ' ') || c.is_ascii_digit());
    let key = t.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    // Comment HTML là dấu tệp sinh, không phải luật.
    (key.chars().count() >= 40 && !key.starts_with("|-") && !key.starts_with("| -") && !key.starts_with("<!--")).then_some(key)
}

/// Câu luật xuất hiện nguyên văn ở >= 2 tệp viết tay (bỏ frontmatter và code fence) -> danh sách tệp chứa nó.
fn duplicate_rule_lines(root: &Path, sources: &[String], exclude: &[String]) -> BTreeMap<String, BTreeSet<String>> {
    let mut seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let is_md = |p: &Path| p.extension().is_some_and(|e| e == "md");
    for src in sources {
        let abs = root.join(src);
        let files = if abs.is_dir() { walk_matching(&abs, &is_md) } else { vec![abs] };
        for f in files {
            let rel = f.strip_prefix(root).unwrap_or(&f).to_string_lossy().replace('\\', "/");
            if exclude.contains(&rel) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&f) else { continue };
            let (mut in_front, mut in_fence) = (text.starts_with("---"), false);
            for (i, line) in text.lines().enumerate() {
                if in_front {
                    in_front = !(i > 0 && line.trim() == "---");
                    continue;
                }
                if line.trim_start().starts_with("```") {
                    in_fence = !in_fence;
                    continue;
                }
                if let Some(key) = (!in_fence).then(|| rule_line_key(line)).flatten() {
                    seen.entry(key).or_default().insert(rel.clone());
                }
            }
        }
    }
    seen.retain(|_, files| files.len() >= 2);
    seen
}

/// Ratchet trùng lặp luật: số câu trùng nguyên văn giữa các tệp luật viết tay chỉ được giảm (FB-20261219-11).
fn check_duplicate_rule_lines(root: &Path, budget: &Value, errors: &mut Vec<String>, warnings: &mut Vec<String>) {
    let Some(cfg) = budget.get("duplicate_rule_lines") else { return };
    let strs = |k: &str| -> Vec<String> {
        cfg.get(k).and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str().map(String::from)).collect()
    };
    let max = cfg.get("max").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let dups = duplicate_rule_lines(root, &strs("sources"), &strs("exclude"));
    if dups.len() > max {
        let sample: Vec<String> = dups
            .iter()
            .take(8)
            .map(|(k, f)| format!("  `{}` <- {}", k.chars().take(90).collect::<String>(), f.iter().cloned().collect::<Vec<_>>().join(", ")))
            .collect();
        errors.push(format!(
            "context-budget.json duplicate_rule_lines: {} câu luật trùng nguyên văn giữa các tệp (trần {max}); giữ 1 bản ở tệp chủ theo tập người nhận:\n{}",
            dups.len(),
            sample.join("\n")
        ));
    } else if dups.len() < max {
        warnings.push(format!(
            "context-budget.json duplicate_rule_lines: còn {} câu trùng, hạ `max` từ {max} xuống {} để khóa mức mới.",
            dups.len(),
            dups.len()
        ));
    }
}

fn validate_context_budget(ctx: &mut ValidatorCtx) {
    if !ctx.context_budget_path.exists() {
        ctx.errors.push(
            ".agent/contracts/context-budget.json: missing context budget".to_string(),
        );
        return;
    }
    let bp = ctx.context_budget_path.clone();
    let Some(budget) = ctx.read_json(&bp) else {
        return;
    };
    let anchor_errors = check_required_anchors(&ctx.root, &budget);
    ctx.errors.extend(anchor_errors);
    check_duplicate_rule_lines(&ctx.root, &budget, &mut ctx.errors, &mut ctx.warnings);
    let ver = budget.get("version").and_then(|v| v.as_u64());
    let base_files_val = budget.get("base_files").and_then(|v| v.as_array());
    let profiles_val = budget.get("profiles").and_then(|v| v.as_object());
    let limits_val = budget.get("limits").and_then(|v| v.as_object());
    if ver != Some(1) || base_files_val.is_none() || profiles_val.is_none() || limits_val.is_none() {
        ctx.errors.push(
            ".agent/contracts/context-budget.json: version 1, base_files, profiles, and limits are required"
                .to_string(),
        );
        return;
    }

    let chars_per_tok = budget
        .get("estimated_chars_per_token")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if !chars_per_tok.is_finite() || chars_per_tok <= 0.0 {
        ctx.errors.push(
            ".agent/contracts/context-budget.json: estimated_chars_per_token must be positive"
                .to_string(),
        );
    }

    let base_files: Vec<String> = base_files_val
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    let core_files: Vec<String> = if ctx.is_standalone_kit {
        Vec::new()
    } else {
        budget
            .get("core_codebase_files")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };

    for p in base_files.iter().chain(core_files.iter()) {
        if !ctx.root.join(p).exists() {
            ctx.errors.push(format!(
                ".agent/contracts/context-budget.json: missing '{p}'"
            ));
        }
    }

    let profiles = profiles_val.unwrap();
    let limits = limits_val.unwrap();
    for (name, profile) in profiles {
        let file = profile.get("file").and_then(|v| v.as_str()).unwrap_or("");
        if file.is_empty() || !ctx.root.join(file).exists() {
            ctx.errors.push(format!(
                ".agent/contracts/context-budget.json: profile '{name}' has no valid file"
            ));
        }
        if let Some(dr) = profile.get("domain_rule").and_then(|v| v.as_str()) {
            if !ctx.root.join(dr).exists() {
                ctx.errors.push(format!(
                    ".agent/contracts/context-budget.json: profile '{name}' has no valid domain_rule"
                ));
            }
        }
    }

    let file_bytes = |p: &str| -> u64 {
        fs::metadata(ctx.root.join(p))
            .map(|m| m.len())
            .unwrap_or(0)
    };
    let sum_bytes = |paths: &[String]| -> u64 { paths.iter().map(|p| file_bytes(p)).sum() };

    let entrypoint_bytes = sum_bytes(&base_files);
    if let Some(max_entry) = limits.get("entrypoint_max_bytes").and_then(|v| v.as_u64()) {
        if entrypoint_bytes > max_entry {
            ctx.errors.push(format!(
                ".agent/contracts/context-budget.json: entrypoint budget exceeded ({entrypoint_bytes} bytes)"
            ));
        }
    }

    let estimated = |val: u64| -> u64 {
        if chars_per_tok > 0.0 {
            ((val as f64) / chars_per_tok).ceil() as u64
        } else {
            u64::MAX
        }
    };

    let core_bytes = sum_bytes(&core_files);
    for (name, profile) in profiles {
        let Some(pfile) = profile.get("file").and_then(|v| v.as_str()) else {
            continue;
        };
        if !ctx.root.join(pfile).exists() {
            continue;
        }
        let profile_bytes = file_bytes(pfile);
        if let Some(max_prof) = limits.get("profile_max_bytes").and_then(|v| v.as_u64()) {
            if profile_bytes > max_prof {
                ctx.errors.push(format!(
                    ".agent/contracts/context-budget.json: profile '{name}' budget exceeded ({profile_bytes} bytes)"
                ));
            }
        }
        let domain_rule = profile.get("domain_rule").and_then(|v| v.as_str());
        let mut auto_glob_set = BTreeSet::new();
        if let Some(arr) = profile.get("auto_glob_rules").and_then(|v| v.as_array()) {
            for item in arr.iter().filter_map(|v| v.as_str()) {
                auto_glob_set.insert(item.to_string());
            }
        } else if let Some(dr) = domain_rule {
            auto_glob_set.insert(dr.to_string());
        }
        let auto_glob_vec: Vec<String> = auto_glob_set.into_iter().collect();

        let fast = entrypoint_bytes + profile_bytes;
        let standard = fast + domain_rule.map(file_bytes).unwrap_or(0);
        let effective_standard = fast + sum_bytes(&auto_glob_vec);
        let governed = standard + core_bytes;

        if let Some(lim) = limits
            .get("fast_max_estimated_tokens")
            .and_then(|v| v.as_u64())
        {
            if estimated(fast) > lim {
                ctx.errors.push(format!(
                    ".agent/contracts/context-budget.json: fast budget exceeded for '{name}'"
                ));
            }
        }
        if let Some(lim) = limits
            .get("standard_max_estimated_tokens")
            .and_then(|v| v.as_u64())
        {
            if estimated(standard) > lim {
                ctx.errors.push(format!(
                    ".agent/contracts/context-budget.json: standard budget exceeded for '{name}'"
                ));
            }
        }
        if let Some(lim) = limits
            .get("effective_standard_max_estimated_tokens")
            .and_then(|v| v.as_u64())
        {
            let est_eff = estimated(effective_standard);
            if est_eff > lim {
                ctx.errors.push(format!(
                    ".agent/contracts/context-budget.json: effective-standard budget exceeded for '{name}' ({est_eff} > {lim})"
                ));
            }
        }
        if let Some(lim) = limits
            .get("governed_core_max_estimated_tokens")
            .and_then(|v| v.as_u64())
        {
            if estimated(governed) > lim {
                ctx.errors.push(format!(
                    ".agent/contracts/context-budget.json: governed-core budget exceeded for '{name}'"
                ));
            }
        }
    }
}

fn validate_metrics_schema(ctx: &mut ValidatorCtx) {
    if !ctx.metrics_schema_path.exists() {
        ctx.errors.push(
            ".agent/contracts/agent-run-metrics.schema.json: missing runtime metrics schema"
                .to_string(),
        );
        return;
    }
    let mp = ctx.metrics_schema_path.clone();
    let Some(schema) = ctx.read_json(&mp) else {
        return;
    };
    let req: HashSet<String> = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    for field in [
        "task_id",
        "tier",
        "owner",
        "files_read",
        "tool_calls",
        "validation_status",
    ] {
        if !req.contains(field) {
            ctx.errors.push(format!(
                ".agent/contracts/agent-run-metrics.schema.json: required field '{field}' is missing"
            ));
        }
    }

    for (rel, req_fields) in [
        (
            ".agent/contracts/agent-event.schema.json",
            ["v", "ts", "kind", "role", "rule_id"].as_slice(),
        ),
        (
            ".agent/contracts/feedback.schema.json",
            ["v", "id", "at", "source", "escaped", "scope", "symptom", "status"].as_slice(),
        ),
    ] {
        let p = ctx.root.join(rel);
        if !p.exists() {
            ctx.errors.push(format!("{rel}: missing learning loop schema"));
            continue;
        }
        let Some(sch) = ctx.read_json(&p) else {
            continue;
        };
        if sch.get("$schema").and_then(|v| v.as_str()).map(|s| s.is_empty()).unwrap_or(true) {
            ctx.errors.push(format!("{rel}: '$schema' is required"));
        }
        let sreq: HashSet<String> = sch
            .get("required")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        for f in req_fields {
            if !sreq.contains(*f) {
                ctx.errors.push(format!("{rel}: required field '{f}' is missing"));
            }
        }
    }
}

fn validate_context_policy(ctx: &mut ValidatorCtx) {
    let entry = ctx.root.join("AGENTS.md");
    if let Ok(content) = fs::read_to_string(&entry) {
        for marker in [
            "Available Skills (",
            "Available commands (",
            "four mandatory `.planning/codebase/`",
        ] {
            if content.contains(marker) {
                ctx.errors
                    .push(format!("AGENTS.md: stale context policy '{marker}'"));
            }
        }
    }
    let files: Vec<PathBuf> = ctx.agents.values().map(|a| a.file.clone()).collect();
    for f in files {
        if let Ok(content) = fs::read_to_string(&f) {
            if content.contains("four mandatory `.planning/codebase/`") {
                ctx.errors.push(format!(
                    "{}: must not preload four codebase documents",
                    ctx.rel(&f)
                ));
            }
        }
    }
}

fn validate_skill_governance(ctx: &mut ValidatorCtx) -> Option<Value> {
    if !ctx.governance_path.exists() {
        ctx.errors.push(
            ".agent/knowledge/skill-governance.json: missing skill governance manifest"
                .to_string(),
        );
        return None;
    }
    let gp = ctx.governance_path.clone();
    let gov = ctx.read_json(&gp)?;
    if gov.get("schemaVersion").and_then(|v| v.as_u64()) != Some(1) {
        ctx.errors
            .push(".agent/knowledge/skill-governance.json: schemaVersion must be 1".to_string());
    }
    let Some(q_arr) = gov.get("quarantinedSkills").and_then(|v| v.as_array()) else {
        ctx.errors.push(
            ".agent/knowledge/skill-governance.json: quarantinedSkills must be an array".to_string(),
        );
        return Some(gov);
    };
    let mut listed = HashSet::new();
    for record in q_arr {
        let name = record.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let reason = record.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        let owner = record
            .get("ownerAfterCleanup")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if name.is_empty() || reason.is_empty() || owner.is_empty() {
            ctx.errors.push(
                ".agent/knowledge/skill-governance.json: each quarantined skill needs name, reason, and ownerAfterCleanup"
                    .to_string(),
            );
            continue;
        }
        listed.insert(name.to_string());
        if ctx.skills.contains_key(name) {
            ctx.errors.push(format!(
                "{name}: quarantined skill is still active under .agent/skills"
            ));
        }
    }

    for name in ctx.quarantined_skills.keys() {
        if !listed.contains(name) {
            ctx.errors.push(format!(
                "{name}: quarantined on disk but missing from skill-governance.json"
            ));
        }
    }

    let allowed_tiers = ["T0", "T1", "T2", "T3", "T4"];
    if let Some(tiers) = gov.get("sourceTiers").and_then(|v| v.as_array()) {
        for source in tiers {
            let tier = source.get("tier").and_then(|v| v.as_str()).unwrap_or("");
            let perm = source
                .get("permission")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !allowed_tiers.contains(&tier) || perm.is_empty() {
                ctx.errors.push(
                    ".agent/knowledge/skill-governance.json: each source tier needs tier T0-T4 and permission"
                        .to_string(),
                );
            }
        }
    }

    let has_pub_gate = gov
        .pointer("/crawlPolicy/publishGate")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if !has_pub_gate {
        ctx.errors.push(
            ".agent/knowledge/skill-governance.json: crawlPolicy.publishGate is required".to_string(),
        );
    }
    let has_eval_cad = gov
        .pointer("/evalCadence/skillOrModelChange")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if !has_eval_cad {
        ctx.errors.push(
            ".agent/knowledge/skill-governance.json: evalCadence.skillOrModelChange is required"
                .to_string(),
        );
    }

    Some(gov)
}

fn parse_ymd_end_secs(ymd: &str) -> Option<u64> {
    let parts: Vec<&str> = ymd.trim().split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    if days < 0 {
        return None;
    }
    Some(((days + 1) as u64).saturating_mul(86400).saturating_sub(1))
}

fn validate_guard_fixtures_and_allowlist(ctx: &mut ValidatorCtx) {
    let mut deny_rules: HashSet<String> = HashSet::new();
    let fixtures_path = ctx.root.join(".agent/evals/guard-fixtures.json");
    if !fixtures_path.exists() {
        ctx.errors.push(
            ".agent/evals/guard-fixtures.json: missing boundary guard regression fixtures"
                .to_string(),
        );
    } else if let Some(data) = ctx.read_json(&fixtures_path) {
        let cases = data.get("cases").and_then(|v| v.as_array());
        if cases.map(|a| a.is_empty()).unwrap_or(true) {
            ctx.errors.push(
                ".agent/evals/guard-fixtures.json: cases[] must be a non-empty array".to_string(),
            );
        } else {
            let mut seen_ids: HashSet<String> = HashSet::new();
            for tc in cases.unwrap() {
                let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let payload = tc.get("payload");
                let expected_decision = tc
                    .get("expected_decision")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if id.is_empty() || payload.is_none() || expected_decision.is_empty() {
                    ctx.errors.push(
                        ".agent/evals/guard-fixtures.json: each case needs id, payload, and expected_decision"
                            .to_string(),
                    );
                    continue;
                }
                if !seen_ids.insert(id.to_string()) {
                    ctx.errors.push(format!(
                        ".agent/evals/guard-fixtures.json:{id}: duplicate fixture id"
                    ));
                }
                if expected_decision == "deny" {
                    if let Some(er) = tc.get("expected_rule").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        deny_rules.insert(er.to_string());
                    }
                }
                let tc_opts = tc.get("options");
                let check_fs = tc_opts
                    .and_then(|o| o.get("checkFs"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if ctx.is_standalone_kit && check_fs && expected_decision == "allow" {
                    continue;
                }
                let guard_opts = GuardOptions {
                    root: Some(ctx.root.clone()),
                    sandbox: true,
                    agent_name: tc_opts
                        .and_then(|o| o.get("agentName"))
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    role_override: tc_opts
                        .and_then(|o| o.get("roleOverride"))
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    env_role: tc_opts
                        .and_then(|o| o.get("envRole"))
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    state_role: tc_opts
                        .and_then(|o| o.get("stateRole"))
                        .and_then(|v| v.as_str())
                        .map(String::from),
                    cli_mode: tc_opts
                        .and_then(|o| o.get("cliMode"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    check_fs,
                    allowlist: tc_opts.and_then(|o| o.get("allowlist")).cloned(),
                    checkout_roots: tc_opts
                        .and_then(|o| o.get("checkoutRoots"))
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default(),
                    conversation_id: None,
                    slice_allowed_paths: Vec::new(),
                };
                let res = evaluate_boundary_payload(payload.unwrap(), &guard_opts);
                let got_decision = if res.blocked { "deny" } else { "allow" };
                let got_rule = res.rule_id.as_deref().unwrap_or("none");
                if got_decision != expected_decision {
                    ctx.errors.push(format!(
                        ".agent/evals/guard-fixtures.json:{id}: expected '{expected_decision}', got '{got_decision}' ({got_rule})"
                    ));
                } else if let Some(exp_rule) = tc.get("expected_rule").and_then(|v| v.as_str()) {
                    if res.rule_id.as_deref() != Some(exp_rule) {
                        ctx.errors.push(format!(
                            ".agent/evals/guard-fixtures.json:{id}: expected rule '{exp_rule}', got '{got_rule}'"
                        ));
                    }
                }
            }
        }
    }

    if ctx.registry_path.exists() {
        let reg_path = ctx.registry_path.clone();
        if let Some(registry) = ctx.read_json(&reg_path) {
            let Some(allowlist) = registry
                .pointer("/enforcement/allowlist")
                .and_then(|v| v.as_array())
            else {
                ctx.errors.push(
                    ".agent/contracts/agent-registry.json: enforcement.allowlist must be an array"
                        .to_string(),
                );
                return;
            };
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            for entry in allowlist {
                let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let rule_id = entry.get("rule_id").and_then(|v| v.as_str()).unwrap_or("");
                let globs = entry.get("path_globs").and_then(|v| v.as_array());
                let owner = entry.get("owner").and_then(|v| v.as_str()).unwrap_or("");
                let reason = entry.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                let expires_at = entry
                    .get("expires_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if id.is_empty()
                    || rule_id.is_empty()
                    || globs.map(|a| a.is_empty()).unwrap_or(true)
                    || owner.is_empty()
                    || reason.is_empty()
                    || expires_at.is_empty()
                {
                    ctx.errors.push(
                        ".agent/contracts/agent-registry.json: allowlist entry missing required fields (id, rule_id, path_globs, owner, reason, expires_at)"
                            .to_string(),
                    );
                    continue;
                }
                match parse_ymd_end_secs(expires_at) {
                    None => {
                        ctx.errors.push(format!(
                            ".agent/contracts/agent-registry.json: allowlist '{id}' has invalid expires_at '{expires_at}' (expected YYYY-MM-DD)"
                        ));
                    }
                    Some(exp_secs) if exp_secs < now_secs => {
                        ctx.errors.push(format!(
                            ".agent/contracts/agent-registry.json: allowlist '{id}' ({rule_id}) expired on {expires_at}"
                        ));
                    }
                    Some(_) => {}
                }
            }

            if let Some(checks) = registry
                .pointer("/enforcement/rules/code_conventions/checks")
                .and_then(|v| v.as_array())
            {
                for chk in checks {
                    let cid = chk.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if cid.is_empty() {
                        ctx.errors.push(
                            ".agent/contracts/agent-registry.json: code_conventions check missing id"
                                .to_string(),
                        );
                        continue;
                    }
                    let mode = match chk.get("mode").and_then(|v| v.as_str()) {
                        None => "deny",
                        Some(m) if matches!(m, "deny" | "warn" | "shadow") => m,
                        Some(other) => {
                            ctx.errors.push(format!(
                                ".agent/contracts/agent-registry.json: R10 '{cid}' has invalid mode '{other}' (expected deny|warn|shadow)"
                            ));
                            continue;
                        }
                    };
                    if let Some(screen) = chk.get("screen") {
                        let Some(obj) = screen.as_object() else {
                            ctx.errors.push(format!(
                                ".agent/contracts/agent-registry.json: R10 '{cid}' screen must be an object"
                            ));
                            continue;
                        };
                        let prev = obj.get("prevalence").and_then(|v| v.as_u64()).unwrap_or(0);
                        let cleanup = obj.get("cleanup").and_then(|v| v.as_str()).unwrap_or("none");
                        if prev >= 5 && cleanup == "none" && mode == "deny" {
                            ctx.errors.push(format!(
                                ".agent/contracts/agent-registry.json: R10 '{cid}' has screen.prevalence={prev} >= 5 with cleanup='none' so mode cannot be 'deny'"
                            ));
                        }
                    }
                    if mode == "deny" && fixtures_path.exists() {
                        let expected_rule = format!("R10-{cid}");
                        if !deny_rules.contains(&expected_rule) {
                            ctx.errors.push(format!(
                                ".agent/evals/guard-fixtures.json: missing deny regression case for {expected_rule}"
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn validate_doc_hygiene_and_exemplars(ctx: &mut ValidatorCtx) {
    static MD_LINK_RE: OnceLock<Regex> = OnceLock::new();
    static URL_SCHEME_RE: OnceLock<Regex> = OnceLock::new();
    let link_re = MD_LINK_RE.get_or_init(|| Regex::new(r"\[[^\]]*\]\(([^)]+)\)").unwrap());
    let scheme_re = URL_SCHEME_RE.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());

    for dir in [
        ctx.root.join(".agent/rules"),
        ctx.root.join(".planning/codebase"),
    ] {
        for md_file in walk_matching(&dir, &|p| has_ext(p, ".md")) {
            let Ok(content) = fs::read_to_string(&md_file) else {
                continue;
            };
            let label = ctx.rel(&md_file);
            let fdir = md_file.parent().unwrap_or(&ctx.root);
            for cap in link_re.captures_iter(&content) {
                let raw = &cap[1];
                let target = raw.split('#').next().unwrap_or("").trim();
                if target.is_empty()
                    || target.starts_with('#')
                    || scheme_re.is_match(target)
                    || target.starts_with('/')
                {
                    continue;
                }
                if !lexically_normalize(&fdir.join(target)).exists() {
                    ctx.errors
                        .push(format!("{label}: broken relative link '{raw}'"));
                }
            }
        }
    }

    let exemplars_path = ctx.contract_root.join("archetype-exemplars.json");
    if exemplars_path.exists() {
        if let Some(exemplars) = ctx.read_json(&exemplars_path) {
            if exemplars.get("version").and_then(|v| v.as_u64()) != Some(1) {
                ctx.errors.push(
                    ".agent/contracts/archetype-exemplars.json: version must be 1".to_string(),
                );
            }
            if !ctx.is_standalone_kit {
                let mut check_list = |owner: &str, val: Option<&Value>| {
                    let Some(arr) = val.and_then(|v| v.as_array()) else {
                        return;
                    };
                    for item in arr {
                        let p = item.as_str().unwrap_or("");
                        if p.trim().is_empty() || !ctx.root.join(p).exists() {
                            ctx.errors.push(format!(
                                ".agent/contracts/archetype-exemplars.json: missing exemplar path '{p}' in {owner}"
                            ));
                        }
                    }
                };
                check_list("backend_exemplars", exemplars.get("backend_exemplars"));
                check_list("frontend_exemplars", exemplars.get("frontend_exemplars"));
                if let Some(archs) = exemplars.get("archetypes").and_then(|v| v.as_object()) {
                    for (name, arch) in archs {
                        check_list(
                            &format!("{name}.backend_exemplars"),
                            arch.get("backend_exemplars"),
                        );
                        check_list(
                            &format!("{name}.frontend_exemplars"),
                            arch.get("frontend_exemplars"),
                        );
                    }
                }
            }
        }
    }

    for item in [
        "OPINIONS.md",
        ".agent/.shared",
        ".agent/reports/artifacts",
        ".agent/START_HERE.md",
        ".agent/START_HERE.vi.md",
        ".agent/ARCHITECTURE.vi.md",
        "docs/AGENTS_GUIDE.vi.md",
    ] {
        if ctx.root.join(item).exists() {
            ctx.errors.push(format!(
                "doc hygiene: forbidden stale artifact '{item}' still exists on disk"
            ));
        }
    }
}

fn validate_lsp_circuit_and_slnf(ctx: &mut ValidatorCtx) {
    match TempDirGuard::new("cogain-lsp-circuit-") {
        Ok(tmp) => {
            let troot = tmp.path();
            let initial = check_lsp_circuit(troot);
            if initial.get("state").and_then(|v| v.as_str()) != Some("CLOSED") {
                ctx.errors.push(format!(
                    "lsp-circuit: expected initial CLOSED, got {initial}"
                ));
            }
            record_lsp_outcome(troot, false, Some("timed out"));
            let half = check_lsp_circuit(troot);
            if half.get("state").and_then(|v| v.as_str()) != Some("HALF_OPEN") {
                ctx.errors.push(format!(
                    "lsp-circuit: expected HALF_OPEN after 1st failure, got {half}"
                ));
            }
            record_lsp_outcome(troot, false, Some("timed out"));
            let t0 = Instant::now();
            let open = check_lsp_circuit(troot);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            if open.get("state").and_then(|v| v.as_str()) != Some("OPEN") {
                ctx.errors.push(format!(
                    "lsp-circuit: expected OPEN after 2nd failure, got {open}"
                ));
            }
            if elapsed_ms >= 50.0 {
                ctx.errors.push(format!(
                    "lsp-circuit: OPEN check too slow ({elapsed_ms:.2}ms)"
                ));
            }
            record_lsp_outcome(troot, true, None);
            let recovered = check_lsp_circuit(troot);
            if recovered.get("state").and_then(|v| v.as_str()) != Some("CLOSED") {
                ctx.errors.push(format!(
                    "lsp-circuit: expected CLOSED after successful outcome, got {recovered}"
                ));
            }
        }
        Err(e) => {
            ctx.errors.push(format!("lsp-circuit temp dir failed: {e}"));
        }
    }

    let slnf_path = ctx.root.join("backend/Cogain.Lsp.slnf");
    if slnf_path.exists() {
        if let Some(slnf) = ctx.read_json(&slnf_path) {
            let sol_path = slnf
                .pointer("/solution/path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if sol_path != "CogainSolution.sln" {
                ctx.errors.push(format!(
                    "backend/Cogain.Lsp.slnf: solution.path must be 'CogainSolution.sln' (got '{sol_path}')"
                ));
            }
            let projects = slnf.pointer("/solution/projects").and_then(|v| v.as_array());
            if projects.map(|a| a.is_empty()).unwrap_or(true) {
                ctx.errors.push(
                    "backend/Cogain.Lsp.slnf: solution.projects must be a non-empty array"
                        .to_string(),
                );
            } else {
                for item in projects.unwrap() {
                    let Some(proj) = item.as_str().filter(|s| !s.trim().is_empty()) else {
                        ctx.errors.push(
                            "backend/Cogain.Lsp.slnf: empty or non-string project entry"
                                .to_string(),
                        );
                        continue;
                    };
                    if proj.to_ascii_lowercase().ends_with(".migrations.csproj") {
                        ctx.errors.push(format!(
                            "backend/Cogain.Lsp.slnf: must exclude migration project '{proj}'"
                        ));
                    }
                    let normalized = proj.replace('\\', "/");
                    if !ctx.root.join("backend").join(&normalized).exists() {
                        ctx.errors.push(format!(
                            "backend/Cogain.Lsp.slnf: missing project path 'backend/{normalized}'"
                        ));
                    }
                }
            }
        }
    }
}

fn validate_multi_harness_agent_configs(ctx: &mut ValidatorCtx) {
    let agy_dir = ctx.root.join(".agent/harness/agy/agents");
    let valid_models = ["inherit", "pro", "flash", "flash_lite"];
    let banned_tools = [
        "call_mcp_tool",
        "view_file",
        "grep_search",
        "find_by_name",
        "list_dir",
        "write_to_file",
        "replace_file_content",
        "multi_replace_file_content",
    ];

    for agy_file in walk_matching(&agy_dir, &|p| has_ext(p, ".md")) {
        let label = ctx.rel(&agy_file);
        let Ok(content) = fs::read_to_string(&agy_file) else {
            ctx.errors
                .push(format!("{label}: invalid AGY agent frontmatter"));
            continue;
        };
        let (meta_opt, _) = parse_frontmatter(&content);
        let Some(meta) = meta_opt else {
            ctx.errors
                .push(format!("{label}: invalid AGY agent frontmatter"));
            continue;
        };
        let name = meta.get("name").map(|s| s.as_str()).unwrap_or("");
        let desc = meta.get("description").map(|s| s.as_str()).unwrap_or("");
        if name.is_empty() || desc.is_empty() {
            ctx.errors
                .push(format!("{label}: invalid AGY agent frontmatter"));
            continue;
        }
        if meta.get("subagent").map(|s| s.as_str()) != Some("true") {
            ctx.errors.push(format!(
                "{label}: AGY subagent profile must set 'subagent: true'"
            ));
        }
        if let Some(model) = meta.get("model").filter(|s| !s.is_empty()) {
            if !valid_models.contains(&model.as_str()) {
                ctx.errors.push(format!(
                    "{label}: invalid AGY model '{model}' (allowed: inherit, pro, flash, flash_lite)"
                ));
            }
        }
        if let Some(tools) = meta.get("tools").filter(|s| !s.is_empty()) {
            for banned in banned_tools {
                let pat = format!(r"\b{banned}\b");
                if Regex::new(&pat).map(|r| r.is_match(tools)).unwrap_or(false) {
                    ctx.errors.push(format!(
                        "{label}: forbidden surface-specific tool '{banned}' in AGY frontmatter tools (breaks Antigravity CLI or App executor)"
                    ));
                }
            }
        }
    }

    let omp_cfg_path = ctx.root.join(".agent/harness/omp/config.yml");
    let omp_agent_dir = ctx.root.join(".agent/harness/omp/agents");
    if omp_cfg_path.exists() && omp_agent_dir.exists() {
        if let Ok(omp_cfg) = fs::read_to_string(&omp_cfg_path) {
            let mut defined_roles = HashSet::from(["task".to_string()]);
            let mut advisor_configured = HashSet::new();
            let mut in_model_roles = false;
            let mut in_agent_advisor = false;

            for raw_line in omp_cfg.lines() {
                let line = raw_line.trim_end_matches('\r');
                if line.starts_with("modelRoles:") {
                    in_model_roles = true;
                    in_agent_advisor = false;
                    continue;
                }
                if line.starts_with("  agentAdvisor:") {
                    in_agent_advisor = true;
                    in_model_roles = false;
                    continue;
                }
                if in_model_roles {
                    if let Some(rest) = line.strip_prefix("  ") {
                        if !rest.starts_with(' ') {
                            if let Some((k, _)) = rest.split_once(':') {
                                let key = k.trim();
                                if !key.is_empty() && !key.starts_with('#') {
                                    defined_roles.insert(key.to_string());
                                }
                                continue;
                            }
                        }
                    }
                    if !line.trim().is_empty() && !line.starts_with("  ") {
                        in_model_roles = false;
                    }
                }
                if in_agent_advisor {
                    if let Some(rest) = line.strip_prefix("    ") {
                        if !rest.starts_with(' ') {
                            if let Some((k, _)) = rest.split_once(':') {
                                let key = k.trim();
                                if !key.is_empty() && !key.starts_with('#') {
                                    advisor_configured.insert(key.to_string());
                                }
                                continue;
                            }
                        }
                    }
                    if !line.trim().is_empty() && !line.starts_with("    ") {
                        in_agent_advisor = false;
                    }
                }
            }

            for omp_file in walk_matching(&omp_agent_dir, &|p| has_ext(p, ".md")) {
                let label = ctx.rel(&omp_file);
                let Ok(content) = fs::read_to_string(&omp_file) else {
                    continue;
                };
                let (meta_opt, _) = parse_frontmatter(&content);
                let Some(meta) = meta_opt else {
                    continue;
                };
                let Some(name) = meta.get("name").filter(|s| !s.is_empty()) else {
                    continue;
                };
                if let Some(model) = meta.get("model") {
                    if let Some(role_ref) = model.strip_prefix('@') {
                        if !defined_roles.contains(role_ref) {
                            ctx.errors.push(format!(
                                "{label}: OMP model role '@{role_ref}' is not defined under modelRoles in omp/config.yml"
                            ));
                        }
                    }
                }
                if !advisor_configured.contains(name) {
                    ctx.errors.push(format!(
                        "{label}: agent '{name}' missing explicit entry under task.agentAdvisor in omp/config.yml"
                    ));
                }
            }
        }
    }
}

// Built-in tool OMP hợp lệ (omp://task-agent-discovery.md); mọi tên trong omp_tools phải thuộc tập này.
const OMP_BUILTIN_TOOLS: [&str; 14] = [
    "read", "write", "edit", "grep", "glob", "bash", "eval", "web_search", "task", "wait", "ast_grep",
    "ast_edit", "lsp", "debug",
];
// INV-OMP-ARCH-01: architect chỉ điều phối (không shell/search); mọi dò tìm giao researcher qua task.
const OMP_ARCHITECT_TOOLS: [&str; 5] = ["read", "write", "edit", "task", "wait"];

// INV-OMP-TOOLS: registry agents[].omp_tools là nguồn duy nhất cho tools: OMP; header
// .agent/harness/omp/agents/<name>.md không được tự khai báo tools:; architect khớp đúng tập điều phối.
fn validate_omp_tool_sets(ctx: &mut ValidatorCtx) {
    let reg_path = ctx.root.join(".agent/contracts/agent-registry.json");
    let Ok(raw) = fs::read_to_string(&reg_path) else {
        return;
    };
    let Ok(reg) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(agents) = reg.get("agents").and_then(|v| v.as_array()) else {
        return;
    };
    for item in agents {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let header = ctx.root.join(".agent/harness/omp/agents").join(format!("{name}.md"));
        if !header.is_file() {
            continue;
        }
        let label = format!(".agent/contracts/agent-registry.json: agent '{name}'");
        if let Ok(hdr) = fs::read_to_string(&header) {
            let (meta, _) = parse_frontmatter(&hdr);
            if meta.as_ref().is_some_and(|m| m.contains_key("tools")) {
                ctx.errors.push(format!(
                    ".agent/harness/omp/agents/{name}.md: INV-OMP-TOOLS vi phạm - header khai báo tools:, nguồn duy nhất là registry omp_tools"
                ));
            }
        }
        let Some(list) = item.get("omp_tools").and_then(|v| v.as_array()) else {
            ctx.errors.push(format!("{label}: INV-OMP-TOOLS vi phạm - thiếu omp_tools"));
            continue;
        };
        let mut names: Vec<&str> = Vec::new();
        for t in list {
            match t.as_str() {
                Some(s) => names.push(s),
                None => ctx.errors.push(format!("{label}: omp_tools chứa phần tử không phải chuỗi")),
            }
        }
        let set: BTreeSet<&str> = names.iter().copied().collect();
        if set.len() != names.len() {
            ctx.errors.push(format!("{label}: omp_tools trùng tên tool"));
        }
        for n in &set {
            if !OMP_BUILTIN_TOOLS.contains(n) {
                ctx.errors.push(format!("{label}: omp_tools chứa '{n}' không phải built-in OMP"));
            }
        }
        if name == "architect" {
            let want: BTreeSet<&str> = OMP_ARCHITECT_TOOLS.into_iter().collect();
            if set != want {
                ctx.errors.push(format!(
                    "{label}: INV-OMP-ARCH-01 vi phạm - architect omp_tools phải đúng {{read, write, edit, task, wait}}, hiện {set:?}"
                ));
            }
        }
    }
}

fn validate_autonomous_continuation_gate(ctx: &mut ValidatorCtx) {
    let tmp = match TempDirGuard::new("cogain-stop-gate-") {
        Ok(t) => t,
        Err(e) => {
            ctx.errors.push(format!("stop-gate temp dir failed: {e}"));
            return;
        }
    };
    let troot = tmp.path();

    // 1. Unarmed session -> allow stop
    let qa_res = evaluate_main_stop_gate(troot, "s-qa", "Trả lời xong.", false);
    if qa_res.is_some() {
        ctx.errors.push(format!(
            "stop-gate: unarmed Q&A session must allow stop, got {qa_res:?}"
        ));
    }

    // 2. Fenced UI_GATE example -> allow stop
    let fenced_res =
        evaluate_main_stop_gate(troot, "s-ui-ex", "```text\nUI_GATE: PASS\n```", false);
    if fenced_res.is_some() {
        ctx.errors.push(format!(
            "stop-gate: fenced UI_GATE example must not block, got {fenced_res:?}"
        ));
    }

    // 3. Armed continuation + open todo -> block; stop_hook_active=true -> allow; reset -> allow
    update_session_todo_state(troot, "s-main", 2);
    arm_session_continuation(troot, "s-main", true);
    let stop_blk = evaluate_main_stop_gate(troot, "s-main", "Đã xong bước chuẩn bị.", false);
    if stop_blk.is_none() {
        ctx.errors
            .push("stop-gate: armed session with open todos must block".to_string());
    }
    let stop_active_ok = evaluate_main_stop_gate(troot, "s-main", "Đã xong.", true);
    if stop_active_ok.is_some() {
        ctx.errors
            .push("stop-gate: stop_hook_active=true must allow stop".to_string());
    }
    record_session_slice_completed(troot, "s-main", "TASK-01-a.md");
    reset_session_turn_counters(troot, "s-main", Some("làm tiếp"));
    let after_reset = evaluate_main_stop_gate(troot, "s-main", "Xong.", false);
    if after_reset.is_some() {
        ctx.errors.push(format!(
            "stop-gate: after resetSessionTurnCounters must allow stop, got {after_reset:?}"
        ));
    }

    // 4. Subagent stop gate: tester/verifier with dirty prod files & UI_GATE without ui-evidence dir
    record_session_edit(troot, "s-sub-ver", "backend/src/Sample.cs");
    let ver_blk = check_subagent_stop_gate(troot, "verifier", "s-sub-ver", "Done.");
    if ver_blk.is_none() {
        ctx.errors.push(
            "subagent-stop-gate: verifier with dirtyFiles must block".to_string(),
        );
    }
    let tester_blk = check_subagent_stop_gate(troot, "tester", "s-sub-ver", "Goal: test\nChecks: dotnet test -> pass");
    if tester_blk.is_none() {
        ctx.errors.push(
            "subagent-stop-gate: tester with production dirtyFiles must block".to_string(),
        );
    }
    let sub_ui_blk =
        check_subagent_stop_gate(troot, "frontend-specialist", "s-sub-ui", "UI_GATE: PASS");
    if sub_ui_blk.is_none() {
        ctx.errors.push(
            "subagent-stop-gate: UI_GATE: PASS without .agent/reports/ui-evidence must block"
                .to_string(),
        );
    }

    // 5. Check OMP workflow-context.ts, config.yml, guard-guessed-code.md
    let wf_hook_path = ctx
        .root
        .join(".agent/harness/omp/hooks/pre/workflow-context.ts");
    if wf_hook_path.exists() {
        if let Ok(wf_src) = fs::read_to_string(&wf_hook_path) {
            for token in [
                "[non-blocking-queue]",
                "AI_RULES.md §7",
            ] {
                if !wf_src.contains(token) {
                    ctx.errors.push(format!(
                        ".agent/harness/omp/hooks/pre/workflow-context.ts: missing required guard token '{token}'"
                    ));
                }
            }
        }
    }
    let omp_cfg_path = ctx.root.join(".agent/harness/omp/config.yml");
    if omp_cfg_path.exists() {
        if let Ok(omp_src) = fs::read_to_string(&omp_cfg_path) {
            let ver_re = Regex::new(r#"(?m)^\s*tester:\s*["']?@gate["']?\s*(?:#.*)?$"#).unwrap();
            let esc_re = Regex::new(r#"(?m)^\s*testerAuthoringT2\s*:"#).unwrap();
            let fb_re = Regex::new(r"(?m)^\s*modelFallback:\s*true\s*$").unwrap();
            let gate_re = Regex::new(r"(?m)^\s*gate:\s*$").unwrap();
            let adv_re = Regex::new(r"(?m)^\s*advisor:\s*$").unwrap();
            if !ver_re.is_match(&omp_src) && !esc_re.is_match(&omp_src) {
                ctx.errors.push(
                    ".agent/harness/omp/config.yml: tester must map to \"@gate\" to avoid saturating main Anthropic pool"
                        .to_string(),
                );
            }
            if !fb_re.is_match(&omp_src) || !gate_re.is_match(&omp_src) || !adv_re.is_match(&omp_src)
            {
                ctx.errors.push(
                    ".agent/harness/omp/config.yml: retry must enable modelFallback: true and define advisor/gate fallbackChains"
                        .to_string(),
                );
            }
        }
    }
    // 6. Exercise crate::contracts (read_task_contract, derive_task_manifest, validate_dispatch_contract, prepare_dispatch_assignment, freeze_task_set, verify_frozen_task_set)
    let _ = fs::create_dir_all(troot.join("backend/src"));
    let _ = fs::create_dir_all(troot.join(".agent/planning/test-plan"));
    let _ = fs::write(
        troot.join("backend/src/Sample.cs"),
        "public class Sample\n{\n}\n",
    );
    let task_rel = ".agent/planning/test-plan/TASK-01-a.md";
    let task_body = r#"# TASK-01
```json
{
  "contract_version": 1,
  "task_id": "task-01",
  "slice_id": "TASK-01-a",
  "role": "backend-specialist",
  "scope_files": ["backend/src/Sample.cs"],
  "shared_read_paths": [],
  "allowed_tools": ["Read", "Edit"],
  "expected_checks": ["dotnet build"],
  "acceptance": "Sample compiles cleanly",
  "verification_mode": "verifier-subagent"
}
```
"#;
    let _ = fs::write(troot.join(task_rel), task_body);

    match read_task_contract(troot, task_rel) {
        Ok(contract) => {
            let manifest = derive_task_manifest(&contract);
            if manifest.get("manifest_version").and_then(|v| v.as_u64()) != Some(2) {
                ctx.errors.push(
                    "contracts: derive_task_manifest did not produce manifest_version 2"
                        .to_string(),
                );
            }
            let assignment = json!({
                "contract_ref": task_rel,
                "contract_version": 1,
                "extraNote": "Lưu ý giữ nguyên chữ ký."
            });
            if let Err(e) = validate_dispatch_contract(troot, &assignment) {
                ctx.errors
                    .push(format!("contracts: validate_dispatch_contract failed: {e}"));
            }
            let prepared = prepare_dispatch_assignment(troot, &assignment);
            if prepared.get("ok").and_then(|v| v.as_bool()) != Some(true)
                || prepared.pointer("/assignment/dispatch_validated").and_then(|v| v.as_bool())
                    != Some(true)
            {
                ctx.errors.push(format!(
                    "contracts: prepare_dispatch_assignment failed: {prepared}"
                ));
            }
            let too_long = json!({
                "contract_ref": task_rel,
                "extraNote": "x".repeat(805)
            });
            let bad_prep = prepare_dispatch_assignment(troot, &too_long);
            if bad_prep.get("ok").and_then(|v| v.as_bool()) != Some(false) {
                ctx.errors.push(
                    "contracts: prepare_dispatch_assignment must reject extraNote > 800 chars"
                        .to_string(),
                );
            }
            let paths = vec![task_rel.to_string()];
            match freeze_task_set(troot, &paths) {
                Ok(frozen) => {
                    if let Err(e) = verify_frozen_task_set(troot, &paths, Some(&frozen)) {
                        ctx.errors.push(format!(
                            "contracts: verify_frozen_task_set failed before change: {e}"
                        ));
                    }
                    let _ = fs::write(
                        troot.join("backend/src/Sample.cs"),
                        "public class Sample { public int X { get; set; } }\n",
                    );
                    if verify_frozen_task_set(troot, &paths, Some(&frozen)).is_ok() {
                        ctx.errors.push(
                            "contracts: verify_frozen_task_set must fail after source change"
                                .to_string(),
                        );
                    }
                }
                Err(e) => {
                    ctx.errors
                        .push(format!("contracts: freeze_task_set failed: {e}"));
                }
            }
        }
        Err(e) => {
            ctx.errors
                .push(format!("contracts: read_task_contract failed: {e}"));
        }
    }
}

fn validate_ui_evidence_fixtures(ctx: &mut ValidatorCtx) {
    let tmp = match TempDirGuard::new("cogain-ui-evidence-") {
        Ok(t) => t,
        Err(e) => {
            ctx.errors.push(format!("ui-evidence temp dir failed: {e}"));
            return;
        }
    };
    let troot = tmp.path();
    let ev_dir = troot.join(".agent/reports/ui-evidence/demo");
    if fs::create_dir_all(&ev_dir).is_err() {
        ctx.errors.push("ui-evidence fixtures: failed to create directories".to_string());
        return;
    }
    let mut png_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    png_bytes.extend_from_slice(&[0u8; 32]);
    let target_png_rel = ".agent/reports/ui-evidence/demo/desktop.png";
    let _ = fs::write(troot.join(target_png_rel), &png_bytes);

    let webm_bytes = b"\x1a\x45\xdf\xa3demo-webm-stream";
    let target_webm_rel = ".agent/reports/ui-evidence/demo/session.webm";
    let _ = fs::write(troot.join(target_webm_rel), webm_bytes);
    let webm_sha = sha256_hex(webm_bytes);

    let tel_rel = ".agent/reports/ui-evidence/demo/telemetry.json";
    let _ = fs::write(
        troot.join(tel_rel),
        json!({
            "status": "ok",
            "exit_code": 0,
            "hard_fails": 0,
            "console_errors": 0,
            "page_errors": 0,
            "failed_requests": 0,
            "screenshots": ["desktop.png"],
            "video": { "path": "session.webm", "sha256": webm_sha }
        })
        .to_string(),
    );

    if let Err(errs) = validate_ui_probe_evidence(troot, &[tel_rel.to_string()]) {
        ctx.errors.push(format!("ui-probe telemetry fixture (valid PASS) failed: {errs:?}"));
    }

    write_single_session(
        troot,
        "s-ui-pass",
        &json!({
            "sessionId": "s-ui-pass",
            "updatedAt": 9_999_999_999_999u64,
            "frontendEdited": true,
            "uiEvidencePaths": [tel_rel]
        }),
    );
    if let Some(reason) = evaluate_main_stop_gate(troot, "s-ui-pass", "UI_GATE: PASS\n", false) {
        ctx.errors.push(format!("ui-probe fixture (stop-gate valid UI_GATE PASS) should allow, got {reason}"));
    }

    let bad_rel = ".agent/reports/ui-evidence/demo/bad.json";
    let _ = fs::write(troot.join(bad_rel), "{\"status\":");
    write_single_session(
        troot,
        "s-ui-bad",
        &json!({
            "sessionId": "s-ui-bad",
            "updatedAt": 9_999_999_999_999u64,
            "frontendEdited": true,
            "uiEvidencePaths": [bad_rel]
        }),
    );
    if evaluate_main_stop_gate(troot, "s-ui-bad", "UI_GATE: PASS\n", false).is_none() {
        ctx.errors.push("ui-probe fixture (stop-gate invalid UI_GATE PASS) must block".to_string());
    }
    for (idx, example) in [
        "```text\nUI_GATE: PASS\n```",
        "   ```long-fence\nUI_GATE: PASS\n   ```",
        "~~~~\nUI_GATE: PASS\n~~~~",
    ]
    .iter()
    .enumerate()
    {
        if evaluate_main_stop_gate(troot, "s-ui-bad", example, false).is_some() {
            ctx.errors.push(format!("ui-probe fixture (fenced UI example {idx}) must not block"));
        }
    }
}

/// Contract UX-* phải khớp md theo mã, mọi tham chiếu cơ chế phải phân giải được; `has` chưa chạy ở cổng chỉ cảnh báo.
fn validate_ui_ux_invariant_sync(ctx: &mut ValidatorCtx) {
    if ctx.is_standalone_kit {
        return;
    }
    let a = match crate::ui_ux::audit(
        &ctx.root,
        &ctx.root.join(crate::ui_ux::CONTRACT),
        &ctx.root.join(crate::ui_ux::MD_DIR),
    ) {
        Ok(a) => a,
        Err(e) => {
            ctx.errors.push(format!("{}: không đọc được invariant UI-UX: {e}", crate::ui_ux::CONTRACT));
            return;
        }
    };
    if !a.only_md.is_empty() || !a.only_json.is_empty() {
        ctx.errors.push(format!(
            "ui-ux: mã UX-* lệch giữa md và contract: chỉ trong md {:?}, chỉ trong contract {:?}",
            a.only_md, a.only_json
        ));
    }
    if !a.unresolved.is_empty() {
        ctx.errors.push(format!("ui-ux: tham chiếu cơ chế không phân giải: {:?}", a.unresolved));
    }
    if !a.ungated.is_empty() {
        ctx.warnings.push(format!(
            "ui-ux: {} invariant has chưa chạy ở cổng pre-commit/CI (chỉ kiểm tay): {:?}",
            a.ungated.len(),
            a.ungated
        ));
    }
}

fn validate_ui_ux_engine(ctx: &mut ValidatorCtx) {
    for (rel, max_bytes) in [
        (".agent/workflows/plan.md", 8192u64),
        (".agent/workflows/orchestrate.md", 8192u64),
        (".agent/harness/omp/WATCHDOG.md", 4096u64),
    ] {
        let p = ctx.root.join(rel);
        if p.exists() {
            if let Ok(md) = fs::metadata(&p) {
                if md.len() > max_bytes {
                    ctx.errors.push(format!(
                        "{rel} ({} bytes) vượt trần {max_bytes} bytes; giữ gọn theo chuẩn Reasoning Kernel.",
                        md.len()
                    ));
                }
            }
        }
    }

    let tmp = match TempDirGuard::new("cogain-uiux-") {
        Ok(t) => t,
        Err(e) => {
            ctx.errors.push(format!("ui-ux temp dir failed: {e}"));
            return;
        }
    };
    let troot = tmp.path();

    let app_css_dir = troot.join("frontend/sampleapp/src");
    if fs::create_dir_all(&app_css_dir).is_err() {
        ctx.errors
            .push("ui-ux fixtures: failed to create directories".to_string());
        return;
    }

    let bad_tsx = app_css_dir.join("bad.tsx");
    let bad_code = [
        "import { ResizableWrapTable } from '@shared/components/resizable-wrap-table';",
        "import { CustomTable } from '@shared/components/custom-table';",
        "import { Button } from '@shared/ui/button';",
        "export function Demo({ q }: { q: { isFetching: boolean } }) {",
        "  const items = new Set<string>(['a']);",
        "  const InlineRow = () => <div>{items.size}</div>;",
        "  return (",
        "    <div>",
        "      <InlineRow />",
        "      <Button>Luu</Button>",
        "      <CustomTable data={[]} columns={[]} loading={q.isFetching} />",
        "      <ResizableWrapTable data={[]} columns={[]} footer={<div>Tong</div>} />",
        "    </div>",
        "  );",
        "}",
    ]
    .join("\n");
    let _ = fs::write(&bad_tsx, bad_code);

    let pdf_tsx = app_css_dir.join("doc-pdf.tsx");
    let _ = fs::write(
        &pdf_tsx,
        "import { Document, Text } from '@react-pdf/renderer';\nexport const Doc = () => <Document><Text style={{ color: '#1f2937' }}>Hi</Text></Document>;\n",
    );

    let broken_tsx = app_css_dir.join("incomplete.tsx");
    let _ = fs::write(
        &broken_tsx,
        "export function Half() { return <div><span>; }\n",
    );

    let bad_tsx_str = bad_tsx.to_string_lossy().to_string();
    let audit_bad = audit_tsx_ux_with_options(troot, &[bad_tsx_str.clone()], None, false, 50);
    let bad_findings = audit_bad
        .get("findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let rule_ids: HashSet<String> = bad_findings
        .iter()
        .filter_map(|f| f.get("rule_id").and_then(|v| v.as_str()).map(String::from))
        .collect();
    for expected in [
        "resizable-table-footer-outside-table",
        "table-loading-uses-isfetching",
        "inline-component-in-render",
    ] {
        if !rule_ids.contains(expected) {
            ctx.errors.push(format!(
                "ui-ux AST fixture missed {expected}: got {:?}",
                rule_ids
            ));
        }
    }
    if bad_findings.iter().any(|f| {
        let msg = f.get("message").and_then(|v| v.as_str()).unwrap_or("");
        msg.contains("whitespace-nowrap") || msg.contains("Set")
    }) {
        ctx.errors.push(
            "ui-ux AST fixture reported forbidden false-positive on Button whitespace-nowrap or Set"
                .to_string(),
        );
    }

    let noisy_tsx = app_css_dir.join("noisy-with-broken.tsx");
    let many_hex: String = (0..30)
        .map(|i| format!("      <div className=\"bg-red-500\">r{i}</div>"))
        .collect::<Vec<_>>()
        .join("\n");
    let _ = fs::write(
        &noisy_tsx,
        format!(
            "import {{ ResizableWrapTable }} from '@shared/components/resizable-wrap-table';\nexport function Noisy() {{\n  return <div>\n{many_hex}\n    <ResizableWrapTable data={{[]}} columns={{[]}} footer={{<div>Tong</div>}} />\n  </div>;\n}}\n"
        ),
    );
    let prioritized = audit_tsx_ux_with_options(
        troot,
        &[noisy_tsx.to_string_lossy().to_string()],
        None,
        true,
        1,
    );
    if prioritized
        .pointer("/findings/0/rule_id")
        .and_then(|v| v.as_str())
        != Some("resizable-table-footer-outside-table")
    {
        ctx.errors.push(format!(
            "ui-ux confirmedOnly prioritization failed: got {}",
            prioritized["findings"]
        ));
    }

    let mut line_filter = HashMap::new();
    let bad_rel = to_posix_rel(troot, &bad_tsx);
    line_filter.insert(bad_rel, HashSet::from([1usize, 2, 3, 10]));
    let line_filtered =
        audit_tsx_ux_with_options(troot, &[bad_tsx_str.clone()], Some(&line_filter), false, 50);
    if line_filtered
        .get("findings")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(true)
    {
        ctx.errors.push(format!(
            "ui-ux changedLinesByFile filter leaked unchanged lines: {}",
            line_filtered["findings"]
        ));
    }

    let audit_pdf = audit_tsx_ux_with_options(
        troot,
        &[pdf_tsx.to_string_lossy().to_string()],
        None,
        false,
        50,
    );
    if audit_pdf
        .get("findings")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(true)
    {
        ctx.errors.push(format!(
            "ui-ux PDF exemption failed: {}",
            audit_pdf["findings"]
        ));
    }

    let audit_inc = audit_tsx_ux_with_options(
        troot,
        &[broken_tsx.to_string_lossy().to_string()],
        None,
        false,
        50,
    );
    if audit_inc.get("status").and_then(|v| v.as_str()) != Some("incomplete")
        || audit_inc
            .get("findings")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(true)
    {
        ctx.errors.push(format!(
            "ui-ux incomplete TSX syntax should return incomplete with 0 findings, got {audit_inc}"
        ));
    }

    let changed_map = build_changed_lines_map_from_checks(
        troot,
        &[json!({
            "tool_name": "Edit",
            "tool_input": {
                "file_path": bad_tsx_str,
                "new_content": "<Button>Luu</Button>",
                "StartLine": 1,
                "EndLine": 1
            }
        })],
    );
    let untouched = audit_tsx_ux_with_options(
        troot,
        &[bad_tsx.to_string_lossy().to_string()],
        Some(&changed_map),
        false,
        50,
    );
    let untouched_footer = untouched
        .get("findings")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter().any(|f| {
                f.get("rule_id").and_then(|v| v.as_str())
                    == Some("resizable-table-footer-outside-table")
            })
        })
        .unwrap_or(false);
    if untouched_footer {
        ctx.errors.push(format!(
            "ui-ux buildChangedLinesMapFromChecks leaked untouched footer line: {}",
            untouched["findings"]
        ));
    }

    let slop_tsx = troot.join("frontend/sampleapp/src/SlopSample.tsx");
    let _ = fs::write(
        &slop_tsx,
        "import { AsyncCombobox } from '@shared/components/async-combobox';\nexport function SlopSample() {\n  return <Button onClick={() => {}}><button>Nested</button></Button>;\n}\n",
    );
    let slop_audit = audit_tsx_ux_with_options(
        troot,
        &[slop_tsx.to_string_lossy().to_string()],
        None,
        false,
        50,
    );
    let rule_ids: Vec<String> = slop_audit
        .get("findings")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("rule_id").and_then(|v| v.as_str()).map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if !rule_ids.iter().any(|r| r == "nested-interactive-element")
        || !rule_ids.iter().any(|r| r == "deprecated-shared-component")
    {
        ctx.errors.push(format!(
            "ui-ux new AST rules (nested-interactive-element + deprecated-shared-component) failed: {rule_ids:?}"
        ));
    }
}

fn scan_hygiene_tree(
    ctx: &mut ValidatorCtx,
    dir: &Path,
    py_checks: &mut Vec<(PathBuf, String)>,
    win_re: &Regex,
    text_ext_re: &Regex,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "node_modules" || name == "target" {
            continue;
        }
        let full = entry.path();
        let rel = ctx.rel(&full);
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if name == "__pycache__" {
                ctx.errors
                    .push(format!("{rel}: forbidden __pycache__ directory"));
                continue;
            }
            scan_hygiene_tree(ctx, &full, py_checks, win_re, text_ext_re);
            continue;
        }
        if name.starts_with(".temp-") || name.ends_with(".pyc") {
            ctx.errors
                .push(format!("{rel}: forbidden temp/bytecode artifact '{name}'"));
            continue;
        }
        if name.ends_with(".py") {
            py_checks.push((full.clone(), rel.clone()));
        }
        if text_ext_re.is_match(&name) {
            if let Ok(text) = fs::read_to_string(&full) {
                if win_re.is_match(&text) {
                    ctx.errors.push(format!(
                        "{rel}: hardcoded /mnt/<drive>/Users/ path in runtime skill/script"
                    ));
                }
            }
        }
    }
}

fn extract_md_body(raw: &str) -> &str {
    let norm = raw;
    if !norm.starts_with("---") {
        return norm.trim();
    }
    let mut offset = 0usize;
    let mut lines = norm.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return norm.trim();
    };
    offset += first.len();
    if !first.trim_end().eq("---") {
        return norm.trim();
    }
    for line in lines {
        offset += line.len();
        if line.trim() == "---" {
            return norm[offset..].trim();
        }
    }
    norm.trim()
}

fn validate_skill_hygiene_syntax_cli_registry_and_harness_drift(ctx: &mut ValidatorCtx) {
    // 1. No empty scripts/ directory in active skills
    if let Ok(rd) = fs::read_dir(&ctx.skill_root) {
        let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let scripts_dir = p.join("scripts");
            if scripts_dir.is_dir() {
                if let Ok(srd) = fs::read_dir(&scripts_dir) {
                    let count = srd
                        .flatten()
                        .filter(|e| e.file_name().to_string_lossy() != ".DS_Store")
                        .count();
                    if count == 0 {
                        ctx.errors.push(format!(
                            "{}: empty scripts directory in active skill",
                            ctx.rel(&scripts_dir)
                        ));
                    }
                }
            }
        }
    }

    // 2. Tree hygiene & python files
    let win_re = Regex::new(r"/mnt/[a-zA-Z]/Users/").unwrap();
    let text_ext_re =
        Regex::new(r"(?i)\.(?:md|mjs|js|cjs|py|sh|json|ts|tsx|yml|yaml|rs|toml)$").unwrap();
    let mut py_checks = Vec::new();
    for d in [ctx.skill_root.clone(), ctx.root.join(".agent/scripts")] {
        scan_hygiene_tree(ctx, &d, &mut py_checks, &win_re, &text_ext_re);
    }

    // Only check the retained JS/CJS/MJS files (under playwright-skill + vite.fastcheck.config.mjs)
    let mut js_checks: Vec<(PathBuf, String)> = Vec::new();
    let pw_dir = ctx.skill_root.join("playwright-skill");
    for f in walk_matching(&pw_dir, &|p| has_ext(p, ".js") || has_ext(p, ".cjs")) {
        let rel = ctx.rel(&f);
        js_checks.push((f, rel));
    }
    let vite_fc = ctx.root.join(".agent/harness/fastcheck/vite.fastcheck.config.mjs");
    if vite_fc.exists() {
        let rel = ctx.rel(&vite_fc);
        js_checks.push((vite_fc, rel));
    }
    // 3. CLI registry validation
    struct CliHelpJob {
        id: String,
        verb: String,
        bin: String,
        args: Vec<String>,
    }
    let mut cli_help_jobs = Vec::new();
    let cli_reg_path = ctx.contract_root.join("cli-registry.json");
    if !cli_reg_path.exists() {
        ctx.errors
            .push(".agent/contracts/cli-registry.json: missing CLI registry".to_string());
    } else if let Some(reg) = ctx.read_json(&cli_reg_path) {
        let ver = reg.get("schemaVersion").and_then(|v| v.as_u64());
        let clis = reg.get("clis").and_then(|v| v.as_array());
        if ver != Some(1) || clis.is_none() {
            ctx.errors.push(
                ".agent/contracts/cli-registry.json: schemaVersion 1 and clis[] required"
                    .to_string(),
            );
        } else {
            let mut seen_ids = HashSet::new();
            for entry in clis.unwrap() {
                let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let owner_skill = entry
                    .get("owner_skill")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let entrypoint = entry
                    .get("entrypoint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let runtime = entry.get("runtime").and_then(|v| v.as_str()).unwrap_or("");
                if id.is_empty()
                    || owner_skill.is_empty()
                    || entrypoint.is_empty()
                    || runtime.is_empty()
                {
                    ctx.errors.push(
                        ".agent/contracts/cli-registry.json: each CLI needs id, owner_skill, entrypoint, runtime"
                            .to_string(),
                    );
                    continue;
                }
                if !seen_ids.insert(id.to_string()) {
                    ctx.errors.push(format!(
                        ".agent/contracts/cli-registry.json: duplicate CLI id '{id}'"
                    ));
                }
                let verb = entry
                    .get("args")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_str())
                    .unwrap_or(id)
                    .to_string();
                ctx.cli_verbs.insert(verb.clone());
                if ctx.is_standalone_kit
                    && entry.get("standalone_kit").and_then(|v| v.as_bool()) == Some(false)
                {
                    continue;
                }
                if !ctx.skills.contains_key(owner_skill) {
                    ctx.errors.push(format!(
                        ".agent/contracts/cli-registry.json:{id}: missing owner_skill '{owner_skill}'"
                    ));
                }
                let abs_entry = ctx.root.join(entrypoint);
                if !abs_entry.exists() {
                    ctx.errors.push(format!(
                        ".agent/contracts/cli-registry.json:{id}: missing entrypoint '{entrypoint}'"
                    ));
                    continue;
                }

                let extra_args: Vec<String> = entry
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| match x {
                                Value::String(s) => Some(s.clone()),
                                _ => Some(x.to_string()),
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                // Avoid self-recursion on validate-system
                let is_self = id == "validate-system"
                    || extra_args.iter().any(|a| a == "validate-system");
                if !is_self
                    && entry.get("help_check").and_then(|v| v.as_bool()) != Some(false)
                {
                    let abs_str = abs_entry.to_string_lossy().to_string();
                    let bin = match runtime {
                        "python3" => "python3".to_string(),
                        "bash" | "shell" => "bash".to_string(),
                        _ => "node".to_string(),
                    };
                    let mut args = Vec::new();
                    if runtime == "python3" {
                        args.push("-B".to_string());
                    }
                    args.push(abs_str);
                    args.extend(extra_args);
                    args.push("--help".to_string());
                    cli_help_jobs.push(CliHelpJob {
                        id: id.to_string(),
                        verb,
                        bin,
                        args,
                    });
                }
            }
        }
    }

    // Run JS syntax, Python AST, and CLI --help checks in parallel
    let root_ref = &ctx.root;
    let js_errs: Vec<String> = js_checks
        .par_iter()
        .filter_map(|(full, rel)| {
            match Command::new("node")
                .arg("--check")
                .arg(full)
                .current_dir(root_ref)
                .output()
            {
                Ok(out) if out.status.success() => None,
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let first = stderr.trim().lines().next().unwrap_or("failed");
                    Some(format!("{rel}: node --check failed ({first})"))
                }
                Err(e) => Some(format!("{rel}: node --check failed ({e})")),
            }
        })
        .collect();
    ctx.errors.extend(js_errs);

    let py_errs: Vec<String> = py_checks
        .par_iter()
        .filter_map(|(full, rel)| {
            match Command::new("python3")
                .args([
                    "-B",
                    "-c",
                    "import ast,sys; ast.parse(open(sys.argv[1],'rb').read(), sys.argv[1])",
                ])
                .arg(full)
                .current_dir(root_ref)
                .output()
            {
                Ok(out) if out.status.success() => None,
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let first = stderr.trim().lines().next().unwrap_or("failed");
                    Some(format!("{rel}: python3 ast.parse failed ({first})"))
                }
                Err(e) => Some(format!("{rel}: python3 ast.parse failed ({e})")),
            }
        })
        .collect();
    ctx.errors.extend(py_errs);

    // Trợ giúp thành công được giữ theo verb để I9 đối chiếu op/cờ trong skill; lỗi `--help` vẫn là lỗi registry.
    let help_results: Vec<(String, Result<String, String>)> = cli_help_jobs
        .par_iter()
        .map(|job| {
            let res = match Command::new(&job.bin)
                .args(&job.args)
                .current_dir(root_ref)
                .output()
            {
                Ok(out) if out.status.success() => {
                    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
                }
                Ok(out) => Err(format!(
                    ".agent/contracts/cli-registry.json:{}: --help failed (exit {:?})",
                    job.id,
                    out.status.code()
                )),
                Err(e) => Err(format!(
                    ".agent/contracts/cli-registry.json:{}: --help failed ({e})",
                    job.id
                )),
            };
            (job.verb.clone(), res)
        })
        .collect();
    for (verb, res) in help_results {
        match res {
            Ok(text) => ctx.cli_help.entry(verb).or_default().push_str(&text),
            Err(e) => ctx.errors.push(e),
        }
    }

    // 4. Harness agent drift warnings
    if !ctx.is_standalone_kit {
        for agent_file in walk_matching(&ctx.agent_root, &|p| has_ext(p, ".md")) {
            let name = to_posix_rel(&ctx.agent_root, &agent_file);
            let Ok(raw_canon) = fs::read_to_string(&agent_file) else {
                continue;
            };
            let canonical_body = extract_md_body(&raw_canon);
            let claude_file = ctx.root.join(".claude/agents").join(&name);
            if !claude_file.exists() {
                ctx.warnings.push(format!(
                    ".claude/agents/{name}: missing generated/linked agent profile"
                ));
            } else if let Ok(raw_claude) = fs::read_to_string(&claude_file) {
                if extract_md_body(&raw_claude) != canonical_body {
                    ctx.warnings.push(format!(
                        ".claude/agents/{name}: harness agent body drift vs .agent/agents/{name}"
                    ));
                }
            }

            for (hdr_file, out_file, out_label) in [
                (
                    ctx.root.join(".agent/harness/agy/agents").join(&name),
                    ctx.root.join(".agents/agents").join(&name),
                    format!(".agents/agents/{name}"),
                ),
                (
                    ctx.root.join(".agent/harness/omp/agents").join(&name),
                    ctx.root.join(".omp/agents").join(&name),
                    format!(".omp/agents/{name}"),
                ),
            ] {
                if !hdr_file.exists() {
                    continue;
                }
                if !out_file.exists() {
                    ctx.warnings.push(format!(
                        "{out_label}: missing rendered harness agent (run install-harness-wiring.sh)"
                    ));
                    continue;
                }
                if let (Ok(hdr), Ok(actual)) =
                    (fs::read_to_string(&hdr_file), fs::read_to_string(&out_file))
                {
                    let expected_single = format!("{}\n{}", hdr.trim_end(), canonical_body);
                    let expected_double = format!("{}\n\n{}", hdr.trim_end(), canonical_body);
                    if actual.trim() != expected_single.trim()
                        && actual.trim() != expected_double.trim()
                    {
                        ctx.warnings.push(format!(
                            "{out_label}: harness agent body drift vs .agent/agents/{name}"
                        ));
                    }
                }
            }
        }
    }
}

struct FastLauncher {
    bin: PathBuf,
    prefix_args: Vec<String>,
}

fn resolve_cogain_fast_launcher(root: &Path) -> Option<FastLauncher> {
    if let Ok(exe) = std::env::current_exe() {
        let exe_str = exe.to_string_lossy();
        if exe.exists() && !exe_str.contains("/deps/") && !exe_str.contains("\\deps\\") {
            return Some(FastLauncher {
                bin: exe,
                prefix_args: Vec::new(),
            });
        }
    }
    if let Ok(env_bin) = std::env::var("COGAIN_FAST_BIN") {
        let p = PathBuf::from(env_bin);
        if p.exists() {
            return Some(FastLauncher {
                bin: p,
                prefix_args: Vec::new(),
            });
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home).join(".local/share/cogain-agent/bin/cogain-fast");
        if p.exists() {
            return Some(FastLauncher {
                bin: p,
                prefix_args: Vec::new(),
            });
        }
    }
    let sh = root.join(".agent/scripts/cogain-fast.sh");
    if sh.exists() {
        return Some(FastLauncher {
            bin: PathBuf::from("bash"),
            prefix_args: vec![sh.to_string_lossy().to_string()],
        });
    }
    None
}

fn validate_codemod_fixtures(ctx: &mut ValidatorCtx) {
    let fixture_dir = ctx.skill_root.join("codemod/fixtures");
    if !fixture_dir.exists() {
        return;
    }
    let Some(launcher) = resolve_cogain_fast_launcher(&ctx.root) else {
        return;
    };
    let mut args = launcher.prefix_args;
    args.extend([
        "codemod".to_string(),
        "verify-fixtures".to_string(),
        "--root".to_string(),
        ctx.root.to_string_lossy().to_string(),
    ]);
    match Command::new(&launcher.bin)
        .args(&args)
        .current_dir(&ctx.root)
        .output()
    {
        Ok(out) => {
            if ctx.is_standalone_kit && out.status.code() == Some(3) {
                return;
            }
            if let Ok(res) = serde_json::from_slice::<Value>(&out.stdout) {
                if res.get("status").and_then(|v| v.as_str()) != Some("ok") {
                    if let Some(arr) = res.get("errors").and_then(|v| v.as_array()) {
                        for msg in arr {
                            if let Some(s) = msg.as_str() {
                                ctx.errors.push(s.to_string());
                            }
                        }
                    } else {
                        ctx.errors
                            .push("codemod verify-fixtures failed".to_string());
                    }
                }
            } else if !out.status.success() {
                ctx.errors.push(format!(
                    "codemod verify-fixtures failed (exit {:?})",
                    out.status.code()
                ));
            }
        }
        Err(e) => {
            ctx.errors
                .push(format!("codemod verify-fixtures failed ({e})"));
        }
    }
}

fn validate_cli_security_gates(ctx: &mut ValidatorCtx) {
    let Some(launcher) = resolve_cogain_fast_launcher(&ctx.root) else {
        return;
    };
    let root_str = ctx.root.to_string_lossy().to_string();
    let mut jobs: Vec<(&'static str, Vec<String>)> = Vec::new();

    if ctx
        .root
        .join(".agent/tools/cogain-fast/src/pg_readonly.rs")
        .exists()
    {
        let pg_cases: [(&str, &str, &str); 13] = [
            ("pg-readonly mid-line backslash", "query", "SELECT 1 \\! id #"),
            ("pg-readonly dollar tag bypass", "explain", "SELECT 1 AS x$a$ ; DROP TABLE t ; SELECT 1 AS y$a$"),
            ("pg-readonly non-ASCII dollar tag", "explain", "select $é$ ' $é$ ; COMMIT; DROP TABLE t"),
            ("pg-readonly CR comment bypass", "explain", "select 1 --\r; COMMIT; DROP TABLE t"),
            ("pg-readonly E-string bypass", "query", "SELECT E'\\'' ) t; DROP TABLE t -- '"),
            ("pg-readonly unicode escape", "query", "SELECT U&\"dbl\\0069nk_exec\"()"),
            ("pg-readonly dblink_exec", "query", "SELECT dblink_exec('x','select 1')"),
            ("pg-readonly SET", "query", "SET work_mem = 64"),
            ("pg-readonly set_config", "query", "SELECT set_config('statement_timeout','0',false)"),
            ("pg-readonly pg_try_advisory_xact_lock", "query", "SELECT pg_try_advisory_xact_lock(1)"),
            ("pg-readonly pg_notify", "query", "SELECT pg_notify('c','p')"),
            ("pg-readonly pg_stat_reset", "query", "SELECT pg_stat_reset()"),
            ("pg-readonly loread", "query", "SELECT loread(lo_open(1,0),10)"),
        ];
        for (label, sub, sql) in pg_cases {
            jobs.push((
                label,
                vec![
                    "pg-readonly".to_string(),
                    sub.to_string(),
                    "--root".to_string(),
                    root_str.clone(),
                    "--env-pg".to_string(),
                    "--sql".to_string(),
                    sql.to_string(),
                    "--json".to_string(),
                ],
            ));
        }
    }

    if ctx
        .root
        .join(".agent/tools/cogain-fast/src/dispatch_check.rs")
        .exists()
    {
        let dispatch_cases: Vec<(&str, Vec<&str>)> = vec![
            (
                "check-dispatch dotted dir overlap",
                vec![
                    "check-dispatch", "validate", "--role", "backend-specialist",
                    "--paths-a", "backend/src/Services/ServiceDesk/ServiceDesk.API",
                    "--paths-b", "backend/src/Services/ServiceDesk/ServiceDesk.API/Program.cs",
                    "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch bare deny dir",
                vec![
                    "check-dispatch", "validate", "--role", "backend-specialist",
                    "--paths-a", "backend/tests", "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch parent glob covering deny",
                vec![
                    "check-dispatch", "validate", "--role", "backend-specialist",
                    "--paths-a", "backend/**", "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch mid-segment deny wildcard",
                vec![
                    "check-dispatch", "validate", "--role", "backend-specialist",
                    "--paths-a", "backend/src/Services/Foo/*igrations/x.sql",
                    "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch wildcard covering deny dir",
                vec![
                    "check-dispatch", "validate", "--role", "backend-specialist",
                    "--paths-a", "backend/*/Services/Foo/x.cs",
                    "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch zero write_paths role",
                vec![
                    "check-dispatch", "validate", "--role", "researcher",
                    "--paths-a", "backend/a.cs", "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch tester prod path deny",
                vec![
                    "check-dispatch", "validate", "--role", "tester",
                    "--paths-a", "backend/src/Services/HR/Foo.cs", "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch glob overlap",
                vec![
                    "check-dispatch", "validate", "--role", "frontend-specialist",
                    "--paths-a", "frontend/hrm/src/**/*.tsx",
                    "--paths-b", "frontend/hrm/src/routes/a.tsx",
                    "--acceptance", "Pass", "--json",
                ],
            ),
            (
                "check-dispatch path traversal",
                vec![
                    "check-dispatch", "validate", "--role", "frontend-specialist",
                    "--paths-a", "frontend/../.agent/rules/x.md",
                    "--acceptance", "Pass", "--json",
                ],
            ),
        ];
        for (label, base_args) in dispatch_cases {
            let mut full_args: Vec<String> = base_args.into_iter().map(String::from).collect();
            full_args.push("--root".to_string());
            full_args.push(root_str.clone());
            jobs.push((label, full_args));
        }
    }

    let is_standalone = ctx.is_standalone_kit;
    let bin = &launcher.bin;
    let prefix = &launcher.prefix_args;
    let gate_errs: Vec<String> = jobs
        .par_iter()
        .filter_map(|(label, args)| {
            let mut cmd_args = prefix.clone();
            cmd_args.extend(args.iter().cloned());
            match Command::new(bin)
                .args(&cmd_args)
                .current_dir(&ctx.root)
                .output()
            {
                Ok(out) => {
                    let code = out.status.code();
                    if is_standalone && code == Some(3) {
                        None
                    } else if code == Some(EXIT_POLICY_DENY) {
                        None
                    } else if out.status.success() {
                        Some(format!("{label}: expected policy-deny exit 2, got 0"))
                    } else {
                        Some(format!("{label}: expected exit 2, got {code:?}"))
                    }
                }
                Err(e) => Some(format!("{label}: expected exit 2, got error ({e})")),
            }
        })
        .collect();
    ctx.errors.extend(gate_errs);
}

fn write_catalog_file(
    root: &Path,
    skills: &BTreeMap<String, SkillEntry>,
    governance: Option<&Value>,
) -> Result<(), String> {
    let mut entries: Vec<(&String, &SkillEntry)> = skills.iter().collect();
    entries.sort_by(|(a, _), (b, _)| a.cmp(b));

    let project: Vec<(&String, &SkillEntry)> = entries
        .iter()
        .filter(|(n, _)| n.starts_with("cogain-"))
        .copied()
        .collect();
    let generic: Vec<(&String, &SkillEntry)> = entries
        .iter()
        .filter(|(n, _)| !n.starts_with("cogain-"))
        .copied()
        .collect();
    let quarantined = governance
        .and_then(|g| g.get("quarantinedSkills"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut lines = vec![
        format!("# Skill Catalog ({} skills)", entries.len()),
        String::new(),
        "> Generated by `cogain-fast validate-system --write-catalog`. Do not edit the inventory manually.".to_string(),
        String::new(),
        "## Routing Policy".to_string(),
        String::new(),
        "- Project-native skills own Cogain procedures and override generic examples when they conflict.".to_string(),
        "- Load only skills that change the current decision; a local task normally needs one router plus one or two domain skills.".to_string(),
        "- Source code and `AI_RULES.md` remain higher-priority truth sources.".to_string(),
        "- Quarantined skills live under `.agent/quarantine/skills` and are not part of active auto-discovery.".to_string(),
        String::new(),
        format!("## Project-Native ({})", project.len()),
        String::new(),
    ];
    for (name, sk) in &project {
        lines.push(format!("- `{name}`: {}", sk.description));
    }
    lines.push(String::new());
    lines.push(format!("## Generic / Transferable ({})", generic.len()));
    lines.push(String::new());
    for (name, sk) in &generic {
        lines.push(format!("- `{name}`: {}", sk.description));
    }
    lines.push(String::new());
    lines.push(format!("## Quarantined ({})", quarantined.len()));
    lines.push(String::new());
    lines.push(format!(
        "Danh sách đầy đủ {} skill đã loại/quarantine và chủ sở hữu thay thế được quản lý tại `.agent/knowledge/skill-governance.json`.",
        quarantined.len()
    ));
    lines.push(String::new());

    let out_path = root.join(".agent/SKILLS.md");
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&out_path, lines.join("\n")).map_err(|e| e.to_string())
}

fn validate_ast_ratchets_and_agy_tools(ctx: &mut ValidatorCtx) {
    // 1. Kiểm chứng thực thi đột biến Red -> Green cho toàn bộ luật trong ast-ratchets.json
    match crate::transforms::load_ratchet_suite(&ctx.root) {
        Err(e) => ctx.errors.push(format!(".agent/contracts/ast-ratchets.json: {e}")),
        Ok(suite) => {
            if suite.rules.len() < 18 {
                ctx.errors.push(format!(
                    ".agent/contracts/ast-ratchets.json: yêu cầu >= 18 luật bất biến lịch sử, hiện có {}",
                    suite.rules.len()
                ));
            }
            let mut seen_ids = HashSet::new();
            for rule in &suite.rules {
                if !seen_ids.insert(rule.id.clone()) {
                    ctx.errors.push(format!(
                        ".agent/contracts/ast-ratchets.json: trùng rule id '{}'",
                        rule.id
                    ));
                }
                if rule.source_ref.trim().is_empty() {
                    ctx.errors.push(format!(
                        ".agent/contracts/ast-ratchets.json: rule '{}' thiếu source_ref",
                        rule.id
                    ));
                }
                if crate::transforms::evaluate_ratchet_on_text(rule, &rule.red_snippet) {
                    ctx.errors.push(format!(
                        ".agent/contracts/ast-ratchets.json: rule '{}' KHÔNG bắt được red_snippet (phản ví dụ lọt cổng)",
                        rule.id
                    ));
                }
                if !crate::transforms::evaluate_ratchet_on_text(rule, &rule.green_snippet) {
                    ctx.errors.push(format!(
                        ".agent/contracts/ast-ratchets.json: rule '{}' chặn nhầm green_snippet",
                        rule.id
                    ));
                }
            }
        }
    }

    // 2. INV-01: Mọi AGY coding specialist có write_paths trong agent-registry.json bắt buộc khai báo edit_file + write_file + run_command trong tools:
    let reg_path = ctx.root.join(".agent/contracts/agent-registry.json");
    if let Ok(raw) = fs::read_to_string(&reg_path) {
        if let Ok(reg) = serde_json::from_str::<Value>(&raw) {
            let mut agent_entries: Vec<(String, Value)> = Vec::new();
            if let Some(arr) = reg.get("agents").and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(n) = item.get("name").and_then(|v| v.as_str()) {
                        agent_entries.push((n.to_string(), item.clone()));
                    }
                }
            } else if let Some(map) = reg.get("agents").and_then(|v| v.as_object()) {
                for (n, item) in map {
                    agent_entries.push((n.clone(), item.clone()));
                }
            }
            for (agent_name, cfg) in agent_entries {
                let agy_header = ctx
                    .root
                    .join(".agent/harness/agy/agents")
                    .join(format!("{agent_name}.md"));
                if !agy_header.is_file() {
                    continue;
                }
                let Ok(hdr) = fs::read_to_string(&agy_header) else {
                    continue;
                };
                let has_writes = cfg
                    .get("write_paths")
                    .and_then(|v| v.as_array())
                    .map(|a| !a.is_empty())
                    .unwrap_or(false);
                if agent_name == "architect" {
                    let frontmatter = hdr
                        .strip_prefix("---")
                        .and_then(|rest| rest.split_once("\n---").map(|(fm, _)| fm))
                        .unwrap_or(&hdr);
                    for req_tool in ["read_file", "write_file", "invoke_subagent", "send_message"] {
                        if !frontmatter.contains(req_tool) {
                            ctx.errors.push(format!(
                                ".agent/harness/agy/agents/{agent_name}.md: INV-01 vi phạm - architect thiếu tool '{req_tool}' trong frontmatter tools:"
                            ));
                        }
                    }
                    if frontmatter.contains("run_command") {
                        ctx.errors.push(format!(
                            ".agent/harness/agy/agents/{agent_name}.md: INV-01 vi phạm - architect không được khai báo 'run_command' trong frontmatter tools:"
                        ));
                    }
                } else if has_writes {
                    for req_tool in ["read_file", "edit_file", "write_file", "run_command"] {
                        if !hdr.contains(req_tool) {
                            ctx.errors.push(format!(
                                ".agent/harness/agy/agents/{agent_name}.md: INV-01 vi phạm - coding specialist thiếu tool '{req_tool}' trong frontmatter tools:"
                            ));
                        }
                    }
                } else {
                    for forbidden_tool in ["edit_file", "write_file"] {
                        if hdr.contains(forbidden_tool) {
                            ctx.errors.push(format!(
                                ".agent/harness/agy/agents/{agent_name}.md: INV-01 vi phạm - read-only specialist không được khai báo '{forbidden_tool}'"
                            ));
                        }
                    }
                }
            }
        }
    }

    // 3. INV-100X-05: Hiệu chuẩn 0% dương tính giả (Zero False-Positives) của ast-ratchets.json trên toàn bộ shared platform exemplars
    let ex_path = ctx.root.join(".agent/contracts/archetype-exemplars.json");
    if ex_path.is_file() {
        if let (Ok(ex_raw), Ok(suite)) = (
            fs::read_to_string(&ex_path),
            crate::transforms::load_ratchet_suite(&ctx.root),
        ) {
            if let Ok(ex_json) = serde_json::from_str::<Value>(&ex_raw) {
                let mut shared_exemplars: BTreeSet<String> = BTreeSet::new();
                if let Some(archs) = ex_json.get("archetypes").and_then(|v| v.as_object()) {
                    for (_k, arch) in archs {
                        for field in ["backend_exemplars", "frontend_exemplars"] {
                            if let Some(arr) = arch.get(field).and_then(|v| v.as_array()) {
                                for item in arr.iter().filter_map(|x| x.as_str()) {
                                    if item.starts_with("frontend/shared/")
                                        || item.starts_with("backend/src/BuildingBlocks/")
                                    {
                                        shared_exemplars.insert(item.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                for rel in shared_exemplars {
                    let abs = ctx.root.join(&rel);
                    if !abs.is_file() {
                        continue;
                    }
                    let Ok(content) = fs::read_to_string(&abs) else {
                        continue;
                    };
                    let ext = abs.extension().and_then(|s| s.to_str()).unwrap_or("");
                    for rule in &suite.rules {
                        let lang_ok = match rule.lang.as_str() {
                            "cs" => ext == "cs",
                            "ts" => ext == "ts" || ext == "tsx",
                            "tsx" => ext == "tsx",
                            _ => false,
                        };
                        if !lang_ok {
                            continue;
                        }
                        if !rule.path_contains.is_empty()
                            && !rule.path_contains.iter().any(|p| rel.contains(p))
                        {
                            continue;
                        }
                        if rule.exclude_contains.iter().any(|p| rel.contains(p)) {
                            continue;
                        }
                        if !crate::transforms::evaluate_ratchet_on_text(rule, &content) {
                            ctx.errors.push(format!(
                                ".agent/contracts/ast-ratchets.json: INV-100X-05 vi phạm - rule '{}' báo lỗi giả (false positive) trên shared platform exemplar '{}'",
                                rule.id, rel
                            ));
                        }
                    }
                }
            }
        }
    }

    // 4. INV-100X-06: Cấm tái xuất hiện thông báo hướng dẫn `swarm add` trong guard.rs
    let guard_rs = ctx.root.join(".agent/tools/cogain-fast/src/guard.rs");
    if guard_rs.is_file() {
        if let Ok(g_txt) = fs::read_to_string(&guard_rs) {
            if g_txt.contains("qua `swarm add`") {
                ctx.errors.push(
                    ".agent/tools/cogain-fast/src/guard.rs: INV-100X-06 vi phạm - thông báo lỗi guard không được hướng dẫn `swarm add` (phải dùng `invoke_subagent`)".to_string()
                );
            }
        }
    }
}

fn validate_no_unbounded_loop_and_timeout_regressions(ctx: &mut ValidatorCtx) {
    // INV-100X-01: Chặn tái phát vòng lặp nghiên cứu 2 pha không trần hoặc điều phối mặc định qua `swarm add`
    let forbidden_phrases = [
        ("swarm add", "cấm hướng dẫn gọi `swarm add` mặc định (phải dùng `invoke_subagent`)"),
        ("action: \"add\"", "cấm hướng dẫn `swarm` `action: \"add\"` mặc định (phải dùng `invoke_subagent`)"),
        ("gọi `swarm`", "cấm hướng dẫn gọi `swarm` mặc định ngoài `/swarm`"),
        ("KHÔNG áp trần", "cấm mở vòng lặp nghiên cứu không trần lượt/token"),
        ("CẤM trả lời ngay sau Pha 1", "cấm ép mở vòng lặp Pha 2 tuần tự bắt buộc cho mọi tác vụ đơn miền"),
    ];

    for rel_dir in [".agent/skills/research", ".agent/workflows", ".agent/agents"] {
        let dir = ctx.root.join(rel_dir);
        if !dir.exists() {
            continue;
        }
        for file in walk_matching(&dir, &|p| has_ext(p, ".md")) {
            let rel = ctx.rel(&file);
            if rel.ends_with("upgrade-agent.md") {
                continue;
            }
            let Ok(txt) = fs::read_to_string(&file) else {
                continue;
            };
            for (pat, reason) in &forbidden_phrases {
                if txt.contains(pat) {
                    ctx.errors.push(format!("{rel}: INV-100X-01 vi phạm - {reason} (khớp `{pat}`)"));
                }
            }
        }
    }

    // INV-100X-04: Ràng buộc hằng số PGCONNECT_TIMEOUT (1..=5s) chống treo TCP 134s
    let pg_to: u64 = crate::pg_readonly::PG_CONNECT_TIMEOUT_SECS.parse().unwrap_or(0);
    if !(1..=5).contains(&pg_to) {
        ctx.errors.push(format!(
            "pg_readonly: INV-100X-04 vi phạm - PG_CONNECT_TIMEOUT_SECS={} ngoài ngưỡng an toàn 1..=5s",
            crate::pg_readonly::PG_CONNECT_TIMEOUT_SECS
        ));
    }
}

fn strip_shell_strings_params_and_comments(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_sq {
            if b == b'\'' {
                in_sq = false;
            }
            i += 1;
            continue;
        }
        if in_dq {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_dq = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'\'' {
            in_sq = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_dq = true;
            i += 1;
            continue;
        }
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            break;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                }
                i += 1;
            }
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

pub(crate) fn find_shell_errexit_tail_traps(rel_path: &str, content: &str) -> Vec<String> {
    static SET_E_RE: OnceLock<Regex> = OnceLock::new();
    static FN_HDR_RE: OnceLock<Regex> = OnceLock::new();
    static ARITH_TRAP_RE: OnceLock<Regex> = OnceLock::new();
    let set_e_re = SET_E_RE.get_or_init(|| {
        Regex::new(r"^\s*set\s+(?:-[A-Za-z]*e[A-Za-z]*(?:\s|$)|-o\s+errexit\b)").unwrap()
    });
    let fn_hdr_re = FN_HDR_RE.get_or_init(|| {
        Regex::new(r"^\s*(?:function\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*(?:\(\))?\s*\{\s*(?:#.*)?$").unwrap()
    });
    let arith_trap_re = ARITH_TRAP_RE.get_or_init(|| {
        Regex::new(r"^\(\([^)]*(?:\+\+|--)[^)]*\)\)\s*;?$").unwrap()
    });

    if !content.lines().any(|l| set_e_re.is_match(l)) {
        return Vec::new();
    }

    struct ActiveFn {
        name: String,
        entry_depth: i32,
        last_stmt: Option<(usize, String)>,
    }

    let mut errors = Vec::new();
    let mut brace_depth: i32 = 0;
    let mut stack: Vec<ActiveFn> = Vec::new();

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(cap) = fn_hdr_re.captures(raw_line) {
            let fn_name = cap[1].to_string();
            // Reject control keywords like `else {` if ever written
            if !matches!(fn_name.as_str(), "if" | "else" | "elif" | "while" | "for" | "case" | "then" | "do") {
                stack.push(ActiveFn {
                    name: fn_name,
                    entry_depth: brace_depth,
                    last_stmt: None,
                });
                brace_depth += 1;
                continue;
            }
        }

        let skeleton = strip_shell_strings_params_and_comments(raw_line);
        let skel_trim = skeleton.trim();
        if arith_trap_re.is_match(skel_trim) {
            errors.push(format!(
                "{rel_path}:{line_no}: INV-SH-ERREXIT-02 vi phạm - lệnh số học `{skel_trim}` trả mã thoát 1 khi giá trị biểu thức bằng 0 dưới `set -e`; hãy đổi sang `{skel_trim} || true` hoặc `x=$((x + 1))`."
            ));
        }
        let opens = skeleton.chars().filter(|&c| c == '{').count() as i32;
        let closes = skeleton.chars().filter(|&c| c == '}').count() as i32;
        let next_depth = brace_depth + opens - closes;

        while let Some(top) = stack.last() {
            if next_depth <= top.entry_depth {
                let finished = stack.pop().unwrap();
                // Nếu trên cùng dòng đóng `}` có câu lệnh phía trước `; }`, xét phần trước `}`
                let candidate = if trimmed != "}" && trimmed.ends_with('}') {
                    let before_brace = trimmed.trim_end_matches('}').trim().trim_end_matches(';').trim();
                    if !before_brace.is_empty() {
                        Some((line_no, before_brace.to_string()))
                    } else {
                        finished.last_stmt
                    }
                } else {
                    finished.last_stmt
                };
                if let Some((stmt_line, stmt)) = candidate {
                    let s = stmt.trim();
                    let starts_cond = s.starts_with("[ ")
                        || s.starts_with("[[ ")
                        || s.starts_with("(( ")
                        || s.starts_with("test ");
                    if starts_cond && s.contains("&&") && !s.contains("||") {
                        errors.push(format!(
                            "{rel_path}:{stmt_line}: INV-SH-ERREXIT-01 vi phạm trong hàm `{}()` - câu lệnh cuối hàm `{s}` trả mã thoát 1 khi điều kiện sai, làm sập script dưới `set -e`; hãy đổi sang `if ...; then ...; fi` hoặc thêm `return 0`.",
                            finished.name
                        ));
                    }
                }
            } else {
                break;
            }
        }

        brace_depth = next_depth.max(0);
        if let Some(top) = stack.last_mut() {
            if trimmed != "}" {
                top.last_stmt = Some((line_no, skeleton.trim().to_string()));
            }
        }
    }
    errors
}

fn validate_feedback_ledger_on_root(
    root: &Path,
) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    if !fb_path.is_file() {
        return (errors, warnings);
    }
    let (records, malformed) = match crate::error_log::read_feedback_records_pub(&fb_path) {
        Ok(v) => v,
        Err(e) => {
            errors.push(format!(".planning/errors/FEEDBACK.jsonl: {e}"));
            return (errors, warnings);
        }
    };
    if malformed > 0 {
        errors.push(format!(
            ".planning/errors/FEEDBACK.jsonl: chứa {malformed} dòng JSONL không hợp lệ (INV-LEARN-03)"
        ));
    }
    for rec in &records {
        let id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("?");
        let status = rec.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let rk = rec.get("recurrence_key").and_then(|v| v.as_str()).unwrap_or("");
        let is_repeated = rec.get("repeated").and_then(|v| v.as_bool()).unwrap_or(false);

        if status == "open"
            && (rk.starts_with("auto-") || rk.starts_with("escaped-sibling-repair:"))
        {
            warnings.push(format!(
                ".planning/errors/FEEDBACK.jsonl ({id}): bản ghi tự động '{rk}' đang ở trạng thái open chưa được chuẩn hóa/khóa L0-L3 (INV-LEARN-03)"
            ));
        }

        if let Some(msg) = crate::error_log::repeated_control_violation(rec).filter(|_| status != "open") {
            errors.push(format!(".planning/errors/FEEDBACK.jsonl ({id}): {msg} [INV-LEARN-03]"));
        }
        let acc: Vec<String> = rec
            .get("acceptance")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if let Some(p) = crate::error_log::acceptance_missing_path(root, &acc) {
            errors.push(format!(
                ".planning/errors/FEEDBACK.jsonl ({id}, key='{rk}'): tiêu chí nghiệm thu trỏ tới đường dẫn không tồn tại '{p}' [INV-LEARN-03]"
            ));
        }
        let any_layer = rec.get("layer").and_then(|v| v.as_str()).unwrap_or("");
        let any_ct = rec.get("control").and_then(|c| c.get("type")).and_then(|v| v.as_str()).unwrap_or("");
        let any_cref = rec.get("control").and_then(|c| c.get("ref")).and_then(|v| v.as_str()).unwrap_or("");
        if any_layer != "task-local"
            && !any_layer.is_empty()
            && !matches!(any_ct, "" | "none" | "blocked-non-automatable")
            && (status == "done" || !any_cref.trim().is_empty())
        {
            if let Err(err) = crate::error_log::verify_control_ref_with_policy(
                root,
                any_layer,
                any_ct,
                any_cref,
                is_repeated,
            ) {
                errors.push(format!(
                    ".planning/errors/FEEDBACK.jsonl ({id}, key='{rk}'): {err} [INV-LEARN-03]"
                ));
            }
        }
        if status != "done" {
            continue;
        }
        let layer = rec.get("layer").and_then(|v| v.as_str()).unwrap_or("");
        if layer == "task-local" {
            continue;
        }
        if layer.is_empty() {
            errors.push(format!(
                ".planning/errors/FEEDBACK.jsonl ({id}): bản ghi done thiếu trường layer"
            ));
            continue;
        }
        let ct = rec
            .get("control")
            .and_then(|c| c.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if is_repeated {
            let is_prose = layer == "L4"
                || matches!(ct, "skill" | "rule" | "opinion" | "exemplar" | "none" | "");
            if is_prose {
                errors.push(format!(
                    ".planning/errors/FEEDBACK.jsonl ({id}): lỗi lặp (repeated=true, key='{rk}') CẤM đóng ở L4/văn bản (layer={layer}, control.type={ct}) [INV-LEARN-03]"
                ));
                continue;
            }
            let proof_ok = rec
                .get("control")
                .and_then(|c| c.get("effectiveness_proof"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| crate::error_log::proof_is_grounded(root, s, &acc));
            if !proof_ok {
                errors.push(format!(
                    ".planning/errors/FEEDBACK.jsonl ({id}): lỗi lặp (repeated=true, key='{rk}') đóng ở {layer} thiếu control.effectiveness_proof [INV-LEARN-03]"
                ));
            }
        }
    }
    (errors, warnings)
}

/// I9: lệnh `cogain-fast` trong skill/workflow phải nêu verb có trong cli-registry.json; op và cờ phải xuất hiện trong `--help` thật của verb (đã chạy bởi `help_check`). Verb không có trợ giúp (vd `validate-system`, tự gọi lại nên không chạy `--help`) chỉ kiểm tên.
fn cogain_fast_invocation_errors(
    label: &str,
    text: &str,
    verbs: &BTreeSet<String>,
    help: &BTreeMap<String, String>,
) -> Vec<String> {
    static INVOKE_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"cogain-fast(?:\.sh)?[ \t]+([^\n]*)").unwrap());
    static TOKEN_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]*$").unwrap());
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for cap in INVOKE_RE.captures_iter(line) {
            let rest = cap[1].split(['|', ';', '&', '`', '>', ')']).next().unwrap_or("");
            let mut toks = rest
                .split_whitespace()
                .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'' | '\\')));
            let Some(verb) = toks.next().filter(|t| TOKEN_RE.is_match(t)) else {
                continue;
            };
            let loc = format!("{label}:{}", i + 1);
            if !verbs.contains(verb) {
                out.push(format!("{loc}: `cogain-fast {verb}` không có trong cli-registry.json (I9)"));
                continue;
            }
            let Some(verb_help) = help.get(verb) else {
                continue;
            };
            let args: Vec<&str> = toks.collect();
            if let Some(op) = args.first().copied().filter(|t| TOKEN_RE.is_match(t)) {
                let op_re = Regex::new(&format!(
                    r"(?:^|[^A-Za-z0-9-]){}(?:[^A-Za-z0-9-]|$)",
                    regex::escape(op)
                ))
                .unwrap();
                if !op_re.is_match(verb_help) {
                    out.push(format!("{loc}: `cogain-fast {verb} {op}`: op không có trong `--help` (I9)"));
                }
            }
            for flag in args.iter().filter(|t| t.starts_with("--") && t.len() > 2) {
                let name = flag.split('=').next().unwrap_or(flag);
                if !verb_help.contains(name) {
                    out.push(format!("{loc}: `cogain-fast {verb} {name}`: cờ không có trong `--help` (I9)"));
                }
            }
        }
    }
    out
}

/// I9: quét skill/workflow để bắt lệnh `cogain-fast` đã đổi tên hoặc cờ bịa (vd `api-probe get --check-autofilter`).
fn validate_cogain_fast_invocations(ctx: &mut ValidatorCtx) {
    for dir in [".agent/skills", ".agent/workflows"] {
        for p in walk_matching(&ctx.root.join(dir), &|p: &Path| has_ext(p, ".md")) {
            let Ok(txt) = fs::read_to_string(&p) else {
                continue;
            };
            let label = to_posix_rel(&ctx.root, &p);
            let errs = cogain_fast_invocation_errors(&label, &txt, &ctx.cli_verbs, &ctx.cli_help);
            ctx.errors.extend(errs);
        }
    }
}

/// I4: luật nhắc tới tệp/hook không tồn tại là luật chết (vd `dispatch-contract.ts` từng được viện dẫn
/// làm cơ chế cưỡng chế nhưng không có trên đĩa). Tên trần chỉ xét tệp mã/script (`.md` trần thường là
/// tên tài liệu nhắc gián tiếp như `CHANGELOG.md`), so với basename tệp trong repo.
fn stale_rule_file_refs(root: &Path, docs: &[PathBuf], known_basenames: &HashSet<String>) -> Vec<String> {
    static REF_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"`((?:\.?[A-Za-z0-9_-]+/)*[A-Za-z0-9_][A-Za-z0-9_.-]*\.(?:ts|tsx|sh|rs|md|json|cs))`").unwrap()
    });
    let mut out = Vec::new();
    for doc in docs {
        let Ok(raw) = fs::read_to_string(doc) else { continue };
        let body = strip_fenced_blocks(&raw);
        let label = to_posix_rel(root, doc);
        let mut seen = HashSet::new();
        for cap in REF_RE.captures_iter(&body) {
            let r = &cap[1];
            if !seen.insert(r.to_string()) {
                continue;
            }
            let exists = if r.contains('/') {
                root.join(r).exists() || doc.parent().is_some_and(|d| d.join(r).exists())
            } else {
                r.ends_with(".md") || known_basenames.contains(r)
            };
            if !exists {
                out.push(format!("{label}: nhắc tới `{r}` nhưng tệp không tồn tại (luật chết, I4)"));
            }
        }
    }
    out
}

fn validate_no_timing_numbers_near_tool(ctx: &mut ValidatorCtx) {
    let timing = Regex::new(r"(<|≤|<=) ?[0-9]+ ?ms").expect("regex hợp lệ");
    for dir in [".agent/skills", ".agent/rules", ".agent/agents", ".agent/workflows"] {
        for p in walk_matching(&ctx.root.join(dir), &|p: &Path| p.is_file()) {
            let Ok(txt) = fs::read_to_string(&p) else {
                continue;
            };
            for (i, line) in txt.lines().enumerate() {
                if line.contains("cogain-fast") && timing.is_match(line) {
                    let rel = p.strip_prefix(&ctx.root).unwrap_or(&p).display();
                    ctx.errors.push(format!("{rel}:{}: số thời gian viết tay cạnh `cogain-fast` (bỏ con số, chỉ ghi khi đã đo)", i + 1));
                }
            }
        }
    }
}

fn validate_rule_file_references(ctx: &mut ValidatorCtx) {
    let root = ctx.root.clone();
    // Bộ kit (`.agent/`, `AGENTS.md`, `fast-build.sh`) bị `.gitignore`/`.git/info/exclude` bỏ qua nên không dùng luật ignore.
    let known: HashSet<String> = ignore::WalkBuilder::new(&root)
        .standard_filters(false)
        .filter_entry(|e| {
            !matches!(
                e.file_name().to_str(),
                Some(".git" | "node_modules" | "bin" | "obj" | "target" | "dist" | ".cache" | "TestResults")
            )
        })
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| !t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut docs: Vec<PathBuf> = ["AI_RULES.md", "AGENTS.md"].iter().map(|f| root.join(f)).collect();
    for dir in [".agent/rules", ".omp/rules"] {
        docs.extend(walk_matching(&root.join(dir), &|p| has_ext(p, ".md")));
    }
    let errs = stale_rule_file_refs(&root, &docs, &known);
    if ctx.is_standalone_kit {
        ctx.errors.extend(
            errs.into_iter()
                .filter(|e| e.contains("nhắc tới `.agent/") || e.contains("nhắc tới `.omp/")),
        );
    } else {
        ctx.errors.extend(errs);
    }
}

fn validate_feedback_ledger(ctx: &mut ValidatorCtx) {
    if ctx.is_standalone_kit {
        return;
    }
    let (errs, warns) = validate_feedback_ledger_on_root(&ctx.root);
    ctx.errors.extend(errs);
    ctx.warnings.extend(warns);
}

fn validate_shell_errexit_safety(ctx: &mut ValidatorCtx) {
    let mut sh_files = Vec::new();
    let scripts_dir = ctx.root.join(".agent/scripts");
    if scripts_dir.is_dir() {
        sh_files.extend(walk_matching(&scripts_dir, &|p| has_ext(p, ".sh")));
    }
    let harness_dir = ctx.root.join(".agent/harness");
    if harness_dir.is_dir() {
        sh_files.extend(walk_matching(&harness_dir, &|p| has_ext(p, ".sh")));
    }
    for local_runner in ["backend/fast-build.sh", "frontend/fast-check.sh"] {
        let p = ctx.root.join(local_runner);
        if p.is_file() {
            sh_files.push(p);
        }
    }
    for path in sh_files {
        if let Ok(raw) = fs::read_to_string(&path) {
            let rel = ctx.rel(&path);
            for err in find_shell_errexit_tail_traps(&rel, &raw) {
                ctx.errors.push(err);
            }
        }
    }
}

fn validate_upstream_rule_baseline(ctx: &mut ValidatorCtx) {
    if !ctx.root.join(".git").exists() {
        return;
    }
    if let Ok(rep) = crate::intel_engine::inspect_upstream_rule_drift(&ctx.root, None, false) {
        if rep.has_drift() {
            let cur_short = &rep.current_commit[..rep.current_commit.len().min(10)];
            let base_short = rep
                .synced_commit
                .as_deref()
                .map(|s| &s[..s.len().min(10)])
                .unwrap_or("uninitialized");
            ctx.warnings.push(format!(
                "{}: lệch so với `{}` (`{cur_short}` vs `{base_short}`, +{} ~{} -{}). Chạy `cogain-fast check rules --diff` để đồng bộ rồi `--ack`.",
                crate::intel_engine::UPSTREAM_RULE_BASELINE_REL,
                rep.git_ref,
                rep.added.len(),
                rep.modified.len(),
                rep.removed.len()
            ));
        }
    }
}

/// Khóa bất biến pipeline build: không quay lại điều kiện `$(CI)`, daemon TS đã bỏ, và build BE không tắt nodeReuse.
fn validate_build_pipeline_invariants(ctx: &mut ValidatorCtx) {
    let props = ctx.root.join("backend/Directory.Build.props");
    if let Ok(text) = fs::read_to_string(&props) {
        if text.contains("'$(CI)'") {
            ctx.errors.push(
                "backend/Directory.Build.props: điều kiện `$(CI)` làm máy dev rơi vào nhánh CI; dùng `$(GITLAB_CI)`".into(),
            );
        }
    }
    if ctx.root.join(".agent/harness/fastcheck/ts-native-daemon.mjs").exists() {
        ctx.errors
            .push(".agent/harness/fastcheck/ts-native-daemon.mjs: daemon TS đã bị loại bỏ, cần xóa tệp này".into());
    }
    for rel in [".agent/tools/cogain-fast/src/gitlab.rs", ".agent/scripts/ci-parity.sh"] {
        let Ok(text) = fs::read_to_string(ctx.root.join(rel)) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if (line.contains("build-be") || line.contains("fast-build.sh")) && line.contains("/nodeReuse:false") {
                ctx.errors
                    .push(format!("{rel}:{}: lệnh build BE không được kèm /nodeReuse:false", idx + 1));
            }
        }
    }
    // Tương thích OMP/AGY: hook OMP phải nhận đúng động từ mới, không nuốt cảnh báo mềm, header agent không dạy gom tìm kiếm vào `eval`.
    if let Ok(text) = fs::read_to_string(ctx.root.join(".agent/harness/omp/hooks/pre/workflow-context.ts")) {
        if !text.contains("test-be") || !text.contains("(?:check|") {
            ctx.errors.push(
                ".agent/harness/omp/hooks/pre/workflow-context.ts: regex tool_result phải nhận `cogain-fast check` và `test-be`".into(),
            );
        }
        if !text.contains("(?:rg|grep") {
            ctx.errors.push(
                ".agent/harness/omp/hooks/pre/workflow-context.ts: phải chuyển rg/grep/find tới Rust để [KIT-ACCEL] hoạt động".into(),
            );
        }
    }
    if let Ok(text) = fs::read_to_string(ctx.root.join(".agent/harness/omp/hooks/pre/boundary-guard.ts")) {
        if !text.contains("systemMessage") {
            ctx.errors.push(
                ".agent/harness/omp/hooks/pre/boundary-guard.ts: không được vứt `systemMessage` của omp-guard khi warn_only".into(),
            );
        }
    }
    for dir in [".agent/harness/omp/agents", ".agent/harness/agy/agents"] {
        let Ok(rd) = fs::read_dir(ctx.root.join(dir)) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&p) {
                if text.contains("gom trong một `eval`") {
                    ctx.errors.push(format!(
                        "{}: header không được khuyến khích gom đọc/tìm vào `eval` (dùng rg gộp hoặc read song song)",
                        p.display()
                    ));
                }
            }
        }
    }
}

fn validate_repo_internal(
    root: &Path,
    write_catalog: bool,
) -> (usize, usize, Vec<String>, Vec<String>, usize, usize, usize, usize, usize) {
    let mut ctx = ValidatorCtx::new(root);

    validate_skills_and_quarantine(&mut ctx);
    validate_agents_and_workflows(&mut ctx);
    validate_evals_and_rules(&mut ctx);
    validate_rule_file_references(&mut ctx);
    validate_no_timing_numbers_near_tool(&mut ctx);
    validate_harness_links(&mut ctx);
    validate_agent_registry(&mut ctx);
    validate_task_manifest_schema(&mut ctx);
    validate_context_budget(&mut ctx);
    validate_metrics_schema(&mut ctx);
    validate_context_policy(&mut ctx);
    let governance = validate_skill_governance(&mut ctx);

    validate_guard_fixtures_and_allowlist(&mut ctx);
    validate_doc_hygiene_and_exemplars(&mut ctx);
    validate_lsp_circuit_and_slnf(&mut ctx);
    validate_multi_harness_agent_configs(&mut ctx);
    validate_omp_tool_sets(&mut ctx);
    validate_autonomous_continuation_gate(&mut ctx);
    validate_ui_evidence_fixtures(&mut ctx);
    validate_ui_ux_engine(&mut ctx);
    validate_ui_ux_invariant_sync(&mut ctx);
    validate_skill_hygiene_syntax_cli_registry_and_harness_drift(&mut ctx);
    validate_cogain_fast_invocations(&mut ctx);
    validate_codemod_fixtures(&mut ctx);
    validate_cli_security_gates(&mut ctx);
    validate_ast_ratchets_and_agy_tools(&mut ctx);
    validate_no_unbounded_loop_and_timeout_regressions(&mut ctx);
    validate_shell_errexit_safety(&mut ctx);
    validate_feedback_ledger(&mut ctx);
    validate_upstream_rule_baseline(&mut ctx);
    validate_build_pipeline_invariants(&mut ctx);
    validate_security_and_agent_names(&mut ctx);

    if write_catalog {
        if let Err(e) = write_catalog_file(&ctx.root, &ctx.skills, governance.as_ref()) {
            ctx.errors.push(format!(".agent/SKILLS.md: write failed ({e})"));
        }
    }

    let skill_count = ctx.skills.len();
    let quarantine_count = ctx.quarantined_skills.len();
    let agent_count = walk_matching(&ctx.agent_root, &|p| has_ext(p, ".md")).len();
    let workflow_count = walk_matching(&ctx.workflow_root, &|p| {
        has_ext(p, ".md") && p.file_name().and_then(|n| n.to_str()) != Some("README.md")
    })
    .len();
    let covered_count = ctx.covered_skills.len();

    (
        ctx.errors.len(),
        ctx.warnings.len(),
        ctx.errors,
        ctx.warnings,
        skill_count,
        quarantine_count,
        agent_count,
        workflow_count,
        covered_count,
    )
}

pub fn validate_repo(
    root: &Path,
    write_catalog: bool,
    _show_warnings: bool,
) -> (usize, usize, Vec<String>, Vec<String>) {
    let (err_cnt, warn_cnt, errors, warnings, _, _, _, _, _) =
        validate_repo_internal(root, write_catalog);
    (err_cnt, warn_cnt, errors, warnings)
}

fn print_help() {
    println!(
        "cogain-fast validate-system - Kiểm định toàn bộ hệ thống agent Cogain (skills, agents, workflows, contracts, guard, lifecycle, UI evidence, UI-UX AST, codemod, CLI gates)

Cách dùng:
  cogain-fast validate-system [--root <dir>] [--write-catalog] [--show-warnings] [--json]

Options:
  --root <dir>      Thư mục gốc repository (mặc định: git toplevel hoặc cwd)
  --write-catalog   Cập nhật .agent/SKILLS.md từ metadata frontmatter của skills
  --show-warnings   In chi tiết các cảnh báo (WARN ...)
  --json            Xuất đúng 1 JSON document ra stdout
  -h, --help        Hiển thị trợ giúp và thoát 0"
    );
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut write_catalog = false;
    let mut show_warnings = false;
    let mut want_json = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                if i + 1 >= args.len() {
                    eprintln!("✖ Thiếu giá trị cho --root");
                    return EXIT_INVALID_ARGS;
                }
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--write-catalog" => write_catalog = true,
            "--show-warnings" => show_warnings = true,
            "--json" => want_json = true,
            other => {
                eprintln!("✖ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "invalid_args",
                        "error": msg
                    }))
                    .unwrap_or_default()
                );
            } else {
                eprintln!("✖ {msg}");
            }
            return code;
        }
    };

    let (
        err_cnt,
        warn_cnt,
        errors,
        warnings,
        skill_count,
        quarantine_count,
        agent_count,
        workflow_count,
        covered_count,
    ) = validate_repo_internal(&root, write_catalog);

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "status": if err_cnt == 0 { "ok" } else { "failed" },
                "root": root.to_string_lossy(),
                "write_catalog": write_catalog,
                "stats": {
                    "active_skills": skill_count,
                    "quarantined_skills": quarantine_count,
                    "agents": agent_count,
                    "workflows": workflow_count,
                    "eval_covered_skills": covered_count
                },
                "error_count": err_cnt,
                "warning_count": warn_cnt,
                "errors": errors,
                "warnings": warnings
            }))
            .unwrap_or_default()
        );
    } else {
        if show_warnings {
            for w in &warnings {
                eprintln!("WARN {w}");
            }
        }
        for e in &errors {
            eprintln!("ERROR {e}");
        }
        println!(
            "Validated {skill_count} active skills, {quarantine_count} quarantined skills, {agent_count} agents, {workflow_count} workflows, and {covered_count} eval-covered skills."
        );
        println!("{err_cnt} error(s), {warn_cnt} warning(s).");
    }

    if err_cnt == 0 {
        EXIT_OK
    } else {
        EXIT_FAIL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// I9: lệnh `cogain-fast` trong skill/workflow phải nêu verb có trong registry và op/cờ có trong trợ giúp thật; lệnh đã xóa hoặc cờ bịa phải bị bắt.
    #[test]
    fn cogain_fast_invocations_flag_only_unknown_verbs_ops_and_flags() {
        let verbs: BTreeSet<String> = ["api-probe", "gitlab-mr", "run"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut help = BTreeMap::new();
        help.insert(
            "api-probe".to_string(),
            "cogain-fast api-probe --url <http://127.0.0.1:PORT/...> [--json]".to_string(),
        );
        help.insert(
            "gitlab-mr".to_string(),
            "Lệnh: merge, draft-description\n  --target <branch>  --iid <IID>".to_string(),
        );
        let text = "cogain-fast api-probe get --url http://127.0.0.1:5000/x --check-autofilter --json\n\
            cogain-fast gitlab-mr draft-description --target develop --markdown\n\
            cogain-fast gitlab-mr merge --iid 12 --watch\n\
            cogain-fast gitlab-mr unknown-op\n\
            cogain-fast nope-verb --x\n\
            Chạy `cogain-fast run sql-dev` rồi `cogain-fast run probe --url http://127.0.0.1:1/`.\n";
        let errs = cogain_fast_invocation_errors("doc.md", text, &verbs, &help);
        let has = |needle: &str| errs.iter().any(|e| e.contains(needle));
        assert!(has("api-probe get"), "{errs:?}");
        assert!(has("--check-autofilter"), "{errs:?}");
        assert!(has("--markdown"), "{errs:?}");
        assert!(has("--watch"), "{errs:?}");
        assert!(has("unknown-op"), "{errs:?}");
        assert!(has("nope-verb"), "{errs:?}");
        assert!(!has("--json"), "{errs:?}");
        assert!(!has("--iid"), "{errs:?}");
        assert!(!has("--target"), "{errs:?}");
        assert!(!has("sql-dev"), "{errs:?}");
        assert!(!has("run probe"), "{errs:?}");
    }

    /// I4: luật nhắc tệp không tồn tại (vd hook `dispatch-contract.ts` đã xóa) phải bị phát hiện; code fence và path tương đối theo doc không tính.
    #[test]
    fn stale_rule_file_refs_flags_only_missing_files() {
        let guard = TempDirGuard::new("cogain-val-stale-ref-").unwrap();
        let root = guard.path();
        fs::create_dir_all(root.join(".agent/rules/references")).unwrap();
        fs::write(root.join(".agent/rules/references/backend.md"), "x").unwrap();
        let doc = root.join(".agent/rules/routing.md");
        fs::write(
            &doc,
            "Hook `dispatch-contract.ts` chặn, không sửa `CHANGELOG.md`.\nGate `workflow-context.ts`, xem `references/backend.md`, `.agent/rules/references/backend.md` và `docs/missing.md`.\n```\n`fenced-only.ts`\n```\n",
        )
        .unwrap();
        let known: HashSet<String> = ["workflow-context.ts".to_string()].into_iter().collect();
        let stale = stale_rule_file_refs(root, &[doc], &known);
        assert_eq!(stale.len(), 2, "{stale:?}");
        assert!(stale.iter().any(|s| s.contains("dispatch-contract.ts")), "{stale:?}");
        assert!(stale.iter().any(|s| s.contains("docs/missing.md")), "{stale:?}");
    }

    /// FB-20261219-11: câu luật chép lại ở tệp thứ 2 phải làm tăng số trùng; frontmatter, code fence, câu ngắn và tệp loại trừ không tính.
    #[test]
    fn duplicate_rule_lines_counts_only_cross_file_prose() {
        let guard = TempDirGuard::new("cogain-val-dup-").unwrap();
        let root = guard.path();
        fs::create_dir_all(root.join(".agent/agents")).unwrap();
        let rule = "Không gom rg/grep/find vào eval; dùng rg gộp hoặc read/grep song song.";
        fs::write(root.join("AI_RULES.md"), format!("# Kernel\n- {rule}\n- Câu ngắn trùng.\n")).unwrap();
        fs::write(
            root.join(".agent/agents/a.md"),
            format!("---\ndescription: {rule}\n---\n1.   {}\n- Câu ngắn trùng.\n```\n{rule}\n```\n", rule.to_uppercase()),
        )
        .unwrap();
        fs::write(root.join(".agent/agents/gen.md"), format!("- {rule}\n")).unwrap();
        let srcs = vec!["AI_RULES.md".to_string(), ".agent/agents".to_string()];
        let excl = vec![".agent/agents/gen.md".to_string()];
        let dups = duplicate_rule_lines(root, &srcs, &excl);
        assert_eq!(dups.len(), 1, "{dups:?}");
        assert_eq!(dups.values().next().unwrap().len(), 2, "{dups:?}");
        let budget = serde_json::json!({"duplicate_rule_lines": {"sources": srcs, "exclude": excl, "max": 0}});
        let (mut errs, mut warns) = (Vec::new(), Vec::new());
        check_duplicate_rule_lines(root, &budget, &mut errs, &mut warns);
        assert!(errs.len() == 1 && errs[0].contains("1 câu luật trùng"), "{errs:?}");
        fs::write(root.join(".agent/agents/a.md"), "- Luật riêng của role, đủ dài để được tính là một câu luật.\n").unwrap();
        let (mut errs, mut warns) = (Vec::new(), Vec::new());
        check_duplicate_rule_lines(root, &serde_json::json!({"duplicate_rule_lines": {"sources": ["AI_RULES.md", ".agent/agents"], "exclude": [".agent/agents/gen.md"], "max": 3}}), &mut errs, &mut warns);
        assert!(errs.is_empty() && warns[0].contains("xuống 0"), "{errs:?} {warns:?}");
    }

    fn setup_wiring_repo(tag: &str) -> TempDirGuard {
        let guard = TempDirGuard::new(&format!("cogain-val-{tag}-")).unwrap();
        let root = guard.path();
        fs::create_dir_all(root.join(".agent/harness/omp/rules")).unwrap();
        fs::create_dir_all(root.join(".agent/harness/omp/agents")).unwrap();
        fs::write(root.join("AI_RULES.md"), "# AI_RULES\nRule body.\n").unwrap();
        fs::write(root.join(".agent/harness/omp/agents/backend-specialist.md"), "---\nname: backend-specialist\n---\n").unwrap();
        fs::write(root.join(".agent/harness/omp/agents/reviewer.md"), "---\nname: reviewer\n---\n").unwrap();
        guard
    }

    /// INV-AI-01: probe thực tế 19/12 - researcher nạp "Cogain Reasoning Kernel" 2 lần qua CLAUDE.md; tắt CLAUDE.md giảm prompt 40449 -> 31498 ký tự.
    #[test]
    fn core_rule_wiring_rejects_claude_md_leaking_ai_rules_into_subagents() {
        let g = setup_wiring_repo("claude-leak");
        let root = g.path();
        fs::create_dir_all(root.join(".omp")).unwrap();
        fs::write(root.join("CLAUDE.md"), "@AI_RULES.md\n").unwrap();
        fs::write(root.join(".omp/config.yml"), "textVerbosity: low\n").unwrap();
        let leak = |ctx: &ValidatorCtx| ctx.errors.iter().any(|e| e.contains("context-file:project:CLAUDE.md"));
        let mut bad = ValidatorCtx::new(root);
        validate_core_rule_wiring(&mut bad);
        assert!(leak(&bad), "{:?}", bad.errors);
        fs::write(root.join(".omp/config.yml"), "disabledExtensions:\n  - context-file:project:CLAUDE.md\n").unwrap();
        let mut ok = ValidatorCtx::new(root);
        validate_core_rule_wiring(&mut ok);
        assert!(!leak(&ok), "{:?}", ok.errors);
    }

    #[test]
    fn core_rule_wiring_catches_missing_file_main_bypass_drift_and_skill_root_decoupling() {
        // INV-01 + INV-03: thiếu subagent-core-rules.md phải fail kể cả khi skill_root không tồn tại
        let g1 = setup_wiring_repo("missing");
        let mut ctx1 = ValidatorCtx::new(g1.path());
        validate_harness_links(&mut ctx1);
        assert!(
            ctx1.errors.iter().any(|e| e.contains("subagent-core-rules.md")),
            "missing subagent-core-rules.md must fail even when .agent/skills is missing: {:?}",
            ctx1.errors
        );

        // INV-02: agents: [main, backend-specialist, reviewer] không được lọt
        let g2 = setup_wiring_repo("main-in-list");
        fs::write(
            g2.path().join(".agent/harness/omp/rules/subagent-core-rules.md"),
            "---\ndescription: test\nalwaysApply: true\nagents: [main, backend-specialist, reviewer]\n---\n\n# AI_RULES\nRule body.\n",
        )
        .unwrap();
        let mut ctx2 = ValidatorCtx::new(g2.path());
        validate_core_rule_wiring(&mut ctx2);
        assert!(
            ctx2.errors.iter().any(|e| e.contains("cấm chứa `main`")),
            "agents: [main, ...] must be rejected: {:?}",
            ctx2.errors
        );

        // INV-02: comment chứa `agents:` nhưng thiếu field thật phải fail
        let g3 = setup_wiring_repo("comment-bypass");
        fs::write(
            g3.path().join(".agent/harness/omp/rules/subagent-core-rules.md"),
            "---\ndescription: test\n# agents: [backend-specialist, reviewer]\nalwaysApply: true\n---\n\n# AI_RULES\nRule body.\n",
        )
        .unwrap();
        let mut ctx3 = ValidatorCtx::new(g3.path());
        validate_core_rule_wiring(&mut ctx3);
        assert!(
            ctx3.errors.iter().any(|e| e.contains("thiếu danh sách `agents:`")),
            "commented agents: must be rejected: {:?}",
            ctx3.errors
        );

        // Bỏ sót subagent đang có trong .agent/harness/omp/agents/ phải fail
        let g4 = setup_wiring_repo("missing-agent");
        fs::write(
            g4.path().join(".agent/harness/omp/rules/subagent-core-rules.md"),
            "---\ndescription: test\nalwaysApply: true\nagents: [backend-specialist]\n---\n\n# AI_RULES\nRule body.\n",
        )
        .unwrap();
        let mut ctx4 = ValidatorCtx::new(g4.path());
        validate_core_rule_wiring(&mut ctx4);
        assert!(
            ctx4.errors.iter().any(|e| e.contains("bỏ sót subagent OMP [reviewer]")),
            "missing subagent coverage must fail: {:?}",
            ctx4.errors
        );

        // Nội dung lệch AI_RULES.md phải fail
        let g5 = setup_wiring_repo("body-drift");
        fs::write(
            g5.path().join(".agent/harness/omp/rules/subagent-core-rules.md"),
            "---\ndescription: test\nalwaysApply: true\nagents: [backend-specialist, reviewer]\n---\n\n# STALE BODY\n",
        )
        .unwrap();
        let mut ctx5 = ValidatorCtx::new(g5.path());
        validate_core_rule_wiring(&mut ctx5);
        assert!(
            ctx5.errors.iter().any(|e| e.contains("nội dung lệch AI_RULES.md")),
            "drifted body must fail: {:?}",
            ctx5.errors
        );

        // Trạng thái chuẩn phải pass 0 lỗi
        let g6 = setup_wiring_repo("valid");
        fs::write(
            g6.path().join(".agent/harness/omp/rules/subagent-core-rules.md"),
            "---\ndescription: test\nalwaysApply: true\nagents: [backend-specialist, reviewer]\n---\n\n# AI_RULES\nRule body.\n",
        )
        .unwrap();
        let mut ctx6 = ValidatorCtx::new(g6.path());
        validate_core_rule_wiring(&mut ctx6);
        assert!(ctx6.errors.is_empty(), "valid wiring must pass: {:?}", ctx6.errors);
    }

    #[test]
    fn ui_ux_invariant_sync_catches_md_drift_and_dangling_mechanism() {
        let g = TempDirGuard::new("cogain-val-uiux-sync-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::create_dir_all(root.join(crate::ui_ux::MD_DIR)).unwrap();
        fs::create_dir_all(root.join(".agent/tools/cogain-fast/src")).unwrap();
        fs::write(root.join(".agent/tools/cogain-fast/src/ui_audit.rs"), "\"raw-html-control\"").unwrap();
        let md = root.join(crate::ui_ux::MD_DIR).join("components.md");
        let contract = root.join(crate::ui_ux::CONTRACT);

        // RED: md có UX-TBL-06 mà contract không có; contract có UX-TBL-05 với cơ chế không tồn tại.
        fs::write(&md, "UX-TBL-04 và UX-TBL-06").unwrap();
        fs::write(
            &contract,
            r#"{"invariants":[
                {"id":"UX-TBL-04","status":"has","check":"ui-audit:raw-html-control"},
                {"id":"UX-TBL-05","status":"has","check":"ui-audit:khong-ton-tai"}]}"#,
        )
        .unwrap();
        let mut red = ValidatorCtx::new(root);
        validate_ui_ux_invariant_sync(&mut red);
        assert!(red.errors.iter().any(|e| e.contains("UX-TBL-06") && e.contains("UX-TBL-05")), "{:?}", red.errors);
        assert!(red.errors.iter().any(|e| e.contains("khong-ton-tai")), "{:?}", red.errors);

        // GREEN: md và contract khớp, cơ chế có thật.
        fs::write(&md, "UX-TBL-04").unwrap();
        fs::write(
            &contract,
            r#"{"invariants":[{"id":"UX-TBL-04","status":"has","check":"ui-audit:raw-html-control"}]}"#,
        )
        .unwrap();
        let mut green = ValidatorCtx::new(root);
        validate_ui_ux_invariant_sync(&mut green);
        assert!(green.errors.is_empty(), "{:?}", green.errors);
    }

    #[test]
    fn unbounded_loop_and_swarm_default_ratchet_catches_red_and_passes_green() {
        let g = TempDirGuard::new("cogain-val-100x-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".agent/skills/research/references")).unwrap();
        fs::create_dir_all(root.join(".agent/workflows")).unwrap();
        fs::create_dir_all(root.join(".agent/agents")).unwrap();

        // RED: tái chèn `action: "add"`, `KHÔNG áp trần` và thiếu trần `<= 4`
        fs::write(
            root.join(".agent/skills/research/references/deep.md"),
            "Dùng swarm action: \"add\" và KHÔNG áp trần; CẤM trả lời ngay sau Pha 1.\n",
        )
        .unwrap();
        fs::write(root.join(".agent/workflows/README.md"), "trên AGY gọi qua swarm add\n").unwrap();
        fs::write(root.join(".agent/agents/researcher.md"), "Đọc tự do.\n").unwrap();

        let mut red_ctx = ValidatorCtx::new(root);
        validate_no_unbounded_loop_and_timeout_regressions(&mut red_ctx);
        assert!(
            red_ctx.errors.len() == 4,
            "RED state must catch all 4 legacy unbounded/swarm patterns, got: {:?}",
            red_ctx.errors
        );

        // GREEN: chuẩn Single-Wave có trần `<= 4` lượt và `cogain-lsp symbols`
        fs::write(
            root.join(".agent/skills/research/references/deep.md"),
            "Chạy `cogain-lsp symbols <Query>`, chia Disjoint Shards qua `invoke_subagent` với trần `<= 4` lượt tool.\n",
        )
        .unwrap();
        fs::write(root.join(".agent/workflows/README.md"), "điều phối qua invoke_subagent\n").unwrap();
        fs::write(
            root.join(".agent/agents/researcher.md"),
            "Bám assigned_files trong `<= 4` lượt tool; độc lập thì gọi `cogain-lsp symbols`.\n",
        )
        .unwrap();

        let mut green_ctx = ValidatorCtx::new(root);
        validate_no_unbounded_loop_and_timeout_regressions(&mut green_ctx);
        assert!(
            green_ctx.errors.is_empty(),
            "GREEN state must pass with 0 errors, got: {:?}",
            green_ctx.errors
        );
    }

    #[test]
    fn inv01_catches_array_registry_missing_write_tool_and_inv100x05_catches_exemplar_false_positive() {
        let g = TempDirGuard::new("cogain-val-inv01-05-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::create_dir_all(root.join(".agent/harness/agy/agents")).unwrap();
        fs::create_dir_all(root.join("frontend/shared/hooks")).unwrap();

        // Populate 20 valid baseline rules + 1 broken rule that falsely flags a shared exemplar
        let mut rules = Vec::new();
        for idx in 0..19 {
            rules.push(json!({
                "id": format!("R-BASE-{idx:02}"),
                "source_ref": "ERRORS.md#BASE",
                "layer": "L2",
                "lang": "ts",
                "path_contains": ["frontend/"],
                "exclude_contains": [],
                "forbidden_pattern": "FORBIDDEN_TOKEN_XYZ",
                "message": "sample",
                "red_snippet": "const x = FORBIDDEN_TOKEN_XYZ;",
                "green_snippet": "const x = 1;"
            }));
        }
        rules.push(json!({
            "id": "R-BOGUS-SHARED-FP",
            "source_ref": "ERRORS.md#E15",
            "layer": "L2",
            "lang": "ts",
            "path_contains": ["frontend/"],
            "exclude_contains": [],
            "required_when_pattern": "export\\s+function\\s+useSharedSample",
            "required_pattern": "NON_EXISTENT_FIELD_NAME",
            "message": "bogus rule",
            "red_snippet": "export function useSharedSample() {}",
            "green_snippet": "export function useSharedSample() { const NON_EXISTENT_FIELD_NAME = 1; }"
        }));
        fs::write(
            root.join(".agent/contracts/ast-ratchets.json"),
            serde_json::to_string_pretty(&json!({ "schema_version": 1, "rules": rules })).unwrap(),
        )
        .unwrap();

        // JSON Array `agents: [...]` matching real agent-registry.json schema!
        fs::write(
            root.join(".agent/contracts/agent-registry.json"),
            serde_json::to_string_pretty(&json!({
                "agents": [
                    { "name": "backend-specialist", "write_paths": ["backend/src/**"] }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        // RED: backend-specialist missing `edit_file` and `write_file`
        fs::write(
            root.join(".agent/harness/agy/agents/backend-specialist.md"),
            "---\nname: backend-specialist\nsubagent: true\ntools: [read_file, run_command]\n---\n",
        )
        .unwrap();
        fs::write(
            root.join("frontend/shared/hooks/use-shared-sample.ts"),
            "export function useSharedSample() { return 42; }\n",
        )
        .unwrap();
        fs::write(
            root.join(".agent/contracts/archetype-exemplars.json"),
            serde_json::to_string_pretty(&json!({
                "archetypes": {
                    "sample": {
                        "frontend_exemplars": ["frontend/shared/hooks/use-shared-sample.ts"]
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut red_ctx = ValidatorCtx::new(root);
        validate_ast_ratchets_and_agy_tools(&mut red_ctx);
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("INV-01 vi phạm")),
            "INV-01 must catch missing edit_file on JSON array agents registry: {:?}",
            red_ctx.errors
        );
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("INV-100X-05 vi phạm")),
            "INV-100X-05 must catch false positive on shared platform exemplar: {:?}",
            red_ctx.errors
        );
    }

    #[test]
    fn inv01_forbids_run_command_and_requires_delegation_tools_for_agy_architect() {
        let g = TempDirGuard::new("cogain-val-inv01-architect-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::create_dir_all(root.join(".agent/harness/agy/agents")).unwrap();
        fs::write(
            root.join(".agent/contracts/agent-registry.json"),
            serde_json::to_string_pretty(&json!({
                "agents": [
                    { "name": "architect", "write_paths": [".planning/design/**"] }
                ]
            }))
            .unwrap(),
        )
        .unwrap();

        // RED: architect still declares run_command and lacks invoke_subagent/send_message
        fs::write(
            root.join(".agent/harness/agy/agents/architect.md"),
            "---\nname: architect\nsubagent: true\ntools: [read_file, write_file, edit_file, run_command, manage_task]\n---\n",
        )
        .unwrap();
        let mut red_ctx = ValidatorCtx::new(root);
        validate_ast_ratchets_and_agy_tools(&mut red_ctx);
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("không được khai báo 'run_command'")),
            "INV-01 must reject run_command on architect: {:?}",
            red_ctx.errors
        );
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("thiếu tool 'invoke_subagent'")),
            "INV-01 must require invoke_subagent on architect: {:?}",
            red_ctx.errors
        );
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("thiếu tool 'send_message'")),
            "INV-01 must require send_message on architect: {:?}",
            red_ctx.errors
        );

        // GREEN: architect has invoke_subagent + send_message, no run_command in frontmatter (prose mention allowed)
        fs::write(
            root.join(".agent/harness/agy/agents/architect.md"),
            "---\nname: architect\nsubagent: true\ntools: [read_file, write_file, edit_file, invoke_subagent, send_message, search_web]\n---\n\nKhông dùng `run_command`.\n",
        )
        .unwrap();
        let mut green_ctx = ValidatorCtx::new(root);
        validate_ast_ratchets_and_agy_tools(&mut green_ctx);
        assert!(
            !green_ctx.errors.iter().any(|e| e.contains("INV-01")),
            "INV-01 must pass clean architect header: {:?}",
            green_ctx.errors
        );
    }

    #[test]
    fn omp_tool_sets_registry_is_single_source_and_architect_is_boss_only() {
        let g = TempDirGuard::new("cogain-val-omp-tools-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::create_dir_all(root.join(".agent/harness/omp/agents")).unwrap();
        let header = root.join(".agent/harness/omp/agents/architect.md");
        let registry = root.join(".agent/contracts/agent-registry.json");

        // RED: architect được cấp bash và header tự khai báo tools:
        fs::write(&header, "---\nname: architect\ntools: [read]\nspawns: researcher\n---\n").unwrap();
        fs::write(
            &registry,
            serde_json::to_string_pretty(&json!({
                "agents": [{ "name": "architect", "omp_tools": ["read", "write", "edit", "task", "wait", "bash"] }]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut red_ctx = ValidatorCtx::new(root);
        validate_omp_tool_sets(&mut red_ctx);
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("INV-OMP-ARCH-01")),
            "INV-OMP-TOOLS must reject bash on architect: {:?}",
            red_ctx.errors
        );
        assert!(
            red_ctx.errors.iter().any(|e| e.contains("khai báo tools:")),
            "INV-OMP-TOOLS must reject tools: in OMP header: {:?}",
            red_ctx.errors
        );

        // GREEN: header không có tools:, registry đúng tập điều phối
        fs::write(&header, "---\nname: architect\nspawns: researcher\n---\n").unwrap();
        fs::write(
            &registry,
            serde_json::to_string_pretty(&json!({
                "agents": [{ "name": "architect", "omp_tools": ["read", "write", "edit", "task", "wait"] }]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut green_ctx = ValidatorCtx::new(root);
        validate_omp_tool_sets(&mut green_ctx);
        assert!(
            green_ctx.errors.is_empty(),
            "INV-OMP-TOOLS must pass clean architect: {:?}",
            green_ctx.errors
        );
    }

    #[test]
    fn shell_errexit_tail_trap_catches_remove_active_pid_bug_and_passes_fixed() {
        // Bất biến INV-SH-ERREXIT-01: Khóa cứng lỗi `[ ${#next[@]} -gt 0 ] && ...` ở dòng cuối hàm dưới `set -euo pipefail`
        // (gây sập `frontend/fast-check.sh` ở nhánh song song `APPS_TO_CHECK > 1` dù tsgo & vite đều PASS).
        let broken_sh = r#"#!/usr/bin/env bash
set -euo pipefail

remove_active_pid() {
    local target="$1"
    local next=() p
    for p in "${ACTIVE_CHILD_PIDS[@]:-}"; do
        [ -n "$p" ] && [ "$p" != "$target" ] && next+=("$p")
    done
    ACTIVE_CHILD_PIDS=()
    [ ${#next[@]} -gt 0 ] && ACTIVE_CHILD_PIDS=("${next[@]}")
}
"#;
        let errs = find_shell_errexit_tail_traps("frontend/fast-check.sh", broken_sh);
        assert_eq!(errs.len(), 1, "RED: broken remove_active_pid must be caught: {errs:?}");
        assert!(errs[0].contains("INV-SH-ERREXIT-01"));
        assert!(errs[0].contains("remove_active_pid()"));

        let fixed_sh = r#"#!/usr/bin/env bash
set -euo pipefail

remove_active_pid() {
    local target="$1"
    local next=() p
    for p in "${ACTIVE_CHILD_PIDS[@]:-}"; do
        if [ -n "$p" ] && [ "$p" != "$target" ]; then
            next+=("$p")
        fi
    done
    ACTIVE_CHILD_PIDS=()
    if [ ${#next[@]} -gt 0 ]; then
        ACTIVE_CHILD_PIDS=("${next[@]}")
    fi
    return 0
}
"#;
        let fixed_errs = find_shell_errexit_tail_traps("frontend/fast-check.sh", fixed_sh);
        assert!(fixed_errs.is_empty(), "GREEN: fixed function must pass with 0 errors: {fixed_errs:?}");
    }

    #[test]
    fn inv_sh_errexit_02_catches_bare_arithmetic_increment() {
        let bad_sh = r#"#!/usr/bin/env bash
set -euo pipefail
count=0
(( count++ ))
"#;
        let errs = find_shell_errexit_tail_traps(".agent/scripts/demo.sh", bad_sh);
        assert_eq!(errs.len(), 1, "RED: bare (( count++ )) must fail under set -e: {errs:?}");
        assert!(errs[0].contains("INV-SH-ERREXIT-02"));

        let good_sh = r#"#!/usr/bin/env bash
set -euo pipefail
count=0
(( count++ )) || true
count=$((count + 1))
for (( i=0; i<3; i++ )); do
    echo "$i"
done
"#;
        let g_errs = find_shell_errexit_tail_traps(".agent/scripts/demo.sh", good_sh);
        assert!(g_errs.is_empty(), "GREEN: guarded increment and for-loop must pass: {g_errs:?}");
    }

    #[test]
    fn inv_learn_03_validate_feedback_ledger_catches_missing_symbol_and_l4_repeated() {
        let g = TempDirGuard::new("cogain-val-fb-ledger-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".planning/errors")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/guard_impl.rs"), "pub fn real_invariant_guard() {}\n").unwrap();
        fs::write(root.join("NOTES.md"), "# Prose\n").unwrap();

        let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");

        // RED 1: control.ref points to existing file but NON-EXISTENT `#symbol` + RED 2: repeated=true closed at L4
        let bad_sym = json!({
            "v": 1,
            "id": "FB-20261215-01",
            "at": "2026-12-15T01:00:00Z",
            "source": "user-correction",
            "escaped": true,
            "repeated": true,
            "recurrence_key": "rk-missing-symbol",
            "status": "done",
            "layer": "L2",
            "control": {
                "type": "property-test",
                "ref": "src/guard_impl.rs#deleted_or_fake_function",
                "effectiveness_proof": "src/guard_impl.rs chạy validate-system bắt đỏ ngay khi xóa hàm này"
            }
        });
        let bad_l4 = json!({
            "v": 1,
            "id": "FB-20261215-02",
            "at": "2026-12-15T02:00:00Z",
            "source": "user-correction",
            "escaped": true,
            "repeated": true,
            "recurrence_key": "rk-prose-close",
            "status": "done",
            "layer": "L4",
            "control": {
                "type": "rule",
                "ref": "NOTES.md",
                "effectiveness_proof": "Chỉ ghi văn bản"
            }
        });
        let open_auto = json!({
            "v": 1,
            "id": "FB-20261215-03",
            "at": "2026-12-15T03:00:00Z",
            "source": "user-correction",
            "escaped": true,
            "repeated": true,
            "recurrence_key": "auto-orphan-draft",
            "status": "open",
            "layer": null,
            "control": null
        });
        fs::write(
            &fb_path,
            format!("{bad_sym}\n{bad_l4}\n{open_auto}\n"),
        )
        .unwrap();

        let (errs, warns) = validate_feedback_ledger_on_root(root);
        assert_eq!(errs.len(), 2, "RED: fake #symbol and L4 repeated close must both fail: {errs:?}");
        assert!(errs.iter().any(|e| e.contains("deleted_or_fake_function")));
        assert!(errs.iter().any(|e| e.contains("CẤM đóng ở L4")));
        assert_eq!(warns.len(), 1, "Orphaned open auto-* draft must emit warning: {warns:?}");

        // GREEN: real #symbol + L2 + effectiveness_proof
        let good = json!({
            "v": 1,
            "id": "FB-20261215-01",
            "at": "2026-12-15T01:00:00Z",
            "source": "user-correction",
            "escaped": true,
            "repeated": true,
            "recurrence_key": "rk-verified-symbol",
            "status": "done",
            "layer": "L2",
            "control": {
                "type": "property-test",
                "ref": "src/guard_impl.rs#real_invariant_guard",
                "effectiveness_proof": "src/guard_impl.rs fail ngay khi lỗi cũ quay lại"
            }
        });
        fs::write(&fb_path, format!("{good}\n")).unwrap();
        let (g_errs, g_warns) = validate_feedback_ledger_on_root(root);
        assert!(g_errs.is_empty(), "GREEN must have 0 errors: {g_errs:?}");
        assert!(g_warns.is_empty(), "GREEN must have 0 warnings: {g_warns:?}");
    }

    #[test]
    fn inv_learn_03_ledger_gates_reject_missing_ref_wontfix_without_control_and_prose_proof() {
        let g = TempDirGuard::new("cogain-val-fb-gates-").unwrap();
        let root = g.path();
        fs::create_dir_all(root.join(".planning/errors")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/guard_impl.rs"), "pub fn real_invariant_guard() {}\n").unwrap();
        let missing_file = json!({
            "v": 1, "id": "FB-GATE-01", "at": "2026-12-15T01:00:00Z", "source": "user-correction",
            "escaped": true, "repeated": false, "recurrence_key": "rk-gate-ref-file", "status": "done", "layer": "L2",
            "control": {"type": "property-test", "ref": "src/gone.rs#any_fn", "effectiveness_proof": "src/guard_impl.rs fail ngay khi lỗi cũ quay lại"}
        });
        let wontfix_none = json!({
            "v": 1, "id": "FB-GATE-02", "at": "2026-12-15T02:00:00Z", "source": "user-correction",
            "escaped": true, "repeated": true, "recurrence_key": "rk-gate-wontfix-none", "status": "wontfix", "layer": "L2",
            "control": {"type": "none", "ref": ""}
        });
        let prose_proof = json!({
            "v": 1, "id": "FB-GATE-03", "at": "2026-12-15T03:00:00Z", "source": "user-correction",
            "escaped": true, "repeated": true, "recurrence_key": "rk-gate-prose", "status": "done", "layer": "L2",
            "control": {"type": "property-test", "ref": "src/guard_impl.rs#real_invariant_guard", "effectiveness_proof": "Chỉ ghi văn bản mô tả"}
        });
        fs::write(
            root.join(".planning/errors/FEEDBACK.jsonl"),
            format!("{missing_file}\n{wontfix_none}\n{prose_proof}\n"),
        )
        .unwrap();
        let (errs, _) = validate_feedback_ledger_on_root(root);
        assert!(errs.iter().any(|e| e.contains("FB-GATE-01")), "control.ref trỏ tệp không tồn tại phải ERROR: {errs:?}");
        assert!(errs.iter().any(|e| e.contains("FB-GATE-02")), "repeated wontfix với type none phải ERROR: {errs:?}");
        assert!(
            errs.iter().any(|e| e.contains("FB-GATE-03") && e.contains("effectiveness_proof")),
            "proof văn xuôi không trỏ gì tồn tại phải ERROR: {errs:?}"
        );
        assert_eq!(errs.len(), 3, "{errs:?}");
    }

    #[test]
    fn inv_rule_rewrite_must_not_silently_drop_original_intent() {
        let dir = std::env::temp_dir().join(format!("anchors-{}-{}", std::process::id(), line!()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let budget = json!({ "required_anchors": {
            "AGENTS.md": [".planning/codebase/", "Salsa Early Cutoff", "ocelot-keys|service-versions"]
        }});
        let original = "Tài liệu `.planning/codebase/` chỉ nạp theo nhu cầu.\n`check` (Salsa Early Cutoff + AST)\n`edit-safe <codemod|ocelot-keys|service-versions>`";
        // GREEN: bản gốc còn đủ ý
        fs::write(dir.join("AGENTS.md"), original).unwrap();
        assert!(check_required_anchors(&dir, &budget).is_empty());
        // RED (đúng lỗi đã xảy ra): nén văn bản làm mất bullet `.planning/codebase/` và mô tả `check`
        fs::write(dir.join("AGENTS.md"), "`check` gọn\n`edit-safe <codemod|ocelot-keys|service-versions>`").unwrap();
        let errs = check_required_anchors(&dir, &budget);
        assert_eq!(errs.len(), 2, "phải báo đúng 2 ý bị mất: {errs:?}");
        assert!(errs.iter().any(|e| e.contains(".planning/codebase/")));
        assert!(errs.iter().any(|e| e.contains("Salsa Early Cutoff")));
        // RED: tệp bị xóa/đổi tên cũng phải báo, không được im lặng bỏ qua
        fs::remove_file(dir.join("AGENTS.md")).unwrap();
        assert_eq!(check_required_anchors(&dir, &budget).len(), 1);
        // Không khai báo required_anchors thì không ép gì (tương thích ngược)
        assert!(check_required_anchors(&dir, &json!({})).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn standalone_kit_rule_file_references_only_flag_kit_owned_paths() {
        let guard = TempDirGuard::new("cogain-val-standalone-ref-").unwrap();
        let root = guard.path();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("core")).unwrap();
        fs::create_dir_all(root.join(".agent/rules")).unwrap();
        fs::write(root.join("bin/install.js"), "// installer").unwrap();
        fs::write(root.join("core/.agent-core"), "1").unwrap();
        fs::write(
            root.join(".agent/rules/routing.md"),
            "Dùng `fast-build.sh` và `backend/src/Foo.cs`, nhưng không gọi `.agent/hooks/dead.ts`.\n",
        )
        .unwrap();

        let mut ctx = ValidatorCtx::new(root);
        assert!(ctx.is_standalone_kit);
        validate_rule_file_references(&mut ctx);
        assert_eq!(ctx.errors.len(), 1, "{:?}", ctx.errors);
        assert!(ctx.errors[0].contains(".agent/hooks/dead.ts"), "{:?}", ctx.errors);
    }

    #[test]
    fn ui_designer_passes_registry_multi_harness_omp_tools_and_wiring() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .expect("repo root");
        let mut ctx = ValidatorCtx::new(root);
        validate_skills_and_quarantine(&mut ctx);
        validate_agents_and_workflows(&mut ctx);
        validate_agent_registry(&mut ctx);
        validate_multi_harness_agent_configs(&mut ctx);
        validate_omp_tool_sets(&mut ctx);
        let ui_errs: Vec<&String> = ctx
            .errors
            .iter()
            .filter(|e| e.contains("ui-designer") || e.contains("INV-01") || e.contains("INV-OMP-TOOLS"))
            .collect();
        assert!(ui_errs.is_empty(), "ui-designer validation errors: {ui_errs:?}");

        let core_rules = fs::read_to_string(root.join(".agent/harness/omp/rules/subagent-core-rules.md"))
            .expect("subagent-core-rules.md");
        assert!(
            core_rules.contains("ui-designer"),
            "subagent-core-rules.md must list ui-designer"
        );
        let reg_raw = fs::read_to_string(root.join(".agent/contracts/agent-registry.json")).unwrap();
        let reg: Value = serde_json::from_str(&reg_raw).unwrap();
        let has_ui = reg["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "ui-designer" && a["kind"] == "worker" && a["model_tier"] == "research");
        assert!(has_ui, "agent-registry.json must register ui-designer as worker with research tier");
    }

    #[test]
    fn inv_ai_02_accepts_top_level_r10_and_rejects_unknown_id() {
        let guard = TempDirGuard::new("cogain-val-inv-ai-02-").unwrap();
        let root = guard.path();
        fs::create_dir_all(root.join(".agent/contracts")).unwrap();
        fs::create_dir_all(root.join(".agent/rules")).unwrap();
        fs::create_dir_all(root.join(".agent/agents")).unwrap();

        let registry = serde_json::json!({
            "version": 3,
            "agents": [],
            "enforcement": {
                "rules": {
                    "raw_browser_launch": { "id": "R10-raw-browser-launch" },
                    "e2e_new_file": { "id": "R10-e2e-new-file" },
                    "code_conventions": {
                        "id": "R10",
                        "checks": [
                            { "id": "sample-check" }
                        ]
                    }
                }
            }
        });
        fs::write(
            root.join(".agent/contracts/agent-registry.json"),
            serde_json::to_string_pretty(&registry).unwrap(),
        )
        .unwrap();
        fs::write(
            root.join(".agent/rules/test-rule.md"),
            "Hợp lệ: R10-raw-browser-launch, R10-e2e-new-file, R10-sample-check.\nKhông hợp lệ: R10-unknown-id.\n",
        )
        .unwrap();

        let mut ctx = ValidatorCtx::new(root);
        validate_agent_registry(&mut ctx);
        let inv_errs: Vec<&String> = ctx
            .errors
            .iter()
            .filter(|e| e.contains("INV-AI-02"))
            .collect();
        assert_eq!(inv_errs.len(), 1, "expected exactly 1 INV-AI-02 error, got: {inv_errs:?}");
        assert!(inv_errs[0].contains("R10-unknown-id"), "{inv_errs:?}");
    }
}

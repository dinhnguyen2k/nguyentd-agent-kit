use crate::common::{
    redact_secrets, resolve_target_root, EXIT_DEGRADED, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
    SCHEMA_VERSION,
};
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn print_help() {
    println!(
        "Cogain Error Log CLI (Rust, .planning/errors/ERRORS.md)

Cách dùng:
  cogain-fast append-error search --query <kw> [--limit 10] [--root <dir>] [--json]
  cogain-fast append-error append --title <t> --file <file> --root-cause <rc> --fix <fix> --prevention <prev> [--type <type>] [--severity <sev>] [--agent <agent>] [--error-message <msg>] [--feedback <FB-ID>] [--status Investigating|Fixed|Deferred] [--dry-run|--apply] [--root <dir>] [--json]

Options:
  --query <kw>        Từ khóa tìm trong ERRORS.md
  --limit <n>         Số kết quả tối đa (mặc định 10)
  --error-message <m> Thông điệp lỗi / stack snippet tùy chọn
  --feedback <id>     Liên kết ID bản ghi .planning/errors/FEEDBACK.jsonl (FB-YYYYMMDD-NN)
  --status <s>        Investigating (mặc định) | Fixed | Deferred
  --dry-run           Mặc định cho append: xem trước entry và kiểm trùng lặp, không ghi đĩa
  --apply             Ghi thật vào .planning/errors/ERRORS.md
  --root <dir>        Thư mục gốc checkout đích
  --json              Xuất đúng 1 JSON document ra stdout
  -h, --help          Hiển thị trợ giúp và thoát 0"
    );
}

fn sanitize_inline_field(text: &str) -> String {
    static RE_CRLF: OnceLock<Regex> = OnceLock::new();
    static RE_HEAD: OnceLock<Regex> = OnceLock::new();
    let r = redact_secrets(text);
    let r = RE_CRLF.get_or_init(|| Regex::new(r"[\r\n]+").unwrap()).replace_all(&r, " ");
    let r = RE_HEAD.get_or_init(|| Regex::new(r"(?m)^#+\s+").unwrap()).replace_all(&r, "");
    r.trim().to_string()
}

struct Section {
    heading: String,
    line: usize,
    body: String,
}

fn split_sections(text: &str) -> Vec<Section> {
    let mut sections = Vec::new();
    let mut cur_heading: Option<String> = None;
    let mut cur_line = 0usize;
    let mut cur_body: Vec<String> = Vec::new();

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some(rest) = line.strip_prefix("## ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                if let Some(h) = cur_heading.take() {
                    sections.push(Section {
                        heading: h,
                        line: cur_line,
                        body: cur_body.join("\n"),
                    });
                    cur_body.clear();
                }
                cur_heading = Some(trimmed.to_string());
                cur_line = idx + 1;
                continue;
            }
        }
        if cur_heading.is_some() {
            cur_body.push(line.to_string());
        }
    }
    if let Some(h) = cur_heading {
        sections.push(Section {
            heading: h,
            line: cur_line,
            body: cur_body.join("\n"),
        });
    }
    sections
}

fn local_timestamp_str() -> String {
    if let Ok(out) = Command::new("date").arg("+%Y-%m-%d %H:%M").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    format!("epoch-{secs}")
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(cmd, "search" | "append") {
        let err = format!("Subcommand không hợp lệ '{cmd}'. Cần: search | append");
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }

    let mut query: Option<String> = None;
    let mut limit: usize = 10;
    let mut title: Option<String> = None;
    let mut kind = "Runtime".to_string();
    let mut severity = "Medium".to_string();
    let mut file: Option<String> = None;
    let mut agent = "implementer".to_string();
    let mut root_cause: Option<String> = None;
    let mut error_message: Option<String> = None;
    let mut feedback_id: Option<String> = None;
    let mut fix: Option<String> = None;
    let mut prevention: Option<String> = None;
    let mut status = "Investigating".to_string();
    let mut apply = false;
    let mut root_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" | "--quiet" => {}
            "--apply" => apply = true,
            "--dry-run" => apply = false,
            "--query" if i + 1 < args.len() => {
                i += 1;
                query = Some(args[i].clone());
            }
            "--limit" if i + 1 < args.len() => {
                i += 1;
                limit = args[i].parse().unwrap_or(10).max(1);
            }
            "--title" if i + 1 < args.len() => {
                i += 1;
                title = Some(args[i].clone());
            }
            "--type" if i + 1 < args.len() => {
                i += 1;
                kind = args[i].clone();
            }
            "--severity" if i + 1 < args.len() => {
                i += 1;
                severity = args[i].clone();
            }
            "--file" if i + 1 < args.len() => {
                i += 1;
                file = Some(args[i].clone());
            }
            "--agent" if i + 1 < args.len() => {
                i += 1;
                agent = args[i].clone();
            }
            "--root-cause" if i + 1 < args.len() => {
                i += 1;
                root_cause = Some(args[i].clone());
            }
            "--error-message" if i + 1 < args.len() => {
                i += 1;
                error_message = Some(args[i].clone());
            }
            "--feedback" if i + 1 < args.len() => {
                i += 1;
                feedback_id = Some(args[i].clone());
            }
            "--fix" if i + 1 < args.len() => {
                i += 1;
                fix = Some(args[i].clone());
            }
            "--prevention" if i + 1 < args.len() => {
                i += 1;
                prevention = Some(args[i].clone());
            }
            "--status" if i + 1 < args.len() => {
                i += 1;
                status = args[i].clone();
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                let err = format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}");
                if want_json {
                    println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
                } else {
                    eprintln!("✖ {err}");
                }
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    if cmd == "search" && query.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true) {
        let err = "Subcommand 'search' yêu cầu --query <keyword>.";
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }
    if cmd == "append" && (title.is_none() || file.is_none() || root_cause.is_none() || fix.is_none() || prevention.is_none()) {
        let err = "Subcommand 'append' yêu cầu --title, --file, --root-cause, --fix, --prevention.";
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }
    if cmd == "append" && !matches!(status.as_str(), "Investigating" | "Fixed" | "Deferred") {
        let err = format!("Giá trị --status không hợp lệ '{status}'. Chỉ nhận: Investigating | Fixed | Deferred");
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": err, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let errors_path = root.join(".planning/errors/ERRORS.md");
    if !errors_path.exists() {
        eprintln!("✖ Không tìm thấy {}", errors_path.display());
        return EXIT_DEGRADED;
    }
    let Ok(raw_text) = fs::read_to_string(&errors_path) else {
        eprintln!("✖ Lỗi đọc {}", errors_path.display());
        return EXIT_FAIL;
    };
    let sections = split_sections(&raw_text);

    if cmd == "search" {
        let q_raw = query.unwrap();
        let q = q_raw.to_lowercase();
        let matched: Vec<Value> = sections
            .iter()
            .filter(|s| s.heading.to_lowercase().contains(&q) || s.body.to_lowercase().contains(&q))
            .take(limit)
            .map(|s| {
                let excerpt: String = s.body.trim().chars().take(500).collect();
                json!({ "line": s.line, "heading": s.heading, "excerpt": excerpt })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "status": "ok",
                "scope": { "mode": "search", "query": q_raw, "total_sections": sections.len() },
                "findings": matched,
                "changes": [],
                "skipped": [],
                "verification": { "status": "read_only_search" }
            }))
            .unwrap()
        );
        return EXIT_OK;
    }

    let title_s = title.unwrap();
    let file_s = file.unwrap();
    let file_key = file_s.to_lowercase();
    let title_key = title_s.to_lowercase();
    let related: Vec<Value> = sections
        .iter()
        .filter(|s| s.heading.to_lowercase().contains(&title_key) || s.body.to_lowercase().contains(&file_key))
        .map(|s| json!({ "line": s.line, "heading": s.heading }))
        .collect();

    let ts = local_timestamp_str();
    let mut entry_lines = vec![
        String::new(),
        format!("## [{ts}] - {}", sanitize_inline_field(&title_s)),
        format!("- **Type**: {} | **Severity**: {}", sanitize_inline_field(&kind), sanitize_inline_field(&severity)),
        format!("- **File**: `{}` | **Agent**: `{}`", sanitize_inline_field(&file_s), sanitize_inline_field(&agent)),
        format!("- **Root Cause**: {}", sanitize_inline_field(&root_cause.unwrap())),
    ];
    if let Some(em) = error_message {
        entry_lines.push(format!("- **Error Message**: `{}`", sanitize_inline_field(&em)));
    }
    if let Some(ref fb) = feedback_id {
        entry_lines.push(format!("- **Feedback**: `{}`", sanitize_inline_field(fb)));
    }
    entry_lines.push(format!("- **Fix Applied**: {}", sanitize_inline_field(&fix.unwrap())));
    entry_lines.push(format!("- **Prevention**: {}", sanitize_inline_field(&prevention.unwrap())));
    entry_lines.push(format!("- **Status**: {}", sanitize_inline_field(&status)));
    entry_lines.push(String::new());
    let entry = entry_lines.join("\n");

    let promote = if !related.is_empty() {
        Some(format!(
            "Phát hiện {} entry trùng file/tiêu đề trước đó -> cân nhắc đẩy theo thang L1 (abstraction/exemplar/cleanup) -> L2 (R10 warn/shadow) -> L3 (test/ui-gate) -> L4 (skill/rule) trong phiên /upgrade-agent.",
            related.len()
        ))
    } else {
        None
    };

    if apply {
        let parent = errors_path.parent().unwrap_or(Path::new("."));
        let tmp = parent.join(format!(".errors-{}.tmp", std::process::id()));
        let mode = fs::metadata(&errors_path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o644);
        let next = format!("{}\n{entry}", raw_text.trim_end());
        if fs::write(&tmp, next.as_bytes()).is_err() {
            return EXIT_FAIL;
        }
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(mode));
        if fs::rename(&tmp, &errors_path).is_err() {
            let _ = fs::remove_file(&tmp);
            return EXIT_FAIL;
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema_version": SCHEMA_VERSION,
            "status": if apply { "applied" } else { "planned" },
            "scope": { "mode": "append", "apply": apply, "target": ".planning/errors/ERRORS.md", "feedback_id": feedback_id },
            "findings": [{
                "duplicate_candidates": related,
                "promote_to_r10_suggestion": promote,
                "rendered_markdown": entry.trim()
            }],
            "changes": if apply { vec![json!({ "file": ".planning/errors/ERRORS.md", "applied": true })] } else { Vec::new() },
            "skipped": [],
            "verification": { "status": if apply { "appended" } else { "preview_only" } }
        }))
        .unwrap()
    );
    EXIT_OK
}

fn print_feedback_help() {
    println!(
        "Cogain Feedback CLI (Rust, .planning/errors/FEEDBACK.jsonl)

Cách dùng:
  cogain-fast feedback add --source <manual-test|review|merge-gate|guard-fp|prod|user-decision|user-correction> --symptom <text> [--path <p>]... [--archetype <a>] [--expected <text>] [--invariant <k> | --recurrence-key <k>] [--repeated] [--escaped|--no-escaped] [--errors-ref <r>] [--event-ref <r>] [--root <dir>] [--json]
  cogain-fast feedback triage --id <FB-ID> --status <triaged|approved|done|wontfix> [--layer <L0|L1|L2|L3|L4|task-local>] [--layer-reason <text>] [--control-type <elimination|design|abstraction|property-test|architecture-test|test-case|r10|ui-gate|cleanup|exemplar|skill|opinion|rule|none>] [--control-ref <ref>] [--proof <text>] [--acceptance <check>]... [--invariant <k> | --recurrence-key <k>] [--repeated] [--root <dir>] [--json]
  cogain-fast feedback list [--source <src>] [--status <open|triaged|approved|done|wontfix|all>] [--layer <L0|L1|L2|L3|L4|task-local>] [--root <dir>] [--json]
  cogain-fast feedback stats [--root <dir>] [--json]"
    );
}

fn utc_now_iso_and_ymd() -> (String, String) {
    if let Ok(out) = Command::new("date").args(["-u", "+%Y-%m-%dT%H:%M:%SZ|%Y%m%d"]).output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if let Some((iso, ymd)) = s.split_once('|') {
                if !iso.is_empty() && ymd.len() == 8 {
                    return (iso.to_string(), ymd.to_string());
                }
            }
        }
    }
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    (format!("1970-01-01T00:00:{}Z", secs % 60), "19700101".to_string())
}

fn atomic_write_lines(path: &Path, lines: &[String]) -> std::io::Result<()> {
    let mode = fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o644);
    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    crate::common::atomic_write_bytes(path, content.as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    Ok(())
}

fn read_feedback_records(path: &Path) -> Result<(Vec<Value>, usize), String> {
    if !path.exists() {
        return Ok((Vec::new(), 0));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("Lỗi đọc {}: {e}", path.display()))?;
    let mut items = Vec::new();
    let mut malformed = 0usize;
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(v) => items.push(v),
            Err(_) => malformed += 1,
        }
    }
    Ok((items, malformed))
}

pub(crate) fn read_feedback_records_pub(path: &Path) -> Result<(Vec<Value>, usize), String> {
    read_feedback_records(path)
}

fn verify_single_control_ref_segment(
    root: &Path,
    eff_layer: &str,
    control_type: &str,
    segment: &str,
    enforce_zero_prose: bool,
) -> Result<(), String> {
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return Err("--control-ref không được chứa phân đoạn rỗng".to_string());
    }
    let is_mechanical_layer = matches!(eff_layer, "L0" | "L1" | "L2" | "L3");
    let (rel_part, frag_opt) = trimmed
        .split_once('#')
        .map(|(a, b)| (a.trim().trim_start_matches('/'), Some(b.trim())))
        .unwrap_or((trimmed.trim_start_matches('/'), None));
    let rel_lower = rel_part.to_ascii_lowercase();
    if enforce_zero_prose
        && is_mechanical_layer
        && (rel_lower.ends_with(".md")
            || rel_lower.ends_with(".markdown")
            || rel_lower.ends_with(".txt"))
    {
        return Err(format!(
            "Chính sách Zero-Prose ({eff_layer}): CẤM trỏ --control-ref '{trimmed}' vào tệp văn bản (.md/.txt). Bắt buộc trỏ vào mã nguồn thực thi, test hoặc .agent/contracts/ast-ratchets.json#<id>."
        ));
    }
    if rel_lower.ends_with("ast-ratchets.json") {
        let suite = crate::transforms::load_ratchet_suite(root)?;
        if let Some(rule_id) = frag_opt.filter(|s| !s.is_empty()) {
            let Some(rule) = suite.rules.iter().find(|r| r.id == rule_id) else {
                return Err(format!(
                    "Không tìm thấy rule '{rule_id}' trong .agent/contracts/ast-ratchets.json"
                ));
            };
            if crate::transforms::evaluate_ratchet_on_text(rule, &rule.red_snippet) {
                return Err(format!(
                    "Rule '{rule_id}' trong ast-ratchets.json KHÔNG bắt được red_snippet (phản ví dụ lọt cổng)."
                ));
            }
            if !crate::transforms::evaluate_ratchet_on_text(rule, &rule.green_snippet) {
                return Err(format!(
                    "Rule '{rule_id}' trong ast-ratchets.json chặn nhầm green_snippet."
                ));
            }
        }
        return Ok(());
    }
    if control_type == "r10" {
        if matches!(
            trimmed,
            "R10-no-cross-service-data-using"
                | "R10-missing-static-asset"
                | "R10-no-micro-partial-service"
                | "R10-no-separate-print-service"
        ) {
            return Ok(());
        }
        let reg_path = root.join(".agent/contracts/agent-registry.json");
        if let Ok(raw) = fs::read_to_string(&reg_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                let in_r10 = v
                    .pointer("/enforcement/rules/code_conventions/checks")
                    .and_then(|x| x.as_array())
                    .map(|arr| {
                        arr.iter().any(|r| {
                            r.get("id")
                                .and_then(|s| s.as_str())
                                .map(|id| id == trimmed || format!("R10-{id}") == trimmed)
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);
                if in_r10 {
                    return Ok(());
                }
            }
        }
    }
    if !rel_part.is_empty() {
        let disk_path = root.join(rel_part);
        if disk_path.exists() {
            if let Some(frag) = frag_opt.filter(|s| !s.is_empty()) {
                if disk_path.is_file() {
                    let raw = fs::read_to_string(&disk_path).map_err(|e| {
                        format!("Không đọc được control.ref '{}': {e}", disk_path.display())
                    })?;
                    if !raw.contains(frag) {
                        return Err(format!(
                            "Tệp '{}' tồn tại nhưng KHÔNG chứa ký hiệu/rule '#{frag}' được khai báo trong control.ref.",
                            rel_part
                        ));
                    }
                } else {
                    return Err(format!(
                        "control.ref '{trimmed}' có hậu tố '#{frag}' nhưng '{rel_part}' không phải tệp."
                    ));
                }
            }
            return Ok(());
        }
    }
    if control_type == "exemplar" {
        let ex_path = root.join(".agent/contracts/archetype-exemplars.json");
        if let Ok(raw) = fs::read_to_string(&ex_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if v.get("archetypes").and_then(|a| a.get(trimmed)).is_some() {
                    return Ok(());
                }
            }
        }
    }
    if control_type == "test-case" {
        let fix_path = root.join(".agent/evals/guard-fixtures.json");
        if let Ok(raw) = fs::read_to_string(&fix_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                let in_fix = v
                    .get("cases")
                    .and_then(|x| x.as_array())
                    .map(|arr| {
                        arr.iter()
                            .any(|f| f.get("id").and_then(|s| s.as_str()) == Some(trimmed))
                    })
                    .unwrap_or(false);
                if in_fix {
                    return Ok(());
                }
            }
        }
    }
    Err(format!(
        "Không tìm thấy bằng chứng control.ref '{trimmed}' (type={control_type}) trên đĩa hoặc contract registry."
    ))
}

pub(crate) fn verify_control_ref_with_policy(
    root: &Path,
    eff_layer: &str,
    control_type: &str,
    control_ref: &str,
    enforce_zero_prose: bool,
) -> Result<(), String> {
    let trimmed = control_ref.trim();
    if trimmed.is_empty() {
        return Err("--control-ref không được rỗng khi control.type != 'none'".to_string());
    }
    let segments: Vec<&str> = trimmed
        .split(';')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return Err("--control-ref không được rỗng khi control.type != 'none'".to_string());
    }
    for seg in segments {
        verify_single_control_ref_segment(root, eff_layer, control_type, seg, enforce_zero_prose)?;
    }
    Ok(())
}

fn verify_control_ref_exists(
    root: &Path,
    eff_layer: &str,
    control_type: &str,
    control_ref: &str,
) -> Result<(), String> {
    verify_control_ref_with_policy(root, eff_layer, control_type, control_ref, true)
}

fn paths_overlap_for_recall(fb_path: &str, target_path: &str) -> bool {
    let fp = fb_path.trim().trim_start_matches("./").trim_matches('/');
    let tp = target_path.trim().trim_start_matches("./").trim_matches('/');
    if fp.is_empty() || tp.is_empty() {
        return false;
    }
    if fp == tp || tp.starts_with(&format!("{fp}/")) || fp.starts_with(&format!("{tp}/")) {
        return true;
    }
    let fp_parent = fp.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    let tp_parent = tp.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    !fp_parent.is_empty()
        && fp_parent == tp_parent
        && fp_parent.matches('/').count() >= 2
}

/// Tra cứu nhanh (< 1ms) các bất biến đã học trong FEEDBACK.jsonl khớp với danh sách tệp mục tiêu.
/// `open_only = true`: chỉ lấy bài học đang mở (`open | triaged | approved`) chưa kết tinh để cảnh báo ngay khi chạm tệp.
/// `open_only = false`: lấy cả bài học `open` lẫn bất biến `repeated/escaped` đã đóng để bơm vào X-Ray/Auto-Briefing.
pub fn query_active_learned_invariants(
    root: &Path,
    target_paths: &[String],
    open_only: bool,
    max_items: usize,
) -> Vec<String> {
    if target_paths.is_empty() || max_items == 0 {
        return Vec::new();
    }
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    let Ok((records, _)) = read_feedback_records(&fb_path) else {
        return Vec::new();
    };
    let mut open_hits: Vec<String> = Vec::new();
    let mut closed_hits: Vec<String> = Vec::new();

    for rec in records.iter().rev() {
        let status = rec.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if status == "wontfix" {
            continue;
        }
        let rec_key = rec
            .get("recurrence_key")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if rec_key.starts_with("escaped-sibling-repair:") {
            continue;
        }
        let is_open = matches!(status, "open" | "triaged" | "approved");
        if open_only && !is_open {
            continue;
        }
        let is_rep_or_esc = rec.get("repeated").and_then(|v| v.as_bool()).unwrap_or(false)
            || rec.get("escaped").and_then(|v| v.as_bool()).unwrap_or(false);
        if !is_open && !is_rep_or_esc {
            continue;
        }
        let fb_paths: Vec<&str> = rec
            .pointer("/scope/paths")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        if fb_paths.is_empty() {
            continue;
        }
        let matched = fb_paths.iter().any(|fp| {
            target_paths
                .iter()
                .any(|tp| paths_overlap_for_recall(fp, tp))
        });
        if !matched {
            continue;
        }
        let id = rec.get("id").and_then(|v| v.as_str()).unwrap_or("FB");
        let rk = rec
            .get("recurrence_key")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let summary_src = rec
            .get("expected")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| rec.get("symptom").and_then(|v| v.as_str()))
            .unwrap_or("");
        let compact: String = summary_src
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(150)
            .collect();
        if compact.is_empty() {
            continue;
        }
        let tag = if is_open { "OPEN-DEBT" } else { "INVARIANT" };
        let line = format!("[{tag} {id} | {rk}] {compact}");
        if is_open {
            if !open_hits.contains(&line) {
                open_hits.push(line);
            }
        } else if !closed_hits.contains(&line) {
            closed_hits.push(line);
        }
        if open_hits.len() >= max_items {
            break;
        }
    }
    open_hits.extend(closed_hits);
    open_hits.truncate(max_items);
    open_hits
}

fn feedback_error(want_json: bool, status: &str, msg: &str, code: i32) -> i32 {
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "status": status,
                "error": msg
            }))
            .unwrap()
        );
    } else {
        eprintln!("✖ {msg}");
    }
    code
}

pub fn run_feedback(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_feedback_help();
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let quiet = args.iter().any(|a| a == "--quiet");
    let sub = args.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(sub, "add" | "triage" | "list" | "stats") {
        return feedback_error(
            want_json,
            "invalid_args",
            &format!("Subcommand feedback không hợp lệ '{sub}'. Cần: add | triage | list | stats"),
            EXIT_INVALID_ARGS,
        );
    }

    let mut source: Option<String> = None;
    let mut symptom: Option<String> = None;
    let mut expected: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut archetype: Option<String> = None;
    let mut recurrence_key: Option<String> = None;
    let mut repeated_opt: Option<bool> = None;
    let mut escaped_opt: Option<bool> = None;
    let mut errors_ref: Option<String> = None;
    let mut event_ref: Option<String> = None;
    let mut id_arg: Option<String> = None;
    let mut status_arg: Option<String> = None;
    let mut layer_arg: Option<String> = None;
    let mut layer_reason: Option<String> = None;
    let mut control_type: Option<String> = None;
    let mut control_ref: Option<String> = None;
    let mut effectiveness_proof: Option<String> = None;
    let mut acceptance: Vec<String> = Vec::new();
    let mut root_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" | "--quiet" => {}
            "--repeated" => repeated_opt = Some(true),
            "--escaped" => escaped_opt = Some(true),
            "--no-escaped" => escaped_opt = Some(false),
            "--source" if i + 1 < args.len() => {
                i += 1;
                source = Some(args[i].clone());
            }
            "--symptom" if i + 1 < args.len() => {
                i += 1;
                symptom = Some(args[i].clone());
            }
            "--expected" if i + 1 < args.len() => {
                i += 1;
                expected = Some(args[i].clone());
            }
            "--path" if i + 1 < args.len() => {
                i += 1;
                for p in args[i].split(',') {
                    let pt = p.trim();
                    if !pt.is_empty() {
                        paths.push(pt.to_string());
                    }
                }
            }
            "--archetype" if i + 1 < args.len() => {
                i += 1;
                archetype = Some(args[i].clone());
            }
            "--recurrence-key" | "--invariant" if i + 1 < args.len() => {
                i += 1;
                recurrence_key = Some(args[i].clone());
            }
            "--errors-ref" if i + 1 < args.len() => {
                i += 1;
                errors_ref = Some(args[i].clone());
            }
            "--event-ref" if i + 1 < args.len() => {
                i += 1;
                event_ref = Some(args[i].clone());
            }
            "--id" if i + 1 < args.len() => {
                i += 1;
                id_arg = Some(args[i].clone());
            }
            "--status" if i + 1 < args.len() => {
                i += 1;
                status_arg = Some(args[i].clone());
            }
            "--layer" if i + 1 < args.len() => {
                i += 1;
                layer_arg = Some(args[i].clone());
            }
            "--layer-reason" if i + 1 < args.len() => {
                i += 1;
                layer_reason = Some(args[i].clone());
            }
            "--control-type" if i + 1 < args.len() => {
                i += 1;
                control_type = Some(args[i].clone());
            }
            "--control-ref" if i + 1 < args.len() => {
                i += 1;
                control_ref = Some(args[i].clone());
            }
            "--proof" | "--effectiveness-proof" if i + 1 < args.len() => {
                i += 1;
                effectiveness_proof = Some(args[i].clone());
            }
            "--acceptance" if i + 1 < args.len() => {
                i += 1;
                let a = args[i].trim();
                if !a.is_empty() {
                    acceptance.push(a.to_string());
                }
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                return feedback_error(
                    want_json,
                    "invalid_args",
                    &format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}"),
                    EXIT_INVALID_ARGS,
                );
            }
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => return feedback_error(want_json, "error", &msg, code),
    };
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    let fb_lock_path = root.join(".planning/errors/.feedback.lock");
    let _fb_guard = if matches!(sub, "add" | "triage") {
        match crate::common::acquire_file_lock(&fb_lock_path, 5_000, 30_000) {
            Ok(g) => Some(g),
            Err(msg) => return feedback_error(want_json, "error", &msg, EXIT_FAIL),
        }
    } else {
        None
    };
    let (mut records, malformed) = match read_feedback_records(&fb_path) {
        Ok(v) => v,
        Err(msg) => return feedback_error(want_json, "error", &msg, EXIT_FAIL),
    };

    match sub {
        "add" => {
            let src = match source {
                Some(s) if matches!(s.as_str(), "manual-test" | "review" | "merge-gate" | "guard-fp" | "prod" | "user-decision" | "user-correction") => s,
                _ => {
                    return feedback_error(
                        want_json,
                        "invalid_args",
                        "Subcommand 'add' yêu cầu --source manual-test|review|merge-gate|guard-fp|prod|user-decision|user-correction",
                        EXIT_INVALID_ARGS,
                    );
                }
            };
            let sym = match symptom {
                Some(s) if !s.trim().is_empty() => redact_secrets(s.trim()),
                _ => {
                    return feedback_error(
                        want_json,
                        "invalid_args",
                        "Subcommand 'add' yêu cầu --symptom <mô tả>.",
                        EXIT_INVALID_ARGS,
                    );
                }
            };
            let (now_iso, ymd) = utc_now_iso_and_ymd();
            let prefix = format!("FB-{ymd}-");
            let next_num = records
                .iter()
                .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
                .filter_map(|id| id.strip_prefix(&prefix))
                .filter_map(|n| n.parse::<u32>().ok())
                .max()
                .unwrap_or(0)
                + 1;
            let new_id = format!("{prefix}{next_num:02}");
            let escaped = escaped_opt.unwrap_or(!matches!(src.as_str(), "guard-fp" | "user-decision"));
            let norm_rk = recurrence_key
                .as_deref()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let is_curated_rk = norm_rk
                .as_deref()
                .is_some_and(|rk| !rk.starts_with("auto-") && !rk.starts_with("escaped-sibling-repair:"));
            // Nếu phiên hiện tại vừa tạo bản nháp tự động `auto-*` / `escaped-sibling-repair:*` đang `open`,
            // lệnh `feedback add --invariant <khóa-chuẩn>` trong cùng ngày/phiên hoặc trùng tệp sẽ nâng cấp trực tiếp bản nháp đó,
            // tránh để lại bản ghi `auto-*` mồ côi vĩnh viễn như FB-20261215-02.
            let coalesce_idx = if is_curated_rk {
                records.iter().rposition(|r| {
                    if r.get("status").and_then(|v| v.as_str()) != Some("open") {
                        return false;
                    }
                    let old_rk = r
                        .get("recurrence_key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !(old_rk.starts_with("auto-") || old_rk.starts_with("escaped-sibling-repair:")) {
                        return false;
                    }
                    let same_day = r
                        .get("id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| id.starts_with(&prefix));
                    let same_event = event_ref.as_deref().is_some_and(|ev| {
                        r.get("event_ref").and_then(|v| v.as_str()) == Some(ev)
                    });
                    let same_path = !paths.is_empty()
                        && r.pointer("/scope/paths")
                            .and_then(|v| v.as_array())
                            .is_some_and(|arr| {
                                arr.iter()
                                    .filter_map(|x| x.as_str())
                                    .any(|fp| paths.iter().any(|tp| paths_overlap_for_recall(fp, tp)))
                            });
                    same_event || (same_day && same_path)
                })
            } else {
                None
            };

            // Path B: nếu đã có bản ghi trước cùng khóa invariant -> tự động đánh dấu repeated=true ngay lúc add.
            let prior_ids: Vec<String> = match norm_rk.as_deref() {
                Some(rk) => records
                    .iter()
                    .enumerate()
                    .filter(|(idx, r)| {
                        Some(*idx) != coalesce_idx
                            && r.get("recurrence_key").and_then(|v| v.as_str()) == Some(rk)
                    })
                    .filter_map(|(_, r)| r.get("id").and_then(|v| v.as_str()).map(String::from))
                    .collect(),
                None => Vec::new(),
            };
            let auto_repeated = !prior_ids.is_empty();
            let coalesced_repeated = coalesce_idx
                .and_then(|idx| records[idx].get("repeated").and_then(|v| v.as_bool()))
                .unwrap_or(false);
            // Path A (--repeated từ lời nhắc của user / bản nháp auto-*) hoặc Path B (trùng khóa invariant trước đó)
            let is_repeated = repeated_opt.unwrap_or(false) || auto_repeated || coalesced_repeated;

            let rec = if let Some(cidx) = coalesce_idx {
                let existing_id = records[cidx]
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&new_id)
                    .to_string();
                let mut merged_paths = paths.clone();
                if let Some(old_arr) = records[cidx]
                    .pointer("/scope/paths")
                    .and_then(|v| v.as_array())
                {
                    for op in old_arr.iter().filter_map(|x| x.as_str()) {
                        if !merged_paths.iter().any(|p| p == op) {
                            merged_paths.push(op.to_string());
                        }
                    }
                }
                let merged_ev = event_ref.or_else(|| {
                    records[cidx]
                        .get("event_ref")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                });
                let updated = json!({
                    "v": 1,
                    "id": existing_id,
                    "at": now_iso,
                    "source": src,
                    "escaped": escaped || records[cidx].get("escaped").and_then(|v| v.as_bool()).unwrap_or(false),
                    "scope": {
                        "paths": merged_paths,
                        "archetype": archetype
                    },
                    "symptom": sym,
                    "expected": expected.map(|e| redact_secrets(e.trim())),
                    "layer": Value::Null,
                    "layer_reason": Value::Null,
                    "control": Value::Null,
                    "acceptance": [],
                    "recurrence_key": norm_rk,
                    "repeated": is_repeated,
                    "status": "open",
                    "closed_at": Value::Null,
                    "errors_ref": errors_ref,
                    "event_ref": merged_ev
                });
                records[cidx] = updated.clone();
                updated
            } else {
                let fresh = json!({
                    "v": 1,
                    "id": new_id,
                    "at": now_iso,
                    "source": src,
                    "escaped": escaped,
                    "scope": {
                        "paths": paths,
                        "archetype": archetype
                    },
                    "symptom": sym,
                    "expected": expected.map(|e| redact_secrets(e.trim())),
                    "layer": Value::Null,
                    "layer_reason": Value::Null,
                    "control": Value::Null,
                    "acceptance": [],
                    "recurrence_key": norm_rk,
                    "repeated": is_repeated,
                    "status": "open",
                    "closed_at": Value::Null,
                    "errors_ref": errors_ref,
                    "event_ref": event_ref
                });
                records.push(fresh.clone());
                fresh
            };
            let lines: Vec<String> = records.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
            if let Err(e) = atomic_write_lines(&fb_path, &lines) {
                return feedback_error(want_json, "error", &format!("Lỗi ghi FEEDBACK.jsonl: {e}"), EXIT_FAIL);
            }
            if quiet {
                // Gọi nội bộ từ hook: tuyệt đối không in ra stdout/stderr để bảo toàn giao thức JSON của hook.
            } else if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "added",
                        "auto_repeated": auto_repeated,
                        "prior_ids": prior_ids,
                        "record": rec
                    }))
                    .unwrap()
                );
            } else {
                println!("✔ Đã ghi feedback {} -> {}", rec["id"].as_str().unwrap(), fb_path.display());
                if is_repeated {
                    eprintln!(
                        "! [REPEATED] '{}' đã lặp lại (prior={:?}) -> CẤM đóng ở L4; bắt buộc hạ L0-L3 kèm --proof chứng minh hiệu lực.",
                        rec["recurrence_key"].as_str().unwrap_or(rec["id"].as_str().unwrap_or("?")),
                        prior_ids
                    );
                }
            }
            EXIT_OK
        }
        "triage" => {
            let target_id = match id_arg {
                Some(id) if !id.trim().is_empty() => id,
                _ => return feedback_error(want_json, "invalid_args", "Subcommand 'triage' yêu cầu --id <FB-ID>.", EXIT_INVALID_ARGS),
            };
            let next_status = match status_arg {
                Some(s) if matches!(s.as_str(), "triaged" | "approved" | "done" | "wontfix") => s,
                _ => {
                    return feedback_error(
                        want_json,
                        "invalid_args",
                        "Subcommand 'triage' yêu cầu --status triaged|approved|done|wontfix",
                        EXIT_INVALID_ARGS,
                    );
                }
            };
            if let Some(ref l) = layer_arg {
                if !matches!(l.as_str(), "L0" | "L1" | "L2" | "L3" | "L4" | "task-local") {
                    return feedback_error(
                        want_json,
                        "invalid_args",
                        "--layer chỉ nhận L0|L1|L2|L3|L4|task-local",
                        EXIT_INVALID_ARGS,
                    );
                }
            }
            if let Some(ref ct) = control_type {
                if !matches!(
                    ct.as_str(),
                    "elimination" | "design" | "abstraction" | "property-test" | "architecture-test" | "test-case" | "r10" | "ui-gate" | "cleanup" | "exemplar" | "skill" | "opinion" | "rule" | "none"
                ) {
                    return feedback_error(
                        want_json,
                        "invalid_args",
                        "--control-type không hợp lệ (elimination|design|abstraction|property-test|architecture-test|test-case|r10|ui-gate|cleanup|exemplar|skill|opinion|rule|none)",
                        EXIT_INVALID_ARGS,
                    );
                }
            }

            let Some(idx) = records.iter().position(|r| r.get("id").and_then(|v| v.as_str()) == Some(target_id.as_str())) else {
                return feedback_error(
                    want_json,
                    "not_found",
                    &format!("Không tìm thấy feedback ID '{target_id}' trong FEEDBACK.jsonl"),
                    EXIT_FAIL,
                );
            };
            let mut rec = records[idx].clone();
            if let Some(l) = layer_arg {
                rec["layer"] = Value::String(l);
            }
            if let Some(lr) = layer_reason {
                rec["layer_reason"] = Value::String(redact_secrets(lr.trim()));
            }
            if let Some(rk) = recurrence_key {
                rec["recurrence_key"] = Value::String(rk);
            }
            if let Some(rep) = repeated_opt {
                rec["repeated"] = Value::Bool(rep);
            }
            if !acceptance.is_empty() {
                let mut existing: Vec<String> = rec
                    .get("acceptance")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                    .unwrap_or_default();
                for a in acceptance {
                    if !existing.contains(&a) {
                        existing.push(a);
                    }
                }
                rec["acceptance"] = Value::Array(existing.into_iter().map(Value::String).collect());
            }
            if control_type.is_some() || control_ref.is_some() || effectiveness_proof.is_some() {
                let cur_ct = rec
                    .get("control")
                    .and_then(|c| c.get("type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("none")
                    .to_string();
                let cur_ref = rec
                    .get("control")
                    .and_then(|c| c.get("ref"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let cur_proof = rec
                    .get("control")
                    .and_then(|c| c.get("effectiveness_proof"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let ct = control_type.unwrap_or(cur_ct);
                let cref = control_ref.or(cur_ref);
                let proof = effectiveness_proof
                    .map(|p| redact_secrets(p.trim()))
                    .filter(|p| !p.is_empty())
                    .or(cur_proof);
                let mut ctrl_obj = json!({ "type": ct, "ref": cref });
                if let Some(pf) = proof {
                    ctrl_obj["effectiveness_proof"] = Value::String(pf);
                }
                rec["control"] = ctrl_obj;
            }

            let eff_layer = rec.get("layer").and_then(|v| v.as_str()).unwrap_or("");
            let eff_acc_len = rec.get("acceptance").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            if matches!(next_status.as_str(), "approved" | "done") && eff_layer != "task-local" && eff_acc_len == 0 {
                return feedback_error(
                    want_json,
                    "invalid_args",
                    "Trạng thái approved/done yêu cầu ít nhất 1 tiêu chí nghiệm thu (--acceptance) trừ khi --layer task-local.",
                    EXIT_INVALID_ARGS,
                );
            }
            if next_status == "done" {
                if eff_layer.is_empty() {
                    return feedback_error(
                        want_json,
                        "invalid_args",
                        "Chuyển sang done yêu cầu xác định --layer.",
                        EXIT_INVALID_ARGS,
                    );
                }
                if eff_layer != "task-local" {
                    let ct = rec.get("control").and_then(|c| c.get("type")).and_then(|v| v.as_str()).unwrap_or("");
                    if ct.is_empty() {
                        return feedback_error(
                            want_json,
                            "invalid_args",
                            "Chuyển sang done yêu cầu --control-type và --control-ref (trừ layer=task-local).",
                            EXIT_INVALID_ARGS,
                        );
                    }
                    if ct != "none" {
                        let cref = rec.get("control").and_then(|c| c.get("ref")).and_then(|v| v.as_str()).unwrap_or("");
                        if let Err(err) = verify_control_ref_exists(&root, eff_layer, ct, cref) {
                            return feedback_error(want_json, "invalid_args", &err, EXIT_INVALID_ARGS);
                        }
                    }
                    // Chính sách lần sửa thứ 2 (INV-AI-07): lỗi lặp >= 2 lần hoặc có cờ repeated=true CẤM đóng bằng L4/văn bản.
                    let eff_rk = rec.get("recurrence_key").and_then(|v| v.as_str()).unwrap_or("");
                    let rk_count = if eff_rk.is_empty() {
                        0
                    } else {
                        records
                            .iter()
                            .enumerate()
                            .filter(|(i, r)| {
                                let k = if *i == idx {
                                    eff_rk
                                } else {
                                    r.get("recurrence_key").and_then(|v| v.as_str()).unwrap_or("")
                                };
                                k == eff_rk
                            })
                            .count()
                    };
                    let is_repeated = rec.get("repeated").and_then(|v| v.as_bool()).unwrap_or(false) || rk_count >= 2;
                    let is_prose_only = eff_layer == "L4"
                        || matches!(ct, "skill" | "rule" | "opinion" | "exemplar" | "none");
                    if is_repeated && is_prose_only {
                        return feedback_error(
                            want_json,
                            "invalid_args",
                            &format!(
                                "Chính sách lần sửa thứ 2: '{}' đã lặp lại (count={}, repeated={}), CẤM đóng ở L4/văn bản (control.type={}). Bắt buộc hạ xuống L0 (elimination), L1 (design/abstraction), L2 (property-test/architecture-test/test-case) hoặc L3 (r10/ui-gate).",
                                if eff_rk.is_empty() { target_id.as_str() } else { eff_rk },
                                rk_count,
                                rec.get("repeated").and_then(|v| v.as_bool()).unwrap_or(false),
                                ct
                            ),
                            EXIT_INVALID_ARGS,
                        );
                    }
                    if is_repeated {
                        let proof_ok = rec
                            .get("control")
                            .and_then(|c| c.get("effectiveness_proof"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().chars().count() >= 8)
                            .unwrap_or(false);
                        if !proof_ok {
                            return feedback_error(
                                want_json,
                                "invalid_args",
                                &format!(
                                    "Chính sách lần sửa thứ 2: '{}' đã lặp lại, đóng ở {} yêu cầu --proof <bằng chứng hiệu lực> (>= 8 ký tự) nêu rõ nếu đưa lỗi cũ quay lại thì cơ chế '{}' sẽ chặn/fail như thế nào.",
                                    if eff_rk.is_empty() { target_id.as_str() } else { eff_rk },
                                    eff_layer,
                                    ct
                                ),
                                EXIT_INVALID_ARGS,
                            );
                        }
                    }
                }
            }

            rec["status"] = Value::String(next_status.clone());
            if matches!(next_status.as_str(), "done" | "wontfix") {
                let (now_iso, _) = utc_now_iso_and_ymd();
                rec["closed_at"] = Value::String(now_iso);
            } else {
                rec["closed_at"] = Value::Null;
            }

            records[idx] = rec.clone();
            let lines: Vec<String> = records.iter().map(|r| serde_json::to_string(r).unwrap()).collect();
            if let Err(e) = atomic_write_lines(&fb_path, &lines) {
                return feedback_error(want_json, "error", &format!("Lỗi cập nhật FEEDBACK.jsonl: {e}"), EXIT_FAIL);
            }
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "triaged",
                        "record": rec
                    }))
                    .unwrap()
                );
            } else {
                println!("✔ Đã cập nhật {} -> status={}", target_id, next_status);
            }
            EXIT_OK
        }
        "list" => {
            let filter_status = status_arg.as_deref();
            let filter_layer = layer_arg.as_deref();
            let filter_source = source.as_deref();
            let filtered: Vec<Value> = records
                .into_iter()
                .filter(|r| {
                    let st_ok = match filter_status {
                        None | Some("all") => true,
                        Some(s) => r.get("status").and_then(|v| v.as_str()) == Some(s),
                    };
                    let lay_ok = match filter_layer {
                        None => true,
                        Some(l) => r.get("layer").and_then(|v| v.as_str()) == Some(l),
                    };
                    let src_ok = match filter_source {
                        None => true,
                        Some(s) => r.get("source").and_then(|v| v.as_str()) == Some(s),
                    };
                    st_ok && lay_ok && src_ok
                })
                .collect();
            if want_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "total": filtered.len(),
                        "malformed": malformed,
                        "items": filtered
                    }))
                    .unwrap()
                );
            } else {
                println!("=== Feedback Queue ({} items, malformed={}) ===", filtered.len(), malformed);
                for item in &filtered {
                    println!(
                        "  - [{}|{}] ({}) {} | layer={}",
                        item["id"].as_str().unwrap_or("?"),
                        item["status"].as_str().unwrap_or("?"),
                        item["source"].as_str().unwrap_or("?"),
                        item["symptom"].as_str().unwrap_or(""),
                        item["layer"].as_str().unwrap_or("-")
                    );
                }
            }
            EXIT_OK
        }
        "stats" => {
            let stats = compute_feedback_stats(&records, malformed);
            if want_json {
                println!("{}", serde_json::to_string_pretty(&stats).unwrap());
            } else {
                println!(
                    "=== Feedback Stats: total={} escaped={} repeat_after_done={} user_decisions_open={} promotable_keys={} ===",
                    stats["total"],
                    stats["escaped_count"],
                    stats["repeat_after_done"],
                    stats["user_decisions_open"],
                    stats["promotable_user_decision_keys"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0)
                );
            }
            EXIT_OK
        }
        _ => EXIT_INVALID_ARGS,
    }
}

pub fn compute_feedback_stats(records: &[Value], malformed: usize) -> Value {
    use std::collections::BTreeMap;
    let mut by_status: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_source: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_layer: BTreeMap<String, u64> = BTreeMap::new();
    let mut escaped_count = 0u64;
    let mut executable_done_count = 0u64;
    let mut prose_done_count = 0u64;
    let mut repeated_total = 0u64;
    let mut repeated_open_count = 0u64;
    let mut repeated_proven_done_count = 0u64;
    let mut user_corrections_open = 0u64;
    let mut user_decisions_open = 0u64;
    let mut user_decision_key_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut done_closed: BTreeMap<String, (String, String)> = BTreeMap::new();

    for r in records {
        let st = r.get("status").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
        let src = r.get("source").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
        let lay = r.get("layer").and_then(|v| v.as_str()).unwrap_or("unassigned").to_string();
        if src == "user-decision" && !matches!(st.as_str(), "done" | "wontfix") {
            user_decisions_open += 1;
            if let Some(rk) = r.get("recurrence_key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                *user_decision_key_counts.entry(rk.to_string()).or_insert(0) += 1;
            }
        }
        if src == "user-correction" && !matches!(st.as_str(), "done" | "wontfix") {
            user_corrections_open += 1;
        }
        let is_rep = r.get("repeated").and_then(|v| v.as_bool()).unwrap_or(false);
        if is_rep {
            repeated_total += 1;
            if !matches!(st.as_str(), "done" | "wontfix") {
                repeated_open_count += 1;
            } else if st == "done" {
                let ct = r.get("control").and_then(|c| c.get("type")).and_then(|v| v.as_str()).unwrap_or("");
                let has_proof = r
                    .get("control")
                    .and_then(|c| c.get("effectiveness_proof"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().chars().count() >= 8)
                    .unwrap_or(false);
                let is_exec = matches!(lay.as_str(), "L0" | "L1" | "L2" | "L3")
                    && !matches!(ct, "skill" | "rule" | "opinion" | "exemplar" | "none" | "");
                if is_exec && has_proof {
                    repeated_proven_done_count += 1;
                }
            }
        }
        *by_status.entry(st.clone()).or_insert(0) += 1;
        *by_source.entry(src).or_insert(0) += 1;
        *by_layer.entry(lay.clone()).or_insert(0) += 1;
        if r.get("escaped").and_then(|v| v.as_bool()).unwrap_or(false) {
            escaped_count += 1;
        }
        if st == "done" {
            let ct = r.get("control").and_then(|c| c.get("type")).and_then(|v| v.as_str()).unwrap_or("");
            let is_prose = lay == "L4" || matches!(ct, "skill" | "rule" | "opinion" | "exemplar" | "none" | "");
            if lay != "task-local" {
                if is_prose {
                    prose_done_count += 1;
                } else {
                    executable_done_count += 1;
                }
            }
            if let (Some(rk), Some(ca), Some(id)) = (
                r.get("recurrence_key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()),
                r.get("closed_at").and_then(|v| v.as_str()).filter(|s| !s.is_empty()),
                r.get("id").and_then(|v| v.as_str()),
            ) {
                done_closed
                    .entry(rk.to_string())
                    .and_modify(|cur| {
                        if ca < cur.0.as_str() {
                            *cur = (ca.to_string(), id.to_string());
                        }
                    })
                    .or_insert_with(|| (ca.to_string(), id.to_string()));
            }
        }
    }

    let mut repeat_after_done = 0u64;
    let mut repeat_keys = Vec::new();
    for r in records {
        if let (Some(rk), Some(at), Some(id)) = (
            r.get("recurrence_key").and_then(|v| v.as_str()).filter(|s| !s.is_empty()),
            r.get("at").and_then(|v| v.as_str()),
            r.get("id").and_then(|v| v.as_str()),
        ) {
            if let Some((closed_at, done_id)) = done_closed.get(rk) {
                if id != done_id && at > closed_at.as_str() {
                    repeat_after_done += 1;
                    if !repeat_keys.contains(&rk.to_string()) {
                        repeat_keys.push(rk.to_string());
                    }
                }
            }
        }
    }

    let promotable_user_decision_keys: Vec<String> = user_decision_key_counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .map(|(k, _)| k)
        .collect();

    json!({
        "schema_version": SCHEMA_VERSION,
        "total": records.len(),
        "malformed": malformed,
        "escaped_count": escaped_count,
        "by_status": by_status,
        "by_source": by_source,
        "by_layer": by_layer,
        "executable_done_count": executable_done_count,
        "prose_done_count": prose_done_count,
        "repeated_total": repeated_total,
        "repeated_open_count": repeated_open_count,
        "repeated_proven_done_count": repeated_proven_done_count,
        "user_corrections_open": user_corrections_open,
        "repeat_after_done": repeat_after_done,
        "repeat_after_done_keys": repeat_keys,
        "user_decisions_open": user_decisions_open,
        "promotable_user_decision_keys": promotable_user_decision_keys
    })
}

pub fn read_and_summarize_feedback(root: &Path) -> Value {
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    match read_feedback_records(&fb_path) {
        Ok((records, malformed)) => compute_feedback_stats(&records, malformed),
        Err(_) => compute_feedback_stats(&[], 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn feedback_lifecycle_validates_control_ref_and_repeat_after_done() {
        let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("cogain-fb-test-{uniq}"));
        fs::create_dir_all(tmp.join(".agent/contracts")).unwrap();
        fs::write(tmp.join(".agent/contracts/test-control.txt"), "prose").unwrap();
        fs::write(tmp.join(".agent/contracts/test-control.ts"), "export const fmt = () => {};\n").unwrap();
        let root_str = tmp.to_string_lossy().to_string();

        assert_eq!(
            run_feedback(&s(&[
                "add",
                "--source", "manual-test",
                "--symptom", "Sai currency format Bearer secret_tok",
                "--path", "frontend/app/foo.tsx",
                "--recurrence-key", "rk-currency",
                "--root", &root_str,
            ])),
            EXIT_OK
        );

        let fb_file = tmp.join(".planning/errors/FEEDBACK.jsonl");
        let raw = fs::read_to_string(&fb_file).unwrap();
        assert!(!raw.contains("secret_tok"));
        let rec: Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        let fb_id = rec["id"].as_str().unwrap().to_string();

        // Reject done when missing acceptance
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &fb_id,
                "--status", "done",
                "--layer", "L1",
                "--control-type", "abstraction",
                "--control-ref", ".agent/contracts/test-control.txt",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );

        // Reject done when control.ref does not exist
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &fb_id,
                "--status", "done",
                "--layer", "L1",
                "--control-type", "abstraction",
                "--control-ref", "does/not/exist.ts",
                "--acceptance", "cargo test",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );

        // Reject done on L1 when control.ref points to prose (.txt/.md)
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &fb_id,
                "--status", "done",
                "--layer", "L1",
                "--control-type", "abstraction",
                "--control-ref", ".agent/contracts/test-control.txt",
                "--acceptance", "cargo test",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );

        // Accept done when acceptance & executable control.ref (.ts) provided
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &fb_id,
                "--status", "done",
                "--layer", "L1",
                "--control-type", "abstraction",
                "--control-ref", ".agent/contracts/test-control.ts",
                "--acceptance", "cargo test",
                "--root", &root_str,
            ])),
            EXIT_OK
        );

        // Simulate recurrence after closed_at
        let mut lines: Vec<Value> = fs::read_to_string(&fb_file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        lines[0]["closed_at"] = Value::String("2026-01-01T00:00:00Z".to_string());
        let second = json!({
            "v": 1,
            "id": "FB-20990101-01",
            "at": "2099-01-01T00:00:00Z",
            "source": "manual-test",
            "escaped": true,
            "scope": { "paths": ["frontend/app/foo.tsx"], "archetype": null },
            "symptom": "Lặp lại lỗi cũ",
            "expected": null,
            "layer": null,
            "layer_reason": null,
            "control": null,
            "acceptance": [],
            "recurrence_key": "rk-currency",
            "status": "open",
            "closed_at": null,
            "errors_ref": null,
            "event_ref": null
        });
        lines.push(second);
        let serialized: Vec<String> = lines.iter().map(|v| serde_json::to_string(v).unwrap()).collect();
        atomic_write_lines(&fb_file, &serialized).unwrap();

        let (loaded, malformed) = read_feedback_records(&fb_file).unwrap();
        assert_eq!(malformed, 0);
        assert_eq!(loaded.len(), 2);
        assert_eq!(run_feedback(&s(&["stats", "--root", &root_str])), EXIT_OK);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn user_decision_three_tier_filter_and_promotion() {
        let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("cogain-ud-test-{uniq}"));
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("OPINION.md"), "# Test Opinion\n").unwrap();
        let root_str = tmp.to_string_lossy().to_string();

        for sym in [
            "Chốt lưu Guid? + snapshot text ngay trên SalesOrderPartnerContact",
            "User nhắc lại mẫu bảng con liên service giữ trên entity có sẵn",
        ] {
            assert_eq!(
                run_feedback(&s(&[
                    "add",
                    "--source", "user-decision",
                    "--symptom", sym,
                    "--recurrence-key", "rk-child-snapshot",
                    "--root", &root_str,
                ])),
                EXIT_OK
            );
        }

        assert_eq!(
            run_feedback(&s(&["list", "--source", "user-decision", "--root", &root_str])),
            EXIT_OK
        );

        let fb_file = tmp.join(".planning/errors/FEEDBACK.jsonl");
        let (loaded, malformed) = read_feedback_records(&fb_file).unwrap();
        assert_eq!(malformed, 0);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0]["escaped"], Value::Bool(false));

        // Path B: bản ghi thứ 2 cùng --recurrence-key phải tự động mang repeated=true
        assert_eq!(loaded[0]["repeated"], Value::Bool(false));
        assert_eq!(loaded[1]["repeated"], Value::Bool(true));

        let stats = compute_feedback_stats(&loaded, malformed);
        assert_eq!(stats["user_decisions_open"], json!(2));
        assert_eq!(stats["promotable_user_decision_keys"], json!(["rk-child-snapshot"]));

        let first_id = loaded[0]["id"].as_str().unwrap().to_string();
        // Vì cùng recurrence_key xuất hiện >= 2 lần, đóng bằng L4/opinion phải bị chặn theo chính sách lần sửa thứ 2
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &first_id,
                "--status", "done",
                "--layer", "L4",
                "--control-type", "opinion",
                "--control-ref", "OPINION.md",
                "--acceptance", "check OPINION.md",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );
        let exec_ctrl = tmp.join("tests/child_snapshot.rs");
        fs::create_dir_all(exec_ctrl.parent().unwrap()).unwrap();
        fs::write(&exec_ctrl, "#[test] fn child_snapshot_guard() {}\n").unwrap();

        // Đóng ở L2 mà trỏ --control-ref vào tệp văn bản (.md) PHẢI BỊ CHẶN kể cả khi có --proof (Zero-Prose L0-L3)
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &first_id,
                "--status", "done",
                "--layer", "L2",
                "--control-type", "property-test",
                "--control-ref", "OPINION.md",
                "--proof", "Văn bản không được phép đóng L2",
                "--acceptance", "dotnet test --filter ChildSnapshot",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );
        // Đóng ở L2 trỏ vào tệp thực thi nhưng thiếu --proof chứng minh hiệu lực vẫn phải bị chặn
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &first_id,
                "--status", "done",
                "--layer", "L2",
                "--control-type", "property-test",
                "--control-ref", "tests/child_snapshot.rs",
                "--acceptance", "dotnet test --filter ChildSnapshot",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );
        // Hạ xuống L2 property-test trỏ vào mã kiểm thử thật kèm --proof phải được chấp nhận
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &first_id,
                "--status", "done",
                "--layer", "L2",
                "--control-type", "property-test",
                "--control-ref", "tests/child_snapshot.rs",
                "--proof", "Đưa lỗi tách bảng con quay lại làm ChildSnapshot test fail ngay",
                "--acceptance", "dotnet test --filter ChildSnapshot",
                "--root", &root_str,
            ])),
            EXIT_OK
        );

        // Path A: user nói "tôi đã nhắc rồi" (dù chưa có record trước đó) -> --source user-correction --invariant <k> --repeated
        assert_eq!(
            run_feedback(&s(&[
                "add",
                "--source", "user-correction",
                "--symptom", "AI tiếp tục ghép mã với tên thay vì dùng helper chuẩn",
                "--invariant", "fe-code-name-format",
                "--repeated",
                "--root", &root_str,
            ])),
            EXIT_OK
        );
        let (loaded2, _) = read_feedback_records(&fb_file).unwrap();
        let rep_rec = loaded2.last().unwrap();
        assert_eq!(rep_rec["escaped"], Value::Bool(true));
        assert_eq!(rep_rec["repeated"], Value::Bool(true));
        assert_eq!(rep_rec["recurrence_key"], json!("fe-code-name-format"));
        let rep_id = rep_rec["id"].as_str().unwrap().to_string();
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &rep_id,
                "--status", "done",
                "--layer", "L4",
                "--control-type", "skill",
                "--control-ref", "OPINION.md",
                "--proof", "skill prose không được phép dùng cho lỗi lặp",
                "--acceptance", "updated skill",
                "--root", &root_str,
            ])),
            EXIT_INVALID_ARGS
        );
        assert_eq!(
            run_feedback(&s(&[
                "triage",
                "--id", &rep_id,
                "--status", "done",
                "--layer", "L0",
                "--control-type", "elimination",
                "--control-ref", "tests/child_snapshot.rs",
                "--proof", "Đã xóa formatter trùng lặp, caller chỉ dùng toCodeNameOption",
                "--acceptance", "removed duplicate formatter",
                "--root", &root_str,
            ])),
            EXIT_OK
        );

        let (loaded3, _) = read_feedback_records(&fb_file).unwrap();
        let stats3 = compute_feedback_stats(&loaded3, 0);
        assert_eq!(stats3["repeated_total"], json!(2));
        assert_eq!(stats3["repeated_proven_done_count"], json!(1));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tla_proven_concurrent_feedback_adds_preserve_all_records_and_unique_ids() {
        use std::collections::HashSet;
        let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("cogain-fb-conc-{uniq}"));
        fs::create_dir_all(tmp.join(".planning/errors")).unwrap();
        let root_str = tmp.to_string_lossy().to_string();

        std::thread::scope(|sc| {
            for idx in 0..8 {
                let r = root_str.clone();
                sc.spawn(move || {
                    let rc = run_feedback(&[
                        "add".to_string(),
                        "--source".to_string(),
                        "user-correction".to_string(),
                        "--symptom".to_string(),
                        format!("Concurrent symptom #{idx}"),
                        "--invariant".to_string(),
                        format!("conc-inv-{idx}"),
                        "--root".to_string(),
                        r,
                        "--quiet".to_string(),
                    ]);
                    assert_eq!(rc, EXIT_OK);
                });
            }
        });

        let fb_file = tmp.join(".planning/errors/FEEDBACK.jsonl");
        let (loaded, malformed) = read_feedback_records(&fb_file).unwrap();
        assert_eq!(malformed, 0);
        assert_eq!(loaded.len(), 8, "InvNoLostFeedback: 0 lost updates across 8 concurrent writers");
        let ids: HashSet<String> = loaded
            .iter()
            .filter_map(|r| r.get("id").and_then(|v| v.as_str()).map(String::from))
            .collect();
        assert_eq!(ids.len(), 8, "InvUniqueFeedbackIds: all 8 allocated FB-IDs must be unique");
        let _ = fs::remove_dir_all(&tmp);
    }
}

use crate::common::{resolve_target_root, EXIT_DEGRADED, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION};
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
  cogain-fast append-error append --title <t> --file <file> --root-cause <rc> --fix <fix> --prevention <prev> [--type <type>] [--severity <sev>] [--agent <agent>] [--error-message <msg>] [--status Investigating|Fixed|Deferred] [--dry-run|--apply] [--root <dir>] [--json]

Options:
  --query <kw>        Từ khóa tìm trong ERRORS.md
  --limit <n>         Số kết quả tối đa (mặc định 10)
  --error-message <m> Thông điệp lỗi / stack snippet tùy chọn
  --status <s>        Investigating (mặc định) | Fixed | Deferred
  --dry-run           Mặc định cho append: xem trước entry và kiểm trùng lặp, không ghi đĩa
  --apply             Ghi thật vào .planning/errors/ERRORS.md
  --root <dir>        Thư mục gốc checkout đích
  --json              Xuất đúng 1 JSON document ra stdout
  -h, --help          Hiển thị trợ giúp và thoát 0"
    );
}

fn redact_secrets(text: &str) -> String {
    static RE_PWD_EQ: OnceLock<Regex> = OnceLock::new();
    static RE_JSON_KEY: OnceLock<Regex> = OnceLock::new();
    static RE_KV: OnceLock<Regex> = OnceLock::new();
    static RE_PG: OnceLock<Regex> = OnceLock::new();
    static RE_TOKENS: OnceLock<Regex> = OnceLock::new();
    static RE_JWT: OnceLock<Regex> = OnceLock::new();
    static RE_AUTH: OnceLock<Regex> = OnceLock::new();

    let mut out = text.to_string();

    let re_pwd_eq = RE_PWD_EQ.get_or_init(|| Regex::new(r#"(?i)\b(Password=)([^\s;"']+)"#).unwrap());
    out = re_pwd_eq
        .replace_all(&out, |c: &regex::Captures| {
            let val = &c[2];
            if val.starts_with("[REDACTED") {
                c[0].to_string()
            } else {
                format!("{}[REDACTED]", &c[1])
            }
        })
        .to_string();

    let re_json = RE_JSON_KEY.get_or_init(|| {
        Regex::new(r#"(?i)("[A-Za-z0-9_.-]*(?:password|passwd|pwd|secret|token|api[-_]?key|private[-_]?key|credential)[A-Za-z0-9_.-]*"\s*:\s*)"(?:\\.|[^"\\])*"?"#).unwrap()
    });
    out = re_json.replace_all(&out, r#"$1"[REDACTED]""#).to_string();

    let re_kv = RE_KV.get_or_init(|| {
        Regex::new(r#"(?i)\b((?:password|passwd|pwd|api[-_]?key|client[-_]?secret|secret|token|access[-_]?token|refresh[-_]?token)\s*[:=]\s*)([^\s"'&,;}\]]+)"#).unwrap()
    });
    out = re_kv
        .replace_all(&out, |c: &regex::Captures| {
            let val = &c[2];
            if val.starts_with("[REDACTED") || val.starts_with("\"[REDACTED") {
                c[0].to_string()
            } else {
                format!("{}[REDACTED]", &c[1])
            }
        })
        .to_string();

    let re_pg = RE_PG.get_or_init(|| Regex::new(r#"(?i)\bpostgres(?:ql)?://[^\s"'<>]+"#).unwrap());
    out = re_pg.replace_all(&out, "postgresql://[REDACTED]").to_string();

    let re_tokens = RE_TOKENS.get_or_init(|| {
        Regex::new(r"\b(?:glpat-[A-Za-z0-9_-]{10,}|ghp_[A-Za-z0-9]{10,}|github_pat_[A-Za-z0-9_]{10,}|sk-[A-Za-z0-9]{10,}|AKIA[0-9A-Z]{16})\b").unwrap()
    });
    out = re_tokens.replace_all(&out, "[REDACTED]").to_string();

    let re_jwt = RE_JWT.get_or_init(|| Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{6,}\b").unwrap());
    out = re_jwt.replace_all(&out, "[REDACTED_JWT]").to_string();

    let re_auth = RE_AUTH.get_or_init(|| Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+").unwrap());
    out = re_auth.replace_all(&out, "$1 [REDACTED]").to_string();
    out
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
    let mut fix: Option<String> = None;
    let mut prevention: Option<String> = None;
    let mut status = "Investigating".to_string();
    let mut apply = false;
    let mut root_arg: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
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
    entry_lines.push(format!("- **Fix Applied**: {}", sanitize_inline_field(&fix.unwrap())));
    entry_lines.push(format!("- **Prevention**: {}", sanitize_inline_field(&prevention.unwrap())));
    entry_lines.push(format!("- **Status**: {}", sanitize_inline_field(&status)));
    entry_lines.push(String::new());
    let entry = entry_lines.join("\n");

    let promote = if !related.is_empty() {
        Some(format!(
            "Phát hiện {} entry trùng file/tiêu đề trước đó -> cân nhắc đề xuất nâng lên R10 hoặc skill trong phiên /upgrade-agent.",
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
            "scope": { "mode": "append", "apply": apply, "target": ".planning/errors/ERRORS.md" },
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

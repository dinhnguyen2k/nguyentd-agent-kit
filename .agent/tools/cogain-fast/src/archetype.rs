use crate::common::{
    collect_files, resolve_target_root, to_posix_rel, EXIT_DEGRADED, EXIT_FAIL,
    EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn print_help() {
    println!(
        "Cogain Screen Archetype & Invariant Auditor CLI (Rust, chỉ đọc)

Cách dùng:
  cogain-fast audit-archetype list [--json]
  cogain-fast audit-archetype info --archetype <name> [--json]
  cogain-fast audit-archetype audit --paths <p1,p2> [--root <dir>] [--json]

Options:
  --archetype <name>  crud-list | document-child-sync-form | payroll-period-report | hr-confirm
  --paths <csv>       Danh sách tệp/thư mục cần rà 5 bất biến Cogain
  --root <dir>        Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json              Xuất đúng 1 JSON document ra stdout
  -h, --help          Hiển thị trợ giúp và thoát 0"
    );
}

fn audit_file_invariants(rel: &str, text: &str) -> Vec<Value> {
    static CREATOR_RE: OnceLock<Regex> = OnceLock::new();
    static CUSTOM_TABLE_RE: OnceLock<Regex> = OnceLock::new();
    static ACTIONS_COL_RE: OnceLock<Regex> = OnceLock::new();
    static ROW_ACTIONS_RE: OnceLock<Regex> = OnceLock::new();
    static TABLE_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static LOADING_FETCHING_RE: OnceLock<Regex> = OnceLock::new();
    static RESIZABLE_RE: OnceLock<Regex> = OnceLock::new();
    static REPLACE_CALL_RE: OnceLock<Regex> = OnceLock::new();
    static EMPTY_REPLACE_RE: OnceLock<Regex> = OnceLock::new();
    static HR_CONFIRMED_RE: OnceLock<Regex> = OnceLock::new();
    static EWORKITEM_CLOSED_RE: OnceLock<Regex> = OnceLock::new();
    static PAYROLL_HELPER_RE: OnceLock<Regex> = OnceLock::new();
    static STATELESS_VALIDATION_RE: OnceLock<Regex> = OnceLock::new();

    let mut findings = Vec::new();
    if rel.ends_with(".ts") || rel.ends_with(".tsx") {
        let creator_re = CREATOR_RE.get_or_init(|| Regex::new(r"CreatorSelector|useRefDocSelector").unwrap());
        if creator_re.is_match(text) && (!text.contains("createdById") || !text.contains("createdOrganizationId")) {
            findings.push(json!({
                "file": rel,
                "rule": "creator-signature-parity",
                "severity": "major",
                "message": "Dùng CreatorSelector/useRefDocSelector nhưng thiếu createdById hoặc createdOrganizationId."
            }));
        }

        let ct_re = CUSTOM_TABLE_RE.get_or_init(|| Regex::new(r"CustomTable").unwrap());
        let act_re = ACTIONS_COL_RE.get_or_init(|| Regex::new(r#"id\s*:\s*['"]actions['"]"#).unwrap());
        let ra_re = ROW_ACTIONS_RE.get_or_init(|| Regex::new(r"rowActions\s*=").unwrap());
        if ct_re.is_match(text) && act_re.is_match(text) && !ra_re.is_match(text) {
            findings.push(json!({
                "file": rel,
                "rule": "crud-row-actions",
                "severity": "minor",
                "message": "CustomTable đang dựng cột id: 'actions' thủ công thay vì prop rowActions."
            }));
        }

        let tt_re = TABLE_TAG_RE.get_or_init(|| Regex::new(r"CustomTable|ReportDetailTable").unwrap());
        let lf_re = LOADING_FETCHING_RE.get_or_init(|| {
            Regex::new(r"(?s)<(?:CustomTable|ReportDetailTable)\b[^>]*loading=\{[^}]*\.isFetching\b").unwrap()
        });
        if tt_re.is_match(text) && lf_re.is_match(text) {
            findings.push(json!({
                "file": rel,
                "rule": "table-loading-uses-isfetching",
                "severity": "major",
                "message": "Truyền .isFetching vào prop loading (nên tách loading={q.isLoading} fetching={q.isFetching} hoặc dùng skill:codemod)."
            }));
        }

        let res_re = RESIZABLE_RE.get_or_init(|| Regex::new(r"ResizableWrapTable").unwrap());
        let rep_re = REPLACE_CALL_RE.get_or_init(|| Regex::new(r"\.replace\s*\(\s*[a-zA-Z0-9_]+").unwrap());
        let emp_rep_re = EMPTY_REPLACE_RE.get_or_init(|| Regex::new(r"\.replace\s*\(\s*\[\s*\]\s*\)").unwrap());
        if res_re.is_match(text) && rep_re.is_match(text) && !emp_rep_re.is_match(text) {
            findings.push(json!({
                "file": rel,
                "rule": "field-array-replace-warning",
                "severity": "minor",
                "message": "Phát hiện replace(...) gần ResizableWrapTable; dùng insert/remove cho thao tác hàng để giữ field.id."
            }));
        }
    } else if rel.ends_with(".cs") {
        let hrc_re = HR_CONFIRMED_RE.get_or_init(|| Regex::new(r"HrConfirmedDate\s*=").unwrap());
        let closed_re = EWORKITEM_CLOSED_RE.get_or_init(|| Regex::new(r"EWorkItemStatus\.Closed").unwrap());
        if hrc_re.is_match(text) && !closed_re.is_match(text) {
            findings.push(json!({
                "file": rel,
                "rule": "hr-confirm-closed-guard",
                "severity": "blocker",
                "message": "Gán HrConfirmedDate nhưng thiếu kiểm tra EWorkItemStatus.Closed."
            }));
        }

        let helper_re = PAYROLL_HELPER_RE
            .get_or_init(|| Regex::new(r"GetClosedWorkItemIdsAsync|TryResolvePayrollPeriod").unwrap());
        if rel.to_lowercase().contains("payrollreport")
            && rel.ends_with("Service.cs")
            && !helper_re.is_match(text)
        {
            findings.push(json!({
                "file": rel,
                "rule": "payroll-period-helper",
                "severity": "major",
                "message": "PayrollReportService chưa tham chiếu PayrollReportQueryHelper (TryResolvePayrollPeriod / GetClosedWorkItemIdsAsync)."
            }));
        }

        if rel.starts_with("backend/src/Services/") {
            let fname = Path::new(rel).file_name().and_then(|s| s.to_str()).unwrap_or("");
            if let Some(stem) = fname.strip_suffix(".cs") {
                if let Some((_, suffix)) = stem.split_once("Service.") {
                    if !suffix.is_empty()
                        && !matches!(suffix, "Method" | "Import" | "Export" | "Excel" | "Print")
                    {
                        findings.push(json!({
                            "file": rel,
                            "rule": "partial-service-suffix",
                            "severity": "major",
                            "message": format!("File partial Service '.{suffix}.cs' nằm ngoài whitelist (.Method, .Import, .Export, .Excel, .Print); nên gộp vào file Service chính chia #region.")
                        }));
                    }
                }
                if fname.contains("Service") && !fname.ends_with("PrintService.cs") {
                    let val_re = STATELESS_VALIDATION_RE.get_or_init(|| {
                        Regex::new(r"ExceedsLength\s*\(|IsDateBeforeMin\s*\(|Enum\.IsDefined\s*\(|string\.IsNullOrWhiteSpace\s*\(\s*dto\.|Validator\.TryValidateObject\s*\(").unwrap()
                    });
                    let manual_hits = val_re.find_iter(text).count();
                    if manual_hits >= 3 {
                        findings.push(json!({
                            "file": rel,
                            "rule": "stateless-validation-in-service",
                            "severity": "major",
                            "message": format!("Phát hiện {manual_hits} đoạn stateless DTO validation thủ công trong Service; nên đưa vào AbstractValidator<TDto> trong <Service>.Services/Validation/.")
                        }));
                    }
                }
            }
        }
    }
    findings
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }

    let want_json = args.iter().any(|a| a == "--json");
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        let msg = "Subcommand không hợp lệ ''. Cần: list | info | audit";
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": msg, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {msg}");
        }
        return EXIT_INVALID_ARGS;
    };

    if !matches!(cmd, "list" | "info" | "audit") {
        let msg = format!("Subcommand không hợp lệ '{cmd}'. Cần: list | info | audit");
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": msg, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {msg}");
        }
        return EXIT_INVALID_ARGS;
    }

    let mut archetype_arg: Option<String> = None;
    let mut paths_arg: Vec<String> = Vec::new();
    let mut root_arg: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--archetype" if i + 1 < args.len() => {
                i += 1;
                archetype_arg = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--paths" if i + 1 < args.len() => {
                i += 1;
                for p in args[i].split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    paths_arg.push(p.to_string());
                }
            }
            other => {
                let msg = format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}");
                if want_json {
                    println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": msg, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
                } else {
                    eprintln!("✖ {msg}");
                }
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    if cmd == "info" && archetype_arg.is_none() {
        let msg = "Thiếu --archetype <name>.";
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": msg, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {msg}");
        }
        return EXIT_INVALID_ARGS;
    }
    if cmd == "audit" && paths_arg.is_empty() {
        let msg = "Thiếu --paths <p1,p2>.";
        if want_json {
            println!("{}", serde_json::to_string_pretty(&json!({ "schema_version": SCHEMA_VERSION, "status": "invalid_args", "error": msg, "scope": {}, "findings": [], "changes": [], "skipped": [], "verification": { "status": "not_run" } })).unwrap());
        } else {
            eprintln!("✖ {msg}");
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

    if cmd == "list" || cmd == "info" {
        let ex_path = root.join(".agent/contracts/archetype-exemplars.json");
        if !ex_path.exists() {
            eprintln!("✖ Thiếu {}", ex_path.display());
            return EXIT_DEGRADED;
        }
        let Ok(raw) = fs::read_to_string(&ex_path) else {
            return EXIT_DEGRADED;
        };
        let Ok(data) = serde_json::from_str::<Value>(&raw) else {
            return EXIT_DEGRADED;
        };
        let archetypes_obj = data.get("archetypes").and_then(|v| v.as_object());
        let global_inv = data
            .get("global_state_invariants")
            .or_else(|| data.get("global_invariants"))
            .cloned()
            .unwrap_or_else(|| json!([]));

        if cmd == "list" {
            let names: Vec<String> = archetypes_obj
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "ok",
                    "scope": { "mode": "list" },
                    "findings": [{ "archetypes": names, "global_invariants": global_inv }],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "contract_read" }
                }))
                .unwrap()
            );
            return EXIT_OK;
        }

        let arch_name = archetype_arg.unwrap();
        let Some(item) = archetypes_obj.and_then(|m| m.get(&arch_name)).cloned() else {
            let valid = archetypes_obj
                .map(|m| m.keys().cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            eprintln!("✖ Không có archetype '{arch_name}'. Hợp lệ: {valid}");
            return EXIT_INVALID_ARGS;
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "status": "ok",
                "scope": { "mode": "info", "archetype": arch_name },
                "findings": [{ "archetype": item, "global_invariants": global_inv }],
                "changes": [],
                "skipped": [],
                "verification": { "status": "contract_read" }
            }))
            .unwrap()
        );
        return EXIT_OK;
    }

    let mut files_set: BTreeSet<PathBuf> = BTreeSet::new();
    for raw in &paths_arg {
        let abs = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            root.join(raw)
        };
        if !abs.exists() {
            continue;
        }
        for f in collect_files(&abs, &[".ts", ".tsx", ".cs"], false) {
            files_set.insert(f);
        }
    }
    let files: Vec<PathBuf> = files_set.into_iter().collect();
    let per_file: Vec<Vec<Value>> = files
        .par_iter()
        .filter_map(|f| {
            let rel = to_posix_rel(&root, f);
            let txt = fs::read_to_string(f).ok()?;
            Some(audit_file_invariants(&rel, &txt))
        })
        .collect();
    let findings: Vec<Value> = per_file.into_iter().flatten().collect();

    let has_blocker = findings
        .iter()
        .any(|f| f.get("severity").and_then(|v| v.as_str()) == Some("blocker"));
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "schema_version": SCHEMA_VERSION,
            "status": if has_blocker { "fail" } else { "ok" },
            "scope": { "mode": "audit", "paths": paths_arg, "files_scanned": files.len() },
            "findings": findings,
            "changes": [],
            "skipped": [],
            "verification": { "status": "static_invariant_audit" }
        }))
        .unwrap()
    );
    if has_blocker { EXIT_FAIL } else { EXIT_OK }
}

use crate::common::{
    redact_secrets, resolve_target_root, EXIT_DEGRADED, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
    EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use crate::measure::summarize;
use regex::Regex;
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

const MAX_LIMIT: usize = 100;
const DEFAULT_LIMIT: usize = 20;
const MAX_EXPLAIN_RUNS: usize = 30;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 5000;
pub const PG_CONNECT_TIMEOUT_SECS: &str = "3";
const TCP_PREFLIGHT_TIMEOUT_MS: u64 = 2500;
const TCP_BREAKER_TTL_SECS: u64 = 60;

fn sensitive_col_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:password|passwd|pwd|secret|token|hash|salt|apikey|api_key|credential|private_key|refresh_token)").unwrap()
    })
}

fn identifier_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap())
}

fn argv_secret_flag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^--?(?:password|pass|pwd|conn|connection|connection-string|uri|url)(?:=|$)").unwrap()
    })
}

fn argv_pg_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bpostgres(?:ql)?://[^/\s]+:[^/\s]+@").unwrap())
}

fn argv_pgpassword_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bPGPASSWORD\s*=").unwrap())
}

fn control_char_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\x00-\x08\x0b\x0c\x0d\x0e-\x1f\x7f]").unwrap())
}

fn e_string_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|[^A-Za-z0-9_$])[eE]'").unwrap())
}

fn u_escape_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?:^|[^A-Za-z0-9_$])[uU]&['"]"#).unwrap())
}

fn forbidden_kw_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:INSERT|UPDATE|DELETE|MERGE|TRUNCATE|CREATE|ALTER|DROP|GRANT|REVOKE|COPY|CALL|DO|SET|COMMIT|ROLLBACK|BEGIN|ABORT|START|TRANSACTION|WORK|ISOLATION|SAVEPOINT|RELEASE|SECURITY|EXPLAIN|VACUUM|REINDEX|CLUSTER|LOCK|PREPARE|EXECUTE|DEALLOCATE|LISTEN|NOTIFY|UNLISTEN|DISCARD|RESET)\b").unwrap()
    })
}

fn forbidden_fn_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:pg_sleep|pg_read_file|pg_read_binary_file|pg_ls_dir|pg_ls_logdir|pg_ls_waldir|pg_ls_tmpdir|pg_ls_archive_statusdir|pg_stat_file|pg_stat_reset(?:_shared|_single_table_counters|_single_function_counters)?|pg_notify|lo_import|lo_export|lo_open|lo_creat|lo_create|lo_unlink|loread|lowrite|lo_get|lo_put|dblink(?:_[a-z0-9_]+)?|pg_terminate_backend|pg_cancel_backend|pg_reload_conf|pg_rotate_logfile|set_config|pg_advisory_lock(?:_shared)?|pg_advisory_xact_lock(?:_shared)?|pg_try_advisory_lock(?:_shared)?|pg_try_advisory_xact_lock(?:_shared)?|query_to_xml|query_to_json|query_to_xmlschema|table_to_xml(?:schema|andxmlschema)?|cursor_to_xml(?:schema)?|database_to_xml(?:schema|andxmlschema)?)\b").unwrap()
    })
}

fn leading_explain_ok_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:SELECT|WITH|VALUES)\b").unwrap())
}

fn leading_query_ok_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:SELECT|WITH|VALUES|SHOW)\b").unwrap())
}

fn prod_host_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)prod|production|rds\.amazonaws|azure\.com").unwrap())
}

fn line_backslash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*\\").unwrap())
}

fn nondev_write_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|_|-)(?:pre_?uat|mt_?uat|uat|staging|prod|production)(?:$|_|-)|\bpg-uat\b|rds\.amazonaws|azure\.com").unwrap()
    })
}

fn dev_exec_meta_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\\(?:!|copy\b|gexec\b|ir?\b|o\b|s\b|w\b|setenv\b|cd\b)").unwrap()
    })
}

fn dev_exec_forbidden_ddl_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:DROP\s+(?:DATABASE|SCHEMA|TABLE|ROLE|USER|EXTENSION|TRIGGER|FUNCTION|VIEW)|TRUNCATE|(?:ALTER|CREATE)\s+(?:ROLE|USER|SYSTEM|DATABASE|EXTENSION)|GRANT|REVOKE)\b").unwrap()
    })
}

fn dev_exec_copy_program_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bCOPY\b[^\n;]*\bPROGRAM\b").unwrap())
}

fn dev_exec_unqualified_delete_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)\bDELETE\s+FROM\s+[\w."]+(?:\s*\.\s*[\w."]+)?\s*(?:;|$)"#).unwrap()
    })
}

fn dev_exec_forbidden_fn_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:pg_read_file|pg_read_binary_file|pg_ls_dir|pg_ls_logdir|pg_ls_waldir|pg_ls_tmpdir|pg_ls_archive_statusdir|pg_stat_file|lo_import|lo_export|dblink(?:_[a-z0-9_]+)?|pg_terminate_backend|pg_cancel_backend|pg_reload_conf|pg_rotate_logfile|set_config)\b").unwrap()
    })
}

fn dev_exec_leading_tx_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:BEGIN|START\s+TRANSACTION)\b").unwrap())
}

struct Options {
    command: String,
    service: Option<String>,
    env_pg: bool,
    schema: String,
    table: Option<String>,
    sql: Option<String>,
    analyze: bool,
    runs: usize,
    limit: usize,
    root: Option<String>,
    json: bool,
}

#[derive(Default)]
struct PgConn {
    host: String,
    port: String,
    database: String,
    user: String,
    password: String,
}

fn print_help() {
    println!(
        "Cogain PostgreSQL Read-Only Inspector CLI (chống R5-secret-inline)

Cách dùng:
  cogain-fast pg-readonly <subcommand> [options]

Subcommands:
  tables       Liệt kê bảng trong schema (mặc định public)
  columns      Liệt kê cột, kiểu dữ liệu, nullable của --table
  indexes      Liệt kê index của --table
  constraints  Liệt kê PK/UK/FK/CHECK của --table
  sample       Xem tối đa --limit dòng (<=100) của --table (tự redact cột nhạy cảm)
  explain      Chạy EXPLAIN (FORMAT JSON) cho câu SELECT/WITH an toàn
  query        Chạy câu SELECT/WITH/VALUES/SHOW đơn lẻ trong giao dịch READ ONLY (timeout 5s)

Options:
  --service <Name>   Service BE (vd: ServiceDesk, MasterData, HR, ERP, CRM, WorkFlow)
                     Đọc appsettings.Development.json (chỉ dev/local; không nhận password qua argv)
  --env-pg           Dùng PGHOST/PGPORT/PGDATABASE/PGUSER/PGSERVICE/.pgpass sẵn có
  --env preuat       Đọc DB preuat của --service <Name> (vd: --service HR): tự đặt PGSERVICE/PGDATABASE=<name>_preuat,
                     host/port lấy từ hồ sơ ~/.pg_service.conf (loại PGHOST/PGPORT/PGHOSTADDR kế thừa)
  --schema <name>    Schema PostgreSQL (mặc định: public)
  --table <name>     Tên bảng (bắt buộc cho columns/indexes/constraints/sample)
  --sql \"<SELECT>\"   Câu truy vấn đơn lẻ (cấm ';', lệnh '\\\\', DML/DDL)
  --analyze          Chỉ cho explain: chạy EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
  --runs <1..30>     Chỉ cho explain --analyze: chạy N lần, bỏ lượt đầu, in phân vị Execution/Planning Time
  --limit <1..100>   Giới hạn số dòng trả về (mặc định 20, tối đa 100)
  --root <dir>       Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json             Xuất đúng 1 JSON document ra stdout
  -h, --help         Hiển thị trợ giúp và thoát 0"
    );
}

fn emit(json_mode: bool, payload: &Value, code: i32) -> i32 {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(payload).unwrap_or_default());
    } else if let Some(err) = payload.get("error").and_then(|v| v.as_str()) {
        eprintln!("✖ {err}");
    } else {
        println!("{}", serde_json::to_string_pretty(payload).unwrap_or_default());
    }
    code
}

fn err_payload(status: &str, error: &str, scope: Value, verification: &str) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "status": status,
        "error": error,
        "scope": scope,
        "findings": [],
        "changes": [],
        "skipped": [],
        "verification": { "status": verification }
    })
}

fn parse_args(args: &[String]) -> Result<Option<Options>, (String, i32)> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }
    for raw in args {
        if argv_secret_flag_re().is_match(raw)
            || argv_pg_url_re().is_match(raw)
            || argv_pgpassword_re().is_match(raw)
        {
            return Err((
                "Permission Denied (R5): cấm truyền credential/connection string qua argv. Hãy dùng --service hoặc ~/.pgpass.".to_string(),
                EXIT_POLICY_DENY,
            ));
        }
    }
    let command = args.first().map(|s| s.as_str()).unwrap_or("");
    if !matches!(
        command,
        "tables" | "columns" | "indexes" | "constraints" | "sample" | "explain" | "query"
    ) {
        return Err((
            format!("Subcommand không hợp lệ '{command}'. Hợp lệ: tables, columns, indexes, constraints, sample, explain, query"),
            EXIT_INVALID_ARGS,
        ));
    }

    let mut opts = Options {
        command: command.to_string(),
        service: env::var("COGAIN_PG_SERVICE").ok().filter(|s| !s.is_empty()),
        env_pg: false,
        schema: "public".to_string(),
        table: None,
        sql: None,
        analyze: false,
        runs: 1,
        limit: DEFAULT_LIMIT,
        root: None,
        json: false,
    };

    let mut preuat = false;
    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--json" => opts.json = true,
            "--env-pg" => opts.env_pg = true,
            "--analyze" => opts.analyze = true,
            "--env" if i + 1 < args.len() && args[i + 1] == "preuat" => {
                i += 1;
                preuat = true;
            }
            "--service" if i + 1 < args.len() => {
                i += 1;
                opts.service = Some(args[i].clone());
            }
            "--schema" if i + 1 < args.len() => {
                i += 1;
                opts.schema = args[i].clone();
            }
            "--table" if i + 1 < args.len() => {
                i += 1;
                opts.table = Some(args[i].clone());
            }
            "--sql" if i + 1 < args.len() => {
                i += 1;
                opts.sql = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                opts.root = Some(args[i].clone());
            }
            "--runs" if i + 1 < args.len() => {
                i += 1;
                let n: usize = args[i].parse().unwrap_or(0);
                if n < 1 || n > MAX_EXPLAIN_RUNS {
                    return Err((
                        format!("--runs phải là số nguyên 1..{MAX_EXPLAIN_RUNS}."),
                        EXIT_INVALID_ARGS,
                    ));
                }
                opts.runs = n;
            }
            "--limit" if i + 1 < args.len() => {
                i += 1;
                let n: usize = args[i].parse().unwrap_or(0);
                if n < 1 || n > MAX_LIMIT {
                    return Err((
                        format!("--limit phải là số nguyên 1..{MAX_LIMIT}."),
                        EXIT_INVALID_ARGS,
                    ));
                }
                opts.limit = n;
            }
            _ => {
                return Err((
                    format!("Tham số không hợp lệ hoặc thiếu giá trị: {arg}"),
                    EXIT_INVALID_ARGS,
                ));
            }
        }
        i += 1;
    }

    if !identifier_re().is_match(&opts.schema) {
        return Err((
            format!("Tên schema không hợp lệ: {}", opts.schema),
            EXIT_INVALID_ARGS,
        ));
    }
    if matches!(command, "columns" | "indexes" | "constraints" | "sample") {
        let valid = opts
            .table
            .as_deref()
            .map(|t| identifier_re().is_match(t))
            .unwrap_or(false);
        if !valid {
            return Err((
                format!("Subcommand '{command}' yêu cầu --table <identifier hợp lệ>."),
                EXIT_INVALID_ARGS,
            ));
        }
    }
    if matches!(command, "explain" | "query") {
        let valid = opts.sql.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false);
        if !valid {
            return Err((
                format!("Subcommand '{command}' yêu cầu --sql \"<SELECT ...>\"."),
                EXIT_INVALID_ARGS,
            ));
        }
    }
    if opts.runs > 1 && (command != "explain" || !opts.analyze) {
        return Err((
            "--runs > 1 chỉ dùng với explain --analyze (đo Execution Time).".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    if preuat {
        let profile = opts.service.as_deref().map(str::to_ascii_lowercase).filter(|s| identifier_re().is_match(s));
        let Some(profile) = profile else {
            return Err(("--env preuat yêu cầu --service <Name> hợp lệ (vd: --service HR).".to_string(), EXIT_INVALID_ARGS));
        };
        let target = format!("{profile}_preuat");
        // Hồ sơ PG quyết định host/port; xóa biến kế thừa để không lệch đích (dev-data-seed §5.1).
        for k in ["PGHOSTADDR", "PGHOST", "PGPORT"] {
            env::remove_var(k);
        }
        env::set_var("PGSERVICE", &target);
        env::set_var("PGDATABASE", &target);
        opts.env_pg = true;
    }
    if !opts.env_pg && opts.service.is_none() {
        return Err((
            "Cần truyền --service <Service>, --env-pg hoặc --env preuat --service <Name>.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    Ok(Some(opts))
}

fn strip_quoted_and_comments(sql: &str) -> Result<String, String> {
    if control_char_re().is_match(sql) {
        return Err("Policy Denied: cấm \\r hoặc ký tự điều khiển trong SQL.".to_string());
    }
    if e_string_re().is_match(sql) {
        return Err("Policy Denied: cấm chuỗi escape E'...' trong pg-readonly.".to_string());
    }
    if u_escape_re().is_match(sql) {
        return Err("Policy Denied: cấm chuỗi/định danh Unicode U&'...' / U&\"...\" trong pg-readonly.".to_string());
    }

    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' && chars[i] != '\r' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            let mut depth = 1usize;
            i += 2;
            while i < chars.len() && depth > 0 {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return Err("Policy Denied: block comment /* ... */ chưa đóng.".to_string());
            }
            out.push(' ');
            continue;
        }
        if ch == '\'' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '\'' && chars.get(i + 1) == Some(&'\'') {
                    i += 2;
                } else if chars[i] == '\'' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            if !closed {
                return Err("Policy Denied: chuỗi '...' chưa đóng.".to_string());
            }
            out.push_str(" '' ");
            continue;
        }
        if ch == '"' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '"' && chars.get(i + 1) == Some(&'"') {
                    i += 2;
                } else if chars[i] == '"' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            if !closed {
                return Err("Policy Denied: định danh \"...\" chưa đóng.".to_string());
            }
            out.push_str(" \"\" ");
            continue;
        }
        if ch == '$' {
            return Err(
                "Policy Denied: cấm ký tự '$' (dollar-quoting / $tag$) trong pg-readonly."
                    .to_string(),
            );
        }
        out.push(ch);
        i += 1;
    }
    Ok(out)
}

fn has_balanced_parens(stripped: &str) -> bool {
    let mut depth = 0isize;
    for ch in stripped.chars() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    depth == 0
}

fn validate_safe_sql(sql_text: &str, allow_explain_only: bool) -> Result<(String, String), (String, i32)> {
    let trimmed = sql_text.trim();
    if trimmed.is_empty() {
        return Err(("SQL rỗng.".to_string(), EXIT_INVALID_ARGS));
    }
    let stripped = strip_quoted_and_comments(trimmed).map_err(|e| (e, EXIT_POLICY_DENY))?;
    if stripped.contains(';') {
        return Err((
            "Policy Denied: cấm dấu ';' hoặc nhiều câu SQL trong một lệnh.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if stripped.contains('\\') || line_backslash_re().is_match(trimmed) {
        return Err((
            "Policy Denied: cấm backslash / meta-command '\\...' của psql.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if !has_balanced_parens(&stripped) {
        return Err((
            "Policy Denied: dấu ngoặc () trong SQL không cân bằng.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if forbidden_fn_re().is_match(&stripped) || forbidden_fn_re().is_match(trimmed) {
        return Err((
            "Policy Denied: hàm hệ thống nhạy cảm không được phép.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if forbidden_kw_re().is_match(&stripped) {
        return Err((
            "Policy Denied: chỉ cho phép truy vấn đọc (cấm DML/DDL/SET/DO/COPY).".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    let lead = stripped.trim().to_string();
    if allow_explain_only {
        if !leading_explain_ok_re().is_match(&lead) {
            return Err((
                "Policy Denied: explain chỉ nhận câu SELECT, WITH hoặc VALUES.".to_string(),
                EXIT_POLICY_DENY,
            ));
        }
    } else if !leading_query_ok_re().is_match(&lead) {
        return Err((
            "Policy Denied: query chỉ nhận câu SELECT, WITH, VALUES hoặc SHOW.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    Ok((trimmed.to_string(), lead))
}

fn parse_connection_string(conn_str: &str) -> PgConn {
    let mut parts = std::collections::HashMap::new();
    for segment in conn_str.split(';') {
        if let Some(idx) = segment.find('=') {
            if idx > 0 {
                let k = segment[..idx].trim().to_ascii_lowercase();
                let v = segment[idx + 1..].trim().to_string();
                parts.insert(k, v);
            }
        }
    }
    let pick = |keys: &[&str], fallback: &str| -> String {
        for &k in keys {
            if let Some(v) = parts.get(k) {
                if !v.is_empty() {
                    return v.clone();
                }
            }
        }
        fallback.to_string()
    };
    PgConn {
        host: pick(&["host", "server", "data source"], "localhost"),
        port: pick(&["port"], "5432"),
        database: pick(&["database", "initial catalog"], ""),
        user: pick(&["username", "user id", "uid"], ""),
        password: pick(&["password", "pwd"], ""),
    }
}

fn find_dev_connection_config(target_root: &Path, service_name: &str) -> Result<(PgConn, String), (String, i32)> {
    let services_root = target_root.join("backend").join("src").join("Services");
    if !services_root.exists() {
        return Err((
            format!("Không tìm thấy thư mục {}", services_root.display()),
            EXIT_DEGRADED,
        ));
    }
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let normalized_target = norm(service_name);
    let mut dir_names = Vec::new();
    let mut matched_dir = None;
    if let Ok(entries) = fs::read_dir(&services_root) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_string_lossy().to_string();
                if norm(&name) == normalized_target {
                    matched_dir = Some(entry.path());
                }
                dir_names.push(name);
            }
        }
    }
    let Some(svc_dir) = matched_dir else {
        return Err((
            format!(
                "Service '{service_name}' không khớp thư mục nào trong backend/src/Services ({})",
                dir_names.join(", ")
            ),
            EXIT_INVALID_ARGS,
        ));
    };

    let mut api_dir = None;
    if let Ok(entries) = fs::read_dir(&svc_dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.ends_with(".API") {
                    api_dir = Some(entry.path());
                    break;
                }
            }
        }
    }
    let Some(api_dir) = api_dir else {
        return Err((
            format!("Không tìm thấy dự án *.API trong {}", svc_dir.display()),
            EXIT_DEGRADED,
        ));
    };
    let dev_json = api_dir.join("appsettings.Development.json");
    let base_json = api_dir.join("appsettings.json");
    let config_path = if dev_json.exists() {
        dev_json
    } else if base_json.exists() {
        base_json
    } else {
        return Err((
            format!(
                "Không tìm thấy {} hoặc {}",
                dev_json.display(),
                base_json.display()
            ),
            EXIT_DEGRADED,
        ));
    };
    let text = fs::read_to_string(&config_path)
        .map_err(|e| (format!("Không đọc được {}: {e}", config_path.display()), EXIT_DEGRADED))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|e| (format!("Không đọc được {}: {e}", config_path.display()), EXIT_DEGRADED))?;
    let cs = raw.get("ConnectionStrings").and_then(|v| v.as_object());
    let conn_value = cs.and_then(|map| {
        map.get("DefaultConnection")
            .or_else(|| map.get("Default"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                map.values().find_map(|v| {
                    v.as_str().filter(|s| {
                        let lo = s.to_ascii_lowercase();
                        lo.contains("host=") || lo.contains("server=")
                    })
                })
            })
    });
    let Some(conn_str) = conn_value else {
        return Err((
            format!("Không thấy ConnectionStrings trong {}", config_path.display()),
            EXIT_DEGRADED,
        ));
    };
    let parsed = parse_connection_string(conn_str);
    if prod_host_re().is_match(&parsed.host) {
        return Err((
            format!(
                "Policy Denied: từ chối host có dấu hiệu production ('{}')",
                parsed.host
            ),
            EXIT_POLICY_DENY,
        ));
    }
    Ok((parsed, config_path.display().to_string()))
}

fn redact_json_value(val: Value) -> Value {
    match val {
        Value::Array(items) => Value::Array(items.into_iter().map(redact_json_value).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if sensitive_col_re().is_match(&k) && !v.is_null() {
                    out.insert(k, Value::String("[REDACTED]".to_string()));
                } else {
                    out.insert(k, redact_json_value(v));
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn build_sql_for_command(opts: &Options) -> Result<(String, bool), (String, i32)> {
    let schema_lit = format!("'{}'", opts.schema);
    let table_lit = format!("'{}'", opts.table.as_deref().unwrap_or(""));
    match opts.command.as_str() {
        "tables" => Ok((
            format!(
                "SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = {schema_lit} ORDER BY table_name LIMIT {}",
                opts.limit
            ),
            false,
        )),
        "columns" => Ok((
            format!(
                "SELECT ordinal_position, column_name, data_type, is_nullable, column_default FROM information_schema.columns WHERE table_schema = {schema_lit} AND table_name = {table_lit} ORDER BY ordinal_position LIMIT {MAX_LIMIT}"
            ),
            false,
        )),
        "indexes" => Ok((
            format!(
                "SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = {schema_lit} AND tablename = {table_lit} ORDER BY indexname LIMIT {MAX_LIMIT}"
            ),
            false,
        )),
        "constraints" => Ok((
            format!(
                "SELECT con.conname AS constraint_name, con.contype AS constraint_type, pg_get_constraintdef(con.oid) AS definition FROM pg_constraint con JOIN pg_class rel ON rel.oid = con.conrelid JOIN pg_namespace nsp ON nsp.oid = rel.relnamespace WHERE nsp.nspname = {schema_lit} AND rel.relname = {table_lit} ORDER BY con.conname LIMIT {MAX_LIMIT}"
            ),
            false,
        )),
        "sample" => Ok((
            format!(
                "SELECT * FROM \"{}\".\"{}\" LIMIT {}",
                opts.schema,
                opts.table.as_deref().unwrap_or(""),
                opts.limit
            ),
            false,
        )),
        "explain" => {
            let (sql, _) = validate_safe_sql(opts.sql.as_deref().unwrap_or(""), true)?;
            let mode = if opts.analyze {
                "ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON"
            } else {
                "FORMAT JSON"
            };
            // Nhiều câu trong cùng một phiên psql: lượt đầu nạp cache, phần còn lại được đo.
            let one = format!("EXPLAIN ({mode}) {sql}");
            Ok((vec![one; opts.runs].join(";\n"), true))
        }
        "query" => {
            let (sql, lead) = validate_safe_sql(opts.sql.as_deref().unwrap_or(""), false)?;
            if lead
                .get(..4)
                .map(|s| s.eq_ignore_ascii_case("SHOW"))
                .unwrap_or(false)
                && lead[4..]
                    .chars()
                    .next()
                    .map(|c| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(true)
            {
                Ok((lead, true))
            } else {
                Ok((
                    format!("SELECT * FROM (\n{sql}\n) AS _cogain_ro LIMIT {}", opts.limit),
                    false,
                ))
            }
        }
        other => Err((format!("Không hỗ trợ lệnh {other}"), EXIT_INVALID_ARGS)),
    }
}

fn breaker_stamp_path(stamp_dir: &Path, host: &str, port: &str) -> std::path::PathBuf {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
            .collect()
    };
    stamp_dir.join(format!("cogain-pg-breaker-{}-{}.stamp", clean(host), clean(port)))
}

pub fn check_tcp_reachable_with_breaker(
    host: &str,
    port: &str,
    timeout_ms: u64,
    breaker_ttl_secs: u64,
    stamp_dir: &Path,
) -> Result<(), (String, i32)> {
    let h = host.trim();
    if h.is_empty() || h.starts_with('/') {
        return Ok(());
    }
    let p_str = if port.trim().is_empty() { "5432" } else { port.trim() };
    let use_breaker = env::var("COGAIN_PG_NO_BREAKER").ok().as_deref() != Some("1") && breaker_ttl_secs > 0;
    let stamp = breaker_stamp_path(stamp_dir, h, p_str);

    if use_breaker {
        if let Ok(md) = fs::metadata(&stamp) {
            if let Ok(mtime) = md.modified() {
                if let Ok(age) = SystemTime::now().duration_since(mtime) {
                    if age < Duration::from_secs(breaker_ttl_secs) {
                        let rem = breaker_ttl_secs.saturating_sub(age.as_secs());
                        return Err((
                            format!(
                                "DB dev {h}:{p_str} đang mất kết nối TCP (circuit-breaker còn {rem}s). Dừng gọi lại pg-readonly tới host này trong lượt hiện tại; hãy đối chiếu trực tiếp EntityConfiguration + Migration."
                            ),
                            EXIT_DEGRADED,
                        ));
                    }
                }
            }
        }
    }

    let port_num: u16 = p_str.parse().unwrap_or(5432);
    let addrs: Vec<_> = match (h, port_num).to_socket_addrs() {
        Ok(it) => it.collect(),
        Err(e) => {
            return Err((
                format!("Không phân giải được địa chỉ PostgreSQL {h}:{p_str}: {e}"),
                EXIT_DEGRADED,
            ));
        }
    };
    if addrs.is_empty() {
        return Err((
            format!("Không có địa chỉ mạng khả dụng cho PostgreSQL {h}:{p_str}"),
            EXIT_DEGRADED,
        ));
    }

    let timeout = Duration::from_millis(timeout_ms.max(50));
    let mut last_err = String::from("timeout");
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(_) => {
                let _ = fs::remove_file(&stamp);
                return Ok(());
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    if use_breaker {
        let _ = fs::write(&stamp, last_err.as_bytes());
    }
    Err((
        format!(
            "Không kết nối được TCP tới PostgreSQL {h}:{p_str} sau {timeout_ms}ms ({last_err}). Đã bật circuit-breaker {breaker_ttl_secs}s để tránh treo lặp; hãy bám mã nguồn tĩnh."
        ),
        EXIT_DEGRADED,
    ))
}

fn preflight_conn_tcp(conn: Option<&PgConn>) -> Result<(), (String, i32)> {
    let (host, port) = if let Some(c) = conn {
        (
            if c.host.is_empty() { "localhost".to_string() } else { c.host.clone() },
            if c.port.is_empty() { "5432".to_string() } else { c.port.clone() },
        )
    } else {
        (
            env::var("PGHOST").unwrap_or_default(),
            env::var("PGPORT").unwrap_or_else(|_| "5432".to_string()),
        )
    };
    if host.is_empty() {
        return Ok(());
    }
    check_tcp_reachable_with_breaker(
        &host,
        &port,
        TCP_PREFLIGHT_TIMEOUT_MS,
        TCP_BREAKER_TTL_SECS,
        &env::temp_dir(),
    )
}

fn run_psql(sql: &str, conn: Option<&PgConn>) -> Result<String, (String, i32)> {
    preflight_conn_tcp(conn)?;
    let ro_opts = format!(
        "-c standard_conforming_strings=on -c default_transaction_read_only=on -c statement_timeout={DEFAULT_TIMEOUT_MS}"
    );
    let pg_options = match env::var("PGOPTIONS") {
        Ok(existing) if !existing.trim().is_empty() => format!("{existing} {ro_opts}"),
        _ => ro_opts,
    };

    let mut cmd = Command::new("psql");
    cmd.args([
        "-1",
        "-X",
        "--no-psqlrc",
        "-v",
        "ON_ERROR_STOP=1",
        "-q",
        "-t",
        "-A",
        "-c",
        "SET TRANSACTION READ ONLY",
        "-c",
        &format!("SET LOCAL statement_timeout = '{DEFAULT_TIMEOUT_MS}ms'"),
        "-c",
        sql,
    ])
    .env("PGOPTIONS", pg_options)
    .env("PGCONNECT_TIMEOUT", PG_CONNECT_TIMEOUT_SECS)
    .env_remove(crate::measure::TOKEN_ENV)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    if let Some(c) = conn {
        if !c.host.is_empty() {
            cmd.env("PGHOST", &c.host);
        }
        if !c.port.is_empty() {
            cmd.env("PGPORT", &c.port);
        }
        if !c.database.is_empty() {
            cmd.env("PGDATABASE", &c.database);
        }
        if !c.user.is_empty() {
            cmd.env("PGUSER", &c.user);
        }
        if !c.password.is_empty() {
            cmd.env("PGPASSWORD", &c.password);
        }
    }

    let output = cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ("Không tìm thấy lệnh 'psql' trong PATH.".to_string(), EXIT_DEGRADED)
        } else {
            (format!("Lỗi gọi psql: {e}"), EXIT_FAIL)
        }
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if stderr.is_empty() {
            "psql failed".to_string()
        } else {
            stderr.chars().take(800).collect()
        };
        return Err((msg, EXIT_FAIL));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Đọc các tài liệu EXPLAIN JSON nối tiếp, bỏ lượt đầu, thống kê Execution/Planning Time bằng `measure::summarize`.
fn explain_runs_summary(out: &str, runs: usize) -> Result<Value, String> {
    let mut exec = Vec::with_capacity(runs);
    let mut plan = Vec::with_capacity(runs);
    for doc in serde_json::Deserializer::from_str(out).into_iter::<Value>() {
        let doc = doc.map_err(|e| format!("Không đọc được kết quả EXPLAIN: {e}"))?;
        let node = doc.get(0).ok_or("EXPLAIN trả về mảng rỗng")?;
        exec.push(node.get("Execution Time").and_then(Value::as_f64).ok_or("Thiếu Execution Time")?);
        plan.push(node.get("Planning Time").and_then(Value::as_f64).ok_or("Thiếu Planning Time")?);
    }
    if exec.len() != runs {
        return Err(format!("Kỳ vọng {runs} tài liệu EXPLAIN, nhận {}", exec.len()));
    }
    let mut exec_m = exec.split_off(1);
    let mut plan_m = plan.split_off(1);
    Ok(json!({
        "runs": runs,
        "warmupDropped": 1,
        "executionMs": summarize(&mut exec_m),
        "planningMs": summarize(&mut plan_m),
    }))
}

pub fn run(args: &[String]) -> i32 {
    let wants_json = args.iter().any(|a| a == "--json");
    let opts = match parse_args(args) {
        Ok(None) => {
            print_help();
            return EXIT_OK;
        }
        Ok(Some(o)) => o,
        Err((msg, code)) => {
            let st = if code == EXIT_POLICY_DENY {
                "blocked"
            } else {
                "invalid_args"
            };
            return emit(wants_json, &err_payload(st, &msg, json!({}), "not_run"), code);
        }
    };

    let target_root = match resolve_target_root(opts.root.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            return emit(
                opts.json,
                &err_payload("invalid_args", &msg, json!({}), "not_run"),
                code,
            );
        }
    };

    let svc_label = opts.service.clone().unwrap_or_else(|| "env-pg".to_string());
    let (sql_text, raw_explain_or_show) = match build_sql_for_command(&opts) {
        Ok(res) => res,
        Err((msg, code)) => {
            let st = if code == EXIT_POLICY_DENY {
                "blocked"
            } else {
                "invalid_args"
            };
            return emit(
                opts.json,
                &err_payload(
                    st,
                    &msg,
                    json!({ "command": opts.command, "service": svc_label }),
                    "blocked",
                ),
                code,
            );
        }
    };

    if opts.env_pg && ["PGSERVICE", "PGHOST", "PGDATABASE"].iter().all(|k| env::var(k).unwrap_or_default().is_empty()) {
        return emit(
            opts.json,
            &err_payload(
                "invalid_args",
                "--env-pg không có đích (PGSERVICE/PGHOST/PGDATABASE đều trống) nên sẽ rơi về socket local. Đọc preuat: --env preuat --service <Name> (vd: HR).",
                json!({ "command": opts.command, "service": svc_label }),
                "not_run",
            ),
            EXIT_INVALID_ARGS,
        );
    }

    let (conn, source_label) = if opts.env_pg {
        (None, "env-pg".to_string())
    } else {
        match find_dev_connection_config(&target_root, opts.service.as_deref().unwrap_or("")) {
            Ok((c, src)) => (Some(c), src),
            Err((msg, code)) => {
                let st = if code == EXIT_POLICY_DENY {
                    "blocked"
                } else {
                    "degraded"
                };
                return emit(
                    opts.json,
                    &err_payload(
                        st,
                        &msg,
                        json!({ "command": opts.command, "service": svc_label }),
                        "blocked",
                    ),
                    code,
                );
            }
        }
    };

    if raw_explain_or_show {
        match run_psql(&sql_text, conn.as_ref()) {
            Ok(out) => {
                let findings = if opts.command == "explain" && opts.runs > 1 {
                    match explain_runs_summary(&out, opts.runs) {
                        Ok(v) => json!([v]),
                        Err(m) => {
                            return emit(
                                opts.json,
                                &err_payload("failed", &m, json!({ "command": opts.command, "service": svc_label }), "failed"),
                                EXIT_FAIL,
                            );
                        }
                    }
                } else if opts.command == "explain" {
                    match serde_json::from_str::<Value>(&out) {
                        Ok(Value::Array(arr)) => Value::Array(arr),
                        Ok(v) => json!([{ "result": v }]),
                        Err(_) => json!([{ "result": out }]),
                    }
                } else {
                    json!([{ "result": out }])
                };
                return emit(
                    opts.json,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "ok",
                        "scope": {
                            "command": opts.command,
                            "service": svc_label,
                            "config_source": source_label,
                        },
                        "findings": findings,
                        "changes": [],
                        "skipped": [],
                        "verification": {
                            "status": "read_only_transaction",
                            "note": "Đã thực thi qua psql -1 + SET TRANSACTION READ ONLY + PGOPTIONS read-only"
                        }
                    }),
                    EXIT_OK,
                );
            }
            Err((msg, code)) => {
                let st = if code == EXIT_DEGRADED {
                    "degraded"
                } else {
                    "failed"
                };
                return emit(
                    opts.json,
                    &err_payload(
                        st,
                        &msg,
                        json!({ "command": opts.command, "service": svc_label }),
                        "failed",
                    ),
                    code,
                );
            }
        }
    }

    let wrapped = format!("SELECT COALESCE(json_agg(t), '[]'::json) FROM (\n{sql_text}\n) t");
    let out = match run_psql(&wrapped, conn.as_ref()) {
        Ok(s) => s,
        Err((msg, code)) => {
            let st = if code == EXIT_DEGRADED {
                "degraded"
            } else {
                "failed"
            };
            return emit(
                opts.json,
                &err_payload(
                    st,
                    &msg,
                    json!({ "command": opts.command, "service": svc_label, "config_source": source_label }),
                    "failed",
                ),
                code,
            );
        }
    };

    if out.len() > MAX_OUTPUT_BYTES {
        return emit(
            opts.json,
            &err_payload(
                "failed",
                &format!(
                    "Kết quả vượt quá giới hạn {MAX_OUTPUT_BYTES} bytes. Hãy thu hẹp --limit hoặc cột SELECT."
                ),
                json!({ "command": opts.command, "service": svc_label, "config_source": source_label }),
                "failed",
            ),
            EXIT_FAIL,
        );
    }

    let rows = match serde_json::from_str::<Value>(if out.is_empty() { "[]" } else { &out }) {
        Ok(Value::Array(arr)) => Value::Array(arr.into_iter().map(redact_json_value).collect()),
        Ok(v) => json!([redact_json_value(v)]),
        Err(_) => json!([{ "raw": out }]),
    };

    emit(
        opts.json,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "status": "ok",
            "scope": {
                "command": opts.command,
                "service": svc_label,
                "schema": opts.schema,
                "table": opts.table,
                "limit": opts.limit,
                "config_source": source_label,
            },
            "findings": rows,
            "changes": [],
            "skipped": [],
            "verification": {
                "status": "read_only_transaction",
                "note": "Đã thực thi qua psql -1 + SET TRANSACTION READ ONLY với timeout 5s và redact cột nhạy cảm."
            }
        }),
        EXIT_OK,
    )
}

const MAX_DEV_EXEC_FILE_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_DEV_EXEC_TIMEOUT_MS: u64 = 120_000;
const MIN_DEV_EXEC_TIMEOUT_MS: u64 = 1_000;
const MAX_DEV_EXEC_TIMEOUT_MS: u64 = 600_000;

struct DevExecOptions {
    service: Option<String>,
    env_pg: bool,
    file: String,
    timeout_ms: u64,
    root: Option<String>,
    json: bool,
}

fn print_dev_exec_help() {
    println!(
        "Cogain PostgreSQL Dev SQL Executor CLI (chỉ cho DB *_dev, chống R5/R11)

Cách dùng:
  cogain-fast pg-dev-exec (--service <Name> | --env-pg) --file <script.sql> [options]

Options:
  --service <Name>        Service BE (vd: ServiceDesk, MasterData, HR, ERP, CRM, WorkFlow)
  --env-pg                Dùng PGHOST/PGPORT/PGDATABASE/PGUSER/PGSERVICE/.pgpass (phải có PGDATABASE *_dev)
  --file <path.sql>       Tệp SQL thực thi (bắt buộc, <= 64 MB)
  --timeout-ms <ms>       statement_timeout tính bằng ms (1000..600000, mặc định: {DEFAULT_DEV_EXEC_TIMEOUT_MS})
  --root <dir>            Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json                  Xuất đúng 1 JSON document ra stdout
  -h, --help              Hiển thị trợ giúp và thoát 0"
    );
}

fn validate_dev_write_target(conn: &PgConn) -> Result<(), (String, i32)> {
    let db = conn.database.trim();
    if db.is_empty() {
        return Err((
            "Policy Denied (R11): thiếu tên database mục tiêu; chỉ được ghi vào DB *_dev.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if !db.to_ascii_lowercase().ends_with("_dev") {
        return Err((
            format!(
                "Policy Denied (R11): chỉ được ghi vào DB có tên kết thúc bằng '_dev' (từ chối '{db}')."
            ),
            EXIT_POLICY_DENY,
        ));
    }
    if nondev_write_re().is_match(db) || nondev_write_re().is_match(&conn.host) {
        return Err((
            format!(
                "Policy Denied (R11): từ chối host/database ngoài dev (db='{db}', host='{}').",
                conn.host
            ),
            EXIT_POLICY_DENY,
        ));
    }
    Ok(())
}

// Giữ nguyên nội dung bên trong dollar-quote ($$...$$) để bộ lọc từ khóa kiểm tra được cả khối DO $$ ... $$.
fn strip_comments_and_single_quotes_keep_dollar(sql: &str) -> Result<String, String> {
    if sql.contains('\0') {
        return Err("Policy Denied: cấm ký tự NUL (\\0) trong SQL.".to_string());
    }
    let bytes = sql.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\r' && bytes.get(idx + 1) != Some(&b'\n') {
            return Err("Policy Denied: cấm ký tự \\r đứng lẻ trong SQL.".to_string());
        }
        if matches!(b, 0x01..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f) {
            return Err("Policy Denied: cấm ký tự điều khiển trong SQL.".to_string());
        }
    }
    if e_string_re().is_match(sql) {
        return Err("Policy Denied: cấm chuỗi escape E'...' trong pg-dev-exec.".to_string());
    }
    if u_escape_re().is_match(sql) {
        return Err("Policy Denied: cấm chuỗi/định danh Unicode U&'...' / U&\"...\" trong pg-dev-exec.".to_string());
    }

    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                if chars[i] == '\r' && chars.get(i + 1) != Some(&'\n') {
                    return Err("Policy Denied: cấm \\r trong comment SQL.".to_string());
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            let mut depth = 1usize;
            i += 2;
            while i < chars.len() && depth > 0 {
                if chars[i] == '\r' && chars.get(i + 1) != Some(&'\n') {
                    return Err("Policy Denied: cấm \\r trong comment SQL.".to_string());
                }
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return Err("Policy Denied: block comment /* ... */ chưa đóng.".to_string());
            }
            out.push(' ');
            continue;
        }
        if ch == '\'' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '\'' && chars.get(i + 1) == Some(&'\'') {
                    i += 2;
                } else if chars[i] == '\'' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            if !closed {
                return Err("Policy Denied: chuỗi '...' chưa đóng.".to_string());
            }
            out.push_str(" '' ");
            continue;
        }
        if ch == '"' {
            i += 1;
            let mut closed = false;
            while i < chars.len() {
                if chars[i] == '"' && chars.get(i + 1) == Some(&'"') {
                    i += 2;
                } else if chars[i] == '"' {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    i += 1;
                }
            }
            if !closed {
                return Err("Policy Denied: định danh \"...\" chưa đóng.".to_string());
            }
            out.push_str(" \"\" ");
            continue;
        }
        out.push(ch);
        i += 1;
    }
    Ok(out)
}

fn validate_dev_exec_sql(sql: &str) -> Result<bool, (String, i32)> {
    if sql.trim().is_empty() {
        return Err(("Tệp SQL rỗng.".to_string(), EXIT_INVALID_ARGS));
    }
    if line_backslash_re().is_match(sql) {
        return Err((
            "Policy Denied: cấm meta-command '\\...' của psql trong pg-dev-exec.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    let stripped =
        strip_comments_and_single_quotes_keep_dollar(sql).map_err(|e| (e, EXIT_POLICY_DENY))?;
    if dev_exec_meta_re().is_match(&stripped) {
        return Err((
            "Policy Denied: cấm lệnh psql (\\!, \\copy, \\i, \\gexec, ...) trong pg-dev-exec."
                .to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if dev_exec_forbidden_ddl_re().is_match(&stripped) || dev_exec_forbidden_ddl_re().is_match(sql) {
        return Err((
            "Policy Denied (R6): cấm DROP/TRUNCATE/GRANT/REVOKE hoặc ALTER/CREATE đối tượng hệ thống trong pg-dev-exec.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if dev_exec_copy_program_re().is_match(&stripped) || dev_exec_copy_program_re().is_match(sql) {
        return Err((
            "Policy Denied (R6): cấm COPY ... PROGRAM trong pg-dev-exec.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if dev_exec_unqualified_delete_re().is_match(&stripped)
        || dev_exec_unqualified_delete_re().is_match(sql)
    {
        return Err((
            "Policy Denied (R6): cấm DELETE FROM không có WHERE trong pg-dev-exec.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if dev_exec_forbidden_fn_re().is_match(&stripped) || dev_exec_forbidden_fn_re().is_match(sql) {
        return Err((
            "Policy Denied: hàm hệ thống nhạy cảm không được phép trong pg-dev-exec.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    let lead = stripped.trim_start();
    Ok(dev_exec_leading_tx_re().is_match(lead))
}

fn parse_dev_exec_args(args: &[String]) -> Result<Option<DevExecOptions>, (String, i32)> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }
    for raw in args {
        if argv_secret_flag_re().is_match(raw)
            || argv_pg_url_re().is_match(raw)
            || argv_pgpassword_re().is_match(raw)
        {
            return Err((
                "Permission Denied (R5): cấm truyền credential/connection string qua argv. Hãy dùng --service hoặc ~/.pgpass.".to_string(),
                EXIT_POLICY_DENY,
            ));
        }
    }

    let mut opts = DevExecOptions {
        service: env::var("COGAIN_PG_SERVICE").ok().filter(|s| !s.is_empty()),
        env_pg: false,
        file: String::new(),
        timeout_ms: DEFAULT_DEV_EXEC_TIMEOUT_MS,
        root: None,
        json: false,
    };

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--json" => opts.json = true,
            "--env-pg" => opts.env_pg = true,
            "--service" if i + 1 < args.len() => {
                i += 1;
                opts.service = Some(args[i].clone());
            }
            "--file" if i + 1 < args.len() => {
                i += 1;
                opts.file = args[i].clone();
            }
            "--timeout-ms" if i + 1 < args.len() => {
                i += 1;
                let n: u64 = args[i].parse().unwrap_or(0);
                if !(MIN_DEV_EXEC_TIMEOUT_MS..=MAX_DEV_EXEC_TIMEOUT_MS).contains(&n) {
                    return Err((
                        format!("--timeout-ms phải nằm trong khoảng {MIN_DEV_EXEC_TIMEOUT_MS}..{MAX_DEV_EXEC_TIMEOUT_MS}."),
                        EXIT_INVALID_ARGS,
                    ));
                }
                opts.timeout_ms = n;
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                opts.root = Some(args[i].clone());
            }
            _ => {
                return Err((
                    format!("Tham số không hợp lệ hoặc thiếu giá trị: {arg}"),
                    EXIT_INVALID_ARGS,
                ));
            }
        }
        i += 1;
    }

    if opts.file.trim().is_empty() {
        return Err(("Cần truyền --file <path.sql>.".to_string(), EXIT_INVALID_ARGS));
    }
    if !opts.env_pg && opts.service.is_none() {
        return Err((
            "Cần truyền --service <Service> hoặc --env-pg.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    Ok(Some(opts))
}

fn apply_conn_env(cmd: &mut Command, conn: Option<&PgConn>) {
    cmd.env("PGCONNECT_TIMEOUT", PG_CONNECT_TIMEOUT_SECS);
    if let Some(c) = conn {
        if !c.host.is_empty() {
            cmd.env("PGHOST", &c.host);
        }
        if !c.port.is_empty() {
            cmd.env("PGPORT", &c.port);
        }
        if !c.database.is_empty() {
            cmd.env("PGDATABASE", &c.database);
        }
        if !c.user.is_empty() {
            cmd.env("PGUSER", &c.user);
        }
        if !c.password.is_empty() {
            cmd.env("PGPASSWORD", &c.password);
        }
    }
}

fn build_pg_options(timeout_ms: u64) -> String {
    let base_opts = format!(
        "-c standard_conforming_strings=on -c statement_timeout={timeout_ms}"
    );
    match env::var("PGOPTIONS") {
        Ok(existing) if !existing.trim().is_empty() => format!("{existing} {base_opts}"),
        _ => base_opts,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut s: String = text.chars().take(max_chars).collect();
        s.push_str("\n...[đã cắt bớt]");
        s
    }
}

fn preflight_runtime_dev_db(conn: Option<&PgConn>) -> Result<String, (String, i32)> {
    preflight_conn_tcp(conn)?;
    let mut cmd = Command::new("psql");
    cmd.args([
        "-X",
        "--no-psqlrc",
        "-t",
        "-A",
        "-c",
        "SELECT current_database()",
    ])
    .env("PGOPTIONS", build_pg_options(DEFAULT_TIMEOUT_MS))
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    apply_conn_env(&mut cmd, conn);

    let output = cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ("Không tìm thấy lệnh 'psql' trong PATH.".to_string(), EXIT_DEGRADED)
        } else {
            (format!("Lỗi gọi psql preflight: {e}"), EXIT_FAIL)
        }
    })?;
    if !output.status.success() {
        let stderr = redact_secrets(String::from_utf8_lossy(&output.stderr).trim());
        let msg = if stderr.is_empty() {
            "psql preflight thất bại".to_string()
        } else {
            truncate_chars(&stderr, 800)
        };
        return Err((msg, EXIT_FAIL));
    }
    let db_name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if db_name.is_empty()
        || !db_name.to_ascii_lowercase().ends_with("_dev")
        || nondev_write_re().is_match(&db_name)
    {
        return Err((
            format!(
                "Policy Denied (R11): server báo current_database()='{db_name}', chỉ cho phép DB kết thúc bằng '_dev'."
            ),
            EXIT_POLICY_DENY,
        ));
    }
    Ok(db_name)
}

pub fn run_dev_exec(args: &[String]) -> i32 {
    let wants_json = args.iter().any(|a| a == "--json");
    let opts = match parse_dev_exec_args(args) {
        Ok(None) => {
            print_dev_exec_help();
            return EXIT_OK;
        }
        Ok(Some(o)) => o,
        Err((msg, code)) => {
            let st = if code == EXIT_POLICY_DENY {
                "blocked"
            } else {
                "invalid_args"
            };
            return emit(wants_json, &err_payload(st, &msg, json!({}), "not_run"), code);
        }
    };

    let target_root = match resolve_target_root(opts.root.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            return emit(
                opts.json,
                &err_payload("invalid_args", &msg, json!({}), "not_run"),
                code,
            );
        }
    };

    let svc_label = opts.service.clone().unwrap_or_else(|| "env-pg".to_string());
    let file_path = {
        let p = Path::new(&opts.file);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            target_root.join(p)
        }
    };
    let meta = match fs::metadata(&file_path) {
        Ok(m) => m,
        Err(e) => {
            return emit(
                opts.json,
                &err_payload(
                    "invalid_args",
                    &format!("Không đọc được tệp SQL '{}': {e}", file_path.display()),
                    json!({ "service": svc_label, "file": opts.file }),
                    "not_run",
                ),
                EXIT_INVALID_ARGS,
            );
        }
    };
    if !meta.is_file() {
        return emit(
            opts.json,
            &err_payload(
                "invalid_args",
                &format!("Đường dẫn '{}' không phải là tệp thường.", file_path.display()),
                json!({ "service": svc_label, "file": opts.file }),
                "not_run",
            ),
            EXIT_INVALID_ARGS,
        );
    }
    if meta.len() > MAX_DEV_EXEC_FILE_BYTES {
        return emit(
            opts.json,
            &err_payload(
                "invalid_args",
                &format!(
                    "Tệp SQL vượt quá giới hạn {} bytes.",
                    MAX_DEV_EXEC_FILE_BYTES
                ),
                json!({ "service": svc_label, "file": opts.file }),
                "not_run",
            ),
            EXIT_INVALID_ARGS,
        );
    }

    let sql_content = match fs::read_to_string(&file_path) {
        Ok(s) => s,
        Err(e) => {
            return emit(
                opts.json,
                &err_payload(
                    "invalid_args",
                    &format!("Không đọc được nội dung UTF-8 của '{}': {e}", file_path.display()),
                    json!({ "service": svc_label, "file": opts.file }),
                    "not_run",
                ),
                EXIT_INVALID_ARGS,
            );
        }
    };

    let has_explicit_tx = match validate_dev_exec_sql(&sql_content) {
        Ok(v) => v,
        Err((msg, code)) => {
            let st = if code == EXIT_POLICY_DENY {
                "blocked"
            } else {
                "invalid_args"
            };
            return emit(
                opts.json,
                &err_payload(
                    st,
                    &msg,
                    json!({ "service": svc_label, "file": opts.file }),
                    "blocked",
                ),
                code,
            );
        }
    };

    let (conn, source_label) = if opts.env_pg {
        let env_conn = PgConn {
            host: env::var("PGHOST").unwrap_or_default(),
            port: env::var("PGPORT").unwrap_or_default(),
            database: env::var("PGDATABASE").unwrap_or_default(),
            user: env::var("PGUSER").unwrap_or_default(),
            password: String::new(),
        };
        if let Err((msg, code)) = validate_dev_write_target(&env_conn) {
            return emit(
                opts.json,
                &err_payload(
                    "blocked",
                    &msg,
                    json!({ "service": svc_label, "file": opts.file }),
                    "blocked",
                ),
                code,
            );
        }
        (None, "env-pg".to_string())
    } else {
        match find_dev_connection_config(&target_root, opts.service.as_deref().unwrap_or("")) {
            Ok((c, src)) => {
                if let Err((msg, code)) = validate_dev_write_target(&c) {
                    return emit(
                        opts.json,
                        &err_payload(
                            "blocked",
                            &msg,
                            json!({ "service": svc_label, "file": opts.file, "config_source": src }),
                            "blocked",
                        ),
                        code,
                    );
                }
                (Some(c), src)
            }
            Err((msg, code)) => {
                let st = if code == EXIT_POLICY_DENY {
                    "blocked"
                } else {
                    "degraded"
                };
                return emit(
                    opts.json,
                    &err_payload(
                        st,
                        &msg,
                        json!({ "service": svc_label, "file": opts.file }),
                        "blocked",
                    ),
                    code,
                );
            }
        }
    };

    let db_name = match preflight_runtime_dev_db(conn.as_ref()) {
        Ok(name) => name,
        Err((msg, code)) => {
            let st = if code == EXIT_POLICY_DENY {
                "blocked"
            } else if code == EXIT_DEGRADED {
                "degraded"
            } else {
                "failed"
            };
            return emit(
                opts.json,
                &err_payload(
                    st,
                    &msg,
                    json!({ "service": svc_label, "file": opts.file, "config_source": source_label }),
                    if code == EXIT_POLICY_DENY { "blocked" } else { "failed" },
                ),
                code,
            );
        }
    };

    let mut cmd = Command::new("psql");
    if !has_explicit_tx {
        cmd.arg("-1");
    }
    cmd.args([
        "-X",
        "--no-psqlrc",
        "-v",
        "ON_ERROR_STOP=1",
        "-f",
    ])
    .arg(&file_path)
    .env("PGOPTIONS", build_pg_options(opts.timeout_ms))
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    apply_conn_env(&mut cmd, conn.as_ref());

    let output = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            let (msg, code) = if e.kind() == std::io::ErrorKind::NotFound {
                ("Không tìm thấy lệnh 'psql' trong PATH.".to_string(), EXIT_DEGRADED)
            } else {
                (format!("Lỗi gọi psql: {e}"), EXIT_FAIL)
            };
            return emit(
                opts.json,
                &err_payload(
                    if code == EXIT_DEGRADED { "degraded" } else { "failed" },
                    &msg,
                    json!({ "service": svc_label, "database": db_name, "file": opts.file }),
                    "failed",
                ),
                code,
            );
        }
    };

    let safe_stdout = truncate_chars(
        &redact_secrets(String::from_utf8_lossy(&output.stdout).trim()),
        4000,
    );
    let safe_stderr = truncate_chars(
        &redact_secrets(String::from_utf8_lossy(&output.stderr).trim()),
        4000,
    );

    if !output.status.success() {
        let err_msg = if safe_stderr.is_empty() {
            "psql thực thi thất bại".to_string()
        } else {
            safe_stderr.clone()
        };
        return emit(
            opts.json,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "failed",
                "error": err_msg,
                "scope": {
                    "service": svc_label,
                    "database": db_name,
                    "file": file_path.display().to_string(),
                    "config_source": source_label,
                    "timeout_ms": opts.timeout_ms,
                    "single_transaction_flag": !has_explicit_tx,
                },
                "findings": [{ "stdout": safe_stdout, "stderr": safe_stderr }],
                "changes": [],
                "skipped": [],
                "verification": { "status": "failed" }
            }),
            EXIT_FAIL,
        );
    }

    emit(
        opts.json,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "status": "ok",
            "scope": {
                "service": svc_label,
                "database": db_name,
                "file": file_path.display().to_string(),
                "config_source": source_label,
                "timeout_ms": opts.timeout_ms,
                "single_transaction_flag": !has_explicit_tx,
            },
            "findings": [{ "stdout": safe_stdout, "stderr": safe_stderr }],
            "changes": [{ "database": db_name, "file": file_path.display().to_string() }],
            "skipped": [],
            "verification": {
                "status": "dev_write_committed",
                "note": "Đã xác minh current_database() *_dev và thực thi qua psql ON_ERROR_STOP=1."
            }
        }),
        EXIT_OK,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn explain_runs_drops_first_run_and_rejects_missing_docs() {
        let one = |exec: f64| format!("[{{\"Planning Time\": 0.5, \"Execution Time\": {exec}}}]");
        let out = format!("{}\n{}\n{}", one(100.0), one(2.0), one(4.0));
        let v = explain_runs_summary(&out, 3).unwrap();
        assert_eq!(v["warmupDropped"], 1);
        assert_eq!(v["executionMs"]["n"], 2);
        assert_eq!(v["executionMs"]["max"], 4.0);
        assert_eq!(v["executionMs"]["min"], 2.0);
        assert!(explain_runs_summary(&one(1.0), 3).is_err());
    }

    #[test]
    fn tcp_preflight_trips_circuit_breaker_and_recovers_when_port_opens() {
        let dir = env::temp_dir().join(format!("cogain-pg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let closed_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let port_s = closed_port.to_string();

        let r1 = check_tcp_reachable_with_breaker("127.0.0.1", &port_s, 150, 60, &dir);
        assert!(r1.is_err());
        let (msg1, code1) = r1.unwrap_err();
        assert_eq!(code1, EXIT_DEGRADED);
        assert!(msg1.contains("circuit-breaker"));

        let t0 = Instant::now();
        let r2 = check_tcp_reachable_with_breaker("127.0.0.1", &port_s, 2500, 60, &dir);
        assert!(r2.is_err());
        assert!(t0.elapsed().as_millis() < 25, "circuit breaker must short-circuit in <25ms");
        assert!(r2.unwrap_err().0.contains("còn "));

        let live = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_port = live.local_addr().unwrap().port().to_string();
        let r3 = check_tcp_reachable_with_breaker("127.0.0.1", &live_port, 300, 60, &dir);
        assert!(r3.is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}

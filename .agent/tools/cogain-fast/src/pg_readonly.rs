use crate::common::{
    resolve_target_root, EXIT_DEGRADED, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, EXIT_POLICY_DENY,
    SCHEMA_VERSION,
};
use regex::Regex;
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const MAX_LIMIT: usize = 100;
const DEFAULT_LIMIT: usize = 20;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 5000;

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

struct Options {
    command: String,
    service: Option<String>,
    env_pg: bool,
    schema: String,
    table: Option<String>,
    sql: Option<String>,
    analyze: bool,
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
  bash .agent/scripts/cogain-fast.sh pg-readonly <subcommand> [options]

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
  --schema <name>    Schema PostgreSQL (mặc định: public)
  --table <name>     Tên bảng (bắt buộc cho columns/indexes/constraints/sample)
  --sql \"<SELECT>\"   Câu truy vấn đơn lẻ (cấm ';', lệnh '\\\\', DML/DDL)
  --analyze          Chỉ cho explain: chạy EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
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
        limit: DEFAULT_LIMIT,
        root: None,
        json: false,
    };

    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--json" => opts.json = true,
            "--env-pg" => opts.env_pg = true,
            "--analyze" => opts.analyze = true,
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
    if !opts.env_pg && opts.service.is_none() {
        return Err((
            "Cần truyền --service <Service> hoặc --env-pg.".to_string(),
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
    if !dev_json.exists() {
        return Err((format!("Không tìm thấy {}", dev_json.display()), EXIT_DEGRADED));
    }
    let text = fs::read_to_string(&dev_json)
        .map_err(|e| (format!("Không đọc được {}: {e}", dev_json.display()), EXIT_DEGRADED))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|e| (format!("Không đọc được {}: {e}", dev_json.display()), EXIT_DEGRADED))?;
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
            format!("Không thấy ConnectionStrings trong {}", dev_json.display()),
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
    Ok((parsed, dev_json.display().to_string()))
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
                "ANALYZE, BUFFERS, FORMAT JSON"
            } else {
                "FORMAT JSON"
            };
            Ok((format!("EXPLAIN ({mode}) {sql}"), true))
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

fn run_psql(sql: &str, conn: Option<&PgConn>) -> Result<String, (String, i32)> {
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
                let findings = if opts.command == "explain" {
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

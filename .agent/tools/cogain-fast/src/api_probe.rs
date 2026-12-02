use crate::common::{EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, EXIT_POLICY_DENY, SCHEMA_VERSION};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Instant;

const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MAX_TIMEOUT_MS: u64 = 30_000;
const MAX_BODY_BYTES: usize = 64 * 1024;

fn argv_secret_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^--?(?:token|bearer|password|secret|auth|cookie)(?:=|$)").unwrap())
}

fn sensitive_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:authorization|cookie|set-cookie|proxy-authorization|.*(?:token|secret|key|auth|session|credential).*)$").unwrap()
    })
}

fn sensitive_field_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:password|passwd|pwd|secret|token|api[-_]?key|private[-_]?key|credential|salt)").unwrap()
    })
}

fn key_colon_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""((?:\\.|[^"\\])*)"\s*:\s*"#).unwrap())
}

fn bearer_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+").unwrap())
}

fn basic_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bBasic\s+[A-Za-z0-9+/=]+").unwrap())
}

fn jwt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{6,}\b").unwrap())
}

fn api_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(?:glpat-[A-Za-z0-9_-]{10,}|ghp_[A-Za-z0-9]{10,}|github_pat_[A-Za-z0-9_]{10,}|sk-[A-Za-z0-9]{10,}|AKIA[0-9A-Z]{16})\b").unwrap()
    })
}

fn kv_secret_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)\b((?:password|passwd|pwd|secret|token|api[-_]?key|access[-_]?token|refresh[-_]?token)\s*=\s*)[^\s&;"']+"#).unwrap()
    })
}

struct Options {
    url: String,
    employee_id: Option<String>,
    timeout_ms: u64,
    check_autofilter: bool,
    json: bool,
}

struct ParsedUrl {
    href: String,
    origin: String,
    pathname: String,
    query: String,
}

fn print_help() {
    println!(
        "Cogain GET-only API Probe CLI (loopback dev only, không theo redirect, redact secret)

Cách dùng:
  cogain-fast api-probe get --url <http://localhost:PORT/path> [options]

Options:
  --url <url>          URL đích (chỉ HTTP loopback và port dev cho phép; cấm user:pass@ trong URL)
  --employee-id <id>   Tùy chọn header X-Employee-Id cho kiểm thử phạm vi
  --timeout-ms <ms>    Timeout HTTP (mặc định 10000, tối đa 30000)
  --check-autofilter   Kiểm tra query params có tuân chuẩn AutoFilter (Filters/Sorts/Page/PageSize)
  --json               Xuất đúng 1 JSON document ra stdout
  -h, --help           Hiển thị trợ giúp và thoát 0

Xác thực (tùy chọn):
  - Đọc Bearer token từ env COGAIN_API_TOKEN hoặc file trong COGAIN_API_TOKEN_FILE (không bao giờ nhận token qua argv).
  - Tự động tắt redirect và giới hạn body <= 64 KiB."
    );
}

fn is_allowed_port(port: u16) -> bool {
    (3001..=3007).contains(&port)
        || (5000..=5999).contains(&port)
        || (7000..=7999).contains(&port)
        || (8000..=8999).contains(&port)
}

fn validate_url(raw_url: &str) -> Result<ParsedUrl, (String, i32)> {
    let Some((scheme, rest)) = raw_url.split_once("://") else {
        return Err((format!("URL không hợp lệ: {raw_url}"), EXIT_INVALID_ARGS));
    };
    let protocol = scheme.to_ascii_lowercase();
    let (authority, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err((format!("URL không hợp lệ: {raw_url}"), EXIT_INVALID_ARGS));
    }
    if authority.contains('@') {
        return Err((
            "Policy Denied (R5): cấm nhúng credential trong URL.".to_string(),
            EXIT_POLICY_DENY,
        ));
    }
    if protocol != "http" {
        return Err((
            format!("Policy Denied: chỉ cho phép HTTP loopback cục bộ (nhận '{protocol}:')."),
            EXIT_POLICY_DENY,
        ));
    }

    let (hostname, port_num) = if authority.starts_with('[') {
        let Some(end_bracket) = authority.find(']') else {
            return Err((format!("URL không hợp lệ: {raw_url}"), EXIT_INVALID_ARGS));
        };
        let host = &authority[..=end_bracket];
        let after = &authority[end_bracket + 1..];
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| (format!("URL không hợp lệ: {raw_url}"), EXIT_INVALID_ARGS))?
        } else if after.is_empty() {
            80
        } else {
            return Err((format!("URL không hợp lệ: {raw_url}"), EXIT_INVALID_ARGS));
        };
        (host.to_string(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| (format!("URL không hợp lệ: {raw_url}"), EXIT_INVALID_ARGS))?;
        (h.to_ascii_lowercase(), port)
    } else {
        (authority.to_ascii_lowercase(), 80)
    };

    if !matches!(hostname.as_str(), "localhost" | "127.0.0.1" | "127.0.0.2" | "[::1]") {
        return Err((
            format!(
                "Policy Denied: host '{hostname}' không nằm trong danh sách loopback được phép (localhost, 127.0.0.1, 127.0.0.2, [::1])."
            ),
            EXIT_POLICY_DENY,
        ));
    }
    if !is_allowed_port(port_num) {
        return Err((
            format!(
                "Policy Denied: port {port_num} ngoài dải dev Cogain được phép (3001-3007, 5000-5999, 7000-7999, 8000-8999)."
            ),
            EXIT_POLICY_DENY,
        ));
    }

    let no_frag = path_and_query.split('#').next().unwrap_or("/");
    let (pathname, query) = match no_frag.split_once('?') {
        Some((p, q)) => (if p.is_empty() { "/" } else { p }, q),
        None => (if no_frag.is_empty() { "/" } else { no_frag }, ""),
    };

    Ok(ParsedUrl {
        href: raw_url.to_string(),
        origin: format!("http://{authority}"),
        pathname: pathname.to_string(),
        query: query.to_string(),
    })
}

fn skip_json_value_span(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return bytes.len();
    }
    if bytes[i] == b'"' {
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
            } else if bytes[i] == b'"' {
                return i + 1;
            } else {
                i += 1;
            }
        }
        return bytes.len();
    }
    if bytes[i] == b'{' || bytes[i] == b'[' {
        let mut depth = 0usize;
        let mut in_str = false;
        while i < bytes.len() {
            let c = bytes[i];
            if in_str {
                if c == b'\\' {
                    i += 2;
                    continue;
                }
                if c == b'"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            if c == b'"' {
                in_str = true;
            } else if c == b'{' || c == b'[' {
                depth += 1;
            } else if c == b'}' || c == b']' {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            i += 1;
        }
        return bytes.len();
    }
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'+' | b'.' | b'_'))
    {
        i += 1;
    }
    i.max(start + 1)
}

fn redact_json_like_kv(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    while pos < text.len() {
        let Some(m) = key_colon_re().captures_at(text, pos) else {
            out.push_str(&text[pos..]);
            break;
        };
        let whole = m.get(0).unwrap();
        let key_name = m.get(1).map(|g| g.as_str()).unwrap_or("");
        let colon_end = whole.end();
        if !sensitive_field_re().is_match(key_name) {
            out.push_str(&text[pos..colon_end]);
            pos = colon_end;
            continue;
        }
        let val_end = skip_json_value_span(text, colon_end);
        out.push_str(&text[pos..colon_end]);
        out.push_str("\"[REDACTED]\"");
        pos = val_end;
    }
    out
}

fn redact_plain_text(text: &str) -> String {
    let s = redact_json_like_kv(text);
    let s = bearer_re().replace_all(&s, "Bearer [REDACTED]");
    let s = basic_re().replace_all(&s, "Basic [REDACTED]");
    let s = jwt_re().replace_all(&s, "[REDACTED_JWT]");
    let s = api_token_re().replace_all(&s, "[REDACTED]");
    kv_secret_re()
        .replace_all(&s, "${1}[REDACTED]")
        .into_owned()
}

fn redact_value(val: Value, depth: usize) -> Value {
    if depth > 8 {
        return Value::String("[REDACTED_MAX_DEPTH]".to_string());
    }
    match val {
        Value::Null | Value::Bool(_) | Value::Number(_) => val,
        Value::String(s) => Value::String(redact_plain_text(&s)),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|v| redact_value(v, depth + 1)).collect())
        }
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if sensitive_field_re().is_match(&k) && !v.is_null() {
                    out.insert(k, Value::String("[REDACTED]".to_string()));
                } else {
                    out.insert(k, redact_value(v, depth + 1));
                }
            }
            Value::Object(out)
        }
    }
}

fn check_autofilter_params(query: &str) -> Vec<Value> {
    let allowed: HashSet<&str> = ["Filters", "Sorts", "Page", "PageSize"].into_iter().collect();
    let mut warnings = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let key = pair.split('=').next().unwrap_or("");
        if !key.is_empty() && !allowed.contains(key) {
            warnings.push(json!({
                "param": key,
                "reason": format!("Tham số '{key}' nằm ngoài chuẩn AutoFilter (Filters, Sorts, Page, PageSize); dễ bị backend bỏ qua nếu controller dùng AutoFilter mặc định.")
            }));
        }
    }
    warnings
}

fn load_optional_token() -> Option<String> {
    if let Ok(tok) = env::var("COGAIN_API_TOKEN") {
        let t = tok.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Ok(path) = env::var("COGAIN_API_TOKEN_FILE") {
        if !path.is_empty() {
            if let Ok(raw) = fs::read_to_string(&path) {
                let t = raw.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
    }
    None
}

fn parse_args(args: &[String]) -> Result<Option<Options>, (String, i32)> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }
    for raw in args {
        if argv_secret_re().is_match(raw) {
            return Err((
                "Policy Denied (R5): cấm truyền token/secret qua argv. Dùng COGAIN_API_TOKEN hoặc COGAIN_API_TOKEN_FILE.".to_string(),
                EXIT_POLICY_DENY,
            ));
        }
    }
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    if cmd != "get" {
        return Err((
            format!("Subcommand không hợp lệ '{cmd}'. Chỉ hỗ trợ: get"),
            EXIT_INVALID_ARGS,
        ));
    }
    let mut opts = Options {
        url: String::new(),
        employee_id: None,
        timeout_ms: DEFAULT_TIMEOUT_MS,
        check_autofilter: false,
        json: false,
    };
    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--json" => opts.json = true,
            "--check-autofilter" => opts.check_autofilter = true,
            "--url" if i + 1 < args.len() => {
                i += 1;
                opts.url = args[i].clone();
            }
            "--employee-id" if i + 1 < args.len() => {
                i += 1;
                opts.employee_id = Some(args[i].clone());
            }
            "--timeout-ms" if i + 1 < args.len() => {
                i += 1;
                let ms: u64 = args[i].parse().unwrap_or(0);
                if ms < 500 || ms > MAX_TIMEOUT_MS {
                    return Err((
                        format!("--timeout-ms phải nằm trong 500..{MAX_TIMEOUT_MS}."),
                        EXIT_INVALID_ARGS,
                    ));
                }
                opts.timeout_ms = ms;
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
    if opts.url.is_empty() {
        return Err((
            "Thiếu --url <http://localhost:PORT/path>.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    Ok(Some(opts))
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

pub fn run(args: &[String]) -> i32 {
    let wants_json = args.iter().any(|a| a == "--json");
    let opts = match parse_args(args) {
        Ok(None) => {
            print_help();
            return EXIT_OK;
        }
        Ok(Some(o)) => o,
        Err((msg, code)) => {
            let status = if code == EXIT_POLICY_DENY {
                "blocked"
            } else {
                "invalid_args"
            };
            return emit(
                wants_json,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": status,
                    "error": msg,
                    "scope": {},
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }),
                code,
            );
        }
    };

    let parsed_url = match validate_url(&opts.url) {
        Ok(u) => u,
        Err((msg, code)) => {
            let status = if code == EXIT_POLICY_DENY {
                "blocked"
            } else {
                "invalid_args"
            };
            return emit(
                opts.json,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": status,
                    "error": msg,
                    "scope": { "url": opts.url },
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "blocked" }
                }),
                code,
            );
        }
    };

    let autofilter_warnings = if opts.check_autofilter {
        check_autofilter_params(&parsed_url.query)
    } else {
        Vec::new()
    };

    let timeout_sec = format!("{:.3}", opts.timeout_ms as f64 / 1000.0);
    let hdr_file = env::temp_dir().join(format!(
        "cogain-api-hdr-{}-{}.txt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "--max-redirs",
        "0",
        "--max-time",
        &timeout_sec,
        "-D",
        &hdr_file.to_string_lossy(),
        "-H",
        "Accept: application/json",
    ]);
    if let Some(token) = load_optional_token() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {token}"));
    }
    if let Some(ref emp) = opts.employee_id {
        cmd.arg("-H").arg(format!("X-Employee-Id: {emp}"));
    }
    cmd.args(["-w", "\n__COGAIN_STATUS__:%{http_code}", &parsed_url.href])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let output = cmd.output();
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let raw_hdr = fs::read_to_string(&hdr_file).unwrap_or_default();
    let _ = fs::remove_file(&hdr_file);

    let output = match output {
        Ok(o) => o,
        Err(e) => {
            return emit(
                opts.json,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "failed",
                    "error": format!("GET thất bại: {e}"),
                    "scope": { "origin": parsed_url.origin, "pathname": parsed_url.pathname },
                    "findings": [{ "autofilter_warnings": autofilter_warnings }],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "failed" }
                }),
                EXIT_FAIL,
            );
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let blocked = stderr.to_ascii_lowercase().contains("redirect");
        return emit(
            opts.json,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "status": if blocked { "blocked" } else { "failed" },
                "error": format!("GET thất bại: {stderr}"),
                "scope": { "origin": parsed_url.origin, "pathname": parsed_url.pathname },
                "findings": [{ "autofilter_warnings": autofilter_warnings }],
                "changes": [],
                "skipped": [],
                "verification": { "status": "failed" }
            }),
            EXIT_FAIL,
        );
    }

    let full_stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let (body_raw, http_status) = match full_stdout.rsplit_once("\n__COGAIN_STATUS__:") {
        Some((b, code_str)) => (b, code_str.trim().parse::<u16>().unwrap_or(0)),
        None => (full_stdout.as_str(), 0),
    };

    if (300..400).contains(&http_status) {
        return emit(
            opts.json,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "blocked",
                "error": format!("GET thất bại: HTTP {http_status} redirect bị chặn (--max-redirs 0)."),
                "scope": { "origin": parsed_url.origin, "pathname": parsed_url.pathname },
                "findings": [{ "autofilter_warnings": autofilter_warnings }],
                "changes": [],
                "skipped": [],
                "verification": { "status": "failed" }
            }),
            EXIT_FAIL,
        );
    }

    let mut headers = BTreeMap::new();
    for line in raw_hdr.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = if sensitive_header_re().is_match(&key) {
                "[REDACTED]".to_string()
            } else {
                v.trim().to_string()
            };
            headers.insert(key, val);
        }
    }

    let body_bytes = body_raw.as_bytes();
    let truncated = body_bytes.len() > MAX_BODY_BYTES;
    let slice_len = body_bytes.len().min(MAX_BODY_BYTES);
    let sliced = String::from_utf8_lossy(&body_bytes[..slice_len]).into_owned();
    let body = match serde_json::from_str::<Value>(&sliced) {
        Ok(v) => redact_value(v, 0),
        Err(_) => Value::String(redact_plain_text(&sliced)),
    };

    let ok = (200..300).contains(&http_status);
    emit(
        opts.json,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "status": if ok { "ok" } else { "http_error" },
            "scope": {
                "method": "GET",
                "origin": parsed_url.origin,
                "pathname": parsed_url.pathname,
                "elapsed_ms": elapsed_ms,
            },
            "findings": [{
                "http_status": http_status,
                "headers": headers,
                "truncated": truncated,
                "bytes": slice_len,
                "body": body,
                "autofilter_warnings": autofilter_warnings,
            }],
            "changes": [],
            "skipped": [],
            "verification": { "status": if ok { "verified_get" } else { "failed" } }
        }),
        if ok { EXIT_OK } else { EXIT_FAIL },
    )
}

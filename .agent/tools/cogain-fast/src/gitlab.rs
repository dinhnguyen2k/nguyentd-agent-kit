use crate::common::{atomic_write_bytes, EXIT_FAIL, EXIT_OK};
use crate::shell_accel::{self, CiTarget};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

const REQUEST_TIMEOUT_SECS: u64 = 15;
const MAX_TAG_PAGES: usize = 100;
const MAX_CONCURRENT_TAGS: usize = 4;
const PIPELINE_SPAWN_GRACE_MS: u64 = 10_000;
const PIPELINE_SPAWN_MAX_WAIT_MS: u64 = 30_000;
const PIPELINE_POLL_INTERVAL_MS: u64 = 15_000;
const PIPELINE_WAIT_TIMEOUT_MS: u64 = 25 * 60 * 1000;
const MR_PIPELINE_SPAWN_WAIT_MS: u64 = 60_000;
const MR_PIPELINE_SPAWN_POLL_MS: u64 = 3_000;
const DEFAULT_WATCH_TIMEOUT_MINUTES: u64 = 20;
const DEFAULT_WATCH_POLL_SECONDS: u64 = 10;

const BACKEND_SERVICE_MAP: &[(&str, &str)] = &[
    ("backend/src/Services/HR/", "hr-api"),
    ("backend/src/Services/MasterData/", "masterdata-api"),
    ("backend/src/Services/WorkFlow/", "workflow-api"),
    ("backend/src/Services/ServiceDesk/", "servicedesk-api"),
    ("backend/src/Services/ERP/", "erp-api"),
    ("backend/src/Services/CRM/", "crm-api"),
    ("backend/src/ApiGateways/", "apigw"),
];

const FRONTEND_APP_MAP: &[(&str, &str)] = &[
    ("frontend/hrm/", "hrm-web"),
    ("frontend/helpdesk/", "helpdesk-web"),
    ("frontend/interactive/", "inter-web"),
    ("frontend/workflow/", "workflow-web"),
    ("frontend/bizdoc/", "bizdoc-web"),
    ("frontend/erp/", "erp-web"),
    ("frontend/crm/", "crm-web"),
];

const ALL_SERVICES: &[&str] = &[
    "hr-api",
    "masterdata-api",
    "workflow-api",
    "servicedesk-api",
    "erp-api",
    "crm-api",
    "apigw",
    "hrm-web",
    "helpdesk-web",
    "inter-web",
    "workflow-web",
    "bizdoc-web",
    "erp-web",
    "crm-web",
];

fn local_tld() -> String {
    format!("{}{}", ".", "local")
}

fn token_assign_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:export\s+)?(?:GITLAB_TOKEN|COGAIN_GITLAB_TOKEN|TOKEN)\s*=\s*(.+)$").unwrap())
}

fn ssh_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^ssh://(?:[^@]+@)?([^/:]+)(?::\d+)?/(.+)$").unwrap())
}

fn scp_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:[^@]+@)?([^:]+):(.+)$").unwrap())
}

fn proto_or_grpc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(^|/)(?:Protos?|Grpc)/").unwrap())
}

fn migration_file_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^backend/src/Services/[^/]+/[^/]+\.Migrations/Persistence/Migrations/").unwrap())
}

fn appsettings_file_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^backend/src/Services/.+/appsettings(?:\.[^/]+)?\.json$").unwrap())
}

fn req_be_ver_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^frontend/[^/]+/src/lib/required-backend-versions\.ts$").unwrap())
}

fn sha_hex_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?:[0-9a-f]{40}|[0-9a-f]{64})$").unwrap())
}

fn redact_pwd_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)(Password=)[^;\s"']+"#).unwrap())
}

fn redact_hdr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)PRIVATE-TOKEN[^\s\r\n]*").unwrap())
}

fn redact_glpat_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bglpat-[A-Za-z0-9_-]+").unwrap())
}

fn tag_checklist_heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?im)^## Service thay đổi / cần tag lại sau khi merge\s*$").unwrap())
}

fn tag_checklist_item_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*-\s+\[([ xX])\]\s+([a-z0-9-]+)(?:\s+\([^)]*\))?\s*$").unwrap())
}

fn fail_json(message: &str, details: Option<Value>) -> ! {
    let mut payload = serde_json::Map::new();
    payload.insert("ok".to_string(), Value::Bool(false));
    payload.insert("error".to_string(), Value::String(message.to_string()));
    if let Some(d) = details {
        payload.insert("details".to_string(), d);
    }
    eprintln!("{}", serde_json::to_string_pretty(&Value::Object(payload)).unwrap_or_default());
    std::process::exit(EXIT_FAIL);
}

pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub(crate) fn run_git_opt(args: &[&str], _timeout_prompt_disable: bool) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never");
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(&['\n', '\r'][..])
        .to_string())
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    if let Ok(pgid) = i32::try_from(pid) {
        if pgid > 1 {
            unsafe {
                let _ = kill(-pgid, SIGKILL);
            }
        }
    }
}

const MAX_CAPTURED_STDOUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_CAPTURED_STDERR_BYTES: usize = 512 * 1024;

fn read_capped_stream_into<R: Read>(
    mut reader: R,
    shared_buf: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    max_bytes: usize,
) {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if let Ok(mut guard) = shared_buf.lock() {
                    if guard.len() < max_bytes {
                        let keep = n.min(max_bytes - guard.len());
                        guard.extend_from_slice(&chunk[..keep]);
                    }
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

pub(crate) fn run_bounded_raw_bytes(
    dir: Option<&Path>,
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    for &(k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Không thể khởi chạy '{program}': {e}"))?;
    let child_pid = child.id();

    let out_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    if let Some(s) = child.stdout.take() {
        let b = std::sync::Arc::clone(&out_buf);
        thread::spawn(move || {
            read_capped_stream_into(s, b, MAX_CAPTURED_STDOUT_BYTES);
            let _ = out_tx.send(());
        });
    } else {
        let _ = out_tx.send(());
    }

    let err_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (err_tx, err_rx) = std::sync::mpsc::channel();
    if let Some(s) = child.stderr.take() {
        let b = std::sync::Arc::clone(&err_buf);
        thread::spawn(move || {
            read_capped_stream_into(s, b, MAX_CAPTURED_STDERR_BYTES);
            let _ = err_tx.send(());
        });
    } else {
        let _ = err_tx.send(());
    }

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let mut poll_sleep = Duration::from_micros(500);
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    #[cfg(unix)]
                    kill_process_group(child_pid);
                    let _ = child.kill();
                    break child.wait();
                }
                thread::sleep(poll_sleep);
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(15));
            }
            Err(e) => break Err(e),
        }
    };

    // INV-08: Ngay cả khi parent thoát 0 nhưng sinh tiến trình con ngầm (`sleep 300 & exit 0`, kể cả `setsid()`)
    // giữ mở pipe, ta bảo toàn 100% byte parent đã ghi vào shared buffer và kết thúc đúng hạn!
    let drain_budget = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_millis(120));
    if out_rx.recv_timeout(drain_budget).is_err() {
        #[cfg(unix)]
        kill_process_group(child_pid);
        let _ = out_rx.recv_timeout(Duration::from_millis(40));
    }
    let _ = err_rx.recv_timeout(Duration::from_millis(40));

    let stdout_bytes = out_buf.lock().map(|g| g.clone()).unwrap_or_default();
    let stderr_bytes = err_buf.lock().map(|g| g.clone()).unwrap_or_default();

    match exit_status {
        Ok(st) if !timed_out && st.success() => Ok(stdout_bytes),
        Ok(st) => {
            let err_txt = redact_secrets(String::from_utf8_lossy(&stderr_bytes).trim());
            if timed_out {
                Err(format!(
                    "Quá thời gian chờ ({:.1}s) khi chạy `{} {}`{}",
                    timeout.as_secs_f64(),
                    program,
                    args.join(" "),
                    if err_txt.is_empty() { String::new() } else { format!(": {err_txt}") }
                ))
            } else {
                let body = if err_txt.is_empty() {
                    redact_secrets(String::from_utf8_lossy(&stdout_bytes).trim())
                } else {
                    err_txt
                };
                Err(format!("Mã thoát {:?}: {}", st.code(), body))
            }
        }
        Err(e) => Err(format!("Lỗi chờ tiến trình '{program}': {e}")),
    }
}

pub(crate) fn run_bounded_command(
    dir: Option<&Path>,
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    timeout: Duration,
    max_attempts: usize,
) -> Result<String, String> {
    let attempts = max_attempts.max(1);
    let mut last_err = String::new();
    for attempt in 1..=attempts {
        match run_bounded_raw_bytes(dir, program, args, envs, timeout) {
            Ok(bytes) => {
                return Ok(String::from_utf8_lossy(&bytes)
                    .trim_end_matches(&['\n', '\r'][..])
                    .to_string());
            }
            Err(err) => {
                last_err = err;
                if attempt < attempts {
                    eprintln!(
                        "[git-network] Lần {attempt}/{attempts} gặp lỗi ({last_err}); tự động thử lại..."
                    );
                    thread::sleep(Duration::from_millis(250));
                }
            }
        }
    }
    Err(last_err)
}

pub(crate) fn run_git_network_bounded_in(
    dir: Option<&Path>,
    args: &[&str],
    timeout_secs: u64,
    max_attempts: usize,
) -> Result<String, String> {
    let mut full_args = vec![
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=20",
        "-c",
        "http.postBuffer=524288000",
    ];
    full_args.extend_from_slice(args);
    let envs = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
        (
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=2",
        ),
    ];
    run_bounded_command(
        dir,
        "git",
        &full_args,
        &envs,
        Duration::from_secs(timeout_secs.max(5)),
        max_attempts,
    )
}

fn run_git_fatal(args: &[&str]) -> String {
    match run_git_opt(args, true) {
        Ok(s) => s,
        Err(stderr) => fail_json(&format!("Lệnh git thất bại: git {}", args.join(" ")), Some(json!(stderr))),
    }
}

fn read_token_from_file(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let line = text
        .lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let val = token_assign_re()
        .captures(line)
        .map(|c| c[1].trim().to_string())
        .unwrap_or_else(|| line.to_string());
    let unquoted = val
        .trim_matches(|c| c == '\'' || c == '"')
        .trim()
        .to_string();
    if unquoted.is_empty() { None } else { Some(unquoted) }
}

pub(crate) fn resolve_token() -> (Option<String>, Option<String>) {
    if let Ok(t) = env::var("GITLAB_TOKEN") {
        let s = t.trim().to_string();
        if !s.is_empty() {
            return (Some(s), Some("env:GITLAB_TOKEN".to_string()));
        }
    }
    if let Ok(t) = env::var("COGAIN_GITLAB_TOKEN") {
        let s = t.trim().to_string();
        if !s.is_empty() {
            return (Some(s), Some("env:COGAIN_GITLAB_TOKEN".to_string()));
        }
    }
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut add = |p: PathBuf, label: &str| {
        let abs = fs::canonicalize(&p).unwrap_or(p);
        if seen.insert(abs.clone()) {
            candidates.push((abs, label.to_string()));
        }
    };
    if let Ok(top) = run_git_opt(&["rev-parse", "--show-toplevel"], false) {
        if !top.is_empty() {
            add(
                PathBuf::from(top).join(".agent").join(".config").join("gitlabtoken"),
                "file:.agent/.config/gitlabtoken",
            );
        }
    }
    if let Ok(common) = run_git_opt(&["rev-parse", "--git-common-dir"], false) {
        if !common.is_empty() {
            if let Some(main_root) = Path::new(&common).parent() {
                add(
                    main_root.join(".agent").join(".config").join("gitlabtoken"),
                    "file:<main-repo>/.agent/.config/gitlabtoken",
                );
            }
        }
    }
    if let Ok(home) = env::var("HOME") {
        add(
            PathBuf::from(home).join(".config").join("cogain").join("gitlab-token"),
            "file:~/.config/cogain/gitlab-token",
        );
    }
    for (p, label) in candidates {
        if let Some(tok) = read_token_from_file(&p) {
            return (Some(tok), Some(label));
        }
    }
    (None, None)
}

fn require_token() -> (String, String) {
    let (tok, src) = resolve_token();
    match tok {
        Some(t) => (t, src.unwrap_or_default()),
        None => fail_json(
            "Chưa cấu hình GitLab token. Hãy tạo Personal Access Token có quyền `api` trên GitLab và lưu vào `.agent/.config/gitlabtoken` (chmod 600), `~/.config/cogain/gitlab-token`, hoặc biến môi trường `GITLAB_TOKEN`.",
            None,
        ),
    }
}

pub(crate) fn try_parse_gitlab_remote(remote: &str) -> Result<(String, String), String> {
    let raw_url = run_git_opt(&["remote", "get-url", remote], true)
        .map_err(|stderr| format!("Lệnh git thất bại: git remote get-url {remote} ({stderr})"))?;
    let mut base_url: String;
    let project_path: String;

    if raw_url.to_ascii_lowercase().starts_with("http://")
        || raw_url.to_ascii_lowercase().starts_with("https://")
    {
        let (scheme, rest) = raw_url.split_once("://").unwrap();
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        base_url = format!("{scheme}://{host}");
        project_path = path
            .trim_start_matches('/')
            .trim_end_matches(".git")
            .trim_end_matches(".GIT")
            .to_string();
    } else if let Some(c) = ssh_url_re().captures(&raw_url) {
        let host = &c[1];
        let scheme = if host.ends_with(&local_tld()) { "http" } else { "https" };
        base_url = format!("{scheme}://{host}");
        project_path = c[2]
            .trim_start_matches('/')
            .trim_end_matches(".git")
            .to_string();
    } else if let Some(c) = scp_url_re().captures(&raw_url) {
        let host = &c[1];
        let scheme = if host.ends_with(&local_tld()) { "http" } else { "https" };
        base_url = format!("{scheme}://{host}");
        project_path = c[2]
            .trim_start_matches('/')
            .trim_end_matches(".git")
            .to_string();
    } else {
        return Err(format!(
            "Không thể phân tích remote URL '{remote}'. Hãy kiểm tra lại git remote hoặc đặt biến môi trường GITLAB_URL."
        ));
    }

    if let Ok(u) = env::var("GITLAB_URL") {
        let t = u.trim().trim_end_matches('/').to_string();
        if !t.is_empty() {
            base_url = t;
        }
    }
    if base_url.is_empty() || project_path.is_empty() {
        return Err(format!(
            "Remote '{remote}' không có đủ thông tin GitLab host hoặc project path."
        ));
    }
    Ok((base_url, project_path))
}

fn parse_gitlab_remote(remote: &str) -> (String, String) {
    match try_parse_gitlab_remote(remote) {
        Ok(pair) => pair,
        Err(msg) => fail_json(&msg, None),
    }
}

pub(crate) fn redact_secrets(text: &str) -> String {
    let s = redact_pwd_re().replace_all(text, "${1}[REDACTED]");
    let s = redact_hdr_re().replace_all(&s, "PRIVATE-TOKEN:[REDACTED]");
    redact_glpat_re()
        .replace_all(&s, "glpat-[REDACTED]")
        .into_owned()
}

pub(crate) fn curl_json(
    base_url: &str,
    token: &str,
    path: &str,
    method: &str,
    body: Option<&Value>,
    timeout_secs: u64,
    non_fatal: bool,
) -> Result<Value, String> {
    let full_url = format!("{base_url}/api/v4{path}");
    let timeout_str = timeout_secs.to_string();
    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "--max-time",
        &timeout_str,
        "-X",
        method,
        "-H",
        &format!("PRIVATE-TOKEN: {token}"),
        "-H",
        "Accept: application/json",
    ]);
    let body_str = body.map(|b| serde_json::to_string(b).unwrap_or_default());
    if let Some(ref b) = body_str {
        cmd.args(["-H", "Content-Type: application/json", "-d", b]);
    }
    cmd.args(["-w", "\n__COGAIN_HTTP__:%{http_code}", &full_url])
        .stdin(Stdio::null());

    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            if non_fatal {
                return Err(format!("Không thể kết nối tới GitLab API: {e}"));
            }
            fail_json(&format!("Không thể kết nối tới GitLab API tại {base_url}."), Some(json!(e.to_string())));
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if non_fatal {
            return Err(format!("Không thể kết nối tới GitLab API ({stderr})"));
        }
        fail_json(&format!("Không thể kết nối tới GitLab API tại {base_url}."), Some(json!(stderr)));
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body_txt, http_code) = match text.rsplit_once("\n__COGAIN_HTTP__:") {
        Some((b, c)) => (b, c.trim().parse::<u16>().unwrap_or(0)),
        None => (text.as_str(), 0),
    };
    let parsed: Value = if body_txt.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body_txt).unwrap_or_else(|_| {
            json!({ "raw": body_txt.chars().take(500).collect::<String>() })
        })
    };
    if !(200..300).contains(&http_code) {
        if non_fatal {
            return Err(format!("GitLab API lỗi HTTP {http_code}."));
        }
        let hint = if http_code == 401 || http_code == 403 {
            Some("Token GitLab không hợp lệ, đã hết hạn hoặc thiếu quyền `api`.")
        } else {
            None
        };
        fail_json(
            &format!("GitLab API lỗi HTTP {http_code} ({method} {path})"),
            Some(json!({ "hint": hint, "response": parsed })),
        );
    }
    Ok(parsed)
}

fn curl_text(base_url: &str, token: &str, path: &str) -> Option<String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-H",
            &format!("PRIVATE-TOKEN: {token}"),
            "-H",
            "Accept: text/plain",
            &format!("{base_url}/api/v4{path}"),
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn normalize_sha(v: Option<&str>) -> Option<String> {
    v.filter(|s| sha_hex_re().is_match(s)).map(|s| s.to_ascii_lowercase())
}

fn resolve_base_ref(remote: &str, target: &str, skip_fetch: bool) -> (String, Option<String>) {
    let mut fetch_warn = None;
    if !skip_fetch && run_git_network_bounded_in(None, &["fetch", remote, target], 45, 2).is_err() {
        fetch_warn = Some(format!(
            "Không thể fetch '{remote}/{target}', đang dùng ref local hiện có."
        ));
    }
    let remote_ref = format!("{remote}/{target}");
    if run_git_opt(&["rev-parse", "--verify", "--quiet", &remote_ref], false).is_ok() {
        return (remote_ref, fetch_warn);
    }
    if run_git_opt(&["rev-parse", "--verify", "--quiet", target], false).is_ok() {
        return (target.to_string(), fetch_warn);
    }
    fail_json(
        &format!("Không tìm thấy nhánh đích '{target}' hoặc '{remote_ref}'."),
        None,
    );
}

struct InspectInfo {
    source_branch: String,
    target_branch: String,
    base_ref: String,
    fetch_warning: Option<String>,
    is_protected_source: bool,
    ahead_count: usize,
    working_tree: Value,
    commits: Vec<(String, String, String)>,
    changed_files: Vec<String>,
    diff_stat: String,
    be_services: Vec<String>,
    fe_services: Vec<String>,
    migration_services: Vec<String>,
    building_blocks_changed: bool,
    fe_shared_changed: bool,
    ci_or_root_changed: bool,
    proto_files: Vec<String>,
    req_svc_ver_files: Vec<String>,
    req_be_ver_files: Vec<String>,
    base_url: String,
    project_path: String,
    token_configured: bool,
    token_source: Option<String>,
}

fn inspect_branch(target: &str, remote: &str, skip_fetch: bool) -> InspectInfo {
    let source_branch = run_git_fatal(&["rev-parse", "--abbrev-ref", "HEAD"]);
    let (base_ref, fetch_warning) = resolve_base_ref(remote, target, skip_fetch);
    let (base_url, project_path) = parse_gitlab_remote(remote);
    let (token, token_source) = resolve_token();

    let status_out = run_git_fatal(&["status", "--porcelain"]);
    let status_lines: Vec<String> = status_out
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    let untracked = status_lines.iter().filter(|l| l.starts_with("?? ")).count();
    let modified = status_lines.len() - untracked;

    let range = format!("{base_ref}..HEAD");
    let log_raw = run_git_fatal(&["log", &range, "--format=%H%x1f%s%x1f%b%x1e"]);
    let mut commits = Vec::new();
    for chunk in log_raw.split('\x1e') {
        let c = chunk.trim();
        if c.is_empty() {
            continue;
        }
        let parts: Vec<&str> = c.split('\x1f').collect();
        let hash = parts.first().copied().unwrap_or("").chars().take(8).collect();
        let subj = parts.get(1).copied().unwrap_or("").trim().to_string();
        let body = parts.get(2).copied().unwrap_or("").trim().to_string();
        commits.push((hash, subj, body));
    }

    let triple = format!("{base_ref}...HEAD");
    let files_raw = run_git_fatal(&["diff", "--name-only", &triple]);
    let changed_files: Vec<String> = files_raw
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let diff_stat = run_git_fatal(&["diff", "--stat", &triple]);

    let mut be = BTreeSet::new();
    let mut fe = BTreeSet::new();
    let mut mig = BTreeSet::new();
    let mut bb_changed = false;
    let mut fe_shared = false;
    let mut ci_root = false;
    let mut proto_files = Vec::new();
    let mut req_svc = Vec::new();
    let mut req_be = Vec::new();

    for file in &changed_files {
        for &(prefix, svc) in BACKEND_SERVICE_MAP {
            if file.starts_with(prefix) {
                be.insert(svc.to_string());
                if migration_file_re().is_match(file) {
                    mig.insert(svc.to_string());
                }
            }
        }
        for &(prefix, app) in FRONTEND_APP_MAP {
            if file.starts_with(prefix) {
                fe.insert(app.to_string());
            }
        }
        if file.starts_with("backend/src/BuildingBlocks/") {
            bb_changed = true;
        }
        if file.starts_with("frontend/shared/") {
            fe_shared = true;
        }
        if file.starts_with(".gitlab")
            || file == "package.json"
            || file == "pnpm-lock.yaml"
            || file == "backend/CogainSolution.sln"
        {
            ci_root = true;
        }
        if file.ends_with(".proto") || proto_or_grpc_re().is_match(file) {
            proto_files.push(file.clone());
        }
        if appsettings_file_re().is_match(file) {
            let diff = run_git_opt(&["diff", &triple, "--", file], false).unwrap_or_default();
            if diff.contains("RequiredServiceVersions") {
                req_svc.push(file.clone());
            }
        }
        if req_be_ver_re().is_match(file) {
            req_be.push(file.clone());
        }
    }

    let is_prot = matches!(source_branch.as_str(), "HEAD" | "develop" | "main" | "master")
        || source_branch == target;

    InspectInfo {
        source_branch,
        target_branch: target.to_string(),
        base_ref,
        fetch_warning,
        is_protected_source: is_prot,
        ahead_count: commits.len(),
        working_tree: json!({
            "dirty": !status_lines.is_empty(),
            "modifiedCount": modified,
            "untrackedCount": untracked,
            "sampleFiles": status_lines.iter().take(15).collect::<Vec<_>>(),
        }),
        commits,
        changed_files,
        diff_stat,
        be_services: be.into_iter().collect(),
        fe_services: fe.into_iter().collect(),
        migration_services: mig.into_iter().collect(),
        building_blocks_changed: bb_changed,
        fe_shared_changed: fe_shared,
        ci_or_root_changed: ci_root,
        proto_files,
        req_svc_ver_files: req_svc,
        req_be_ver_files: req_be,
        base_url,
        project_path,
        token_configured: token.is_some(),
        token_source,
    }
}

fn info_to_json(info: &InspectInfo, remote: &str) -> Value {
    let commits_json: Vec<Value> = info
        .commits
        .iter()
        .map(|(h, s, b)| json!({ "hash": h, "subject": s, "body": b }))
        .collect();
    json!({
        "ok": true,
        "sourceBranch": info.source_branch,
        "targetBranch": info.target_branch,
        "baseRef": info.base_ref,
        "fetchWarning": info.fetch_warning,
        "isProtectedSource": info.is_protected_source,
        "aheadCount": info.ahead_count,
        "workingTree": info.working_tree,
        "commits": commits_json,
        "changedFileCount": info.changed_files.len(),
        "changedFiles": info.changed_files,
        "diffStat": info.diff_stat,
        "detectedServices": {
            "backend": info.be_services,
            "frontend": info.fe_services,
            "migrationServices": info.migration_services,
            "sharedFlags": {
                "buildingBlocksChanged": info.building_blocks_changed,
                "frontendSharedChanged": info.fe_shared_changed,
                "ciOrRootChanged": info.ci_or_root_changed,
            }
        },
        "versionSignals": {
            "protoOrGrpcFiles": info.proto_files,
            "requiredServiceVersionFiles": info.req_svc_ver_files,
            "requiredBackendVersionFiles": info.req_be_ver_files,
        },
        "remoteInfo": {
            "remote": remote,
            "baseUrl": info.base_url,
            "projectPath": info.project_path,
        },
        "tokenConfigured": {
            "configured": info.token_configured,
            "source": info.token_source,
        }
    })
}

fn build_draft_description(target: &str, remote: &str, skip_fetch: bool) -> (InspectInfo, String) {
    let info = inspect_branch(target, remote, skip_fetch);
    let be_set: HashSet<&str> = info.be_services.iter().map(|s| s.as_str()).collect();
    let fe_set: HashSet<&str> = info.fe_services.iter().map(|s| s.as_str()).collect();
    let be_order = [
        "hr-api",
        "masterdata-api",
        "workflow-api",
        "servicedesk-api",
        "erp-api",
        "crm-api",
        "apigw",
    ];
    let fe_order = [
        "hrm-web",
        "helpdesk-web",
        "inter-web",
        "workflow-web",
        "bizdoc-web",
        "erp-web",
        "crm-web",
    ];

    let mut lines = Vec::new();
    lines.push("## Mô tả thay đổi".to_string());
    lines.push(String::new());
    if info.commits.is_empty() {
        lines.push("- <Mô tả ngắn gọn thay đổi>".to_string());
    } else {
        for (_, subj, _) in &info.commits {
            lines.push(format!("- {subj}"));
        }
    }
    lines.push(String::new());
    lines.push("## Service thay đổi / cần tag lại sau khi merge".to_string());
    lines.push(String::new());
    lines.push("**Backend:**".to_string());
    lines.push(String::new());
    for s in be_order {
        let mark = if be_set.contains(s) { "x" } else { " " };
        lines.push(format!("- [{mark}] {s}"));
    }
    lines.push(String::new());
    lines.push("**Frontend:**".to_string());
    lines.push(String::new());
    for s in fe_order {
        let mark = if fe_set.contains(s) { "x" } else { " " };
        lines.push(format!("- [{mark}] {s}"));
    }
    lines.push(String::new());
    lines.push("## Checklist tương thích version (BE gRPC / FE)".to_string());
    lines.push(String::new());
    if info.proto_files.is_empty() {
        lines.push("- [x] MR này **không** đổi contract gRPC nào (proto, RPC method, response DTO của endpoint đang được service khác gọi tới)".to_string());
    } else {
        lines.push(format!(
            "<!-- Phát hiện thay đổi gRPC/Proto: {} -->",
            info.proto_files.join(", ")
        ));
        lines.push("- [ ] Thay đổi này **backward-compatible** (không xóa/đổi field, không đổi kiểu, không đổi field number)".to_string());
        lines.push("- [ ] Thay đổi này **breaking** -> đã **bump MAJOR version** và thông báo team phụ thuộc".to_string());
    }
    lines.push(String::new());
    let m1 = if info.req_svc_ver_files.is_empty() { " " } else { "x" };
    let m2 = if info.req_be_ver_files.is_empty() { " " } else { "x" };
    lines.push(format!("- [{m1}] Đã cập nhật `RequiredServiceVersions` trong `appsettings.json` của service mình (nếu cần version BE khác mới hơn)"));
    lines.push(format!("- [{m2}] Đã cập nhật `REQUIRED_BACKEND_VERSIONS` trong `src/lib/required-backend-versions.ts` (nếu FE gọi endpoint mới)"));
    lines.push(String::new());
    lines.push("## Test".to_string());
    lines.push(String::new());
    lines.push("- Validation: not run - not requested (cổng biên dịch tự chạy khi submit Ready)".to_string());
    lines.push(String::new());
    let md = lines.join("\n");
    (info, md)
}

fn parse_mr_flags(args: &[String]) -> (&str, BTreeMap<String, String>) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    let mut flags = BTreeMap::new();
    let mut i = 1usize;
    while i < args.len() {
        let tok = &args[i];
        if let Some(rest) = tok.strip_prefix("--") {
            if let Some((k, v)) = rest.split_once('=') {
                flags.insert(k.to_string(), v.to_string());
            } else if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                i += 1;
                flags.insert(rest.to_string(), args[i].clone());
            } else {
                flags.insert(rest.to_string(), "true".to_string());
            }
        }
        i += 1;
    }
    (cmd, flags)
}

fn flag_bool(flags: &BTreeMap<String, String>, key: &str) -> bool {
    flags.get(key).map(|v| v != "false" && !v.is_empty()).unwrap_or(false)
}

const GATE_OWNER_SENTINEL: &str = ".cogain-mr-gate-owner.json";

const GATE_OVERLAY_FILES: &[&str] = &[
    "backend/fast-build.sh",
    "backend/Directory.Build.props",
    "backend/.editorconfig",
    ".editorconfig",
    "frontend/fast-check.sh",
    ".agent/harness/fastcheck/vite.fastcheck.config.mjs",
    ".agent/scripts/cogain-fast.sh",
    ".agent/scripts/ensure-rust-tools.sh",
];

fn gate_worktree_dir() -> PathBuf {
    if let Ok(custom) = env::var("COGAIN_MR_GATE_WORKTREE_DIR") {
        let t = custom.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    if let Ok(home) = env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".cache").join("cogain-mr-gate-worktree");
        }
    }
    env::temp_dir().join("cogain-mr-gate-worktree")
}

/// INV-09: Khóa kernel `flock(LOCK_EX | LOCK_NB)` thật trên file descriptor (tự nhả 0ms khi crash, không bao giờ cướp khóa giữa chừng build!).
fn acquire_kernel_flock(lock_path: &Path, timeout: Duration) -> Result<fs::File, String> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|e| format!("open lock {}: {e}", lock_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;
        let deadline = Instant::now() + timeout;
        loop {
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc == 0 {
                return Ok(file);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Quá hạn ({:.0}s) chờ khóa kernel flock tại {}",
                    timeout.as_secs_f64(),
                    lock_path.display()
                ));
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = timeout;
        Ok(file)
    }
}

/// INV-01: Đồng bộ 2 chiều overlay (thêm / cập nhật khi nguồn có; XÓA khi nguồn không còn file để tránh rò cấu hình cũ!).
fn sync_or_remove_overlay_file(src: &Path, dst: &Path) {
    if !src.is_file() {
        if dst.exists() || fs::symlink_metadata(dst).is_ok() {
            let _ = fs::remove_file(dst);
        }
        return;
    }
    let Ok(src_bytes) = fs::read(src) else {
        return;
    };
    if let Ok(dst_bytes) = fs::read(dst) {
        if dst_bytes == src_bytes {
            return;
        }
    }
    let _ = atomic_write_bytes(dst, &src_bytes);
    #[cfg(unix)]
    if let Ok(meta) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }
}

fn is_dir_empty(path: &Path) -> Result<bool, String> {
    let mut rd = fs::read_dir(path).map_err(|e| format!("read_dir {}: {e}", path.display()))?;
    Ok(rd.next().is_none())
}

fn sweep_stray_ignored_sources(gate_wt: &Path) {
    let Ok(raw) = run_bounded_raw_bytes(
        Some(gate_wt),
        "git",
        &["status", "--ignored", "--porcelain=v1", "-z", "-uall", "--", "backend/src", "frontend"],
        &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")],
        Duration::from_secs(10),
    ) else {
        return;
    };
    for rec in raw.split(|&b| b == 0) {
        if rec.len() >= 4 && &rec[..2] == b"!!" {
            if let Ok(rel) = std::str::from_utf8(&rec[3..]) {
                let clean = rel.trim_end_matches('/');
                if !GATE_OVERLAY_FILES.contains(&clean)
                    && shell_accel::is_anomalous_ignored_compiler_input(clean)
                {
                    let _ = fs::remove_file(gate_wt.join(clean));
                }
            }
        }
    }
}

/// INV-01 & P0-1: Chỉ thao tác trên thư mục dedicated có sentinel `.cogain-mr-gate-owner.json`, cấm tuyệt đối đụng worktree người dùng.
fn ensure_warm_gate_worktree(
    repo_root: &Path,
    sha: &str,
    gate_wt_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let gate_wt = gate_wt_override
        .map(Path::to_path_buf)
        .unwrap_or_else(gate_worktree_dir);
    let canon_repo = fs::canonicalize(repo_root)
        .map_err(|e| format!("Không thể canonicalize repo_root {}: {e}", repo_root.display()))?;

    let sentinel_path = gate_wt.join(GATE_OWNER_SENTINEL);
    let mut has_owner_sentinel = false;
    if gate_wt.exists() {
        let canon_gate = fs::canonicalize(&gate_wt)
            .map_err(|e| format!("Không thể canonicalize gate worktree {}: {e}", gate_wt.display()))?;
        if canon_gate == canon_repo
            || canon_repo.starts_with(&canon_gate)
            || canon_gate.starts_with(&canon_repo)
        {
            return Err(format!(
                "Từ chối dùng đường dẫn trùng hoặc lồng với repo đang làm việc: {}",
                canon_gate.display()
            ));
        }
        has_owner_sentinel = sentinel_path.is_file();
        if !has_owner_sentinel && !is_dir_empty(&gate_wt)? {
            return Err(format!(
                "Từ chối thao tác trên thư mục không thuộc sở hữu gate engine (thiếu {}): {}",
                GATE_OWNER_SENTINEL,
                gate_wt.display()
            ));
        }
    }

    let repo_str = canon_repo.to_string_lossy().to_string();
    let wt_str = gate_wt.to_string_lossy().to_string();

    let repo_common = run_git_opt(
        &["-C", &repo_str, "rev-parse", "--path-format=absolute", "--git-common-dir"],
        true,
    )
    .map(|p| fs::canonicalize(&p).unwrap_or_else(|_| PathBuf::from(p)))
    .map_err(|e| format!("Không xác định được git-common-dir của repo: {e}"))?;

    let wt_common = if has_owner_sentinel && gate_wt.join(".git").exists() {
        run_git_opt(
            &["-C", &wt_str, "rev-parse", "--path-format=absolute", "--git-common-dir"],
            true,
        )
        .ok()
        .map(|p| fs::canonicalize(&p).unwrap_or_else(|_| PathBuf::from(p)))
    } else {
        None
    };

    if has_owner_sentinel && wt_common.as_ref() == Some(&repo_common) {
        run_git_opt(&["-C", &wt_str, "checkout", "--detach", "--force", sha], true)
            .map_err(|e| format!("Không thể checkout commit {sha} tại warm gate worktree: {e}"))?;
        let _ = run_git_opt(&["-C", &wt_str, "clean", "-fd"], true);
    } else {
        if gate_wt.exists() {
            // Đã chứng minh ở trên: thư mục rỗng HOẶC có sentinel `.cogain-mr-gate-owner.json`
            fs::remove_dir_all(&gate_wt)
                .map_err(|e| format!("Không thể dọn warm gate worktree cũ {}: {e}", gate_wt.display()))?;
        }
        if let Some(parent) = gate_wt.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = run_git_opt(&["-C", &repo_str, "worktree", "prune"], true);
        run_git_opt(&["-C", &repo_str, "worktree", "add", "--detach", &wt_str, sha], true)
            .map_err(|e| format!("Không thể khởi tạo warm gate worktree tại {}: {e}", gate_wt.display()))?;
    }

    let owner_meta = json!({
        "owner": "cogain-mr-gate-engine",
        "epoch": shell_accel::POLICY_EPOCH,
        "gitCommonDir": repo_common.display().to_string(),
    });
    let _ = atomic_write_bytes(
        &sentinel_path,
        format!("{}\n", serde_json::to_string_pretty(&owner_meta).unwrap_or_default()).as_bytes(),
    );

    for &rel in GATE_OVERLAY_FILES {
        sync_or_remove_overlay_file(&canon_repo.join(rel), &gate_wt.join(rel));
    }
    sweep_stray_ignored_sources(&gate_wt);
    Ok(gate_wt)
}

fn existing_canonical_csprojs_at_sha(repo_root: &Path, sha: &str) -> Result<HashSet<String>, String> {
    let mut all_paths = Vec::new();
    for &(_, api, mig_opt) in shell_accel::CANONICAL_BE_SERVICES {
        all_paths.push(api);
        if let Some(m) = mig_opt {
            all_paths.push(m);
        }
    }
    let mut args = vec!["ls-tree", "--name-only", "-z", sha, "--"];
    args.extend(all_paths);
    let raw = run_bounded_raw_bytes(
        Some(repo_root),
        "git",
        &args,
        &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")],
        Duration::from_secs(10),
    )?;
    let mut out = HashSet::new();
    for rec in raw.split(|&b| b == 0) {
        if !rec.is_empty() {
            let s = std::str::from_utf8(rec)
                .map_err(|_| "Đường dẫn .csproj không hợp lệ UTF-8".to_string())?;
            out.insert(s.trim().replace('\\', "/"));
        }
    }
    Ok(out)
}

fn run_gate_step_bounded(
    work_dir: &Path,
    program: &str,
    args: &[&str],
    extra_envs: &[(&str, &str)],
    timeout_secs: u64,
) -> Result<(), String> {
    let exe_str = env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut envs: Vec<(&str, &str)> = vec![
        ("COGAIN_SKIP_CONE_RECEIPT", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
    ];
    if !exe_str.is_empty() {
        envs.push(("COGAIN_FAST_BIN", exe_str.as_str()));
    }
    envs.extend_from_slice(extra_envs);
    match run_bounded_raw_bytes(Some(work_dir), program, args, &envs, Duration::from_secs(timeout_secs)) {
        Ok(_) => Ok(()),
        Err(err) => {
            let clean = redact_secrets(&err);
            let lines: Vec<&str> = clean.lines().collect();
            Err(lines[lines.len().saturating_sub(60)..].join("\n"))
        }
    }
}

fn verify_pre_mr_compile_gate(repo_root: &Path, base_ref: &str, submitted_sha: &str) -> Value {
    verify_pre_mr_compile_gate_inner(repo_root, base_ref, submitted_sha, None)
}

fn verify_pre_mr_compile_gate_inner(
    repo_root: &Path,
    base_ref: &str,
    submitted_sha: &str,
    gate_wt_override: Option<&Path>,
) -> Value {
    let gate_t0 = Instant::now();
    let repo_str = repo_root.to_string_lossy().to_string();
    let sha = normalize_sha(Some(submitted_sha));
    let base_commit = run_git_opt(
        &["-C", &repo_str, "rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
        true,
    )
    .ok();
    let base_sha = normalize_sha(base_commit.as_deref());
    let (Some(sha), Some(base_sha)) = (sha, base_sha) else {
        fail_json(
            "Không xác định được SHA của nhánh hoặc nhánh đích để chạy cổng biên dịch trước MR.",
            Some(json!({ "baseRef": base_ref, "submittedSha": submitted_sha })),
        );
    };

    let merge_base_sha = run_git_opt(&["-C", &repo_str, "merge-base", &base_sha, &sha], true)
        .ok()
        .and_then(|s| normalize_sha(Some(&s)))
        .unwrap_or_else(|| base_sha.clone());

    let digest = shell_accel::cached_local_toolchain_digest(repo_root);
    let formal_spec = crate::lean_ops::inspect_mr_spec_drift(repo_root, &merge_base_sha, &sha);

    // INV-04: Byte-safe NUL-delimited diff + fail-closed project discovery (không bao giờ biến lỗi Git thành no-build-targets!)
    let range_spec = format!("{merge_base_sha}..{sha}");
    let diff_bytes = run_bounded_raw_bytes(
        Some(repo_root),
        "git",
        &["diff", "--name-status", "-z", "--no-renames", &range_spec],
        &[("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")],
        Duration::from_secs(15),
    )
    .unwrap_or_else(|e| {
        fail_json(
            "Không thể đọc diff để lập kế hoạch target biên dịch MR.",
            Some(json!({ "range": range_spec, "error": e })),
        )
    });
    let changed_files = shell_accel::parse_git_diff_name_status_z(&diff_bytes).unwrap_or_else(|e| {
        fail_json(
            "Danh sách tệp thay đổi trong MR chứa đường dẫn không hợp lệ.",
            Some(json!({ "error": e })),
        )
    });
    let existing_csprojs = existing_canonical_csprojs_at_sha(repo_root, &sha).unwrap_or_else(|e| {
        fail_json(
            "Không thể truy vấn danh sách .csproj tại commit MR (fail-closed INV-04).",
            Some(json!({ "submittedSha": sha, "error": e })),
        )
    });
    if changed_files.iter().any(|f| f.starts_with("backend/src/")) && existing_csprojs.is_empty() {
        fail_json(
            "Commit MR có thay đổi trong backend/src/ nhưng không tìm thấy bất kỳ canonical .csproj nào để kiểm chứng.",
            Some(json!({ "submittedSha": sha })),
        );
    }
    let (targets, route_apps) =
        shell_accel::select_mr_ci_targets_from_files(&changed_files, |p| existing_csprojs.contains(p));

    if targets.is_empty() {
        shell_accel::record_gate_slo_sample(
            Some(repo_root),
            "mr-compile-gate",
            "no-build-targets",
            gate_t0.elapsed().as_millis() as u64,
            15_000,
            true,
            &sha[..8],
        );
        return json!({
            "status": "pass",
            "cached": false,
            "mode": "no-build-targets",
            "targets": [],
            "formalSpec": formal_spec
        });
    }

    // O(1) Shared Git Snapshot chỉ quét đúng hợp nhất các cone_prefixes của targets được chọn (+ fe:lockfile nếu có FE)
    let mut snap_targets = targets.clone();
    if targets.iter().any(|t| matches!(t, CiTarget::FrontendApp(_)))
        && !snap_targets.contains(&CiTarget::FrontendLockfile)
    {
        snap_targets.push(CiTarget::FrontendLockfile);
    }
    let commit_snap =
        shell_accel::GitRepoSnapshot::capture_for_targets(repo_root, Some(&sha), &snap_targets)
            .unwrap_or_else(|e| {
                fail_json(
                    "Không thể chụp Merkle snapshot của commit MR.",
                    Some(json!({ "submittedSha": sha, "error": e })),
                )
            });
    let mut commit_digests: BTreeMap<String, String> = BTreeMap::new();
    for t in &targets {
        let d = commit_snap.cone_digest_for(t, &digest).unwrap_or_else(|e| {
            fail_json(
                "Không thể tính chữ ký Merkle Cone cho target MR.",
                Some(json!({ "target": t.key(), "error": e })),
            )
        });
        commit_digests.insert(t.key(), d);
    }
    let lock_commit_digest = commit_snap
        .cone_digest_for(&CiTarget::FrontendLockfile, &digest)
        .unwrap_or_default();

    let all_target_names: Vec<String> = targets.iter().map(|t| t.display_name()).collect();
    let uncertified: Vec<CiTarget> = targets
        .iter()
        .filter(|t| {
            let req_routes = matches!(t, CiTarget::FrontendApp(app) if route_apps.contains(app));
            let Some(cd) = commit_digests.get(&t.key()) else {
                return true;
            };
            !shell_accel::has_cone_receipt_from_digest(t, cd, &digest, req_routes)
        })
        .cloned()
        .collect();

    if uncertified.is_empty() {
        let elapsed_ms = gate_t0.elapsed().as_millis() as u64;
        eprintln!(
            "[pre-mr-compile-gate] PASS tức thì ({}ms) qua chứng chỉ Merkle Cone v2 cho commit {} ({}).",
            elapsed_ms,
            &sha[..8],
            all_target_names.join(", ")
        );
        shell_accel::record_gate_slo_sample(
            Some(repo_root),
            "mr-compile-gate",
            "merkle-cone-receipt",
            elapsed_ms,
            15_000,
            true,
            &all_target_names.join(","),
        );
        return json!({
            "status": "pass",
            "cached": true,
            "mode": "merkle-cone-receipt",
            "targets": all_target_names,
            "formalSpec": formal_spec
        });
    }

    let current_head = run_git_opt(&["-C", &repo_str, "rev-parse", "--verify", "HEAD"], true)
        .ok()
        .and_then(|s| normalize_sha(Some(&s)));
    let can_run_in_place = if current_head.as_deref() == Some(sha.as_str()) {
        match shell_accel::GitRepoSnapshot::capture_for_targets(repo_root, None, &uncertified) {
            Ok(wt_snap) if wt_snap.uncertifiable_reason.is_none() => uncertified.iter().all(|t| {
                wt_snap.cone_digest_for(t, &digest).ok().as_ref() == commit_digests.get(&t.key())
            }),
            _ => false,
        }
    } else {
        false
    };

    let (_gate_lock, work_dir, mode) = if can_run_in_place {
        (None, repo_root.to_path_buf(), "in-place-warm")
    } else {
        let target_gate_wt = gate_wt_override
            .map(Path::to_path_buf)
            .unwrap_or_else(gate_worktree_dir);
        let lock_path = target_gate_wt.with_extension("flock");
        let guard = acquire_kernel_flock(&lock_path, Duration::from_secs(60)).unwrap_or_else(|e| {
            fail_json(
                "Không thể lấy khóa kernel flock của warm gate worktree để kiểm tra biên dịch MR.",
                Some(json!({ "lock": lock_path.display().to_string(), "error": e })),
            )
        });
        let wt = ensure_warm_gate_worktree(repo_root, &sha, Some(&target_gate_wt)).unwrap_or_else(|e| {
            fail_json(
                "Không thể chuẩn bị persistent warm gate worktree cho cổng biên dịch MR.",
                Some(json!({ "submittedSha": sha, "error": e })),
            )
        });
        (Some(guard), wt, "persistent-warm-worktree")
    };

    let uncert_names: Vec<String> = uncertified.iter().map(|t| t.display_name()).collect();
    eprintln!(
        "[pre-mr-compile-gate] Kiểm tra biên dịch ({mode}) cho commit {} ({})...",
        &sha[..8],
        uncert_names.join(", ")
    );

    let revoke_and_fail = |step_msg: &str, details: Value| -> ! {
        for t in &uncertified {
            if let Some(cd) = commit_digests.get(&t.key()) {
                shell_accel::revoke_cone_receipt_digest(t, cd);
            }
        }
        shell_accel::record_gate_slo_sample(
            Some(repo_root),
            "mr-compile-gate",
            mode,
            gate_t0.elapsed().as_millis() as u64,
            15_000,
            false,
            step_msg,
        );
        fail_json(step_msg, Some(details))
    };

    let be_csprojs: Vec<String> = uncertified
        .iter()
        .filter_map(|t| match t {
            CiTarget::BackendCsproj(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    if !be_csprojs.is_empty() {
        let build_target = if be_csprojs.len() == 1 {
            be_csprojs[0].clone()
        } else {
            let slnf_rel = "backend/obj/.mr-gate.slnf";
            let slnf_abs = work_dir.join(slnf_rel);
            if let Err(e) = shell_accel::write_minimal_slnf(&work_dir, &slnf_abs, &be_csprojs) {
                revoke_and_fail(
                    "Không thể tạo .slnf tối giản cho cổng biên dịch Backend.",
                    json!({ "targets": be_csprojs, "error": e }),
                );
            }
            slnf_rel.to_string()
        };

        let self_bin = env::current_exe().ok().and_then(|p| {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name == "cogain-fast" || name == "cogain-fast.exe" {
                Some(p.to_string_lossy().to_string())
            } else {
                None
            }
        });
        let be_envs = [
            ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
            ("DOTNET_NOLOGO", "1"),
            ("COGAIN_SKIP_CONE_RECEIPT", "1"),
        ];
        let be_res = if let Some(ref bin) = self_bin {
            run_gate_step_bounded(
                &work_dir,
                bin,
                &["build-be", &build_target],
                &be_envs,
                300,
            )
        } else if work_dir.join("backend/fast-build.sh").is_file() {
            run_gate_step_bounded(
                &work_dir,
                "bash",
                &["backend/fast-build.sh", &build_target],
                &be_envs,
                300,
            )
        } else {
            run_gate_step_bounded(
                &work_dir,
                "dotnet",
                &[
                    "build",
                    &build_target,
                    "-m",
                    "/p:RunAnalyzers=false",
                    "/p:EnforceCodeStyleInBuild=false",
                    "/nologo",
                    "/clp:ErrorsOnly",
                ],
                &be_envs,
                300,
            )
        };
        if let Err(tail) = be_res {
            revoke_and_fail(
                &format!("Cổng biên dịch Backend ({mode}) thất bại trên '{build_target}' trước khi đẩy/merge MR."),
                json!({ "mode": mode, "target": build_target, "output_tail": tail }),
            );
        }
    }

    let need_lockfile_verify = uncertified.contains(&CiTarget::FrontendLockfile);
    let fe_apps: Vec<String> = uncertified
        .iter()
        .filter_map(|t| match t {
            CiTarget::FrontendApp(app) => Some(app.clone()),
            _ => None,
        })
        .collect();
    if need_lockfile_verify || !fe_apps.is_empty() {
        let lock_stamp_file = work_dir.join("node_modules").join(".cogain-lock-digest");
        let current_lock_stamp = fs::read_to_string(&lock_stamp_file)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let need_pnpm_install = need_lockfile_verify
            || !work_dir.join("node_modules/.modules.yaml").is_file()
            || (mode == "persistent-warm-worktree" && current_lock_stamp != lock_commit_digest);
        if need_pnpm_install {
            if let Err(tail) = run_gate_step_bounded(
                &work_dir,
                "pnpm",
                &["install", "--frozen-lockfile", "--prefer-offline"],
                &[("CI", "true")],
                300,
            ) {
                revoke_and_fail(
                    "Kiểm tra lockfile (`pnpm install --frozen-lockfile`) thất bại trước khi đẩy/merge MR.",
                    json!({ "mode": mode, "output_tail": tail }),
                );
            }
            if !lock_commit_digest.is_empty() && work_dir.join("node_modules").is_dir() {
                let _ = atomic_write_bytes(&lock_stamp_file, format!("{lock_commit_digest}\n").as_bytes());
            }
        }
    }

    if !fe_apps.is_empty() {
        // Chỉ sinh lại route khi app có thay đổi trong src/routes; các app khác không cần bước này.
        let routes_changed = fe_apps.iter().any(|a| route_apps.contains(a));
        let self_bin = env::current_exe().ok().and_then(|p| {
            let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name == "cogain-fast" || name == "cogain-fast.exe" {
                Some(p.to_string_lossy().to_string())
            } else {
                None
            }
        });
        if let Some(ref bin) = self_bin {
            let mut fc_args: Vec<&str> = vec!["check-fe"];
            if routes_changed {
                fc_args.push("--routes");
            }
            for app in &fe_apps {
                fc_args.push(app.as_str());
            }
            if let Err(tail) = run_gate_step_bounded(
                &work_dir,
                bin,
                &fc_args,
                &[("COGAIN_SKIP_CONE_RECEIPT", "1")],
                300,
            ) {
                revoke_and_fail(
                    &format!(
                        "Cổng kiểm tra Frontend ({mode}) thất bại trên '{}' trước khi đẩy/merge MR.",
                        fe_apps.join(", ")
                    ),
                    json!({ "mode": mode, "apps": fe_apps, "output_tail": tail }),
                );
            }
        } else if work_dir.join("frontend/fast-check.sh").is_file() {
            let mut fc_args: Vec<&str> = vec!["frontend/fast-check.sh"];
            if routes_changed {
                fc_args.push("--routes");
            }
            for app in &fe_apps {
                fc_args.push(app.as_str());
            }
            if let Err(tail) = run_gate_step_bounded(&work_dir, "bash", &fc_args, &[], 300) {
                revoke_and_fail(
                    &format!(
                        "Cổng kiểm tra Frontend ({mode}) thất bại trên '{}' trước khi đẩy/merge MR.",
                        fe_apps.join(", ")
                    ),
                    json!({ "mode": mode, "apps": fe_apps, "output_tail": tail }),
                );
            }
        } else {
            for app in &fe_apps {
                let pkg = if app == "interactive" {
                    "@cogain/inter".to_string()
                } else {
                    format!("@cogain/{app}")
                };
                for sub_args in [
                    vec!["--filter", pkg.as_str(), "generate:routes"],
                    vec!["--filter", pkg.as_str(), "exec", "tsgo", "-b", "--checkers", "2"],
                ] {
                    if let Err(tail) = run_gate_step_bounded(&work_dir, "pnpm", &sub_args, &[], 300) {
                        revoke_and_fail(
                            &format!("Cổng kiểm tra Frontend ({mode}) thất bại trên '{app}'."),
                            json!({ "mode": mode, "app": app, "output_tail": tail }),
                        );
                    }
                }
            }
        }
    }

    // INV-07 Anti-TOCTOU: Nếu build in-place trên working tree, kiểm tra lại S_post == S_commit trước khi cấp receipt!
    if mode == "in-place-warm" {
        if let Ok(post_wt) =
            shell_accel::GitRepoSnapshot::capture_for_targets(repo_root, None, &uncertified)
        {
            if post_wt.uncertifiable_reason.is_none() {
                for t in &uncertified {
                    if let Some(cd) = commit_digests.get(&t.key()) {
                        if post_wt.cone_digest_for(t, &digest).ok().as_ref() == Some(cd) {
                            let _ = shell_accel::write_cone_receipt_digest(t, cd, &digest, mode, true);
                        }
                    }
                }
            }
        }
    } else {
        for t in &uncertified {
            if let Some(cd) = commit_digests.get(&t.key()) {
                let _ = shell_accel::write_cone_receipt_digest(t, cd, &digest, mode, true);
            }
        }
    }

    let elapsed_ms = gate_t0.elapsed().as_millis() as u64;
    shell_accel::record_gate_slo_sample(
        Some(repo_root),
        "mr-compile-gate",
        mode,
        elapsed_ms,
        15_000,
        true,
        &uncert_names.join(","),
    );
    json!({
        "status": "pass",
        "cached": false,
        "mode": mode,
        "targets": all_target_names,
        "formalSpec": formal_spec
    })
}

fn read_mergeability(
    base_url: &str,
    token: &str,
    encoded_proj: &str,
    iid: &str,
    submitted_sha: &str,
) -> (Option<Value>, Option<String>) {
    let base_path = format!("/projects/{encoded_proj}/merge_requests/{}", url_encode(iid));
    let mut latest = match curl_json(
        base_url,
        token,
        &format!("{base_path}?with_merge_status_recheck=true"),
        "GET",
        None,
        3,
        true,
    ) {
        Ok(v) => v,
        Err(e) => return (None, Some(e)),
    };
    let mut reason = None;
    for _ in 0..2 {
        let dms = latest
            .get("detailed_merge_status")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mr_sha = normalize_sha(latest.get("sha").and_then(|v| v.as_str()));
        let sub_sha = normalize_sha(Some(submitted_sha));
        let recheck = matches!(dms, "" | "unchecked" | "checking" | "preparing" | "approvals_syncing");
        if mr_sha.is_some() && mr_sha == sub_sha && !recheck {
            break;
        }
        thread::sleep(Duration::from_millis(750));
        match curl_json(base_url, token, &base_path, "GET", None, 3, true) {
            Ok(v) => latest = v,
            Err(e) => {
                reason = Some(e);
                break;
            }
        }
    }
    (Some(latest), reason)
}

fn build_mergeability_report(
    mr_opt: Option<&Value>,
    reason: Option<&str>,
    submitted_sha: &str,
    remote: &str,
    target: &str,
) -> Value {
    let status_val = mr_opt
        .and_then(|m| m.get("detailed_merge_status"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let state_val = mr_opt.and_then(|m| m.get("state")).and_then(|v| v.as_str());
    let sha_matches = mr_opt
        .and_then(|m| m.get("sha"))
        .and_then(|v| v.as_str())
        .and_then(|s| normalize_sha(Some(s)))
        .zip(normalize_sha(Some(submitted_sha)))
        .map(|(a, b)| a == b)
        .unwrap_or(false);
    let conflict = sha_matches
        && (status_val == Some("conflict")
            || mr_opt
                .and_then(|m| m.get("has_conflicts"))
                .and_then(|v| v.as_bool())
                == Some(true));
    let draft = mr_opt.and_then(|m| m.get("draft")).and_then(|v| v.as_bool()) == Some(true)
        || status_val == Some("draft_status");

    let pipeline = mr_opt.and_then(|m| m.get("head_pipeline"));
    let pipe_status = pipeline.and_then(|p| p.get("status")).and_then(|v| v.as_str());
    let pipe_url = pipeline.and_then(|p| p.get("web_url")).and_then(|v| v.as_str());

    let (status, mut next_step): (&str, String) = if conflict {
        (
            "blocked",
            "Đã xác nhận conflict. Hãy review cả hai phía trong worktree riêng trước khi resolve."
                .to_string(),
        )
    } else if mr_opt.is_none() || !sha_matches {
        (
            "unknown",
            "SHA trên GitLab chưa khớp HEAD đã gửi hoặc không đọc được MR.".to_string(),
        )
    } else if state_val.unwrap_or("").is_empty() {
        (
            "pending",
            "GitLab chưa trả về trạng thái MR. Hãy kiểm tra lại trên GitLab.".to_string(),
        )
    } else if matches!(state_val, Some("closed" | "merged" | "locked")) {
        (
            "blocked",
            format!("MR đang ở trạng thái {}.", state_val.unwrap_or("")),
        )
    } else if draft {
        ("blocked", "MR đang ở Draft. Hãy chuyển sang Ready khi sẵn sàng.".to_string())
    } else if status_val == Some("mergeable") {
        (
            "mergeable",
            "HEAD đã gửi khớp MR, MR Ready và GitLab xác nhận có thể merge.".to_string(),
        )
    } else if matches!(
        status_val,
        Some("unchecked" | "checking" | "preparing" | "approvals_syncing" | "ci_still_running")
    ) {
        (
            "pending",
            "GitLab đang xử lý mergeability hoặc CI đang chạy.".to_string(),
        )
    } else {
        (
            "blocked",
            format!(
                "MR đang bị chặn bởi trạng thái '{}'.",
                status_val.unwrap_or("unknown")
            ),
        )
    };
    let _ = (remote, target);
    if let Some(r) = reason {
        if mr_opt.is_some() {
            next_step = format!("Không thể đọc lại mergeability ({r}). {next_step}");
        }
    }
    json!({
        "status": status,
        "detailed_merge_status": status_val,
        "has_conflicts": if conflict { json!(true) } else { Value::Null },
        "pipeline_status": pipe_status,
        "pipeline_url": pipe_url,
        "next_step": next_step,
        "conflicted_files": Value::Null,
    })
}

fn fetch_pipeline_jobs(base_url: &str, token: &str, encoded_proj: &str, pid: i64) -> Vec<Value> {
    let mut jobs = Vec::new();
    for page in 1..=20 {
        let Ok(v) = curl_json(
            base_url,
            token,
            &format!("/projects/{encoded_proj}/pipelines/{pid}/jobs?per_page=100&page={page}"),
            "GET",
            None,
            REQUEST_TIMEOUT_SECS,
            false,
        ) else {
            break;
        };
        let Some(arr) = v.as_array() else { break };
        let len = arr.len();
        jobs.extend(arr.iter().cloned());
        if len < 100 {
            break;
        }
    }
    jobs
}

fn watch_develop_pipeline(
    base_url: &str,
    token: &str,
    encoded_proj: &str,
    sha: &str,
    ref_name: &str,
    expected_services: &[String],
    timeout_mins: u64,
    poll_secs: u64,
) -> Value {
    let norm_sha = normalize_sha(Some(sha))
        .unwrap_or_else(|| fail_json("SHA commit theo dõi pipeline không hợp lệ.", Some(json!({ "sha": sha }))));
    let spawn_deadline = Instant::now() + Duration::from_millis(MR_PIPELINE_SPAWN_WAIT_MS);
    let mut pipeline: Option<Value> = None;
    while Instant::now() <= spawn_deadline {
        if let Ok(v) = curl_json(
            base_url,
            token,
            &format!(
                "/projects/{encoded_proj}/pipelines?sha={norm_sha}&ref={}&per_page=10",
                url_encode(ref_name)
            ),
            "GET",
            None,
            REQUEST_TIMEOUT_SECS,
            false,
        ) {
            if let Some(arr) = v.as_array() {
                if !arr.is_empty() {
                    pipeline = arr
                        .iter()
                        .max_by_key(|p| p.get("id").and_then(|x| x.as_i64()).unwrap_or(0))
                        .cloned();
                    break;
                }
            }
        }
        thread::sleep(Duration::from_millis(MR_PIPELINE_SPAWN_POLL_MS));
    }
    let mut pipe = pipeline.unwrap_or_else(|| {
        fail_json(
            &format!("Không thấy pipeline khởi tạo cho commit {norm_sha} trên nhánh '{ref_name}' sau 60s."),
            None,
        )
    });
    let pid = pipe.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let deadline = Instant::now() + Duration::from_secs(timeout_mins * 60);
    let mut jobs;

    loop {
        pipe = curl_json(
            base_url,
            token,
            &format!("/projects/{encoded_proj}/pipelines/{pid}"),
            "GET",
            None,
            REQUEST_TIMEOUT_SECS,
            false,
        )
        .unwrap_or(pipe);
        jobs = fetch_pipeline_jobs(base_url, token, encoded_proj, pid);
        let p_status = pipe.get("status").and_then(|v| v.as_str()).unwrap_or("");
        eprintln!("[watch-pipeline] #{pid} status={p_status}");
        if !matches!(
            p_status,
            "created" | "waiting_for_resource" | "preparing" | "pending" | "running" | "scheduled"
        ) {
            break;
        }
        if Instant::now() >= deadline {
            fail_json(&format!("Quá thời gian chờ pipeline #{pid} trên nhánh '{ref_name}'."), None);
        }
        thread::sleep(Duration::from_secs(poll_secs));
    }

    let p_status = pipe.get("status").and_then(|v| v.as_str()).unwrap_or("");
    let failed_jobs: Vec<Value> = jobs
        .iter()
        .filter(|j| matches!(j.get("status").and_then(|v| v.as_str()), Some("failed" | "canceled")))
        .take(3)
        .map(|j| {
            let jid = j.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let tail = curl_text(
                base_url,
                token,
                &format!("/projects/{encoded_proj}/jobs/{jid}/trace"),
            )
            .map(|t| {
                let r = redact_secrets(&t);
                let lns: Vec<&str> = r.lines().collect();
                lns[lns.len().saturating_sub(30)..].join("\n")
            });
            json!({
                "id": jid,
                "name": j.get("name"),
                "stage": j.get("stage"),
                "status": j.get("status"),
                "trace_tail": tail,
            })
        })
        .collect();

    if p_status != "success" || !failed_jobs.is_empty() {
        fail_json(
            &format!("Pipeline #{pid} trên nhánh '{ref_name}' kết thúc với trạng thái '{p_status}'."),
            Some(json!({ "failed_jobs": failed_jobs })),
        );
    }

    for svc in expected_services {
        let exp = format!("migrate:{svc}:dev");
        let matched = jobs.iter().find(|j| j.get("name").and_then(|v| v.as_str()) == Some(&exp));
        if matched.and_then(|j| j.get("status")).and_then(|v| v.as_str()) != Some("success") {
            fail_json(
                &format!("Job '{exp}' không tự động chạy và pass trên nhánh '{ref_name}'."),
                None,
            );
        }
    }

    json!({
        "pipeline": {
            "id": pid,
            "status": p_status,
            "ref": pipe.get("ref"),
            "sha": pipe.get("sha"),
            "web_url": pipe.get("web_url"),
        },
        "build_jobs": jobs.iter().filter(|j| j.get("stage").and_then(|v| v.as_str()) == Some("build")).cloned().collect::<Vec<_>>(),
        "migrate_dev_jobs": jobs.iter().filter(|j| j.get("stage").and_then(|v| v.as_str()) == Some("migrate-dev")).cloned().collect::<Vec<_>>(),
    })
}

fn print_mr_help() {
    println!(
        "Cogain GitLab MR CLI

Cách dùng:
  cogain-fast gitlab-mr <command> [options]

Commands:
  inspect            Kiểm tra nhánh, commits, files, service đổi và tín hiệu gRPC/version
  draft-description  Sinh khung mô tả MR chuẩn từ Default.md đã tick sẵn service & gRPC
  check-auth         Kiểm tra kết nối GitLab API và quyền token
  submit             Push và tạo/cập nhật MR (mặc định chạy pre-MR compile gate nếu không --draft)
  merge              Merge MR và theo dõi pipeline develop (kèm job migrate:<svc>:dev)
  watch-pipeline     Theo dõi pipeline develop theo --iid hoặc --sha
  verify-gate        Chạy cổng biên dịch cục bộ trước MR (theo --sha, mặc định HEAD)
  -h, --help         Hiển thị trợ giúp và thoát 0

Cờ chung (mọi lệnh cần remote/target):
  --target <branch>      Nhánh đích (mặc định develop)
  --remote <name>        Remote git (mặc định origin)
  --no-fetch             Bỏ qua git fetch trước khi so sánh

Cờ theo lệnh:
  inspect:            (chỉ cờ chung)
  draft-description:  --markdown (in khung mô tả dạng Markdown thô)
  submit:             --title <text> --draft --description-file <path> --description-stdin
                      --no-push --labels <a,b> --remove-source-branch --squash
                      --assignee-id <id> --assign-self
  merge:              --iid <IID> --watch --services <slug,...> --timeout-minutes <n>
                      --poll-seconds <n> --remove-source-branch --squash
  watch-pipeline:     --iid <IID> | --sha <commit> --ref <branch> --services <slug,...>
                      --timeout-minutes <n> --poll-seconds <n>
  verify-gate:        --sha <commit> --base-ref <ref> --root <dir>"
    );
}

pub fn run_mr(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_mr_help();
        return EXIT_OK;
    }
    let (command, flags) = parse_mr_flags(args);
    let target = flags.get("target").map(|s| s.as_str()).unwrap_or("develop");
    let remote = flags.get("remote").map(|s| s.as_str()).unwrap_or("origin");
    let skip_fetch = flag_bool(&flags, "no-fetch");

    match command {
        "inspect" => {
            let info = inspect_branch(target, remote, skip_fetch);
            println!("{}", serde_json::to_string_pretty(&info_to_json(&info, remote)).unwrap_or_default());
            EXIT_OK
        }
        "draft-description" => {
            let (info, md) = build_draft_description(target, remote, skip_fetch);
            if flag_bool(&flags, "markdown") {
                print!("{md}");
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "sourceBranch": info.source_branch,
                        "targetBranch": info.target_branch,
                        "detectedServices": info_to_json(&info, remote)["detectedServices"],
                        "versionSignals": info_to_json(&info, remote)["versionSignals"],
                        "markdown": md,
                    }))
                    .unwrap_or_default()
                );
            }
            EXIT_OK
        }
        "check-auth" => {
            let (base_url, project_path) = parse_gitlab_remote(remote);
            let (token, src) = require_token();
            let enc = url_encode(&project_path);
            let user = curl_json(&base_url, &token, "/user", "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
            let proj = curl_json(&base_url, &token, &format!("/projects/{enc}"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "baseUrl": base_url,
                    "projectPath": project_path,
                    "tokenSource": src,
                    "user": { "id": user["id"], "username": user["username"], "name": user["name"] },
                    "project": {
                        "id": proj["id"],
                        "path_with_namespace": proj["path_with_namespace"],
                        "default_branch": proj["default_branch"],
                        "web_url": proj["web_url"],
                    }
                }))
                .unwrap_or_default()
            );
            EXIT_OK
        }
        "submit" => {
            let raw_title = flags.get("title").map(|s| s.trim()).unwrap_or("");
            if raw_title.is_empty() {
                fail_json("Thiếu tham số `--title \"<tiêu đề MR>\"`.", None);
            }
            let (token, _) = require_token();
            let info = inspect_branch(target, remote, skip_fetch);
            if info.is_protected_source {
                fail_json(&format!("Không thể tạo MR từ nhánh '{}' vào '{target}'. Hãy chuyển sang nhánh tính năng riêng trước.", info.source_branch), None);
            }
            if info.ahead_count == 0 {
                fail_json(&format!("Nhánh '{}' chưa có commit nào mới hơn '{}'.", info.source_branch, info.base_ref), None);
            }
            let submitted_sha = run_git_fatal(&["rev-parse", "--verify", "HEAD"]);
            let repo_root = PathBuf::from(run_git_fatal(&["rev-parse", "--show-toplevel"]));
            let draft = flag_bool(&flags, "draft");
            let title = if draft && !raw_title.to_ascii_lowercase().starts_with("draft:") {
                format!("Draft: {raw_title}")
            } else {
                raw_title.to_string()
            };
            let description = if let Some(df) = flags.get("description-file") {
                fs::read_to_string(df).unwrap_or_else(|_| fail_json(&format!("Không tìm thấy file mô tả MR: {df}"), None))
            } else if flag_bool(&flags, "description-stdin") {
                let mut buf = String::new();
                let _ = io::stdin().read_to_string(&mut buf);
                buf
            } else {
                String::new()
            };

            let compile_gate = if draft {
                json!({ "status": "skipped-draft" })
            } else {
                eprintln!(
                    "[gitlab-mr 1/3] Kiểm tra cổng biên dịch trước MR (commit {})...",
                    &submitted_sha[..8.min(submitted_sha.len())]
                );
                verify_pre_mr_compile_gate(&repo_root, &info.base_ref, &submitted_sha)
            };
            if !flag_bool(&flags, "no-push") {
                eprintln!(
                    "[gitlab-mr 2/3] Đang đẩy nhánh '{}' ({}) lên '{}' (timeout 90s, tự thử lại khi nghẽn mạng)...",
                    info.source_branch,
                    &submitted_sha[..8.min(submitted_sha.len())],
                    remote
                );
                if let Err(err) = run_git_network_bounded_in(
                    Some(&repo_root),
                    &["push", "-u", remote, "HEAD"],
                    90,
                    2,
                ) {
                    fail_json(
                        &format!("Đẩy nhánh '{}' lên '{}' thất bại.", info.source_branch, remote),
                        Some(json!({ "remote": remote, "branch": info.source_branch, "error": err })),
                    );
                }
            }
            eprintln!(
                "[gitlab-mr 3/3] Đang đồng bộ Merge Request '{}' -> '{}' trên GitLab API...",
                info.source_branch,
                target
            );
            let enc = url_encode(&info.project_path);
            let q = format!(
                "/projects/{enc}/merge_requests?state=opened&source_branch={}&target_branch={}",
                url_encode(&info.source_branch),
                url_encode(target)
            );
            let existing = curl_json(&info.base_url, &token, &q, "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
            let mut payload = serde_json::Map::new();
            payload.insert("title".to_string(), Value::String(title));
            payload.insert("description".to_string(), Value::String(description));
            if let Some(l) = flags.get("labels") {
                payload.insert("labels".to_string(), Value::String(l.clone()));
            }
            if flag_bool(&flags, "remove-source-branch") {
                payload.insert("remove_source_branch".to_string(), Value::Bool(true));
            }
            if flag_bool(&flags, "squash") {
                payload.insert("squash".to_string(), Value::Bool(true));
            }
            if let Some(aid) = flags.get("assignee-id") {
                if let Ok(n) = aid.parse::<i64>() {
                    payload.insert("assignee_id".to_string(), json!(n));
                }
            } else if flag_bool(&flags, "assign-self") {
                let me = curl_json(&info.base_url, &token, "/user", "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
                payload.insert("assignee_id".to_string(), me["id"].clone());
            }
            let (mr, action) = if let Some(first) = existing.as_array().and_then(|a| a.first()) {
                let iid = first["iid"].as_i64().unwrap_or(0);
                let body = Value::Object(payload);
                let res = curl_json(&info.base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}"), "PUT", Some(&body), REQUEST_TIMEOUT_SECS, false).unwrap();
                (res, "updated")
            } else {
                payload.insert("source_branch".to_string(), Value::String(info.source_branch.clone()));
                payload.insert("target_branch".to_string(), Value::String(target.to_string()));
                let body = Value::Object(payload);
                let res = curl_json(&info.base_url, &token, &format!("/projects/{enc}/merge_requests"), "POST", Some(&body), REQUEST_TIMEOUT_SECS, false).unwrap();
                (res, "created")
            };
            let iid_str = mr["iid"].as_i64().unwrap_or(0).to_string();
            let (m_opt, reason) = read_mergeability(&info.base_url, &token, &enc, &iid_str, &submitted_sha);
            let mergeability = build_mergeability_report(m_opt.as_ref(), reason.as_deref(), &submitted_sha, remote, target);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "action": action,
                    "iid": mr["iid"],
                    "title": mr["title"],
                    "state": mr["state"],
                    "draft": mr["draft"],
                    "source_branch": mr["source_branch"],
                    "target_branch": mr["target_branch"],
                    "web_url": mr["web_url"],
                    "compile_gate": compile_gate,
                    "mergeability": mergeability,
                }))
                .unwrap_or_default()
            );
            EXIT_OK
        }
        "merge" => {
            let iid: u64 = flags.get("iid").and_then(|s| s.parse().ok()).filter(|&n| n >= 1)
                .unwrap_or_else(|| fail_json("Tham số `--iid` phải là số nguyên dương.", None));
            let (token, _) = require_token();
            let (base_url, project_path) = parse_gitlab_remote(remote);
            let enc = url_encode(&project_path);
            let timeout_mins = flags.get("timeout-minutes").and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_WATCH_TIMEOUT_MINUTES);
            let poll_secs = flags.get("poll-seconds").and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_WATCH_POLL_SECONDS).max(3);
            let expected_svcs: Vec<String> = flags.get("services").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
            let watch = flag_bool(&flags, "watch");

            let mut mr = curl_json(&base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}?with_merge_status_recheck=true"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
            if mr["state"].as_str() == Some("merged") {
                if watch {
                    let sha = mr["merge_commit_sha"].as_str().unwrap_or_else(|| fail_json("MR đã merge nhưng chưa có merge_commit_sha.", None));
                    let wr = watch_develop_pipeline(&base_url, &token, &enc, sha, mr["target_branch"].as_str().unwrap_or("develop"), &expected_svcs, timeout_mins, poll_secs);
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "action": "already_merged", "iid": iid, "state": "merged", "merge_commit_sha": sha, "pipeline": wr["pipeline"], "build_jobs": wr["build_jobs"], "migrate_dev_jobs": wr["migrate_dev_jobs"] })).unwrap_or_default());
                } else {
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "action": "already_merged", "iid": iid, "state": "merged", "merge_commit_sha": mr["merge_commit_sha"], "web_url": mr["web_url"] })).unwrap_or_default());
                }
                return EXIT_OK;
            }
            if mr["state"].as_str() != Some("opened") {
                fail_json(&format!("MR !{iid} đang ở trạng thái '{}', không thể merge.", mr["state"].as_str().unwrap_or("")), None);
            }
            let mr_wait_deadline = Instant::now() + Duration::from_secs(timeout_mins.min(15) * 60);
            loop {
                let dms = mr["detailed_merge_status"].as_str().unwrap_or("");
                if matches!(dms, "unchecked" | "checking" | "preparing" | "approvals_syncing") {
                    if Instant::now() >= mr_wait_deadline {
                        break;
                    }
                    thread::sleep(Duration::from_secs(2));
                    mr = curl_json(&base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}?with_merge_status_recheck=true"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
                    continue;
                }
                if dms == "ci_still_running" {
                    let hp_id = mr.pointer("/head_pipeline/id").and_then(|v| v.as_u64()).unwrap_or(0);
                    let hp_status = mr.pointer("/head_pipeline/status").and_then(|v| v.as_str()).unwrap_or("running");
                    eprintln!("[mr-pipeline] MR !{iid} đang chờ pipeline #{hp_id} ({hp_status})...");
                    if Instant::now() >= mr_wait_deadline {
                        fail_json(&format!("MR !{iid} quá thời gian chờ MR pipeline #{hp_id} ({hp_status})."), None);
                    }
                    thread::sleep(Duration::from_secs(poll_secs));
                    mr = curl_json(&base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}?with_merge_status_recheck=true"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
                    continue;
                }
                break;
            }
            if mr["detailed_merge_status"].as_str() != Some("mergeable") {
                let dms = mr["detailed_merge_status"].as_str().unwrap_or("unknown");
                if dms == "ci_must_pass" {
                    let hp_id = mr.pointer("/head_pipeline/id").and_then(|v| v.as_u64()).unwrap_or(0);
                    let mut failed_jobs: Vec<String> = Vec::new();
                    if hp_id > 0 {
                        if let Ok(jobs_val) = curl_json(&base_url, &token, &format!("/projects/{enc}/pipelines/{hp_id}/jobs?per_page=100"), "GET", None, REQUEST_TIMEOUT_SECS, false) {
                            if let Some(arr) = jobs_val.as_array() {
                                for j in arr {
                                    if j["status"].as_str() == Some("failed") {
                                        if let Some(name) = j["name"].as_str() {
                                            failed_jobs.push(name.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                    fail_json(
                        &format!(
                            "MR !{iid} bị chặn bởi MR CI pipeline #{hp_id} (detailed_merge_status: ci_must_pass). Job đỏ: [{}]. Sửa sạch lỗi lint/build rồi push lại trước khi merge.",
                            failed_jobs.join(", ")
                        ),
                        None,
                    );
                }
                fail_json(&format!("MR !{iid} chưa thể merge (detailed_merge_status: {dms})."), None);
            }
            let mr_sha = mr["sha"].as_str().unwrap_or("").to_string();
            let target_branch = mr["target_branch"].as_str().unwrap_or("develop").to_string();
            let repo_root = PathBuf::from(run_git_fatal(&["rev-parse", "--show-toplevel"]));
            let target_remote_ref = format!("{remote}/{target_branch}");
            let compile_gate = verify_pre_mr_compile_gate(&repo_root, &target_remote_ref, &mr_sha);

            let mut merge_body = serde_json::Map::new();
            merge_body.insert("sha".to_string(), Value::String(mr_sha));
            if flag_bool(&flags, "remove-source-branch") {
                merge_body.insert("should_remove_source_branch".to_string(), Value::Bool(true));
            }
            if flag_bool(&flags, "squash") {
                merge_body.insert("squash".to_string(), Value::Bool(true));
            }
            let mut merged_mr = curl_json(&base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}/merge"), "PUT", Some(&Value::Object(merge_body)), REQUEST_TIMEOUT_SECS, false).unwrap();
            for _ in 0..5 {
                if merged_mr["state"].as_str() == Some("merged") && merged_mr["merge_commit_sha"].is_string() {
                    break;
                }
                thread::sleep(Duration::from_millis(1500));
                merged_mr = curl_json(&base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
            }
            if !watch {
                println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "action": "merged", "iid": iid, "state": merged_mr["state"], "merge_commit_sha": merged_mr["merge_commit_sha"], "web_url": merged_mr["web_url"], "compile_gate": compile_gate })).unwrap_or_default());
                return EXIT_OK;
            }
            let sha = merged_mr["merge_commit_sha"].as_str().unwrap_or_else(|| fail_json("Chưa lấy được merge_commit_sha.", None));
            let wr = watch_develop_pipeline(&base_url, &token, &enc, sha, &target_branch, &expected_svcs, timeout_mins, poll_secs);
            println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "action": "merged", "iid": iid, "state": merged_mr["state"], "merge_commit_sha": sha, "web_url": merged_mr["web_url"], "compile_gate": compile_gate, "pipeline": wr["pipeline"], "build_jobs": wr["build_jobs"], "migrate_dev_jobs": wr["migrate_dev_jobs"] })).unwrap_or_default());
            EXIT_OK
        }
        "watch-pipeline" => {
            let (token, _) = require_token();
            let (base_url, project_path) = parse_gitlab_remote(remote);
            let enc = url_encode(&project_path);
            let timeout_mins = flags.get("timeout-minutes").and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_WATCH_TIMEOUT_MINUTES);
            let poll_secs = flags.get("poll-seconds").and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_WATCH_POLL_SECONDS).max(3);
            let expected_svcs: Vec<String> = flags.get("services").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
            let mut sha = flags.get("sha").cloned();
            let mut ref_name = flags.get("ref").cloned();
            if let Some(iid_s) = flags.get("iid") {
                let iid: u64 = iid_s.parse().unwrap_or(0);
                let mr = curl_json(&base_url, &token, &format!("/projects/{enc}/merge_requests/{iid}"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
                if mr["state"].as_str() != Some("merged") || !mr["merge_commit_sha"].is_string() {
                    fail_json(&format!("MR !{iid} chưa merge xong."), None);
                }
                if sha.is_none() {
                    sha = mr["merge_commit_sha"].as_str().map(String::from);
                }
                if ref_name.is_none() {
                    ref_name = mr["target_branch"].as_str().map(String::from);
                }
            }
            let sha = sha.unwrap_or_else(|| fail_json("Cần truyền `--iid <MR-IID>` hoặc `--sha <commit-sha>`.", None));
            let wr = watch_develop_pipeline(&base_url, &token, &enc, &sha, ref_name.as_deref().unwrap_or("develop"), &expected_svcs, timeout_mins, poll_secs);
            println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "pipeline": wr["pipeline"], "build_jobs": wr["build_jobs"], "migrate_dev_jobs": wr["migrate_dev_jobs"] })).unwrap_or_default());
            EXIT_OK
        }
        "verify-gate" => {
            let repo_root = flags
                .get("root")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(run_git_fatal(&["rev-parse", "--show-toplevel"])));
            let repo_str = repo_root.to_string_lossy().to_string();
            let raw_sha = flags.get("sha").map(|s| s.as_str()).unwrap_or("HEAD");
            let full_sha = run_git_fatal(&["-C", &repo_str, "rev-parse", "--verify", &format!("{raw_sha}^{{commit}}")]);
            let default_base = format!("{remote}/{target}");
            let base_ref = flags.get("base-ref").map(|s| s.as_str()).unwrap_or(&default_base);
            let t0 = Instant::now();
            let gate = verify_pre_mr_compile_gate(&repo_root, base_ref, &full_sha);
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "submitted_sha": full_sha,
                    "base_ref": base_ref,
                    "elapsed_ms": elapsed_ms,
                    "compile_gate": gate,
                }))
                .unwrap_or_default()
            );
            EXIT_OK
        }
        _ => fail_json(
            "Cách dùng: cogain-fast gitlab-mr <inspect|draft-description|check-auth|verify-gate|submit|merge|watch-pipeline> [options]",
            None,
        ),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SemverBump {
    Patch,
    Minor,
    Major,
}

pub fn parse_semver3(s: &str) -> Option<(u64, u64, u64)> {
    let clean = s.trim().trim_start_matches('v');
    let mut parts = clean.split('.');
    let maj = parts.next()?.parse().ok()?;
    let min = parts.next()?.parse().ok()?;
    let pat = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((maj, min, pat))
}

pub fn compute_next_semver(
    current: (u64, u64, u64),
    bump: SemverBump,
    required_floor: Option<(u64, u64, u64)>,
) -> (u64, u64, u64) {
    let bumped = match bump {
        SemverBump::Patch => (current.0, current.1, current.2 + 1),
        SemverBump::Minor => (current.0, current.1 + 1, 0),
        SemverBump::Major => (current.0 + 1, 0, 0),
    };
    match required_floor {
        Some(floor) if floor > bumped => floor,
        _ => bumped,
    }
}

pub fn parse_required_backend_versions_ts(ts_content: &str) -> HashMap<String, (u64, u64, u64)> {
    static ENTRY_RE: OnceLock<Regex> = OnceLock::new();
    let re = ENTRY_RE.get_or_init(|| {
        Regex::new(r#"(?m)^\s*['"]?([A-Za-z][A-Za-z0-9]*)['"]?\s*:\s*['"]([0-9]+\.[0-9]+\.[0-9]+)['"]"#).unwrap()
    });
    let mut out = HashMap::new();
    for cap in re.captures_iter(ts_content) {
        let key = cap[1].to_ascii_lowercase();
        let svc = match key.as_str() {
            "masterdata" => "masterdata-api",
            "servicedesk" => "servicedesk-api",
            "hr" => "hr-api",
            "erp" => "erp-api",
            "crm" => "crm-api",
            "workflow" => "workflow-api",
            "identity" => "identity-api",
            "notification" => "notification-api",
            "businessdocument" => "businessdocument-api",
            _ => continue,
        };
        if let Some(ver) = parse_semver3(&cap[2]) {
            let entry = out.entry(svc.to_string()).or_insert(ver);
            if ver > *entry {
                *entry = ver;
            }
        }
    }
    out
}

fn read_required_floors_at_sha(sha: &str) -> HashMap<String, (u64, u64, u64)> {
    let mut floors: HashMap<String, (u64, u64, u64)> = HashMap::new();
    let Ok(list_out) = Command::new("git")
        .args(["ls-tree", "-r", "--name-only", sha, "--", "frontend"])
        .output()
    else {
        return floors;
    };
    if !list_out.status.success() {
        return floors;
    }
    for path in String::from_utf8_lossy(&list_out.stdout).lines() {
        if !req_be_ver_re().is_match(path.trim()) {
            continue;
        }
        let spec = format!("{sha}:{}", path.trim());
        let Ok(show_out) = Command::new("git").args(["show", &spec]).output() else {
            continue;
        };
        if !show_out.status.success() {
            continue;
        }
        let parsed = parse_required_backend_versions_ts(&String::from_utf8_lossy(&show_out.stdout));
        for (svc, ver) in parsed {
            let cur = floors.entry(svc).or_insert(ver);
            if ver > *cur {
                *cur = ver;
            }
        }
    }
    floors
}

fn print_tag_help() {
    println!(
        "Cogain GitLab Tag CLI (tối đa {MAX_CONCURRENT_TAGS} tag/đợt, tự khớp sàn REQUIRED_BACKEND_VERSIONS)

Cách dùng:
  cogain-fast gitlab-tag <merged-mr-iid> [--bump patch|minor|major] [--batch-size 1..4] [--services s1,s2] [--no-wait] [--yes|-y]
  cogain-fast gitlab-tag --help"
    );
}

fn tag_fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(EXIT_FAIL);
}

fn parse_selected_services(description: &str) -> Vec<String> {
    let matches: Vec<_> = tag_checklist_heading_re().find_iter(description).collect();
    if matches.len() != 1 {
        tag_fail("MR thiếu hoặc có nhiều mục checklist service; không tạo tag.");
    }
    let after = &description[matches[0].end()..];
    let section = if let Some(idx) = after.find("\n## ") {
        &after[..idx]
    } else {
        after
    };
    let mut selected = Vec::new();
    let mut listed = HashSet::new();
    for line in section.lines() {
        let Some(c) = tag_checklist_item_re().captures(line) else {
            if line.trim_start().starts_with("- [") {
                tag_fail(&format!(
                    "Checklist MR có dòng sai định dạng (chỉ chấp nhận `- [x] <service>` hoặc `- [x] <service> (ghi chú)`): `{}`",
                    line.trim()
                ));
            }
            continue;
        };
        let svc = c[2].to_string();
        if !ALL_SERVICES.contains(&svc.as_str()) {
            tag_fail(&format!("Checklist MR có service không được hỗ trợ '{svc}'; không tạo tag."));
        }
        if !listed.insert(svc.clone()) {
            tag_fail(&format!("Checklist MR bị lặp service '{svc}'; không tạo tag."));
        }
        if c[1].eq_ignore_ascii_case("x") {
            selected.push(svc);
        }
    }
    if listed.len() != ALL_SERVICES.len() {
        tag_fail("Checklist service trong MR bị thiếu hoặc sai định dạng; cần đủ danh sách service chuẩn.");
    }
    if selected.is_empty() {
        tag_fail("MR không đánh dấu service nào cần tag; không tạo tag.");
    }
    selected
}

pub fn run_tag(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_tag_help();
        return EXIT_OK;
    }
    let mut iid_text: Option<String> = None;
    let mut batch_size = MAX_CONCURRENT_TAGS;
    let mut only_services: Option<Vec<String>> = None;
    let mut bump_kind = SemverBump::Patch;
    let mut no_wait = false;
    let mut auto_yes = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--no-wait" {
            no_wait = true;
        } else if arg == "--yes" || arg == "-y" {
            auto_yes = true;
        } else if arg == "--bump" && i + 1 < args.len() {
            i += 1;
            bump_kind = match args[i].to_ascii_lowercase().as_str() {
                "patch" => SemverBump::Patch,
                "minor" => SemverBump::Minor,
                "major" => SemverBump::Major,
                other => tag_fail(&format!("Giá trị --bump không hợp lệ '{other}' (chỉ nhận patch|minor|major).")),
            };
        } else if arg == "--batch-size" && i + 1 < args.len() {
            i += 1;
            let n: usize = args[i].parse().unwrap_or(0);
            if !(1..=MAX_CONCURRENT_TAGS).contains(&n) {
                tag_fail(&format!("Giới hạn pipeline CI chỉ cho phép tối đa {MAX_CONCURRENT_TAGS} tag mỗi đợt."));
            }
            batch_size = n;
        } else if arg == "--services" && i + 1 < args.len() {
            i += 1;
            let list: Vec<String> = args[i].split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            if list.is_empty() {
                tag_fail("Tham số --services cần danh sách service.");
            }
            only_services = Some(list);
        } else if !arg.starts_with('-') && iid_text.is_none() {
            iid_text = Some(arg.clone());
        } else {
            tag_fail(&format!("Tham số không hợp lệ '{arg}'."));
        }
        i += 1;
    }
    let Some(iid) = iid_text.filter(|s| s.chars().all(|c| c.is_ascii_digit()) && s.parse::<u64>().unwrap_or(0) >= 1) else {
        tag_fail("Cách dùng: gitlab-tag <merged-mr-iid> [--batch-size 1..4] [--services s1,s2] [--no-wait] [--yes|-y]");
    };

    let (token, _) = require_token();
    let remote = env::var("GITLAB_REMOTE").unwrap_or_else(|_| "origin".to_string());
    let (base_url, project_path) = parse_gitlab_remote(&remote);
    let enc_proj = url_encode(&project_path);
    let project = curl_json(&base_url, &token, &format!("/projects/{enc_proj}"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
    let pid = project["id"].as_i64().unwrap_or(0).to_string();
    let mr = curl_json(&base_url, &token, &format!("/projects/{pid}/merge_requests/{iid}"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
    if mr["state"].as_str() != Some("merged") {
        tag_fail(&format!("MR !{iid} chưa ở trạng thái merged; không tạo tag."));
    }
    let sha = mr["merge_commit_sha"]
        .as_str()
        .filter(|s| sha_hex_re().is_match(s))
        .unwrap_or_else(|| tag_fail(&format!("MR !{iid} không có merge_commit_sha hợp lệ.")))
        .to_string();

    let mut services = parse_selected_services(mr["description"].as_str().unwrap_or(""));
    if let Some(ref only) = only_services {
        let bad: Vec<_> = only.iter().filter(|s| !services.contains(s)).cloned().collect();
        if !bad.is_empty() {
            tag_fail(&format!("Service không nằm trong checklist [x] của MR !{iid}: {}.", bad.join(", ")));
        }
        services.retain(|s| only.contains(s));
    }

    let mut tags = Vec::new();
    for page in 1..=MAX_TAG_PAGES {
        let res = curl_json(&base_url, &token, &format!("/projects/{pid}/repository/tags?per_page=100&page={page}"), "GET", None, REQUEST_TIMEOUT_SECS, false).unwrap();
        let arr = res.as_array().unwrap_or_else(|| tag_fail("GitLab trả về danh sách tag không hợp lệ."));
        let len = arr.len();
        tags.extend(arr.iter().cloned());
        if len < 100 {
            break;
        }
    }

    let mut already = Vec::new();
    let mut remaining = Vec::new();
    let existing_names: HashSet<String> = tags.iter().filter_map(|t| t["name"].as_str().map(String::from)).collect();
    for svc in services {
        let prefix = format!("{svc}-v");
        let hit = tags.iter().find(|t| {
            let name = t["name"].as_str().unwrap_or("");
            let tsha = t["commit"]["id"].as_str().or_else(|| t["target"].as_str()).unwrap_or("");
            name.starts_with(&prefix) && tsha == sha && name[prefix.len()..].split('.').count() == 3
        });
        if let Some(t) = hit {
            already.push((svc, t["name"].as_str().unwrap_or("").to_string()));
        } else {
            remaining.push(svc);
        }
    }
    if remaining.is_empty() {
        println!(
            "Tất cả service được chọn đã có tag tại commit {sha}: {}.",
            already.iter().map(|x| x.1.as_str()).collect::<Vec<_>>().join(", ")
        );
        return EXIT_OK;
    }

    let required_floors = read_required_floors_at_sha(&sha);
    let mut plan: Vec<(String, String, String)> = Vec::new();
    for svc in remaining {
        let prefix = format!("{svc}-v");
        let mut versions: Vec<(u64, u64, u64, String)> = tags
            .iter()
            .filter_map(|t| {
                let name = t["name"].as_str()?;
                let ver = name.strip_prefix(&prefix)?;
                let nums: Vec<u64> = ver.split('.').filter_map(|p| p.parse().ok()).collect();
                if nums.len() == 3 { Some((nums[0], nums[1], nums[2], name.to_string())) } else { None }
            })
            .collect();
        versions.sort();
        let Some((maj, min, pat, old_tag)) = versions.pop() else {
            tag_fail(&format!("Không tìm thấy version tag chuẩn cho '{svc}'."));
        };
        let (nmaj, nmin, npat) =
            compute_next_semver((maj, min, pat), bump_kind, required_floors.get(&svc).copied());
        let new_tag = format!("{prefix}{nmaj}.{nmin}.{npat}");
        if existing_names.contains(&new_tag) {
            tag_fail(&format!("Tag đích '{new_tag}' đã tồn tại; không tạo tag nào."));
        }
        plan.push((svc, old_tag, new_tag));
    }

    let all_batches: Vec<&[(String, String, String)]> = plan.chunks(batch_size).collect();
    let run_batches = if no_wait { &all_batches[..1] } else { &all_batches[..] };
    let deferred = if no_wait && all_batches.len() > 1 { &all_batches[1..] } else { &[] };

    println!("Commit đích: {sha}");
    if !already.is_empty() {
        println!(
            "Đã có tag tại commit này (bỏ qua): {}",
            already.iter().map(|(s, t)| format!("{s} ({t})")).collect::<Vec<_>>().join(", ")
        );
    }
    println!("Kế hoạch tạo tag ({} đợt):", run_batches.len());
    for (idx, b) in run_batches.iter().enumerate() {
        println!("  Đợt {}/{} ({} tag):", idx + 1, run_batches.len(), b.len());
        for (s, old_t, new_t) in *b {
            println!("    - {s}: {old_t} -> {new_t} @ {sha}");
        }
    }
    if auto_yes {
        println!("Đã xác nhận tự động (--yes); tiến hành tạo tag...");
    } else {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            tag_fail("Cần terminal tương tác hoặc truyền `--yes` (khi user đã duyệt kế hoạch) để xác nhận. Không có tag nào được tạo.");
        }
        print!("Tạo tag theo kế hoạch chia đợt trên? [y/N] ");
        let _ = io::stdout().flush();
        let mut ans = String::new();
        let _ = io::stdin().read_line(&mut ans);
        let a = ans.trim().to_ascii_lowercase();
        if a != "y" && a != "yes" {
            println!("Đã hủy; không tạo tag nào.");
            return EXIT_OK;
        }
    }

    let mut created = Vec::new();
    let mut prev_tags: Vec<String> = Vec::new();
    for (b_idx, batch) in run_batches.iter().enumerate() {
        let start = Instant::now();
        let max_active = MAX_CONCURRENT_TAGS - batch.len();
        if !prev_tags.is_empty() {
            println!("Đợi {}s để GitLab khởi tạo pipeline...", PIPELINE_SPAWN_GRACE_MS / 1000);
            thread::sleep(Duration::from_millis(PIPELINE_SPAWN_GRACE_MS));
        }
        let mut seen = HashSet::new();
        loop {
            let pipes = curl_json(&base_url, &token, &format!("/projects/{pid}/pipelines?scope=tags&per_page=30"), "GET", None, REQUEST_TIMEOUT_SECS, false)
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            for p in &pipes {
                if let Some(r) = p["ref"].as_str() {
                    if prev_tags.iter().any(|pt| pt == r) {
                        seen.insert(r.to_string());
                    }
                }
            }
            let active: Vec<_> = pipes.iter().filter(|p| matches!(p["status"].as_str(), Some("created" | "waiting_for_resource" | "preparing" | "pending" | "running"))).collect();
            let prev_active = active.iter().any(|p| p["ref"].as_str().map(|r| prev_tags.iter().any(|pt| pt == r)).unwrap_or(false));
            let spawned_or_to = prev_tags.is_empty() || prev_tags.iter().all(|t| seen.contains(t)) || start.elapsed().as_millis() as u64 >= PIPELINE_SPAWN_MAX_WAIT_MS;
            if spawned_or_to && !prev_active && active.len() <= max_active {
                break;
            }
            if start.elapsed().as_millis() as u64 >= PIPELINE_WAIT_TIMEOUT_MS {
                tag_fail("Quá thời gian chờ pipeline giải phóng slot.");
            }
            thread::sleep(Duration::from_millis(PIPELINE_POLL_INTERVAL_MS));
        }

        println!("=== Bắt đầu tạo Đợt {}/{} ({} tag) ===", b_idx + 1, run_batches.len(), batch.len());
        let mut batch_created = Vec::new();
        for (_, _, new_t) in *batch {
            let body = json!({ "tag_name": new_t, "ref": sha });
            curl_json(&base_url, &token, &format!("/projects/{pid}/repository/tags"), "POST", Some(&body), REQUEST_TIMEOUT_SECS, false).unwrap();
            created.push(new_t.clone());
            batch_created.push(new_t.clone());
            println!("Đã tạo {new_t}.");
        }
        prev_tags = batch_created;
    }

    println!("Hoàn tất ({} tag): {}", created.len(), created.join(", "));
    if !deferred.is_empty() {
        let count: usize = deferred.iter().map(|b| b.len()).sum();
        println!("Còn {count} service chưa gắn tag do bật --no-wait. Chạy lại lệnh sau khi pipeline xong.");
    }
    let _ = HashMap::<String, String>::new();
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_next_semver_enforces_monotonicity_and_required_floor() {
        // Bất biến INV-100X-05: phản ví dụ thực tế hr-api 1.2.89 khi sàn REQUIRED_BACKEND_VERSIONS là 1.3.0
        assert_eq!(
            compute_next_semver((1, 2, 89), SemverBump::Patch, Some((1, 3, 0))),
            (1, 3, 0)
        );
        // Khi tag hiện tại đã bằng hoặc vượt sàn 1.3.0 thì vẫn phải tăng nghiêm ngặt (> current)
        assert_eq!(
            compute_next_semver((1, 3, 0), SemverBump::Patch, Some((1, 3, 0))),
            (1, 3, 1)
        );
        assert_eq!(
            compute_next_semver((1, 3, 4), SemverBump::Patch, Some((1, 3, 0))),
            (1, 3, 5)
        );
        // Explicit --bump minor / major
        assert_eq!(
            compute_next_semver((1, 2, 89), SemverBump::Minor, None),
            (1, 3, 0)
        );
        assert_eq!(
            compute_next_semver((1, 2, 89), SemverBump::Major, Some((1, 5, 0))),
            (2, 0, 0)
        );

        // Kiểm thử thuộc tính (property grid) cho mọi tổ hợp (maj, min, pat, floor, bump)
        for cur in [(1, 0, 0), (1, 2, 89), (1, 3, 0), (2, 4, 9)] {
            for floor in [None, Some((1, 3, 0)), Some((2, 0, 0)), Some((2, 5, 0))] {
                for bump in [SemverBump::Patch, SemverBump::Minor, SemverBump::Major] {
                    let next = compute_next_semver(cur, bump, floor);
                    assert!(next > cur, "next {next:?} must be strictly greater than cur {cur:?}");
                    if let Some(f) = floor {
                        assert!(next >= f, "next {next:?} must satisfy required floor {f:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn parse_required_backend_versions_extracts_max_service_floors() {
        let ts = r#"
export const REQUIRED_BACKEND_VERSIONS: Record<string, string> = {
  MasterData: '1.3.0',
  ServiceDesk: '1.3.84',
  HR: '1.3.0',
  ERP: '1.1.27',
};
"#;
        let map = parse_required_backend_versions_ts(ts);
        assert_eq!(map.get("hr-api"), Some(&(1, 3, 0)));
        assert_eq!(map.get("masterdata-api"), Some(&(1, 3, 0)));
        assert_eq!(map.get("servicedesk-api"), Some(&(1, 3, 84)));
        assert_eq!(map.get("erp-api"), Some(&(1, 1, 27)));
    }

    #[test]
    fn bounded_command_kills_stalled_child_and_detached_pipe_holder_within_deadline() {
        // Bất biến INV-08:
        // 1) Tiến trình mạng treo (git-remote-http kẹt TCP do_select) bị cắt đúng hạn và tự phục hồi ở lượt retry.
        // 2) Phản ví dụ Astra `sleep 300 & exit 0`: parent thoát 0 ngay nhưng tiến trình con giữ mở stdout/stderr ->
        //    KHÔNG ĐƯỢC treo `join()` 300s mà phải drain và thoát trong < 500ms!
        let marker = env::temp_dir().join(format!("cogain-bounded-cmd-{}.flag", std::process::id()));
        let _ = fs::remove_file(&marker);
        let script = format!(
            "if [ ! -f '{}' ]; then touch '{}'; sleep 10; else printf 'recovered-ok\\n'; fi",
            marker.display(),
            marker.display()
        );
        let t0 = Instant::now();
        let res = run_bounded_command(
            None,
            "sh",
            &["-c", &script],
            &[],
            Duration::from_millis(120),
            2,
        );
        let elapsed = t0.elapsed();
        let _ = fs::remove_file(&marker);
        assert_eq!(res.as_deref(), Ok("recovered-ok"));
        assert!(
            elapsed < Duration::from_secs(2),
            "stalled attempt 1 must be killed within ~120ms (+250ms backoff), took {elapsed:?}"
        );

        let t1 = Instant::now();
        let detached = run_bounded_command(
            None,
            "sh",
            &["-c", "printf 'fast-parent\\n'; sleep 30 & exit 0"],
            &[],
            Duration::from_millis(300),
            1,
        );
        let detached_elapsed = t1.elapsed();
        assert_eq!(detached.as_deref(), Ok("fast-parent"));
        assert!(
            detached_elapsed < Duration::from_secs(1),
            "INV-08: background child holding stdout open must never block past deadline, took {detached_elapsed:?}"
        );
    }

    #[test]
    fn compile_gate_proves_ownership_guard_two_way_overlay_merkle_receipt_and_warm_worktree() {
        // Bất biến INV-01..12:
        // 1) P0-1 Ownership Guard: Từ chối tuyệt đối thao tác/xóa nếu `gate_wt` trỏ vào repo đang phát triển hoặc thư mục lạ không có sentinel.
        // 2) INV-01 Two-Way Overlay: Khi `backend/Directory.Build.props` bị xóa ở repo chính, warm gate worktree cũng phải xóa nó ngay.
        // 3) Chứng chỉ Merkle Cone 4096-slot (anti-TOCTOU pre+post) cho phép PASS tức thì ngay cả khi phiên song song sửa bẩn HR,
        //    và bền vững khi nhánh `develop` tiến thêm commit mới.
        // 4) Khi MR sửa Frontend (`helpdesk`) trong lúc phiên khác sửa bẩn `frontend/shared/` (lệch Cone),
        //    hệ thống tự kiểm chứng trên `persistent-warm-worktree` và giữ nguyên tệp cache biên dịch.
        let base_tmp = env::temp_dir().join(format!("cogain-gate-e2e-{}", std::process::id()));
        let repo = base_tmp.join("repo");
        let gate_wt = base_tmp.join("warm-gate-wt");
        let foreign_dir = base_tmp.join("user-precious-worktree");
        let _ = fs::remove_dir_all(&base_tmp);
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&foreign_dir).unwrap();
        fs::write(foreign_dir.join("uncommitted.cs"), "// user work - DO NOT DELETE!\n").unwrap();

        let git = |dir: &Path, args: &[&str]| -> String {
            let o = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(o.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };

        git(&repo, &["init", "-q", "-b", "develop"]);
        let sd_csproj = "backend/src/Services/ServiceDesk/ServiceDesk.API/ServiceDesk.API.csproj";
        let sd_cs = "backend/src/Services/ServiceDesk/ServiceDesk.Services/TicketSvc.cs";
        let hd_tsx = "frontend/helpdesk/src/App.tsx";
        let sh_ts = "frontend/shared/src/index.ts";

        for (rel, body) in [
            (".gitignore", "bin/\nobj/\nnode_modules/\n"),
            ("package.json", "{\"name\":\"root\"}\n"),
            ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
            ("pnpm-workspace.yaml", "packages:\n  - 'frontend/*'\n"),
            ("frontend/helpdesk/package.json", "{\"name\":\"@cogain/helpdesk\"}\n"),
            ("frontend/shared/package.json", "{\"name\":\"@cogain/shared\"}\n"),
            (sd_csproj, "<Project Sdk=\"Microsoft.NET.Sdk.Web\" />\n"),
            (sd_cs, "namespace SD; public class TicketSvc { public int X => 1; }\n"),
            (hd_tsx, "export const App = () => 1;\n"),
            (sh_ts, "export const SHARED_V = 1;\n"),
        ] {
            let p = repo.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base develop"]);
        let base_sha = git(&repo, &["rev-parse", "HEAD"]);

        // P0-1 Ownership Guard proofs:
        assert!(
            ensure_warm_gate_worktree(&repo, &base_sha, Some(&repo)).is_err(),
            "P0-1: must refuse touching repo_root itself!"
        );
        assert!(
            ensure_warm_gate_worktree(&repo, &base_sha, Some(&foreign_dir)).is_err(),
            "P0-1: must refuse touching non-empty directory without .cogain-mr-gate-owner.json!"
        );
        assert!(
            foreign_dir.join("uncommitted.cs").is_file(),
            "P0-1: user file in non-owned directory must remain 100% untouched!"
        );

        let nonce = format!("nonce-{}-{:?}", std::process::id(), Instant::now());
        fs::write(
            repo.join(".git/info/exclude"),
            "backend/fast-build.sh\nbackend/Directory.Build.props\nfrontend/fast-check.sh\n",
        )
        .unwrap();
        fs::write(repo.join("backend/Directory.Build.props"), "<Project><!-- temp overlay --></Project>\n").unwrap();
        fs::write(
            repo.join("backend/fast-build.sh"),
            format!("#!/usr/bin/env bash\n# {nonce}\nmkdir -p backend/obj && echo warm >> backend/obj/warm-count.txt\n"),
        )
        .unwrap();
        fs::create_dir_all(repo.join("node_modules")).unwrap();
        fs::write(repo.join("node_modules/.modules.yaml"), "storeDir: /tmp\n").unwrap();
        fs::write(
            repo.join("frontend/fast-check.sh"),
            format!("#!/usr/bin/env bash\n# {nonce}\nmkdir -p node_modules && echo warm-fe >> node_modules/fe-warm.txt\n"),
        )
        .unwrap();

        // 1) Feature branch commit 1: Backend ServiceDesk change with pre+post anti-TOCTOU receipt
        git(&repo, &["checkout", "-q", "-b", "feat/sd-fast"]);
        fs::write(repo.join(sd_cs), "namespace SD; public class TicketSvc { public int X => 2; }\n").unwrap();
        let sd_target = CiTarget::BackendCsproj(sd_csproj.to_string());
        let pre = shell_accel::capture_pre_build_snapshot(&repo, std::slice::from_ref(&sd_target), "fast-build", false);
        let written = shell_accel::commit_post_build_snapshot(&repo, &pre).unwrap();
        assert_eq!(written.len(), 1);

        git(&repo, &["add", sd_cs]);
        git(&repo, &["commit", "-q", "-m", "feat(sd): v2"]);
        let c1_sha = git(&repo, &["rev-parse", "HEAD"]);

        // Sibling session dirties HR
        let hr_dirty = repo.join("backend/src/Services/HR/HR.Services/DirtySibling.cs");
        fs::create_dir_all(hr_dirty.parent().unwrap()).unwrap();
        fs::write(&hr_dirty, "// dirty sibling HR\n").unwrap();

        let r1 = verify_pre_mr_compile_gate_inner(&repo, "develop", &c1_sha, Some(&gate_wt));
        assert_eq!(r1["status"], "pass");
        assert_eq!(r1["mode"], "merkle-cone-receipt");
        assert_eq!(r1["cached"], true);
        assert!(!gate_wt.exists(), "Merkle Cone proof must NOT spawn any worktree!");

        // 2) Teammate advances `develop` -> Merkle Cone receipt remains valid!
        git(&repo, &["checkout", "-q", "develop"]);
        let crm_file = repo.join("backend/src/Services/CRM/CRM.Services/Lead.cs");
        fs::create_dir_all(crm_file.parent().unwrap()).unwrap();
        fs::write(&crm_file, "namespace CRM; public class Lead {}\n").unwrap();
        git(&repo, &["add", "backend/src/Services/CRM/CRM.Services/Lead.cs"]);
        git(&repo, &["commit", "-q", "-m", "feat(crm): teammate merge"]);
        git(&repo, &["checkout", "-q", "feat/sd-fast"]);

        let r2 = verify_pre_mr_compile_gate_inner(&repo, "develop", &c1_sha, Some(&gate_wt));
        assert_eq!(r2["status"], "pass");
        assert_eq!(r2["cached"], true);

        // 3) Initialize owned warm gate worktree on c1_sha, verify overlay props copied, THEN remove props in main repo and verify 2-way deletion!
        let created_wt = ensure_warm_gate_worktree(&repo, &c1_sha, Some(&gate_wt)).unwrap();
        assert!(created_wt.join(GATE_OWNER_SENTINEL).is_file());
        assert!(created_wt.join("backend/Directory.Build.props").is_file());
        fs::remove_file(repo.join("backend/Directory.Build.props")).unwrap();

        // Commit 2 touches Frontend `helpdesk`, while sibling dirties `frontend/shared/src/index.ts`
        fs::write(repo.join(hd_tsx), "export const App = () => 2;\n").unwrap();
        git(&repo, &["add", hd_tsx]);
        git(&repo, &["commit", "-q", "-m", "feat(helpdesk): v2"]);
        let c2_sha = git(&repo, &["rev-parse", "HEAD"]);

        let digest_now = shell_accel::cached_local_toolchain_digest(&repo);
        fs::create_dir_all(gate_wt.join("node_modules")).unwrap();
        fs::write(gate_wt.join("node_modules/.modules.yaml"), "storeDir: /tmp\n").unwrap();
        let lock_dig = shell_accel::compute_cone_merkle_digest(&repo, Some(&c2_sha), &CiTarget::FrontendLockfile, &digest_now).unwrap();
        fs::write(gate_wt.join("node_modules/.cogain-lock-digest"), format!("{lock_dig}\n")).unwrap();

        fs::write(repo.join(sh_ts), "export const SHARED_V = 999; // uncommitted breaking edit\n").unwrap();

        let r3 = verify_pre_mr_compile_gate_inner(&repo, "develop", &c2_sha, Some(&gate_wt));
        assert_eq!(r3["status"], "pass");
        assert_eq!(r3["mode"], "persistent-warm-worktree");
        assert!(
            !gate_wt.join("backend/Directory.Build.props").exists(),
            "INV-01: deleted overlay file in repo_root must be deleted from warm gate worktree!"
        );
        assert!(gate_wt.join("backend/obj/warm-count.txt").is_file());
        assert!(gate_wt.join("node_modules/fe-warm.txt").is_file());

        for p in written {
            let _ = fs::remove_file(p);
        }
        for t in [
            CiTarget::BackendCsproj(sd_csproj.to_string()),
            CiTarget::FrontendApp("helpdesk".to_string()),
        ] {
            if let Ok(cd) = shell_accel::compute_cone_merkle_digest(&repo, Some(&c2_sha), &t, &digest_now) {
                shell_accel::revoke_cone_receipt_digest(&t, &cd);
            }
        }
        let _ = git(&repo, &["worktree", "remove", "--force", &gate_wt.to_string_lossy()]);
        let _ = fs::remove_dir_all(&base_tmp);
    }
}

use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_PANEL_MODELS: &str = "anthropic/claude-opus-5-5,openai-codex/gpt-6-luna";
const DEFAULT_PANEL_TIMEOUT_SECS: u64 = 120;
const PANEL_BOUNDARY_GUARD_REL: &str = ".agent/harness/omp/hooks/pre/boundary-guard.ts";

pub(crate) const PANEL_LOCAL_TOOLS_GUIDE: &str = "\
Môi trường phản biện CHỈ ĐỌC có NGÂN SÁCH TỐI ĐA 4 LƯỢT TOOL (guard R4/R5 đang bật cứng: cấm ghi/build/test, cấm đọc .env hoặc appsettings*.json; quá ngân sách sẽ dừng cứng).
Tuyệt đối KHÔNG đọc dò tuần tự từng tệp. Ưu tiên kết luận ngay từ ngữ cảnh đã nạp sẵn hoặc chạy đúng 1-2 lệnh tổng hợp:
- Tìm định nghĩa/nơi dùng: `cogain-lsp symbols <Query>`, `rg -n -w <Symbol> backend frontend`; `git status --short`, `git diff`, `git log -n 10 --oneline`
- Warm LSP Daemon: `cogain-lsp symbols <Query>`, `cogain-lsp definition|references|hover <file> <line> <col>`, `cogain-lsp check <files...>`
- Kiểm kê & phân tích tĩnh: `cogain-fast inventory --mode callers --symbol <Sym>`, `cogain-fast arch-graph`, `cogain-fast query-key-graph`, `cogain-fast check-parity`, `cogain-fast ui-audit`
- Tìm cấu trúc mã nguồn: dùng tool `ast_grep`; đọc đoạn hẹp bằng `read` có line range; tránh đọc lặp.";

pub(crate) fn sanitize_model_slug(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "model".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn extract_vendor_from_spec(spec: &str) -> Option<&'static str> {
    let lower = spec.trim().to_ascii_lowercase();
    if let Some((prefix, _)) = lower.split_once('/') {
        if prefix.contains("anthropic") {
            return Some("anthropic");
        }
        if prefix.contains("openai") {
            return Some("openai");
        }
        if prefix.contains("google") || prefix.contains("gemini") {
            return Some("google");
        }
    }
    if lower.contains("claude") {
        Some("anthropic")
    } else if lower.contains("gpt") || lower.contains("codex") || lower.contains("o3") || lower.contains("o4") {
        Some("openai")
    } else if lower.contains("gemini") {
        Some("google")
    } else {
        None
    }
}

pub(crate) fn build_panel_overlay_yaml() -> &'static str {
    "advisor:\n  enabled: false\ntask:\n  softRequestBudget: 6\nastGrep:\n  enabled: true\nlsp:\n  diagnosticsOnEdit: false\nretry:\n  modelFallback: false\n  usageAwareFallback: false\n  maxRetries: 2\n"
}

pub(crate) fn is_secret_like_panel_path(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    if base.ends_with(".example.json")
        || base.ends_with(".sample.json")
        || base.ends_with(".template.json")
        || base.ends_with(".env.example")
        || base.ends_with(".env.sample")
        || base.ends_with(".env.template")
    {
        return false;
    }
    base == ".env"
        || base.starts_with(".env.")
        || base == ".pgpass"
        || (base.starts_with("appsettings") && base.ends_with(".json"))
        || lower.contains("/secrets/")
}

pub(crate) fn embed_pre_sliced_files(root: &Path, files: &[String]) -> Result<String, String> {
    if files.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::from("\n\n## Pre-Sliced Source Context (Deterministic 0-Turn Pack)\n");
    for raw in files {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let abs = if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            root.join(trimmed)
        };
        let rel = crate::common::to_posix_rel(root, &abs);
        if rel.starts_with("..") || Path::new(&rel).is_absolute() {
            return Err(format!("Từ chối nhúng tệp ngoài repo: {trimmed}"));
        }
        if is_secret_like_panel_path(&rel) {
            return Err(format!(
                "Chặn nhúng tệp bí mật R5 vào panel context: {rel}"
            ));
        }
        let content = fs::read_to_string(&abs)
            .map_err(|e| format!("Không đọc được tệp --files '{rel}': {e}"))?;
        let redacted = crate::common::redact_secrets(&content);
        let capped: String = redacted.chars().take(32_000).collect();
        out.push_str(&format!("\n### `{rel}`\n```\n{capped}\n```\n"));
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct PanelTelemetry {
    pub turns: usize,
    pub tool_calls: usize,
    pub local_fast_calls: usize,
    pub guard_blocks: usize,
    pub tools_used: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedOmpJson {
    pub actual_provider: Option<String>,
    pub actual_model: Option<String>,
    pub text: String,
    pub usage: Option<Value>,
    pub telemetry: PanelTelemetry,
}

fn is_local_fast_bash_command(cmd: &str) -> bool {
    let low = cmd.to_ascii_lowercase();
    low.contains("cogain-fast")
        || low.contains("cogain-lsp")
        || low.split(|c: char| matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '('))
            .any(|tok| matches!(tok, "git" | "rg"))
}

fn extract_text_blocks(msg: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
        for block in arr {
            if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    if !t.is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
        }
    } else if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
        parts.push(s.to_string());
    }
    parts.join("\n")
}

pub(crate) fn parse_omp_ndjson_events(raw: &str) -> ParsedOmpJson {
    let mut last_provider: Option<String> = None;
    let mut last_model: Option<String> = None;
    let mut last_text = String::new();
    let mut last_usage: Option<Value> = None;
    let mut telemetry = PanelTelemetry::default();
    let mut msg_end_turns = 0usize;
    let mut turn_end_turns = 0usize;
    let mut sum_input = 0u64;
    let mut sum_output = 0u64;
    let mut sum_cache_read = 0u64;
    let mut sum_cache_write = 0u64;
    let mut sum_total_tokens = 0u64;
    let mut sum_cost_total = 0.0f64;
    let mut saw_cost = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let etype = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        if etype == "tool_execution_start" {
            let tname = v
                .get("toolName")
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_string();
            telemetry.tool_calls += 1;
            *telemetry.tools_used.entry(tname.clone()).or_insert(0) += 1;
            if tname == "ast_grep" {
                telemetry.local_fast_calls += 1;
            } else if tname == "bash" {
                let cmd = v
                    .pointer("/args/command")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                if is_local_fast_bash_command(cmd) {
                    telemetry.local_fast_calls += 1;
                }
            }
        } else if etype == "tool_execution_end" {
            let is_err = v.get("isError").and_then(|x| x.as_bool()).unwrap_or(false);
            if is_err {
                let txt = v.get("result").map(extract_text_blocks).unwrap_or_default();
                if txt.contains("[boundary-guard]") {
                    telemetry.guard_blocks += 1;
                }
            }
        } else if matches!(etype, "message_end" | "turn_end") {
            if let Some(msg) = v.get("message") {
                if msg.get("role").and_then(|r| r.as_str()) == Some("assistant") {
                    if let Some(p) = msg.get("provider").and_then(|x| x.as_str()) {
                        last_provider = Some(p.to_string());
                    }
                    if let Some(m) = msg.get("model").and_then(|x| x.as_str()) {
                        last_model = Some(m.to_string());
                    }
                    let txt = extract_text_blocks(msg);
                    if !txt.trim().is_empty() {
                        last_text = txt;
                    }
                    if etype == "message_end" {
                        msg_end_turns += 1;
                        if let Some(u) = msg.get("usage") {
                            last_usage = Some(u.clone());
                            sum_input += u.get("input").and_then(|x| x.as_u64()).unwrap_or(0);
                            sum_output += u.get("output").and_then(|x| x.as_u64()).unwrap_or(0);
                            sum_cache_read += u.get("cacheRead").and_then(|x| x.as_u64()).unwrap_or(0);
                            sum_cache_write += u.get("cacheWrite").and_then(|x| x.as_u64()).unwrap_or(0);
                            sum_total_tokens += u.get("totalTokens").and_then(|x| x.as_u64()).unwrap_or(0);
                            if let Some(c) = u.pointer("/cost/total").and_then(|x| x.as_f64()) {
                                sum_cost_total += c;
                                saw_cost = true;
                            }
                        }
                    } else {
                        turn_end_turns += 1;
                        if msg_end_turns == 0 {
                            if let Some(u) = msg.get("usage") {
                                last_usage = Some(u.clone());
                            }
                        }
                    }
                }
            }
        } else if etype == "agent_end" {
            if let Some(msgs) = v.get("messages").and_then(|x| x.as_array()) {
                for msg in msgs.iter().rev() {
                    if msg.get("role").and_then(|r| r.as_str()) == Some("assistant") {
                        if last_provider.is_none() {
                            last_provider = msg.get("provider").and_then(|x| x.as_str()).map(|s| s.to_string());
                        }
                        if last_model.is_none() {
                            last_model = msg.get("model").and_then(|x| x.as_str()).map(|s| s.to_string());
                        }
                        if last_text.trim().is_empty() {
                            let txt = extract_text_blocks(msg);
                            if !txt.trim().is_empty() {
                                last_text = txt;
                            }
                        }
                        if last_usage.is_none() {
                            last_usage = msg.get("usage").cloned();
                        }
                        break;
                    }
                }
            }
        }
    }

    telemetry.turns = if msg_end_turns > 0 {
        msg_end_turns
    } else if turn_end_turns > 0 {
        turn_end_turns
    } else if !last_text.trim().is_empty() {
        1
    } else {
        0
    };

    let final_usage = if msg_end_turns > 1 {
        let mut obj = json!({
            "input": sum_input,
            "output": sum_output,
            "cacheRead": sum_cache_read,
            "cacheWrite": sum_cache_write,
            "totalTokens": sum_total_tokens,
        });
        if saw_cost {
            obj["cost"] = json!({ "total": sum_cost_total });
        }
        Some(obj)
    } else {
        last_usage
    };

    ParsedOmpJson {
        actual_provider: last_provider,
        actual_model: last_model,
        text: last_text,
        usage: final_usage,
        telemetry,
    }
}

pub(crate) fn verify_model_match(requested: &str, actual_model: Option<&str>) -> bool {
    let Some(act) = actual_model.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else {
        return false;
    };
    let req_base = requested
        .trim()
        .to_ascii_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_string();
    let act_base = act.rsplit('/').next().unwrap_or(&act).split(':').next().unwrap_or(&act);
    if req_base.is_empty() {
        return false;
    }
    act_base == req_base || act_base.starts_with(&format!("{req_base}-")) || act_base.starts_with(&format!("{req_base}@"))
}

pub(crate) fn verify_vendor_match(requested: &str, actual_provider: Option<&str>, actual_model: Option<&str>) -> (bool, bool) {
    let req_v = extract_vendor_from_spec(requested);
    let act_v = actual_provider
        .and_then(extract_vendor_from_spec)
        .or_else(|| actual_model.and_then(extract_vendor_from_spec));
    let vendor_ok = matches!((req_v, act_v), (Some(r), Some(a)) if r == a);
    let model_ok = verify_model_match(requested, actual_model);
    let fallback = (req_v.is_some() && act_v.is_some() && !vendor_ok)
        || (actual_model.is_some() && !model_ok);
    (vendor_ok, fallback)
}

pub(crate) fn build_omp_panel_args(
    root: &Path,
    overlay_path: &Path,
    model: &str,
    thinking: &str,
    allow_read_tools: bool,
) -> Result<Vec<String>, String> {
    let mut args = vec![
        "-p".to_string(),
        "--no-session".to_string(),
        "--no-lsp".to_string(),
        "--no-pty".to_string(),
    ];
    if allow_read_tools {
        let hook_path = root.join(PANEL_BOUNDARY_GUARD_REL);
        if !hook_path.is_file() {
            return Err(format!(
                "Thiếu cổng bảo vệ bắt buộc cho --allow-read-tools: {}",
                hook_path.display()
            ));
        }
        // Không dùng --no-tools vì OMP cấm kết hợp --no-tools với --hook;
        // khóa rõ built-in tools + tắt MCP thừa + nạp cứng boundary-guard.ts (R4/R5).
        args.extend([
            "--tools".to_string(),
            "read,grep,glob,ast_grep,bash".to_string(),
            "--only-mcp=__none__".to_string(),
            "--no-extensions".to_string(),
            "--hook".to_string(),
            hook_path.to_string_lossy().to_string(),
            "--append-system-prompt".to_string(),
            PANEL_LOCAL_TOOLS_GUIDE.to_string(),
        ]);
    } else {
        args.extend(["--no-tools".to_string(), "--no-extensions".to_string()]);
    }
    args.extend([
        "--no-skills".to_string(),
        "--no-rules".to_string(),
        "--no-context-files".to_string(),
        "--agent-name=reviewer".to_string(),
        "--config".to_string(),
        overlay_path.to_string_lossy().to_string(),
        "--model".to_string(),
        model.to_string(),
        "--thinking".to_string(),
        thinking.to_string(),
        "--mode".to_string(),
        "json".to_string(),
    ]);
    Ok(args)
}

pub(crate) fn run_process_with_stdin_timeout(
    cmd: &mut Command,
    stdin_payload: &[u8],
    timeout_secs: u64,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>, bool), String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Không khởi chạy được tiến trình con: {e}"))?;

    // Stream prompt over stdin on a background thread (avoids 128 KB Linux MAX_ARG_STRLEN & 64 KB pipe deadlocks).
    let payload_owned = stdin_payload.to_vec();
    let stdin_handle = child.stdin.take().map(|mut pipe| {
        thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut pipe, &payload_owned);
            drop(pipe);
        })
    });
    let stdout_handle = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
            buf
        })
    });

    let start = Instant::now();
    let deadline = start + Duration::from_secs(timeout_secs.max(1));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait();
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(e);
            }
        }
    };
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let exit_status = status.map_err(|e| format!("Không đọc được trạng thái kết thúc: {e}"))?;
    Ok((exit_status, stdout_bytes, stderr_bytes, timed_out))
}

fn run_single_panel_member(
    root: &Path,
    prompt: &str,
    model: &str,
    thinking: &str,
    timeout_secs: u64,
    allow_read_tools: bool,
    idx: usize,
) -> Value {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let overlay_path = env::temp_dir().join(format!(
        "cogain-panel-overlay-{}-{idx}-{nanos}.yml",
        std::process::id()
    ));
    if let Err(e) = fs::write(&overlay_path, build_panel_overlay_yaml()) {
        return json!({
            "requested_model": model,
            "ok": false,
            "error": format!("Không ghi được overlay config: {e}"),
        });
    }

    let start = Instant::now();
    let omp_args = match build_omp_panel_args(root, &overlay_path, model, thinking, allow_read_tools) {
        Ok(a) => a,
        Err(err) => {
            let _ = fs::remove_file(&overlay_path);
            return json!({
                "requested_model": model,
                "ok": false,
                "error": err,
            });
        }
    };
    let mut cmd = Command::new("omp");
    cmd.args(&omp_args)
        .current_dir(root)
        .env("COGAIN_PANEL_MODE", "1")
        .env("COGAIN_AGENT_ROLE", "reviewer")
        .env_remove("COGAIN_LEAD_GATE");

    let run_res = run_process_with_stdin_timeout(&mut cmd, prompt.as_bytes(), timeout_secs.max(10));
    let _ = fs::remove_file(&overlay_path);
    let elapsed_ms = start.elapsed().as_millis();

    let (exit_status, stdout_bytes, stderr_bytes, timed_out) = match run_res {
        Ok(res) => res,
        Err(err) => {
            return json!({
                "requested_model": model,
                "ok": false,
                "elapsed_ms": elapsed_ms,
                "error": format!("Không khởi chạy được omp: {err}"),
            });
        }
    };

    let stdout_s = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr_s = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let parsed = parse_omp_ndjson_events(&stdout_s);
    let (vendor_verified, fallback_detected) = verify_vendor_match(
        model,
        parsed.actual_provider.as_deref(),
        parsed.actual_model.as_deref(),
    );
    let model_verified = verify_model_match(model, parsed.actual_model.as_deref());

    let ok = !timed_out && exit_status.success() && !parsed.text.trim().is_empty();
    json!({
        "requested_model": model,
        "ok": ok,
        "timed_out": timed_out,
        "exit_code": exit_status.code(),
        "elapsed_ms": elapsed_ms,
        "actual_provider": parsed.actual_provider,
        "actual_model": parsed.actual_model,
        "vendor_verified": vendor_verified,
        "model_verified": model_verified,
        "fallback_detected": fallback_detected,
        "usage": parsed.usage,
        "telemetry": {
            "turns": parsed.telemetry.turns,
            "tool_calls": parsed.telemetry.tool_calls,
            "local_fast_calls": parsed.telemetry.local_fast_calls,
            "guard_blocks": parsed.telemetry.guard_blocks,
            "tools_used": parsed.telemetry.tools_used,
        },
        "text": parsed.text,
        "stderr": if ok { Value::Null } else { json!(stderr_s.chars().take(500).collect::<String>()) },
    })
}

fn print_help() {
    println!(
        "cogain-fast panel - Chạy phản biện đa mô hình sạch qua omp -p (cách ly state, tắt modelFallback)

Cách dùng:
  cogain-fast panel (--prompt <text> | --prompt-file <path>) [--files <f1,f2>] [--models <m1,m2>] [--thinking off|low|medium|high|xhigh] [--timeout <secs>] [--allow-read-tools] [--out-dir <dir>] [--root <dir>] [--json]

Mặc định:
  --models    {DEFAULT_PANEL_MODELS}
  --thinking  high
  --timeout   {DEFAULT_PANEL_TIMEOUT_SECS}s
  tools       Tắt toàn bộ tool (--no-tools) để chấm bản vá/thiết kế nhanh 1 lượt; bật nghiên cứu chỉ đọc cục bộ bằng --allow-read-tools (read,grep,glob,ast_grep,bash + Warm LSP `cogain-lsp` + `cogain-fast` + `git diff`).

Bảo đảm cách ly & an toàn:
  Đặt COGAIN_PANEL_MODE=1 và COGAIN_AGENT_ROLE=reviewer (tắt hook ghi workflow-state, khóa chặt role reviewer kể cả khi host là maintainer),
  nạp tường minh boundary-guard.ts (fail-closed R4 chỉ đọc + R5 chặn secret) khi bật --allow-read-tools, tắt MCP thừa và tắt modelFallback."
    );
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }

    let mut prompt_arg: Option<String> = None;
    let mut prompt_file_arg: Option<String> = None;
    let mut models_raw = DEFAULT_PANEL_MODELS.to_string();
    let mut thinking = "high".to_string();
    let mut timeout_secs = DEFAULT_PANEL_TIMEOUT_SECS;
    let mut out_dir_arg: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut embed_files: Vec<String> = Vec::new();
    let mut allow_read_tools = false;
    let mut want_json = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--prompt" if i + 1 < args.len() => {
                i += 1;
                prompt_arg = Some(args[i].clone());
            }
            "--prompt-file" if i + 1 < args.len() => {
                i += 1;
                prompt_file_arg = Some(args[i].clone());
            }
            "--models" if i + 1 < args.len() => {
                i += 1;
                models_raw = args[i].clone();
            }
            "--thinking" if i + 1 < args.len() => {
                i += 1;
                thinking = args[i].clone();
            }
            "--timeout" if i + 1 < args.len() => {
                i += 1;
                timeout_secs = args[i].parse().unwrap_or(DEFAULT_PANEL_TIMEOUT_SECS).max(10);
            }
            "--out-dir" if i + 1 < args.len() => {
                i += 1;
                out_dir_arg = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--files" if i + 1 < args.len() => {
                i += 1;
                for f in args[i].split(',') {
                    let ft = f.trim();
                    if !ft.is_empty() {
                        embed_files.push(ft.to_string());
                    }
                }
            }
            "--allow-read-tools" => allow_read_tools = true,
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
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let mut prompt = match (prompt_arg, prompt_file_arg) {
        (Some(p), None) if !p.trim().is_empty() => p,
        (None, Some(pf)) => {
            let abs = if Path::new(&pf).is_absolute() {
                PathBuf::from(&pf)
            } else {
                root.join(&pf)
            };
            match fs::read_to_string(&abs) {
                Ok(s) if !s.trim().is_empty() => s,
                Ok(_) => {
                    eprintln!("✖ Tệp --prompt-file rỗng: {pf}");
                    return EXIT_INVALID_ARGS;
                }
                Err(e) => {
                    eprintln!("✖ Không đọc được --prompt-file {pf}: {e}");
                    return EXIT_INVALID_ARGS;
                }
            }
        }
        _ => {
            eprintln!("✖ Cần truyền đúng 1 trong --prompt hoặc --prompt-file.");
            return EXIT_INVALID_ARGS;
        }
    };

    if !embed_files.is_empty() {
        match embed_pre_sliced_files(&root, &embed_files) {
            Ok(extra) => prompt.push_str(&extra),
            Err(err) => {
                eprintln!("✖ {err}");
                return EXIT_INVALID_ARGS;
            }
        }
    }

    let models: Vec<String> = models_raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if models.is_empty() {
        eprintln!("✖ Danh sách --models rỗng.");
        return EXIT_INVALID_ARGS;
    }

    let results: Vec<Value> = thread::scope(|s| {
        let handles: Vec<_> = models
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                let root_ref = &root;
                let prompt_ref = &prompt;
                let thinking_ref = &thinking;
                s.spawn(move || {
                    run_single_panel_member(
                        root_ref,
                        prompt_ref,
                        m,
                        thinking_ref,
                        timeout_secs,
                        allow_read_tools,
                        idx,
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| json!({ "ok": false, "error": "panel worker panicked" }))).collect()
    });

    if let Some(out_dir_raw) = &out_dir_arg {
        let out_dir = if Path::new(out_dir_raw).is_absolute() {
            PathBuf::from(out_dir_raw)
        } else {
            root.join(out_dir_raw)
        };
        let _ = fs::create_dir_all(&out_dir);
        for (idx, r) in results.iter().enumerate() {
            let req = r.get("requested_model").and_then(|v| v.as_str()).unwrap_or("model");
            let fname = format!("{:02}-{}.md", idx + 1, sanitize_model_slug(req));
            let body = format!(
                "# Panel Member: {req}\n\n- actual_provider: {}\n- actual_model: {}\n- vendor_verified: {}\n- fallback_detected: {}\n- ok: {}\n- turns: {} | tool_calls: {} (local_fast: {}, guard_blocks: {})\n\n---\n\n{}\n",
                r.get("actual_provider").and_then(|v| v.as_str()).unwrap_or("unknown"),
                r.get("actual_model").and_then(|v| v.as_str()).unwrap_or("unknown"),
                r.get("vendor_verified").and_then(|v| v.as_bool()).unwrap_or(false),
                r.get("fallback_detected").and_then(|v| v.as_bool()).unwrap_or(false),
                r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
                r.pointer("/telemetry/turns").and_then(|v| v.as_u64()).unwrap_or(0),
                r.pointer("/telemetry/tool_calls").and_then(|v| v.as_u64()).unwrap_or(0),
                r.pointer("/telemetry/local_fast_calls").and_then(|v| v.as_u64()).unwrap_or(0),
                r.pointer("/telemetry/guard_blocks").and_then(|v| v.as_u64()).unwrap_or(0),
                r.get("text").and_then(|v| v.as_str()).unwrap_or(""),
            );
            let _ = fs::write(out_dir.join(fname), body);
        }
    }

    let all_ok = results.iter().all(|r| r.get("ok").and_then(|v| v.as_bool()) == Some(true));
    let any_fallback = results.iter().any(|r| r.get("fallback_detected").and_then(|v| v.as_bool()) == Some(true));
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": if all_ok { "ok" } else { "partial_or_failed" },
        "any_fallback_detected": any_fallback,
        "out_dir": out_dir_arg,
        "results": results,
    });

    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("=== cogain-fast panel ({} models) ===", models.len());
        for r in payload["results"].as_array().into_iter().flatten() {
            println!(
                "- {} -> {}/{} | ok={} | vendor_verified={} | fallback={} | turns={} tools={} (fast={} blocked={})",
                r["requested_model"].as_str().unwrap_or(""),
                r["actual_provider"].as_str().unwrap_or("?"),
                r["actual_model"].as_str().unwrap_or("?"),
                r["ok"],
                r["vendor_verified"],
                r["fallback_detected"],
                r.pointer("/telemetry/turns").and_then(|v| v.as_u64()).unwrap_or(0),
                r.pointer("/telemetry/tool_calls").and_then(|v| v.as_u64()).unwrap_or(0),
                r.pointer("/telemetry/local_fast_calls").and_then(|v| v.as_u64()).unwrap_or(0),
                r.pointer("/telemetry/guard_blocks").and_then(|v| v.as_u64()).unwrap_or(0),
            );
        }
    }
    if all_ok { EXIT_OK } else { EXIT_FAIL }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_vendor_extraction_work_across_providers() {
        assert_eq!(sanitize_model_slug("anthropic/claude-opus-5-5"), "anthropic-claude-opus-5-5");
        assert_eq!(extract_vendor_from_spec("anthropic/claude-opus-5-5"), Some("anthropic"));
        assert_eq!(extract_vendor_from_spec("openai-codex/gpt-6-luna"), Some("openai"));
        assert_eq!(extract_vendor_from_spec("gemini-4-neon"), Some("google"));
        assert!(build_panel_overlay_yaml().contains("modelFallback: false"));
        assert!(build_panel_overlay_yaml().contains("softRequestBudget: 6"));
        assert!(build_panel_overlay_yaml().contains("astGrep:\n  enabled: true"));
        assert_eq!(DEFAULT_PANEL_TIMEOUT_SECS, 120);
        assert!(is_secret_like_panel_path("backend/src/Services/HR/HR.API/appsettings.Development.json"));
        assert!(is_secret_like_panel_path(".env.local"));
        assert!(!is_secret_like_panel_path("appsettings.example.json"));
    }

    #[test]
    fn parse_omp_ndjson_extracts_provider_model_text_and_multi_turn_telemetry() {
        let ndjson = concat!(
            r#"{"type":"session","version":3}"#, "\n",
            r#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#, "\n",
            r#"{"type":"message_end","message":{"role":"assistant","provider":"anthropic","model":"claude-haiku-4-5","content":[{"type":"text","text":"checking"}],"usage":{"input":10,"output":20,"cacheRead":0,"cacheWrite":5000,"totalTokens":5030,"cost":{"total":0.01}}}}"#, "\n",
            r#"{"type":"tool_execution_start","toolCallId":"t1","toolName":"read","args":{"path":".env"}}"#, "\n",
            r#"{"type":"tool_execution_end","toolCallId":"t1","toolName":"read","result":{"content":[{"type":"text","text":"[boundary-guard] Permission Denied (R5)"}]},"isError":true}"#, "\n",
            r#"{"type":"tool_execution_start","toolCallId":"t2","toolName":"bash","args":{"command":"cogain-fast inventory --mode callers --symbol BaseService"}}"#, "\n",
            r#"{"type":"tool_execution_end","toolCallId":"t2","toolName":"bash","result":{"content":[{"type":"text","text":"ok"}]},"isError":false}"#, "\n",
            r#"{"type":"tool_execution_start","toolCallId":"t3","toolName":"ast_grep","args":{"pattern":"foo"}}"#, "\n",
            r#"{"type":"tool_execution_end","toolCallId":"t3","toolName":"ast_grep","result":{"content":[{"type":"text","text":"ok"}]},"isError":false}"#, "\n",
            r#"{"type":"message_end","message":{"role":"assistant","provider":"anthropic","model":"claude-haiku-4-5","content":[{"type":"text","text":"OK verified"}],"usage":{"input":5,"output":40,"cacheRead":5000,"cacheWrite":100,"totalTokens":5145,"cost":{"total":0.005}}}}"#, "\n"
        );
        let parsed = parse_omp_ndjson_events(ndjson);
        assert_eq!(parsed.actual_provider.as_deref(), Some("anthropic"));
        assert_eq!(parsed.actual_model.as_deref(), Some("claude-haiku-4-5"));
        assert_eq!(parsed.text, "OK verified");
        assert_eq!(parsed.telemetry.turns, 2);
        assert_eq!(parsed.telemetry.tool_calls, 3);
        assert_eq!(parsed.telemetry.local_fast_calls, 2);
        assert_eq!(parsed.telemetry.guard_blocks, 1);
        assert_eq!(parsed.telemetry.tools_used.get("bash"), Some(&1));
        assert_eq!(parsed.telemetry.tools_used.get("ast_grep"), Some(&1));
        let usage = parsed.usage.expect("accumulated usage");
        assert_eq!(usage["input"].as_u64(), Some(15));
        assert_eq!(usage["output"].as_u64(), Some(60));
        assert_eq!(usage["cacheRead"].as_u64(), Some(5000));
        assert_eq!(usage["cacheWrite"].as_u64(), Some(5100));
        assert_eq!(usage["totalTokens"].as_u64(), Some(10175));
        assert!((usage.pointer("/cost/total").and_then(|v| v.as_f64()).unwrap() - 0.015).abs() < 1e-9);
        assert_eq!(verify_vendor_match("anthropic/claude-opus-5-5", parsed.actual_provider.as_deref(), parsed.actual_model.as_deref()), (true, true));
        assert_eq!(verify_model_match("anthropic/claude-opus-5-5", parsed.actual_model.as_deref()), false);
        assert_eq!(verify_vendor_match("anthropic/claude-haiku-4-5", parsed.actual_provider.as_deref(), parsed.actual_model.as_deref()), (true, false));
        assert_eq!(verify_model_match("anthropic/claude-haiku-4-5", parsed.actual_model.as_deref()), true);
        assert_eq!(verify_vendor_match("openai-codex/gpt-6-luna", parsed.actual_provider.as_deref(), parsed.actual_model.as_deref()), (false, true));
    }

    #[test]
    fn build_omp_panel_args_enforces_guard_hook_and_local_fast_tools() {
        let root = resolve_target_root(None).expect("repo root");
        let overlay = Path::new("/tmp/panel.yml");
        let default_args = build_omp_panel_args(&root, overlay, "anthropic/claude-opus-5-5", "low", false)
            .expect("default args");
        assert!(default_args.iter().any(|a| a == "--no-tools"));
        assert!(!default_args.iter().any(|a| a == "--tools"));
        assert!(!default_args.iter().any(|a| a == "--hook"));
        assert!(!default_args.iter().any(|a| a == "--append-system-prompt"));

        let read_args = build_omp_panel_args(&root, overlay, "anthropic/claude-opus-5-5", "low", true)
            .expect("read args");
        assert!(!read_args.iter().any(|a| a == "--no-tools"), "cannot mix --no-tools with --hook");
        assert!(read_args.windows(2).any(|w| w == ["--tools", "read,grep,glob,ast_grep,bash"]));
        assert!(read_args.iter().any(|a| a == "--only-mcp=__none__"));
        assert!(read_args.windows(2).any(|w| w[0] == "--hook" && w[1].ends_with(PANEL_BOUNDARY_GUARD_REL)));
        assert!(read_args.windows(2).any(|w| w[0] == "--append-system-prompt" && w[1].contains("cogain-fast") && w[1].contains("cogain-lsp")));

        // Fail-closed invariant: nếu thiếu boundary-guard.ts, cấm bật --allow-read-tools
        let missing_root = Path::new("/tmp/nonexistent-cogain-panel-root-check");
        assert!(build_omp_panel_args(missing_root, overlay, "anthropic/claude-opus-5-5", "low", true).is_err());
    }

    #[test]
    fn stdin_transport_handles_256kib_utf8_prompt_without_argv_or_pipe_deadlock() {
        let unit = "Kiểm toán tiếng Việt có dấu 1234567890 — biên tiến trình!\n";
        let mut payload = String::with_capacity(270 * 1024);
        while payload.len() < 256 * 1024 {
            payload.push_str(unit);
        }
        let expected_sha = crate::common::sha256_hex(payload.as_bytes());
        let mut cmd = Command::new("cat");
        let (status, stdout, stderr, timed_out) =
            run_process_with_stdin_timeout(&mut cmd, payload.as_bytes(), 15).unwrap();
        assert!(!timed_out);
        assert!(status.success());
        assert!(stderr.is_empty());
        assert_eq!(stdout.len(), payload.len());
        assert_eq!(crate::common::sha256_hex(&stdout), expected_sha);
    }

    #[test]
    fn stdin_transport_returns_nonzero_exit_without_hanging() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "cat >/dev/null; echo err >&2; exit 42"]);
        let (status, _stdout, stderr, timed_out) =
            run_process_with_stdin_timeout(&mut cmd, b"hello", 10).unwrap();
        assert!(!timed_out);
        assert_eq!(status.code(), Some(42));
        assert!(String::from_utf8_lossy(&stderr).contains("err"));
    }
}

use crate::common::{
    lexically_normalize, resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
    SCHEMA_VERSION,
};
use crate::gitlab::{
    curl_json, redact_secrets, resolve_token, run_git_opt, try_parse_gitlab_remote, url_encode,
};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_COMMIT_LIMIT: usize = 8;
const MAX_COMMIT_LIMIT: usize = 25;
const REMOTE_TIMEOUT_SECS: u64 = 3;
const CACHE_TTL_SECS: u64 = 24 * 3600;
const WHY_CACHE_REL: &str = ".agent/scratch/.runtime/why-mr-cache.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetSpec {
    pub path: String,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
}

fn mr_iid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"!(\d{1,7})\b").unwrap())
}

fn warning_comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?://|/\*|\*|#|<!--)\s*(?:WARNING|HACK|FIXME|IMPORTANT|DO\s+NOT|NOTE\s*:|LƯU\s*Ý|CẢNH\s*BÁO)\b").unwrap()
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn parse_target_spec(raw: &str, root: &Path) -> Result<TargetSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Thiếu đường dẫn tệp mục tiêu.".to_string());
    }
    let mut path_part = trimmed;
    let mut start_line = None;
    let mut end_line = None;

    if let Some((left, right)) = trimmed.rsplit_once(':') {
        if !right.is_empty() && right.chars().all(|c| c.is_ascii_digit() || c == '-') {
            if let Some((a, b)) = right.split_once('-') {
                let s = a.parse::<usize>().map_err(|_| format!("Số dòng bắt đầu không hợp lệ: '{a}'"))?;
                let e = b.parse::<usize>().map_err(|_| format!("Số dòng kết thúc không hợp lệ: '{b}'"))?;
                if s == 0 || e < s {
                    return Err(format!("Khoảng dòng không hợp lệ: '{right}'"));
                }
                start_line = Some(s);
                end_line = Some(e);
                path_part = left;
            } else {
                let s = right.parse::<usize>().map_err(|_| format!("Số dòng không hợp lệ: '{right}'"))?;
                if s == 0 {
                    return Err("Số dòng phải >= 1.".to_string());
                }
                start_line = Some(s);
                end_line = Some(s);
                path_part = left;
            }
        }
    }

    let candidate = Path::new(path_part);
    let abs = if candidate.is_absolute() {
        lexically_normalize(candidate)
    } else {
        lexically_normalize(&root.join(candidate))
    };
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let rel = to_posix_rel(&canon_root, &abs)
        .trim_start_matches("./")
        .to_string();
    if rel.starts_with("../") || rel == ".." {
        return Err(format!("Đường dẫn thoát ra ngoài kho mã nguồn: '{path_part}'"));
    }
    Ok(TargetSpec {
        path: rel,
        start_line,
        end_line,
    })
}

pub(crate) fn extract_mr_iids_from_text(text: &str) -> Vec<u64> {
    let mut iids = BTreeSet::new();
    for cap in mr_iid_re().captures_iter(text) {
        if let Ok(id) = cap[1].parse::<u64>() {
            if id > 0 {
                iids.insert(id);
            }
        }
    }
    iids.into_iter().collect()
}

pub(crate) fn extract_warning_comments(
    text: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Vec<Value> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let lo = start_line.unwrap_or(1).max(1);
    let hi = end_line
        .unwrap_or_else(|| lines.len().min(400))
        .min(lines.len());
    if lo > hi {
        return Vec::new();
    }
    let re = warning_comment_re();
    let mut out = Vec::new();
    for line_no in lo..=hi {
        let line_text = lines[line_no - 1];
        if re.is_match(line_text) {
            out.push(json!({
                "line": line_no,
                "text": redact_secrets(line_text.trim()).chars().take(240).collect::<String>(),
            }));
            if out.len() >= 15 {
                break;
            }
        }
    }
    out
}

fn collect_git_commits(
    root: &Path,
    spec: &TargetSpec,
    symbol: Option<&str>,
    limit: usize,
) -> (Vec<Value>, Option<String>) {
    let root_str = root.to_string_lossy().to_string();
    let mut args: Vec<String> = vec![
        "-C".to_string(),
        root_str,
        "log".to_string(),
        "--no-patch".to_string(),
        format!("-n{limit}"),
        "--format=__WHY_COMMIT__%n%H%x1f%an%x1f%aI%x1f%s%x1f%b__WHY_END__".to_string(),
    ];

    if let Some(s) = spec.start_line {
        let e = spec.end_line.unwrap_or(s);
        args.push("-L".to_string());
        args.push(format!("{s},{e}:{}", spec.path));
    } else if let Some(sym) = symbol.filter(|x| !x.trim().is_empty()) {
        args.push("--follow".to_string());
        args.push("-S".to_string());
        args.push(sym.trim().to_string());
        args.push("--".to_string());
        args.push(spec.path.clone());
    } else {
        args.push("--follow".to_string());
        args.push("--".to_string());
        args.push(spec.path.clone());
    }

    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let raw = match run_git_opt(&str_args, true) {
        Ok(out) => out,
        Err(err) => {
            if spec.start_line.is_some() {
                // Fallback to file-level history (with --follow) when -L exceeds file bounds or file was renamed
                let fallback_args = [
                    "-C",
                    args[1].as_str(),
                    "log",
                    "--no-patch",
                    "--follow",
                    args[4].as_str(),
                    args[5].as_str(),
                    "--",
                    spec.path.as_str(),
                ];
                match run_git_opt(&fallback_args, true) {
                    Ok(fb) => fb,
                    Err(e2) => return (Vec::new(), Some(e2)),
                }
            } else {
                return (Vec::new(), Some(err));
            }
        }
    };

    let mut commits = Vec::new();
    for block in raw.split("__WHY_COMMIT__") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        let payload = trimmed.split("__WHY_END__").next().unwrap_or(trimmed).trim();
        let parts: Vec<&str> = payload.splitn(5, '\x1f').collect();
        if parts.len() < 4 {
            continue;
        }
        let sha = parts[0].trim();
        let author = parts[1].trim();
        let date = parts[2].trim();
        let subject = redact_secrets(parts[3].trim());
        let body_raw = parts.get(4).copied().unwrap_or("").trim();
        let body = redact_secrets(body_raw);
        let combined = format!("{subject}\n{body}");
        let mr_iids = extract_mr_iids_from_text(&combined);
        let body_snippet: String = body
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .take(6)
            .collect::<Vec<_>>()
            .join(" | ")
            .chars()
            .take(500)
            .collect();
        commits.push(json!({
            "sha": sha,
            "short_sha": sha.chars().take(10).collect::<String>(),
            "author": author,
            "date": date,
            "subject": subject,
            "body_summary": body_snippet,
            "mr_iids": mr_iids,
        }));
    }
    (commits, None)
}

fn search_markdown_terms(
    text: &str,
    terms: &[String],
    limit: usize,
) -> Vec<Value> {
    let lower_terms: Vec<String> = terms
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.len() >= 3)
        .collect();
    if lower_terms.is_empty() {
        return Vec::new();
    }
    let mut cur_heading = String::new();
    let mut hits = Vec::new();
    let mut seen_headings = BTreeSet::new();
    for (idx, line) in text.lines().enumerate() {
        let t = line.trim();
        if t.starts_with('#') {
            cur_heading = t.trim_start_matches('#').trim().to_string();
        }
        let low = t.to_ascii_lowercase();
        if let Some(matched_term) = lower_terms.iter().find(|term| low.contains(term.as_str())) {
            let key = if cur_heading.is_empty() {
                format!("line:{}", idx + 1)
            } else {
                cur_heading.clone()
            };
            if seen_headings.insert(key) {
                hits.push(json!({
                    "line": idx + 1,
                    "heading": cur_heading,
                    "matched": matched_term,
                    "snippet": redact_secrets(t).chars().take(220).collect::<String>(),
                }));
                if hits.len() >= limit {
                    break;
                }
            }
        }
    }
    hits
}

fn match_exemplar_entries(val: &Value, terms: &[String]) -> Vec<Value> {
    let mut hits = Vec::new();
    let lower_terms: Vec<String> = terms
        .iter()
        .filter(|t| t.len() >= 3)
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if lower_terms.is_empty() {
        return hits;
    }
    let arch_map = val
        .get("archetypes")
        .and_then(|v| v.as_object())
        .or_else(|| val.as_object());
    if let Some(obj) = arch_map {
        for (key, item) in obj {
            if !item.is_object() {
                continue;
            }
            let serialized = serde_json::to_string(item)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if lower_terms.iter().any(|t| serialized.contains(t.as_str())) {
                hits.push(json!({
                    "archetype": key,
                    "title": item.get("title").cloned().unwrap_or(Value::Null),
                    "caution": item.get("caution").cloned().unwrap_or(Value::Null),
                    "anti_exemplars_notes": item.get("anti_exemplars_notes").cloned().unwrap_or(Value::Null),
                }));
            }
        }
    }
    hits
}

fn collect_local_records(root: &Path, spec: &TargetSpec, symbol: Option<&str>) -> Value {
    let path_obj = Path::new(&spec.path);
    let stem = path_obj
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut terms = vec![spec.path.clone()];
    if !stem.is_empty() && stem != "index" {
        terms.push(stem);
    }
    if let Some(sym) = symbol.filter(|s| !s.trim().is_empty()) {
        terms.push(sym.trim().to_string());
    }

    let errors_path = root.join(".planning/errors/ERRORS.md");
    let errors_hits = fs::read_to_string(&errors_path)
        .map(|txt| search_markdown_terms(&txt, &terms, 5))
        .unwrap_or_default();

    let mut adr_hits = Vec::new();
    let adr_dir = root.join("docs/adr");
    if adr_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&adr_dir) {
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                if p.extension().and_then(|e| e.to_str()) == Some("md") {
                    if let Ok(txt) = fs::read_to_string(&p) {
                        let m = search_markdown_terms(&txt, &terms, 2);
                        if !m.is_empty() {
                            adr_hits.push(json!({
                                "file": to_posix_rel(root, &p),
                                "matches": m,
                            }));
                            if adr_hits.len() >= 5 {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut exemplar_hits = Vec::new();
    let ex_path = root.join(".agent/contracts/archetype-exemplars.json");
    if let Ok(raw) = fs::read_to_string(&ex_path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            exemplar_hits = match_exemplar_entries(&val, &terms);
        }
    }

    let target_abs = root.join(&spec.path);
    let warnings = fs::read_to_string(&target_abs)
        .map(|txt| extract_warning_comments(&txt, spec.start_line, spec.end_line))
        .unwrap_or_default();

    json!({
        "errors_md": errors_hits,
        "adrs": adr_hits,
        "exemplars": exemplar_hits,
        "warning_comments": warnings,
    })
}

fn load_why_cache(root: &Path) -> BTreeMap<String, Value> {
    let path = root.join(WHY_CACHE_REL);
    let Ok(raw) = fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return BTreeMap::new();
    };
    let now = now_secs();
    let mut out = BTreeMap::new();
    if let Some(obj) = val.get("entries").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let cached_at = v.get("cached_at").and_then(|x| x.as_u64()).unwrap_or(0);
            if cached_at > 0 && now.saturating_sub(cached_at) <= CACHE_TTL_SECS {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out
}

fn save_why_cache(root: &Path, entries: &BTreeMap<String, Value>) {
    let path = root.join(WHY_CACHE_REL);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let payload = json!({ "entries": entries });
    if fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(&payload).unwrap_or_default())).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

fn sanitize_notes(notes_val: &Value) -> Vec<Value> {
    let Some(arr) = notes_val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter(|n| n.get("system").and_then(|v| v.as_bool()) != Some(true))
        .filter_map(|n| {
            let body = n.get("body").and_then(|v| v.as_str()).unwrap_or("").trim();
            if body.is_empty() {
                return None;
            }
            Some(json!({
                "author": n.pointer("/author/username").or_else(|| n.pointer("/author/name")).and_then(|v| v.as_str()).unwrap_or("unknown"),
                "created_at": n.get("created_at").and_then(|v| v.as_str()).unwrap_or(""),
                "body": redact_secrets(body).chars().take(400).collect::<String>(),
            }))
        })
        .take(5)
        .collect()
}

fn fetch_remote_mr_context(
    root: &Path,
    remote_name: &str,
    commits: &[Value],
) -> Value {
    let (base_url, project_path) = match try_parse_gitlab_remote(remote_name) {
        Ok(pair) => pair,
        Err(reason) => {
            return json!({
                "enabled": true,
                "skipped_reason": reason,
                "merge_requests": [],
            });
        }
    };
    let (token_opt, _) = resolve_token();
    let Some(token) = token_opt else {
        return json!({
            "enabled": true,
            "skipped_reason": "Thiếu GitLab token (GITLAB_TOKEN hoặc ~/.config/cogain/gitlab-token); bỏ qua tra cứu MR remote.",
            "merge_requests": [],
        });
    };

    let enc_proj = url_encode(&project_path);
    let mut cache = load_why_cache(root);
    let mut cache_dirty = false;
    let mut mrs: Vec<Value> = Vec::new();
    let mut seen_iids = BTreeSet::new();
    let mut aborted_after_error = false;
    let mut last_error: Option<String> = None;

    for c in commits {
        let sha = c.get("sha").and_then(|v| v.as_str()).unwrap_or("");
        let mut iids: Vec<u64> = c
            .get("mr_iids")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
            .unwrap_or_default();

        if iids.is_empty() && !sha.is_empty() {
            let sha_key = format!("sha:{sha}");
            if let Some(cached) = cache.get(&sha_key) {
                if let Some(arr) = cached.get("iids").and_then(|v| v.as_array()) {
                    iids = arr.iter().filter_map(|x| x.as_u64()).collect();
                }
            } else {
                let api_path = format!("/projects/{enc_proj}/repository/commits/{sha}/merge_requests");
                match curl_json(&base_url, &token, &api_path, "GET", None, REMOTE_TIMEOUT_SECS, true) {
                    Ok(val) => {
                        if let Some(arr) = val.as_array() {
                            for item in arr {
                                if let Some(iid) = item.get("iid").and_then(|x| x.as_u64()) {
                                    iids.push(iid);
                                }
                            }
                        }
                        cache.insert(
                            sha_key,
                            json!({ "cached_at": now_secs(), "iids": iids }),
                        );
                        cache_dirty = true;
                    }
                    Err(e) => {
                        aborted_after_error = true;
                        last_error = Some(redact_secrets(&e));
                        break;
                    }
                }
            }
        }

        for iid in iids {
            if !seen_iids.insert(iid) {
                continue;
            }
            let mr_key = format!("mr:{iid}");
            if let Some(cached) = cache.get(&mr_key) {
                if let Some(data) = cached.get("data") {
                    mrs.push(data.clone());
                    continue;
                }
            }
            let mr_path = format!("/projects/{enc_proj}/merge_requests/{iid}");
            let mr_val = match curl_json(&base_url, &token, &mr_path, "GET", None, REMOTE_TIMEOUT_SECS, true) {
                Ok(v) => v,
                Err(e) => {
                    aborted_after_error = true;
                    last_error = Some(redact_secrets(&e));
                    break;
                }
            };
            let notes_path = format!("/projects/{enc_proj}/merge_requests/{iid}/notes?per_page=20&sort=asc");
            let notes_vec = match curl_json(&base_url, &token, &notes_path, "GET", None, REMOTE_TIMEOUT_SECS, true) {
                Ok(v) => sanitize_notes(&v),
                Err(_) => Vec::new(),
            };
            let mr_entry = json!({
                "iid": iid,
                "title": redact_secrets(mr_val.get("title").and_then(|v| v.as_str()).unwrap_or("")),
                "author": mr_val.pointer("/author/username").and_then(|v| v.as_str()).unwrap_or(""),
                "merged_at": mr_val.get("merged_at").and_then(|v| v.as_str()).unwrap_or(""),
                "description_excerpt": redact_secrets(mr_val.get("description").and_then(|v| v.as_str()).unwrap_or(""))
                    .chars()
                    .take(600)
                    .collect::<String>(),
                "notes": notes_vec,
            });
            cache.insert(
                mr_key,
                json!({ "cached_at": now_secs(), "data": mr_entry }),
            );
            cache_dirty = true;
            mrs.push(mr_entry);
            if mrs.len() >= 5 {
                break;
            }
        }
        if aborted_after_error || mrs.len() >= 5 {
            break;
        }
    }

    if cache_dirty {
        save_why_cache(root, &cache);
    }

    json!({
        "enabled": true,
        "aborted_after_error": aborted_after_error,
        "error": last_error,
        "merge_requests": mrs,
    })
}

fn print_help() {
    println!(
        "cogain-fast why - Truy xuất lịch sử \"vì sao\" của đoạn mã (ưu tiên cục bộ, tùy chọn --remote GitLab MR)

Cách dùng:
  cogain-fast why <path[:start[-end]]> [--symbol <name>] [--limit N] [--remote] [--remote-name origin] [--root <dir>] [--json]

Tùy chọn:
  --symbol <name>       Lọc lịch sử git theo thay đổi ký hiệu (-S <name>) và tra thêm trong ERRORS/ADR
  --limit <N>           Số commit tối đa cần truy xuất (mặc định: 8, tối đa: 25)
  --remote              Tra thêm tiêu đề, mô tả & bình luận MR từ GitLab (timeout 3s/call, fail-fast + cache)
  --remote-name <name>  Tên git remote khi dùng --remote (mặc định: origin)
  --root <dir>          Thư mục gốc repo (mặc định: git root hiện tại)
  --json                Xuất đúng 1 JSON document ra stdout
  -h, --help            Hiển thị trợ giúp và thoát 0

Lưu ý: Dữ liệu lịch sử (Record Fact) giải thích ý định trước đây và KHÔNG ghi đè hành vi runtime thực tế của mã nguồn."
    );
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }

    let mut target_arg: Option<String> = None;
    let mut symbol_arg: Option<String> = None;
    let mut limit = DEFAULT_COMMIT_LIMIT;
    let mut use_remote = false;
    let mut remote_name = "origin".to_string();
    let mut root_arg: Option<String> = None;
    let mut want_json = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--symbol" if i + 1 < args.len() => {
                i += 1;
                symbol_arg = Some(args[i].clone());
            }
            "--limit" if i + 1 < args.len() => {
                i += 1;
                limit = args[i].parse::<usize>().unwrap_or(DEFAULT_COMMIT_LIMIT).clamp(1, MAX_COMMIT_LIMIT);
            }
            "--remote" => use_remote = true,
            "--remote-name" if i + 1 < args.len() => {
                i += 1;
                remote_name = args[i].clone();
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            s if s.starts_with('-') => {
                eprintln!("✖ Tham số không hợp lệ: {s}");
                return EXIT_INVALID_ARGS;
            }
            s if target_arg.is_none() => target_arg = Some(s.to_string()),
            s => {
                eprintln!("✖ Tham số thừa: {s}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    let Some(raw_target) = target_arg else {
        eprintln!("✖ Thiếu đường dẫn mục tiêu. Dùng --help để xem cách dùng.");
        return EXIT_INVALID_ARGS;
    };

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let spec = match parse_target_spec(&raw_target, &root) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("✖ {msg}");
            return EXIT_INVALID_ARGS;
        }
    };

    let (commits, git_err) = collect_git_commits(&root, &spec, symbol_arg.as_deref(), limit);
    let records = collect_local_records(&root, &spec, symbol_arg.as_deref());
    let remote = if use_remote {
        fetch_remote_mr_context(&root, &remote_name, &commits)
    } else {
        json!({ "enabled": false, "merge_requests": [] })
    };

    if !root.join(&spec.path).exists() && commits.is_empty() {
        eprintln!("✖ Không tìm thấy tệp hoặc lịch sử git cho '{}'.", spec.path);
        return EXIT_FAIL;
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "authority_note": "Record Fact (lịch sử & lý do) luôn đứng sau Runtime Fact (hành vi mã nguồn đang chạy).",
        "target": {
            "path": spec.path,
            "start_line": spec.start_line,
            "end_line": spec.end_line,
            "symbol": symbol_arg,
        },
        "git_error": git_err,
        "commits": commits,
        "records": records,
        "remote": remote,
    });

    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!("=== cogain-fast why: {} ===", spec.path);
        println!("Nguyên tắc: Record Fact chỉ giải thích ý định cũ, luôn đối chiếu lại với mã nguồn sống.");
        if let Some(arr) = payload.get("commits").and_then(|v| v.as_array()) {
            println!("\n[Git commits ({})]", arr.len());
            for c in arr {
                let ssha = c.get("short_sha").and_then(|v| v.as_str()).unwrap_or("");
                let dt = c.get("date").and_then(|v| v.as_str()).unwrap_or("");
                let subj = c.get("subject").and_then(|v| v.as_str()).unwrap_or("");
                println!("  - {ssha} ({dt}) {subj}");
                if let Some(bs) = c.get("body_summary").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    println!("    Lý do: {bs}");
                }
            }
        }
        if let Some(errs) = payload.pointer("/records/errors_md").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
            println!("\n[ERRORS.md ({})]", errs.len());
            for e in errs {
                println!(
                    "  - L{}: [{}] {}",
                    e["line"].as_u64().unwrap_or(0),
                    e["heading"].as_str().unwrap_or(""),
                    e["snippet"].as_str().unwrap_or("")
                );
            }
        }
        if let Some(warns) = payload.pointer("/records/warning_comments").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
            println!("\n[Bình luận cảnh báo ({})]", warns.len());
            for w in warns {
                println!("  - L{}: {}", w["line"].as_u64().unwrap_or(0), w["text"].as_str().unwrap_or(""));
            }
        }
        if use_remote {
            if let Some(skip) = payload.pointer("/remote/skipped_reason").and_then(|v| v.as_str()) {
                println!("\n[GitLab MR remote]: Bỏ qua ({skip})");
            } else if let Some(mrs) = payload.pointer("/remote/merge_requests").and_then(|v| v.as_array()) {
                println!("\n[GitLab MR remote ({})]", mrs.len());
                for mr in mrs {
                    println!("  - !{}: {}", mr["iid"].as_u64().unwrap_or(0), mr["title"].as_str().unwrap_or(""));
                }
            }
        }
    }

    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_target_spec_supports_single_and_range_lines() {
        let root = std::env::temp_dir().join(format!("why-spec-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&root);
        let s1 = parse_target_spec("src/Foo.cs:10-25", &root).unwrap();
        assert_eq!(s1.path, "src/Foo.cs");
        assert_eq!(s1.start_line, Some(10));
        assert_eq!(s1.end_line, Some(25));

        let s2 = parse_target_spec("./src/Bar.ts:42", &root).unwrap();
        assert_eq!(s2.path, "src/Bar.ts");
        assert_eq!(s2.start_line, Some(42));
        assert_eq!(s2.end_line, Some(42));

        assert!(parse_target_spec("src/Foo.cs:30-10", &root).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn extract_mr_iids_finds_squash_and_merge_references() {
        let txt = "Merge branch 'feat/x' into 'develop'\n\nSee merge request org/repo!4621 and follow-up !4620";
        assert_eq!(extract_mr_iids_from_text(txt), vec![4620, 4621]);
    }

    #[test]
    fn extract_warning_comments_filters_to_requested_range() {
        let src = "line 1\n// WARNING: keep HrConfirmedDate invariant\nline 3\n// LƯU Ý: do not remove";
        let hits = extract_warning_comments(src, Some(1), Some(3));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["line"], 2);
    }

    #[test]
    fn match_exemplar_entries_unwraps_top_level_archetypes_map() {
        let val = json!({
            "version": 1,
            "archetypes": {
                "payroll-report": {
                    "title": "Payroll Report",
                    "backend_exemplars": ["backend/src/Services/ServiceDesk/PayrollReportQueryHelper.cs"],
                    "caution": ["Keep closed work item query helper"]
                }
            }
        });
        let hits = match_exemplar_entries(&val, &["PayrollReportQueryHelper".to_string()]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["archetype"], "payroll-report");
        assert_eq!(hits[0]["caution"][0], "Keep closed work item query helper");
    }
}

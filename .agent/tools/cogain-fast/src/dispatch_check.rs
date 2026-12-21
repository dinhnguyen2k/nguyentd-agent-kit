use crate::common::{
    lexically_normalize, resolve_target_root, EXIT_DEGRADED, EXIT_INVALID_ARGS, EXIT_OK,
    EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, OnceLock};

fn hotfile_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:DbContext\.cs$|Program\.cs$|ServiceExtensions\.cs$|ConfigureServices\.cs$)").unwrap()
    })
}

fn wild_ext_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\*\.([A-Za-z0-9]+)$").unwrap())
}

fn look_file_ext_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\.[A-Za-z0-9]{1,8}$").unwrap())
}

fn role_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:^|\n)\s*role\s*:\s*([a-z0-9_-]+)").unwrap())
}

fn win_drive_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z]:").unwrap())
}

fn explicit_readonly_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\bchỉ\s+đọc\b|\bread[- ]only\b|vai\s+trò\s*:\s*(?:audit|review|research|chỉ\s+đọc)|cấm\s+sửa\s+(?:file|tệp|code|mã)\s*(?:$|[.,;\n!)])|không\s+(?:được\s+)?sửa\s+(?:file|tệp|code|mã)\s*(?:$|[.,;\n!)]))",
        )
        .unwrap()
    })
}



/// Khóa mục Target (phạm vi ghi). Cố định, không đoán văn xuôi.
const TARGET_KEYS: &[&str] = &["target", "phạm vi", "phạm vi sửa", "phạm vi ghi", "allowed_paths", "allowed paths", "scope"];
/// Khóa mục nghiệm thu.
const ACCEPT_KEYS: &[&str] = &["acceptance", "nghiệm thu", "kiểm chứng", "checks", "tiêu chí nghiệm thu", "validation", "verification"];
/// Dòng phủ định trong Target: đường dẫn trên dòng này không phải phạm vi ghi.
const NEGATIVE_MARKERS: &[&str] = &["không sửa", "không chạm", "trừ", "ngoài", "do not", "except", "non-goal", "đọc", "tham khảo", "chỉ đọc", "read-only", "reference", "read"];
const CODING_BRIEF_HINT: &str = "Mẫu:\n# Target\n- backend/src/...\n# Acceptance\n- <lệnh kiểm> -> <kết quả>";

/// Mảng `"allowed_paths": [...]` trong khối JSON `dispatch-contract` (không đứng đầu dòng).
static JSON_ALLOWED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:allowed_paths|allowed paths)"\s*:\s*\[([^\]]*)\]"#).unwrap());
/// Khóa `"acceptance"` trong khối JSON `dispatch-contract` (giá trị chuỗi không rỗng hoặc mảng).
static JSON_ACCEPTANCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""acceptance"\s*:\s*(?:"[^"\s][^"]*"|\[\s*"[^"\s][^"]*")"#).unwrap());
static JSON_STRING_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([^"]*)""#).unwrap());

/// Nhãn: 1-4 từ, dấu `:` theo sau bởi khoảng trắng hoặc hết dòng (không khớp `agent://...`).
static LABEL_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\*\*)?[\p{L}\p{N}_-]+(?:[ \t]+[\p{L}\p{N}_-]+){0,3}(?:\*\*)?:(?:\s|$)").unwrap()
});

/// Tiêu đề heading `#`..`###` (đã bỏ `#`).
fn md_heading(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let hashes = t.len() - t.trim_start_matches('#').len();
    (1..=3).contains(&hashes).then(|| t[hashes..].trim())
}

/// `s` bắt đầu bằng `key` (không phân biệt hoa thường), trả phần còn lại.
fn strip_key_ci<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = s;
    for kc in key.chars() {
        let c = rest.chars().next()?;
        if !c.to_lowercase().eq(kc.to_lowercase()) {
            return None;
        }
        rest = &rest[c.len_utf8()..];
    }
    Some(rest)
}

/// Phần tiêu đề sau khóa (`# Target (backend/x.cs)` -> `(backend/x.cs)`). Khóa kết thúc ở ranh giới từ.
fn heading_rest<'a>(title: &'a str, keys: &[&str]) -> Option<&'a str> {
    let t = title.trim_matches(|c: char| c == '*' || c == '`' || c.is_whitespace());
    // Tiêu đề đánh số (`5. Acceptance`, `2) Target`) vẫn là heading của khóa đó.
    let t = match t.split_once(['.', ')']) {
        Some((num, rest)) if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) => rest.trim_start(),
        _ => t,
    };
    keys.iter().find_map(|k| {
        strip_key_ci(t, k).filter(|r| r.chars().next().map_or(true, |c| !(c.is_alphanumeric() || c == '_')))
    })
}

/// Heading khớp khi tiêu đề BẮT ĐẦU bằng khóa và khóa kết thúc ở ranh giới từ.
fn heading_key(title: &str, keys: &[&str]) -> bool {
    heading_rest(title, keys).is_some()
}

/// Nhãn `<khóa>:` đầu dòng (sau bullet, `*`, backtick). Trả phần sau dấu `:`.
fn label_rest<'a>(line: &'a str, keys: &[&str]) -> Option<&'a str> {
    let body = line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '*' | '>' | '`'));
    keys.iter().find_map(|k| strip_key_ci(body, k)?.trim_start_matches(['*', '`']).strip_prefix(':'))
}

/// Dòng gạch đầu dòng hoặc đánh số (`- x`, `* x`, `1. x`, `2) x`). Không bao giờ đóng mục.
fn is_bullet_line(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with(['-', '*', '+']) {
        return t[1..].chars().next().map_or(true, char::is_whitespace);
    }
    let d = t.len() - t.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    d > 0 && t[d..].starts_with(['.', ')']) && t[d + 1..].chars().next().map_or(true, char::is_whitespace)
}

/// Dòng là nhãn bất kỳ dạng `<1-4 từ>:` đầu dòng, không gạch đầu dòng (đóng mục đang mở).
fn is_label_line(line: &str) -> bool {
    if is_bullet_line(line) {
        return false;
    }
    let body = line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '*' | '>' | '`'));
    LABEL_LINE_RE.is_match(body)
}

/// Dòng thuộc mục có khóa trong `keys`. Mục mở ở heading hoặc nhãn khóa (phần sau `:` là dòng đầu),
/// kết thúc ở heading kế tiếp hoặc nhãn khóa Target/Acceptance kế tiếp. Không kết thúc ở dòng trống.
fn section_lines<'a>(text: &'a str, keys: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut inside = false;
    // Mục chưa có nội dung: nhãn chung ngay sau heading/nhãn khóa là nội dung, không đóng mục.
    let mut has_content = false;
    for line in text.lines() {
        if let Some(title) = md_heading(line) {
            inside = heading_key(title, keys);
            has_content = false;
        } else if let Some(rest) = label_rest(line, keys) {
            inside = true;
            has_content = !rest.trim().is_empty();
            out.push(rest);
        } else if is_label_line(line) && (!inside || has_content) {
            inside = false;
        } else if inside {
            out.push(line);
            has_content = has_content || !line.trim().is_empty();
        }
    }
    out
}

fn has_section(text: &str, keys: &[&str]) -> bool {
    section_lines(text, keys).iter().any(|l| !l.trim().is_empty())
}

/// Ký tự thuộc một từ đường dẫn/định danh: `read.cs`, `frontend/read`, `read-only` không được coi là từ khóa.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '/' | '\\' | '-')
}

/// Vị trí dấu phủ định đứng đầu từ trong `line` (ranh giới từ đúng ở cả hai phía).
fn first_negative_marker(line: &str) -> Option<usize> {
    line.char_indices().find_map(|(i, _)| {
        let word_start = line[..i].chars().next_back().map_or(true, |c| !is_word_char(c));
        let word_end = |rest: &str| {
            let mut it = rest.chars();
            match it.next() {
                None => true,
                Some('.') => !it.next().is_some_and(char::is_alphanumeric),
                Some(c) => !is_word_char(c),
            }
        };
        (word_start && NEGATIVE_MARKERS.iter().any(|m| strip_key_ci(&line[i..], m).is_some_and(word_end))).then_some(i)
    })
}

/// Bỏ phần phủ định khỏi dòng Target. Phủ định nằm trong ngoặc `(...)` chỉ kéo đến dấu `)` đóng ngoặc;
/// phần sau ngoặc vẫn là phạm vi. Phủ định ngoài ngoặc cắt đến hết dòng.
fn positive_part(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = first_negative_marker(rest) {
        let base = line.len() - rest.len();
        out.push_str(&rest[..i]);
        let before = &line[..base + i];
        let depth = before.matches('(').count() as i64 - before.matches(')').count() as i64;
        let close = if depth > 0 {
            let mut d = 0i64;
            rest[i..].char_indices().find_map(|(k, c)| {
                match c {
                    '(' => d += 1,
                    ')' if d == 0 => return Some(i + k),
                    ')' => d -= 1,
                    _ => {}
                }
                None
            })
        } else {
            None
        };
        match close {
            Some(j) => rest = &rest[j..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Dòng trong mục Target và phần heading sau khóa Target (`# Target (x/y.cs)`).
fn target_lines(text: &str) -> Vec<&str> {
    let heads = text.lines().filter_map(md_heading).filter_map(|t| heading_rest(t, TARGET_KEYS));
    section_lines(text, TARGET_KEYS).into_iter().chain(heads).collect()
}

/// Đường dẫn ghi khai báo trong mục Target (bung glob brace). Đường dẫn sau từ khóa phủ định không tính.
pub fn extract_brief_paths(text: &str) -> Vec<String> {
    let json_items = JSON_ALLOWED_RE
        .captures_iter(text)
        .flat_map(|c| JSON_STRING_RE.captures_iter(&c[1]).map(|q| q[1].to_string()).collect::<Vec<_>>());
    target_lines(text)
        .into_iter()
        .flat_map(|l| split_top_level(&positive_part(l), |c| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ';' | '(' | ')' | '[' | ']' | ',')).into_iter().map(str::to_string).collect::<Vec<_>>())
        .chain(json_items)
        .filter_map(|t| clean_extracted_path_token(&t))
        .filter(|t| t.contains('/') && !t.contains("://"))
        .flat_map(|t| expand_braces(&t))
        .collect()
}

/// Target gom từ từng phần riêng (context, task): văn bản phần này không thành Target của phần kia.
fn brief_target_paths(context: &str, task: &str) -> Vec<String> {
    [context, task].iter().flat_map(|p| extract_brief_paths(p)).collect()
}

/// Đường dẫn có dạng repo: đoạn đầu là tên thư mục thật (không rỗng, không glob, không `..`, không tuyệt đối).
fn is_repo_path(p: &str) -> bool {
    let head = p.split('/').next().unwrap_or("");
    !head.is_empty() && head != ".." && !head.contains(['*', '?', '~']) && !p.starts_with('/')
}

/// Đường dẫn repo có đoạn đầu tồn tại trong `root` (chỉ dùng khi đánh giá phạm vi ghi).
fn existing_repo_paths(root: &Path, paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| is_repo_path(p) && root.join(p.split('/').next().unwrap_or("")).exists())
        .cloned()
        .collect()
}

/// Có mục nghiệm thu: heading/nhãn `ACCEPT_KEYS` hoặc khóa `"acceptance"` trong khối JSON `dispatch-contract`.
fn has_acceptance_marker(text: &str) -> bool {
    has_section(text, ACCEPT_KEYS) || JSON_ACCEPTANCE_RE.is_match(text)
}

/// Brief viết code phải có mục Target và mục nghiệm thu (trên bản đã gộp context + task).
fn validate_coding_brief(text: &str) -> Result<(), String> {
    if extract_brief_paths(text).is_empty() {
        if !has_section(text, TARGET_KEYS) {
            return Err(format!("Brief cho người viết code thiếu phạm vi đường dẫn (mục Target: heading `# Target` hoặc nhãn `allowed_paths:`). {CODING_BRIEF_HINT}"));
        }
        return Err(format!("Mục Target phải có ít nhất một đường dẫn repo thật (không phải mẫu như `backend/src/...`). {CODING_BRIEF_HINT}"));
    }
    if !has_acceptance_marker(text) {
        return Err(format!("Brief cho người viết code thiếu tiêu chí nghiệm thu (mục nghiệm thu: heading `# Acceptance` hoặc nhãn `acceptance:`). {CODING_BRIEF_HINT}"));
    }
    Ok(())
}

/// Brief chỉ đọc (không có mục Target) và khớp dấu hiệu chỉ đọc tường minh.
pub fn is_explicit_readonly_brief(text: &str) -> bool {
    !has_section(text, TARGET_KEYS) && explicit_readonly_re().is_match(text)
}

/// Tách `s` tại `is_delim` nhưng bỏ qua dấu nằm trong `{...}` (glob brace `frontend/{bizdoc,hrm}/src/**`).
fn split_top_level(s: &str, is_delim: impl Fn(char) -> bool) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0usize);
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ if depth <= 0 && is_delim(c) => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Bung glob brace thành các path rời (`a/{b,c}/d` -> `a/b/d`, `a/c/d`); brace hỏng giữ nguyên.
fn expand_braces(tok: &str) -> Vec<String> {
    let Some(open) = tok.find('{') else { return vec![tok.to_string()] };
    let mut depth = 0i32;
    let close = tok[open..].char_indices().find_map(|(i, c)| {
        depth += match c { '{' => 1, '}' => -1, _ => 0 };
        (depth == 0).then_some(open + i)
    });
    let Some(close) = close else { return vec![tok.to_string()] };
    let (head, tail) = (&tok[..open], &tok[close + 1..]);
    split_top_level(&tok[open + 1..close], |c| c == ',')
        .into_iter()
        .flat_map(|alt| expand_braces(&format!("{head}{alt}{tail}")))
        .collect()
}

fn clean_extracted_path_token(raw: &str) -> Option<String> {
    // Placeholder (`backend/src/...`, `…`, `<X>`) không phải đường dẫn thật.
    if raw.contains("...") || raw.contains('…') || raw.contains(['<', '>']) {
        return None;
    }
    let lead = raw
        .trim()
        .trim_start_matches(|c: char| matches!(c, '-' | '*' | ' ' | '\t' | '`' | '"' | '\''));
    let first = split_top_level(lead, |c| matches!(c, '`' | '"' | '\'' | ' ' | '\t' | ')' | ']' | ';' | ','))[0]
        .trim_end_matches(|c: char| matches!(c, ':' | '.' | ',' | ';'));
    // Strip trailing `:line` like `seed.cjs:981` while preserving Windows drive (invalid anyway)
    let without_line = match first.rsplit_once(':') {
        Some((p, line_part))
            if !p.is_empty() && line_part.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '~')) =>
        {
            p
        }
        _ => first,
    };
    let trimmed = without_line.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Trích `contract_ref:` / `contract_version:` đầu dòng trong brief.
pub fn extract_contract_ref_and_ver(text: &str) -> (Option<String>, Option<u64>) {
    static REF_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^contract_ref:[ \t]*(\S+)").unwrap());
    static VER_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^contract_version:[ \t]*([1-9]\d*)").unwrap());
    let cref = REF_RE.captures(text).map(|c| c[1].to_string());
    let cver = VER_RE.captures(text).and_then(|c| c[1].parse::<u64>().ok());
    (cref, cver)
}

fn load_registry(root: &Path) -> Value {
    fs::read_to_string(root.join(".agent/contracts/agent-registry.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// Lỗi biên ghi của `role` cho từng path (R4 tại thời điểm giao việc, cùng nguồn `agent-registry.json` với guard).
/// `deny_overlap`: true thì glob chỉ cần giao với deny là lỗi (CLI tách slice); false thì phải nằm trọn trong deny.
fn role_scope_issues(
    registry: &Value,
    role_name: &str,
    paths: &[String],
    deny_overlap: bool,
) -> Vec<(&'static str, String)> {
    let agent = registry
        .get("agents")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.iter().find(|a| a.get("name").and_then(|n| n.as_str()) == Some(role_name)));
    let Some(agent) = agent else {
        return vec![("unknown-role", format!("Role '{role_name}' không có trong agent-registry.json."))];
    };
    let mut write_paths = str_list(agent.get("write_paths"));
    let deny_globs = str_list(agent.get("deny_write_paths"));
    if write_paths.is_empty() {
        return vec![(
            "R4-zero-write-paths",
            format!("Role '{role_name}' không có quyền ghi vào mã nguồn (write_paths rỗng)."),
        )];
    }
    write_paths.extend(str_list(registry.get("shared_write_paths")));
    let mut issues = Vec::new();
    for raw in paths {
        let p = normalize_path_pattern(raw);
        let mut bare_dir = p.as_str();
        while let Some(stripped) = bare_dir.strip_suffix('*') {
            bare_dir = stripped;
        }
        let bare_dir = bare_dir.trim_end_matches('/');
        let clean = if p.ends_with("/**") || p.ends_with("/*") {
            format!("{bare_dir}/dummy")
        } else {
            p.clone()
        };
        if !matches_any(&clean, &write_paths) {
            issues.push(("R4-outside-write-path", format!("'{p}' nằm ngoài write_paths của '{role_name}'.")));
        }
        let p_reg = (p.contains('*') || p.contains('?')).then(|| glob_to_regex(&p));
        let probe = format!("{bare_dir}/__probe__.cs");
        let hits_deny = matches_any(&clean, &deny_globs)
            || matches_any(&probe, &deny_globs)
            || deny_overlap && deny_globs.iter().any(|dg| {
                let d_pref = get_static_prefix(dg);
                if let Some(re) = &p_reg {
                    if !d_pref.is_empty()
                        && (re.is_match(&d_pref) || re.is_match(&format!("{d_pref}/__probe__.cs")))
                    {
                        return true;
                    }
                }
                explicit_pattern_hits_deny(&p, dg)
            });
        if hits_deny {
            issues.push((
                "R4-deny-write-path",
                format!("'{p}' nằm trong hoặc phủ vào deny_write_paths của '{role_name}'."),
            ));
        }
    }
    issues
}

/// Cổng giao việc cho specialist viết code. `context` (chung) và `task` (riêng) được trích đường dẫn
/// riêng từng phần rồi hợp lại, để mục của `context` không nuốt văn bản của `task`.
/// - `contract_ref` luôn phải giải quyết được, kể cả khi brief có fence inline (I2).
/// - Target phải có ít nhất một đường dẫn repo thật, hoặc đi qua `contract_ref` (I3).
/// - Phạm vi ghi khai báo phải nằm trong `write_paths` của role và khớp `owner` của TASK (I3).
pub fn check_coding_assignment(
    root: &Path,
    local_root: Option<&Path>,
    role: Option<&str>,
    context: &str,
    task: &str,
) -> Result<(), String> {
    check_assignment_scope(root, local_root, role, context, task)?;
    test_plan_gate(root, role, &format!("{context}\n{task}"))
}

fn check_assignment_scope(
    root: &Path,
    local_root: Option<&Path>,
    role: Option<&str>,
    context: &str,
    task: &str,
) -> Result<(), String> {
    let (cref, cver) = extract_contract_ref_and_ver(&format!("{context}\n{task}"));
    let mut task_part = task.to_string();
    if let Some(cref) = cref {
        if let Some(rest) = cref.strip_prefix("local://") {
            let body = local_root
                .filter(|_| !rest.split('/').any(|seg| seg == ".."))
                .and_then(|lr| fs::read_to_string(lr.join(rest)).ok())
                .ok_or_else(|| format!("`contract_ref: {cref}` không tồn tại trong local:// của phiên."))?;
            task_part.push('\n');
            task_part.push_str(&body);
        } else {
            let mut asg = json!({ "contract_ref": cref });
            if let Some(v) = cver {
                asg["contract_version"] = json!(v);
            }
            let manifest = crate::contracts::validate_dispatch_contract(root, &asg)?;
            let owner = manifest["role"].as_str().unwrap_or("");
            if let Some(r) = role {
                if !owner.is_empty() && owner != r {
                    return Err(format!("TASK `{cref}` thuộc owner '{owner}' nhưng đang giao cho '{r}'."));
                }
            }
            let scope = str_list(manifest.get("scope_files"));
            return scope_verdict(root, role, &scope);
        }
    }
    let text = format!("{context}\n{task_part}");
    validate_coding_brief(&text)?;
    let root_prefix = format!("{}/", root.to_string_lossy().trim_end_matches('/'));
    let paths: Vec<String> = brief_target_paths(context, &task_part)
        .into_iter()
        .map(|p| p.strip_prefix(&root_prefix).map(str::to_string).unwrap_or(p))
        .collect();
    if !paths.iter().any(|p| is_repo_path(p)) {
        return Err(format!("Mục Target phải có ít nhất một đường dẫn repo thật (vd `backend/src/...`). {CODING_BRIEF_HINT}"));
    }
    scope_verdict(root, role, &paths)
}

/// Người viết code chỉ nhận việc khi test độc lập đã khóa (`test-author` viết trước), hoặc đang ở pha stub,
/// hoặc khai rõ không đổi hành vi: `test_plan: none - <lý do>`.
fn test_plan_gate(root: &Path, role: Option<&str>, text: &str) -> Result<(), String> {
    static PLAN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t>*-]*test_plan:[ \t]*(.*?)[ \t]*$").unwrap());
    static STUB_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t>*-]*phase:[ \t]*stub\b").unwrap());
    let Some(role) = role.map(str::to_ascii_lowercase) else { return Ok(()) };
    if !matches!(role.as_str(), "backend-specialist" | "frontend-specialist") {
        return Ok(());
    }
    let Some(cap) = PLAN_RE.captures(text) else {
        return Err("Brief cho người viết code thiếu dòng `test_plan: .planning/test-plans/<id>.json` (test do `test-author` viết và khóa trước) hoặc `test_plan: none - <lý do không đổi hành vi>`.".to_string());
    };
    let rest = cap[1].trim();
    if let Some(reason) = rest.replace('`', "").trim().strip_prefix("none") {
        if reason.trim_start_matches([' ', '-', ':', '(']).trim().chars().count() < 5 {
            return Err("`test_plan: none` phải kèm lý do vì sao không đổi hành vi (vd `none - đổi tên biến`).".to_string());
        }
        return Ok(());
    }
    // Chỉ token đầu là đường dẫn plan; phần sau là chú thích.
    let val = rest.split_whitespace().next().unwrap_or("").trim_matches('`');
    if STUB_RE.is_match(text) {
        return crate::test_plan::load_plan(root, val).map(|_| ());
    }
    crate::test_plan::require_locked(root, val)
}

fn scope_verdict(root: &Path, role: Option<&str>, paths: &[String]) -> Result<(), String> {
    let Some(role) = role else {
        return Ok(());
    };
    let paths = existing_repo_paths(root, paths);
    if paths.is_empty() {
        return Ok(());
    }
    let registry = load_registry(root);
    if registry.get("agents").is_none() {
        return Ok(());
    }
    let mut issues: Vec<String> = role_scope_issues(&registry, role, &paths, false).into_iter().map(|(_, m)| m).collect();
    // Khớp guard R2: cây test chỉ thuộc `test-author`, bất kể deny list của role.
    if role != "test-author" {
        let test_globs = str_list(registry.get("test_paths"));
        issues.extend(
            paths
                .iter()
                .filter(|p| test_globs.iter().any(|g| crate::guard::glob_matches(g, p)))
                .map(|p| format!("'{p}' là tệp test, chỉ `test-author` được ghi.")),
        );
    }
    if issues.is_empty() {
        return Ok(());
    }
    Err(issues.join(" "))
}

struct Options {
    role: Option<String>,
    paths_a: Vec<String>,
    paths_b: Vec<String>,
    acceptance: Option<String>,
    brief: Option<String>,
    root: Option<String>,
}

fn print_help() {
    println!(
        "Cogain Dispatch Pre-Flight & Disjoint Slice Checker CLI (chỉ đọc)

Cách dùng:
  cogain-fast check-dispatch validate --role <backend-specialist|frontend-specialist> --paths-a <csv> [--paths-b <csv>] [--acceptance \"...\"] [--json]
  cogain-fast check-dispatch validate --brief <file.md> [--role <role>] [--json]

Options:
  --role <name>        Role specialist dự kiến giao (mặc định tự suy từ brief hoặc bắt buộc nếu dùng --paths-a)
  --paths-a <csv>      Danh sách allowed_paths của slice A
  --paths-b <csv>      Danh sách allowed_paths của slice B (kiểm giao nhau song song)
  --acceptance <text>  Tiêu chí nghiệm thu (kiểm đầy đủ trước dispatch)
  --brief <file>       Đọc brief từ file (trích allowed_paths & acceptance)
  --root <dir>         Thư mục gốc checkout đích
  --json               Xuất đúng 1 JSON document ra stdout
  -h, --help           Hiển thị trợ giúp và thoát 0"
    );
}

fn parse_args(args: &[String]) -> Result<Option<Options>, (String, i32)> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    if cmd != "validate" {
        return Err((
            format!("Subcommand không hợp lệ '{cmd}'. Chỉ hỗ trợ: validate"),
            EXIT_INVALID_ARGS,
        ));
    }
    let mut opts = Options {
        role: None,
        paths_a: Vec::new(),
        paths_b: Vec::new(),
        acceptance: None,
        brief: None,
        root: None,
    };
    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        match arg.as_str() {
            "--json" => {}
            "--role" if i + 1 < args.len() => {
                i += 1;
                opts.role = Some(args[i].clone());
            }
            "--brief" if i + 1 < args.len() => {
                i += 1;
                opts.brief = Some(args[i].clone());
            }
            "--acceptance" if i + 1 < args.len() => {
                i += 1;
                opts.acceptance = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                opts.root = Some(args[i].clone());
            }
            "--paths-a" if i + 1 < args.len() => {
                i += 1;
                opts.paths_a.extend(
                    args[i]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
            }
            "--paths-b" if i + 1 < args.len() => {
                i += 1;
                opts.paths_b.extend(
                    args[i]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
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
    if opts.brief.is_none() && opts.paths_a.is_empty() {
        return Err((
            "Cần truyền --brief <file> hoặc --paths-a <csv>.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    if !opts.paths_a.is_empty() && opts.role.is_none() {
        return Err((
            "Khi truyền --paths-a bắt buộc phải truyền --role <agent-name>.".to_string(),
            EXIT_INVALID_ARGS,
        ));
    }
    Ok(Some(opts))
}

fn glob_to_regex(glob: &str) -> Regex {
    let chars: Vec<char> = glob.chars().collect();
    let mut out = String::from("^");
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '*' {
            if chars.get(i + 1) == Some(&'*') && chars.get(i + 2) == Some(&'/') {
                out.push_str("(?:.+/)?");
                i += 3;
                continue;
            } else if chars.get(i + 1) == Some(&'*') {
                out.push_str(".*");
                i += 2;
                continue;
            } else {
                out.push_str("[^/]*");
            }
        } else if ch == '?' {
            out.push_str("[^/]");
        } else {
            out.push_str(&regex::escape(&ch.to_string()));
        }
        i += 1;
    }
    out.push('$');
    Regex::new(&out).unwrap_or_else(|_| Regex::new("^$").unwrap())
}

fn normalize_path_pattern(p: &str) -> String {
    let cleaned = p.trim().replace('\\', "/");
    if cleaned.is_empty() {
        return String::new();
    }
    let norm = lexically_normalize(Path::new(&cleaned))
        .to_string_lossy()
        .replace('\\', "/");
    let trimmed = norm.strip_prefix("./").unwrap_or(&norm);
    trimmed.trim_end_matches('/').to_string()
}

fn get_static_prefix(p: &str) -> String {
    let mut parts = Vec::new();
    for part in p.split('/') {
        if part.contains('*') || part.contains('?') {
            break;
        }
        parts.push(part);
    }
    parts.join("/")
}

fn get_wildcard_file_ext(p: &str) -> Option<String> {
    let base = p.rsplit('/').next().unwrap_or("");
    wild_ext_re()
        .captures(base)
        .map(|c| format!(".{}", c[1].to_ascii_lowercase()))
}

fn segment_intersects(seg_a: &str, seg_b: &str) -> bool {
    let re_a = glob_to_regex(seg_a);
    let re_b = glob_to_regex(seg_b);
    if !seg_b.contains('*') && !seg_b.contains('?') {
        return re_a.is_match(seg_b);
    }
    if !seg_a.contains('*') && !seg_a.contains('?') {
        return re_b.is_match(seg_a);
    }
    // Hai glob cùng wildcard chỉ giao nhau khi phần chữ đầu/cuối tương thích (`*.json` không giao `*.test.ts`).
    let lit = |s: &str| {
        let wild = |c: char| matches!(c, '*' | '?');
        (s[..s.find(wild).unwrap_or(s.len())].to_string(), s[s.rfind(wild).map_or(0, |i| i + 1)..].to_string())
    };
    let ((pa, sa), (pb, sb)) = (lit(seg_a), lit(seg_b));
    (pa.starts_with(&pb) || pb.starts_with(&pa)) && (sa.ends_with(&sb) || sb.ends_with(&sa))
}

fn explicit_pattern_hits_deny(p: &str, deny_glob: &str) -> bool {
    let p_parts: Vec<&str> = p.split('/').collect();
    let d_parts: Vec<&str> = deny_glob.split('/').collect();
    fn check_segs(p_parts: &[&str], d_parts: &[&str], mut pi: usize, mut di: usize) -> bool {
        while pi < p_parts.len() && di < d_parts.len() {
            let ps = p_parts[pi];
            let ds = d_parts[di];
            if ds == "**" {
                if di == d_parts.len() - 1 {
                    return true;
                }
                for k in pi..p_parts.len() {
                    if p_parts[k] == "**" {
                        continue;
                    }
                    if check_segs(p_parts, d_parts, k, di + 1) {
                        return true;
                    }
                }
                return false;
            }
            if ps == "**" {
                return false;
            }
            if !segment_intersects(ps, ds) {
                return false;
            }
            pi += 1;
            di += 1;
        }
        di >= d_parts.len() || (di == d_parts.len() - 1 && d_parts[di] == "**")
    }
    check_segs(&p_parts, &d_parts, 0, 0)
}

fn matches_any(p: &str, globs: &[String]) -> bool {
    globs.iter().any(|g| glob_to_regex(g).is_match(p))
}

fn paths_overlap(raw_a: &str, raw_b: &str) -> bool {
    let a = normalize_path_pattern(raw_a);
    let b = normalize_path_pattern(raw_b);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if let (Some(ea), Some(eb)) = (get_wildcard_file_ext(&a), get_wildcard_file_ext(&b)) {
        if ea != eb {
            return false;
        }
    }
    let a_wild = a.contains('*') || a.contains('?');
    let b_wild = b.contains('*') || b.contains('?');
    if !a_wild && !b_wild {
        return a == b
            || a.starts_with(&format!("{b}/"))
            || b.starts_with(&format!("{a}/"));
    }
    if a_wild && !b_wild {
        let re_a = glob_to_regex(&a);
        if re_a.is_match(&b) || re_a.is_match(&format!("{b}/__probe__")) {
            return true;
        }
        let b_base = b.rsplit('/').next().unwrap_or("");
        if look_file_ext_re().is_match(b_base) && !b.to_ascii_lowercase().ends_with(".api") {
            return false;
        }
    }
    if b_wild && !a_wild {
        let re_b = glob_to_regex(&b);
        if re_b.is_match(&a) || re_b.is_match(&format!("{a}/__probe__")) {
            return true;
        }
        let a_base = a.rsplit('/').next().unwrap_or("");
        if look_file_ext_re().is_match(a_base) && !a.to_ascii_lowercase().ends_with(".api") {
            return false;
        }
    }
    let pref_a = get_static_prefix(&a);
    let pref_b = get_static_prefix(&b);
    pref_a.is_empty()
        || pref_b.is_empty()
        || pref_a == pref_b
        || pref_a.starts_with(&format!("{pref_b}/"))
        || pref_b.starts_with(&format!("{pref_a}/"))
}

pub fn run(args: &[String]) -> i32 {
    let opts = match parse_args(args) {
        Ok(None) => {
            print_help();
            return EXIT_OK;
        }
        Ok(Some(o)) => o,
        Err((msg, code)) => {
            if args.iter().any(|a| a == "--json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "invalid_args",
                        "error": msg,
                        "scope": {},
                        "findings": [],
                        "changes": [],
                        "skipped": [],
                        "verification": { "status": "not_run" }
                    }))
                    .unwrap_or_default()
                );
            } else {
                eprintln!("✖ {msg}");
            }
            return code;
        }
    };

    let target_root = match resolve_target_root(opts.root.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let reg_path = target_root
        .join(".agent")
        .join("contracts")
        .join("agent-registry.json");
    let reg_text = match fs::read_to_string(&reg_path) {
        Ok(t) => t,
        Err(_) => {
            eprintln!("✖ Thiếu {}", reg_path.display());
            return EXIT_DEGRADED;
        }
    };
    let registry: Value = serde_json::from_str(&reg_text).unwrap_or(Value::Null);

    let mut role = opts.role.clone();
    let mut paths_a = opts.paths_a.clone();
    let mut has_acceptance = opts
        .acceptance
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    if let Some(ref brief) = opts.brief {
        let brief_path = if Path::new(brief).is_absolute() {
            Path::new(brief).to_path_buf()
        } else {
            target_root.join(brief)
        };
        let Ok(brief_text) = fs::read_to_string(&brief_path) else {
            eprintln!("✖ Không tìm thấy --brief: {brief}");
            return EXIT_INVALID_ARGS;
        };
        if role.is_none() {
            if let Some(c) = role_re().captures(&brief_text) {
                role = Some(c[1].trim().to_string());
            }
        }
        if paths_a.is_empty() {
            paths_a = extract_brief_paths(&brief_text);
        }
        if !has_acceptance && has_acceptance_marker(&brief_text) {
            has_acceptance = true;
        }
    }

    let mut issues: Vec<Value> = Vec::new();
    if role.is_none() {
        issues.push(json!({ "level": "error", "rule": "dispatch-role", "message": "Thiếu role specialist (--role hoặc role: trong brief)." }));
    }
    if paths_a.is_empty() {
        issues.push(json!({ "level": "error", "rule": "dispatch-allowed-paths", "message": "Thiếu allowed_paths." }));
    }
    if !has_acceptance {
        issues.push(json!({ "level": "error", "rule": "dispatch-acceptance", "message": "Thiếu tiêu chí nghiệm thu (acceptance)." }));
    }

    let norm_a: Vec<String> = paths_a.iter().map(|p| normalize_path_pattern(p)).collect();
    let norm_b: Vec<String> = opts.paths_b.iter().map(|p| normalize_path_pattern(p)).collect();
    for np in norm_a.iter().chain(norm_b.iter()) {
        if np.starts_with("..")
            || np.starts_with('/')
            || win_drive_re().is_match(np)
            || np.starts_with('~')
        {
            issues.push(json!({
                "level": "error",
                "rule": "path-traversal-outside-repo",
                "message": format!("Đường dẫn ngoài repo root không hợp lệ: '{np}'.")
            }));
        }
    }

    if let Some(role_name) = &role {
        for (rule, message) in role_scope_issues(&registry, role_name, &norm_a, true) {
            issues.push(json!({ "level": "error", "rule": rule, "message": message }));
        }
    }

    let mut overlaps = Vec::new();
    for pa in &norm_a {
        for pb in &norm_b {
            if paths_overlap(pa, pb) {
                overlaps.push((pa.clone(), pb.clone()));
            }
        }
        if hotfile_re().is_match(pa) {
            issues.push(json!({
                "level": "warning",
                "rule": "shared-registration-hotfile",
                "message": format!("'{pa}' là file đăng ký dùng chung, tránh chia nhiều slice ghi đồng thời.")
            }));
        }
    }
    for (a, b) in overlaps {
        issues.push(json!({
            "level": "error",
            "rule": "non-disjoint-parallel-paths",
            "message": format!("Chồng lấn phạm vi song song: '{a}' <-> '{b}'.")
        }));
    }

    finish_report(role.as_deref(), &norm_a, &norm_b, has_acceptance, issues)
}

fn finish_report(
    role: Option<&str>,
    norm_a: &[String],
    norm_b: &[String],
    has_acceptance: bool,
    issues: Vec<Value>,
) -> i32 {
    let has_errors = issues
        .iter()
        .any(|i| i.get("level").and_then(|v| v.as_str()) == Some("error"));
    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": if has_errors { "blocked" } else { "ok" },
        "scope": {
            "role": role,
            "paths_a": norm_a,
            "paths_b": norm_b,
            "has_acceptance": has_acceptance,
        },
        "findings": issues,
        "changes": [],
        "skipped": [],
        "verification": { "status": if has_errors { "dispatch_blocked" } else { "dispatch_ready" } }
    });
    println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    if has_errors {
        EXIT_POLICY_DENY
    } else {
        EXIT_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK_TARGET: &str = "# Target\nbackend/src/HR/Foo.cs\n# Acceptance\ndotnet test -> pass\n";

    #[test]
    fn heading_variants_are_accepted_and_inline_mention_is_not() {
        let t = "## TARGET\nbackend/src/HR/Foo.cs\n### Nghiệm thu\ndotnet test -> pass\n";
        assert!(validate_coding_brief(t).is_ok());
        assert_eq!(extract_brief_paths(t), vec!["backend/src/HR/Foo.cs"]);
        // Từ khóa giữa câu không phải nhãn đầu dòng: không tính là mục nghiệm thu.
        let mid = "# Target\nbackend/src/HR/Foo.cs\nGhi chú acceptance: dotnet test pass\n";
        assert!(validate_coding_brief(mid).is_err());
        assert!(validate_coding_brief(OK_TARGET).is_ok());
    }

    #[test]
    fn heading_key_needs_word_boundary() {
        let t = "# Targets\nbackend/src/HR/Foo.cs\n# Acceptance\nok -> ok\n";
        assert!(validate_coding_brief(t).is_err());
        assert!(validate_coding_brief("# Kiểm chứng Bắt buộc\nbackend/A.cs\n").is_err());
        let ok = "# Target\nbackend/A.cs\n### Kiểm chứng Bắt buộc Trước Khi Báo Cáo (`permitted_checks`)\nok -> ok\n";
        assert!(validate_coding_brief(ok).is_ok());
    }

    #[test]
    fn label_line_keeps_inline_value_and_section_ends_only_at_next_key() {
        let t = "allowed_paths: backend/src/A.cs\nacceptance: dotnet test -> pass\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/A.cs"]);
        assert!(validate_coding_brief(t).is_ok());
        // Dòng trống không kết thúc mục Target: đoạn tiếp theo vẫn thuộc phạm vi.
        let spaced = "# Target\nbackend/src/A.cs\n\nGhi thêm backend/src/Z.cs\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(spaced), vec!["backend/src/A.cs", "backend/src/Z.cs"]);
    }

    #[test]
    fn negative_target_line_grants_no_write_scope() {
        let t = "# Target\n- backend/src/A.cs\n- không sửa backend/src/B.cs\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/A.cs"]);
    }

    #[test]
    fn target_paths_are_taken_per_part_not_from_merged_text() {
        let context = "allowed_paths:\n- backend/src/A.cs\n";
        let task = "Sửa thêm backend/src/B.cs cho xong.\n# Acceptance\nok -> ok\n";
        assert_eq!(brief_target_paths(context, task), vec!["backend/src/A.cs"]);
        let merged = format!("{context}\n{task}");
        assert!(extract_brief_paths(&merged).contains(&"backend/src/B.cs".to_string()));
    }

    #[test]
    fn empty_section_is_rejected() {
        let t = "# Target\n\n# Acceptance\ndotnet test -> pass\n";
        assert!(validate_coding_brief(t).is_err());
    }

    #[test]
    fn paths_outside_target_do_not_grant_write_scope() {
        let t = "# Target\nbackend/src/HR/Foo.cs\n# Acceptance\nTham khảo `.agent/scratch/x.md` và `backend/tests/T.cs` -> ok\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/HR/Foo.cs"]);
    }

    #[test]
    fn target_paths_keep_braces_and_drop_line_notes() {
        let t = "# Target\n- `frontend/{bizdoc,hrm}/src/**` (mới), `backend/src/A.cs:981`\n# Acceptance\nok -> ok\n";
        assert_eq!(
            extract_brief_paths(t),
            vec!["frontend/bizdoc/src/**", "frontend/hrm/src/**", "backend/src/A.cs"]
        );
    }

    #[test]
    fn generic_label_closes_target_and_phrase_key_is_recognized() {
        // `Ghi chú:` là nhãn bất kỳ đầu dòng: đóng mục Target, đường dẫn sau nó không thành phạm vi ghi.
        let t = "# Target\nbackend/src/A.cs\nGhi chú: đọc backend/src/Z.cs\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/A.cs"]);
        // Khóa `Phạm vi ghi:` là khóa Target hợp lệ.
        let phrase = "Phạm vi ghi: backend/src/A.cs\nAcceptance: ok -> ok\n";
        assert!(validate_coding_brief(phrase).is_ok());
        assert_eq!(extract_brief_paths(phrase), vec!["backend/src/A.cs"]);
    }

    #[test]
    fn negative_marker_needs_word_boundaries_on_both_sides() {
        // `trừ` là một phần của `Trừng` nên không phải từ phủ định; đường dẫn vẫn tính.
        let t = "# Target\n- backend/src/A.cs (Trừng cấu hình)\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/A.cs"]);
        let neg = "# Target\n- backend/src/A.cs trừ backend/src/B.cs\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(neg), vec!["backend/src/A.cs"]);
    }

    #[test]
    fn negation_inside_parentheses_does_not_cut_the_rest_of_the_line() {
        // Ca FeTooling: `(qua pnpm, không sửa tay)` không được xóa các đường dẫn đứng sau ngoặc.
        let t = "# Target\n- `pnpm-lock.yaml` (qua pnpm, không sửa tay), `frontend/.oxlintrc.json` (mới), `frontend/x/eslint.config.js`\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(t), vec!["frontend/.oxlintrc.json", "frontend/x/eslint.config.js"]);
        // Phủ định trong ngoặc vẫn bỏ đường dẫn nằm trong ngoặc đó.
        let inner = "# Target\n- backend/src/A.cs (không sửa backend/src/B.cs)\n# Acceptance\nok -> ok\n";
        assert_eq!(extract_brief_paths(inner), vec!["backend/src/A.cs"]);
    }

    #[test]
    fn numbered_heading_is_a_section_key() {
        // Ca RefactorTabsAndDry: mục nghiệm thu là `### 5. Acceptance:` dưới Target đánh số.
        let t = "### 1. Target\n- backend/src/A.cs\n### 5. Acceptance:\n- dotnet build -> 0 lỗi\n";
        assert!(validate_coding_brief(t).is_ok());
        let no_acc = "### 1. Target\n- backend/src/A.cs\n### 5. Goal\n- làm gì đó\n";
        assert!(validate_coding_brief(no_acc).is_err());
    }

    #[test]
    fn placeholder_paths_grant_no_scope_and_hint_is_the_template() {
        for placeholder in ["backend/src/...", "backend/src/…", "backend/<Service>/A.cs"] {
            let t = format!("# Target\n- {placeholder}\n# Acceptance\nok -> ok\n");
            assert!(extract_brief_paths(&t).is_empty(), "{placeholder}");
            let err = validate_coding_brief(&t).unwrap_err();
            assert!(err.contains("# Target\n- backend/src/...") || err.contains("backend/src/..."), "{err}");
        }
    }

    #[test]
    fn bullet_or_numbered_line_never_closes_a_section() {
        let t = "# Target\n- backend/src/A.cs\n- Ghi chú: frontend/shared/X.ts\n1. Edit mode: giữ nguyên\n# Acceptance\n- Edit mode: row có selectedOption\n- dotnet test -> pass\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/A.cs", "frontend/shared/X.ts"]);
        assert!(validate_coding_brief(t).is_ok());
        let unbulleted = "# Target\n- backend/src/A.cs\nGhi chú: frontend/shared/X.ts\n# Acceptance\n- dotnet test -> pass\n";
        assert_eq!(extract_brief_paths(unbulleted), vec!["backend/src/A.cs"]);
    }

    #[test]
    fn absolute_path_under_repo_root_counts_as_repo_path() {
        let task = "# Target\n- `/repo/backend/src/A.cs`\n# Acceptance\n- dotnet test -> pass\n";
        let err = check_coding_assignment(Path::new("/repo"), None, None, "", task).err().unwrap_or_default();
        assert!(!err.contains("đường dẫn repo thật"), "{err}");
        let outside = "# Target\n- `/etc/passwd`\n# Acceptance\n- dotnet test -> pass\n";
        let err = check_coding_assignment(Path::new("/repo"), None, None, "", outside).err().unwrap_or_default();
        assert!(err.contains("đường dẫn repo thật"), "{err}");
    }

    #[test]
    fn url_colon_is_not_a_label_and_hyphen_label_closes_target() {
        let t = "# Target\n- backend/src/A.cs\nNon-goals: frontend/shared/X.ts\n# Acceptance\nĐọc agent://CompletionUiReview rồi chạy -> ok\n- dotnet test -> pass\n";
        assert_eq!(extract_brief_paths(t), vec!["backend/src/A.cs"]);
        assert!(validate_coding_brief(t).is_ok());
    }

    #[test]
    fn json_allowed_paths_in_dispatch_contract_grant_scope_and_prose_does_not() {
        let t = "```json dispatch-contract\n{\"allowed_paths\":[\"backend/src/A.cs\",\"frontend/{bizdoc,hrm}/src/**\"],\"changes\":[{\"instruction\":\"đọc backend/src/Z.cs\"}]}\n```\n# Acceptance\nok -> ok\n";
        assert_eq!(
            extract_brief_paths(t),
            vec!["backend/src/A.cs", "frontend/bizdoc/src/**", "frontend/hrm/src/**"]
        );
        assert!(validate_coding_brief(t).is_ok());
        let json_acceptance = "```json dispatch-contract\n{\"allowed_paths\":[\"backend/src/A.cs\"],\"acceptance\":\"dotnet test -> pass\"}\n```\n";
        assert!(validate_coding_brief(json_acceptance).is_ok());
        let json_empty = "```json dispatch-contract\n{\"allowed_paths\":[\"backend/src/A.cs\"],\"acceptance\":\"\"}\n```\n";
        assert!(validate_coding_brief(json_empty).unwrap_err().contains("nghiệm thu"));
        let prose_only = "Sửa backend/src/A.cs theo yêu cầu.\n# Acceptance\nok -> ok\n";
        assert!(validate_coding_brief(prose_only).unwrap_err().contains("thiếu phạm vi đường dẫn"));
    }

    #[test]
    fn readonly_brief_needs_no_target_section() {
        assert!(is_explicit_readonly_brief("Chỉ đọc: audit kiến trúc, không sửa file.\n"));
        assert!(!is_explicit_readonly_brief("Chỉ đọc tham khảo.\n# Target\nbackend/src/A/B.cs\n"));
    }

    #[test]
    fn test_plan_token_ignores_trailing_note_and_none_reason_is_read() {
        let root = Path::new("/nonexistent-root");
        let err = test_plan_gate(
            root,
            Some("backend-specialist"),
            "test_plan: .planning/test-plans/nope.json (ghi chú dài)\n",
        )
        .unwrap_err();
        assert!(err.contains(".planning/test-plans/nope.json"));
        assert!(!err.contains("ghi chú"));
        assert!(test_plan_gate(root, Some("backend-specialist"), "test_plan: none - đổi tên biến\n").is_ok());
        assert!(test_plan_gate(root, Some("backend-specialist"), "test_plan: `none` - đổi tên biến\n").is_ok());
        assert!(test_plan_gate(root, Some("backend-specialist"), "test_plan: none - ngắn\n").is_err());
    }
}

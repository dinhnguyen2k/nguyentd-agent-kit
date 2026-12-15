use crate::common::{
    lexically_normalize, resolve_target_root, EXIT_DEGRADED, EXIT_INVALID_ARGS, EXIT_OK,
    EXIT_POLICY_DENY, SCHEMA_VERSION,
};
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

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

fn allowed_block_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|\n)\s*(?:[-*]\s*)?\*{0,2}allowed_paths\*{0,2}\s*:\s*([^\n]*(?:\n[ \t]+-\s+[^\n]+)*)").unwrap()
    })
}

fn bullet_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\s*-\s+([^\n]+)").unwrap())
}

fn accept_inline_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|\n)[ \t]*(?:[-*][ \t]*)?\*{0,2}acceptance\*{0,2}[ \t]*:[ \t]*\*{0,2}[ \t]*([^\n]*)").unwrap()
    })
}

fn next_line_accept_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\n([ \t]+(?:-[ \t]*|[A-Za-z0-9_*`\[][^\n]*))").unwrap())
}

fn win_drive_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z]:").unwrap())
}

fn scope_heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)^\s*(?:#{1,6}\s*|[-*]\s*)?\*{0,2}`?(?:allowed[ _-]?paths|phạm\s+vi\s*(?:đường\s+dẫn|tệp|file|sửa|ghi|thay\s+đổi)|chỉ\s+(?:được\s+)?(?:sửa|ghi|chạm)|target\s+files|files\s+to\s+(?:edit|modify|change))`?\*{0,2}\s*:?\s*(.*)$",
        )
        .unwrap()
    })
}

fn scope_keyword_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\ballowed[ _-]?paths\b|\bcontract_ref:|phạm\s+vi\s*(?:đường\s+dẫn|tệp|file|sửa|ghi|thay\s+đổi)|chỉ\s+(?:được\s+)?(?:sửa|ghi|chạm)\s+trong|target\s+files|files\s+to\s+(?:edit|modify|change))",
        )
        .unwrap()
    })
}

fn repo_path_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[\s`'x22(\[-])((?:backend|frontend)/[A-Za-z0-9_./*{}$-]{3,})").unwrap()
    })
}

fn explicit_accept_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)(?:\bacceptance\b|tiêu\s+chí\s+nghiệm\s+thu)").unwrap())
}

fn semantic_accept_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:nghiệm\s+thu|kiểm\s+chứng|kiểm\s+tra\s+bắt\s+buộc|permitted[ _-]?checks|\bvalidation\s*:|bất\s+biến|\binvariants?\b|tiêu\s+chí|điều\s+kiện\s+hoàn\s+tất|definition\s+of\s+done|yêu\s+cầu\s+(?:thực\s+thi|thay\s+đổi|chi\s+tiết|kỹ\s+thuật)|các\s+bước\s+(?:bắt\s+buộc|thực\s+thi|cần\s+làm)|fast-build\.sh|fast-check\.sh|ci-parity\.sh|cogain-fast(?:\.sh)?\s+verify|cogain-lsp\s+check|lsp-cli\s+check|dotnet\s+(?:build|test)|vitest\s+run)",
        )
        .unwrap()
    })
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

fn coding_role_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\[role:\s*(?:backend-specialist|frontend-specialist|test-author)\]")
            .unwrap()
    })
}

pub fn is_explicit_readonly_brief(text: &str) -> bool {
    if coding_role_tag_re().is_match(text) || scope_heading_re().is_match(text) {
        return false;
    }
    explicit_readonly_re().is_match(text)
}

fn clean_extracted_path_token(raw: &str) -> Option<String> {
    let first = raw
        .trim()
        .trim_start_matches(|c: char| matches!(c, '-' | '*' | ' ' | '\t' | '`' | '"' | '\''))
        .split(|c: char| matches!(c, '`' | '"' | '\'' | ' ' | '\t' | ')' | ']' | ';' | ','))
        .next()
        .unwrap_or("")
        .trim_end_matches(|c: char| matches!(c, ':' | '.' | ',' | ';'));
    // Strip trailing `:line` like `seed.cjs:981` while preserving Windows drive (invalid anyway)
    let without_line = match first.rsplit_once(':') {
        Some((p, line_part))
            if !p.is_empty() && line_part.chars().all(|c| c.is_ascii_digit() || c == '-') =>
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

pub fn extract_brief_paths(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(c) = allowed_block_re().captures(text) {
        let raw_block = &c[1];
        let bullets: Vec<String> = bullet_re()
            .captures_iter(raw_block)
            .filter_map(|m| clean_extracted_path_token(&m[1]))
            .collect();
        if !bullets.is_empty() {
            for b in bullets {
                if !out.contains(&b) {
                    out.push(b);
                }
            }
        } else {
            for part in raw_block.replace(['[', ']'], "").split(',') {
                if let Some(clean) = clean_extracted_path_token(part) {
                    if !out.contains(&clean) {
                        out.push(clean);
                    }
                }
            }
        }
    }
    if out.is_empty() {
        // Parse markdown heading block such as `### allowed_paths` or `### Allowed Paths` followed by `- backend/...`
        let lines: Vec<&str> = text.lines().collect();
        let mut idx = 0usize;
        while idx < lines.len() {
            if let Some(cap) = scope_heading_re().captures(lines[idx]) {
                let inline_tail = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
                if !inline_tail.is_empty() && (inline_tail.contains('/') || inline_tail.contains('*')) {
                    for part in inline_tail.replace(['[', ']'], "").split(',') {
                        if let Some(clean) = clean_extracted_path_token(part) {
                            if !out.contains(&clean) {
                                out.push(clean);
                            }
                        }
                    }
                }
                idx += 1;
                while idx < lines.len() {
                    let l = lines[idx].trim();
                    if l.is_empty() {
                        idx += 1;
                        continue;
                    }
                    if l.starts_with('#') {
                        break;
                    }
                    if l.starts_with('-') || l.starts_with('*') {
                        if let Some(clean) = clean_extracted_path_token(l) {
                            if (clean.contains('/') || clean.contains('*')) && !out.contains(&clean) {
                                out.push(clean);
                            }
                        }
                        idx += 1;
                        continue;
                    }
                    break;
                }
                continue;
            }
            idx += 1;
        }
    }
    if out.is_empty() {
        for cap in repo_path_token_re().captures_iter(text) {
            if let Some(clean) = clean_extracted_path_token(&cap[1]) {
                // Exclude build/check runner scripts from counting as editable source path scope!
                if matches!(
                    clean.as_str(),
                    "backend/fast-build.sh" | "frontend/fast-check.sh"
                ) {
                    continue;
                }
                if !out.contains(&clean) {
                    out.push(clean);
                }
            }
        }
    }
    out
}

pub fn has_semantic_scope(text: &str) -> bool {
    scope_keyword_re().is_match(text) || !extract_brief_paths(text).is_empty()
}

pub fn has_semantic_acceptance(text: &str) -> bool {
    if let Some(m) = accept_inline_re().captures(text) {
        let cleaned = m[1]
            .trim_end_matches(|c| c == '*' || c == ' ' || c == '\t')
            .trim();
        if !cleaned.is_empty() {
            return true;
        }
        if let Some(full) = m.get(0) {
            let after = &text[full.end()..];
            if let Some(nl) = next_line_accept_re().captures(after) {
                if !nl[1].trim().is_empty() {
                    return true;
                }
            }
        }
    }
    let non_ws = text.chars().filter(|c| !c.is_whitespace()).count();
    if explicit_accept_re().is_match(text) && non_ws >= 25 {
        return true;
    }
    non_ws >= 45 && semantic_accept_re().is_match(text)
}

pub fn validate_coding_dispatch_brief_text(text: &str) -> Result<(), String> {
    let has_scope = has_semantic_scope(text);
    let has_acc = has_semantic_acceptance(text);
    match (has_scope, has_acc) {
        (true, true) => Ok(()),
        (false, false) => Err(
            "Giao việc cho specialist viết code cần ghi rõ phạm vi đường dẫn (`allowed_paths`, `contract_ref:` hoặc tệp `backend/...` / `frontend/...`) VÀ tiêu chí nghiệm thu / bất biến / lệnh kiểm chứng.".to_string()
        ),
        (false, true) => Err(
            "Giao việc cho specialist viết code thiếu phạm vi đường dẫn (`allowed_paths`, `contract_ref:` hoặc danh sách tệp `backend/...` / `frontend/...`).".to_string()
        ),
        (true, false) => Err(
            "Giao việc cho specialist viết code thiếu tiêu chí nghiệm thu / bất biến cần khóa / lệnh kiểm chứng (`acceptance`, `Bất biến`, `Kiểm chứng`, `fast-build.sh` / `fast-check.sh`).".to_string()
        ),
    }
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
    true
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
        if !has_acceptance && has_semantic_acceptance(&brief_text) {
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

    if let Some(ref role_name) = role {
        let agent = registry
            .get("agents")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(role_name.as_str()))
            });
        let Some(agent) = agent else {
            issues.push(json!({
                "level": "error",
                "rule": "unknown-role",
                "message": format!("Role '{role_name}' không có trong agent-registry.json.")
            }));
            return finish_report(role.as_deref(), &norm_a, &norm_b, has_acceptance, issues);
        };

        let write_paths: Vec<String> = agent
            .get("write_paths")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let deny_globs: Vec<String> = agent
            .get("deny_write_paths")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();

        if write_paths.is_empty() {
            issues.push(json!({
                "level": "error",
                "rule": "R4-zero-write-paths",
                "message": format!("Role '{role_name}' không có quyền ghi vào mã nguồn (write_paths rỗng).")
            }));
        } else {
            for p in &norm_a {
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
                    issues.push(json!({
                        "level": "error",
                        "rule": "R4-outside-write-path",
                        "message": format!("'{p}' nằm ngoài write_paths của '{role_name}'.")
                    }));
                }
                let p_reg = if p.contains('*') || p.contains('?') {
                    Some(glob_to_regex(p))
                } else {
                    None
                };
                let probe = format!("{bare_dir}/__probe__.cs");
                let hits_deny = matches_any(&clean, &deny_globs)
                    || matches_any(&probe, &deny_globs)
                    || deny_globs.iter().any(|dg| {
                        let d_pref = get_static_prefix(dg);
                        if let Some(ref re) = p_reg {
                            if !d_pref.is_empty()
                                && (re.is_match(&d_pref)
                                    || re.is_match(&format!("{d_pref}/__probe__.cs")))
                            {
                                return true;
                            }
                        }
                        explicit_pattern_hits_deny(p, dg)
                    });
                if hits_deny {
                    issues.push(json!({
                        "level": "error",
                        "rule": "R4-deny-write-path",
                        "message": format!("'{p}' nằm trong hoặc phủ vào deny_write_paths của '{role_name}'.")
                    }));
                }
            }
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

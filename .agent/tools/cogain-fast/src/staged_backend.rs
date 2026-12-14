//! Bản Rust cục bộ của `backend/scripts/check-backend-conventions.mjs` (ADR-0006 và các luật diff C#).
//! Script `.mjs` vẫn là nguồn của team; module này phục vụ hook `local-pre-commit` và `check-conventions`.
use crate::local_commit::{self, DiffRange, StagedPath};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::LazyLock;

const PREFIX: &str = "[check-backend-conventions]";
const ADR_REF: &str = "docs/adr/0006-backend-service-structure-and-validation-boundary.md";
const SERVICES_PREFIX: &str = "backend/src/Services/";
const ALLOWED_PARTIALS: [&str; 5] = ["Method", "Import", "Export", "Excel", "Print"];
const AUTO_FILTERED_ACTIONS: [&str; 4] = ["Create", "Update", "Delete", "DeleteByIds"];
const RULE_AUTH: &str = "auth-custom-mutation-must-authorize";

/// Đọc nội dung tệp theo snapshot của phạm vi diff (index khi staged, `HEAD` khi `--base`).
pub(crate) type ReadFile<'a> = dyn Fn(&str) -> Result<Option<Rc<str>>, String> + 'a;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("regex hợp lệ")
}

static HUNK: LazyLock<Regex> = LazyLock::new(|| re(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@"));
static FIELD_FAILURE: LazyLock<Regex> = LazyLock::new(|| re(r#"Result(?:<[^>()]+>)?\.Failure\(\s*"Trường"#));
static IMPORT_PARTIAL: LazyLock<Regex> = LazyLock::new(|| re(r"\.Import(?:\.[^/]+)?\.cs$"));
static UTC_DATE: LazyLock<Regex> = LazyLock::new(|| re(r"\.UtcDateTime\s*\.\s*(?:Date\b|ToString\s*\()"));
// Bản JS dùng `=(?!=)`; vì sau `=` chỉ được phép là khoảng trắng, `(` hoặc `null` nên `==` tự loại.
static DELETED_DATE: LazyLock<Regex> = LazyLock::new(|| re(r"\.DeletedDate\s*=\s*(?:\([^)]+\)\s*)?null\b"));
static RESET_AUDIT_METHOD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z_][A-Za-z0-9_<>,\s?\[\].]*\s+ResetAudit\s*(?:<[^>()]+>)?\s*\("));
static IGNORE_QUERY_FILTERS: LazyLock<Regex> = LazyLock::new(|| re(r"\.IgnoreQueryFilters\s*\("));
static AS_NO_TRACKING: LazyLock<Regex> = LazyLock::new(|| re(r"\.AsNoTracking(?:WithIdentityResolution)?\s*\("));
static READ_PROJECTION: LazyLock<Regex> =
    LazyLock::new(|| re(r"\.(?:Select|AnyAsync|CountAsync|MaxAsync)\s*(?:<[^>()]+>)?\s*\("));
// Bản JS dùng `(?<![=!<>])=(?!=)`; lookbehind luôn đúng ở vị trí này, lookahead thay bằng ký tự đầu khác `=`.
static CLIENT_SNAPSHOT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b\w*(?:Code|Name)Snapshot\s*(?:\?\?)?=(?:[^=;\n][^;\n]*)?\bdto\.[A-Za-z0-9_?.]*Snapshot\b")
});
static HTTP_MUTATION: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:\[|,)\s*(?:[\w.]*\.)?Http(?:Post|Put|Patch|Delete)(?:Attribute)?\b"));
static AUTH_EXEMPT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?:\[|,)\s*(?:[\w.]*\.)?(?:HasPermission(?:Attribute)?\b|AllowAnonymous(?:Attribute)?\b|SkipPermissionCheck(?:Attribute)?\b|Authorize(?:Attribute)?\s*\([^)\]]*\bPolicy\s*=)")
});
static CONTROLLER_CLASS: LazyLock<Regex> = LazyLock::new(|| re(r"\bclass\s+[A-Za-z_][A-Za-z0-9_]*Controller\b"));
static ANY_CLASS: LazyLock<Regex> = LazyLock::new(|| re(r"\bclass\s+[A-Za-z_][A-Za-z0-9_]*\b"));
static METHOD_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"\b([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>()]+>)?\s*\("));
static ALLOW_COMMENT: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)//\s*cogain-allow:\s*(.+)$"));
static ALLOW_IDS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^([a-z0-9-]+(?:\s*,\s*[a-z0-9-]+)*)"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackendPathViolation {
    MicroPartialService { suffix: String },
    SeparatePrintService,
}

pub(crate) fn classify_new_service_path(rel_path: &str) -> Option<BackendPathViolation> {
    let path = normalize_path(rel_path);
    if !is_relevant_path(&path) {
        return None;
    }
    let name = basename(&path);

    if path.contains("/Implement/") {
        if let Some(suffix) = name
            .strip_suffix(".cs")
            .and_then(|stem| stem.rsplit_once("Service."))
            .and_then(|(prefix, suffix)| (!prefix.is_empty() && !suffix.is_empty()).then_some(suffix))
        {
            if !ALLOWED_PARTIALS.contains(&suffix) {
                return Some(BackendPathViolation::MicroPartialService { suffix: suffix.to_owned() });
            }
        }
    }

    let in_service_layer = path.contains("/Implement/") || path.contains("/Interface/") || path.contains("/Interfaces/");
    let is_separate_print_service = name
        .strip_suffix("PrintService.cs")
        .map(|prefix| prefix.strip_prefix('I').unwrap_or(prefix))
        .is_some_and(|entity_prefix| !entity_prefix.is_empty());
    if in_service_layer && is_separate_print_service {
        return Some(BackendPathViolation::SeparatePrintService);
    }

    None
}

#[derive(Debug)]
struct Finding {
    file: String,
    rule: &'static str,
    lines: Vec<usize>,
    details: Vec<String>,
}

#[derive(Debug, Default)]
struct Report {
    errors: Vec<Finding>,
    warnings: Vec<Finding>,
}

struct AddedLine<'a> {
    number: usize,
    text: &'a str,
}

struct ParsedLine<'a> {
    number: usize,
    text: &'a str,
    code: String,
    comment: &'a str,
}

/// Dòng ngữ cảnh: ưu tiên nội dung tệp theo snapshot, thiếu thì dùng dòng thêm trong diff.
struct Context<'a> {
    added: HashMap<usize, &'a str>,
    file: Option<Vec<&'a str>>,
}

impl<'a> Context<'a> {
    fn line(&self, number: usize) -> Option<&'a str> {
        if let Some(file) = &self.file {
            if number >= 1 && number <= file.len() {
                return Some(file[number - 1]);
            }
        }
        self.added.get(&number).copied()
    }

    fn max_line(&self, from: usize, span: usize) -> usize {
        self.file.as_ref().map_or(from + span, |file| file.len().min(from + span))
    }
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while normalized.starts_with("./") {
        normalized.drain(..2);
    }
    let mut result = String::with_capacity(normalized.len());
    let mut previous_slash = false;
    for character in normalized.chars() {
        if character != '/' || !previous_slash {
            result.push(character);
        }
        previous_slash = character == '/';
    }
    result
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_added_or_renamed(status: &str) -> bool {
    status == "A" || status.starts_with('R')
}

fn is_modified_or_added_or_renamed(status: &str) -> bool {
    status == "A" || status == "M" || status.starts_with('R')
}

fn is_relevant_path(path: &str) -> bool {
    path.starts_with(SERVICES_PREFIX) && path.ends_with(".cs")
}

fn is_auto_filtered_action(name: Option<&str>) -> bool {
    name.is_some_and(|name| {
        AUTO_FILTERED_ACTIONS.contains(&name) || name.get(..6).is_some_and(|head| head.eq_ignore_ascii_case("Import"))
    })
}

fn pad(code: &mut String, count: usize) {
    code.extend(std::iter::repeat(' ').take(count));
}

/// Thay chuỗi, ký tự và comment C# bằng khoảng trắng (giữ độ dài theo ký tự); trả thêm phần comment `//` cuối dòng.
fn strip_csharp_line<'a>(raw: &'a str, in_block_comment: &mut bool) -> (String, &'a str) {
    let chars: Vec<(usize, char)> = raw.char_indices().collect();
    let at = |index: usize| chars.get(index).map(|&(_, ch)| ch);
    let mut code = String::with_capacity(raw.len());
    let mut comment = "";
    let mut block = *in_block_comment;
    // (verbatim, interpolated) của chuỗi đang mở; ngăn xếp (verbatim, độ sâu ngoặc) của biểu thức nội suy.
    let mut string: Option<(bool, bool)> = None;
    let mut interpolation: Vec<(bool, usize)> = Vec::new();
    let mut in_char = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index].1;
        let next = at(index + 1);
        let mut step = 1;
        let mut keep = false;
        if block {
            if ch == '*' && next == Some('/') {
                block = false;
                step = 2;
            }
        } else if in_char {
            if ch == '\\' && next.is_some() {
                step = 2;
            } else if ch == '\'' {
                in_char = false;
            }
        } else if let Some((verbatim, interpolated)) = string {
            if (verbatim && ch == '"' && next == Some('"')) || (!verbatim && ch == '\\' && next.is_some()) {
                step = 2;
            } else if ch == '"' {
                string = None;
            } else if interpolated && ((ch == '{' && next == Some('{')) || (ch == '}' && next == Some('}'))) {
                step = 2;
            } else if interpolated && ch == '{' {
                interpolation.push((verbatim, 1));
                string = None;
            }
        } else if ch == '/' && next == Some('*') {
            block = true;
            step = 2;
        } else if ch == '/' && next == Some('/') {
            comment = &raw[chars[index].0..];
            pad(&mut code, chars.len() - index);
            break;
        } else if at(index + 2) == Some('"') && ((ch == '$' && next == Some('@')) || (ch == '@' && next == Some('$'))) {
            string = Some((true, true));
            step = 3;
        } else if ch == '$' && next == Some('"') {
            string = Some((false, true));
            step = 2;
        } else if ch == '@' && next == Some('"') {
            string = Some((true, false));
            step = 2;
        } else if ch == '"' {
            string = Some((false, false));
        } else if ch == '\'' {
            in_char = true;
        } else if !interpolation.is_empty() && (ch == '{' || ch == '}') {
            let top = interpolation.last_mut().unwrap();
            if ch == '{' {
                top.1 += 1;
                keep = true;
            } else {
                top.1 -= 1;
                if top.1 == 0 {
                    let verbatim = top.0;
                    interpolation.pop();
                    string = Some((verbatim, true));
                } else {
                    keep = true;
                }
            }
        } else {
            keep = true;
        }
        if keep {
            code.push(ch);
        } else {
            pad(&mut code, step);
        }
        index += step;
    }
    *in_block_comment = block;
    (code, comment)
}

fn strip_fresh(raw: &str) -> (String, &str) {
    strip_csharp_line(raw, &mut false)
}

/// `// cogain-allow: rule-a, rule-b (lý do)` cho phép đúng các rule được liệt kê.
fn allows(comment: &str, rule: &str) -> bool {
    let Some(captures) = ALLOW_COMMENT.captures(comment) else {
        return false;
    };
    let head = captures[1].trim().split(['(', '[']).next().unwrap_or_default().trim();
    ALLOW_IDS.captures(head).is_some_and(|ids| ids[1].split(',').any(|id| id.trim().eq_ignore_ascii_case(rule)))
}

fn is_rule_allowed_at_line(rule: &str, item: &ParsedLine<'_>, context: &Context<'_>) -> bool {
    if allows(item.comment, rule) {
        return true;
    }
    if item.number <= 1 {
        return false;
    }
    let previous = context.added.get(&(item.number - 1)).copied().or_else(|| context.line(item.number - 1));
    let Some(previous) = previous.filter(|line| !line.is_empty()) else {
        return false;
    };
    let (code, comment) = strip_fresh(previous);
    code.trim().is_empty() && allows(comment, rule)
}

fn parse_unified_diff_by_file(diff: &str) -> Vec<(String, Vec<AddedLine<'_>>)> {
    let mut files: Vec<(String, Vec<AddedLine<'_>>)> = Vec::new();
    let mut current = None;
    let mut new_line = 0usize;
    for raw in diff.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if raw.starts_with("diff --git ") {
            current = None;
            new_line = 0;
        } else if let Some(target) = raw.strip_prefix("+++ ") {
            let target = target.trim();
            current = (target != "/dev/null").then(|| {
                let unquoted = target.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(target);
                let path = normalize_path(unquoted.strip_prefix("b/").unwrap_or(unquoted));
                files.iter().position(|(file, _)| *file == path).unwrap_or_else(|| {
                    files.push((path, Vec::new()));
                    files.len() - 1
                })
            });
        } else if raw.starts_with("--- ") {
            continue;
        } else if let Some(index) = current {
            if raw.starts_with("@@") {
                if let Some(captures) = HUNK.captures(raw) {
                    new_line = captures[1].parse().unwrap_or(0);
                }
            } else if let Some(text) = raw.strip_prefix('+') {
                files[index].1.push(AddedLine { number: new_line.max(1), text });
                if new_line > 0 {
                    new_line += 1;
                }
            }
        }
    }
    files
}

fn check_path_rules(entries: &[StagedPath], errors: &mut Vec<Finding>) {
    for entry in entries {
        if !is_added_or_renamed(&entry.status) {
            continue;
        }
        let path = normalize_path(&entry.path);
        let (rule, details) = match classify_new_service_path(&path) {
            Some(BackendPathViolation::MicroPartialService { suffix }) => ("micro-partial-service", vec![
                format!("Phát hiện micro-partial service với hậu tố không hợp lệ \".{suffix}.cs\"."),
                "Lý do: Tách nhỏ *Service.*.cs bừa bãi gây phân mảnh ngữ cảnh, khó theo dõi và dễ bỏ sót invariant giữa các luồng.".into(),
                "Cách xử lý: Gom vào <Entity>Service.cs và chia bằng #region, hoặc chỉ dùng 1 trong 5 hậu tố chuẩn (Method, Import, Export, Excel, Print).".into(),
                format!("Tham chiếu: {ADR_REF}"),
            ]),
            Some(BackendPathViolation::SeparatePrintService) => ("separate-print-service", vec![
                "Không tách interface/service in riêng lẻ (*PrintService.cs / I*PrintService.cs) chỉ cho 1 method.".into(),
                "Cách xử lý: Đặt Print*Async vào partial class <Entity>Service tại <Entity>Service.Print.cs và khai báo trên I<Entity>Service.".into(),
                format!("Tham chiếu: {ADR_REF}"),
            ]),
            None => continue,
        };
        errors.push(Finding { file: path, rule, lines: Vec::new(), details });
    }
}

fn has_field_failure_return(text: &str) -> bool {
    text.contains("return \"Trường") || FIELD_FAILURE.is_match(text)
}

fn stateless_dto_validation_warning(file: &str, name: &str, added: &[AddedLine<'_>]) -> Option<Finding> {
    if !file.contains("/Implement/") || !name.contains("Service") || name.ends_with("Validators.cs") {
        return None;
    }
    let mut lines = Vec::new();
    let mut reasons: Vec<String> = Vec::new();
    let mut note = |line: usize, reason: String| {
        lines.push(line);
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    };
    for item in added {
        for label in ["Enum.IsDefined(", "ExceedsLength("] {
            if item.text.contains(label) {
                note(item.number, label.to_owned());
            }
        }
        for label in ["Regex.IsMatch(", ".Length >"] {
            if item.text.contains(label)
                && added.iter().any(|other| item.number.abs_diff(other.number) <= 3 && has_field_failure_return(other.text))
            {
                note(item.number, format!("{label} + thông báo lỗi \"Trường...\""));
            }
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.sort_unstable();
    lines.dedup();
    Some(Finding {
        file: file.to_owned(),
        rule: "stateless-dto-validation",
        lines,
        details: vec![
            format!("Dấu hiệu phát hiện: {}", reasons.join("; ")),
            "Khuyến nghị: Đưa stateless DTO validation sang AbstractValidator<TDto> tại *Validators.cs; Service chỉ giữ normalize và stateful/DB validation.".into(),
            format!("Tham chiếu: {ADR_REF}"),
        ],
    })
}

fn is_reset_audit_method(trimmed: &str) -> bool {
    let starts_with_keyword = ["return", "await", "throw", "yield"].iter().any(|keyword| {
        trimmed.strip_prefix(keyword).is_some_and(|rest| !rest.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_'))
    });
    !starts_with_keyword && RESET_AUDIT_METHOD.is_match(trimmed)
}

fn is_inside_reset_audit_context(item: &ParsedLine<'_>, context: &Context<'_>) -> bool {
    if item.text.contains("ResetAudit") {
        return true;
    }
    let min = item.number.saturating_sub(12).max(1);
    for current in (min..item.number).rev() {
        let Some(text) = context.line(current) else { break };
        let (code, _) = strip_fresh(text);
        if code.contains('}') {
            break;
        }
        if is_reset_audit_method(code.trim()) {
            return true;
        }
    }
    false
}

fn is_safe_read_only_ignore_query_filters(item: &ParsedLine<'_>, context: &Context<'_>) -> bool {
    let Some(found) = IGNORE_QUERY_FILTERS.find(&item.code) else {
        return true;
    };
    let mut before = Vec::new();
    for current in (item.number.saturating_sub(10).max(1)..item.number).rev() {
        let Some(text) = context.line(current) else { break };
        let (code, _) = strip_fresh(text);
        let trimmed = code.trim();
        if trimmed == "{" || trimmed == "}" {
            break;
        }
        if let Some(semi) = code.rfind(';') {
            let tail = &code[semi + 1..];
            if !tail.trim().is_empty() {
                before.push(tail.to_owned());
            }
            break;
        }
        before.push(code);
    }
    before.reverse();

    let after_on_line = &item.code[found.start()..];
    let mut after = Vec::new();
    if let Some(semi) = after_on_line.find(';') {
        after.push(after_on_line[..semi].to_owned());
    } else {
        after.push(after_on_line.to_owned());
        for current in item.number + 1..=context.max_line(item.number, 10) {
            let Some(text) = context.line(current) else { break };
            let (code, _) = strip_fresh(text);
            let trimmed = code.trim();
            if trimmed == "{" || trimmed == "}" {
                break;
            }
            if let Some(semi) = code.find(';') {
                after.push(code[..semi].to_owned());
                break;
            }
            after.push(code);
        }
    }

    let statement = before.iter().map(String::as_str).chain([item.code.as_str()]).chain(after[1..].iter().map(String::as_str))
        .collect::<Vec<_>>().join("\n");
    AS_NO_TRACKING.is_match(&statement) || READ_PROJECTION.is_match(&after.join("\n"))
}

fn enclosing_class_attributes(action_line: usize, context: &Context<'_>) -> (String, bool) {
    let mut class_line = None;
    let mut fallback = None;
    for current in (1..action_line).rev() {
        let Some(text) = context.line(current) else {
            if context.file.is_some() {
                break;
            }
            continue;
        };
        let (code, _) = strip_fresh(text);
        if CONTROLLER_CLASS.is_match(&code) {
            class_line = Some(current);
            break;
        }
        if fallback.is_none() && ANY_CLASS.is_match(&code) {
            fallback = Some(current);
        }
    }
    let Some(target) = class_line.or(fallback).filter(|&line| line > 1) else {
        return (String::new(), false);
    };

    let mut attributes = Vec::new();
    let mut allowed = false;
    for current in (target.saturating_sub(15).max(1)..target).rev() {
        let Some(text) = context.line(current) else { break };
        let (code, comment) = strip_fresh(text);
        allowed |= allows(comment, RULE_AUTH);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("namespace ") || trimmed.starts_with("using ") || trimmed.contains([';', '{', '}']) {
            break;
        }
        attributes.push(code);
    }
    attributes.reverse();
    (attributes.join("\n"), allowed)
}

fn bracket_depth(code: &str, mut depth: usize) -> usize {
    for ch in code.chars() {
        match ch {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

fn controller_mutation_auth_warnings(file: &str, parsed: &[ParsedLine<'_>], context: &Context<'_>, warnings: &mut Vec<Finding>) {
    let mut reported = HashSet::new();
    for item in parsed {
        if !HTTP_MUTATION.is_match(&item.code) || is_rule_allowed_at_line(RULE_AUTH, item, context) {
            continue;
        }
        let mut attributes = Vec::new();
        let mut allowed = false;

        // Kiểm tra tối đa 5 dòng ngữ cảnh ngay trên trong tệp thực tế để tránh báo sai khi attribute nằm ở hunk khác.
        for current in (item.number.saturating_sub(5).max(1)..item.number).rev() {
            let Some(text) = context.line(current) else { break };
            let (code, comment) = strip_fresh(text);
            allowed |= allows(comment, RULE_AUTH);
            let trimmed = code.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains([';', '{', '}']) || ANY_CLASS.is_match(trimmed) {
                break;
            }
            attributes.push(code);
        }
        attributes.reverse();
        attributes.push(item.code.clone());

        // Method có thể nằm cùng dòng sau `[HttpPost(...)]` hoặc bên dưới các attribute khác.
        let mut method_name = None;
        let mut method_line = item.number;
        let inline = item.code.rfind(']').map_or("", |index| item.code[index + 1..].trim());
        if !inline.is_empty() {
            method_name = METHOD_NAME.captures(inline).map(|captures| captures[1].to_owned());
        }
        if method_name.is_none() {
            let mut depth = bracket_depth(&item.code, 0);
            let mut header: Vec<String> = Vec::new();
            for current in item.number + 1..=context.max_line(item.number, 14) {
                let Some(text) = context.line(current) else { break };
                let (code, comment) = strip_fresh(text);
                allowed |= allows(comment, RULE_AUTH);
                let trimmed = code.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if header.is_empty() && (depth > 0 || trimmed.starts_with('[')) {
                    depth = bracket_depth(&code, depth);
                    attributes.push(code);
                    continue;
                }
                if header.is_empty() {
                    method_line = current;
                }
                header.push(trimmed.to_owned());
                if let Some(captures) = METHOD_NAME.captures(&header.join(" ")) {
                    method_name = Some(captures[1].to_owned());
                    break;
                }
                if header.len() >= 3 || trimmed.contains(['{', ';']) {
                    break;
                }
            }
        }

        if allowed || is_auto_filtered_action(method_name.as_deref()) || AUTH_EXEMPT.is_match(&attributes.join("\n")) {
            continue;
        }
        let (class_attributes, class_allowed) = enclosing_class_attributes(item.number, context);
        if class_allowed || AUTH_EXEMPT.is_match(&class_attributes) {
            continue;
        }
        let key = method_name.as_ref().map_or_else(|| format!("line:{}", item.number), |name| format!("{method_line}:{name}"));
        if !reported.insert(key) {
            continue;
        }
        let label = method_name.map_or_else(|| "action mutation tùy chỉnh".to_owned(), |name| format!("action \"{name}\""));
        warnings.push(Finding {
            file: file.to_owned(),
            rule: RULE_AUTH,
            lines: vec![item.number],
            details: vec![
                format!("Phát hiện {label} với HTTP mutation không thuộc nhóm auto-filter của EntityPermissionActionFilter (Create, Update, Delete, DeleteByIds, Import*) và chưa thấy attribute phân quyền tường minh."),
                "Cách xử lý: Gắn [HasPermission(...)], [Authorize(Policy = ...)], [AllowAnonymous] hoặc [SkipPermissionCheck] trên action/controller; nếu đã kiểm quyền ở lớp khác, thêm `// cogain-allow: auth-custom-mutation-must-authorize (<lý do>)`.".into(),
            ],
        });
    }
}

fn analyze(entries: &[StagedPath], diff: &str, read: &ReadFile<'_>) -> Result<Report, String> {
    let mut report = Report::default();
    check_path_rules(entries, &mut report.errors);
    let statuses: HashMap<String, &str> =
        entries.iter().map(|entry| (normalize_path(&entry.path), entry.status.as_str())).collect();

    for (file, added) in parse_unified_diff_by_file(diff) {
        if !is_relevant_path(&file) || added.is_empty() {
            continue;
        }
        if statuses.get(&file).is_some_and(|status| !is_modified_or_added_or_renamed(status)) {
            continue;
        }
        let name = basename(&file);
        let is_service = name.contains("Service");
        let is_import = IMPORT_PARTIAL.is_match(name);
        let is_seeder = name.ends_with("Seeder.cs");
        let content = read(&file)?;
        let context = Context {
            added: added.iter().map(|item| (item.number, item.text)).collect(),
            file: content.as_deref().map(|text| text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()),
        };

        let mut in_block = false;
        let mut previous = None;
        let parsed: Vec<ParsedLine<'_>> = added.iter().map(|item| {
            if previous.is_some_and(|line: usize| item.number != line + 1) {
                in_block = false;
            }
            previous = Some(item.number);
            let (code, comment) = strip_csharp_line(item.text, &mut in_block);
            ParsedLine { number: item.number, text: item.text, code, comment }
        }).collect();

        report.warnings.extend(stateless_dto_validation_warning(&file, name, &added));

        let mut error = |item: &ParsedLine<'_>, rule: &'static str, details: Vec<String>| {
            report.errors.push(Finding { file: file.clone(), rule, lines: vec![item.number], details });
        };
        for item in &parsed {
            let text = item.text.trim();
            if UTC_DATE.is_match(&item.code) && !is_rule_allowed_at_line("no-utc-date-in-services", item, &context) {
                error(item, "no-utc-date-in-services", vec![
                    format!("Cấm dùng \".UtcDateTime.Date\" hoặc \".UtcDateTime.ToString(\" trong Services (dễ lệch ngày giờ Việt Nam UTC+7): {text}"),
                    "Cách xử lý: Dùng DateTimeExtensions.ToVietnamDate() / ToVietnamTime(). Nếu bắt buộc xử lý mốc UTC thuần, thêm `// cogain-allow: no-utc-date-in-services (<lý do>)`.".into(),
                ]);
            }
            if !is_seeder
                && DELETED_DATE.is_match(&item.code)
                && !is_rule_allowed_at_line("no-deleted-date-resurrection", item, &context)
                && !is_inside_reset_audit_context(item, &context)
            {
                error(item, "no-deleted-date-resurrection", vec![
                    format!("Cấm gán trực tiếp \".DeletedDate = null\" để khôi phục bản ghi đã xóa mềm: {text}"),
                    "Cách xử lý: Gọi phương thức tường minh RestoreSoftDeleted(reason) trên entity (hoặc thêm `// cogain-allow: no-deleted-date-resurrection (<lý do>)` nếu là trường hợp đặc thù).".into(),
                ]);
            }
            if is_service
                && IGNORE_QUERY_FILTERS.is_match(&item.code)
                && !is_rule_allowed_at_line("no-ignore-query-filters-in-write", item, &context)
                && (is_import || !is_safe_read_only_ignore_query_filters(item, &context))
            {
                let first = if is_import {
                    format!("Cấm dùng \".IgnoreQueryFilters()\" trong tệp Import (*Service.Import.cs): {text}")
                } else {
                    format!("Cấm dùng \".IgnoreQueryFilters()\" trong truy vấn ghi/tracked không kèm \".AsNoTracking()\" hoặc projection đọc (.Select/.AnyAsync/.CountAsync/.MaxAsync): {text}")
                };
                error(item, "no-ignore-query-filters-in-write", vec![
                    first,
                    "Cách xử lý: Bỏ .IgnoreQueryFilters() trên luồng ghi/import; với truy vấn đọc, bổ sung .AsNoTracking() hoặc projection đọc (.Select/.AnyAsync/.CountAsync/.MaxAsync), hoặc thêm `// cogain-allow: no-ignore-query-filters-in-write (<lý do>)`.".into(),
                ]);
            }
            if is_service
                && !is_import
                && CLIENT_SNAPSHOT.is_match(&item.code)
                && !is_rule_allowed_at_line("no-client-snapshot-assignment", item, &context)
            {
                error(item, "no-client-snapshot-assignment", vec![
                    format!("Cấm gán trực tiếp *CodeSnapshot/*NameSnapshot từ DTO client gửi lên: {text}"),
                    "Cách xử lý: Khai báo [SnapshotReference] trên entity và kích hoạt UseSnapshots() để hệ thống tự điền snapshot chuẩn từ nguồn dữ liệu gốc (hoặc thêm `// cogain-allow: no-client-snapshot-assignment (<lý do>)`).".into(),
                ]);
            }
        }

        if name.contains("Controller") {
            controller_mutation_auth_warnings(&file, &parsed, &context, &mut report.warnings);
        }
    }
    Ok(report)
}

fn print(report: &Report, range: DiffRange<'_>) {
    if !report.warnings.is_empty() {
        eprintln!("{PREFIX} CẢNH BÁO (không chặn commit): phát hiện {} cảnh báo quy ước backend.\n", report.warnings.len());
        for warning in &report.warnings {
            let lines = warning.lines.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
            let suffix = if lines.is_empty() { String::new() } else { format!(" (dòng {lines})") };
            eprintln!("[WARN] [{}] {}{suffix}", warning.rule, warning.file);
            for detail in &warning.details {
                eprintln!("  - {detail}");
            }
            eprintln!();
        }
    }
    if !report.errors.is_empty() {
        match range {
            DiffRange::Staged => eprintln!("{PREFIX} Chặn commit: phát hiện {} lỗi quy ước backend.\n", report.errors.len()),
            DiffRange::Base(base) => eprintln!("{PREFIX} Phát hiện {} lỗi quy ước backend mới so với {base}.\n", report.errors.len()),
        }
        for error in &report.errors {
            match error.lines.first() {
                Some(line) => eprintln!("[ERROR] [{}] {}:{line}", error.rule, error.file),
                None => eprintln!("[ERROR] [{}] {}", error.rule, error.file),
            }
            for detail in &error.details {
                eprintln!("  - {detail}");
            }
            eprintln!();
        }
    }
}

/// `entries`: danh sách tệp đổi trong cùng phạm vi diff (dùng cho luật đường dẫn và lọc trạng thái).
pub(crate) fn check(root: &Path, range: DiffRange<'_>, entries: &[StagedPath], read: &ReadFile<'_>) -> Result<bool, String> {
    if std::env::var("SKIP_BACKEND_CONVENTION_CHECK").as_deref() == Ok("1") {
        eprintln!("{PREFIX} Bỏ qua kiểm tra (SKIP_BACKEND_CONVENTION_CHECK=1).");
        return Ok(true);
    }
    if !entries.iter().any(|entry| entry.status != "D" && is_relevant_path(&normalize_path(&entry.path))) {
        return Ok(true);
    }
    let range_arg = match range {
        DiffRange::Staged => "--cached".to_owned(),
        DiffRange::Base(base) => format!("{base}...HEAD"),
    };
    let diff = local_commit::git(root, &[
        "-c", "core.quotepath=false", "diff", "-U0", "--no-color", "--no-ext-diff", "--no-textconv",
        "--src-prefix=a/", "--dst-prefix=b/", "--diff-filter=ACMR", &range_arg, "--", SERVICES_PREFIX,
    ])?;
    let report = analyze(entries, &diff, read)?;
    print(&report, range);
    Ok(report.errors.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(status: &str, path: &str) -> StagedPath {
        StagedPath { status: status.into(), path: path.into() }
    }

    fn diff_for(path: &str, start: usize, lines: &[&str]) -> String {
        let mut diff = format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +{start},{} @@\n", lines.len());
        for line in lines {
            diff.push('+');
            diff.push_str(line);
            diff.push('\n');
        }
        diff
    }

    fn rules(path: &str, lines: &[&str], file: Option<&str>) -> (Vec<&'static str>, Vec<&'static str>) {
        let diff = diff_for(path, 1, lines);
        let content = file.map(Rc::<str>::from);
        let read = move |_: &str| Ok(content.clone());
        let report = analyze(&[entry("M", path)], &diff, &read).unwrap();
        (report.errors.iter().map(|f| f.rule).collect(), report.warnings.iter().map(|f| f.rule).collect())
    }

    const SERVICE: &str = "backend/src/Services/HR/HR.Services/Implement/DemoService.cs";
    const IMPORT: &str = "backend/src/Services/HR/HR.Services/Implement/DemoService.Import.cs";
    const CONTROLLER: &str = "backend/src/Services/HR/HR.API/Controllers/DemoController.cs";

    #[test]
    fn classify_new_service_path_matches_adr_0006_matrix() {
        for suffix in ALLOWED_PARTIALS {
            let p = format!("backend/src/Services/HR/HR.Services/Implement/DemoService.{suffix}.cs");
            assert_eq!(classify_new_service_path(&p), None, "allowed suffix {suffix}");
        }
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoService.PublicSubmit.cs"),
            Some(BackendPathViolation::MicroPartialService { suffix: "PublicSubmit".to_owned() })
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoService.Import.Parsing.cs"),
            Some(BackendPathViolation::MicroPartialService { suffix: "Import.Parsing".to_owned() })
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/FooService.BarService.Extra.cs"),
            Some(BackendPathViolation::MicroPartialService { suffix: "Extra".to_owned() })
        );
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/FooService.BarService.Method.cs"), None);
        assert_eq!(classify_new_service_path("backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.cs"), None);
        assert_eq!(classify_new_service_path("backend/src/Services/MasterData/MasterData.API/GrpcServices/MasterDataInfoGrpcService.Employee.cs"), None);
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/DemoPrintService.cs"),
            Some(BackendPathViolation::SeparatePrintService)
        );
        assert_eq!(
            classify_new_service_path("backend/src/Services/HR/HR.Services/Interfaces/IDemoPrintService.cs"),
            Some(BackendPathViolation::SeparatePrintService)
        );
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Implement/PrintService.cs"), None);
        assert_eq!(classify_new_service_path("backend/src/Services/HR/HR.Services/Interfaces/IPrintService.cs"), None);
    }

    #[test]
    fn strip_csharp_line_hides_strings_comments_and_keeps_interpolation_code() {
        let (code, comment) = strip_fresh(r#"var a = $"x {b.UtcDateTime.Date} \"y\""; // cogain-allow: r1"#);
        assert!(code.contains("b.UtcDateTime.Date"));
        assert!(!code.contains('y'));
        assert_eq!(comment, "// cogain-allow: r1");
        let (code, _) = strip_fresh(r#"var s = @"a "".DeletedDate = null"" b";"#);
        assert!(!code.contains("DeletedDate"));
        let mut block = false;
        strip_csharp_line("x = 1; /* .IgnoreQueryFilters(", &mut block);
        assert!(block);
        let (code, _) = strip_csharp_line(".IgnoreQueryFilters() */ y();", &mut block);
        assert!(!code.contains("IgnoreQueryFilters") && code.contains("y()") && !block);
    }

    #[test]
    fn diff_rules_report_errors_and_respect_allow_comments() {
        assert_eq!(rules(SERVICE, &["var d = now.UtcDateTime.Date;"], None).0, ["no-utc-date-in-services"]);
        assert!(rules(SERVICE, &["var d = now.UtcDateTime.Date; // cogain-allow: no-utc-date-in-services (mốc UTC)"], None).0.is_empty());
        assert!(rules(SERVICE, &["// cogain-allow: no-utc-date-in-services", "var d = now.UtcDateTime.Date;"], None).0.is_empty());
        assert!(rules(SERVICE, &["var d = \".UtcDateTime.Date\";"], None).0.is_empty());

        assert_eq!(rules(SERVICE, &["entity.DeletedDate = null;"], None).0, ["no-deleted-date-resurrection"]);
        assert_eq!(rules(SERVICE, &["entity.DeletedDate = (DateTime?)null;"], None).0, ["no-deleted-date-resurrection"]);
        assert!(rules(SERVICE, &["if (entity.DeletedDate == null) {}"], None).0.is_empty());
        assert!(rules(SERVICE, &["private static void ResetAudit(Entity e)", "{", "    e.DeletedDate = null;"], None).0.is_empty());
        assert_eq!(rules(SERVICE, &["return ResetAudit(e)", "    e.DeletedDate = null;"], None).0, ["no-deleted-date-resurrection"]);
        assert!(rules("backend/src/Services/HR/HR.Infrastructure/DemoSeeder.cs", &["e.DeletedDate = null;"], None).0.is_empty());

        assert_eq!(rules(SERVICE, &["var e = await _db.Items.IgnoreQueryFilters().FirstAsync(x => x.Id == id);"], None).0, ["no-ignore-query-filters-in-write"]);
        assert!(rules(SERVICE, &["var e = await _db.Items.AsNoTracking().IgnoreQueryFilters().FirstAsync();"], None).0.is_empty());
        assert!(rules(SERVICE, &["var ok = await _db.Items", "    .IgnoreQueryFilters()", "    .AnyAsync(x => x.Code == code);"], None).0.is_empty());
        assert_eq!(rules(IMPORT, &["var ok = await _db.Items.AsNoTracking().IgnoreQueryFilters().AnyAsync();"], None).0, ["no-ignore-query-filters-in-write"]);

        assert_eq!(rules(SERVICE, &["entity.EmployeeNameSnapshot = dto.EmployeeNameSnapshot;"], None).0, ["no-client-snapshot-assignment"]);
        assert_eq!(rules(SERVICE, &["entity.EmployeeNameSnapshot ??= dto.Info?.EmployeeNameSnapshot;"], None).0, ["no-client-snapshot-assignment"]);
        assert!(rules(SERVICE, &["if (entity.EmployeeNameSnapshot == dto.EmployeeNameSnapshot) {}"], None).0.is_empty());
        assert!(rules(IMPORT, &["entity.EmployeeNameSnapshot = dto.EmployeeNameSnapshot;"], None).0.is_empty());
    }

    #[test]
    fn stateless_dto_validation_is_warning_only() {
        let (errors, warnings) = rules(SERVICE, &["if (!Enum.IsDefined(dto.Type)) return \"Trường loại không hợp lệ\";"], None);
        assert!(errors.is_empty());
        assert_eq!(warnings, ["stateless-dto-validation"]);
    }

    #[test]
    fn controller_custom_mutation_requires_authorization_attribute() {
        let action = ["    [HttpPost(\"approve\")]", "    public async Task<IActionResult> Approve(Guid id)"];
        let file = |attrs: &str, class_attrs: &str| {
            format!("namespace X;\n{class_attrs}\npublic class DemoController : ControllerBase\n{{\n{attrs}\n{}\n{}\n}}\n", action[0], action[1])
        };
        let run = |content: String| {
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.iter().position(|line| line.contains("HttpPost")).unwrap() + 1;
            let diff = diff_for(CONTROLLER, start, &action);
            let content: Rc<str> = content.as_str().into();
            let read = move |_: &str| Ok(Some(content.clone()));
            analyze(&[entry("M", CONTROLLER)], &diff, &read).unwrap().warnings.into_iter().map(|f| f.rule).collect::<Vec<_>>()
        };
        assert_eq!(run(file("", "[ApiController]")), [RULE_AUTH]);
        assert!(run(file("    [HasPermission(\"Demo\", \"Approve\")]", "[ApiController]")).is_empty());
        assert!(run(file("", "[Authorize(Policy = \"Admin\")]")).is_empty());
        assert!(run(file("    // cogain-allow: auth-custom-mutation-must-authorize (kiểm quyền trong service)", "")).is_empty());

        let create = ["    [HttpPost]", "    public async Task<IActionResult> Create(Dto dto)"];
        let content: Rc<str> = format!("public class DemoController\n{{\n{}\n{}\n}}\n", create[0], create[1]).into();
        let read = move |_: &str| Ok(Some(content.clone()));
        let report = analyze(&[entry("M", CONTROLLER)], &diff_for(CONTROLLER, 3, &create), &read).unwrap();
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn deleted_files_and_unrelated_paths_are_ignored() {
        assert!(rules("backend/src/BuildingBlocks/X/DemoService.cs", &["e.DeletedDate = null;"], None).0.is_empty());
        let diff = diff_for(SERVICE, 1, &["e.DeletedDate = null;"]);
        let read = |_: &str| Ok(None);
        assert!(analyze(&[entry("C100", SERVICE)], &diff, &read).unwrap().errors.is_empty());
    }
}

//! Bản Rust cục bộ của `frontend/scripts/check-staged-additions.mjs`: chặn nợ kỹ thuật mới trong dòng được thêm.
//! Script `.mjs` vẫn là nguồn của team (chạy qua lint-staged); module này phục vụ hook `local-pre-commit` và `check-conventions`.
use crate::local_commit::{self, DiffRange};
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

const PREFIX: &str = "[check-staged-additions]";
const APPS: [&str; 7] = ["bizdoc", "crm", "erp", "helpdesk", "hrm", "interactive", "workflow"];
const PATHSPECS: [&str; 4] = [
    ":(glob)frontend/**/*.ts",
    ":(glob)frontend/**/*.tsx",
    ":(glob)frontend/**/*.mts",
    ":(glob)frontend/**/*.cts",
];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("regex hợp lệ")
}

static ANY_TYPE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?::\s*any\b|\bas\s+any\b|<\s*any\s*>|\bany\s*\[\s*\]|\bArray\s*<\s*any\s*>|\bRecord\s*<[^>\n]*,\s*any\s*>)")
});
static UNKNOWN_CAST: LazyLock<Regex> = LazyLock::new(|| re(r"\bas\s+unknown\s+as\b"));
static TAB_FILE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|/)[^/]*-tabs?\.tsx$"));
static EMPTY_ARRAY_LENGTH: LazyLock<Regex> = LazyLock::new(|| re(r"\bfields\s*\.\s*length\s*(?:===?|<=)\s*0\b"));
static DISABLED_SINGLE_LINE: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bdisabled\s*=\s*\{[^}]*\bfields\s*\.\s*length\s*(?:===?|<=)\s*0\b"));
static DISABLED_START: LazyLock<Regex> = LazyLock::new(|| re(r"\bdisabled\s*=\s*\{"));
static UTC_DATE_SLICE: LazyLock<Regex> = LazyLock::new(|| re(r"\.\s*toISOString\s*\(\s*\)\s*\.\s*(?:split|slice)\s*\("));
static ALLOW: LazyLock<Regex> = LazyLock::new(|| re(r"cogain-allow:\s*\S"));
static IMPORT_PATH: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?:from\s*|import\s*(?:\(\s*)?|require\s*\(\s*)['"]([^'"]+)['"]"#));
static HUNK_START: LazyLock<Regex> = LazyLock::new(|| re(r"\+(\d+)"));

const REASON_UNKNOWN_CAST: &str = "Tránh ép kiểu `as unknown as`; hãy dùng kiểu dữ liệu chính xác.";
const REASON_ANY: &str = "Tránh dùng `any`; hãy khai báo kiểu cụ thể hoặc dùng `unknown`.";
const REASON_ROUTE_INTERNAL: &str = "Không import `_components`/`-components`/`_hooks`/`-hooks` từ route khác.";
const REASON_TAB_EMPTY_ARRAY: &str = "[fe-tab-save-empty-array-lock] Không khóa nút bằng `fields.length === 0` trong `*-tab.tsx` (xóa dòng cuối sẽ không lưu được); hãy dùng `!isDirty`.";
const REASON_UTC_SLICE: &str = "[fe-utc-date-slice-in-vn-tz] Không dùng `.toISOString().split()/.slice()` để lấy ngày theo giờ VN (+07:00); hãy dùng `toVietnamDateKey()` từ `@shared/lib/date-utils` (hoặc thêm `// cogain-allow: utc-date-slice`).";

/// Tệp staged có thể bị luật này kiểm tra (dùng để bỏ qua lệnh `git diff` khi không có tệp frontend).
pub(crate) fn is_candidate(path: &str) -> bool {
    path.starts_with("frontend/") && [".ts", ".tsx", ".mts", ".cts"].iter().any(|ext| path.ends_with(ext))
}

#[derive(Default)]
struct ParserState {
    quote: Option<char>,
    block_comment: bool,
    template_braces: Vec<usize>,
    disabled_depth: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct Violation<'a> {
    file: &'a str,
    line: usize,
    reason: &'static str,
    code: String,
}

/// Thay chuỗi và comment TS bằng khoảng trắng; giữ phần code trong `${...}` của template literal.
fn without_strings_and_comments(line: &str, state: &mut ParserState) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut output = String::with_capacity(line.len());
    let mut quote = state.quote;
    let mut block = state.block_comment;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        let next = chars.get(index + 1).copied();
        let mut step = 1;
        let mut keep = false;
        if block {
            if ch == '*' && next == Some('/') {
                block = false;
                step = 2;
            }
        } else if quote == Some('`') {
            if ch == '\\' {
                step = 2;
            } else if ch == '$' && next == Some('{') {
                state.template_braces.push(1);
                quote = None;
                step = 2;
            } else if ch == '`' {
                quote = None;
            }
        } else if let Some(open) = quote {
            if ch == '\\' {
                step = 2;
            } else if ch == open {
                quote = None;
            }
        } else if ch == '/' && next == Some('*') {
            block = true;
            step = 2;
        } else if ch == '/' && next == Some('/') {
            output.extend(std::iter::repeat(' ').take(chars.len() - index));
            break;
        } else if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
        } else if let (Some(depth), '{' | '}') = (state.template_braces.last_mut(), ch) {
            if ch == '{' {
                *depth += 1;
                keep = true;
            } else {
                *depth -= 1;
                if *depth == 0 {
                    state.template_braces.pop();
                    quote = Some('`');
                } else {
                    keep = true;
                }
            }
        } else {
            keep = true;
        }
        if keep {
            output.push(ch);
        } else {
            output.extend(std::iter::repeat(' ').take(step));
        }
        index += step;
    }
    state.quote = quote.filter(|&open| open != '`');
    state.block_comment = block;
    output
}

/// Chuẩn hóa đường dẫn tương đối theo gốc repo; `..` vượt gốc được giữ lại để biết đích nằm ngoài repo.
fn resolve_segments<'a>(base: &'a str, relative: &'a str) -> Vec<&'a str> {
    let mut segments: Vec<&str> = Vec::new();
    for segment in base.split('/').chain(relative.split('/')) {
        match segment {
            "" | "." => {}
            ".." if segments.last().is_some_and(|last| *last != "..") => {
                segments.pop();
            }
            _ => segments.push(segment),
        }
    }
    segments
}

fn is_route_internal_import(raw: &str, file: &str) -> bool {
    let Some(captures) = IMPORT_PATH.captures(raw) else {
        return false;
    };
    let import = captures.get(1).unwrap().as_str();
    let Some(app) = file.strip_prefix("frontend/").and_then(|rest| rest.split('/').next()) else {
        return false;
    };
    if !APPS.contains(&app) {
        return false;
    }
    let app_source = format!("frontend/{app}/src");
    let target = if let Some(rest) = import.strip_prefix("@/") {
        resolve_segments(&app_source, rest)
    } else if import.starts_with("./") || import.starts_with("../") {
        resolve_segments(file.rsplit_once('/').map_or("", |(dir, _)| dir), import)
    } else {
        return false;
    };
    let Some(internal) = target.iter().position(|part| matches!(*part, "_components" | "-components" | "_hooks" | "-hooks")) else {
        return false;
    };
    !resolve_segments(file, "").starts_with(&target[..internal])
}

fn track_disabled_prop(clean: &str, state: &mut ParserState) -> bool {
    if DISABLED_SINGLE_LINE.is_match(clean) {
        state.disabled_depth = 0;
        return true;
    }
    let mut matched = false;
    let mut start = 0;
    if state.disabled_depth == 0 {
        let Some(found) = DISABLED_START.find(clean) else {
            return false;
        };
        start = found.end();
        state.disabled_depth = 1;
        matched = EMPTY_ARRAY_LENGTH.is_match(&clean[start..]);
    } else if EMPTY_ARRAY_LENGTH.is_match(clean) {
        matched = true;
    }
    for ch in clean[start..].chars() {
        if state.disabled_depth == 0 {
            break;
        }
        match ch {
            '{' => state.disabled_depth += 1,
            '}' => state.disabled_depth -= 1,
            _ => {}
        }
    }
    matched
}

fn analyze(diff: &str) -> Vec<Violation<'_>> {
    let mut violations = Vec::new();
    let mut file = "";
    let mut new_line = 0usize;
    let mut state = ParserState::default();
    for line in diff.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(path) = line.strip_prefix("+++ b/") {
            file = path;
            state = ParserState::default();
        } else if line.starts_with("@@") {
            new_line = HUNK_START.captures(line).and_then(|captures| captures[1].parse().ok()).unwrap_or(0);
            state = ParserState::default();
        } else if let Some(added) = line.strip_prefix('+') {
            let number = new_line;
            new_line += 1;
            let clean = without_strings_and_comments(added, &mut state);
            if ALLOW.is_match(added) {
                continue;
            }
            let mut report = |reason| {
                let code = added.trim();
                let code = if code.chars().count() > 120 {
                    format!("{}...", code.chars().take(117).collect::<String>())
                } else {
                    code.to_owned()
                };
                violations.push(Violation { file, line: number, reason, code });
            };
            if UNKNOWN_CAST.is_match(&clean) {
                report(REASON_UNKNOWN_CAST);
            }
            if ANY_TYPE.is_match(&clean) {
                report(REASON_ANY);
            }
            if is_route_internal_import(added, file) {
                report(REASON_ROUTE_INTERNAL);
            }
            if TAB_FILE.is_match(file) && track_disabled_prop(&clean, &mut state) {
                report(REASON_TAB_EMPTY_ARRAY);
            }
            if UTC_DATE_SLICE.is_match(&clean) {
                report(REASON_UTC_SLICE);
            }
        }
    }
    let mut seen = HashSet::new();
    violations.retain(|violation| seen.insert((violation.file, violation.line, violation.reason)));
    violations.sort_by(|left, right| left.file.cmp(right.file).then(left.line.cmp(&right.line)));
    violations
}

pub(crate) fn check(root: &Path, range: DiffRange<'_>) -> Result<bool, String> {
    let mut args = vec![
        "-c", "core.quotepath=false", "diff", "-U0", "--no-color", "--no-ext-diff", "--no-textconv",
        "--src-prefix=a/", "--dst-prefix=b/", "--diff-filter=AM",
    ];
    let merge_base;
    match range {
        DiffRange::Staged => args.push("--cached"),
        DiffRange::Base(base) => {
            merge_base = local_commit::git(root, &["merge-base", base, "HEAD"])
                .ok()
                .map(|sha| sha.trim().to_owned())
                .filter(|sha| !sha.is_empty());
            args.push(merge_base.as_deref().unwrap_or(base));
        }
    }
    args.push("--");
    args.extend(PATHSPECS);
    let diff = local_commit::git(root, &args)?;
    let violations = analyze(&diff);
    if violations.is_empty() {
        return Ok(true);
    }

    let groups = violations.chunk_by(|left, right| left.file == right.file).collect::<Vec<_>>();
    // Cùng định dạng với script `.mjs` để kết quả cục bộ và của team đọc giống nhau.
    let header = match range {
        DiffRange::Staged => "Chặn commit".to_owned(),
        DiffRange::Base(base) => format!("Phát hiện lỗi mới so với {base}"),
    };
    eprintln!("{PREFIX} {header}: {} lỗi trong {} file.\n", violations.len(), groups.len());
    for group in groups {
        eprintln!("{} ({} lỗi)", group[0].file, group.len());
        for violation in group {
            eprintln!("  {}:{}  {}", violation.file, violation.line, violation.reason);
            if !violation.code.is_empty() {
                eprintln!("      > {}", violation.code);
            }
        }
        eprintln!();
    }
    eprintln!("Cách xử lý: sửa các dòng trên rồi `git add` lại. Nếu bắt buộc phải giữ, thêm `// cogain-allow: <lý do>` ở cuối chính dòng đó.");
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff(file: &str, start: usize, lines: &[&str]) -> String {
        let mut text = format!("diff --git a/{file} b/{file}\n--- a/{file}\n+++ b/{file}\n@@ -0,0 +{start},{} @@\n", lines.len());
        for line in lines {
            text.push('+');
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    fn reasons(file: &str, lines: &[&str]) -> Vec<(usize, &'static str)> {
        let text = diff(file, 10, lines);
        analyze(&text).into_iter().map(|violation| (violation.line, violation.reason)).collect()
    }

    const FILE: &str = "frontend/hrm/src/routes/demo/index.tsx";

    #[test]
    fn flags_any_and_unknown_casts_outside_strings_and_comments() {
        assert_eq!(reasons(FILE, &["const a: any = 1;"]), [(10, REASON_ANY)]);
        assert_eq!(reasons(FILE, &["const b = x as unknown as Foo;"]), [(10, REASON_UNKNOWN_CAST)]);
        assert_eq!(reasons(FILE, &["const r: Record<string, any> = {};"]), [(10, REASON_ANY)]);
        assert!(reasons(FILE, &["const s = 'value: any';", "// as any", "const t = `x ${y}: any`;"]).is_empty());
        assert_eq!(reasons(FILE, &["const t = `x ${y as any}`;"]), [(10, REASON_ANY)]);
        assert!(reasons(FILE, &["const a: any = 1; // cogain-allow: legacy"]).is_empty());
        assert_eq!(reasons(FILE, &["/* start", "as any */ const c: any = 1;"]), [(11, REASON_ANY)]);
    }

    #[test]
    fn flags_route_internal_imports_from_other_routes_only() {
        let file = "frontend/hrm/src/routes/a/index.tsx";
        assert_eq!(reasons(file, &["import { X } from '../b/-components/x';"]), [(10, REASON_ROUTE_INTERNAL)]);
        assert_eq!(reasons(file, &["import { X } from '@/routes/b/_hooks/use-x';"]), [(10, REASON_ROUTE_INTERNAL)]);
        assert!(reasons(file, &["import { X } from './-components/x';"]).is_empty());
        assert!(reasons(file, &["import { X } from '@/routes/a/-components/x';"]).is_empty());
        assert!(reasons("frontend/shared/x.ts", &["import { X } from '../b/-components/x';"]).is_empty());
        assert!(reasons(file, &["import { X } from '@shared/-components/x';"]).is_empty());
    }

    #[test]
    fn flags_tab_disabled_by_empty_fields_including_multiline_prop() {
        let tab = "frontend/hrm/src/routes/demo/-components/detail-tab.tsx";
        assert_eq!(reasons(tab, &["<Button disabled={fields.length === 0} />"]), [(10, REASON_TAB_EMPTY_ARRAY)]);
        assert_eq!(reasons(tab, &["<Button", "  disabled={", "    isPending ||", "    fields.length <= 0", "  }"]), [(13, REASON_TAB_EMPTY_ARRAY)]);
        assert!(reasons(tab, &["<Button disabled={!isDirty} />", "{fields.length === 0 && <Empty />}"]).is_empty());
        assert!(reasons(FILE, &["<Button disabled={fields.length === 0} />"]).is_empty());
    }

    #[test]
    fn flags_utc_iso_date_slice_and_dedups_sorted_output() {
        assert_eq!(reasons(FILE, &["const d = new Date().toISOString().split('T')[0];"]), [(10, REASON_UTC_SLICE)]);
        assert!(reasons(FILE, &["const d = new Date().toISOString().slice(0, 10); // cogain-allow: utc-date-slice"]).is_empty());
        let text = format!("{}{}", diff("frontend/b.ts", 5, &["let a: any;"]), diff("frontend/a.ts", 7, &["let b: any;"]));
        let files: Vec<_> = analyze(&text).into_iter().map(|violation| (violation.file, violation.line)).collect();
        assert_eq!(files, [("frontend/a.ts", 7), ("frontend/b.ts", 5)]);
    }
}

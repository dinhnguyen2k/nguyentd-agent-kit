//! Đo thuật ngữ nội bộ trong câu trả lời gửi người dùng (khóa FB-20261220-03).
//! Hàm thuần `find_internal_jargon`, ghi báo cáo JSONL, nhắc qua hàng đợi notice của phiên.

use crate::common::now_iso_utc;
use crate::lifecycle::{claim_plain_language_key, enqueue_session_notices};
use regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;

const REPORT_REL: &str = ".agent/reports/plain-language.jsonl";

/// Điều kiện biên thay cho lookaround (crate `regex` không hỗ trợ): nhận ký tự ngay trước và ngay sau ứng viên.
type Boundary = fn(Option<char>, Option<char>) -> bool;

/// `\w` của JS (ASCII).
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_word_or_dash(c: Option<char>) -> bool {
    c.is_some_and(|c| is_word(c) || c == '-')
}

static USER_COMMAND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`![^`\n]*`").unwrap());

static PATTERNS: LazyLock<Vec<(Regex, Boundary)>> = LazyLock::new(|| {
    vec![
        (
            Regex::new(r"R[0-9]+-[a-z][a-z0-9-]*").unwrap(),
            (|p, n| !is_word_or_dash(p) && !is_word_or_dash(n)) as Boundary,
        ),
        (
            Regex::new(r"\[[A-Za-z][A-Za-z0-9]*(?:-[A-Za-z0-9]+)+\]").unwrap(),
            (|_, n| n != Some('(')) as Boundary,
        ),
        (
            Regex::new(r#"(?:agent|proc|local|skill|rule)://[^\s`'"()\]]+"#).unwrap(),
            (|p, _| !is_word_or_dash(p)) as Boundary,
        ),
        (
            Regex::new(r"[A-Za-z0-9_./-]+\.(?:rs|ts):[0-9]+(?:-[0-9]+)?").unwrap(),
            (|p, _| !p.is_some_and(|c| is_word(c) || c == '/' || c == '-')) as Boundary,
        ),
        (
            Regex::new(
                r"maxRecursionDepth|modelRoles|spawns|write_paths|deny_write_paths|contract_ref|contract_version|resolve_role|dispatch-gate",
            )
            .unwrap(),
            (|p, n| !p.is_some_and(|c| is_word(c) || c == '[' || c == '-') && !is_word_or_dash(n)) as Boundary,
        ),
    ]
});

/// Thay mỗi khối code ``` ... ``` (kể cả khối chưa đóng, chạy tới hết văn bản) bằng một khoảng trắng.
fn strip_fences(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("```") {
        out.push_str(&rest[..open]);
        out.push(' ');
        let after = &rest[open + 3..];
        rest = match after.find("```") {
            Some(close) => &after[close + 3..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Quét mọi ứng viên của `re`, giữ những ứng viên qua được điều kiện biên. Ứng viên bị loại thì thử từ ký tự kế tiếp.
fn scan(re: &Regex, ok: Boundary, text: &str, out: &mut Vec<(usize, String)>) {
    let mut pos = 0;
    while let Some(m) = re.find_at(text, pos) {
        let prev = text[..m.start()].chars().next_back();
        let next = text[m.end()..].chars().next();
        if ok(prev, next) {
            out.push((m.start(), m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']).to_string()));
            pos = m.end();
        } else {
            pos = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
}

/// Thuật ngữ nội bộ trong văn bản prose, theo thứ tự xuất hiện, không trùng.
pub fn find_internal_jargon(text: &str) -> Vec<String> {
    let stripped = strip_fences(text);
    let prose = USER_COMMAND.replace_all(&stripped, " ");
    let mut hits = Vec::new();
    for (re, ok) in PATTERNS.iter() {
        scan(re, *ok, &prose, &mut hits);
    }
    hits.sort_by_key(|h| h.0);
    let mut seen = HashSet::new();
    hits.into_iter().map(|h| h.1).filter(|t| seen.insert(t.clone())).collect()
}

fn reminder_text(terms: &[String]) -> String {
    format!(
        "Câu trả lời trước dùng thuật ngữ nội bộ: {}. Trả lời người dùng bằng ngôn ngữ giao tiếp; nếu buộc nêu thuật ngữ thì giải thích ngay bằng lời thường.",
        terms.join(", ")
    )
}

/// Đo câu trả lời cuối của Main: ghi báo cáo và xếp nhắc vào hàng đợi notice, lượt sau được drain.
/// Câu trả lời đã đo (cùng nội dung) thì bỏ qua để không ghi lại.
pub fn record_assistant_text(root: &Path, session_id: &str, text: &str, host: &str) {
    let key = hex::encode(Sha256::digest(text.as_bytes()));
    if !claim_plain_language_key(root, session_id, &key) {
        return;
    }
    let terms = find_internal_jargon(text);
    if terms.is_empty() {
        return;
    }
    let report = root.join(REPORT_REL);
    if let Some(dir) = report.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&report) {
        let line = json!({ "at": now_iso_utc(), "sessionId": session_id, "host": host, "terms": terms });
        let _ = writeln!(f, "{line}");
    }
    enqueue_session_notices(root, session_id, &[reminder_text(&terms)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_internal_terms_in_prose() {
        assert_eq!(find_internal_jargon("Xem R12-cache-key và modelRoles."), vec!["R12-cache-key", "modelRoles"]);
        assert_eq!(find_internal_jargon("Lỗi tại guard.rs:42-50."), vec!["guard.rs:42-50"]);
        assert_eq!(find_internal_jargon("Đọc agent://CompletionUi rồi chạy."), vec!["agent://CompletionUi"]);
        assert_eq!(find_internal_jargon("Gate [TAG-12] đã chạy."), vec!["[TAG-12]"]);
    }

    #[test]
    fn skips_code_fences_user_commands_and_embedded_words() {
        assert!(find_internal_jargon("```\nmodelRoles: x\n```\n").is_empty());
        assert!(find_internal_jargon("Chạy `!modelRoles` ngay.").is_empty());
        assert!(find_internal_jargon("subagent://x và xmodelRoles không tính.").is_empty());
        assert!(find_internal_jargon("Một đoạn sạch, không thuật ngữ.").is_empty());
    }

    #[test]
    fn unclosed_fence_runs_to_end_and_link_label_is_not_flagged() {
        assert!(find_internal_jargon("Mở đầu\n```rust\nspawns").is_empty());
        assert!(find_internal_jargon("[Tiêu đề](https://x) và [A-1](y)").is_empty());
    }
}

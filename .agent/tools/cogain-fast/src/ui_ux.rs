//! `ui-ux`: công cụ tất định cho bộ tri thức UI-UX (`.agent/skills/frontend-development/references/ui-ux/`).
//! - `contrast`: tương phản WCAG của cặp màu hoặc cặp token `index.css`.
//! - `invariants`: khớp mã UX-* giữa md và contract, phân giải tham chiếu cơ chế, dò cơ chế có chạy ở cổng bắt buộc.
//! - `feedback-key`: câu người dùng sửa -> mã UX-* để gom khóa lặp lại.
use crate::common::{EXIT_INVALID_ARGS, EXIT_OK};
use crate::ui_ux_contrast;
use serde_json::Value;
use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};

pub const CONTRACT: &str = ".agent/contracts/ui-ux-invariants.json";
pub const MD_DIR: &str = ".agent/skills/frontend-development/references/ui-ux";
const MD_FILES: [&str; 3] = ["components.md", "decisions.md", "thinking.md"];
const KINDS: [&str; 7] = ["ui-audit", "ui-probe", "ratchet", "primitive", "eslint", "e2e", "vitest"];
/// Cổng bắt buộc: chỉ pre-commit và CI; `.agent/` hay `.planning/` chứa tên cơ chế nhưng không chạy nó.
const GATE_FILES: [&str; 2] = [".husky/pre-commit", ".gitlab-ci.yml"];
const GATE_DIR: &str = "scripts/gate";
/// Chủ đề (đã bỏ dấu, chữ thường) -> mã; bảng suy luận khi không có mã tường minh trong câu.
const TOPICS: &[(&str, &str)] = &[
    ("tooltip", "UX-OVL-07"),
    ("nhay bo cuc", "UX-FRM-05"),
    ("layout shift", "UX-FRM-05"),
    ("toast", "UX-FBK-04"),
    ("mat focus", "UX-A11Y-04"),
    ("focus ring", "UX-A11Y-04"),
    ("animation", "UX-MOT-01"),
    ("chuyen dong", "UX-MOT-01"),
    ("bam dup", "UX-BTN-04"),
    ("double submit", "UX-BTN-04"),
    ("thu tu nut", "UX-BTN-02"),
    ("tuong phan", "UX-A11Y-03"),
    ("roi truong", "UX-FRM-13"),
    ("blur", "UX-FRM-13"),
];

pub struct Inv {
    pub id: String,
    pub status: String,
    pub check: String,
}

/// Kết quả đối chiếu contract với md và cơ chế; dùng chung cho CLI `invariants` và check `ui_ux_invariant_sync`.
pub struct Audit {
    pub total: usize,
    pub has: usize,
    pub partial: usize,
    pub needs: usize,
    pub md_ids: usize,
    pub json_ids: usize,
    pub only_md: Vec<String>,
    pub only_json: Vec<String>,
    pub unresolved: Vec<String>,
    pub no_ref: Vec<String>,
    pub gated: Vec<String>,
    pub ungated: Vec<String>,
}

pub fn load(path: &Path) -> Result<Vec<Inv>, Box<dyn Error>> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let s = |x: &Value, k: &str| x[k].as_str().unwrap_or_default().to_string();
    Ok(v["invariants"]
        .as_array()
        .ok_or("thiếu mảng invariants")?
        .iter()
        .map(|x| Inv { id: s(x, "id"), status: s(x, "status"), check: s(x, "check") })
        .collect())
}

/// Mã `UX-<AREA>-NN` theo thứ tự xuất hiện.
pub fn ux_ids(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, _) in text.match_indices("UX-") {
        let rest = &text[i + 3..];
        let area = rest.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit())).unwrap_or(rest.len());
        let tail = &rest[area..];
        let digits = tail.strip_prefix('-').map(|t| t.chars().take_while(char::is_ascii_digit).count());
        if area > 0 && digits == Some(2) {
            out.push(text[i..i + 3 + area + 3].to_string());
        }
    }
    out
}

/// Cặp (loại, tham chiếu) dạng `loại:token` liền nhau; `loại: mô tả` là đặc tả chưa cài nên bỏ qua.
pub fn mechanisms(check: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for kind in KINDS {
        for (i, _) in check.match_indices(&format!("{kind}:")) {
            if i > 0 && !check[..i].ends_with([' ', '+']) {
                continue;
            }
            let token: String = check[i + kind.len() + 1..].chars().take_while(|c| !c.is_whitespace()).collect();
            let token = token.trim_end_matches(['.', ',', ';', ')']).to_string();
            if !token.is_empty() && !out.contains(&(kind, token.clone())) {
                out.push((kind, token));
            }
        }
    }
    out
}

fn resolves(root: &Path, kind: &str, token: &str) -> bool {
    let has = |p: &str, needle: &str| std::fs::read_to_string(root.join(p)).is_ok_and(|s| s.contains(needle));
    match kind {
        "ui-audit" => has(".agent/tools/cogain-fast/src/ui_audit.rs", &format!("\"{token}\"")),
        "ui-probe" => {
            has(".agent/skills/playwright-skill/lib/ux-metrics.js", token)
                || has(".agent/skills/playwright-skill/ui-probe.cjs", token)
        }
        "ratchet" => has(".agent/contracts/ast-ratchets.json", &format!("\"{token}\"")),
        _ => root.join(token).exists(),
    }
}

/// Dấu hiệu lời gọi trong tệp cổng (dòng không phải comment).
fn gate_tokens(kind: &str) -> &'static [&'static str] {
    match kind {
        "ui-audit" => &["ui-audit", "audit_tsx_ux", "cogain-fast check"],
        "ui-probe" => &["ui-probe.cjs", "ux-metrics"],
        "ratchet" => &["ast-ratchets", "verify:ratchets"],
        "eslint" => &["bin/eslint", "eslint ."],
        "e2e" => &["playwright"],
        "vitest" => &["vitest"],
        _ => &[],
    }
}

fn gate_text(root: &Path) -> String {
    let mut files: Vec<PathBuf> = GATE_FILES.iter().map(|f| root.join(f)).collect();
    if let Ok(rd) = std::fs::read_dir(root.join(GATE_DIR)) {
        files.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_file()));
    }
    files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .flat_map(|s| {
            s.lines().filter(|l| !l.trim_start().starts_with(['/', '#', '*'])).map(str::to_string).collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn audit(root: &Path, contract: &Path, md_dir: &Path) -> Result<Audit, Box<dyn Error>> {
    let invs = load(contract)?;
    let count = |s: &str| invs.iter().filter(|i| i.status == s).count();
    let json_ids: BTreeSet<String> = invs.iter().map(|i| i.id.clone()).collect();
    let md_ids: BTreeSet<String> = MD_FILES
        .iter()
        .filter_map(|f| std::fs::read_to_string(md_dir.join(f)).ok())
        .flat_map(|s| ux_ids(&s))
        .collect();
    let gates = gate_text(root);
    let mut a = Audit {
        total: invs.len(),
        has: count("has"),
        partial: count("partial"),
        needs: count("needs"),
        md_ids: md_ids.len(),
        json_ids: json_ids.len(),
        only_md: md_ids.difference(&json_ids).cloned().collect(),
        only_json: json_ids.difference(&md_ids).cloned().collect(),
        unresolved: vec![],
        no_ref: vec![],
        gated: vec![],
        ungated: vec![],
    };
    for inv in invs.iter().filter(|i| i.status != "needs") {
        let mechs = mechanisms(&inv.check);
        if mechs.is_empty() {
            a.no_ref.push(inv.id.clone());
        }
        a.unresolved.extend(
            mechs.iter().filter(|(k, t)| !resolves(root, k, t)).map(|(k, t)| format!("{} {k}:{t}", inv.id)),
        );
        let in_gate = mechs.iter().any(|(k, _)| gate_tokens(k).iter().any(|t| gates.contains(t)));
        if in_gate {
            a.gated.push(inv.id.clone());
        } else if inv.status == "has" {
            a.ungated.push(inv.id.clone());
        }
    }
    Ok(a)
}

/// Chuẩn hóa chữ thường và bỏ dấu tiếng Việt, để khớp chủ đề không phân biệt dấu.
fn fold(text: &str) -> String {
    crate::lifecycle::fold_vietnamese_ascii(&text.to_lowercase())
}

/// Mã chủ đề cho chuỗi đã bỏ dấu và chữ thường.
pub fn topic_key(folded: &str) -> Option<&'static str> {
    TOPICS.iter().find(|(k, _)| folded.contains(k)).map(|(_, id)| *id)
}

/// Mã ghi thẳng trong câu thắng; không có thì tra chủ đề.
pub fn key(text: &str) -> Option<String> {
    ux_ids(text).into_iter().next().or_else(|| topic_key(&fold(text)).map(str::to_string))
}

pub fn run(args: &[String]) -> i32 {
    let result = match args.first().map(String::as_str) {
        Some("contrast") => ui_ux_contrast::run(&args[1..]),
        Some("invariants") => run_invariants(&args[1..]),
        Some("feedback-key") => run_feedback_key(&args[1..]),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return EXIT_OK;
        }
        _ => {
            eprintln!("{USAGE}");
            return EXIT_INVALID_ARGS;
        }
    };
    result.unwrap_or_else(|e| {
        eprintln!("lỗi: {e}");
        EXIT_INVALID_ARGS
    })
}

const USAGE: &str = "cogain-fast ui-ux <lệnh>
  contrast <fg> <bg>                 tương phản 2 màu CSS (hex, rgb(), oklch())
  contrast --css <index.css>...      cặp token scope sáng, ngưỡng 4.5 chữ / 3.0 viền
  invariants [--root .] [--contract <json>] [--md-dir <dir>]
                                     đếm trạng thái, khớp md-json, phân giải check, dò cổng bắt buộc
  feedback-key \"<câu sửa>\"           câu người dùng sửa -> mã UX-* và lệnh feedback add";

fn opt(args: &[String], key: &str, default: &str) -> String {
    args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).map_or(default.to_string(), Clone::clone)
}

fn run_invariants(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let root = PathBuf::from(opt(args, "--root", "."));
    let a = audit(&root, &root.join(opt(args, "--contract", CONTRACT)), &root.join(opt(args, "--md-dir", MD_DIR)))?;
    println!("invariant: {} (has {}, partial {}, needs {})", a.total, a.has, a.partial, a.needs);
    println!(
        "md-json: md {} ID, json {} ID, chỉ trong md {:?}, chỉ trong json {:?}",
        a.md_ids, a.json_ids, a.only_md, a.only_json
    );
    println!("tham chiếu không phân giải được: {} {:?}", a.unresolved.len(), a.unresolved);
    println!("has/partial không có tham chiếu máy: {} {:?}", a.no_ref.len(), a.no_ref);
    println!("chạy ở cổng bắt buộc (pre-commit/CI): {} {:?}", a.gated.len(), a.gated);
    println!("has nhưng không chạy ở cổng nào (chỉ kiểm tay): {} {:?}", a.ungated.len(), a.ungated);
    Ok(i32::from(!a.unresolved.is_empty() || !a.only_md.is_empty() || !a.only_json.is_empty()))
}

fn run_feedback_key(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let text = args.join(" ");
    if text.trim().is_empty() {
        return Err("cú pháp: ui-ux feedback-key \"<câu người dùng sửa>\"".into());
    }
    let known: Vec<String> = load(Path::new(CONTRACT))?.into_iter().map(|i| i.id).collect();
    match key(&text) {
        Some(id) if known.contains(&id) => {
            println!("{id}");
            println!("cogain-fast feedback add --source user-correction --symptom {:?} --invariant {id} --repeated", text.trim());
            Ok(0)
        }
        Some(id) => {
            println!("{id} không có trong {CONTRACT}: kiểm lại mã hoặc thêm invariant trước");
            Ok(1)
        }
        None => {
            println!("không khớp chủ đề nào: dùng --invariant UX-NEW-<slug> rồi xếp vào bảng 9 cây");
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_ux_ids_strictly() {
        assert_eq!(
            ux_ids("`UX-TBL-04`, UX-A11Y-08; UX-NEW-slug, UX-FRM-1, UX--02, UX-FRM-123"),
            ["UX-TBL-04", "UX-A11Y-08"]
        );
    }

    #[test]
    fn mechanisms_skip_specs_and_duplicates() {
        let m = mechanisms(
            "ui-probe:small_targets + ui-probe:small_targets + ui-audit:dialog-inside-dialog. ratchet: forbidden_pattern x; ui-probe metric y",
        );
        assert_eq!(m, [("ui-audit", "dialog-inside-dialog".to_string()), ("ui-probe", "small_targets".to_string())]);
        assert_eq!(
            mechanisms("primitive:frontend/shared/ui/combobox.tsx"),
            [("primitive", "frontend/shared/ui/combobox.tsx".to_string())]
        );
    }

    #[test]
    fn audit_flags_dangling_mechanism_and_md_drift() {
        let root = std::env::temp_dir().join(format!("cogain-uiux-audit-{}", std::process::id()));
        let md = root.join(MD_DIR);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&md).unwrap();
        std::fs::create_dir_all(root.join(".agent/tools/cogain-fast/src")).unwrap();
        std::fs::write(root.join(".agent/tools/cogain-fast/src/ui_audit.rs"), "\"raw-html-control\"").unwrap();
        std::fs::write(md.join("components.md"), "UX-TBL-04 ok").unwrap();
        let contract = root.join("contract.json");
        std::fs::write(
            &contract,
            r#"{"invariants":[
                {"id":"UX-TBL-04","status":"has","check":"ui-audit:raw-html-control"},
                {"id":"UX-TBL-05","status":"has","check":"ui-audit:khong-ton-tai"}]}"#,
        )
        .unwrap();
        let a = audit(&root, &contract, &md).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(a.unresolved, ["UX-TBL-05 ui-audit:khong-ton-tai"]);
        assert_eq!(a.only_json, ["UX-TBL-05"]);
        assert!(a.only_md.is_empty());
    }

    #[test]
    fn real_contract_parses_and_is_consistent() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let invs = load(&root.join(CONTRACT)).unwrap();
        assert!(invs.len() >= 60 && invs.iter().all(|i| ["has", "partial", "needs"].contains(&i.status.as_str())));
        assert!(invs.iter().all(|i| ux_ids(&i.id) == [i.id.clone()]), "mọi id đúng dạng UX-<AREA>-NN");
    }

    #[test]
    fn explicit_id_wins_over_topic() {
        assert_eq!(key("tooltip vẫn lỗi UX-OVL-07 nhưng xem cả UX-A11Y-04").as_deref(), Some("UX-OVL-07"));
        assert_eq!(
            key("lại bị nhảy bố cục khi lỗi validate tooltip").as_deref(),
            Some("UX-OVL-07"),
            "thứ tự bảng quyết định khi trùng"
        );
    }

    #[test]
    fn topic_matches_without_diacritics() {
        assert_eq!(key("Lại MẤT FOCUS sau khi đóng dialog").as_deref(), Some("UX-A11Y-04"));
        assert_eq!(key("Bấm đúp tạo 2 phiếu").as_deref(), Some("UX-BTN-04"));
        assert_eq!(key("lại bị nhảy bố cục ở form nghỉ phép").as_deref(), Some("UX-FRM-05"));
        assert_eq!(key("màu nền đẹp").as_deref(), None);
    }
}

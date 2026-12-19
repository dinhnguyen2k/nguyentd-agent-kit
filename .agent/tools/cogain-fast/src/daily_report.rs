use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
struct ReportItem {
    index: usize,
    feature: String,
    scopes: Vec<String>,
    detail: String,
    status: String,
}

#[derive(Debug, Clone, Serialize)]
struct DailyReport {
    date: String,
    author: String,
    items: Vec<ReportItem>,
}

struct RawCommit {
    subject: String,
    files: Vec<String>,
}

// Bảng ánh xạ từ khóa -> tên chức năng nghiệp vụ chuẩn (dùng chung cho cả commit và WIP).
const FEATURE_TABLE: &[(&[&str], &str)] = &[
    (&["bom", "pscode"], "Hồ sơ thiết kế BOM"),
    (&["employeedisconnected"], "Nhân viên"),
    (&["employee header", "account header", "end-shift", "pin"], "Header tài khoản/PIN"),
    (&["location", "branch"], "Quy cách làm việc nhân viên"),
    (&["codegeneration", "issuecode", "cấp mã", "mã tự sinh"], "Cấp mã tự động"),
    (&["lương lao động", "labororderpayroll", "chi phí lao động", "payroll"], "Báo cáo lương lao động"),
    (&["labororder", "lệnh sản xuất"], "Lệnh sản xuất"),
    (&["phiếu thu", "receipt"], "Phiếu thu"),
    (&["ticket"], "Ticket"),
    (&["authentik", "skipemployeeidvalidation"], "Phân quyền & Người dùng"),
    (&["kích hoạt nhân viên", "hồ sơ nhân viên", "ca làm việc"], "Hồ sơ nhân viên"),
    (&["baseservice"], "BaseService"),
    (&["excel"], "Excel import/export"),
    (&["proto", "grpc"], "gRPC"),
];

const SCOPE_TABLE: &[(&str, &str)] = &[
    ("bizdoc", "BizDoc"),
    ("masterdata", "MasterData"),
    ("hr", "HR"),
    ("hrm", "HRM"),
    ("erp", "ERP"),
    ("crm", "CRM"),
    ("servicedesk", "ServiceDesk"),
    ("helpdesk", "Helpdesk"),
    ("interactive", "Interactive"),
    ("inter", "Interactive"),
    ("workflow", "Workflow"),
    ("frontend", "Frontend"),
    ("fe", "Frontend"),
    ("backend", "Backend"),
    ("be", "Backend"),
    ("auth", "Auth"),
    ("shared", "Shared"),
];

pub fn run(args: &[String]) -> i32 {
    let (mut date_arg, mut author_arg, mut root_arg) = (None, None, None);
    let (mut json_out, mut include_wip) = (false, None);

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: cogain-fast daily-report [--date YY-MM-DD|YYYY-MM-DD] [--author <name>] [--wip|--no-wip] [--json] [--root <dir>]");
                return EXIT_OK;
            }
            "--json" => json_out = true,
            "--wip" => include_wip = Some(true),
            "--no-wip" => include_wip = Some(false),
            "--date" | "--author" | "--root" => {
                let flag = args[i].as_str();
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("✖ Thiếu giá trị cho {flag}");
                    return EXIT_INVALID_ARGS;
                };
                match flag {
                    "--date" => date_arg = Some(val.clone()),
                    "--author" => author_arg = Some(val.clone()),
                    _ => root_arg = Some(val.clone()),
                }
            }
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

    let today_full = local_today();
    let (date_full, date_short) = match date_arg.as_deref() {
        Some(raw) => match normalize_date(raw) {
            Some(pair) => pair,
            None => {
                eprintln!("✖ Định dạng --date không hợp lệ '{raw}'. Dùng YY-MM-DD hoặc YYYY-MM-DD.");
                return EXIT_INVALID_ARGS;
            }
        },
        None => (today_full.clone(), to_yy_mm_dd(&today_full)),
    };

    let author = author_arg.unwrap_or_else(|| detect_git_author(&root));
    let show_wip = include_wip.unwrap_or_else(|| date_full == today_full);

    let commits = match collect_commits(&root, &date_full, &author) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };

    let mut items = build_commit_items(&commits);
    if show_wip {
        if let Ok(wip_files) = collect_wip_files(&root) {
            if let Some(wip) = build_wip_item(&wip_files) {
                items.push(wip);
            }
        }
    }
    for (idx, item) in items.iter_mut().enumerate() {
        item.index = idx + 1;
    }

    if json_out {
        let out = DailyReport { date: date_short, author, items };
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_else(|_| "{}".into()));
        return EXIT_OK;
    }

    println!("{}", format_report_text(&date_short, &items));
    EXIT_OK
}

fn format_report_text(date_short: &str, items: &[ReportItem]) -> String {
    let mut lines = vec![format!("Task {date_short}"), String::new()];
    if items.is_empty() {
        lines.push(" (Chưa có ghi nhận task trong ngày)".to_string());
    } else {
        for item in items {
            let scope_part = if item.scopes.is_empty() {
                String::new()
            } else {
                format!(" ({})", item.scopes.join(", "))
            };
            lines.push(format!(
                " {}. {}{}: {} : ({})",
                item.index, item.feature, scope_part, item.detail, item.status
            ));
        }
    }
    lines.join("\n")
}

fn local_today() -> String {
    Command::new("date")
        .arg("+%Y-%m-%d")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| s.len() == 10)
        .unwrap_or_else(|| "2026-01-01".to_string())
}

fn normalize_date(raw: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = raw.trim().split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let y = match parts[0].len() {
        2 => format!("20{}", parts[0]),
        4 => parts[0].to_string(),
        _ => return None,
    };
    let (yn, m, d): (u32, u32, u32) = (y.parse().ok()?, parts[1].parse().ok()?, parts[2].parse().ok()?);
    if !(2000..=2099).contains(&yn) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let full = format!("{y}-{m:02}-{d:02}");
    Some((full.clone(), to_yy_mm_dd(&full)))
}

fn to_yy_mm_dd(s: &str) -> String {
    s.strip_prefix("20").unwrap_or(s).to_string()
}

fn detect_git_author(root: &Path) -> String {
    ["user.name", "user.email"]
        .iter()
        .filter_map(|k| Command::new("git").arg("-C").arg(root).args(["config", k]).output().ok())
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn collect_commits(root: &Path, date_full: &str, author: &str) -> Result<Vec<RawCommit>, String> {
    let (since, until) = (format!("{date_full} 00:00:00"), format!("{date_full} 23:59:59"));
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args([
        "log", "--exclude=refs/stash", "--all", "--no-merges", "--reverse",
        "--since", &since, "--until", &until, "--format=@@@%s", "--name-only",
    ]);
    if !author.is_empty() {
        cmd.arg(format!("--author={author}"));
    }
    let out = cmd.output().map_err(|e| format!("Lỗi chạy git log: {e}"))?;
    if !out.status.success() {
        return Err(format!("git log thất bại: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let mut commits = Vec::new();
    let mut cur: Option<RawCommit> = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(subj) = line.strip_prefix("@@@") {
            if let Some(prev) = cur.take() {
                commits.push(prev);
            }
            cur = Some(RawCommit { subject: subj.trim().to_string(), files: Vec::new() });
        } else if !line.trim().is_empty() {
            if let Some(c) = cur.as_mut() {
                c.files.push(line.trim().to_string());
            }
        }
    }
    if let Some(prev) = cur.take() {
        commits.push(prev);
    }
    Ok(commits)
}

fn is_noise_file(p: &str) -> bool {
    [".agent/", ".planning/", ".vscode/"].iter().any(|x| p.starts_with(x))
        || [".cogain.lock", "CHANGELOG.md", "required-backend-versions.ts", "RequiredServiceVersions.cs"]
            .iter()
            .any(|x| p.ends_with(x))
}

fn is_noise_commit(subject: &str, files: &[String]) -> bool {
    let l = subject.to_ascii_lowercase();
    let non_feature_prefix = [
        "merge ", "wip on ", "index on ", "untracked files on ",
        "chore(", "chore:", "ci(", "ci:", "build(", "build:", "docs(", "docs:", "style(", "style:",
        "test(", "test:", "perf(tests)", "perf(ci)",
    ];
    non_feature_prefix.iter().any(|p| l.starts_with(p))
        || (!files.is_empty() && files.iter().all(|f| is_noise_file(f)))
}

fn normalize_scope(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if matches!(s.as_str(), "" | "tests" | "test" | "ci" | "deps" | "agent" | "docs" | "perf" | "buildingblocks") {
        return None;
    }
    if let Some((_, canonical)) = SCOPE_TABLE.iter().find(|(k, _)| *k == s) {
        return Some((*canonical).to_string());
    }
    let mut chars = s.chars();
    chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
}

fn infer_scopes_from_files(files: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for f in files.iter().filter(|f| !is_noise_file(f)) {
        if let Some(svc) = f.strip_prefix("backend/src/Services/").and_then(|r| r.split('/').next()) {
            if let Some(n) = normalize_scope(svc) {
                set.insert(n);
            }
        } else if let Some(app) = f.strip_prefix("frontend/").and_then(|r| r.split('/').next()) {
            let mapped = if app == "shared" || app == "packages" { Some("Frontend".into()) } else { normalize_scope(app) };
            if let Some(n) = mapped {
                set.insert(n);
            }
        } else if f.starts_with("backend/src/BuildingBlocks/") {
            set.insert("Backend".into());
        }
    }
    set.into_iter().collect()
}

fn parse_conventional(subject: &str) -> (Vec<String>, String) {
    if let Some(idx) = subject.find(':') {
        let prefix = &subject[..idx];
        let body = subject[idx + 1..].trim().to_string();
        if let (Some(o), Some(c)) = (prefix.find('('), prefix.rfind(')')) {
            if o < c {
                let scopes = prefix[o + 1..c].split(',').filter_map(normalize_scope).collect();
                return (scopes, body);
            }
        }
        if !prefix.contains(' ') {
            return (Vec::new(), body);
        }
    }
    (Vec::new(), subject.trim().to_string())
}

fn match_feature(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    FEATURE_TABLE
        .iter()
        .find(|(keys, _)| keys.iter().any(|k| lower.contains(k)))
        .map(|(_, label)| *label)
}

fn build_commit_items(commits: &[RawCommit]) -> Vec<ReportItem> {
    let mut items: Vec<ReportItem> = Vec::new();
    let mut seen = HashSet::new();

    for c in commits {
        if is_noise_commit(&c.subject, &c.files) {
            continue;
        }
        let (mut scopes, detail) = parse_conventional(&c.subject);
        if scopes.is_empty() {
            scopes = infer_scopes_from_files(&c.files);
        }
        if detail.is_empty() || !seen.insert(detail.to_ascii_lowercase()) {
            continue;
        }
        let feature = match_feature(&detail)
            .map(str::to_string)
            .or_else(|| {
                c.files.iter().filter(|f| !is_noise_file(f)).find_map(|f| {
                    Path::new(f).file_stem()?.to_str().map(|s| {
                        s.trim_end_matches("Service").trim_end_matches("Controller").trim_end_matches("Dto").to_string()
                    }).filter(|s| !s.is_empty() && s.len() <= 28)
                })
            })
            .or_else(|| scopes.first().cloned())
            .unwrap_or_else(|| "Hệ thống".to_string());

        // Hợp nhất mọi commit cùng chức năng vào 1 dòng duy nhất, gộp union tập scopes.
        if let Some(ex) = items.iter_mut().find(|it| it.feature == feature && it.status == "xong") {
            for s in scopes {
                if !ex.scopes.contains(&s) {
                    ex.scopes.push(s);
                }
            }
            ex.scopes.sort();
            if !ex.detail.contains(&detail) {
                ex.detail = format!("{}; {}", ex.detail, detail);
            }
        } else {
            let mut uniq_scopes: Vec<String> = scopes.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
            uniq_scopes.sort();
            items.push(ReportItem { index: 0, feature, scopes: uniq_scopes, detail, status: "xong".into() });
        }
    }
    items
}

fn collect_wip_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git").arg("-C").arg(root).args(["status", "--porcelain=v1", "-uall"]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("git status thất bại".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.len() >= 4)
        .filter_map(|l| {
            let p = l[3..].trim();
            let p = p.split_once(" -> ").map(|(_, r)| r.trim()).unwrap_or(p).trim_matches('"');
            (!p.is_empty() && !is_noise_file(p)).then(|| p.to_string())
        })
        .collect())
}

fn build_wip_item(files: &[String]) -> Option<ReportItem> {
    if files.is_empty() {
        return None;
    }
    let scopes = infer_scopes_from_files(files);
    let tags: BTreeSet<&str> = files.iter().filter_map(|f| match_feature(f)).collect();
    let feature = if tags.is_empty() {
        "Công việc đang xử lý".into()
    } else {
        tags.into_iter().collect::<Vec<_>>().join(", ")
    };
    Some(ReportItem { index: 0, feature, scopes, detail: "thay đổi đang dở".into(), status: "đang làm".into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inv_1_no_internal_noise_ever_appears() {
        let commits = vec![
            RawCommit { subject: "Merge branch 'x' into 'develop'".into(), files: vec!["a.ts".into()] },
            RawCommit { subject: "WIP on feat: temp".into(), files: vec!["a.ts".into()] },
            RawCommit { subject: "perf(tests): split BuildingBlocks.UnitTests".into(), files: vec!["a.cs".into()] },
            RawCommit { subject: "chore(agent): update rules".into(), files: vec![".agent/rules/x.md".into()] },
            RawCommit { subject: "feat(erp): only noise files".into(), files: vec![".agent/foo.rs".into(), ".planning/x.md".into()] },
        ];
        assert!(build_commit_items(&commits).is_empty());
    }

    #[test]
    fn inv_2_same_feature_across_scopes_consolidates_into_one_line() {
        let commits = vec![
            RawCommit { subject: "refactor(backend): cấp mã tập trung qua IssueCodeAsync".into(), files: vec![] },
            RawCommit { subject: "refactor(erp,hr): chuẩn hóa cấp mã về IssueCodeAsync".into(), files: vec![] },
            RawCommit { subject: "feat(frontend): dùng CodeGenerationCodeField cho form mã tự sinh".into(), files: vec![] },
        ];
        let items = build_commit_items(&commits);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].feature, "Cấp mã tự động");
        assert_eq!(items[0].scopes, vec!["Backend", "ERP", "Frontend", "HR"]);
    }

    #[test]
    fn inv_3_exact_output_format_locked() {
        let mut items = build_commit_items(&[RawCommit {
            subject: "feat(bizdoc,masterdata): hỗ trợ PsCode".into(),
            files: vec![],
        }]);
        items[0].index = 1;
        let out = format_report_text("26-12-18", &items);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "Task 26-12-18");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], " 1. Hồ sơ thiết kế BOM (BizDoc, MasterData): hỗ trợ PsCode : (xong)");
    }

    #[test]
    fn inv_4_wip_noise_files_filtered() {
        let wip = build_wip_item(&[
            ".agent/tools/x.rs".into(),
            "frontend/bizdoc/src/lib/required-backend-versions.ts".into(),
        ]);
        // Chỉ noise -> lọc ngoài collect_wip_files; kiểm trực tiếp is_noise_file:
        assert!(is_noise_file(".agent/tools/x.rs"));
        assert!(is_noise_file("frontend/bizdoc/src/lib/required-backend-versions.ts"));
        assert!(wip.is_some()); // khi gọi qua collect_wip_files thì danh sách đã rỗng
    }

    #[test]
    fn inv_5_date_normalization_roundtrip() {
        assert_eq!(normalize_date("26-12-19"), Some(("2026-12-19".into(), "26-12-19".into())));
        assert_eq!(normalize_date("2026-12-19"), Some(("2026-12-19".into(), "26-12-19".into())));
        assert_eq!(normalize_date("bad"), None);
    }
}

use crate::common::{resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_OK};
use ignore::WalkBuilder;
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const DEFAULT_REPORT_FILE: &str = ".agent/reports/scan-linq-report.txt";

#[derive(Clone, Serialize)]
struct LinqError {
    line: usize,
    msg: String,
    code: String,
    fix: String,
}

#[derive(Clone)]
struct FileScanResult {
    rel_path: String,
    errors: Vec<LinqError>,
}

fn line_number_from_pos(content: &str, pos: usize) -> usize {
    let clamped = pos.min(content.len());
    content.as_bytes()[..clamped]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn collapse_ws(s: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    re.replace_all(s, " ").trim().to_string()
}

fn extract_statement(content: &str, start_pos: usize, max_len: usize) -> String {
    let tail = &content[start_pos..];
    let slice = match tail.find(';') {
        Some(rel_end) => &tail[..rel_end],
        None => {
            let mut end = max_len.min(tail.len());
            while end > 0 && !tail.is_char_boundary(end) {
                end -= 1;
            }
            &tail[..end]
        }
    };
    collapse_ws(slice.trim())
}

fn build_list_declarations(content: &str) -> HashMap<String, usize> {
    static DECL_RE: OnceLock<Regex> = OnceLock::new();
    let re = DECL_RE.get_or_init(|| Regex::new(r"(?s)\b(?:var|List<[^>]+>)\s+(\w+)\s*=\s*(.*?);").unwrap());
    let mut map = HashMap::new();
    for cap in re.captures_iter(content) {
        let assigned = &cap[2];
        if assigned.contains(".ToList(") || assigned.contains(".ToList()") {
            if let Some(m) = cap.get(0) {
                map.entry(cap[1].to_string())
                    .or_insert_with(|| line_number_from_pos(content, m.start()));
            }
        }
    }
    map
}

fn scan_content(content: &str) -> Vec<LinqError> {
    static SELECT_TOSTRING_RE: OnceLock<Regex> = OnceLock::new();
    static CONTAINS_IDS_RE: OnceLock<Regex> = OnceLock::new();
    static FOREACH_RE: OnceLock<Regex> = OnceLock::new();
    static LOOP_LOOKUP_RE: OnceLock<Regex> = OnceLock::new();
    static KEYS_CONTAINS_RE: OnceLock<Regex> = OnceLock::new();
    static CONTAINS_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static CONTAINS_KEY_NOT_RE: OnceLock<Regex> = OnceLock::new();
    static MEMBER_SELECT_ANY_RE: OnceLock<Regex> = OnceLock::new();

    let select_tostring_re = SELECT_TOSTRING_RE.get_or_init(|| {
        Regex::new(r"(?s)\.Select\s*\(\s*(\w+)\s*=>\s*(.+?)\.ToString\(\)\s*\)\s*\.Distinct\s*\(")
            .unwrap()
    });
    let contains_ids_re = CONTAINS_IDS_RE.get_or_init(|| Regex::new(r"(\w+Ids|\w+Keys)\.Contains\s*\(").unwrap());
    let foreach_re = FOREACH_RE.get_or_init(|| Regex::new(r"(?s)foreach\s*\(\s*var\s+\w+\s+in\s+.+?\)\s*\{").unwrap());
    let loop_lookup_re = LOOP_LOOKUP_RE.get_or_init(|| {
        Regex::new(r"(?s)\.\s*(FirstOrDefault|Any|Where)\s*\(\s*\w+\s*=>\s*\w+\.(Id|FinishedGoodId|Code)\s*==")
            .unwrap()
    });
    let keys_contains_re = KEYS_CONTAINS_RE.get_or_init(|| Regex::new(r"(\w+)\.Keys\.Contains\s*\(").unwrap());
    let contains_key_re = CONTAINS_KEY_RE.get_or_init(|| Regex::new(r"(\w+)\.ContainsKey\s*\(\s*([^)]+?)\s*\)").unwrap());
    let contains_key_not_re =
        CONTAINS_KEY_NOT_RE.get_or_init(|| Regex::new(r"!\s*(\w+)\.ContainsKey\s*\(\s*([^)]+?)\s*\)").unwrap());
    let member_select_any_re =
        MEMBER_SELECT_ANY_RE.get_or_init(|| Regex::new(r"\b([A-Za-z_]\w*)\.(Select|Any)\s*\(").unwrap());

    let list_vars_all = build_list_declarations(content);
    let mut errors: Vec<LinqError> = Vec::new();

    // 1. Select ToString before Distinct
    for cap in select_tostring_re.captures_iter(content) {
        let m0 = cap.get(0).unwrap();
        let lambda_param = &cap[1];
        let source_expr = collapse_ws(&cap[2]);
        errors.push(LinqError {
            line: line_number_from_pos(content, m0.start()),
            msg: "Lỗi tối ưu RAM/CPU: Gọi ToString() trước Distinct() trên tập dữ liệu gây lãng phí bộ nhớ Heap và làm chậm phép so sánh. Hãy đảo Distinct() lên trước Select().".to_string(),
            code: extract_statement(content, m0.start(), 260),
            fix: format!("Thay đổi thành: .Select({lambda_param} => {source_expr}).Distinct().Select(id => id.ToString())"),
        });
    }

    // 2. List.Contains on *Ids / *Keys
    for cap in contains_ids_re.captures_iter(content) {
        let var_name = &cap[1];
        if let Some(&decl_line) = list_vars_all.get(var_name) {
            let start = cap.get(0).unwrap().start();
            errors.push(LinqError {
                line: line_number_from_pos(content, start),
                msg: format!("Lỗi tối ưu RAM/CPU: Biến '{var_name}' được khai báo dạng List (dòng {decl_line}) nhưng lại dùng để lookup bằng '.Contains()'. Hãy chuyển khai báo sang '.ToHashSet()' để tối ưu O(1) tra cứu."),
                code: extract_statement(content, start, 260),
                fix: format!("Sửa dòng {decl_line}: Thay đổi '.ToList();' thành '.ToHashSet();'"),
            });
        }
    }

    // 3. FirstOrDefault / Any / Where inside foreach
    let bytes = content.as_bytes();
    for hmatch in foreach_re.find_iter(content) {
        let open_pos = hmatch.end() - 1;
        let mut depth = 0i32;
        let mut close_pos = None;
        for (idx, &b) in bytes[open_pos..].iter().enumerate() {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    close_pos = Some(open_pos + idx);
                    break;
                }
            }
        }
        if let Some(cp) = close_pos {
            let body_start = open_pos + 1;
            let body = &content[body_start..cp];
            if let Some(nm) = loop_lookup_re.find(body) {
                let abs_pos = body_start + nm.start();
                errors.push(LinqError {
                    line: line_number_from_pos(content, abs_pos),
                    msg: "Lỗi thuật toán O(N*M): Dùng FirstOrDefault / Any để tìm kiếm con trong vòng lặp foreach. Hãy chuyển danh sách đích về Dictionary (ToDictionary) ở ngoài vòng lặp để tra cứu O(1) bằng TryGetValue.".to_string(),
                    code: extract_statement(content, abs_pos, 260),
                    fix: "Sử dụng ToDictionary(x => x.Id, x => x) ngoài vòng lặp và dùng TryGetValue bên trong.".to_string(),
                });
            }
        }
    }

    // 4 & 8. Select(...).ToList() and .Any() on local List variables
    for cap in member_select_any_re.captures_iter(content) {
        let var_name = &cap[1];
        let Some(&decl_line) = list_vars_all.get(var_name) else {
            continue;
        };
        let m0 = cap.get(0).unwrap();
        let method = &cap[2];
        if method == "Select" {
            let statement = extract_statement(content, m0.start(), 420);
            if statement.contains(".ToList(") || statement.contains(".ToList()") {
                errors.push(LinqError {
                    line: line_number_from_pos(content, m0.start()),
                    msg: format!("Khuyến nghị tối ưu (RCS1077): Biến '{var_name}' là List (khai báo dòng {decl_line}) đang dùng '.Select(...).ToList()'. Ưu tiên dùng '.ConvertAll(...)' trong các hot path, batch/import lớn để tránh allocate iterator và có sẵn capacity tối ưu."),
                    code: statement,
                    fix: format!("Thay đổi '{var_name}.Select(...).ToList()' thành '{var_name}.ConvertAll(...)'"),
                });
            }
        } else if method == "Any" {
            // Check empty args: `.Any()`
            let after_paren = &content[m0.end()..];
            let trimmed_after = after_paren.trim_start();
            if trimmed_after.starts_with(')') {
                errors.push(LinqError {
                    line: line_number_from_pos(content, m0.start()),
                    msg: format!("Khuyến nghị tối ưu (Rule 3 - Case 2): Biến '{var_name}' là List (khai báo dòng {decl_line}) nhưng lại dùng '.Any()'. Hãy thay thế bằng '.Count > 0' để tránh tạo IEnumerator allocations."),
                    code: format!("{var_name}.Any()"),
                    fix: format!("Thay đổi thành '{var_name}.Count > 0'"),
                });
            }
        }
    }

    // 5. dictionary.Keys.Contains
    for cap in keys_contains_re.captures_iter(content) {
        let dict_name = &cap[1];
        let start = cap.get(0).unwrap().start();
        errors.push(LinqError {
            line: line_number_from_pos(content, start),
            msg: format!("Lỗi tối ưu Dictionary (Rule 9.1): Sử dụng '{dict_name}.Keys.Contains(key)' gây lãng phí allocation và tìm kiếm O(N). Hãy thay thế bằng '{dict_name}.ContainsKey(key)'."),
            code: extract_statement(content, start, 260),
            fix: format!("Thay thế bằng '{dict_name}.ContainsKey(key)'"),
        });
    }

    // 6. ContainsKey + Indexer
    for cap in contains_key_re.captures_iter(content) {
        let dict_name = &cap[1];
        let key_name = cap[2].trim();
        let start = cap.get(0).unwrap().start();
        let mut end = (start + 180).min(content.len());
        while end < content.len() && !content.is_char_boundary(end) {
            end += 1;
        }
        let lookahead: String = content[start..end].chars().filter(|c| !c.is_whitespace()).collect();
        let norm_key: String = key_name.chars().filter(|c| !c.is_whitespace()).collect();
        let norm_target = format!("{dict_name}[{norm_key}]");
        if lookahead.contains(&norm_target) {
            errors.push(LinqError {
                line: line_number_from_pos(content, start),
                msg: "Lỗi tối ưu Dictionary (Rule 9.2): Sử dụng 'ContainsKey' rồi truy cập qua indexer '[key]' làm lookup key đến 2 lần. Hãy thay thế bằng '.TryGetValue(...)'.".to_string(),
                code: extract_statement(content, start, 260),
                fix: format!("Sử dụng {dict_name}.TryGetValue({key_name}, out var value)"),
            });
        }
    }

    // 7. !ContainsKey + Add
    for cap in contains_key_not_re.captures_iter(content) {
        let dict_name = &cap[1];
        let key_name = cap[2].trim();
        let start = cap.get(0).unwrap().start();
        let mut end = (start + 180).min(content.len());
        while end < content.len() && !content.is_char_boundary(end) {
            end += 1;
        }
        let lookahead = &content[start..end];
        if lookahead.contains(&format!("{dict_name}.Add(")) {
            errors.push(LinqError {
                line: line_number_from_pos(content, start),
                msg: "Lỗi tối ưu Dictionary (Rule 10): Sử dụng '!ContainsKey' rồi mới 'Add' làm lookup key 2 lần. Hãy thay thế bằng '.TryAdd(...)'.".to_string(),
                code: extract_statement(content, start, 260),
                fix: format!("Sử dụng {dict_name}.TryAdd({key_name}, value)"),
            });
        }
    }

    // Deduplicate and sort by line
    errors.sort_by_key(|e| e.line);
    let mut deduped = Vec::new();
    let mut seen: BTreeSet<(usize, String, String)> = BTreeSet::new();
    for e in errors {
        let key = (e.line, e.msg.clone(), e.code.clone());
        if seen.insert(key) {
            deduped.push(e);
        }
    }
    deduped
}

fn collect_all_cs(root: &Path, sub: Option<&str>) -> Vec<PathBuf> {
    let target = match sub {
        Some(p) => {
            let pb = Path::new(p);
            if pb.is_absolute() { pb.to_path_buf() } else { root.join(p) }
        }
        None => root.join("backend/src"),
    };
    if !target.exists() {
        return Vec::new();
    }
    if target.is_file() {
        return if target.extension().and_then(|e| e.to_str()) == Some("cs") {
            vec![target]
        } else {
            Vec::new()
        };
    }
    let mut out = Vec::new();
    let mut builder = WalkBuilder::new(&target);
    builder
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(|e| {
            if let Some(name) = e.file_name().to_str() {
                if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                    return !matches!(name, "bin" | "obj" | "Migrations" | ".git" | "node_modules");
                }
            }
            true
        });
    for entry in builder.build().flatten() {
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let p = entry.into_path();
        if p.extension().and_then(|e| e.to_str()) == Some("cs") {
            out.push(p);
        }
    }
    out.sort();
    out
}

fn collect_changed_cs(root: &Path) -> Vec<PathBuf> {
    let cmds = [
        ["diff", "--name-only", "--diff-filter=ACMRTUXB", "--", "backend/src"].as_slice(),
        ["diff", "--cached", "--name-only", "--diff-filter=ACMRTUXB", "--", "backend/src"].as_slice(),
        ["ls-files", "--others", "--exclude-standard", "backend/src"].as_slice(),
    ];
    let mut paths: BTreeSet<PathBuf> = BTreeSet::new();
    for args in cmds {
        if let Ok(out) = Command::new("git").args(args).current_dir(root).output() {
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let t = line.trim();
                    if t.ends_with(".cs") {
                        let abs = root.join(t);
                        if abs.exists() {
                            paths.insert(abs);
                        }
                    }
                }
            }
        }
    }
    paths.into_iter().collect()
}

fn cleanup_unused_usings(root: &Path, files: &[PathBuf]) -> (bool, String) {
    let preferred = root.join("backend/CogainSolution.sln");
    let sln = if preferred.exists() { Some(preferred) } else { None };
    let Some(sln_path) = sln else {
        return (false, "Không tìm thấy file .sln để chạy dotnet format (remove unused using).".to_string());
    };
    if files.is_empty() {
        return (true, "Không có file để cleanup unused using.".to_string());
    }
    let sln_dir = sln_path.parent().unwrap_or(root);
    let mut cmd = Command::new("dotnet");
    cmd.arg("format").arg(&sln_path).arg("--include");
    for f in files {
        cmd.arg(to_posix_rel(sln_dir, f));
    }
    cmd.args(["--diagnostics", "IDE0005", "--severity", "warn", "--verbosity", "minimal"])
        .current_dir(sln_dir);
    match cmd.output() {
        Ok(out) => {
            let s1 = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let s2 = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = [s1, s2].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
            if out.status.success() {
                (true, if msg.is_empty() { "Đã cleanup unused using (IDE0005) thành công.".to_string() } else { msg })
            } else {
                (false, if msg.is_empty() { format!("dotnet format trả về mã {}", out.status.code().unwrap_or(1)) } else { msg })
            }
        }
        Err(e) => (false, format!("Lỗi chạy dotnet format: {e}")),
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast scan-linq - Quét lỗi tối ưu LINQ/Collection C# song song bằng Rust\n\nDùng:\n  cogain-fast scan-linq [--all] [--files <f1> <f2>...] [--path <dir>] [--report-file <path>] [--report-format text|json] [--no-report] [--cleanup-unused-usings]"
        );
        return EXIT_OK;
    }

    let mut all = false;
    let mut path_arg: Option<String> = None;
    let mut files_arg: Vec<String> = Vec::new();
    let mut report_file = DEFAULT_REPORT_FILE.to_string();
    let mut report_format = "text".to_string();
    let mut no_report = false;
    let mut cleanup_usings = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--all" => all = true,
            "--no-report" => no_report = true,
            "--cleanup-unused-usings" => cleanup_usings = true,
            "--path" if i + 1 < args.len() => {
                i += 1;
                path_arg = Some(args[i].clone());
            }
            "--report-file" if i + 1 < args.len() => {
                i += 1;
                report_file = args[i].clone();
            }
            "--report-format" if i + 1 < args.len() => {
                i += 1;
                report_format = args[i].clone();
            }
            "--files" => {
                while i + 1 < args.len() && !args[i + 1].starts_with("--") {
                    i += 1;
                    files_arg.push(args[i].clone());
                }
            }
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("❌ {msg}");
            return EXIT_FAIL;
        }
    };
    let src_dir = root.join("backend/src");
    if !src_dir.exists() {
        println!("❌ Không tìm thấy thư mục backend/src tại: {}", src_dir.display());
        return EXIT_FAIL;
    }

    let (mode, target_files): (&str, Vec<PathBuf>) = if !files_arg.is_empty() {
        let mut uniq: BTreeSet<PathBuf> = BTreeSet::new();
        for f in files_arg {
            let p = if Path::new(&f).is_absolute() { PathBuf::from(&f) } else { root.join(&f) };
            if p.exists() && p.extension().and_then(|e| e.to_str()) == Some("cs") {
                uniq.insert(p);
            }
        }
        ("files", uniq.into_iter().collect())
    } else if all || path_arg.is_some() {
        ("all", collect_all_cs(&root, path_arg.as_deref()))
    } else {
        ("changed", collect_changed_cs(&root))
    };

    println!("🔍 Bắt đầu quét lỗi LINQ & Collection Optimization (mode={mode})...");

    if target_files.is_empty() {
        println!("ℹ️ Không có file C# phù hợp để quét trong phạm vi hiện tại.");
        if !no_report {
            let rpath = if Path::new(&report_file).is_absolute() {
                PathBuf::from(&report_file)
            } else {
                root.join(&report_file)
            };
            if let Some(parent) = rpath.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = fs::write(&rpath, format!("scan-linq report | mode={mode} | scanned_files=0\n"));
            println!("📝 Đã ghi report: {}", to_posix_rel(&root, &rpath));
        }
        return EXIT_OK;
    }

    if cleanup_usings {
        let (ok, msg) = cleanup_unused_usings(&root, &target_files);
        println!("{} Cleanup unused usings: {msg}", if ok { "✅" } else { "⚠️" });
    }

    let results: Vec<FileScanResult> = target_files
        .par_iter()
        .map(|fp| {
            let rel_path = to_posix_rel(&root, fp);
            let errors = match fs::read_to_string(fp) {
                Ok(content) => scan_content(&content),
                Err(e) => vec![LinqError {
                    line: 0,
                    msg: format!("Không thể đọc file: {e}"),
                    code: "N/A".to_string(),
                    fix: "N/A".to_string(),
                }],
            };
            FileScanResult {
                rel_path,
                errors,
            }
        })
        .collect();

    let mut files_with_errors = 0usize;
    let mut total_errors = 0usize;
    for r in &results {
        if r.errors.is_empty() {
            continue;
        }
        files_with_errors += 1;
        total_errors += r.errors.len();
        println!("\n⚠️ File: {}", r.rel_path);
        for err in &r.errors {
            println!("  [Dòng {}]: {}", err.line, err.msg);
            println!("    Code: {}", err.code);
            println!("    Sửa:  {}", err.fix);
        }
    }

    let rpath = if Path::new(&report_file).is_absolute() {
        PathBuf::from(&report_file)
    } else {
        root.join(&report_file)
    };
    if !no_report {
        if let Some(parent) = rpath.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if report_format == "json" {
            let payload = json!({
                "mode": mode,
                "summary": {
                    "scanned_files": results.len(),
                    "files_with_errors": files_with_errors,
                    "total_errors": total_errors
                },
                "files": results.iter().map(|r| json!({
                    "file": r.rel_path,
                    "errors": r.errors
                })).collect::<Vec<_>>()
            });
            let _ = fs::write(&rpath, serde_json::to_string_pretty(&payload).unwrap());
        } else {
            let mut lines = vec![
                format!("scan-linq report | mode={mode} | scanned_files={} | files_with_errors={files_with_errors} | total_errors={total_errors}", results.len()),
                "=".repeat(80),
            ];
            for r in &results {
                if r.errors.is_empty() {
                    continue;
                }
                lines.push(format!("\nFile: {}", r.rel_path));
                for err in &r.errors {
                    lines.push(format!("  [Line {}] {}", err.line, err.msg));
                    lines.push(format!("    Code: {}", err.code));
                    lines.push(format!("    Fix:  {}", err.fix));
                }
            }
            if total_errors == 0 {
                lines.push("\nNo violations found.".to_string());
            }
            let _ = fs::write(&rpath, lines.join("\n") + "\n");
        }
    }

    println!("\n{}", "=".repeat(80));
    if !no_report {
        println!("📝 Report: {}", to_posix_rel(&root, &rpath));
    }
    if total_errors > 0 {
        println!(
            "❌ Hoàn tất! Quét {} file C#, phát hiện {total_errors} lỗi LINQ tại {files_with_errors} file.",
            results.len()
        );
        println!("💡 Vui lòng sửa các lỗi trên theo quy chuẩn backend-csharp-optimization để đảm bảo chất lượng code sạch và tối ưu RAM.");
        EXIT_FAIL
    } else {
        println!(
            "✅ Hoàn tất! Đã quét {} file C#. Không phát hiện vi phạm nào. Code của anh sạch và tối ưu hoàn hảo!",
            results.len()
        );
        EXIT_OK
    }
}

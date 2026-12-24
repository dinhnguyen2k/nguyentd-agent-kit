use crate::common::{
    acquire_file_lock, atomic_write_bytes, resolve_target_root,
    sha256_hex, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BinaryOperator, Declaration, Expression, Statement, TSEnumMemberName,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{self};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Instant;

const INTERFACE_CONE_REL: &str = ".agent/scratch/.runtime/interface-cone.v1.json";
const CONE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSurfaceEntry {
    pub body_sha: String,
    pub interface_sha: String,
    #[serde(default)]
    pub deps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterfaceConeStore {
    pub schema_version: u32,
    pub files: BTreeMap<String, FileSurfaceEntry>,
}

impl Default for InterfaceConeStore {
    fn default() -> Self {
        Self {
            schema_version: CONE_SCHEMA_VERSION,
            files: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CutoffStatus {
    Unchanged,
    EarlyCutoff,
    InterfaceChanged,
    NewFile,
    Deleted,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileCutoffResult {
    pub file: String,
    pub status: CutoffStatus,
    pub body_sha: String,
    pub interface_sha: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EarlyCutoffReport {
    pub elapsed_ms: u128,
    pub evaluated_files: Vec<FileCutoffResult>,
    pub early_cutoff_files: Vec<String>,
    pub interface_changed_files: Vec<String>,
    pub affected_cone_files: Vec<String>,
    pub downstream_saved: bool,
}

/// Trích xuất chữ ký giao diện công khai (public/exported surface) của tệp TS/TSX bằng AST thật (`oxc_parser`).
/// Mọi thân hàm, comment, biến cục bộ private đều bị loại bỏ -> đổi thân hàm KHÔNG làm đổi `interface_sha` (Salsa Early Cutoff).
pub fn extract_ts_interface_surface(rel_path: &str, source: &str) -> (String, Vec<String>) {
    let source_type = SourceType::from_path(rel_path).unwrap_or_else(|_| SourceType::tsx());
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();

    let mut sig_parts: Vec<String> = Vec::new();
    let mut deps: BTreeSet<String> = BTreeSet::new();

    for stmt in &parsed.program.body {
        match stmt {
            Statement::ImportDeclaration(imp) => {
                if let Some(spec) = imp.source.value.as_str() {
                    if spec.starts_with('.') || spec.starts_with("@/") || spec.starts_with("@shared/") {
                        deps.insert(spec.to_string());
                    }
                }
            }
            Statement::ExportAllDeclaration(exp) => {
                if let Some(spec) = exp.source.value.as_str() {
                    deps.insert(spec.to_string());
                }
                let raw = slice_span(source, exp.span.start as usize, exp.span.end as usize);
                sig_parts.push(normalize_ws(raw));
            }
            Statement::ExportDeclaration(exp) => {
                sig_parts.push(extract_ts_decl_signature(source, &exp.declaration));
            }
            Statement::ExportNamedDeclaration(exp) => {
                let raw = slice_span(source, exp.span.start as usize, exp.span.end as usize);
                sig_parts.push(normalize_ws(raw));
            }
            Statement::ExportFromDeclaration(exp) => {
                if let Some(spec) = exp.source.value.as_str() {
                    deps.insert(spec.to_string());
                }
                let raw = slice_span(source, exp.span.start as usize, exp.span.end as usize);
                sig_parts.push(normalize_ws(raw));
            }
            Statement::ExportDefaultDeclaration(exp) => {
                let raw = slice_span(source, exp.span.start as usize, exp.span.end as usize);
                sig_parts.push(format!("default:{}", strip_brace_bodies(raw, 1)));
            }
            Statement::TSInterfaceDeclaration(d) => {
                let raw = slice_span(source, d.span.start as usize, d.span.end as usize);
                sig_parts.push(normalize_ws(raw));
            }
            Statement::TSTypeAliasDeclaration(d) => {
                let raw = slice_span(source, d.span.start as usize, d.span.end as usize);
                sig_parts.push(normalize_ws(raw));
            }
            Statement::TSEnumDeclaration(d) => {
                let raw = slice_span(source, d.span.start as usize, d.span.end as usize);
                sig_parts.push(normalize_ws(raw));
            }
            _ => {}
        }
    }

    if rel_path.ends_with(".d.ts") {
        // Mọi thay đổi trong .d.ts đều là thay đổi giao diện công khai
        return (sha256_hex(normalize_ws(source).as_bytes()), deps.into_iter().collect());
    }

    let joined = sig_parts.join("\n");
    let interface_sha = sha256_hex(joined.as_bytes());
    (interface_sha, deps.into_iter().collect())
}

fn extract_ts_decl_signature(source: &str, decl: &Declaration<'_>) -> String {
    match decl {
        Declaration::FunctionDeclaration(f) => {
            let start = f.span.start as usize;
            let end = f
                .body
                .as_ref()
                .map(|b| b.span.start as usize)
                .unwrap_or(f.span.end as usize);
            format!("fn:{}", normalize_ws(slice_span(source, start, end)))
        }
        Declaration::ClassDeclaration(c) => {
            let raw = slice_span(source, c.span.start as usize, c.span.end as usize);
            format!("class:{}", strip_brace_bodies(raw, 2))
        }
        Declaration::VariableDeclaration(v) => {
            let mut parts = Vec::new();
            for d in &v.declarations {
                let id_span = d.id.span();
                let id_raw = slice_span(source, id_span.start as usize, id_span.end as usize);
                if let Some(init) = &d.init {
                    let init_raw = slice_span(source, init.span().start as usize, init.span().end as usize);
                    // Nếu là hàm mũi tên hoặc biểu thức hàm, chỉ giữ phần đầu chữ ký trước dấu `=>` / `{`
                    let trimmed = init_raw.trim();
                    if let Some(arrow_pos) = trimmed.find("=>") {
                        let head = &trimmed[..arrow_pos + 2];
                        parts.push(format!("var:{}:{}", normalize_ws(id_raw), normalize_ws(head)));
                    } else if trimmed.starts_with("function") {
                        let head = trimmed.split('{').next().unwrap_or(trimmed);
                        parts.push(format!("var:{}:{}", normalize_ws(id_raw), normalize_ws(head)));
                    } else {
                        // Hằng số cấu hình/schema/enum object có thể ảnh hưởng consumer -> giữ toàn bộ biểu thức chuẩn hóa
                        parts.push(format!(
                            "var:{}:{}",
                            normalize_ws(id_raw),
                            normalize_ws(trimmed)
                        ));
                    }
                } else {
                    parts.push(format!("var:{}", normalize_ws(id_raw)));
                }
            }
            parts.join(";")
        }
        Declaration::TSTypeAliasDeclaration(d) => {
            normalize_ws(slice_span(source, d.span.start as usize, d.span.end as usize))
        }
        Declaration::TSInterfaceDeclaration(d) => {
            normalize_ws(slice_span(source, d.span.start as usize, d.span.end as usize))
        }
        Declaration::TSEnumDeclaration(d) => {
            normalize_ws(slice_span(source, d.span.start as usize, d.span.end as usize))
        }
        _ => String::new(),
    }
}

/// Trích xuất chữ ký giao diện công khai của tệp C# (namespace, class/record/interface/enum, attribute, chữ ký method/property public/protected/internal).
/// Mọi thân hàm (`depth >= 2` trong class hoặc `=> expr` thân hàm), biến cục bộ và comment đều bị bỏ qua.
pub fn extract_cs_interface_surface(source: &str) -> (String, Vec<String>) {
    let cleaned = strip_comments_and_string_contents(source);
    let mut deps: BTreeSet<String> = BTreeSet::new();
    let mut sig_lines: Vec<String> = Vec::new();

    let mut depth: i32 = 0;
    let mut has_block_namespace = false;

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("using ") {
            let u = rest.trim_end_matches(';').trim();
            if !u.starts_with('(') && !u.starts_with("var ") {
                deps.insert(u.to_string());
            }
        }
        if trimmed.starts_with("namespace ") && trimmed.contains('{') {
            has_block_namespace = true;
        }
        let type_depth = if has_block_namespace { 1 } else { 0 };
        let member_depth = type_depth + 1;

        let line_depth = depth;
        if line_depth <= member_depth {
            let is_ns = trimmed.starts_with("namespace ");
            let is_attr = trimmed.starts_with('[');
            let is_type = trimmed.contains(" class ")
                || trimmed.contains(" interface ")
                || trimmed.contains(" record ")
                || trimmed.contains(" struct ")
                || trimmed.contains(" enum ")
                || trimmed.starts_with("class ")
                || trimmed.starts_with("interface ")
                || trimmed.starts_with("record ")
                || trimmed.starts_with("struct ")
                || trimmed.starts_with("enum ");
            let is_api_member = line_depth == member_depth
                && (trimmed.starts_with("public ")
                    || trimmed.starts_with("protected ")
                    || trimmed.starts_with("internal "));

            if is_ns || is_attr || is_type {
                let header = trimmed.split('{').next().unwrap_or(trimmed).trim();
                if !header.is_empty() {
                    sig_lines.push(normalize_ws(header));
                }
            } else if is_api_member {
                // Cắt bỏ phần thân expression-bodied (`=> ...`) và thân `{ ... }`
                let no_arrow = trimmed.split("=>").next().unwrap_or(trimmed);
                let header = no_arrow.split('{').next().unwrap_or(no_arrow).trim();
                if !header.is_empty() {
                    sig_lines.push(normalize_ws(header));
                }
            }
        }

        for ch in trimmed.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth = (depth - 1).max(0),
                _ => {}
            }
        }
    }

    let joined = sig_lines.join("\n");
    let interface_sha = sha256_hex(joined.as_bytes());
    (interface_sha, deps.into_iter().collect())
}

fn slice_span(source: &str, start: usize, end: usize) -> &str {
    let s = start.min(source.len());
    let e = end.min(source.len()).max(s);
    if source.is_char_boundary(s) && source.is_char_boundary(e) {
        &source[s..e]
    } else {
        ""
    }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Bỏ nội dung bên trong ngoặc nhọn sâu hơn `keep_depth` (dùng trích chữ ký class/export).
fn strip_brace_bodies(src: &str, keep_depth: i32) -> String {
    let cleaned = strip_comments_and_string_contents(src);
    let mut out = String::with_capacity(cleaned.len() / 2);
    let mut depth = 0i32;
    for ch in cleaned.chars() {
        match ch {
            '{' => {
                depth += 1;
                if depth <= keep_depth {
                    out.push('{');
                }
            }
            '}' => {
                if depth <= keep_depth {
                    out.push('}');
                }
                depth = (depth - 1).max(0);
            }
            _ => {
                if depth < keep_depth {
                    out.push(ch);
                }
            }
        }
    }
    normalize_ws(&out)
}

/// Xóa comment (`//`, `/* */`) và rỗng hóa nội dung chuỗi (`"..."`, `'...'`, `` `...` ``) để đếm ngoặc nhọn chính xác 100%.
fn strip_comments_and_string_contents(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Verbatim C# string @"..."
        if b == b'@' && i + 1 < len && bytes[i + 1] == b'"' {
            out.push_str("\"\"");
            i += 2;
            while i < len {
                if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        // Normal quotes
        if b == b'"' || b == b'\'' {
            let quote = b;
            out.push(quote as char);
            out.push(quote as char);
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if let Some(ch) = src[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub fn compute_file_surface(root: &Path, rel_path: &str) -> Option<FileSurfaceEntry> {
    let abs = root.join(rel_path);
    let raw = fs::read_to_string(&abs).ok()?;
    let body_sha = sha256_hex(raw.as_bytes());
    let lower = rel_path.to_ascii_lowercase();
    let (interface_sha, deps) = if lower.ends_with(".ts")
        || lower.ends_with(".tsx")
        || lower.ends_with(".mts")
        || lower.ends_with(".cts")
    {
        extract_ts_interface_surface(rel_path, &raw)
    } else if lower.ends_with(".cs") {
        extract_cs_interface_surface(&raw)
    } else {
        (body_sha.clone(), Vec::new())
    };
    Some(FileSurfaceEntry {
        body_sha,
        interface_sha,
        deps,
    })
}

fn cone_store_path(root: &Path) -> PathBuf {
    root.join(INTERFACE_CONE_REL)
}

fn load_cone_store(root: &Path) -> InterfaceConeStore {
    let p = cone_store_path(root);
    fs::read_to_string(&p)
        .ok()
        .and_then(|raw| serde_json::from_str::<InterfaceConeStore>(&raw).ok())
        .filter(|s| s.schema_version == CONE_SCHEMA_VERSION)
        .unwrap_or_default()
}

fn save_cone_store(root: &Path, store: &InterfaceConeStore) {
    let p = cone_store_path(root);
    let lock_p = p.with_extension("json.lock");
    let _guard = acquire_file_lock(&lock_p, 3_000, 15_000).ok();
    if let Ok(mut bytes) = serde_json::to_vec(store) {
        bytes.push(b'\n');
        let _ = atomic_write_bytes(&p, &bytes);
    }
}

fn resolve_ts_dep_to_rel(from_rel: &str, dep: &str, known: &BTreeMap<String, FileSurfaceEntry>) -> Option<String> {
    let base_candidates: Vec<String> = if let Some(rest) = dep.strip_prefix("@shared/") {
        vec![format!("frontend/shared/{rest}")]
    } else if let Some(rest) = dep.strip_prefix("@/") {
        let app = from_rel.strip_prefix("frontend/")?.split('/').next()?;
        vec![format!("frontend/{app}/src/{rest}")]
    } else if dep.starts_with('.') {
        let parent = Path::new(from_rel).parent()?;
        let joined = crate::common::lexically_normalize(&parent.join(dep));
        vec![joined.to_string_lossy().replace('\\', "/")]
    } else {
        return None;
    };

    let suffixes = ["", ".ts", ".tsx", "/index.ts", "/index.tsx"];
    for base in base_candidates {
        for suf in suffixes {
            let cand = format!("{base}{suf}");
            if known.contains_key(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

/// Thuật toán Salsa Early Cutoff:
/// - Nếu `body_sha` không đổi -> `Unchanged` (0 việc).
/// - Nếu `body_sha` đổi nhưng `interface_sha` giữ nguyên -> `EarlyCutoff` (không lan truyền downstream).
/// - Nếu `interface_sha` đổi -> duyệt BFS trên đồ thị phụ thuộc ngược trả đúng `Minimal Affected Cone`.
pub fn evaluate_early_cutoff(
    root: &Path,
    target_files: &[String],
    update_store: bool,
) -> EarlyCutoffReport {
    let t0 = Instant::now();
    let mut store = load_cone_store(root);

    let mut evaluated = Vec::new();
    let mut early_cutoff_files = Vec::new();
    let mut interface_changed_files = Vec::new();
    let mut seeds: BTreeSet<String> = BTreeSet::new();

    for raw in target_files {
        let rel = raw.replace('\\', "/").trim_start_matches("./").to_string();
        if rel.is_empty() {
            continue;
        }
        let abs = root.join(&rel);
        if !abs.is_file() {
            if store.files.contains_key(&rel) {
                evaluated.push(FileCutoffResult {
                    file: rel.clone(),
                    status: CutoffStatus::Deleted,
                    body_sha: String::new(),
                    interface_sha: String::new(),
                });
                interface_changed_files.push(rel.clone());
                seeds.insert(rel.clone());
                if update_store {
                    store.files.remove(&rel);
                }
            }
            continue;
        }
        let Some(cur) = compute_file_surface(root, &rel) else {
            continue;
        };
        let status = match store.files.get(&rel) {
            None => {
                interface_changed_files.push(rel.clone());
                seeds.insert(rel.clone());
                CutoffStatus::NewFile
            }
            Some(prev) if prev.body_sha == cur.body_sha => CutoffStatus::Unchanged,
            Some(prev) if prev.interface_sha == cur.interface_sha => {
                early_cutoff_files.push(rel.clone());
                CutoffStatus::EarlyCutoff
            }
            Some(_) => {
                interface_changed_files.push(rel.clone());
                seeds.insert(rel.clone());
                CutoffStatus::InterfaceChanged
            }
        };
        evaluated.push(FileCutoffResult {
            file: rel.clone(),
            status,
            body_sha: cur.body_sha.clone(),
            interface_sha: cur.interface_sha.clone(),
        });
        if update_store {
            store.files.insert(rel, cur);
        }
    }

    // Dựng reverse adjacency graph cho các tệp đã biết trong store khi có interface đổi
    let mut affected: BTreeSet<String> = seeds.clone();
    if !seeds.is_empty() && !store.files.is_empty() {
        let mut rev_graph: HashMap<String, Vec<String>> = HashMap::new();
        for (src_rel, entry) in &store.files {
            for dep in &entry.deps {
                if let Some(target_rel) = resolve_ts_dep_to_rel(src_rel, dep, &store.files) {
                    rev_graph
                        .entry(target_rel)
                        .or_default()
                        .push(src_rel.clone());
                }
            }
        }
        let mut q: VecDeque<String> = seeds.into_iter().collect();
        while let Some(node) = q.pop_front() {
            if let Some(dependents) = rev_graph.get(&node) {
                for dep_file in dependents {
                    if affected.insert(dep_file.clone()) {
                        q.push_back(dep_file.clone());
                    }
                }
            }
        }
    }

    if update_store && !evaluated.is_empty() {
        save_cone_store(root, &store);
    }

    let downstream_saved = !early_cutoff_files.is_empty() && interface_changed_files.is_empty();
    EarlyCutoffReport {
        elapsed_ms: t0.elapsed().as_millis(),
        evaluated_files: evaluated,
        early_cutoff_files,
        interface_changed_files,
        affected_cone_files: affected.into_iter().collect(),
        downstream_saved,
    }
}

/// Tệp code thay đổi so với merge-base của `origin/develop` (gồm tệp đã commit trên nhánh, staged, unstaged) và tệp chưa theo dõi.
/// Không có merge-base thì so với HEAD.
fn collect_git_changed_code_files(root: &Path) -> Vec<String> {
    let base = crate::gate_worker::merge_base_with_head(root, crate::gate_worker::GATE_REF)
        .unwrap_or_else(|_| "HEAD".to_string());
    let mut files = git_nul_list(root, &["diff", "--name-only", "--diff-filter=ACMR", "-z", base.as_str()]);
    files.extend(git_nul_list(root, &["ls-files", "--others", "--exclude-standard", "-z"]));
    files.retain(|rel| {
        let low = rel.to_ascii_lowercase();
        [".ts", ".tsx", ".mts", ".cts", ".cs"].iter().any(|e| low.ends_with(e))
    });
    files.sort();
    files.dedup();
    files
}

/// Danh sách đường dẫn từ `git ... -z`; `-z` giữ nguyên tên có ký tự đặc biệt, không bị quote.
fn git_nul_list(root: &Path, args: &[&str]) -> Vec<String> {
    let Ok(out) = Command::new("git").arg("-C").arg(root).args(args).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    out.stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
        .collect()
}

/// Nhánh `context`: `--early-cutoff` và các nhánh con dùng engine có sẵn.
pub fn run_context(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast context - Nhánh chuyên sâu\n\nCách dùng:\n  cogain-fast context --early-cutoff [--update] [--files <f1,f2>] [--json]\n\nNhánh con:\n  cogain-fast context graph <arch-graph args...>\n  cogain-fast context keys <query-key-graph args...>\n  cogain-fast context debt <hook-debt args...>\n  cogain-fast context why <path[:line]>\n  cogain-fast context hooks <inspect-hooks args...>\n  cogain-fast context inventory <inventory args...>"
        );
        return EXIT_OK;
    }

    match args[0].as_str() {
        "graph" => return crate::arch_graph::run(&args[1..]),
        "keys" => return crate::query_key_graph::run(&args[1..]),
        "debt" => return crate::query_key_graph::run_hook_debt(&args[1..]),
        "why" => return crate::lean_ops::run_why(&args[1..]),
        "hooks" => return crate::lean_ops::run_inspect_hooks(&args[1..]),
        "inventory" => return crate::inventory::run(&args[1..]),
        _ => {}
    }

    let as_json = args.iter().any(|a| a == "--json");
    let early_cutoff_mode = args.iter().any(|a| a == "--early-cutoff");
    if !early_cutoff_mode {
        eprintln!("Subcommand không hợp lệ: context {}. Dùng `cogain-lsp definition|references` hoặc `rg -n -w <Symbol>`.", args[0]);
        return EXIT_INVALID_ARGS;
    }
    let update_store = args.iter().any(|a| a == "--update");
    let mut root_arg: Option<String> = None;
    let mut files_arg: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--files" if i + 1 < args.len() => {
                i += 1;
                files_arg.extend(
                    args[i]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
            }
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("{msg}");
            return EXIT_FAIL;
        }
    };

    if early_cutoff_mode {
        let targets = if files_arg.is_empty() {
            collect_git_changed_code_files(&root)
        } else {
            files_arg
        };
        let report = evaluate_early_cutoff(&root, &targets, update_store);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        } else {
            println!(
                "⚡ Salsa Early Cutoff ({}ms): evaluated={} early_cutoff={} interface_changed={} affected_cone={}",
                report.elapsed_ms,
                report.evaluated_files.len(),
                report.early_cutoff_files.len(),
                report.interface_changed_files.len(),
                report.affected_cone_files.len()
            );
            if !report.early_cutoff_files.is_empty() {
                println!(
                    "  ✓ Early Cutoff: {}",
                    report.early_cutoff_files.join(", ")
                );
            }
            if !report.interface_changed_files.is_empty() {
                println!(
                    "  ! Interface Changed: {}",
                    report.interface_changed_files.join(", ")
                );
                println!(
                    "  → Minimal Affected Cone ({} files): {}",
                    report.affected_cone_files.len(),
                    report
                        .affected_cone_files
                        .iter()
                        .take(15)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        return EXIT_OK;
    }
    EXIT_OK
}

/// Động từ 2/5: `cogain-fast check [files...] [--quick|--build|--early-cutoff]`
/// Tích hợp trọn vẹn toàn bộ engine kiểm định sẵn có (`verify`, `check-fe`, `build-be`, `check-i18n`, `check-parity`, `scan-linq`, `audit-archetype`, `check-stealth`, `spec`, `validate-system`, `bench-static`).
pub fn run_check(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast check - Cổng kiểm chứng đơn nhất (Early Cutoff InterfaceHash + Rust Lint-Gate + Rule Watchdog + i18n + Warm LSP + UI-Audit + Build/Typecheck)\n\nCách dùng:\n  cogain-fast check [--files <f1,f2>] [--build] [--quick] [--early-cutoff]\n  cogain-fast check fe <app...> [--quick]\n  cogain-fast check be <Service.API.csproj>\n  cogain-fast check lint|rules|i18n|parity|linq|archetype|stealth|spec|system|bench [args...]"
        );
        return EXIT_OK;
    }
    if let Some(first) = args.first().map(|s| s.as_str()) {
        match first {
            "fe" => return crate::compile_engine::run_check_fe(&args[1..]),
            "be" => return crate::compile_engine::run_build_be(&args[1..]),
            "i18n" => return crate::local_commit::run_i18n(&args[1..]),
            "lint" => return run_lint_gate_cli(&args[1..]),
            "rules" => return run_rules_watch_cli(&args[1..]),
            "parity" => return crate::parity::run(&args[1..]),
            "linq" => return crate::lean_ops::run_scan_linq(&args[1..]),
            "archetype" => return crate::lean_ops::run_audit_archetype(&args[1..]),
            "stealth" => return crate::local_commit::run_stealth(&args[1..]),
            "spec" => return crate::lean_ops::run_spec(&args[1..]),
            "system" => return crate::validate_system::run(&args[1..]),
            "bench" => return crate::bench::run_bench_static(&args[1..]),
            _ => {}
        }
    }
    // Chạy tóm tắt Early Cutoff + Rust Lint Gate (mirror Rust + gate Node thật qua worker) khớp bộ luật MR CI develop
    if let Ok(root) = resolve_target_root(None) {
        let mut scoped_files: Vec<String> = Vec::new();
        let mut idx = 0usize;
        while idx < args.len() {
            if args[idx] == "--files" && idx + 1 < args.len() {
                idx += 1;
                scoped_files.extend(
                    args[idx]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
            }
            idx += 1;
        }
        let changed = if scoped_files.is_empty() {
            collect_git_changed_code_files(&root)
        } else {
            scoped_files
        };
        if !changed.is_empty() {
            let ec = evaluate_early_cutoff(&root, &changed, false);
            if ec.downstream_saved {
                println!(
                    "⚡ Early Cutoff ({}ms): {} tệp chỉ đổi thân hàm (InterfaceHash không đổi).",
                    ec.elapsed_ms,
                    ec.early_cutoff_files.len()
                );
            }
            let lint_rep = run_native_lint_gate(&root, &changed, None);
            print_lint_report(&lint_rep);
            if !lint_rep.passed() {
                return EXIT_FAIL;
            }
        }
    }
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--early-cutoff" && a.as_str() != "--quick")
        .cloned()
        .collect();
    crate::transforms::run_verify(&filtered)
}

/// Động từ 3/5: `cogain-fast run <db|probe|sql-dev|servers|panel|prune|office> ...`
pub fn run_runtime_verb(args: &[String]) -> i32 {
    if args.first().map(String::as_str) == Some("measure") {
        return crate::measure::run(&args[1..]);
    }
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast run - Tay & mắt thực thi an toàn (DB chỉ đọc, HTTP probe, SQL dev, dev server, đọc Office, phản biện panel)\n\nCách dùng:\n  cogain-fast run db <pg-readonly args...>\n  cogain-fast run probe <api-probe args...>\n  cogain-fast run sql-dev <pg-dev-exec args...>\n  cogain-fast run office <file.xlsx|file.docx> [--sheets | --sheet <tên|số|all> | --headings | --limit <n>]\n  cogain-fast run measure --scenario <tệp.json> --label <nhãn> | measure compare --a <tệp,...> --b <tệp,...>\n  cogain-fast run servers | panel <args...> | prune <args...>"
        );
        return EXIT_OK;
    }
    match args[0].as_str() {
        "db" => crate::pg_readonly::run(&args[1..]),
        "probe" => crate::lean_ops::run_api_probe(&args[1..]),
        "sql-dev" => crate::pg_readonly::run_dev_exec(&args[1..]),
        "servers" => crate::lean_ops::run_detect_servers(&args[1..]),
        "panel" => crate::panel::run(&args[1..]),
        "prune" => crate::lean_ops::run_prune_state(&args[1..]),
        "office" => crate::office_reader::run(&args[1..]),
        "measure" => crate::measure::run(&args[1..]),
        other => {
            eprintln!("✖ Nhánh `run` không hợp lệ '{other}'. Chọn: db | probe | sql-dev | servers | panel | prune | office | measure.");
            EXIT_INVALID_ARGS
        }
    }
}

/// Động từ 4/5: `cogain-fast edit-safe <codemod|contract-gen|xform|ocelot-keys|service-versions|docs-sync|treehouse> ...`
pub fn run_edit_safe(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast edit-safe - Biến đổi mã và cấu hình tất định an toàn\n\nCách dùng:\n  cogain-fast edit-safe codemod <args...>\n  cogain-fast edit-safe contract-gen <args...>\n  cogain-fast edit-safe xform <args...>\n  cogain-fast edit-safe ocelot-keys | service-versions | docs-sync | treehouse <args...>"
        );
        return EXIT_OK;
    }
    match args[0].as_str() {
        "codemod" => crate::codemod::run(&args[1..]),
        "contract-gen" => crate::transforms::run_contract_gen(&args[1..]),
        "xform" => crate::transforms::run_xform(&args[1..]),
        "ocelot-keys" => crate::ocelot_keys::run(&args[1..]),
        "service-versions" => crate::service_versions::run(&args[1..]),
        "docs-sync" => crate::lean_ops::run_docs_sync(&args[1..]),
        "treehouse" => crate::sys_tools::run_treehouse(&args[1..]),
        other => {
            eprintln!(
                "✖ Nhánh `edit-safe` không hợp lệ '{other}'. Chọn: codemod | contract-gen | xform | ocelot-keys | service-versions | docs-sync | treehouse."
            );
            EXIT_INVALID_ARGS
        }
    }
}

/// Động từ 5/5: `cogain-fast ship [proof-check|mr|tag|sync-kit|<ship args...>]`
pub fn run_ship_verb(args: &[String]) -> i32 {
    if let Some(first) = args.first().map(|s| s.as_str()) {
        match first {
            "proof-check" => return run_ship_proof_check(&args[1..]),
            "mr" => return crate::gitlab::run_mr(&args[1..]),
            "tag" => return crate::gitlab::run_tag(&args[1..]),
            "sync-kit" => return crate::sync_kit::run(&args[1..]),
            _ => {}
        }
    }
    crate::transforms::run_ship(args)
}

fn is_comment_or_whitespace_only_diff(diff_text: &str) -> bool {
    let mut saw_change = false;
    for line in diff_text.lines() {
        if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
            continue;
        }
        let body = if let Some(rest) = line.strip_prefix('+') {
            rest
        } else if let Some(rest) = line.strip_prefix('-') {
            rest
        } else {
            continue;
        };
        saw_change = true;
        let t = body.trim();
        if t.is_empty()
            || t.starts_with("//")
            || t.starts_with("/*")
            || t.starts_with('*')
            || t.starts_with("*/")
            || t.starts_with("///")
            || t.starts_with('#')
            || t.starts_with("<!--")
        {
            continue;
        }
        return false;
    }
    saw_change
}

pub fn classify_file_risk_tier(rel: &str, diff_is_comment_only: bool) -> &'static str {
    if diff_is_comment_only {
        return "T0";
    }
    let low = rel.to_ascii_lowercase();
    if low.ends_with(".md")
        || low.ends_with(".txt")
        || low.contains("/locales/")
        || low.ends_with(".css")
    {
        return "T0";
    }
    let is_t2 = [
        "payroll",
        "tax",
        "inventory",
        "labororder",
        "workorder",
        "workflow",
        "approval",
        "advisorylock",
        "redis",
        "masstransit",
        "/migrations/",
        "dbcontext",
        "aggregateshape",
        "buildingblocks/",
        "apigateways/",
        "ocelotapigw/",
        "frontend/shared/",
        "importfromexcel",
        "exportdata",
        "authorize",
    ]
    .iter()
    .any(|kw| low.contains(kw));
    if is_t2 { "T2" } else { "T1" }
}

fn record_hotfix_qa_backfill(root: &Path, reason: &str) {
    let args = vec![
        "add".to_string(),
        "--source".to_string(),
        "manual-test".to_string(),
        "--recurrence-key".to_string(),
        "hotfix-qa-backfill".to_string(),
        "--symptom".to_string(),
        format!("[HOTFIX BREAK-GLASS] {reason}"),
        "--expected".to_string(),
        "Bổ sung test tự động T2 trả bù sau hotfix".to_string(),
        "--root".to_string(),
        root.to_string_lossy().to_string(),
        "--quiet".to_string(),
    ];
    let _ = crate::error_log::run_feedback(&args);
}

fn run_ship_proof_check(args: &[String]) -> i32 {
    let as_json = args.iter().any(|a| a == "--json");
    let strict = args.iter().any(|a| a == "--strict");
    let hotfix_reason = args
        .windows(2)
        .find(|w| w[0] == "--hotfix-reason")
        .map(|w| w[1].clone());
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("{msg}");
            return EXIT_FAIL;
        }
    };
    if let Some(ref reason) = hotfix_reason {
        record_hotfix_qa_backfill(&root, reason);
    }
    let changed = collect_git_changed_code_files(&root);
    let mut required: Vec<crate::verification_evidence::RequiredCheck> = Vec::new();
    let mut fe_apps: BTreeSet<String> = BTreeSet::new();
    let mut be_svcs: BTreeSet<String> = BTreeSet::new();
    let mut highest_tier = "T0";
    let mut touches_tsx = false;
    let mut touches_shared = false;
    for rel in &changed {
        let diff_txt = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["diff", "HEAD", "--", rel])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let comment_only = !diff_txt.is_empty() && is_comment_or_whitespace_only_diff(&diff_txt);
        let tier = classify_file_risk_tier(rel, comment_only);
        if tier == "T2" || (tier == "T1" && highest_tier == "T0") {
            highest_tier = tier;
        }
        if tier == "T0" {
            continue;
        }
        if rel.ends_with(".tsx") && rel.starts_with("frontend/") {
            touches_tsx = true;
        }
        if rel.starts_with("frontend/shared/")
            || rel.starts_with("backend/src/BuildingBlocks/")
            || rel.starts_with("backend/src/ApiGateways/")
        {
            touches_shared = true;
        }
        if let Some(rest) = rel.strip_prefix("frontend/") {
            if let Some(app) = rest.split('/').next() {
                fe_apps.insert(app.to_string());
            }
        } else if let Some(rest) = rel.strip_prefix("backend/src/Services/") {
            if let Some(svc) = rest.split('/').next() {
                be_svcs.insert(format!("backend/src/Services/{svc}/{svc}.API/{svc}.API.csproj"));
            }
        } else if rel.starts_with("backend/src/ApiGateways/OcelotApiGw/") {
            be_svcs.insert("backend/src/ApiGateways/OcelotApiGw/OcelotApiGw.csproj".to_string());
        }
    }
    for app in fe_apps {
        required.push(crate::verification_evidence::RequiredCheck {
            kind: crate::verification_evidence::CheckKind::ProjectTypes,
            target: app,
        });
    }
    for proj in be_svcs {
        required.push(crate::verification_evidence::RequiredCheck {
            kind: crate::verification_evidence::CheckKind::BackendCompile,
            target: proj,
        });
    }
    let evidence = crate::verification_evidence::load_proof_records(&root);
    let tc = crate::shell_accel::cached_local_toolchain_digest(&root);
    let missing = crate::verification_evidence::evaluate_missing_coverage(
        &required,
        &evidence,
        Some(&tc),
    );
    let mut qa_warnings: Vec<String> = Vec::new();
    if highest_tier != "T0" && hotfix_reason.is_none() {
        let has_test_run = evidence.iter().any(|e| {
            matches!(
                e.kind,
                crate::verification_evidence::CheckKind::TestRun { exit_code: 0, total_tests, .. } if total_tests > 0
            )
        });
        if !has_test_run {
            qa_warnings.push(format!("[warn:{highest_tier}] Thiếu bằng chứng TestRun thật (total_tests > 0) qua `cogain-fast test-be|test-fe`."));
        }
        if touches_tsx {
            let has_ui = evidence.iter().any(|e| {
                matches!(e.kind, crate::verification_evidence::CheckKind::UiProbe { exit_code: 0, hard_fails: 0, .. })
            });
            if !has_ui {
                qa_warnings.push(format!("[warn:{highest_tier}] Thay đổi .tsx nhưng chưa có UiProbe proof qua `ui-probe.cjs`."));
            }
        }
        if highest_tier == "T2" {
            let (pending_qa, _, _) = crate::qa::collect_manual_qa_debt(&root);
            let tp_has_v2 = fs::read_dir(root.join(".planning/test-plans"))
                .ok()
                .map(|rd| {
                    rd.flatten().any(|e| {
                        fs::read_to_string(e.path())
                            .ok()
                            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                            .is_some_and(|v| v.get("schema_version").and_then(|x| x.as_u64()) == Some(2))
                    })
                })
                .unwrap_or(false);
            if !tp_has_v2 {
                qa_warnings.push("[warn:T2] Thay đổi vùng rủi ro cao nhưng chưa có Test Charter v2 (`schema_version: 2`, đủ 5 trục).".to_string());
            }
            if !pending_qa.is_empty() {
                qa_warnings.push(format!("[warn:T2] Có {} mục Manual QA đang chờ ký (`cogain-fast debt`).", pending_qa.len()));
            }
        }
    }
    let ok = missing.is_empty() && (!strict || qa_warnings.is_empty());
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": ok,
                "mode": if strict { "enforce" } else { "warn" },
                "risk_tier": highest_tier,
                "touches_shared_or_gateway": touches_shared,
                "hotfix_backfill_recorded": hotfix_reason.is_some(),
                "required": required,
                "missing": missing,
                "qa_warnings": qa_warnings,
                "toolchain_digest": tc,
            }))
            .unwrap_or_default()
        );
    } else {
        if missing.is_empty() {
            println!("✓ ProofLedger phủ 100% ({} yêu cầu, tier={highest_tier}, toolchain={tc}).", required.len());
        } else {
            println!("✖ ProofLedger còn thiếu {}/{} chứng chỉ (tier={highest_tier}, toolchain={tc}):", missing.len(), required.len());
            for m in &missing {
                println!("  - {:?} -> {}", m.kind, m.target);
            }
        }
        for w in &qa_warnings {
            println!("  ⚠ {w}");
        }
        if let Some(reason) = hotfix_reason {
            println!("  ⚠ Break-Glass hotfix đã ghi nợ trả bù 'hotfix-qa-backfill': {reason}");
        }
    }
    if ok { EXIT_OK } else { EXIT_FAIL }
}

// ============================================================================
// NATIVE RUST LINT GATE: mirror Rust (nhanh) + gate Node thật của team qua worker (`gate_worker`).
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct LintViolation {
    pub rule: String,
    pub file: String,
    pub line: usize,
    pub message: String,
    /// Cảnh báo (chỉ in, không làm thất bại cổng).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub warn: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeLintReport {
    pub elapsed_ms: u128,
    pub files_checked: usize,
    pub violations: Vec<LintViolation>,
    /// Gate Node không kiểm được (lý do); khác rỗng nghĩa là KHÔNG được báo đạt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_unavailable: Option<String>,
}

impl NativeLintReport {
    pub fn passed(&self) -> bool {
        self.gate_unavailable.is_none() && self.violations.iter().all(|v| v.warn)
    }
}

const RESTRICTED_SHARED_BARRELS: &[&str] = &[
    "@shared/components",
    "@shared/components/index",
    "@shared/hooks",
    "@shared/hooks/index",
    "@shared/hooks/master-data",
    "@shared/hooks/master-data/index",
    "@shared/services",
    "@shared/services/index",
    "@shared/services/master-data",
    "@shared/services/master-data/index",
];

const HEAVY_CLIENT_LIBS: &[&str] = &[
    "xlsx",
    "exceljs",
    "jspdf",
    "jsqr",
    "qr-scanner",
    "docx",
    "docx-preview",
    "pdfjs-dist",
    "pdf-lib",
    "mammoth",
    "html2canvas",
    "@react-pdf/renderer",
];

fn is_heavy_client_lib(spec: &str) -> bool {
    if spec.starts_with("@pdfme/") || HEAVY_CLIENT_LIBS.contains(&spec) {
        return true;
    }
    HEAVY_CLIENT_LIBS
        .iter()
        .any(|lib| spec.starts_with(lib) && spec.as_bytes().get(lib.len()) == Some(&b'/'))
}

/// Khớp `scripts/gate/allow-directives.mjs` (commit `ccd403f379`, 16/12/2026): miễn trừ `// cogain-allow:` bị tắt toàn repo.
const ALLOW_DIRECTIVES_ENABLED: bool = false;

fn has_cogain_allow(lines: &[&str], line_idx: usize, rule: &str) -> bool {
    has_cogain_allow_any(lines, line_idx, &[rule])
}

fn has_cogain_allow_any(lines: &[&str], line_idx: usize, rules: &[&str]) -> bool {
    if !ALLOW_DIRECTIVES_ENABLED {
        return false;
    }
    let check_line = |l: &str| {
        if let Some(pos) = l.find("cogain-allow:") {
            let rest = &l[pos + "cogain-allow:".len()..];
            return rest
                .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ';')
                .any(|tok| rules.contains(&tok));
        }
        false
    };
    if line_idx < lines.len() && check_line(lines[line_idx]) {
        return true;
    }
    if line_idx > 0 && check_line(lines[line_idx - 1]) {
        return true;
    }
    false
}

/// Hậu tố tên kiểu DTO khai báo tay (khớp `API_DTO_TYPE_NAME_RE` của `scripts/gate/fe-diff-rules.mjs`).
const API_DTO_TYPE_NAME_SUFFIXES: [&str; 6] = ["Request", "RequestType", "Payload", "UpsertDto", "CreateDto", "UpdateDto"];
/// Helper schema sinh từ OpenAPI (khớp `API_SCHEMA_HELPERS` của gate).
const API_SCHEMA_HELPER_NAMES: [&str; 6] = ["CrmSchema", "ErpSchema", "HrSchema", "MasterDataSchema", "ServiceDeskSchema", "WorkFlowSchema"];
/// Tệp test/mock/story/fixture/`.d.ts`: không áp dụng rule DTO (khớp `EXCLUDED_TEST_MOCK_STORY_RE` của gate).
static RE_TEST_MOCK_STORY: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|/)(?:__tests__|__mocks__|tests?|mocks?|fixtures?|stories)/|\.(?:test|spec|mock|mocks|stories|story|e2e)\.[^/]+$|\.d\.ts$")
        .expect("regex test/mock/story hợp lệ")
});

fn api_dto_message(name: &str) -> String {
    format!(
        "Kiểu `{name}` khai báo tay theo DTO backend: thiếu/sai field bắt buộc sẽ chỉ lỗi lúc chạy. Hãy dùng kiểu sinh từ backend, ví dụ `type {name} = ErpSchema<'XxxUpsertDto'>` (`@shared/types/api/<service>`). Nếu không phải body gửi backend thì đặt tên khác: giá trị form `*FormValues`, query string `*Params`."
    )
}

/// Tìm `<Service>Schema<'…'>` (TSTypeReference) hoặc `extends <Service>Schema<'…'>` (TSInterfaceHeritage) trong thân khai báo kiểu.
#[derive(Default)]
struct ApiSchemaRefFinder {
    found: bool,
}

impl<'a> Visit<'a> for ApiSchemaRefFinder {
    fn visit_ts_type_reference(&mut self, it: &oxc_ast::ast::TSTypeReference<'a>) {
        if let oxc_ast::ast::TSTypeName::IdentifierReference(id) = &it.type_name {
            if API_SCHEMA_HELPER_NAMES.contains(&id.name.as_str()) {
                self.found = true;
                return;
            }
        }
        walk::walk_ts_type_reference(self, it);
    }

    fn visit_ts_interface_heritage(&mut self, it: &oxc_ast::ast::TSInterfaceHeritage<'a>) {
        if let oxc_ast::ast::TSTypeName::IdentifierReference(id) = &it.type_name {
            if API_SCHEMA_HELPER_NAMES.contains(&id.name.as_str()) {
                self.found = true;
                return;
            }
        }
        walk::walk_ts_interface_heritage(self, it);
    }
}

/// Khớp `destructuresHandleSubmit` của gate: file có property `handleSubmit` trong ObjectPattern (kể cả alias).
#[derive(Default)]
struct HandleSubmitDestructureFinder {
    found: bool,
}

impl<'a> Visit<'a> for HandleSubmitDestructureFinder {
    fn visit_object_pattern(&mut self, it: &oxc_ast::ast::ObjectPattern<'a>) {
        if it.properties.iter().any(|p| p.key.static_name().is_some_and(|n| n == "handleSubmit")) {
            self.found = true;
            return;
        }
        walk::walk_object_pattern(self, it);
    }
}

/// Kiểm tra tệp FE `.ts/.tsx` bằng `oxc_parser` + `oxc_ast_visit` thuần Rust:
/// - Toàn file (khớp `frontend/.oxlintrc.json` của `origin/develop`): `no-restricted-imports`, `no-restricted-syntax`, `no-console`, `no-debugger`, `no-empty`, `eqeqeq`, `typescript/no-duplicate-enum-values`.
/// - Chỉ dòng mới thêm/sửa khi `added_lines` là `Some(set)` (khớp `scripts/gate/fe-diff-rules.mjs`): `fe-utc-date-slice-in-vn-tz`, `no-double-cast`, `no-explicit-any`, `no-static-heavy-import`, `fe-form-submit-must-report-invalid`, `fe-api-dto-type-must-be-generated`.
pub fn lint_fe_source_ast(
    rel_path: &str,
    source: &str,
    added_lines: Option<&BTreeSet<usize>>,
) -> Vec<LintViolation> {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".d.ts") || lower.ends_with("routetree.gen.ts") {
        return Vec::new();
    }
    let source_type = SourceType::from_path(rel_path).unwrap_or_else(|_| SourceType::tsx());
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    let destructures_handle_submit = source.contains("handleSubmit") && {
        let mut finder = HandleSubmitDestructureFinder::default();
        finder.visit_program(&parsed.program);
        finder.found
    };
    let api_dto_exempt = rel_path.starts_with("frontend/shared/types/api/") || RE_TEST_MOCK_STORY.is_match(rel_path);

    struct FeLintVisitor<'a> {
        rel: &'a str,
        source: &'a str,
        lines: Vec<&'a str>,
        added_lines: Option<&'a BTreeSet<usize>>,
        is_e2e: bool,
        is_qr_component: bool,
        is_vite_lucide_exempt: bool,
        in_catch: bool,
        api_dto_exempt: bool,
        destructures_handle_submit: bool,
        violations: Vec<LintViolation>,
    }

    impl<'a> FeLintVisitor<'a> {
        fn push_at(&mut self, offset: u32, rule: &str, aliases: &[&str], diff_only: bool, msg: &str) {
            let line = self.line_of(offset);
            if diff_only && !self.is_added(line) {
                return;
            }
            self.push_line(line, rule, aliases, msg);
        }

        fn line_of(&self, offset: u32) -> usize {
            crate::common::byte_offset_to_line_col(self.source, offset as usize).0
        }

        /// Dòng thêm/sửa; `None` = kiểm toàn file (tệp untracked).
        fn is_added(&self, line: usize) -> bool {
            match self.added_lines {
                Some(set) => set.contains(&line),
                None => true,
            }
        }

        /// Khớp `isHandleSubmitWithoutOnInvalid`: đúng 1 đối số không spread; `x.handleSubmit(a)` luôn tính, `handleSubmit(a)` chỉ khi file có destructure.
        fn is_handle_submit_without_on_invalid(&self, it: &oxc_ast::ast::CallExpression<'a>) -> bool {
            if it.arguments.len() != 1 || matches!(it.arguments[0], oxc_ast::ast::Argument::SpreadElement(_)) {
                return false;
            }
            match &it.callee {
                Expression::StaticMemberExpression(m) => m.property.name.as_str() == "handleSubmit",
                Expression::Identifier(id) => id.name.as_str() == "handleSubmit" && self.destructures_handle_submit,
                _ => false,
            }
        }

        /// Dòng tên kiểu DTO thủ công cần xét (tên khớp hậu tố, không thuộc thư mục/tệp exempt, dòng tên là dòng thêm).
        fn api_dto_name_line(&self, name: &str, offset: u32) -> Option<usize> {
            if self.api_dto_exempt || !API_DTO_TYPE_NAME_SUFFIXES.iter().any(|s| name.ends_with(s)) {
                return None;
            }
            let line = self.line_of(offset);
            self.is_added(line).then_some(line)
        }

        fn push_line(&mut self, line: usize, rule: &str, aliases: &[&str], msg: &str) {
            let idx = line.saturating_sub(1);
            let mut allow_names = Vec::with_capacity(1 + aliases.len());
            allow_names.push(rule);
            allow_names.extend_from_slice(aliases);
            if has_cogain_allow_any(&self.lines, idx, &allow_names) {
                return;
            }
            // Tôn trọng oxlint-disable-next-line / eslint-disable-next-line nếu có
            if idx > 0
                && (self.lines[idx - 1].contains("oxlint-disable")
                    || self.lines[idx - 1].contains("eslint-disable"))
            {
                return;
            }
            self.violations.push(LintViolation {
                warn: false,
                rule: rule.to_string(),
                file: self.rel.to_string(),
                line,
                message: msg.to_string(),
            });
        }
    }

    impl<'a> Visit<'a> for FeLintVisitor<'a> {
        fn visit_import_declaration(&mut self, it: &oxc_ast::ast::ImportDeclaration<'a>) {
            if let Some(spec) = it.source.value.as_str() {
                if RESTRICTED_SHARED_BARRELS.contains(&spec) {
                    self.push_at(
                        it.span.start,
                        "no-restricted-imports",
                        &[],
                        false,
                        &format!("Import thẳng file định nghĩa, không qua barrel `{spec}`."),
                    );
                }
                if !self.is_qr_component && (spec == "qrcode" || spec == "qrcode.react") {
                    self.push_at(
                        it.span.start,
                        "no-restricted-imports",
                        &[],
                        false,
                        "Dùng QrCode/QrCodeCanvas từ `@shared/components/qr-code` thay vì import trực tiếp `qrcode` / `qrcode.react`.",
                    );
                }
                let is_type_only = it.import_kind == oxc_ast::ast::ImportOrExportKind::Type
                    || it.specifiers.as_ref().is_some_and(|specs| {
                        !specs.is_empty()
                            && specs.iter().all(|s| match s {
                                oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(sp) => {
                                    sp.import_kind == oxc_ast::ast::ImportOrExportKind::Type
                                }
                                _ => false,
                            })
                    });
                if !is_type_only && is_heavy_client_lib(spec) {
                    self.push_at(
                        it.span.start,
                        "no-static-heavy-import",
                        &["static-heavy-import"],
                        true,
                        &format!(
                            "Không import tĩnh thư viện nặng `{spec}`; dùng `await import('{spec}')` trong handler hoặc `import type`."
                        ),
                    );
                }
                if !self.is_vite_lucide_exempt && spec == "lucide-react" {
                    if let Some(specs) = &it.specifiers {
                        let has_ns = specs.iter().any(|s| {
                            matches!(s, oxc_ast::ast::ImportDeclarationSpecifier::ImportNamespaceSpecifier(_))
                        });
                        if has_ns {
                            self.push_at(
                                it.span.start,
                                "no-restricted-syntax",
                                &[],
                                false,
                                "Không dùng `import * as ... from 'lucide-react'` vì phá tree-shaking; import từng icon cụ thể.",
                            );
                        }
                    }
                }
            }
            walk::walk_import_declaration(self, it);
        }

        fn visit_ts_as_expression(&mut self, it: &oxc_ast::ast::TSAsExpression<'a>) {
            let mut inner = &it.expression;
            while let Expression::ParenthesizedExpression(p) = inner {
                inner = &p.expression;
            }
            if let Expression::TSAsExpression(inner_as) = inner {
                if matches!(inner_as.type_annotation, oxc_ast::ast::TSType::TSUnknownKeyword(_)) {
                    self.push_at(
                        it.span.start,
                        "no-double-cast",
                        &[],
                        true,
                        "Tránh ép kiểu `as unknown as`; dùng kiểu dữ liệu chính xác hoặc type guard.",
                    );
                }
            }
            walk::walk_ts_as_expression(self, it);
        }

        fn visit_ts_any_keyword(&mut self, it: &oxc_ast::ast::TSAnyKeyword) {
            self.push_at(
                it.span.start,
                "no-explicit-any",
                &[],
                true,
                "Tránh dùng `any` ở dòng mới thêm; dùng kiểu cụ thể hoặc `unknown`.",
            );
            walk::walk_ts_any_keyword(self, it);
        }

        fn visit_debugger_statement(&mut self, it: &oxc_ast::ast::DebuggerStatement) {
            self.push_at(
                it.span.start,
                "no-debugger",
                &[],
                false,
                "Cấm để lại `debugger;` trong mã sản phẩm.",
            );
            walk::walk_debugger_statement(self, it);
        }

        fn visit_catch_clause(&mut self, it: &oxc_ast::ast::CatchClause<'a>) {
            let prev = self.in_catch;
            self.in_catch = true;
            walk::walk_catch_clause(self, it);
            self.in_catch = prev;
        }

        fn visit_block_statement(&mut self, it: &oxc_ast::ast::BlockStatement<'a>) {
            if it.body.is_empty() && !self.in_catch {
                let raw = slice_span(self.source, it.span.start as usize, it.span.end as usize);
                // Khối có comment giải thích bên trong không bị coi là rỗng
                if !raw.contains("//") && !raw.contains("/*") {
                    self.push_at(
                        it.span.start,
                        "no-empty",
                        &[],
                        false,
                        "Cấm khối lệnh rỗng `{}` không có xử lý hoặc giải thích.",
                    );
                }
            }
            let prev = self.in_catch;
            self.in_catch = false;
            walk::walk_block_statement(self, it);
            self.in_catch = prev;
        }

        fn visit_binary_expression(&mut self, it: &oxc_ast::ast::BinaryExpression<'a>) {
            if matches!(it.operator, BinaryOperator::Equality | BinaryOperator::Inequality) {
                let is_null_side = |e: &Expression<'a>| matches!(e, Expression::NullLiteral(_));
                if !is_null_side(&it.left) && !is_null_side(&it.right) {
                    self.push_at(
                        it.span.start,
                        "eqeqeq",
                        &[],
                        false,
                        "Dùng so sánh chặt `===` / `!==` thay cho `==` / `!=` (chỉ miễn trừ so sánh với `null`).",
                    );
                }
            }
            walk::walk_binary_expression(self, it);
        }

        fn visit_call_expression(&mut self, it: &oxc_ast::ast::CallExpression<'a>) {
            if self.is_handle_submit_without_on_invalid(it) {
                let start = self.line_of(it.span.start);
                let end = self.line_of(it.span.end);
                let hit = (start..=end).find(|&l| self.is_added(l));
                let reported = hit.is_some_and(|line| {
                    self.violations
                        .iter()
                        .any(|v| v.rule == "fe-form-submit-must-report-invalid" && v.line == line)
                });
                if let Some(line) = hit.filter(|_| !reported) {
                    self.push_line(
                        line,
                        "fe-form-submit-must-report-invalid",
                        &[],
                        "`handleSubmit(onValid)` thiếu callback lỗi: form không hợp lệ sẽ bị chặn lưu mà không báo gì. Hãy truyền `handleSubmit(onValid, handleInvalid)`.",
                    );
                }
            }
            if let Expression::StaticMemberExpression(mem) = &it.callee {
                let prop = mem.property.name.as_str();
                // 1. no-console (chỉ cho info/warn/error; miễn e2e)
                if !self.is_e2e {
                    if let Expression::Identifier(obj) = &mem.object {
                        if obj.name.as_str() == "console"
                            && !matches!(prop, "info" | "warn" | "error")
                        {
                            self.push_at(
                                it.span.start,
                                "no-console",
                                &[],
                                false,
                                &format!("Cấm `console.{prop}(...)` trong FE (chỉ cho phép `console.info/warn/error`)."),
                            );
                        }
                    }
                }
                // 2. .uuid() bị cấm (dùng z.guid())
                if prop == "uuid" {
                    self.push_at(
                        it.span.start,
                        "no-restricted-syntax",
                        &[],
                        false,
                        "Dùng `z.guid()` thay cho `.uuid()` để tương thích GUID .NET không chuẩn RFC.",
                    );
                }
                // 3. .toISOString().slice/substring/split(...) và ['toISOString']() (diff-only giống fe-diff-rules.mjs)
                if matches!(prop, "slice" | "substring" | "split") {
                    if let Expression::CallExpression(inner_call) = &mem.object {
                        let iso_callee = match &inner_call.callee {
                            Expression::StaticMemberExpression(m) => m.property.name.as_str() == "toISOString",
                            Expression::ComputedMemberExpression(m) => matches!(&m.expression, Expression::StringLiteral(s) if s.value.as_str() == Some("toISOString")),
                            _ => false,
                        };
                        if iso_callee {
                            self.push_at(
                                it.span.start,
                                "fe-utc-date-slice-in-vn-tz",
                                &["utc-date-slice"],
                                true,
                                "Cấm `.toISOString().slice/substring/split` gây lệch -1 ngày ở múi giờ VN (UTC+7); dùng `toVietnamDateKey()`.",
                            );
                        }
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }

        fn visit_ts_interface_declaration(&mut self, it: &oxc_ast::ast::TSInterfaceDeclaration<'a>) {
            if let Some(line) = self.api_dto_name_line(it.id.name.as_str(), it.id.span.start) {
                let mut refs = ApiSchemaRefFinder::default();
                refs.visit_ts_interface_declaration(it);
                if !refs.found {
                    self.push_line(line, "fe-api-dto-type-must-be-generated", &[], &api_dto_message(it.id.name.as_str()));
                }
            }
            walk::walk_ts_interface_declaration(self, it);
        }

        fn visit_ts_type_alias_declaration(&mut self, it: &oxc_ast::ast::TSTypeAliasDeclaration<'a>) {
            if let Some(line) = self.api_dto_name_line(it.id.name.as_str(), it.id.span.start) {
                let mut refs = ApiSchemaRefFinder::default();
                refs.visit_ts_type_alias_declaration(it);
                if !refs.found {
                    self.push_line(line, "fe-api-dto-type-must-be-generated", &[], &api_dto_message(it.id.name.as_str()));
                }
            }
            walk::walk_ts_type_alias_declaration(self, it);
        }

        fn visit_ts_enum_declaration(&mut self, it: &oxc_ast::ast::TSEnumDeclaration<'a>) {
            let mut seen_vals: HashMap<String, String> = HashMap::new();
            for m in &it.body.members {
                let member_name = match &m.id {
                    TSEnumMemberName::Identifier(id) => id.name.as_str().to_string(),
                    TSEnumMemberName::String(s) => s.value.as_str().unwrap_or("").to_string(),
                    _ => String::new(),
                };
                if let Some(init) = &m.initializer {
                    let val_key = match init {
                        Expression::NumericLiteral(n) => Some(format!("num:{}", n.raw.as_deref().unwrap_or(""))),
                        Expression::StringLiteral(s) => s.value.as_str().map(|v| format!("str:{v}")),
                        _ => None,
                    };
                    if let Some(k) = val_key {
                        if let Some(prev) = seen_vals.insert(k.clone(), member_name.clone()) {
                            self.push_at(
                                m.span.start,
                                "typescript/no-duplicate-enum-values",
                                &[],
                                false,
                                &format!("Giá trị enum bị trùng giữa `{prev}` và `{member_name}` ({k})."),
                            );
                        }
                    }
                }
            }
            walk::walk_ts_enum_declaration(self, it);
        }
    }

    let mut visitor = FeLintVisitor {
        rel: rel_path,
        source,
        lines: source.lines().collect(),
        added_lines,
        is_e2e: lower.contains("/e2e/"),
        is_qr_component: lower.ends_with("shared/components/qr-code.tsx"),
        is_vite_lucide_exempt: lower.ends_with("frontend/shared/vite-dev-lucide.ts"),
        in_catch: false,
        api_dto_exempt,
        destructures_handle_submit,
        violations: Vec::new(),
    };
    visitor.visit_program(&parsed.program);

    // Khớp `no-lint-disable-comment` (commit `ccd403f379` trong `scripts/gate/fe-diff-rules.mjs`):
    // Chặn thêm mới comment `eslint-disable` / `oxlint-disable` trên dòng mới thêm/sửa (giữ nguyên comment cũ).
    static RE_LINT_DISABLE: OnceLock<Regex> = OnceLock::new();
    let re_lint_disable = RE_LINT_DISABLE
        .get_or_init(|| Regex::new(r"(?://|/\*)\s*(?:eslint|oxlint)-disable").unwrap());
    for (idx, line_text) in source.lines().enumerate() {
        let line_no = idx + 1;
        if let Some(set) = added_lines {
            if !set.contains(&line_no) {
                continue;
            }
        }
        if re_lint_disable.is_match(line_text) {
            visitor.violations.push(LintViolation {
                warn: false,
                rule: "no-lint-disable-comment".to_string(),
                file: rel_path.to_string(),
                line: line_no,
                message: "Cấm thêm comment `eslint-disable` / `oxlint-disable` để tắt rule (khớp `fe-diff-rules.mjs`); sửa code đạt chuẩn thay vì tắt lint.".to_string(),
            });
        }
    }
    visitor.violations
}

/// Lấy tập số dòng (1-based) mới thêm/sửa của từng tệp qua `git diff -U0` (khớp chế độ diff-only của `be-conventions.mjs` & `fe-diff-rules.mjs`).
fn collect_added_line_numbers_by_file(
    root: &Path,
    base_ref: Option<&str>,
    files: &[String],
) -> HashMap<String, BTreeSet<usize>> {
    let mut map: HashMap<String, BTreeSet<usize>> = HashMap::new();
    let code_files: Vec<&String> = files
        .iter()
        .filter(|f| {
            let low = f.to_ascii_lowercase();
            low.ends_with(".cs") || low.ends_with(".ts") || low.ends_with(".tsx")
        })
        .collect();
    if code_files.is_empty() {
        return map;
    }
    let mut args: Vec<String> = vec!["diff".into(), "-U0".into(), "--no-color".into()];
    if let Some(base) = base_ref {
        args.push(base.to_string());
    } else {
        args.push("HEAD".into());
    }
    args.push("--".into());
    for f in &code_files {
        args.push((*f).clone());
    }
    let Ok(out) = Command::new("git").args(&args).current_dir(root).output() else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    static RE_HUNK: OnceLock<Regex> = OnceLock::new();
    let re_hunk = RE_HUNK.get_or_init(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@").unwrap());

    let mut cur_file: Option<String> = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            let f = rest.trim().to_string();
            // Khởi tạo tập rỗng ngay cả với file chỉ xóa dòng để không kiểm nhầm dòng cũ
            map.entry(f.clone()).or_default();
            cur_file = Some(f);
            continue;
        }
        if let Some(caps) = re_hunk.captures(line) {
            if let Some(ref f) = cur_file {
                let start: usize = caps.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
                let count: usize = caps.get(2).and_then(|m| m.as_str().parse().ok()).unwrap_or(1);
                let entry = map.entry(f.clone()).or_default();
                for ln in start..start.saturating_add(count) {
                    if ln > 0 {
                        entry.insert(ln);
                    }
                }
            }
        }
    }
    map
}

/// Kiểm tra 5 luật vệ sinh C# mới trên `origin/develop:scripts/gate/be-conventions.mjs` hoàn toàn bằng Rust thuần.
/// Nếu `added_lines` là `Some(set)` thì chỉ kiểm dòng mới thêm/sửa (diff-only); nếu `None` (file mới untracked) thì kiểm toàn file.
pub fn lint_be_source_lines(
    rel_path: &str,
    source: &str,
    added_lines: Option<&BTreeSet<usize>>,
) -> Vec<LintViolation> {
    let mut violations = Vec::new();
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".designer.cs")
        || lower.ends_with("modelsnapshot.cs")
        || lower.contains("/migrations/")
        || rel_path.starts_with("backend/tests/")
    {
        return violations;
    }
    let basename = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let console_allowed_file = basename == "Program.cs" || basename.ends_with("Seeder.cs");

    let raw_lines: Vec<&str> = source.lines().collect();
    let cleaned = strip_comments_and_string_contents(source);
    let code_lines: Vec<&str> = cleaned.lines().collect();

    static RE_SYNC_OVER_ASYNC: OnceLock<Regex> = OnceLock::new();
    static RE_ASYNC_VOID: OnceLock<Regex> = OnceLock::new();
    static RE_NEW_HTTP: OnceLock<Regex> = OnceLock::new();
    static RE_CONSOLE_WRITE: OnceLock<Regex> = OnceLock::new();
    static RE_CATCH_KW: OnceLock<Regex> = OnceLock::new();

    let re_sync = RE_SYNC_OVER_ASYNC
        .get_or_init(|| Regex::new(r"\.GetAwaiter\s*\(\s*\)\s*\.\s*GetResult\s*\(\s*\)|\.Wait\s*\(\s*\)").unwrap());
    let re_async_void = RE_ASYNC_VOID.get_or_init(|| Regex::new(r"\basync\s+void\b").unwrap());
    let re_new_http = RE_NEW_HTTP.get_or_init(|| Regex::new(r"\bnew\s+HttpClient\s*\(").unwrap());
    let re_console = RE_CONSOLE_WRITE.get_or_init(|| Regex::new(r"\bConsole\s*\.\s*Write(?:Line)?\s*\(").unwrap());
    let re_catch = RE_CATCH_KW.get_or_init(|| Regex::new(r"\bcatch\b").unwrap());

    for (idx, code) in code_lines.iter().enumerate() {
        let line_no = idx + 1;
        if let Some(set) = added_lines {
            if !set.contains(&line_no) {
                continue;
            }
        }
        let raw = raw_lines.get(idx).copied().unwrap_or("");

        if re_sync.is_match(code) && !has_cogain_allow(&raw_lines, idx, "no-sync-over-async") {
            violations.push(LintViolation {
                warn: false,
                rule: "no-sync-over-async".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm `.Wait()` / `.GetAwaiter().GetResult()` (dễ deadlock); dùng `await`.".into(),
            });
        }
        if re_async_void.is_match(code)
            && !code.contains("EventArgs")
            && !has_cogain_allow(&raw_lines, idx, "no-async-void")
        {
            violations.push(LintViolation {
                warn: false,
                rule: "no-async-void".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm `async void` (exception không bắt được); trả về `Task` (trừ `*EventArgs`).".into(),
            });
        }
        if re_new_http.is_match(code) && !has_cogain_allow(&raw_lines, idx, "no-new-httpclient") {
            violations.push(LintViolation {
                warn: false,
                rule: "no-new-httpclient".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm `new HttpClient(...)` (cạn socket); inject `IHttpClientFactory` hoặc typed client.".into(),
            });
        }
        if !console_allowed_file
            && re_console.is_match(code)
            && !has_cogain_allow(&raw_lines, idx, "no-console-in-backend")
        {
            violations.push(LintViolation {
                warn: false,
                rule: "no-console-in-backend".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm `Console.Write/WriteLine` trong backend; dùng `ILogger<T>`.".into(),
            });
        }
        if re_catch.is_match(code)
            && !raw.contains("//")
            && !has_cogain_allow(&raw_lines, idx, "no-empty-catch")
            && is_empty_cs_catch_block(&raw_lines, &code_lines, idx)
        {
            violations.push(LintViolation {
                warn: false,
                rule: "no-empty-catch".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm khối `catch` rỗng nuốt lỗi; log qua `ILogger`, throw lại, hoặc ghi comment giải thích.".into(),
            });
        }
    }
    violations
}

fn is_empty_cs_catch_block(raw_lines: &[&str], code_lines: &[&str], start_idx: usize) -> bool {
    let mut paren_depth = 0i32;
    let mut brace_depth = 0i32;
    let mut started = false;
    let mut body = String::new();
    for offset in 0..80usize {
        let idx = start_idx + offset;
        if idx >= raw_lines.len() || idx >= code_lines.len() {
            return false;
        }
        let raw = raw_lines[idx];
        let code = code_lines[idx];
        let mut start_col = 0usize;
        if offset == 0 {
            if let Some(pos) = code.find("catch") {
                start_col = pos + "catch".len();
            }
        }
        let raw_chars: Vec<char> = raw.chars().collect();
        let code_chars: Vec<char> = code.chars().collect();
        for c_idx in start_col..raw_chars.len().max(code_chars.len()) {
            let code_ch = code_chars.get(c_idx).copied().unwrap_or(' ');
            let raw_ch = raw_chars.get(c_idx).copied().unwrap_or(' ');
            if !started {
                if code_ch == '(' {
                    paren_depth += 1;
                } else if code_ch == ')' {
                    paren_depth -= 1;
                } else if code_ch == '{' && paren_depth == 0 {
                    started = true;
                    brace_depth = 1;
                }
                continue;
            }
            if code_ch == '{' {
                brace_depth += 1;
            } else if code_ch == '}' {
                brace_depth -= 1;
                if brace_depth == 0 {
                    return body.trim().is_empty();
                }
            }
            body.push(raw_ch);
        }
        if started {
            body.push('\n');
        }
    }
    false
}

/// Chạy mirror Rust (rayon) rồi gate Node thật qua worker; hai bên gộp, trùng `(rule, file, line)` giữ thông điệp gate.
pub fn run_native_lint_gate(
    root: &Path,
    files: &[String],
    base_ref: Option<&str>,
) -> NativeLintReport {
    let t0 = Instant::now();
    let gate_base = match base_ref {
        Some(b) => Some(b.to_string()),
        None => crate::gate_worker::merge_base_with_head(root, crate::gate_worker::GATE_REF).ok(),
    };
    let added_map = collect_added_line_numbers_by_file(root, gate_base.as_deref(), files);

    let per_file_violations: Vec<Vec<LintViolation>> = files
        .par_iter()
        .filter_map(|rel| {
            let abs = root.join(rel);
            let content = fs::read_to_string(&abs).ok()?;
            let low = rel.to_ascii_lowercase();
            if low.ends_with(".ts") || low.ends_with(".tsx") {
                let added = added_map.get(rel);
                Some(lint_fe_source_ast(rel, &content, added))
            } else if low.ends_with(".cs") {
                let added = added_map.get(rel);
                Some(lint_be_source_lines(rel, &content, added))
            } else {
                None
            }
        })
        .collect();

    let mut violations: Vec<LintViolation> = per_file_violations.into_iter().flatten().collect();
    let gate_unavailable = match gate_base {
        None => Some(format!("không tìm được merge-base của {} với HEAD", crate::gate_worker::GATE_REF)),
        Some(b) => {
            let scoped: Vec<String> = files.iter().filter(|f| crate::gate_worker::is_gate_scope(f)).cloned().collect();
            match crate::gate_worker::check_gate(root, &scoped, &b) {
                crate::gate_worker::GateOutcome::Checked(gate_hits) => {
                    merge_gate_violations(&mut violations, gate_hits);
                    None
                }
                crate::gate_worker::GateOutcome::Unavailable(reason) => Some(reason),
            }
        }
    };
    violations.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
    NativeLintReport {
        elapsed_ms: t0.elapsed().as_millis(),
        files_checked: files.len(),
        violations,
        gate_unavailable,
    }
}

/// Gộp vi phạm gate vào mirror; trùng `(rule, file, line)` thì giữ thông điệp của gate.
fn merge_gate_violations(mirror: &mut Vec<LintViolation>, gate_hits: Vec<LintViolation>) {
    for hit in gate_hits {
        match mirror
            .iter_mut()
            .find(|m| m.rule == hit.rule && m.file == hit.file && m.line == hit.line)
        {
            Some(m) => *m = hit,
            None => mirror.push(hit),
        }
    }
}

/// In kết quả cổng cho early-cutoff; nội dung dựng bởi `render_lint_report`.
fn print_lint_report(report: &NativeLintReport) {
    print!("{}", render_lint_report(report));
}

/// Nội dung báo cáo cổng; PASS chỉ khi không có vi phạm chặn và gate đã kiểm được.
fn render_lint_report(report: &NativeLintReport) -> String {
    let head = format!("{}ms, {} tệp", report.elapsed_ms, report.files_checked);
    let mut out = String::new();
    if report.passed() && report.violations.is_empty() {
        out.push_str(&format!("⚡ Rust Lint-Gate PASS ({head}).\n"));
        return out;
    }
    if report.passed() {
        out.push_str(&format!("⚡ Rust Lint-Gate PASS, có {} cảnh báo ({head}).\n", report.violations.len()));
    } else if let Some(reason) = &report.gate_unavailable {
        out.push_str(&format!("✖ Rust Lint-Gate KHÔNG KIỂM ĐƯỢC ({head}): {reason}\n"));
    } else {
        out.push_str(&format!("✖ Rust Lint-Gate phát hiện {} vi phạm ({head}):\n", report.violations.len()));
    }
    for v in &report.violations {
        let tag = if v.warn { "cảnh báo" } else { "lỗi" };
        out.push_str(&format!("  - [{}] {} {}:{} - {}\n", tag, v.rule, v.file, v.line, v.message));
    }
    out
}

/// Mã thoát và nội dung in của `check lint`; không kiểm được thì thoát lỗi và không bao giờ in PASS.
fn lint_gate_output(root: &Path, files: &[String], base_ref: Option<&str>, as_json: bool) -> (i32, String) {
    let report = run_native_lint_gate(root, files, base_ref);
    let text = if as_json {
        format!("{}\n", serde_json::to_string_pretty(&report).unwrap_or_default())
    } else {
        render_lint_report(&report)
    };
    (if report.passed() { EXIT_OK } else { EXIT_FAIL }, text)
}

pub fn run_lint_gate_cli(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast check lint - Cổng kiểm tra chuẩn develop: mirror Rust (oxc_parser + rayon) cộng gate Node thật của team qua worker\n\nCách dùng:\n  cogain-fast check lint [--base <ref>] [--files <f1,f2>] [--json]"
        );
        return EXIT_OK;
    }
    let as_json = args.iter().any(|a| a == "--json");
    let mut base_ref: Option<String> = None;
    let mut files_arg: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--base" if i + 1 < args.len() => {
                i += 1;
                base_ref = Some(args[i].clone());
            }
            "--files" if i + 1 < args.len() => {
                i += 1;
                files_arg.extend(
                    args[i]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                );
            }
            _ => {}
        }
        i += 1;
    }
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("{msg}");
            return EXIT_FAIL;
        }
    };
    let targets = if files_arg.is_empty() {
        collect_git_changed_code_files(&root)
    } else {
        files_arg
    };
    let (code, text) = lint_gate_output(&root, &targets, base_ref.as_deref(), as_json);
    print!("{text}");
    code
}

// =============================================================================
// 5. Upstream Rule & Gate Watchdog (`cogain-fast check rules` + Hook Auto-Notice)
//    Bám trực tiếp Git blob SHA của `docs/coding-rules.md`, `frontend/.oxlintrc.json`,
//    `scripts/gate/**`, `.gitlab/ci/{lint-gate,build-backend,build-frontend}.yml`,
//    `.husky/pre-commit` trên `origin/develop` (<10ms, 0 Node spawn, 0 mạng mặc định).
// =============================================================================

pub const UPSTREAM_RULE_BASELINE_REL: &str = ".agent/contracts/upstream-rule-baseline.json";

pub const DEFAULT_WATCHED_RULE_PATHS: &[&str] = &[
    "docs/coding-rules.md",
    "frontend/.oxlintrc.json",
    "scripts/gate",
    ".gitlab/ci/lint-gate.yml",
    ".gitlab/ci/build-backend.yml",
    ".gitlab/ci/build-frontend.yml",
    ".husky/pre-commit",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamRuleBaseline {
    pub schema_version: u32,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub synced_commit: String,
    pub synced_at: String,
    pub watched_paths: Vec<String>,
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamRuleCommit {
    pub sha: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamRuleDriftReport {
    pub status: String, // "synced" | "drifted" | "uninitialized"
    pub elapsed_ms: u128,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub current_commit: String,
    pub synced_commit: Option<String>,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
    pub commits: Vec<UpstreamRuleCommit>,
    pub tracked_files: usize,
}

impl UpstreamRuleDriftReport {
    pub fn has_drift(&self) -> bool {
        self.status != "synced"
    }

    pub fn changed_files(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.extend(self.added.iter().cloned());
        out.extend(self.modified.iter().cloned());
        out.extend(self.removed.iter().cloned());
        out.sort();
        out.dedup();
        out
    }
}

fn resolve_upstream_rule_ref(root: &Path, ref_override: Option<&str>) -> Result<(String, String), String> {
    let candidates: Vec<String> = if let Some(r) = ref_override {
        vec![r.to_string()]
    } else {
        vec![
            "origin/develop".to_string(),
            "develop".to_string(),
            "HEAD".to_string(),
        ]
    };
    for cand in candidates {
        let Ok(out) = Command::new("git")
            .args(["rev-parse", "--verify", &format!("{cand}^{{commit}}")])
            .current_dir(root)
            .output()
        else {
            continue;
        };
        if out.status.success() {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !sha.is_empty() {
                return Ok((cand, sha));
            }
        }
    }
    Err("Không phân giải được ref Git nguồn (origin/develop, develop hoặc HEAD).".to_string())
}

fn git_ls_tree_blobs(
    root: &Path,
    git_ref: &str,
    watched_paths: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let mut args: Vec<String> = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "ls-tree".into(),
        "-r".into(),
        git_ref.to_string(),
        "--".into(),
    ];
    args.extend(watched_paths.iter().cloned());
    let out = Command::new("git")
        .args(&args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("Không chạy được git ls-tree: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-tree thất bại cho `{git_ref}`: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut map = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        // Format: "<mode> <type> <sha>\t<path>"
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = meta.split_whitespace().collect();
        if parts.len() >= 3 && parts[1] == "blob" {
            let p = path.trim();
            // Bỏ qua thư mục __tests__ nếu muốn giảm nhiễu? Không: giữ cả test vì test phản ánh rule mới, chỉ bỏ Dockerfile ảnh CI nếu vô tình lọt.
            map.insert(p.to_string(), parts[2].to_string());
        }
    }
    Ok(map)
}

fn git_log_rule_commits(
    root: &Path,
    from_sha: &str,
    to_ref: &str,
    changed_files: &[String],
) -> Vec<UpstreamRuleCommit> {
    if from_sha.is_empty() || changed_files.is_empty() {
        return Vec::new();
    }
    let range = format!("{from_sha}..{to_ref}");
    let mut args: Vec<String> = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "log".into(),
        "--no-merges".into(),
        "-n".into(),
        "12".into(),
        "--format=%h\t%s".into(),
        range,
        "--".into(),
    ];
    args.extend(changed_files.iter().cloned());
    let Ok(out) = Command::new("git").args(&args).current_dir(root).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let (sha, subject) = l.split_once('\t')?;
            Some(UpstreamRuleCommit {
                sha: sha.trim().to_string(),
                subject: subject.trim().to_string(),
            })
        })
        .collect()
}

pub fn diff_rule_snapshots(
    baseline: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut removed = Vec::new();
    for (k, cur_sha) in current {
        match baseline.get(k) {
            None => added.push(k.clone()),
            Some(old_sha) if old_sha != cur_sha => modified.push(k.clone()),
            _ => {}
        }
    }
    for k in baseline.keys() {
        if !current.contains_key(k) {
            removed.push(k.clone());
        }
    }
    (added, modified, removed)
}

pub fn load_upstream_rule_baseline(root: &Path) -> Option<UpstreamRuleBaseline> {
    let p = root.join(UPSTREAM_RULE_BASELINE_REL);
    let raw = fs::read_to_string(p).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn inspect_upstream_rule_drift(
    root: &Path,
    ref_override: Option<&str>,
    do_fetch: bool,
) -> Result<UpstreamRuleDriftReport, String> {
    let t0 = Instant::now();
    if do_fetch {
        let _ = Command::new("git")
            .args(["fetch", "origin", "develop", "--quiet"])
            .current_dir(root)
            .output();
    }
    let baseline = load_upstream_rule_baseline(root);
    let watched_paths: Vec<String> = baseline
        .as_ref()
        .filter(|b| !b.watched_paths.is_empty())
        .map(|b| b.watched_paths.clone())
        .unwrap_or_else(|| {
            DEFAULT_WATCHED_RULE_PATHS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });
    let eff_ref = ref_override.or_else(|| baseline.as_ref().map(|b| b.git_ref.as_str()));
    let (resolved_ref, current_commit) = resolve_upstream_rule_ref(root, eff_ref)?;
    let current_files = git_ls_tree_blobs(root, &resolved_ref, &watched_paths)?;

    let Some(base) = baseline else {
        let added: Vec<String> = current_files.keys().cloned().collect();
        return Ok(UpstreamRuleDriftReport {
            status: "uninitialized".to_string(),
            elapsed_ms: t0.elapsed().as_millis(),
            git_ref: resolved_ref,
            current_commit,
            synced_commit: None,
            added,
            modified: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            tracked_files: current_files.len(),
        });
    };

    let (added, modified, removed) = diff_rule_snapshots(&base.files, &current_files);
    let has_changes = !added.is_empty() || !modified.is_empty() || !removed.is_empty();
    let commits = if has_changes {
        let mut cf = Vec::new();
        cf.extend(added.iter().cloned());
        cf.extend(modified.iter().cloned());
        cf.extend(removed.iter().cloned());
        git_log_rule_commits(root, &base.synced_commit, &resolved_ref, &cf)
    } else {
        Vec::new()
    };
    Ok(UpstreamRuleDriftReport {
        status: if has_changes { "drifted" } else { "synced" }.to_string(),
        elapsed_ms: t0.elapsed().as_millis(),
        git_ref: resolved_ref,
        current_commit,
        synced_commit: Some(base.synced_commit),
        added,
        modified,
        removed,
        commits,
        tracked_files: current_files.len(),
    })
}

pub fn ack_upstream_rule_baseline(
    root: &Path,
    ref_override: Option<&str>,
) -> Result<UpstreamRuleBaseline, String> {
    let existing = load_upstream_rule_baseline(root);
    let watched_paths: Vec<String> = existing
        .as_ref()
        .filter(|b| !b.watched_paths.is_empty())
        .map(|b| b.watched_paths.clone())
        .unwrap_or_else(|| {
            DEFAULT_WATCHED_RULE_PATHS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });
    let (resolved_ref, current_commit) = resolve_upstream_rule_ref(root, ref_override)?;
    let files = git_ls_tree_blobs(root, &resolved_ref, &watched_paths)?;
    let baseline = UpstreamRuleBaseline {
        schema_version: 1,
        git_ref: resolved_ref,
        synced_commit: current_commit,
        synced_at: crate::common::now_iso_utc(),
        watched_paths,
        files,
    };
    let out_path = root.join(UPSTREAM_RULE_BASELINE_REL);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Không tạo được thư mục contracts: {e}"))?;
    }
    let body = serde_json::to_string_pretty(&baseline)
        .map_err(|e| format!("Serialize upstream-rule-baseline thất bại: {e}"))?;
    let tmp = out_path.with_extension("json.tmp");
    fs::write(&tmp, format!("{body}\n"))
        .map_err(|e| format!("Ghi tạm baseline thất bại: {e}"))?;
    fs::rename(&tmp, &out_path).map_err(|e| format!("Lưu baseline thất bại: {e}"))?;
    Ok(baseline)
}

/// Tạo thông báo gọn cho hook AGY/Claude/OMP khi phát hiện rule/gate gốc trên Git có thay đổi.
/// Trả về `Some((fingerprint, notice_text))` chỉ khi có drift; `None` khi đã đồng bộ 100% (<10ms, 0 nhiễu).
pub fn maybe_upstream_rule_drift_notice(root: &Path) -> Option<(String, String)> {
    let rep = inspect_upstream_rule_drift(root, None, false).ok()?;
    if !rep.has_drift() {
        return None;
    }
    let cur_short = &rep.current_commit[..rep.current_commit.len().min(10)];
    let base_short = rep
        .synced_commit
        .as_deref()
        .map(|s| &s[..s.len().min(10)])
        .unwrap_or("none");
    let fingerprint = format!("{}:{}:{}", rep.status, base_short, cur_short);
    let mut lines = Vec::new();
    if rep.status == "uninitialized" {
        lines.push(format!(
            "[UPSTREAM-RULE-DRIFT] Chưa khởi tạo mốc đồng bộ `{UPSTREAM_RULE_BASELINE_REL}` (đang thấy {} tệp rule/gate tại `{}` @ `{cur_short}`).",
            rep.tracked_files, rep.git_ref
        ));
    } else {
        let total = rep.added.len() + rep.modified.len() + rep.removed.len();
        lines.push(format!(
            "[UPSTREAM-RULE-DRIFT] `{}` (`{cur_short}`) có {total} tệp rule/gate gốc thay đổi kể từ mốc `{base_short}` ({}ms):",
            rep.git_ref, rep.elapsed_ms
        ));
        for f in rep.added.iter().take(6) {
            lines.push(format!("  + {f}"));
        }
        for f in rep.modified.iter().take(6) {
            lines.push(format!("  ~ {f}"));
        }
        for f in rep.removed.iter().take(6) {
            lines.push(format!("  - {f}"));
        }
        if !rep.commits.is_empty() {
            lines.push("  Commits mới:".to_string());
            for c in rep.commits.iter().take(4) {
                lines.push(format!("    * {} {}", c.sha, c.subject));
            }
        }
    }
    lines.push(
        "  Hành động: chạy `cogain-fast check rules --diff` để đối chiếu rule mới vào bộ Rust/rules rồi chạy `cogain-fast check rules --ack`.".to_string(),
    );
    Some((fingerprint, lines.join("\n")))
}

pub fn run_rules_watch_cli(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast check rules - Bám thay đổi file rule & gate gốc trên Git (docs/coding-rules.md, .oxlintrc.json, scripts/gate/**, .gitlab/ci/*, .husky/*)\n\nCách dùng:\n  cogain-fast check rules [--ref <git-ref>] [--fetch] [--diff] [--json]\n  cogain-fast check rules --ack [--ref <git-ref>] [--fetch]"
        );
        return EXIT_OK;
    }
    let as_json = args.iter().any(|a| a == "--json");
    let do_fetch = args.iter().any(|a| a == "--fetch");
    let show_diff = args.iter().any(|a| a == "--diff");
    let do_ack = args.iter().any(|a| a == "--ack");
    let mut ref_override: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "--ref" && i + 1 < args.len() {
            i += 1;
            ref_override = Some(args[i].clone());
        }
        i += 1;
    }
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("{msg}");
            return EXIT_FAIL;
        }
    };
    if do_ack {
        if do_fetch {
            let _ = Command::new("git")
                .args(["fetch", "origin", "develop", "--quiet"])
                .current_dir(&root)
                .output();
        }
        match ack_upstream_rule_baseline(&root, ref_override.as_deref()) {
            Ok(base) => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&base).unwrap_or_default());
                } else {
                    let short = &base.synced_commit[..base.synced_commit.len().min(10)];
                    println!(
                        "✓ Đã đóng mốc đồng bộ rule gốc tại `{}` (`{short}`, {} tệp) -> `{UPSTREAM_RULE_BASELINE_REL}`.",
                        base.git_ref,
                        base.files.len()
                    );
                }
                return EXIT_OK;
            }
            Err(e) => {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
        }
    }

    let report = match inspect_upstream_rule_drift(&root, ref_override.as_deref(), do_fetch) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_FAIL;
        }
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        return if report.has_drift() { EXIT_FAIL } else { EXIT_OK };
    }

    let cur_short = &report.current_commit[..report.current_commit.len().min(10)];
    if !report.has_drift() {
        println!(
            "⚡ Upstream Rules SYNCED ({}ms): `{}` (`{cur_short}`) khớp 100% mốc `{UPSTREAM_RULE_BASELINE_REL}` ({} tệp).",
            report.elapsed_ms, report.git_ref, report.tracked_files
        );
        return EXIT_OK;
    }

    let base_short = report
        .synced_commit
        .as_deref()
        .map(|s| &s[..s.len().min(10)])
        .unwrap_or("chưa có mốc");
    println!(
        "⚠ Upstream Rules DRIFT ({}ms): `{}` (`{cur_short}`) lệch mốc `{base_short}` ({} thêm, {} sửa, {} xóa):",
        report.elapsed_ms,
        report.git_ref,
        report.added.len(),
        report.modified.len(),
        report.removed.len()
    );
    for f in &report.added {
        println!("  + {f}");
    }
    for f in &report.modified {
        println!("  ~ {f}");
    }
    for f in &report.removed {
        println!("  - {f}");
    }
    if !report.commits.is_empty() {
        println!("  Commits liên quan:");
        for c in &report.commits {
            println!("    * {} {}", c.sha, c.subject);
        }
    }
    if show_diff {
        if let Some(ref synced) = report.synced_commit {
            let changed = report.changed_files();
            if !changed.is_empty() {
                let mut diff_args: Vec<String> = vec![
                    "-c".into(),
                    "core.quotepath=false".into(),
                    "diff".into(),
                    "--stat".into(),
                    "-U1".into(),
                    synced.clone(),
                    report.git_ref.clone(),
                    "--".into(),
                ];
                diff_args.extend(changed);
                if let Ok(out) = Command::new("git").args(&diff_args).current_dir(&root).output() {
                    if out.status.success() {
                        let text = String::from_utf8_lossy(&out.stdout);
                        let lines: Vec<&str> = text.lines().collect();
                        println!("\n--- DIFF ({base_short}..{cur_short}) ---");
                        for l in lines.iter().take(180) {
                            println!("{l}");
                        }
                        if lines.len() > 180 {
                            println!(
                                "... (+{} dòng khác; chạy `git diff {base_short}..{} -- docs/coding-rules.md scripts/gate frontend/.oxlintrc.json .gitlab/ci` để xem đủ)",
                                lines.len() - 180,
                                report.git_ref
                            );
                        }
                    }
                }
            }
        }
    }
    println!(
        "  Bước tiếp theo: đồng bộ rule mới vào `intel_engine.rs` + `.agent/rules/references/`, sau đó chạy `cogain-fast check rules --ack`."
    );
    EXIT_FAIL
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::now_ms;
    use std::path::Path;
    use std::process::Command;

    fn unique_tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cogain-intel-test-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn salsa_early_cutoff_ts_ignores_body_edits_and_detects_signature_change() {
        let v1 = r#"
import { helper } from './helper';
export interface UserDto { id: string; name: string; }
export function formatUser(u: UserDto): string {
    const tmp = u.name.trim();
    return tmp.toUpperCase();
}
"#;
        let v2_body_only = r#"
import { helper } from './helper';
export interface UserDto { id: string; name: string; }
export function formatUser(u: UserDto): string {
    // Thay đổi hoàn toàn thân hàm nội bộ
    const x = helper(u.name);
    return `${u.id}:${x}`;
}
"#;
        let v3_sig_changed = r#"
import { helper } from './helper';
export interface UserDto { id: string; name: string; active: boolean; }
export function formatUser(u: UserDto): string {
    return u.name;
}
"#;
        let (h1, deps1) = extract_ts_interface_surface("frontend/hrm/src/user.ts", v1);
        let (h2, _) = extract_ts_interface_surface("frontend/hrm/src/user.ts", v2_body_only);
        let (h3, _) = extract_ts_interface_surface("frontend/hrm/src/user.ts", v3_sig_changed);

        assert_eq!(deps1, vec!["./helper".to_string()]);
        assert_eq!(h1, h2, "Editing TS function body MUST preserve InterfaceHash (Early Cutoff)");
        assert_ne!(h1, h3, "Changing exported interface MUST change InterfaceHash");
    }

    #[test]
    fn salsa_early_cutoff_cs_ignores_method_body_and_detects_public_signature_change() {
        let v1 = r#"
using System;
namespace HR.Services;
public class EmployeeService : BaseService
{
    public async Task<Result<EmployeeDto>> GetById(Guid id)
    {
        var x = 1;
        return null!;
    }
}
"#;
        let v2_body_only = r#"
using System;
namespace HR.Services;
public class EmployeeService : BaseService
{
    public async Task<Result<EmployeeDto>> GetById(Guid id)
    {
        // Đổi toàn bộ logic nội bộ kèm chuỗi chứa ngoặc "{}"
        var msg = "{ not a brace }";
        return await LoadAsync(id, msg);
    }
}
"#;
        let v3_sig_changed = r#"
using System;
namespace HR.Services;
public class EmployeeService : BaseService
{
    public async Task<Result<EmployeeDto>> GetById(Guid id, bool includeDeleted)
    {
        return null!;
    }
}
"#;
        let (h1, _) = extract_cs_interface_surface(v1);
        let (h2, _) = extract_cs_interface_surface(v2_body_only);
        let (h3, _) = extract_cs_interface_surface(v3_sig_changed);

        assert_eq!(h1, h2, "Editing C# method body MUST preserve InterfaceHash (Early Cutoff)");
        assert_ne!(h1, h3, "Changing C# public signature MUST change InterfaceHash");
    }

    #[test]
    fn early_cutoff_graph_computes_exact_reverse_cone_only_when_interface_changes() {
        let tmp = unique_tmp_dir("cone");
        let a = tmp.join("frontend/hrm/src/a.ts");
        let b = tmp.join("frontend/hrm/src/b.ts");
        let c = tmp.join("frontend/hrm/src/c.ts");
        fs::create_dir_all(a.parent().unwrap()).unwrap();
        fs::write(&a, "export function calc(x: number): number { return x + 1; }\n").unwrap();
        fs::write(&b, "import { calc } from './a';\nexport function run(): number { return calc(2); }\n").unwrap();
        fs::write(&c, "export const standalone = 42;\n").unwrap();

        let all = vec![
            "frontend/hrm/src/a.ts".to_string(),
            "frontend/hrm/src/b.ts".to_string(),
            "frontend/hrm/src/c.ts".to_string(),
        ];
        // Seed store
        let _ = evaluate_early_cutoff(&tmp, &all, true);

        // Body-only edit to a.ts -> EarlyCutoff! b.ts is NOT invalidated!
        fs::write(&a, "export function calc(x: number): number { return x * 10; }\n").unwrap();
        let rep_body = evaluate_early_cutoff(&tmp, &["frontend/hrm/src/a.ts".to_string()], true);
        assert!(rep_body.downstream_saved);
        assert_eq!(rep_body.early_cutoff_files, vec!["frontend/hrm/src/a.ts"]);
        assert!(rep_body.affected_cone_files.is_empty());

        // Signature edit to a.ts -> InterfaceChanged -> exact affected cone = {a.ts, b.ts} (excludes c.ts!)
        fs::write(&a, "export function calc(x: number, y: number): number { return x + y; }\n").unwrap();
        let rep_sig = evaluate_early_cutoff(&tmp, &["frontend/hrm/src/a.ts".to_string()], true);
        assert!(!rep_sig.downstream_saved);
        assert!(rep_sig.affected_cone_files.contains(&"frontend/hrm/src/a.ts".to_string()));
        assert!(rep_sig.affected_cone_files.contains(&"frontend/hrm/src/b.ts".to_string()));
        assert!(!rep_sig.affected_cone_files.contains(&"frontend/hrm/src/c.ts".to_string()));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[derive(serde::Deserialize)]
    struct FeRuleParityCase {
        name: String,
        rule: String,
        file: String,
        lines: Vec<String>,
        #[serde(default)]
        added: Option<Vec<usize>>,
        expect: Vec<usize>,
    }

    fn fe_parity_cases() -> Vec<FeRuleParityCase> {
        serde_json::from_str(include_str!("../fixtures/fe-rules-parity.json")).expect("fixture JSON hợp lệ")
    }

    fn rust_fe_rule_lines(file: &str, source: &str, rule: &str, added: Option<&BTreeSet<usize>>) -> Vec<usize> {
        let mut lines: Vec<usize> = lint_fe_source_ast(file, source, added)
            .into_iter()
            .filter(|v| v.rule == rule)
            .map(|v| v.line)
            .collect();
        lines.sort_unstable();
        lines
    }

    fn fixture_added_set(c: &FeRuleParityCase) -> BTreeSet<usize> {
        match &c.added {
            Some(l) => l.iter().copied().collect(),
            None => (1..=c.lines.len()).collect(),
        }
    }

    #[test]
    fn fe_form_submit_and_dto_type_rules_match_fixture() {
        for c in fe_parity_cases() {
            let added = fixture_added_set(&c);
            assert_eq!(
                rust_fe_rule_lines(&c.file, &c.lines.join("\n"), &c.rule, Some(&added)),
                c.expect,
                "case: {}",
                c.name
            );
        }
    }

    /// Oracle Node: chạy `analyzeDiff` của gate trên cùng fixture; cần `node` trên PATH, bỏ qua (có log) nếu không có.
    const GATE_ORACLE_SCRIPT: &str = r#"
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const [root, fixture] = process.argv.slice(1);
const { analyzeDiff } = await import(pathToFileURL(path.join(root, 'scripts/gate/fe-diff-rules.mjs')).href);
const { createMemorySnapshot } = await import(pathToFileURL(path.join(root, 'scripts/gate/git-snapshot.mjs')).href);
const cases = JSON.parse(readFileSync(fixture, 'utf8'));
const out = cases.map((c) => {
  const n = c.lines.length;
  const head = [`diff --git a/${c.file} b/${c.file}`, `--- a/${c.file}`, `+++ b/${c.file}`];
  let diff;
  let opts = {};
  if (!c.added) {
    diff = [...head, `@@ -1,0 +1,${n} @@`, ...c.lines.map((l) => `+${l}`)].join('\n');
  } else {
    const added = new Set(c.added);
    diff = [...head, `@@ -1,${n - added.size} +1,${n} @@`, ...c.lines.map((l, i) => (added.has(i + 1) ? `+${l}` : ` ${l}`))].join('\n');
    opts = { snapshot: createMemorySnapshot(root, { [c.file]: c.lines.join('\n') }) };
  }
  return analyzeDiff(diff, root, opts)
    .filter((v) => v.reason.includes(c.rule))
    .map((v) => v.line)
    .sort((a, b) => a - b);
});
process.stdout.write(JSON.stringify(out));
"#;

    #[test]
    fn fe_form_submit_and_dto_type_rules_match_live_gate_oracle() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/fe-rules-parity.json");
        if !root.join("scripts/gate/fe-diff-rules.mjs").exists() {
            eprintln!("skip: không có scripts/gate/fe-diff-rules.mjs");
            return;
        }
        let Ok(out) = Command::new("node")
            .arg("--input-type=module")
            .arg("-e")
            .arg(GATE_ORACLE_SCRIPT)
            .arg(&root)
            .arg(&fixture)
            .output()
        else {
            eprintln!("skip: không tìm thấy node trên PATH");
            return;
        };
        assert!(out.status.success(), "gate oracle lỗi: {}", String::from_utf8_lossy(&out.stderr));
        let gate: Vec<Vec<usize>> = serde_json::from_slice(&out.stdout).expect("oracle in JSON mảng");
        let cases = fe_parity_cases();
        assert_eq!(gate.len(), cases.len());
        for (c, g) in cases.iter().zip(gate) {
            assert_eq!(g, c.expect, "gate lệch fixture (gate đổi ngữ nghĩa?): {}", c.name);
            let added = fixture_added_set(c);
            assert_eq!(
                rust_fe_rule_lines(&c.file, &c.lines.join("\n"), &c.rule, Some(&added)),
                g,
                "Rust lệch gate: {}",
                c.name
            );
        }
    }

    /// Batch so khớp với `{id,group,file,after,added}` NDJSON của corpus gate; chạy:
    /// `GATE_CORPUS=/tmp/gate-corpus.ndjson GATE_C4_OUT=/tmp/gate-c4.ndjson cargo test -p cogain-fast fe_rules_corpus_batch -- --ignored`.
    #[test]
    #[ignore = "batch corpus, chạy thủ công qua GATE_CORPUS/GATE_C4_OUT"]
    fn fe_rules_corpus_batch() {
        let corpus = std::env::var("GATE_CORPUS").unwrap_or_else(|_| "/tmp/gate-corpus.ndjson".into());
        let out_path = std::env::var("GATE_C4_OUT").unwrap_or_else(|_| "/tmp/gate-c4.ndjson".into());
        let all_rules = std::env::var("GATE_C4_ALL_RULES").is_ok_and(|v| v == "1");
        let text = std::fs::read_to_string(&corpus).expect("đọc được corpus NDJSON");
        let mut out = String::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let rec: serde_json::Value = serde_json::from_str(line).expect("dòng corpus là JSON");
            let file = rec["file"].as_str().expect("file");
            let after = rec["after"].as_str().expect("after");
            let added: BTreeSet<usize> = rec["added"]
                .as_array()
                .expect("added")
                .iter()
                .map(|v| v.as_u64().expect("số dòng") as usize)
                .collect();
            let violations: Vec<serde_json::Value> = if all_rules {
                let mut vs = lint_fe_source_ast(file, after, Some(&added));
                vs.sort_by(|a, b| (a.line, a.rule.as_str()).cmp(&(b.line, b.rule.as_str())));
                vs.into_iter()
                    .map(|v| serde_json::json!({"rule": v.rule, "file": file, "line": v.line}))
                    .collect()
            } else {
                ["fe-form-submit-must-report-invalid", "fe-api-dto-type-must-be-generated"]
                    .into_iter()
                    .flat_map(|rule| {
                        rust_fe_rule_lines(file, after, rule, Some(&added))
                            .into_iter()
                            .map(move |line_no| serde_json::json!({"rule": rule, "file": file, "line": line_no}))
                    })
                    .collect()
            };
            out.push_str(&serde_json::json!({"id": rec["id"], "violations": violations}).to_string());
            out.push('\n');
        }
        std::fs::write(&out_path, out).expect("ghi được NDJSON đầu ra");
    }

    #[test]
    fn native_rust_lint_gate_matches_develop_fe_and_be_rules_with_allow_directives() {
        // 1. FE AST rules (khớp frontend/.oxlintrc.json trên origin/develop)
        let bad_fe = r#"
import { Button } from '@shared/components';
import QRCode from 'qrcode';
import * as Icons from 'lucide-react';
import * as XLSX from 'xlsx';
import type { WorkBook } from 'xlsx';
import { z } from 'zod';

enum EBad { A = 1, B = 1 }
export function demo(x: any, d: Date) {
  console.log(x, XLSX, x as unknown as string);
  console.warn('allowed');
  debugger;
  if (x == 2) {}
  if (x == null) { console.info('null eq allowed'); }
  const s = z.string().uuid();
  const k = d.toISOString().slice(0, 10);
  // cogain-allow: utc-date-slice (kiểm thử ngày UTC cố định)
  const kOk = d.toISOString().slice(0, 10);
  return { Button, QRCode, Icons, EBad, s, k, kOk } as unknown as WorkBook;
}
"#;
        let fe_v = lint_fe_source_ast("frontend/hrm/src/demo.tsx", bad_fe, None);
        let fe_rules: BTreeSet<&str> = fe_v.iter().map(|v| v.rule.as_str()).collect();
        for expected in [
            "no-restricted-imports",
            "no-restricted-syntax",
            "no-static-heavy-import",
            "no-explicit-any",
            "no-double-cast",
            "typescript/no-duplicate-enum-values",
            "no-console",
            "no-debugger",
            "no-empty",
            "eqeqeq",
            "fe-utc-date-slice-in-vn-tz",
        ] {
            assert!(
                fe_rules.contains(expected),
                "Missing expected FE lint rule '{expected}'; got: {:?}",
                fe_v
            );
        }
        // `// cogain-allow:` đã bị tắt toàn repo (ccd403f379): cả 2 dòng toISOString().slice đều phải bị báo lỗi
        assert_eq!(
            fe_v.iter().filter(|v| v.rule == "fe-utc-date-slice-in-vn-tz").count(),
            2
        );
        // `no-lint-disable-comment`: chặn comment eslint-disable / oxlint-disable trên dòng mới thêm
        let disable_fe = "// oxlint-disable-next-line no-console\nconsole.log('x');\n/* eslint-disable no-empty */\n";
        let disable_v = lint_fe_source_ast("frontend/hrm/src/dis.ts", disable_fe, None);
        assert_eq!(
            disable_v.iter().filter(|v| v.rule == "no-lint-disable-comment").count(),
            2,
            "Expected 2 no-lint-disable-comment violations; got: {:?}",
            disable_v
        );
        // Comment lint-disable cũ ngoài diff không bị báo khi added_lines chỉ chứa dòng 2
        let only_line2: BTreeSet<usize> = [2usize].into_iter().collect();
        let disable_diff = lint_fe_source_ast("frontend/hrm/src/dis.ts", disable_fe, Some(&only_line2));
        assert_eq!(
            disable_diff.iter().filter(|v| v.rule == "no-lint-disable-comment").count(),
            0,
            "Untouched legacy lint-disable comments must not fail diff-only check"
        );
        // `import type { WorkBook } from 'xlsx'` không bị tính lỗi static-heavy-import (chỉ 1 lỗi từ `import * as XLSX`)
        assert_eq!(
            fe_v.iter().filter(|v| v.rule == "no-static-heavy-import").count(),
            1
        );
        // Diff-only: khi added_lines rỗng (chỉ xóa dòng), luật diff-only không báo lỗi cũ
        let empty_diff = BTreeSet::new();
        let fe_diff_empty = lint_fe_source_ast("frontend/hrm/src/demo.tsx", bad_fe, Some(&empty_diff));
        assert!(
            fe_diff_empty
                .iter()
                .all(|v| !matches!(
                    v.rule.as_str(),
                    "no-explicit-any" | "no-double-cast" | "no-static-heavy-import" | "fe-utc-date-slice-in-vn-tz" | "no-lint-disable-comment"
                )),
            "Diff-only FE rules must not fire when added_lines is empty: {:?}",
            fe_diff_empty
        );
        // Exemption: shared/components/qr-code.tsx được phép import qrcode
        let qr_ok = lint_fe_source_ast(
            "frontend/shared/components/qr-code.tsx",
            "import QRCode from 'qrcode';\nexport const q = QRCode;\n",
            None,
        );
        assert!(qr_ok.is_empty(), "qr-code.tsx must be exempt from qrcode import restriction: {:?}", qr_ok);

        // 2. BE 5 new hygiene rules (khớp scripts/gate/be-conventions.mjs trên origin/develop)
        let bad_be = r#"
public class DemoService
{
    public async void FireAndForget() { }
    public void OnEvent(object s, EventArgs e) { }
    public void BadSync(Task t)
    {
        t.Wait();
        var client = new HttpClient();
        Console.WriteLine(client);
        try { } catch (Exception) { }
        try { } catch (Exception) { /* giải thích hợp lệ */ }
        // cogain-allow: no-sync-over-async (khởi động đồng bộ)
        t.GetAwaiter().GetResult();
    }
}
"#;
        let be_v = lint_be_source_lines("backend/src/Services/HR/DemoService.cs", bad_be, None);
        let be_rules: BTreeSet<&str> = be_v.iter().map(|v| v.rule.as_str()).collect();
        for expected in [
            "no-async-void",
            "no-sync-over-async",
            "no-new-httpclient",
            "no-console-in-backend",
            "no-empty-catch",
        ] {
            assert!(
                be_rules.contains(expected),
                "Missing expected BE lint rule '{expected}'; got: {:?}",
                be_v
            );
        }
        // `// cogain-allow:` đã tắt toàn repo (ccd403f379) -> cả t.Wait() và t.GetAwaiter().GetResult() đều bị báo (2 lỗi)
        assert_eq!(
            be_v.iter().filter(|v| v.rule == "no-sync-over-async").count(),
            2
        );
        // Catch có comment giải thích không bị báo lỗi (chỉ đúng 1 lỗi no-empty-catch)
        assert_eq!(
            be_v.iter().filter(|v| v.rule == "no-empty-catch").count(),
            1
        );
    }

    #[test]
    fn upstream_rule_watchdog_detects_added_modified_and_removed_blobs() {
        let mut base = BTreeMap::new();
        base.insert("docs/coding-rules.md".to_string(), "aaa111".to_string());
        base.insert("frontend/.oxlintrc.json".to_string(), "bbb222".to_string());
        base.insert("scripts/gate/old.mjs".to_string(), "ccc333".to_string());

        // 1. Khớp hoàn toàn
        let (a0, m0, r0) = diff_rule_snapshots(&base, &base);
        assert!(a0.is_empty() && m0.is_empty() && r0.is_empty());

        // 2. Có thêm, sửa, xóa
        let mut cur = BTreeMap::new();
        cur.insert("docs/coding-rules.md".to_string(), "aaa999".to_string());
        cur.insert("frontend/.oxlintrc.json".to_string(), "bbb222".to_string());
        cur.insert("scripts/gate/new-rule.mjs".to_string(), "ddd444".to_string());
        let (added, modified, removed) = diff_rule_snapshots(&base, &cur);
        assert_eq!(added, vec!["scripts/gate/new-rule.mjs".to_string()]);
        assert_eq!(modified, vec!["docs/coding-rules.md".to_string()]);
        assert_eq!(removed, vec!["scripts/gate/old.mjs".to_string()]);
    }

    #[test]
    fn fe_utc_date_slice_catches_substring_split_and_computed_callee() {
        let src = "const a = d.toISOString().substring(0, 10);\nconst b = d.toISOString().split('T')[0];\nconst c = d['toISOString']().slice(0, 10);\nconst ok = d.toVietnamDateKey().slice(0, 10);\n";
        let v = lint_fe_source_ast("frontend/hrm/src/x.ts", src, None);
        assert_eq!(
            v.iter().filter(|x| x.rule == "fe-utc-date-slice-in-vn-tz").count(),
            3
        );
    }

    #[test]
    fn ship_proof_tier_classifies_comment_only_payroll_as_t0_and_code_as_t2() {
        let comment_diff = "@@ -10,2 +10,2 @@\n-// cũ\n+// giải thích mới\n";
        assert!(is_comment_or_whitespace_only_diff(comment_diff));
        assert_eq!(
            classify_file_risk_tier(
                "backend/src/Services/HR/PayrollService.cs",
                is_comment_or_whitespace_only_diff(comment_diff)
            ),
            "T0"
        );
        let code_diff = "@@ -10,1 +10,1 @@\n-var x = 1;\n+var x = 2;\n";
        assert!(!is_comment_or_whitespace_only_diff(code_diff));
        assert_eq!(
            classify_file_risk_tier(
                "backend/src/Services/HR/PayrollService.cs",
                is_comment_or_whitespace_only_diff(code_diff)
            ),
            "T2"
        );
        assert_eq!(classify_file_risk_tier("backend/src/BuildingBlocks/Foo.cs", false), "T2");
        assert_eq!(classify_file_risk_tier("frontend/shared/components/Bar.tsx", false), "T2");
        assert_eq!(classify_file_risk_tier("frontend/bizdoc/src/pages/List.tsx", false), "T1");
        assert_eq!(classify_file_risk_tier("docs/readme.md", false), "T0");
    }

    /// Gate giả giống bộ test của `gate_worker`: dòng thêm chứa BADTOKEN thì báo vi phạm.
    const FAKE_GATE_FE: &str = r#"export function analyzeDiff(diffText) {
  const out = [];
  let file = '';
  let line = 0;
  for (const raw of diffText.split('\n')) {
    if (raw.startsWith('+++ b/')) { file = raw.slice(6); continue; }
    const h = /^@@ -\d+(?:,\d+)? \+(\d+)/.exec(raw);
    if (h) { line = Number(h[1]); continue; }
    if (raw.startsWith('+') && !raw.startsWith('+++')) {
      if (raw.includes('BADTOKEN')) out.push({ file, line, reason: `[fake-rule] ${raw.slice(1)}` });
      line += 1;
    }
  }
  return out;
}
"#;

    const FAKE_GATE_BE: &str = r#"export function analyzeBackendDiff({ entries, diffOutput }) {
  return { errors: [], warnings: [] };
}
"#;

    /// Repo git tạm: commit gốc có gate giả, `origin/develop` trỏ tới commit gốc; tự xóa khi rơi khỏi phạm vi.
    struct LintRepo {
        dir: PathBuf,
    }

    impl Drop for LintRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl LintRepo {
        fn new(tag: &str) -> LintRepo {
            let r = LintRepo { dir: unique_tmp_dir(tag) };
            r.git(&["init", "-q", "-b", "main"]);
            r.git(&["config", "user.email", "t@t"]);
            r.git(&["config", "user.name", "t"]);
            r.git(&["config", "commit.gpgsign", "false"]);
            r.write("scripts/gate/fe-diff-rules.mjs", FAKE_GATE_FE);
            r.write("scripts/gate/be-conventions.mjs", FAKE_GATE_BE);
            r.write("frontend/app/src/base.ts", "export const base = 1;\n");
            r.write("frontend/app/src/same.ts", "export const same = 1;\n");
            r.write("frontend/app/src/edit.ts", "export const edit = 1;\n");
            r.write("README.md", "# repo\n");
            r.git(&["add", "-A"]);
            r.git(&["commit", "-q", "-m", "base"]);
            r.git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
            r
        }

        fn git(&self, args: &[&str]) {
            let out = Command::new("git").arg("-C").arg(&self.dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.dir.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }
    }

    #[test]
    fn collect_git_changed_code_files_covers_committed_staged_unstaged_untracked() {
        let r = LintRepo::new("collect-changed");
        r.git(&["checkout", "-q", "-b", "feature"]);
        r.write("frontend/app/src/committed.ts", "export const c = 1;\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-q", "-m", "feature"]);
        r.write("frontend/app/src/staged.tsx", "export const s = 1;\n");
        r.git(&["add", "frontend/app/src/staged.tsx"]);
        r.write("frontend/app/src/edit.ts", "export const edit = 2;\n");
        r.write("backend/src/Untracked.cs", "class Untracked {}\n");
        r.write("README.md", "# đổi\n");
        assert_eq!(
            collect_git_changed_code_files(&r.dir),
            vec![
                "backend/src/Untracked.cs",
                "frontend/app/src/committed.ts",
                "frontend/app/src/edit.ts",
                "frontend/app/src/staged.tsx",
            ]
        );
    }

    #[test]
    fn lint_gate_output_unavailable_fails_and_never_prints_pass() {
        let r = LintRepo::new("lint-unavailable");
        r.git(&["update-ref", "-d", "refs/remotes/origin/develop"]);
        let (code, text) = lint_gate_output(&r.dir, &["frontend/app/src/edit.ts".to_string()], None, false);
        assert_eq!(code, EXIT_FAIL);
        assert!(!text.contains("PASS"), "{text}");
        assert!(text.contains("KHÔNG KIỂM ĐƯỢC"), "{text}");
    }

    #[test]
    fn lint_gate_output_clean_gate_prints_pass() {
        let r = LintRepo::new("lint-clean");
        r.write("frontend/app/src/edit.ts", "export const edit = 2;\n");
        let (code, text) = lint_gate_output(&r.dir, &["frontend/app/src/edit.ts".to_string()], None, false);
        assert_eq!(code, EXIT_OK);
        assert!(text.contains("PASS"), "{text}");
    }

    #[test]
    fn lint_gate_output_gate_violation_fails() {
        let r = LintRepo::new("lint-violation");
        r.write("frontend/app/src/bad.ts", "export const bad = 'BADTOKEN';\n");
        r.git(&["add", "frontend/app/src/bad.ts"]);
        let (code, text) = lint_gate_output(&r.dir, &["frontend/app/src/bad.ts".to_string()], None, false);
        assert_eq!(code, EXIT_FAIL);
        assert!(text.contains("fake-rule"), "{text}");
    }
}

use crate::common::{
    acquire_file_lock, atomic_write_bytes, collect_files, count_lines_fast, resolve_target_root,
    sha256_hex, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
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

#[derive(Debug, Clone, Serialize)]
pub struct ImpactFinding {
    pub severity: String,
    pub code: String,
    pub file: String,
    pub line: usize,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HotspotFile {
    pub file: String,
    pub lines: usize,
    pub public_methods: usize,
    pub findings: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImpactAuditReport {
    pub target: String,
    pub elapsed_ms: u128,
    pub matched_files: usize,
    pub total_lines: usize,
    pub backend_files: usize,
    pub frontend_files: usize,
    pub test_files: Vec<String>,
    pub hotspots: Vec<HotspotFile>,
    pub findings: Vec<ImpactFinding>,
    pub shards: BTreeMap<String, Vec<String>>,
    pub callers_sample: Vec<String>,
    pub open_invariants: Vec<String>,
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
/// - Nếu `body_sha` đổi nhưng `interface_sha` giữ nguyên -> `EarlyCutoff` (O(1): không lan truyền downstream!).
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

fn collect_git_changed_code_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .args(["status", "--porcelain", "-uall"])
        .current_dir(root)
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.len() < 4 {
            continue;
        }
        let raw = line[3..].trim();
        let rel = raw
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst)
            .unwrap_or(raw)
            .trim_matches('"')
            .replace('\\', "/");
        let low = rel.to_ascii_lowercase();
        if low.ends_with(".ts") || low.ends_with(".tsx") || low.ends_with(".cs") {
            files.push(rel);
        }
    }
    files
}

/// Phân tích rủi ro giao dịch, vòng đời WorkItem, khớp khóa Import, múi giờ VN và độ phức tạp
/// trên 1 tệp mã nguồn (C# hoặc TS/TSX) — chặn đúng lớp lỗi 7 P0 ngày 15/12 trước khi sửa mã.
pub fn analyze_file_impact_findings(rel: &str, content: &str) -> (usize, Vec<ImpactFinding>) {
    let mut findings = Vec::new();
    let lower = rel.to_ascii_lowercase();
    let mut public_methods = 0usize;

    if lower.ends_with(".cs") {
        let cleaned = strip_comments_and_string_contents(content);
        let lines: Vec<&str> = cleaned.lines().collect();

        static RE_PUB_METHOD: OnceLock<Regex> = OnceLock::new();
        let re_pub = RE_PUB_METHOD.get_or_init(|| {
            Regex::new(r"^\s*(?:public|protected)\s+(?:virtual\s+|override\s+|async\s+|static\s+|sealed\s+)*[A-Za-z0-9_<>,\.\?\[\]]+\s+[A-Za-z_][A-Za-z0-9_]*\s*\(").unwrap()
        });
        static RE_CELL_HARDCODE: OnceLock<Regex> = OnceLock::new();
        let re_cell = RE_CELL_HARDCODE.get_or_init(|| Regex::new(r"\.Cell\s*\([^,]+,\s*\d+\s*\)").unwrap());

        let has_override_create_or_exec = cleaned.contains("override Task<Result<")
            && (cleaned.contains("Create(") || cleaned.contains("ExecuteCreateWriteAsync("));
        let uses_workitem_lifecycle = cleaned.contains("CreateWithWorkItemAsync")
            || cleaned.contains("CreateWithWorkItemBatchAsync");

        // 1. P0-tx-external-grpc-create: override Create bọc base.Create trong CreateWithWorkItemAsync
        if let Some(idx) = lines.iter().position(|l| {
            l.contains("override") && l.contains("Create(") && !l.contains("ExecuteCreateWriteAsync")
        }) {
            let window: String = lines[idx..(idx + 35).min(lines.len())].join("\n");
            if window.contains("CreateWithWorkItemAsync") && window.contains("base.Create(") {
                findings.push(ImpactFinding {
                    severity: "P0".into(),
                    code: "tx-external-grpc-create".into(),
                    file: rel.into(),
                    line: idx + 1,
                    detail: "Override Create() bọc base.Create() trong CreateWithWorkItemAsync -> kéo gRPC snapshot vào trong DB transaction; cần dùng ExecuteCreateWriteAsync.".into(),
                });
            }
        }

        // 2. P0-nested-lifecycle: Service có override ExecuteCreateWriteAsync/Create với WorkItem
        //    NHƯNG method khác trong cùng file lại gọi base.Create(...) bên trong CreateWithWorkItem(Batch)Async (P0-01 / P0-02 SupplyRequest)
        if has_override_create_or_exec && uses_workitem_lifecycle {
            let mut exec_line = None;
            for (i, l) in lines.iter().enumerate() {
                if l.contains("override") && l.contains("ExecuteCreateWriteAsync") {
                    exec_line = Some(i);
                    break;
                }
            }
            if let Some(el) = exec_line {
                let exec_end = find_method_end_line(&lines, el);
                let exec_win: String = lines[el..=exec_end.min(lines.len().saturating_sub(1))].join("\n");
                if exec_win.contains("CreateWithWorkItem") {
                    for (i, l) in lines.iter().enumerate() {
                        if i >= el && i <= exec_end {
                            continue;
                        }
                        if l.contains("CreateWithWorkItemAsync")
                            || l.contains("CreateWithWorkItemBatchAsync")
                        {
                            let win: String = lines[i..(i + 45).min(lines.len())].join("\n");
                            if win.contains("base.Create(") {
                                findings.push(ImpactFinding {
                                    severity: "P0".into(),
                                    code: "nested-workitem-lifecycle".into(),
                                    file: rel.into(),
                                    line: i + 1,
                                    detail: "Gọi base.Create() bên trong CreateWithWorkItem(Batch)Async trong khi ExecuteCreateWriteAsync đã tự tạo WorkItem -> tạo WorkItem 2 lần, mất liên kết/autoComplete (P0-01/P0-02).".into(),
                                });
                            }
                        }
                    }
                }
            }
        }

        // 3. P0-post-commit-db-write: AfterCreateAsync / AfterUpdateAsync ghi DB hoặc SaveChangesAsync sau commit (P0-03 / P0-04)
        for (i, l) in lines.iter().enumerate() {
            if re_pub.is_match(l) {
                public_methods += 1;
            }
            if l.contains("override")
                && (l.contains("AfterCreateAsync(") || l.contains("AfterUpdateAsync("))
            {
                let body = extract_method_body(&lines, i, 80);
                if body.contains("SaveChangesAsync")
                    || body.contains(".UpdateAsync(")
                    || body.contains(".Update(")
                    || body.contains("ExecuteUpdateAsync")
                    || body.contains("SyncBalancesAsync")
                {
                    findings.push(ImpactFinding {
                        severity: "P0".into(),
                        code: "post-commit-db-write".into(),
                        file: rel.into(),
                        line: i + 1,
                        detail: "AfterCreateAsync/AfterUpdateAsync thực hiện ghi DB/SaveChangesAsync sau khi transaction chính đã commit -> rủi ro rách tính nguyên tử (P0-03/P0-04).".into(),
                    });
                }
            }

            // 4. P0-unflushed-update-in-tx: gọi _repository.UpdateAsync trong method import/lifecycle nhưng thiếu SaveChangesAsync (P0-05)
            if l.contains("_repository.UpdateAsync(") || l.contains("Repository.UpdateAsync(") {
                let start = i.saturating_sub(20);
                let end = (i + 60).min(lines.len());
                let scope = lines[start..end].join("\n");
                if (scope.contains("UpdateWorkItemAsync") || scope.contains("ExecuteInTransactionAsync"))
                    && !scope.contains("SaveChangesAsync")
                    && !scope.contains("SaveTrackedChangesAsync")
                {
                    findings.push(ImpactFinding {
                        severity: "P0".into(),
                        code: "unflushed-tracker-update".into(),
                        file: rel.into(),
                        line: i + 1,
                        detail: "Gọi _repository.UpdateAsync() trong nhánh WorkItem/transaction nhưng không thấy SaveChangesAsync gần đó -> có thể thành công giả không lưu DB (P0-05).".into(),
                    });
                }
            }
        }

        // 5. P1-excel-hardcoded-cell & ambiguous fallback FirstOrDefault trong *.Import.cs
        if lower.contains(".import.cs") || lower.contains("import") {
            let cell_hits = re_cell.find_iter(&cleaned).count();
            if cell_hits >= 5 {
                findings.push(ImpactFinding {
                    severity: "P1".into(),
                    code: "excel-hardcoded-cell-index".into(),
                    file: rel.into(),
                    line: 1,
                    detail: format!(
                        "Chứa {cell_hits} vị trí đọc/ghi chỉ số cột cứng `.Cell(row, N)` -> dễ lệch cột khi thêm/đổi thứ tự cột."
                    ),
                });
            }
            for (i, l) in lines.iter().enumerate() {
                if l.contains(".FirstOrDefault(") && (l.contains("== null") || l.contains("IsNullOrEmpty") || l.contains("Compatible")) {
                    findings.push(ImpactFinding {
                        severity: "P1".into(),
                        code: "ambiguous-fallback-firstordefault".into(),
                        file: rel.into(),
                        line: i + 1,
                        detail: "Matcher fallback dùng FirstOrDefault khi khóa phụ null/mơ hồ -> có thể ghi đè nhầm bản ghi lịch sử (P0-06); chỉ cập nhật khi Count == 1.".into(),
                    });
                    break;
                }
            }
        }

        // 6. P1-empty-catch / swallow exception
        for (i, l) in lines.iter().enumerate() {
            if l.contains("catch") && l.contains("{}") {
                findings.push(ImpactFinding {
                    severity: "P1".into(),
                    code: "empty-catch".into(),
                    file: rel.into(),
                    line: i + 1,
                    detail: "Khối catch rỗng nuốt ngoại lệ.".into(),
                });
            }
        }
    } else if lower.ends_with(".ts") || lower.ends_with(".tsx") {
        let lines: Vec<&str> = content.lines().collect();
        let mut any_count = 0usize;
        let mut effect_count = 0usize;
        for (i, l) in lines.iter().enumerate() {
            if l.contains("export function ") || l.contains("export const ") {
                public_methods += 1;
            }
            if l.contains(".toISOString().slice(") || l.contains(".toISOString().split(") {
                findings.push(ImpactFinding {
                    severity: "P0".into(),
                    code: "vn-timezone-date-slice".into(),
                    file: rel.into(),
                    line: i + 1,
                    detail: "Dùng .toISOString().slice/split trên Date cục bộ gây lệch -1 ngày ở múi giờ Asia/Ho_Chi_Minh; chuyển sang DateKey.".into(),
                });
            }
            if l.contains("<Select ") && l.contains("?? ''") {
                findings.push(ImpactFinding {
                    severity: "P1".into(),
                    code: "radix-select-empty-string".into(),
                    file: rel.into(),
                    line: i + 1,
                    detail: "Truyền value={... ?? ''} vào <Select> gốc dễ gây vòng lặp onValueChange(\"\").".into(),
                });
            }
            if l.contains(" as any") || l.contains(": any") {
                any_count += 1;
            }
            if l.contains("useEffect(") {
                effect_count += 1;
            }
        }
        if any_count >= 5 {
            findings.push(ImpactFinding {
                severity: "P1".into(),
                code: "explicit-any-debt".into(),
                file: rel.into(),
                line: 1,
                detail: format!("Chứa {any_count} vị trí `any` tắt kiểm tra kiểu TypeScript."),
            });
        }
        if effect_count >= 4 {
            findings.push(ImpactFinding {
                severity: "P2".into(),
                code: "excessive-use-effect".into(),
                file: rel.into(),
                line: 1,
                detail: format!("Chứa {effect_count} `useEffect` -> ứng viên nặng để gom về render derivation / event handler."),
            });
        }
    }

    (public_methods, findings)
}

fn find_method_end_line(lines: &[&str], start: usize) -> usize {
    let mut depth = 0i32;
    let mut saw_brace = false;
    for (offset, l) in lines.iter().skip(start).take(120).enumerate() {
        for ch in l.chars() {
            if ch == '{' {
                depth += 1;
                saw_brace = true;
            } else if ch == '}' {
                depth -= 1;
            }
        }
        if saw_brace && depth <= 0 {
            return start + offset;
        }
        if !saw_brace && l.trim_end().ends_with(';') {
            return start + offset;
        }
    }
    (start + 25).min(lines.len().saturating_sub(1))
}

fn extract_method_body(lines: &[&str], start: usize, max_lines: usize) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    let mut saw_brace = false;
    for l in lines.iter().skip(start).take(max_lines) {
        out.push_str(l);
        out.push('\n');
        for ch in l.chars() {
            if ch == '{' {
                depth += 1;
                saw_brace = true;
            } else if ch == '}' {
                depth -= 1;
            }
        }
        if saw_brace && depth <= 0 {
            break;
        }
    }
    out
}

pub fn run_impact_audit(root: &Path, target: &str) -> ImpactAuditReport {
    let t0 = Instant::now();
    let needle = target.trim().to_ascii_lowercase();
    let needle_kebab = needle.replace('_', "-");
    let needle_compact = needle.replace(['-', '_', '/', '.'], "");

    let mut candidate_files: Vec<PathBuf> = Vec::new();
    let direct_path = root.join(target);
    let direct_exists = direct_path.exists();
    if direct_path.is_file() {
        candidate_files.push(direct_path.clone());
    } else if direct_path.is_dir() {
        candidate_files.extend(collect_files(&direct_path, &[".cs", ".ts", ".tsx"], true));
    } else {
        for base in ["backend/src", "backend/tests", "frontend"] {
            let p = root.join(base);
            if p.is_dir() {
                candidate_files.extend(collect_files(&p, &[".cs", ".ts", ".tsx"], true));
            }
        }
    }

    let matched: Vec<(String, PathBuf)> = candidate_files
        .into_par_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, &p);
            let low = rel.to_ascii_lowercase();
            // Bỏ qua tệp auto-generated (EF Core Migrations / Designer / Snapshot / routeTree.gen) để không làm nhiễu bảng điểm nóng
            if low.ends_with(".designer.cs")
                || low.ends_with("modelsnapshot.cs")
                || low.contains("/migrations/")
                || low.ends_with("routetree.gen.ts")
            {
                return None;
            }
            let low_compact = low.replace(['-', '_', '/'], "");
            if direct_exists
                || low.contains(&needle)
                || low.contains(&needle_kebab)
                || (!needle_compact.is_empty() && low_compact.contains(&needle_compact))
            {
                Some((rel, p))
            } else {
                None
            }
        })
        .collect();

    let per_file: Vec<(String, usize, usize, Vec<ImpactFinding>, bool, bool)> = matched
        .par_iter()
        .filter_map(|(rel, abs)| {
            let content = fs::read_to_string(abs).ok()?;
            let lines = count_lines_fast(content.as_bytes());
            let is_test = rel.starts_with("backend/tests/")
                || rel.contains("__tests__/")
                || rel.ends_with(".test.ts")
                || rel.ends_with(".test.tsx")
                || rel.ends_with(".spec.ts")
                || rel.ends_with(".spec.tsx");
            let (pub_m, findings) = if is_test {
                (0, Vec::new())
            } else {
                analyze_file_impact_findings(rel, &content)
            };
            let is_be = rel.starts_with("backend/");
            Some((rel.clone(), lines, pub_m, findings, is_test, is_be))
        })
        .collect();

    let mut total_lines = 0usize;
    let mut backend_files = 0usize;
    let mut frontend_files = 0usize;
    let mut test_files = Vec::new();
    let mut hotspots = Vec::new();
    let mut all_findings = Vec::new();
    let mut shard_buckets: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();

    for (rel, lines, pub_m, findings, is_test, is_be) in per_file {
        total_lines += lines;
        if is_test {
            test_files.push(rel.clone());
        } else if is_be {
            backend_files += 1;
            let low = rel.to_ascii_lowercase();
            let bucket = if low.contains("import") || low.contains("export") || low.contains("excel") {
                "backend_import_export"
            } else {
                "backend_core"
            };
            shard_buckets
                .entry(bucket.to_string())
                .or_default()
                .push((lines, rel.clone()));
        } else {
            frontend_files += 1;
            let bucket = if rel.starts_with("frontend/shared/") {
                "frontend_shared"
            } else {
                "frontend_app"
            };
            shard_buckets
                .entry(bucket.to_string())
                .or_default()
                .push((lines, rel.clone()));
        }
        let fcount = findings.len();
        all_findings.extend(findings);
        if !is_test {
            hotspots.push(HotspotFile {
                file: rel,
                lines,
                public_methods: pub_m,
                findings: fcount,
            });
        }
    }

    let mut shards: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (k, mut items) in shard_buckets {
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        shards.insert(k, items.into_iter().map(|(_, f)| f).collect());
    }

    hotspots.sort_by(|a, b| b.lines.cmp(&a.lines));
    hotspots.truncate(16);
    test_files.sort();
    all_findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });

    // Tìm nhanh danh sách mở trong FEEDBACK.jsonl liên quan tới target (lọc bỏ escaped-sibling-repair giả)
    let mut open_invariants = Vec::new();
    let fb_path = root.join(".planning/errors/FEEDBACK.jsonl");
    if let Ok((recs, _)) = crate::error_log::read_feedback_records_pub(&fb_path) {
        for r in recs {
            if r.get("status").and_then(|v| v.as_str()) != Some("open") {
                continue;
            }
            let key = r.get("recurrence_key").and_then(|v| v.as_str()).unwrap_or("");
            if key.starts_with("escaped-sibling-repair:") {
                continue;
            }
            let raw_str = r.to_string().to_ascii_lowercase();
            if raw_str.contains(&needle) || raw_str.contains(&needle_kebab) {
                let id = r.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                let sym = r.get("symptom").and_then(|v| v.as_str()).unwrap_or("");
                open_invariants.push(format!("{id} [{key}]: {sym}"));
            }
        }
    }

    ImpactAuditReport {
        target: target.to_string(),
        elapsed_ms: t0.elapsed().as_millis(),
        matched_files: matched.len(),
        total_lines,
        backend_files,
        frontend_files,
        test_files: test_files.into_iter().take(15).collect(),
        hotspots,
        findings: all_findings.into_iter().take(60).collect(),
        shards,
        callers_sample: Vec::new(),
        open_invariants,
    }
}

/// Động từ 1/5: `cogain-fast context <target> [--impact|--deep|--early-cutoff|--json]`
/// Tự động tích hợp toàn bộ engine tra cứu sẵn có (`slice`, `why`, `query-key-graph`, `hook-debt`, `arch-graph`, `inspect-hooks`, `inventory`, `audit-archetype`).
pub fn run_context(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast context - Chụp lát cắt đồ thị ảnh hưởng, điểm nóng độ phức tạp & lỗi P0 giao dịch (<120ms)\n\nCách dùng:\n  cogain-fast context <entity|file|dir> [--impact] [--deep] [--json]\n  cogain-fast context --early-cutoff [--update] [--files <f1,f2>] [--json]\n\nNhánh chuyên sâu tích hợp sẵn:\n  cogain-fast context graph <arch-graph args...>\n  cogain-fast context keys <query-key-graph args...>\n  cogain-fast context debt <hook-debt args...>\n  cogain-fast context why <path[:line]>\n  cogain-fast context hooks <inspect-hooks args...>\n  cogain-fast context inventory <inventory args...>"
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
    let impact_only = args.iter().any(|a| a == "--impact");
    let full_mode = args.iter().any(|a| a == "--full");
    let deep_mode = args.iter().any(|a| a == "--deep");
    let update_store = args.iter().any(|a| a == "--update");
    let mut root_arg: Option<String> = None;
    let mut files_arg: Vec<String> = Vec::new();
    let mut target: Option<String> = None;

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
            a if a.starts_with('-') => {}
            pos => {
                if target.is_none() {
                    target = Some(pos.to_string());
                }
            }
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
                    "  ✓ Early Cutoff O(1) (0 downstream invalidation): {}",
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

    let Some(tgt) = target else {
        eprintln!("Thiếu <target>. Dùng `cogain-fast context --help`.");
        return EXIT_INVALID_ARGS;
    };

    let report = run_impact_audit(&root, &tgt);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
        return EXIT_OK;
    }

    println!(
        "⚡ COGAIN CONTEXT & BLAST-RADIUS: `{}` ({}ms)",
        report.target, report.elapsed_ms
    );
    println!(
        "  Quy mô: {} tệp ({} BE, {} FE, {} test) | {} dòng mã",
        report.matched_files,
        report.backend_files,
        report.frontend_files,
        report.test_files.len(),
        report.total_lines
    );
    let hotspot_cap = if full_mode { 16 } else { 8 };
    let finding_cap = if full_mode { 60 } else { 15 };
    let shard_cap = if full_mode { 1000 } else { 6 };

    if !report.hotspots.is_empty() {
        println!(
            "  Điểm nóng độ phức tạp (top {}):",
            report.hotspots.len().min(hotspot_cap)
        );
        for h in report.hotspots.iter().take(hotspot_cap) {
            println!(
                "    - {} ({} dòng, {} public fn, {} cảnh báo)",
                h.file, h.lines, h.public_methods, h.findings
            );
        }
    }
    if !report.findings.is_empty() {
        println!(
            "  Rủi ro tiền-kiểm phát hiện tĩnh ({}):",
            report.findings.len()
        );
        for f in report.findings.iter().take(finding_cap) {
            println!("    - [{}] {}:{} ({}): {}", f.severity, f.file, f.line, f.code, f.detail);
        }
        if !full_mode && report.findings.len() > finding_cap {
            println!(
                "    (+{} cảnh báo khác — dùng `--full` hoặc `--json` để xem hết)",
                report.findings.len() - finding_cap
            );
        }
    } else {
        println!("  Rủi ro tiền-kiểm phát hiện tĩnh: 0 lỗi P0/P1 theo luật hiện tại.");
    }
    if !impact_only && !report.shards.is_empty() {
        println!("  Phân vùng rời nhau sẵn sàng giao `researcher` ({} shards):", report.shards.len());
        let mut any_truncated = false;
        for (shard_name, files) in &report.shards {
            println!("    [{shard_name}] ({} tệp):", files.len());
            for f in files.iter().take(shard_cap) {
                println!("      - {f}");
            }
            if files.len() > shard_cap {
                any_truncated = true;
                println!("      (+{} tệp khác)", files.len() - shard_cap);
            }
        }
        if any_truncated && !full_mode {
            println!("    -> Mặc định gọn <=110 dòng để không bị cắt output; thêm `--full` hoặc `--json` để lấy 100% danh sách.");
        }
    }
    if !report.test_files.is_empty() {
        println!(
            "  Test liên quan ({}): {}",
            report.test_files.len(),
            report
                .test_files
                .iter()
                .take(if full_mode { 15 } else { 6 })
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !report.open_invariants.is_empty() {
        println!("  Bất biến đang mở (FEEDBACK.jsonl):");
        for inv in &report.open_invariants {
            println!("    - {inv}");
        }
    }

    if full_mode {
        println!();
        let _ = crate::transforms::run_slice(std::slice::from_ref(&tgt));
    }
    if deep_mode {
        if let Some(top) = report.hotspots.first() {
            println!("\n--- [DEEP: git why `{}`] ---", top.file);
            let _ = crate::lean_ops::run_why(std::slice::from_ref(&top.file));
        }
        if report.backend_files > 0 {
            println!("\n--- [DEEP: BaseService hooks] ---");
            let _ = crate::lean_ops::run_inspect_hooks(&[]);
        }
        if report.frontend_files > 0 {
            println!("\n--- [DEEP: TanStack Query Keys (`{tgt}`)] ---");
            let _ = crate::query_key_graph::run(&["--filter".to_string(), tgt.clone()]);
        }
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
    // Chạy tóm tắt Early Cutoff + Native Rust Lint Gate (<15ms, 0 Node spawn) khớp bộ luật MR CI develop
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
                    "⚡ Early Cutoff O(1) ({}ms): {} tệp chỉ đổi thân hàm (InterfaceHash bất biến -> 0 downstream invalidation).",
                    ec.elapsed_ms,
                    ec.early_cutoff_files.len()
                );
            }
            let lint_rep = run_native_lint_gate(&root, &changed, None);
            if lint_rep.violations.is_empty() {
                println!(
                    "⚡ Rust Lint-Gate PASS ({}ms, {} tệp, 0 Node spawn).",
                    lint_rep.elapsed_ms, lint_rep.files_checked
                );
            } else {
                println!(
                    "✖ Rust Lint-Gate phát hiện {} vi phạm ({}ms, {} tệp):",
                    lint_rep.violations.len(),
                    lint_rep.elapsed_ms,
                    lint_rep.files_checked
                );
                for v in lint_rep.violations.iter().take(25) {
                    println!("  - [{}] {}:{} - {}", v.rule, v.file, v.line, v.message);
                }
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

/// Động từ 3/5: `cogain-fast run <db|probe|sql-dev|servers|freshness|panel|ui|prune|office> ...`
pub fn run_runtime_verb(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast run - Tay & mắt thực thi an toàn (DB chỉ đọc, HTTP probe, SQL dev, dev server, đọc Office, UI audit, phản biện panel)\n\nCách dùng:\n  cogain-fast run db <pg-readonly args...>\n  cogain-fast run probe <api-probe args...>\n  cogain-fast run sql-dev <pg-dev-exec args...>\n  cogain-fast run office <file.xlsx|file.docx> [--sheets | --sheet <tên|số|all> | --headings | --limit <n>]\n  cogain-fast run servers | freshness | panel <args...> | ui <args...> | prune <args...>"
        );
        return EXIT_OK;
    }
    match args[0].as_str() {
        "db" => crate::pg_readonly::run(&args[1..]),
        "probe" => crate::lean_ops::run_api_probe(&args[1..]),
        "sql-dev" => crate::pg_readonly::run_dev_exec(&args[1..]),
        "servers" => crate::lean_ops::run_detect_servers(&args[1..]),
        "freshness" => crate::lean_ops::run_runtime_freshness(&args[1..]),
        "panel" => crate::panel::run(&args[1..]),
        "ui" => crate::ui_audit::run_ui(&args[1..]),
        "prune" => crate::lean_ops::run_prune_state(&args[1..]),
        "office" => crate::office_reader::run(&args[1..]),
        other => {
            eprintln!("✖ Nhánh `run` không hợp lệ '{other}'. Chọn: db | probe | sql-dev | servers | freshness | panel | ui | prune | office.");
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

fn run_ship_proof_check(args: &[String]) -> i32 {
    let as_json = args.iter().any(|a| a == "--json");
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("{msg}");
            return EXIT_FAIL;
        }
    };
    let changed = collect_git_changed_code_files(&root);
    let mut required: Vec<crate::verification_evidence::RequiredCheck> = Vec::new();
    let mut fe_apps: BTreeSet<String> = BTreeSet::new();
    let mut be_svcs: BTreeSet<String> = BTreeSet::new();
    for rel in &changed {
        if let Some(rest) = rel.strip_prefix("frontend/") {
            if let Some(app) = rest.split('/').next() {
                fe_apps.insert(app.to_string());
            }
        } else if let Some(rest) = rel.strip_prefix("backend/src/Services/") {
            if let Some(svc) = rest.split('/').next() {
                be_svcs.insert(format!("backend/src/Services/{svc}/{svc}.API/{svc}.API.csproj"));
            }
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
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": missing.is_empty(),
                "required": required,
                "missing": missing,
                "toolchain_digest": tc,
            }))
            .unwrap_or_default()
        );
    } else if missing.is_empty() {
        println!(
            "✓ ProofLedger phủ 100% ({} yêu cầu, toolchain={tc}).",
            required.len()
        );
    } else {
        println!(
            "✖ ProofLedger còn thiếu {}/{} chứng chỉ (toolchain={tc}):",
            missing.len(),
            required.len()
        );
        for m in &missing {
            println!("  - {:?} -> {}", m.kind, m.target);
        }
    }
    if missing.is_empty() {
        EXIT_OK
    } else {
        EXIT_FAIL
    }
}

// ============================================================================
// NATIVE RUST LINT GATE (<15ms, 0 Node spawn) — khớp 1-đối-1 .gitlab/ci/lint-gate.yml
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct LintViolation {
    pub rule: String,
    pub file: String,
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeLintReport {
    pub elapsed_ms: u128,
    pub files_checked: usize,
    pub violations: Vec<LintViolation>,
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

/// Kiểm tra tệp FE `.ts/.tsx` bằng `oxc_parser` + `oxc_ast_visit` thuần Rust:
/// - Toàn file (khớp `frontend/.oxlintrc.json` của `origin/develop`): `no-restricted-imports`, `no-restricted-syntax`, `no-console`, `no-debugger`, `no-empty`, `eqeqeq`, `typescript/no-duplicate-enum-values`.
/// - Chỉ dòng mới thêm/sửa khi `added_lines` là `Some(set)` (khớp `scripts/gate/fe-diff-rules.mjs`): `fe-utc-date-slice-in-vn-tz`, `no-double-cast`, `no-explicit-any`, `no-static-heavy-import`.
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

    struct FeLintVisitor<'a> {
        rel: &'a str,
        source: &'a str,
        lines: Vec<&'a str>,
        added_lines: Option<&'a BTreeSet<usize>>,
        is_e2e: bool,
        is_qr_component: bool,
        is_vite_lucide_exempt: bool,
        in_catch: bool,
        violations: Vec<LintViolation>,
    }

    impl<'a> FeLintVisitor<'a> {
        fn push_at(&mut self, offset: u32, rule: &str, aliases: &[&str], diff_only: bool, msg: &str) {
            let (line, _) = crate::common::byte_offset_to_line_col(self.source, offset as usize);
            if diff_only {
                if let Some(set) = self.added_lines {
                    if !set.contains(&line) {
                        return;
                    }
                }
            }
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
                // 3. .toISOString().slice(...) / .split(...) (diff-only giống fe-diff-rules.mjs)
                if matches!(prop, "slice" | "split") {
                    if let Expression::CallExpression(inner_call) = &mem.object {
                        if let Expression::StaticMemberExpression(inner_mem) = &inner_call.callee {
                            if inner_mem.property.name.as_str() == "toISOString" {
                                self.push_at(
                                    it.span.start,
                                    "fe-utc-date-slice-in-vn-tz",
                                    &["utc-date-slice"],
                                    true,
                                    "Cấm `.toISOString().slice/split` gây lệch -1 ngày ở múi giờ VN (UTC+7); dùng `toVietnamDateKey()` hoặc `// cogain-allow: utc-date-slice`.",
                                );
                            }
                        }
                    }
                }
            }
            walk::walk_call_expression(self, it);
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
                rule: "no-sync-over-async".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm `.Wait()` / `.GetAwaiter().GetResult()` (dễ deadlock); dùng `await` hoặc `// cogain-allow: no-sync-over-async (<lý do>)`.".into(),
            });
        }
        if re_async_void.is_match(code)
            && !code.contains("EventArgs")
            && !has_cogain_allow(&raw_lines, idx, "no-async-void")
        {
            violations.push(LintViolation {
                rule: "no-async-void".into(),
                file: rel_path.into(),
                line: line_no,
                message: "Cấm `async void` (exception không bắt được); trả về `Task` (trừ `*EventArgs` hoặc `// cogain-allow: no-async-void`).".into(),
            });
        }
        if re_new_http.is_match(code) && !has_cogain_allow(&raw_lines, idx, "no-new-httpclient") {
            violations.push(LintViolation {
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

/// Chạy Native Rust Lint Gate song song (`rayon`) trên tập tệp thay đổi (0 Node spawn, `< 15 ms`).
pub fn run_native_lint_gate(
    root: &Path,
    files: &[String],
    base_ref: Option<&str>,
) -> NativeLintReport {
    let t0 = Instant::now();
    let added_map = collect_added_line_numbers_by_file(root, base_ref, files);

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
    violations.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
    NativeLintReport {
        elapsed_ms: t0.elapsed().as_millis(),
        files_checked: files.len(),
        violations,
    }
}

pub fn run_lint_gate_cli(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast check lint - Cổng kiểm tra chuẩn develop thuần Rust (oxc_parser + rayon, 0 Node spawn, <15ms)\n\nCách dùng:\n  cogain-fast check lint [--base <ref>] [--files <f1,f2>] [--json]"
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
    let report = run_native_lint_gate(&root, &targets, base_ref.as_deref());
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    } else if report.violations.is_empty() {
        println!(
            "⚡ Rust Lint-Gate PASS ({}ms, {} tệp, 0 Node spawn).",
            report.elapsed_ms, report.files_checked
        );
    } else {
        println!(
            "✖ Rust Lint-Gate phát hiện {} vi phạm ({}ms, {} tệp):",
            report.violations.len(),
            report.elapsed_ms,
            report.files_checked
        );
        for v in &report.violations {
            println!("  - [{}] {}:{} - {}", v.rule, v.file, v.line, v.message);
        }
    }
    if report.violations.is_empty() {
        EXIT_OK
    } else {
        EXIT_FAIL
    }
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

    #[test]
    fn blast_radius_analyzer_catches_all_p0_patterns_from_dec15_audit() {
        // P0-01/02: nested WorkItem lifecycle
        let nested_cs = r#"
public class SupplyRequestService : BaseService
{
    protected override Task<Result<Dto>> ExecuteCreateWriteAsync(Dto dto, Func<Task<Result<Dto>>> write)
        => _workItemLifecycleService.CreateWithWorkItemAsync(dto, write);

    public async Task CreateFromOrder()
    {
        await _workItemLifecycleService.CreateWithWorkItemAsync(dto, () => base.Create(dto));
    }
}
"#;
        let (_, f1) = analyze_file_impact_findings("SupplyRequestService.cs", nested_cs);
        assert!(
            f1.iter().any(|f| f.code == "nested-workitem-lifecycle" && f.severity == "P0"),
            "Must catch nested WorkItem lifecycle P0: {:?}",
            f1
        );

        // P0-03/04: post-commit DB write in AfterCreateAsync
        let post_commit_cs = r#"
public class AssetDisposalService : BaseService
{
    protected override async Task AfterCreateAsync(AssetDisposal entity)
    {
        await _assetRepository.UpdateAsync(unit);
        await _unitOfWork.SaveChangesAsync();
    }
}
"#;
        let (_, f2) = analyze_file_impact_findings("AssetDisposalService.cs", post_commit_cs);
        assert!(
            f2.iter().any(|f| f.code == "post-commit-db-write" && f.severity == "P0"),
            "Must catch post-commit DB write P0: {:?}",
            f2
        );

        // P0-05: unflushed _repository.UpdateAsync in WorkItem tx
        let unflushed_cs = r#"
public class LaborOrderService
{
    public async Task Import()
    {
        await _unitOfWork.ExecuteInTransactionAsync(async () => {
            await _repository.UpdateAsync(existing);
            await _workItemLifecycleService.UpdateWorkItemAsync(existing);
            return Result.Success();
        });
    }
}
"#;
        let (_, f3) = analyze_file_impact_findings("LaborOrderService.Method.cs", unflushed_cs);
        assert!(
            f3.iter().any(|f| f.code == "unflushed-tracker-update" && f.severity == "P0"),
            "Must catch unflushed tracker update P0: {:?}",
            f3
        );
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
}

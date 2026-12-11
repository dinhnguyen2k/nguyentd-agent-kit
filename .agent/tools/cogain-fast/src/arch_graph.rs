use crate::common::{
    collect_files, count_lines_fast, lexically_normalize, resolve_target_root, to_posix_rel,
    EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ExportAllDeclaration, ExportFromDeclaration, Expression, ImportDeclaration, ImportExpression,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::SourceType;
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Instant;

const FE_APPS: &[&str] = &[
    "bizdoc",
    "crm",
    "erp",
    "helpdesk",
    "hrm",
    "interactive",
    "workflow",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Frontend,
    Backend,
    Exemplars,
}

impl Scope {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "frontend" | "fe" => Some(Self::Frontend),
            "backend" | "be" => Some(Self::Backend),
            "exemplars" | "ex" => Some(Self::Exemplars),
            _ => None,
        }
    }

    fn includes_fe(self) -> bool {
        matches!(self, Self::All | Self::Frontend)
    }

    fn includes_be(self) -> bool {
        matches!(self, Self::All | Self::Backend)
    }

    fn includes_exemplars(self) -> bool {
        matches!(self, Self::All | Self::Exemplars)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Frontend => "frontend",
            Self::Backend => "backend",
            Self::Exemplars => "exemplars",
        }
    }
}

fn print_help() {
    println!(
        "Cogain Architecture & Debt Graph Analyzer (Rust oxc AST + rayon, chỉ đọc)

Cách dùng:
  cogain-fast arch-graph [--scope all|frontend|backend|exemplars] [--days <N>] [--top <N>] [--out <path>] [--json] [--root <dir>]

Options:
  --scope <mode>  Phạm vi phân tích: all | frontend | backend | exemplars (mặc định: all)
  --days <N>      Số ngày lịch sử Git tính tần suất sửa đổi churn (mặc định: 90)
  --top <N>       Số lượng mục tối đa mỗi bảng xếp hạng (mặc định: 25)
  --out <path>    Ghi báo cáo Markdown đầy đủ ra tệp đích (ví dụ: .agent/reports/arch-graph-report.md)
  --root <dir>    Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json          Xuất đúng 1 JSON document ra stdout
  -h, --help      Hiển thị trợ giúp và thoát 0"
    );
}

fn load_git_churn(root: &Path, days: usize) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let since_arg = format!("--since={days}.days");
    let Ok(out) = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "log", &since_arg, "--name-only", "--pretty=format:"])
        .output()
    else {
        return counts;
    };
    if !out.status.success() {
        return counts;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for raw in text.lines() {
        let p = raw.trim();
        if !p.is_empty() {
            *counts.entry(p.replace('\\', "/")).or_insert(0) += 1;
        }
    }
    counts
}

// ============================================================================
// Frontend Dependency Graph
// ============================================================================

struct ImportSpec {
    specifier: String,
    is_type_only: bool,
    is_dynamic: bool,
}

struct ImportVisitor {
    specifiers: Vec<ImportSpec>,
}

impl<'a> Visit<'a> for ImportVisitor {
    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        if let Some(s) = it.source.value.as_str() {
            let is_type_only = it.import_kind.is_type()
                || it
                    .specifiers
                    .as_ref()
                    .map(|specs| {
                        !specs.is_empty()
                            && specs.iter().all(|sp| {
                                matches!(
                                    sp,
                                    oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(spec)
                                        if spec.import_kind.is_type()
                                )
                            })
                    })
                    .unwrap_or(false);
            self.specifiers.push(ImportSpec {
                specifier: s.to_string(),
                is_type_only,
                is_dynamic: false,
            });
        }
    }

    fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
        if let Some(s) = it.source.value.as_str() {
            let is_type_only = it.export_kind.is_type()
                || (!it.specifiers.is_empty()
                    && it.specifiers.iter().all(|sp| sp.export_kind.is_type()));
            self.specifiers.push(ImportSpec {
                specifier: s.to_string(),
                is_type_only,
                is_dynamic: false,
            });
        }
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        if let Some(s) = it.source.value.as_str() {
            self.specifiers.push(ImportSpec {
                specifier: s.to_string(),
                is_type_only: it.export_kind.is_type(),
                is_dynamic: false,
            });
        }
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        if let Expression::StringLiteral(lit) = &it.source {
            if let Some(s) = lit.value.as_str() {
                self.specifiers.push(ImportSpec {
                    specifier: s.to_string(),
                    is_type_only: false,
                    is_dynamic: true,
                });
            }
        }
        walk::walk_import_expression(self, it);
    }
}

fn source_type_for_ts(path: &Path) -> SourceType {
    match path.extension().and_then(|e| e.to_str()) {
        Some("tsx") => SourceType::tsx(),
        Some("jsx") => SourceType::jsx(),
        _ => SourceType::ts(),
    }
}

fn fe_app_of(rel: &str) -> Option<&'static str> {
    let rest = rel.strip_prefix("frontend/")?;
    let seg = rest.split('/').next()?;
    FE_APPS.iter().copied().find(|&a| a == seg)
}

fn is_ignored_fe_file(rel: &str) -> bool {
    let name = Path::new(rel).file_name().and_then(|s| s.to_str()).unwrap_or("");
    name == "routeTree.gen.ts"
        || name.ends_with(".d.ts")
        || name.contains(".test.")
        || name.contains(".spec.")
        || rel.contains("/__tests__/")
        || rel.contains("/src/test/")
}

fn resolve_fe_specifier(
    importer: &str,
    spec: &str,
    known_files: &HashSet<String>,
) -> Option<String> {
    let mut base: Option<PathBuf> = None;
    if let Some(rest) = spec.strip_prefix("@shared/") {
        base = Some(PathBuf::from("frontend/shared").join(rest));
    } else if spec == "@shared" {
        base = Some(PathBuf::from("frontend/shared"));
    } else if let Some(rest) = spec.strip_prefix("@/") {
        if let Some(app) = fe_app_of(importer) {
            base = Some(PathBuf::from(format!("frontend/{app}/src")).join(rest));
        }
    } else if spec.starts_with("./") || spec.starts_with("../") {
        let dir = Path::new(importer).parent().unwrap_or_else(|| Path::new(""));
        base = Some(lexically_normalize(&dir.join(spec)));
    }

    let base_path = base?;
    let base_str = base_path.to_string_lossy().replace('\\', "/");
    for suffix in ["", ".ts", ".tsx", "/index.ts", "/index.tsx"] {
        let cand = format!("{base_str}{suffix}");
        if known_files.contains(&cand) {
            return Some(cand);
        }
    }
    None
}

fn is_private_route_segment(seg: &str) -> bool {
    matches!(
        seg,
        "_components"
            | "-components"
            | "_hooks"
            | "-hooks"
            | "_schema"
            | "-schema"
            | "_schemas"
            | "-schemas"
            | "_utils"
            | "-utils"
            | "_helpers"
            | "-helpers"
            | "_constants"
            | "-constants"
    )
}

fn is_cross_route_private_edge(importer: &str, target: &str) -> bool {
    let Some(imp_app) = fe_app_of(importer) else {
        return false;
    };
    let Some(tgt_app) = fe_app_of(target) else {
        return false;
    };
    if imp_app != tgt_app {
        return false;
    }
    let route_prefix = format!("frontend/{tgt_app}/src/routes/");
    if !target.starts_with(&route_prefix) || !importer.starts_with(&route_prefix) {
        return false;
    }
    let parts: Vec<&str> = target.split('/').collect();
    let Some(pos) = parts.iter().position(|s| is_private_route_segment(s)) else {
        return false;
    };
    let owner_dir = format!("{}/", parts[..pos].join("/"));
    !importer.starts_with(&owner_dir)
}

struct ParsedFeFile {
    rel: String,
    lines: usize,
    specifiers: Vec<ImportSpec>,
    as_unknown_as: usize,
    zod_uuid: usize,
    is_fetching_loading: usize,
}

#[derive(Serialize)]
struct SharedOwnershipItem {
    file: String,
    lines: usize,
    apps: Vec<String>,
    direct_importers: usize,
    churn: usize,
}

#[derive(Serialize)]
struct CrossRouteTarget {
    target: String,
    app: String,
    fan_in: usize,
    lines: usize,
    churn: usize,
    sample_importers: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct CircularScc {
    pub(crate) size: usize,
    pub(crate) files: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct BoundaryEdge {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) rule: String,
}

#[derive(Serialize)]
struct DebtHotspot {
    file: String,
    lines: usize,
    churn: usize,
    fan_in: usize,
    debt_signals: usize,
    priority_score: usize,
    reasons: Vec<String>,
}

#[derive(Serialize)]
struct FrontendGraphReport {
    total_files: usize,
    total_edges: usize,
    runtime_edges: usize,
    type_only_edges: usize,
    dynamic_edges: usize,
    shared_total_files: usize,
    shared_orphan_count: usize,
    shared_single_app_count: usize,
    shared_single_app_lines: usize,
    shared_single_app_by_app: BTreeMap<String, usize>,
    top_orphan_shared: Vec<SharedOwnershipItem>,
    top_single_app_shared: Vec<SharedOwnershipItem>,
    cross_route_edges: usize,
    cross_route_importer_files: usize,
    top_cross_route_targets: Vec<CrossRouteTarget>,
    circular_scc_count: usize,
    circular_files_count: usize,
    top_circular_sccs: Vec<CircularScc>,
    runtime_circular_scc_count: usize,
    runtime_circular_files_count: usize,
    top_runtime_circular_sccs: Vec<CircularScc>,
    boundary_violations: Vec<BoundaryEdge>,
    top_hotspots: Vec<DebtHotspot>,
}

fn count_fe_antipatterns(text: &str) -> (usize, usize, usize) {
    static UNKNOWN_RE: OnceLock<Regex> = OnceLock::new();
    static ZOD_UUID_RE: OnceLock<Regex> = OnceLock::new();
    static FETCHING_RE: OnceLock<Regex> = OnceLock::new();

    let unknown_re = UNKNOWN_RE.get_or_init(|| Regex::new(r"\bas\s+unknown\s+as\b").unwrap());
    let zod_uuid_re = ZOD_UUID_RE.get_or_init(|| Regex::new(r"\.\s*uuid\s*\(").unwrap());
    let fetching_re =
        FETCHING_RE.get_or_init(|| Regex::new(r"loading=\{\s*[^}\n]*\.isFetching\b").unwrap());

    (
        unknown_re.find_iter(text).count(),
        zod_uuid_re.find_iter(text).count(),
        fetching_re.find_iter(text).count(),
    )
}

fn tarjan_sccs(nodes: &[String], edges: &HashMap<String, Vec<String>>) -> Vec<Vec<String>> {
    struct State<'a> {
        edges: &'a HashMap<String, Vec<String>>,
        index: usize,
        indices: HashMap<String, usize>,
        lowlink: HashMap<String, usize>,
        stack: Vec<String>,
        on_stack: HashSet<String>,
        sccs: Vec<Vec<String>>,
    }

    fn strongconnect(v: &str, st: &mut State<'_>) {
        let v_idx = st.index;
        st.indices.insert(v.to_string(), v_idx);
        st.lowlink.insert(v.to_string(), v_idx);
        st.index += 1;
        st.stack.push(v.to_string());
        st.on_stack.insert(v.to_string());

        if let Some(nbrs) = st.edges.get(v) {
            for w in nbrs {
                if !st.indices.contains_key(w.as_str()) {
                    strongconnect(w, st);
                    let w_low = st.lowlink[w.as_str()];
                    let v_low = st.lowlink[v];
                    if w_low < v_low {
                        st.lowlink.insert(v.to_string(), w_low);
                    }
                } else if st.on_stack.contains(w.as_str()) {
                    let w_idx = st.indices[w.as_str()];
                    let v_low = st.lowlink[v];
                    if w_idx < v_low {
                        st.lowlink.insert(v.to_string(), w_idx);
                    }
                }
            }
        }

        if st.lowlink[v] == v_idx {
            let mut comp = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack.remove(&w);
                let done = w == v;
                comp.push(w);
                if done {
                    break;
                }
            }
            if comp.len() >= 2 {
                comp.sort();
                st.sccs.push(comp);
            }
        }
    }

    let mut st = State {
        edges,
        index: 0,
        indices: HashMap::new(),
        lowlink: HashMap::new(),
        stack: Vec::new(),
        on_stack: HashSet::new(),
        sccs: Vec::new(),
    };

    for n in nodes {
        if !st.indices.contains_key(n.as_str()) {
            strongconnect(n, &mut st);
        }
    }
    st.sccs.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));
    st.sccs
}

fn is_shared_candidate_file(rel: &str) -> bool {
    if !rel.starts_with("frontend/shared/") {
        return false;
    }
    let name = Path::new(rel).file_name().and_then(|s| s.to_str()).unwrap_or("");
    if name == "index.ts" || name == "index.tsx" || rel.starts_with("frontend/shared/locales/") {
        return false;
    }
    // Bỏ qua các file cấu hình Vite/plugin ở gốc frontend/shared/
    let depth = rel.split('/').count();
    if depth <= 3 {
        return false;
    }
    true
}

fn analyze_frontend(
    root: &Path,
    churn: &HashMap<String, usize>,
    top_n: usize,
) -> FrontendGraphReport {
    let mut all_paths: Vec<PathBuf> = Vec::new();
    for app in FE_APPS {
        let dir = root.join("frontend").join(app).join("src");
        all_paths.extend(collect_files(&dir, &[".ts", ".tsx"], true));
    }
    all_paths.extend(collect_files(&root.join("frontend/shared"), &[".ts", ".tsx"], true));

    let mut files_with_rel: Vec<(PathBuf, String)> = all_paths
        .into_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, &p);
            if is_ignored_fe_file(&rel) {
                None
            } else {
                Some((p, rel))
            }
        })
        .collect();
    files_with_rel.sort_by(|a, b| a.1.cmp(&b.1));
    files_with_rel.dedup_by(|a, b| a.1 == b.1);

    let known_files: HashSet<String> = files_with_rel.iter().map(|(_, r)| r.clone()).collect();

    let parsed: Vec<ParsedFeFile> = files_with_rel
        .par_iter()
        .filter_map(|(path, rel)| {
            let text = fs::read_to_string(path).ok()?;
            let lines = count_lines_fast(text.as_bytes());
            let alloc = Allocator::default();
            let parsed = Parser::new(&alloc, &text, source_type_for_ts(path)).parse();
            let mut visitor = ImportVisitor { specifiers: Vec::new() };
            visitor.visit_program(&parsed.program);
            let (as_unknown_as, zod_uuid, is_fetching_loading) = count_fe_antipatterns(&text);
            Some(ParsedFeFile {
                rel: rel.clone(),
                lines,
                specifiers: visitor.specifiers,
                as_unknown_as,
                zod_uuid,
                is_fetching_loading,
            })
        })
        .collect();

    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    let mut runtime_edges_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut reverse_edges: HashMap<String, Vec<String>> = HashMap::new();
    let mut total_edges = 0usize;
    let mut runtime_edges_count = 0usize;
    let mut type_only_edges_count = 0usize;
    let mut dynamic_edges_count = 0usize;

    let mut cross_route_edges = 0usize;
    let mut cross_route_importers: HashSet<String> = HashSet::new();
    let mut cross_route_out_counts: HashMap<String, usize> = HashMap::new();
    let mut cross_route_targets: HashMap<String, Vec<String>> = HashMap::new();
    let mut boundary_violations: Vec<BoundaryEdge> = Vec::new();

    for pf in &parsed {
        let mut target_kind: BTreeMap<String, (bool, bool)> = BTreeMap::new();
        for spec in &pf.specifiers {
            if let Some(tgt) = resolve_fe_specifier(&pf.rel, &spec.specifier, &known_files) {
                if tgt != pf.rel {
                    let entry = target_kind.entry(tgt).or_insert((false, false));
                    if !spec.is_type_only {
                        entry.0 = true;
                    }
                    if spec.is_dynamic {
                        entry.1 = true;
                    }
                }
            }
        }
        let mut targets: Vec<String> = Vec::with_capacity(target_kind.len());
        let mut rt_targets: Vec<String> = Vec::new();
        for (tgt, (has_runtime, has_dynamic)) in target_kind {
            if has_runtime {
                runtime_edges_count += 1;
                rt_targets.push(tgt.clone());
            } else {
                type_only_edges_count += 1;
            }
            if has_dynamic {
                dynamic_edges_count += 1;
            }
            targets.push(tgt);
        }
        total_edges += targets.len();

        for tgt in &targets {
            reverse_edges.entry(tgt.clone()).or_default().push(pf.rel.clone());
            if is_cross_route_private_edge(&pf.rel, tgt) {
                cross_route_edges += 1;
                cross_route_importers.insert(pf.rel.clone());
                *cross_route_out_counts.entry(pf.rel.clone()).or_insert(0) += 1;
                cross_route_targets.entry(tgt.clone()).or_default().push(pf.rel.clone());
            }
            if pf.rel.starts_with("frontend/shared/") {
                if fe_app_of(tgt).is_some() {
                    boundary_violations.push(BoundaryEdge {
                        from: pf.rel.clone(),
                        to: tgt.clone(),
                        rule: "shared-imports-app".to_string(),
                    });
                } else if pf.rel.starts_with("frontend/shared/ui/")
                    && tgt.starts_with("frontend/shared/components/")
                {
                    boundary_violations.push(BoundaryEdge {
                        from: pf.rel.clone(),
                        to: tgt.clone(),
                        rule: "shared-ui-imports-components".to_string(),
                    });
                }
            }
        }
        edges.insert(pf.rel.clone(), targets);
        runtime_edges_map.insert(pf.rel.clone(), rt_targets);
    }

    let file_map: HashMap<&str, &ParsedFeFile> =
        parsed.iter().map(|p| (p.rel.as_str(), p)).collect();

    // Shared ownership via reverse BFS
    let mut shared_total_files = 0usize;
    let mut orphan_items: Vec<SharedOwnershipItem> = Vec::new();
    let mut single_app_items: Vec<SharedOwnershipItem> = Vec::new();
    let mut single_app_lines = 0usize;
    let mut single_app_by_app: BTreeMap<String, usize> = BTreeMap::new();

    for pf in &parsed {
        if !is_shared_candidate_file(&pf.rel) {
            continue;
        }
        shared_total_files += 1;

        let direct_importers = reverse_edges.get(&pf.rel).map(|v| v.len()).unwrap_or(0);
        let mut visited: HashSet<&str> = HashSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        let mut apps: BTreeSet<String> = BTreeSet::new();

        visited.insert(pf.rel.as_str());
        queue.push_back(pf.rel.as_str());
        while let Some(cur) = queue.pop_front() {
            if let Some(app) = fe_app_of(cur) {
                apps.insert(app.to_string());
            }
            if let Some(imps) = reverse_edges.get(cur) {
                for imp in imps {
                    if visited.insert(imp.as_str()) {
                        queue.push_back(imp.as_str());
                    }
                }
            }
        }

        let item_churn = churn.get(&pf.rel).copied().unwrap_or(0);
        if apps.is_empty() && direct_importers == 0 {
            orphan_items.push(SharedOwnershipItem {
                file: pf.rel.clone(),
                lines: pf.lines,
                apps: Vec::new(),
                direct_importers,
                churn: item_churn,
            });
        } else if apps.len() == 1 {
            let owner = apps.iter().next().cloned().unwrap_or_default();
            single_app_lines += pf.lines;
            *single_app_by_app.entry(owner).or_insert(0) += 1;
            single_app_items.push(SharedOwnershipItem {
                file: pf.rel.clone(),
                lines: pf.lines,
                apps: apps.into_iter().collect(),
                direct_importers,
                churn: item_churn,
            });
        }
    }

    orphan_items.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.file.cmp(&b.file)));
    single_app_items.sort_by(|a, b| {
        b.lines
            .cmp(&a.lines)
            .then_with(|| b.direct_importers.cmp(&a.direct_importers))
            .then_with(|| a.file.cmp(&b.file))
    });

    let shared_orphan_count = orphan_items.len();
    let shared_single_app_count = single_app_items.len();
    orphan_items.truncate(top_n);
    single_app_items.truncate(top_n);

    // Top cross-route targets
    let mut top_cross_targets: Vec<CrossRouteTarget> = cross_route_targets
        .into_iter()
        .map(|(target, mut imps)| {
            imps.sort();
            imps.dedup();
            let fan_in = imps.len();
            let lines = file_map.get(target.as_str()).map(|p| p.lines).unwrap_or(0);
            let item_churn = churn.get(&target).copied().unwrap_or(0);
            let app = fe_app_of(&target).unwrap_or("").to_string();
            imps.truncate(5);
            CrossRouteTarget {
                target,
                app,
                fan_in,
                lines,
                churn: item_churn,
                sample_importers: imps,
            }
        })
        .collect();
    top_cross_targets.sort_by(|a, b| {
        b.fan_in
            .cmp(&a.fan_in)
            .then_with(|| b.lines.cmp(&a.lines))
            .then_with(|| a.target.cmp(&b.target))
    });
    top_cross_targets.truncate(top_n);

    // Circular imports (Tarjan SCC: toàn bộ vs chỉ cạnh runtime bỏ import type)
    let mut node_list: Vec<String> = known_files.iter().cloned().collect();
    node_list.sort();
    let sccs = tarjan_sccs(&node_list, &edges);
    let circular_scc_count = sccs.len();
    let circular_files_count: usize = sccs.iter().map(|c| c.len()).sum();
    let top_circular_sccs: Vec<CircularScc> = sccs
        .into_iter()
        .take(top_n)
        .map(|files| CircularScc { size: files.len(), files })
        .collect();

    let rt_sccs = tarjan_sccs(&node_list, &runtime_edges_map);
    let runtime_circular_scc_count = rt_sccs.len();
    let runtime_circular_files_count: usize = rt_sccs.iter().map(|c| c.len()).sum();
    let top_runtime_circular_sccs: Vec<CircularScc> = rt_sccs
        .into_iter()
        .take(top_n)
        .map(|files| CircularScc { size: files.len(), files })
        .collect();

    // Hotspots
    let mut hotspots: Vec<DebtHotspot> = Vec::new();
    for pf in &parsed {
        let cross_out = cross_route_out_counts.get(&pf.rel).copied().unwrap_or(0);
        let size_weight = if pf.lines > 1000 {
            2
        } else if pf.lines > 500 {
            1
        } else {
            0
        };
        let debt_signals =
            pf.as_unknown_as + pf.zod_uuid + cross_out + pf.is_fetching_loading + size_weight;
        if debt_signals == 0 {
            continue;
        }
        let mut reasons = Vec::new();
        if pf.as_unknown_as > 0 {
            reasons.push(format!("as unknown as x{}", pf.as_unknown_as));
        }
        if pf.zod_uuid > 0 {
            reasons.push(format!(".uuid() x{}", pf.zod_uuid));
        }
        if cross_out > 0 {
            reasons.push(format!("import chéo private x{cross_out}"));
        }
        if pf.is_fetching_loading > 0 {
            reasons.push(format!("loading=isFetching x{}", pf.is_fetching_loading));
        }
        if pf.lines > 500 {
            reasons.push(format!("file lớn ({}L)", pf.lines));
        }
        let fan_in = reverse_edges.get(&pf.rel).map(|v| v.len()).unwrap_or(0);
        let c = churn.get(&pf.rel).copied().unwrap_or(0);
        let priority_score = (c + 1) * (fan_in.min(20) + 1) * debt_signals;
        hotspots.push(DebtHotspot {
            file: pf.rel.clone(),
            lines: pf.lines,
            churn: c,
            fan_in,
            debt_signals,
            priority_score,
            reasons,
        });
    }
    hotspots.sort_by(|a, b| {
        b.priority_score
            .cmp(&a.priority_score)
            .then_with(|| b.lines.cmp(&a.lines))
            .then_with(|| a.file.cmp(&b.file))
    });
    hotspots.truncate(top_n);

    FrontendGraphReport {
        total_files: parsed.len(),
        total_edges,
        runtime_edges: runtime_edges_count,
        type_only_edges: type_only_edges_count,
        dynamic_edges: dynamic_edges_count,
        shared_total_files,
        shared_orphan_count,
        shared_single_app_count,
        shared_single_app_lines: single_app_lines,
        shared_single_app_by_app: single_app_by_app,
        top_orphan_shared: orphan_items,
        top_single_app_shared: single_app_items,
        cross_route_edges,
        cross_route_importer_files: cross_route_importers.len(),
        top_cross_route_targets: top_cross_targets,
        circular_scc_count,
        circular_files_count,
        top_circular_sccs,
        runtime_circular_scc_count,
        runtime_circular_files_count,
        top_runtime_circular_sccs,
        boundary_violations,
        top_hotspots: hotspots,
    }
}

// ============================================================================
// Backend Dependency & Shared DTO Graph
// ============================================================================

#[derive(Serialize)]
struct SharedCsOwnershipItem {
    file: String,
    lines: usize,
    types: Vec<String>,
    services: Vec<String>,
    used_in_gateway_or_bb: bool,
    ref_files: usize,
    churn: usize,
}

#[derive(Serialize)]
struct ServiceMetrics {
    service: String,
    files: usize,
    lines: usize,
    god_files_gt_800: usize,
    base_service_overrides: usize,
    reconcile_calls: usize,
    direct_begin_tx: usize,
    empty_catches: usize,
    grpc_dependencies: Vec<String>,
}

#[derive(Serialize)]
struct BackendGraphReport {
    services: Vec<ServiceMetrics>,
    shared_dto_enum_total_files: usize,
    shared_unused_count: usize,
    shared_single_service_count: usize,
    shared_single_service_lines: usize,
    shared_single_service_by_owner: BTreeMap<String, usize>,
    top_unused_shared: Vec<SharedCsOwnershipItem>,
    top_single_service_shared: Vec<SharedCsOwnershipItem>,
    top_hotspots: Vec<DebtHotspot>,
}

fn is_ignored_cs_file(rel: &str) -> bool {
    rel.contains("/Migrations/")
        || rel.ends_with(".Designer.cs")
        || rel.ends_with(".g.cs")
        || rel.contains("/obj/")
        || rel.contains("/bin/")
}

fn backend_owner_of(rel: &str) -> Option<String> {
    if let Some(rest) = rel.strip_prefix("backend/src/Services/") {
        return rest.split('/').next().map(|s| s.to_string());
    }
    None
}

fn is_shared_dto_or_enum_file(rel: &str) -> bool {
    rel.starts_with("backend/src/BuildingBlocks/Shared/Dto/")
        || rel.starts_with("backend/src/BuildingBlocks/Shared/Enums/")
}

fn extract_public_cs_types(text: &str) -> Vec<String> {
    static TYPE_RE: OnceLock<Regex> = OnceLock::new();
    let re = TYPE_RE.get_or_init(|| {
        Regex::new(
            r"\bpublic\s+(?:sealed\s+|abstract\s+|partial\s+|static\s+)*(?:class|record|struct|enum|interface)\s+([A-Za-z_][A-Za-z0-9_]*)",
        )
        .unwrap()
    });
    let mut out: Vec<String> = re
        .captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn extract_ascii_identifiers(text: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i - start >= 3 {
                if let Ok(s) = std::str::from_utf8(&bytes[start..i]) {
                    ids.insert(s.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    ids
}

fn detect_grpc_deps(text: &str, own_service: &str) -> Vec<String> {
    // Quét đủ cả domain *_info.proto lẫn 4 platform proto (SystemSettings, EnumLabels, ScheduledTask, SettingReferenceCatalog).
    // Không ánh xạ UserIdentity vì user_identity.proto đang ở trạng thái GrpcServices="None" (gọi HTTP).
    let mappings: &[(&str, &str)] = &[
        ("HrInfoGrpc", "HR"),
        ("HrInfo", "HR"),
        ("WorkFlowInfoGrpc", "WorkFlow"),
        ("WorkflowInfoGrpc", "WorkFlow"),
        ("WorkFlowInfo", "WorkFlow"),
        ("MasterDataInfoGrpc", "MasterData"),
        ("MasterDataInfo", "MasterData"),
        ("SystemSettingsGrpc", "MasterData"),
        ("AddSystemSettingsClient", "MasterData"),
        ("EnumLabelsGrpc", "MasterData"),
        ("AddEnumLabels", "MasterData"),
        ("ScheduledTaskGrpc", "MasterData"),
        ("AddScheduledTasks", "MasterData"),
        ("AddGrpcPermissionFallbackLoader", "MasterData"),
        ("ServiceDeskInfoGrpc", "ServiceDesk"),
        ("ServiceDeskInfo", "ServiceDesk"),
        ("ErpInfoGrpc", "ERP"),
        ("ErpInfo", "ERP"),
        ("CrmInfoGrpc", "CRM"),
        ("CrmInfo", "CRM"),
    ];
    let mut deps = BTreeSet::new();
    for (needle, target) in mappings {
        if *target != own_service && text.contains(needle) {
            deps.insert((*target).to_string());
        }
    }
    // SettingReferenceCatalogGrpc: MasterData gọi tới 5 dịch vụ còn lại thông qua cấu hình SettingRef:<Svc>
    if own_service == "MasterData" && text.contains("SettingReferenceCatalogGrpc") {
        for svc in ["CRM", "ERP", "HR", "ServiceDesk", "WorkFlow"] {
            if text.contains(&format!("SettingRef:{svc}")) || text.contains(&format!("\"{svc}\"")) {
                deps.insert(svc.to_string());
            }
        }
    }
    deps.into_iter().collect()
}

struct ParsedCsFile {
    rel: String,
    lines: usize,
    owner_service: Option<String>,
    is_gateway_or_bb: bool,
    public_types: Vec<String>,
    referenced_shared_types: Vec<String>,
    base_overrides: usize,
    reconcile_calls: usize,
    direct_begin_tx: usize,
    empty_catches: usize,
    grpc_deps: Vec<String>,
}

fn count_cs_debt(text: &str) -> (usize, usize, usize, usize) {
    static BASE_OVR_RE: OnceLock<Regex> = OnceLock::new();
    static RECONCILE_RE: OnceLock<Regex> = OnceLock::new();
    static BEGIN_TX_RE: OnceLock<Regex> = OnceLock::new();
    static EMPTY_CATCH_RE: OnceLock<Regex> = OnceLock::new();

    let base_ovr_re = BASE_OVR_RE.get_or_init(|| {
        Regex::new(r"public\s+override\s+[^\n;{}]*\b(?:GetById|GetAll|GetPaged|Create|Update|Delete)\w*\s*\(").unwrap()
    });
    let reconcile_re =
        RECONCILE_RE.get_or_init(|| Regex::new(r"\bReconcileCollections(?:Async)?\b").unwrap());
    let begin_tx_re =
        BEGIN_TX_RE.get_or_init(|| Regex::new(r"\.BeginTransactionAsync\s*\(").unwrap());
    let empty_catch_re = EMPTY_CATCH_RE
        .get_or_init(|| Regex::new(r"\bcatch\s*(?:\([^)]{0,120}\))?\s*\{\s*\}").unwrap());

    (
        base_ovr_re.find_iter(text).count(),
        reconcile_re.find_iter(text).count(),
        begin_tx_re.find_iter(text).count(),
        empty_catch_re.find_iter(text).count(),
    )
}

fn analyze_backend(
    root: &Path,
    churn: &HashMap<String, usize>,
    top_n: usize,
) -> BackendGraphReport {
    let cs_paths: Vec<(PathBuf, String)> = collect_files(&root.join("backend/src"), &[".cs"], false)
        .into_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, &p);
            if is_ignored_cs_file(&rel) {
                None
            } else {
                Some((p, rel))
            }
        })
        .collect();

    // Pass 1: Thu thập toàn bộ tên public type trong BuildingBlocks/Shared/{Dto,Enums}
    let shared_defs: Vec<(String, usize, Vec<String>)> = cs_paths
        .par_iter()
        .filter(|(_, rel)| is_shared_dto_or_enum_file(rel))
        .filter_map(|(path, rel)| {
            let text = fs::read_to_string(path).ok()?;
            let lines = count_lines_fast(text.as_bytes());
            let types = extract_public_cs_types(&text);
            Some((rel.clone(), lines, types))
        })
        .collect();

    let shared_type_names: HashSet<String> = shared_defs
        .iter()
        .flat_map(|(_, _, types)| types.iter().cloned())
        .collect();

    // Pass 2: Quét song song toàn bộ .cs files
    let parsed: Vec<ParsedCsFile> = cs_paths
        .par_iter()
        .filter_map(|(path, rel)| {
            let text = fs::read_to_string(path).ok()?;
            let lines = count_lines_fast(text.as_bytes());
            let owner_service = backend_owner_of(rel);
            let is_gateway_or_bb = rel.starts_with("backend/src/ApiGateways/")
                || rel.starts_with("backend/src/BuildingBlocks/Contracts/")
                || rel.starts_with("backend/src/BuildingBlocks/Infrastructure/");
            let public_types = if is_shared_dto_or_enum_file(rel) {
                extract_public_cs_types(&text)
            } else {
                Vec::new()
            };

            let referenced_shared_types = if !is_shared_dto_or_enum_file(rel) {
                let ids = extract_ascii_identifiers(&text);
                ids.into_iter()
                    .filter(|id| shared_type_names.contains(id))
                    .collect()
            } else {
                Vec::new()
            };

            let (base_overrides, reconcile_calls, direct_begin_tx, empty_catches) =
                count_cs_debt(&text);
            let grpc_deps = if let Some(ref svc) = owner_service {
                detect_grpc_deps(&text, svc)
            } else {
                Vec::new()
            };

            Some(ParsedCsFile {
                rel: rel.clone(),
                lines,
                owner_service,
                is_gateway_or_bb,
                public_types,
                referenced_shared_types,
                base_overrides,
                reconcile_calls,
                direct_begin_tx,
                empty_catches,
                grpc_deps,
            })
        })
        .collect();

    // Map shared type -> (services, used_in_gw_bb, ref_files)
    let mut type_services: HashMap<&str, BTreeSet<String>> = HashMap::new();
    let mut type_gw_bb: HashMap<&str, bool> = HashMap::new();
    let mut type_ref_files: HashMap<&str, usize> = HashMap::new();
    // Map service -> total incoming refs & per-file ref count approximation
    let mut service_metrics_map: BTreeMap<String, ServiceMetrics> = BTreeMap::new();
    let mut service_grpc_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for pf in &parsed {
        for t in &pf.referenced_shared_types {
            *type_ref_files.entry(t.as_str()).or_insert(0) += 1;
            if let Some(ref svc) = pf.owner_service {
                type_services.entry(t.as_str()).or_default().insert(svc.clone());
            }
            if pf.is_gateway_or_bb {
                type_gw_bb.insert(t.as_str(), true);
            }
        }

        if let Some(ref svc) = pf.owner_service {
            let entry = service_metrics_map.entry(svc.clone()).or_insert(ServiceMetrics {
                service: svc.clone(),
                files: 0,
                lines: 0,
                god_files_gt_800: 0,
                base_service_overrides: 0,
                reconcile_calls: 0,
                direct_begin_tx: 0,
                empty_catches: 0,
                grpc_dependencies: Vec::new(),
            });
            entry.files += 1;
            entry.lines += pf.lines;
            if pf.lines > 800 {
                entry.god_files_gt_800 += 1;
            }
            entry.base_service_overrides += pf.base_overrides;
            entry.reconcile_calls += pf.reconcile_calls;
            entry.direct_begin_tx += pf.direct_begin_tx;
            entry.empty_catches += pf.empty_catches;
            let gset = service_grpc_sets.entry(svc.clone()).or_default();
            for dep in &pf.grpc_deps {
                gset.insert(dep.clone());
            }
        }
    }

    for (svc, sm) in &mut service_metrics_map {
        if let Some(gset) = service_grpc_sets.get(svc) {
            sm.grpc_dependencies = gset.iter().cloned().collect();
        }
    }

    // Aggregate shared ownership per file
    let mut unused_shared: Vec<SharedCsOwnershipItem> = Vec::new();
    let mut single_service_shared: Vec<SharedCsOwnershipItem> = Vec::new();
    let mut single_service_lines = 0usize;
    let mut single_service_by_owner: BTreeMap<String, usize> = BTreeMap::new();
    let mut shared_total = 0usize;

    for pf in &parsed {
        if !is_shared_dto_or_enum_file(&pf.rel) {
            continue;
        }
        shared_total += 1;
        let mut svcs: BTreeSet<String> = BTreeSet::new();
        let mut gw_bb = false;
        let mut ref_files = 0usize;
        for t in &pf.public_types {
            if let Some(s) = type_services.get(t.as_str()) {
                for svc in s {
                    svcs.insert(svc.clone());
                }
            }
            if type_gw_bb.get(t.as_str()).copied().unwrap_or(false) {
                gw_bb = true;
            }
            ref_files += type_ref_files.get(t.as_str()).copied().unwrap_or(0);
        }
        let item_churn = churn.get(&pf.rel).copied().unwrap_or(0);
        if svcs.is_empty() && !gw_bb {
            unused_shared.push(SharedCsOwnershipItem {
                file: pf.rel.clone(),
                lines: pf.lines,
                types: pf.public_types.clone(),
                services: Vec::new(),
                used_in_gateway_or_bb: false,
                ref_files,
                churn: item_churn,
            });
        } else if svcs.len() == 1 && !gw_bb {
            let owner = svcs.iter().next().cloned().unwrap_or_default();
            single_service_lines += pf.lines;
            *single_service_by_owner.entry(owner).or_insert(0) += 1;
            single_service_shared.push(SharedCsOwnershipItem {
                file: pf.rel.clone(),
                lines: pf.lines,
                types: pf.public_types.clone(),
                services: svcs.into_iter().collect(),
                used_in_gateway_or_bb: false,
                ref_files,
                churn: item_churn,
            });
        }
    }

    unused_shared.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.file.cmp(&b.file)));
    single_service_shared.sort_by(|a, b| {
        b.lines
            .cmp(&a.lines)
            .then_with(|| b.ref_files.cmp(&a.ref_files))
            .then_with(|| a.file.cmp(&b.file))
    });
    let shared_unused_count = unused_shared.len();
    let shared_single_service_count = single_service_shared.len();
    unused_shared.truncate(top_n);
    single_service_shared.truncate(top_n);

    // Backend hotspots
    let mut hotspots: Vec<DebtHotspot> = Vec::new();
    for pf in &parsed {
        let is_infra = pf.rel.starts_with("backend/src/BuildingBlocks/Infrastructure/");
        let effective_reconcile = if is_infra && pf.rel.ends_with("/BaseService.cs") {
            0 // Định nghĩa gốc của BaseService không tính là caller vi phạm
        } else {
            pf.reconcile_calls
        };
        let size_weight = if pf.lines > 1500 {
            2
        } else if pf.lines > 800 {
            1
        } else {
            0
        };
        let debt_signals = effective_reconcile
            + pf.direct_begin_tx
            + pf.empty_catches
            + pf.base_overrides
            + size_weight;
        if debt_signals == 0 {
            continue;
        }
        let mut reasons = Vec::new();
        if effective_reconcile > 0 {
            reasons.push(format!("ReconcileCollections x{effective_reconcile}"));
        }
        if pf.direct_begin_tx > 0 {
            reasons.push(format!("BeginTransactionAsync x{}", pf.direct_begin_tx));
        }
        if pf.empty_catches > 0 {
            reasons.push(format!("catch {{}} rỗng x{}", pf.empty_catches));
        }
        if pf.base_overrides > 0 {
            reasons.push(format!("override BaseService x{}", pf.base_overrides));
        }
        if pf.lines > 800 {
            reasons.push(format!("file lớn ({}L)", pf.lines));
        }
        let c = churn.get(&pf.rel).copied().unwrap_or(0);
        let fan_in_proxy = pf.grpc_deps.len();
        let priority_score = (c + 1) * (fan_in_proxy.min(20) + 1) * debt_signals;
        hotspots.push(DebtHotspot {
            file: pf.rel.clone(),
            lines: pf.lines,
            churn: c,
            fan_in: fan_in_proxy,
            debt_signals,
            priority_score,
            reasons,
        });
    }
    hotspots.sort_by(|a, b| {
        b.priority_score
            .cmp(&a.priority_score)
            .then_with(|| b.lines.cmp(&a.lines))
            .then_with(|| a.file.cmp(&b.file))
    });
    hotspots.truncate(top_n);

    BackendGraphReport {
        services: service_metrics_map.into_values().collect(),
        shared_dto_enum_total_files: shared_total,
        shared_unused_count,
        shared_single_service_count,
        shared_single_service_lines: single_service_lines,
        shared_single_service_by_owner: single_service_by_owner,
        top_unused_shared: unused_shared,
        top_single_service_shared: single_service_shared,
        top_hotspots: hotspots,
    }
}

// ============================================================================
// Exemplar Health Audit
// ============================================================================

#[derive(Serialize)]
struct ExemplarHealthItem {
    archetype: String,
    side: String,
    file: String,
    exists: bool,
    lines: usize,
    churn: usize,
    findings: Vec<String>,
}

fn analyze_exemplars(root: &Path, churn: &HashMap<String, usize>) -> Vec<ExemplarHealthItem> {
    let ex_path = root.join(".agent/contracts/archetype-exemplars.json");
    let Ok(raw) = fs::read_to_string(&ex_path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(archetypes) = val.get("archetypes").and_then(|v| v.as_object()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (arch_name, arch_val) in archetypes {
        for (side_key, side_label) in [
            ("backend_exemplars", "backend"),
            ("frontend_exemplars", "frontend"),
        ] {
            let Some(arr) = arch_val.get(side_key).and_then(|v| v.as_array()) else {
                continue;
            };
            for item in arr {
                let Some(rel) = item.as_str() else {
                    continue;
                };
                let full = root.join(rel);
                if !full.is_file() {
                    out.push(ExemplarHealthItem {
                        archetype: arch_name.clone(),
                        side: side_label.to_string(),
                        file: rel.to_string(),
                        exists: false,
                        lines: 0,
                        churn: 0,
                        findings: vec!["Tệp mẫu không tồn tại".to_string()],
                    });
                    continue;
                }
                let text = fs::read_to_string(&full).unwrap_or_default();
                let lines = count_lines_fast(text.as_bytes());
                let mut findings = Vec::new();
                if side_label == "frontend" {
                    let (unk, uuid, fetching) = count_fe_antipatterns(&text);
                    if unk > 0 {
                        findings.push(format!("as unknown as x{unk}"));
                    }
                    if uuid > 0 {
                        findings.push(format!(".uuid() x{uuid}"));
                    }
                    if fetching > 0 {
                        findings.push(format!("loading=isFetching x{fetching}"));
                    }
                } else {
                    let (ovr, rec, tx, catches) = count_cs_debt(&text);
                    if ovr > 0 {
                        findings.push(format!("override BaseService x{ovr}"));
                    }
                    if rec > 0 && !rel.ends_with("/BaseService.cs") {
                        findings.push(format!("ReconcileCollections x{rec}"));
                    }
                    if tx > 0 {
                        findings.push(format!("BeginTransactionAsync x{tx}"));
                    }
                    if catches > 0 {
                        findings.push(format!("catch {{}} rỗng x{catches}"));
                    }
                }
                out.push(ExemplarHealthItem {
                    archetype: arch_name.clone(),
                    side: side_label.to_string(),
                    file: rel.to_string(),
                    exists: true,
                    lines,
                    churn: churn.get(rel).copied().unwrap_or(0),
                    findings,
                });
            }
        }
    }
    out
}

// ============================================================================
// Markdown Rendering & Entrypoint
// ============================================================================

fn render_markdown(
    days: usize,
    top_n: usize,
    elapsed_ms: u128,
    fe: Option<&FrontendGraphReport>,
    be: Option<&BackendGraphReport>,
    exemplars: &[ExemplarHealthItem],
) -> String {
    let mut s = String::new();
    s.push_str("# Báo Cáo Đồ Thị Kiến Trúc & Danh Sách Dọn Nợ (cogain-fast arch-graph)\n\n");
    s.push_str(&format!(
        "- Phạm vi churn Git: `{days}` ngày gần nhất | Top mỗi bảng: `{top_n}` | Thời gian quét: `{elapsed_ms} ms`\n\n"
    ));

    if let Some(f) = fe {
        s.push_str("## 1. Đồ Thị Phụ Thuộc Frontend\n\n");
        s.push_str(&format!(
            "- Tổng file quét: `{}` | Tổng cạnh import AST: `{}` (runtime: `{}`, type-only: `{}`, dynamic: `{}`)\n",
            f.total_files, f.total_edges, f.runtime_edges, f.type_only_edges, f.dynamic_edges
        ));
        s.push_str(&format!(
            "- `frontend/shared/` ({} file ứng viên): **{} file mồ côi** (0 app dùng) | **{} file chỉ 1 app dùng** ({} dòng)\n",
            f.shared_total_files,
            f.shared_orphan_count,
            f.shared_single_app_count,
            f.shared_single_app_lines
        ));
        if !f.shared_single_app_by_app.is_empty() {
            let breakdown: Vec<String> = f
                .shared_single_app_by_app
                .iter()
                .map(|(k, v)| format!("`{k}`: {v}"))
                .collect();
            s.push_str(&format!("  - Phân bổ file `shared/` chỉ 1 app dùng: {}\n", breakdown.join(", ")));
        }
        s.push_str(&format!(
            "- Import chéo private route (`_components`/`-components`/`_hooks`/`-hooks`/...): **{} cạnh** từ **{} file**\n",
            f.cross_route_edges, f.cross_route_importer_files
        ));
        s.push_str(&format!(
            "- Vòng lặp phụ thuộc (Circular SCC >= 2 file): **{} vòng tổng** ({} file) | **{} vòng runtime** ({} file, đã tách `import type`)\n",
            f.circular_scc_count,
            f.circular_files_count,
            f.runtime_circular_scc_count,
            f.runtime_circular_files_count
        ));
        s.push_str(&format!(
            "- Vi phạm ranh giới `@shared`: **{} cạnh**\n\n",
            f.boundary_violations.len()
        ));

        if !f.top_cross_route_targets.is_empty() {
            s.push_str("### Top file private route bị import chéo nhiều nhất (nên rút về dùng chung trước)\n\n");
            s.push_str("| App | Tệp đích bị mượn | Số nơi mượn (fan-in) | Dòng | Churn |\n");
            s.push_str("| --- | --- | ---: | ---: | ---: |\n");
            for t in f.top_cross_route_targets.iter().take(top_n) {
                s.push_str(&format!(
                    "| `{}` | `{}` | {} | {} | {} |\n",
                    t.app, t.target, t.fan_in, t.lines, t.churn
                ));
            }
            s.push('\n');
        }

        if !f.top_single_app_shared.is_empty() {
            s.push_str("### Top file trong `frontend/shared/` chỉ có 1 app dùng (ứng viên rút về app)\n\n");
            s.push_str("| App duy nhất | Tệp trong `shared/` | Dòng | Direct importers | Churn |\n");
            s.push_str("| --- | --- | ---: | ---: | ---: |\n");
            for item in f.top_single_app_shared.iter().take(top_n) {
                let app = item.apps.first().map(|s| s.as_str()).unwrap_or("-");
                s.push_str(&format!(
                    "| `{app}` | `{}` | {} | {} | {} |\n",
                    item.file, item.lines, item.direct_importers, item.churn
                ));
            }
            s.push('\n');
        }

        if !f.top_orphan_shared.is_empty() {
            s.push_str("### Top file mồ côi trong `frontend/shared/` (0 app dùng)\n\n");
            s.push_str("| Tệp | Dòng | Churn |\n| --- | ---: | ---: |\n");
            for item in f.top_orphan_shared.iter().take(top_n) {
                s.push_str(&format!("| `{}` | {} | {} |\n", item.file, item.lines, item.churn));
            }
            s.push('\n');
        }

        if !f.top_circular_sccs.is_empty() {
            s.push_str("### Vòng lặp phụ thuộc Frontend (Circular SCC)\n\n");
            for (idx, scc) in f.top_circular_sccs.iter().take(10).enumerate() {
                let preview: Vec<&str> = scc.files.iter().take(5).map(|s| s.as_str()).collect();
                let extra = if scc.size > 5 {
                    format!(" (+{} file)", scc.size - 5)
                } else {
                    String::new()
                };
                s.push_str(&format!(
                    "- Vòng #{}: {} file - `{}`{}\n",
                    idx + 1,
                    scc.size,
                    preview.join("`, `"),
                    extra
                ));
            }
            s.push('\n');
        }

        if !f.top_hotspots.is_empty() {
            s.push_str("### Bảng xếp hạng ưu tiên dọn nợ Frontend (`churn x fan-in x anti-pattern`)\n\n");
            s.push_str("| Điểm ưu tiên | Tệp | Dòng | Churn | Fan-in | Tín hiệu nợ |\n");
            s.push_str("| ---: | --- | ---: | ---: | ---: | --- |\n");
            for h in f.top_hotspots.iter().take(top_n) {
                s.push_str(&format!(
                    "| {} | `{}` | {} | {} | {} | {} |\n",
                    h.priority_score,
                    h.file,
                    h.lines,
                    h.churn,
                    h.fan_in,
                    h.reasons.join(", ")
                ));
            }
            s.push('\n');
        }
    }

    if let Some(b) = be {
        s.push_str("## 2. Đồ Thị Sở Hữu & Nợ Kỹ Thuật Backend\n\n");
        s.push_str("### Tổng quan theo 6 Microservices\n\n");
        s.push_str("| Service | Files | Dòng | >800L | BaseService override | Reconcile | BeginTx | catch {} | gRPC gọi tới |\n");
        s.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
        for sm in &b.services {
            let grpc = if sm.grpc_dependencies.is_empty() {
                "-".to_string()
            } else {
                sm.grpc_dependencies.join(", ")
            };
            s.push_str(&format!(
                "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                sm.service,
                sm.files,
                sm.lines,
                sm.god_files_gt_800,
                sm.base_service_overrides,
                sm.reconcile_calls,
                sm.direct_begin_tx,
                sm.empty_catches,
                grpc
            ));
        }
        s.push('\n');

        s.push_str(&format!(
            "- `BuildingBlocks/Shared/{{Dto,Enums}}` ({} file): **{} file không có service dùng** | **{} file chỉ 1 service dùng** ({} dòng)\n",
            b.shared_dto_enum_total_files,
            b.shared_unused_count,
            b.shared_single_service_count,
            b.shared_single_service_lines
        ));
        if !b.shared_single_service_by_owner.is_empty() {
            let breakdown: Vec<String> = b
                .shared_single_service_by_owner
                .iter()
                .map(|(k, v)| format!("`{k}`: {v}"))
                .collect();
            s.push_str(&format!("  - Phân bổ file Shared DTO/Enum chỉ 1 service dùng: {}\n\n", breakdown.join(", ")));
        }

        if !b.top_single_service_shared.is_empty() {
            s.push_str("### Top file trong `BuildingBlocks/Shared/{Dto,Enums}` chỉ thuộc 1 service\n\n");
            s.push_str("| Service sở hữu | Tệp | Dòng | Ref files | Churn |\n");
            s.push_str("| --- | --- | ---: | ---: | ---: |\n");
            for item in b.top_single_service_shared.iter().take(top_n) {
                let svc = item.services.first().map(|s| s.as_str()).unwrap_or("-");
                s.push_str(&format!(
                    "| `{svc}` | `{}` | {} | {} | {} |\n",
                    item.file, item.lines, item.ref_files, item.churn
                ));
            }
            s.push('\n');
        }

        if !b.top_hotspots.is_empty() {
            s.push_str("### Bảng xếp hạng ưu tiên dọn nợ Backend\n\n");
            s.push_str("| Điểm ưu tiên | Tệp | Dòng | Churn | Tín hiệu nợ |\n");
            s.push_str("| ---: | --- | ---: | ---: | --- |\n");
            for h in b.top_hotspots.iter().take(top_n) {
                s.push_str(&format!(
                    "| {} | `{}` | {} | {} | {} |\n",
                    h.priority_score,
                    h.file,
                    h.lines,
                    h.churn,
                    h.reasons.join(", ")
                ));
            }
            s.push('\n');
        }
    }

    if !exemplars.is_empty() {
        s.push_str("## 3. Kiểm Tra Độ Sạch Mẫu Chuẩn (`archetype-exemplars.json`)\n\n");
        let dirty: Vec<&ExemplarHealthItem> = exemplars
            .iter()
            .filter(|e| !e.exists || !e.findings.is_empty())
            .collect();
        s.push_str(&format!(
            "- Tổng mẫu đã kiểm tra: `{}` | Đạt sạch: `{}` | Có cảnh báo/nợ cũ: `{}`\n\n",
            exemplars.len(),
            exemplars.len() - dirty.len(),
            dirty.len()
        ));
        if !dirty.is_empty() {
            s.push_str("| Archetype | Tầng | Tệp mẫu | Dòng | Ghi nhận nợ |\n");
            s.push_str("| --- | --- | --- | ---: | --- |\n");
            for e in dirty {
                s.push_str(&format!(
                    "| `{}` | {} | `{}` | {} | {} |\n",
                    e.archetype,
                    e.side,
                    e.file,
                    e.lines,
                    e.findings.join(", ")
                ));
            }
            s.push('\n');
        }
    }

    s
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }

    let mut want_json = false;
    let mut scope = Scope::All;
    let mut days = 90usize;
    let mut top_n = 25usize;
    let mut out_arg: Option<String> = None;
    let mut root_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => want_json = true,
            "--scope" if i + 1 < args.len() => {
                i += 1;
                let Some(parsed_scope) = Scope::parse(&args[i]) else {
                    eprintln!("✖ --scope không hợp lệ '{}'. Dùng: all|frontend|backend|exemplars", args[i]);
                    return EXIT_INVALID_ARGS;
                };
                scope = parsed_scope;
            }
            "--days" if i + 1 < args.len() => {
                i += 1;
                let Ok(v) = args[i].parse::<usize>() else {
                    eprintln!("✖ --days phải là số nguyên dương: '{}'", args[i]);
                    return EXIT_INVALID_ARGS;
                };
                days = v.max(1);
            }
            "--top" if i + 1 < args.len() => {
                i += 1;
                let Ok(v) = args[i].parse::<usize>() else {
                    eprintln!("✖ --top phải là số nguyên dương: '{}'", args[i]);
                    return EXIT_INVALID_ARGS;
                };
                top_n = v.max(1);
            }
            "--out" if i + 1 < args.len() => {
                i += 1;
                out_arg = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ: '{other}'. Dùng --help để xem hướng dẫn.");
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

    let t0 = Instant::now();
    let churn = load_git_churn(&root, days);
    let fe_report = if scope.includes_fe() {
        Some(analyze_frontend(&root, &churn, top_n))
    } else {
        None
    };
    let be_report = if scope.includes_be() {
        Some(analyze_backend(&root, &churn, top_n))
    } else {
        None
    };
    let exemplar_items = if scope.includes_exemplars() {
        analyze_exemplars(&root, &churn)
    } else {
        Vec::new()
    };
    let elapsed_ms = t0.elapsed().as_millis();

    if want_json {
        let payload = json!({
            "schema_version": SCHEMA_VERSION,
            "scope": scope.as_str(),
            "days": days,
            "top": top_n,
            "elapsed_ms": elapsed_ms,
            "frontend": fe_report,
            "backend": be_report,
            "exemplars": exemplar_items,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
        return EXIT_OK;
    }

    let md = render_markdown(
        days,
        top_n,
        elapsed_ms,
        fe_report.as_ref(),
        be_report.as_ref(),
        &exemplar_items,
    );

    if let Some(out_rel) = out_arg {
        let out_path = if Path::new(&out_rel).is_absolute() {
            PathBuf::from(&out_rel)
        } else {
            root.join(&out_rel)
        };
        if let Some(parent) = out_path.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                eprintln!("✖ Không thể tạo thư mục '{}': {e}", parent.display());
                return EXIT_FAIL;
            }
        }
        if let Err(e) = fs::write(&out_path, &md) {
            eprintln!("✖ Không thể ghi báo cáo '{}': {e}", out_path.display());
            return EXIT_FAIL;
        }
        println!(
            "Đã xuất báo cáo đồ thị kiến trúc & dọn nợ ({} ms) tại: {}",
            elapsed_ms,
            to_posix_rel(&root, &out_path)
        );
    } else {
        print!("{md}");
    }

    EXIT_OK
}

pub(crate) struct FeDocsSnapshot {
    pub(crate) total_files: usize,
    pub(crate) total_edges: usize,
    pub(crate) runtime_edges: usize,
    pub(crate) type_only_edges: usize,
    pub(crate) shared_total_files: usize,
    pub(crate) shared_orphan_count: usize,
    pub(crate) shared_single_app_count: usize,
    pub(crate) shared_single_app_lines: usize,
    pub(crate) shared_single_app_by_app: BTreeMap<String, usize>,
    pub(crate) cross_route_edges: usize,
    pub(crate) cross_route_importer_files: usize,
    pub(crate) circular_scc_count: usize,
    pub(crate) circular_files_count: usize,
    pub(crate) runtime_circular_scc_count: usize,
    pub(crate) runtime_circular_files_count: usize,
    pub(crate) top_runtime_circular_sccs: Vec<CircularScc>,
    pub(crate) boundary_violations: Vec<BoundaryEdge>,
}

pub(crate) struct BeDocsSnapshot {
    pub(crate) service_files: BTreeMap<String, (usize, usize)>,
    pub(crate) shared_dto_enum_total_files: usize,
    pub(crate) shared_unused_count: usize,
    pub(crate) shared_single_service_count: usize,
    pub(crate) shared_single_service_lines: usize,
    pub(crate) shared_single_service_by_owner: BTreeMap<String, usize>,
}

pub(crate) fn analyze_frontend_for_docs(root: &Path) -> FeDocsSnapshot {
    let empty_churn: HashMap<String, usize> = HashMap::new();
    let rep = analyze_frontend(root, &empty_churn, 15);
    FeDocsSnapshot {
        total_files: rep.total_files,
        total_edges: rep.total_edges,
        runtime_edges: rep.runtime_edges,
        type_only_edges: rep.type_only_edges,
        shared_total_files: rep.shared_total_files,
        shared_orphan_count: rep.shared_orphan_count,
        shared_single_app_count: rep.shared_single_app_count,
        shared_single_app_lines: rep.shared_single_app_lines,
        shared_single_app_by_app: rep.shared_single_app_by_app,
        cross_route_edges: rep.cross_route_edges,
        cross_route_importer_files: rep.cross_route_importer_files,
        circular_scc_count: rep.circular_scc_count,
        circular_files_count: rep.circular_files_count,
        runtime_circular_scc_count: rep.runtime_circular_scc_count,
        runtime_circular_files_count: rep.runtime_circular_files_count,
        top_runtime_circular_sccs: rep.top_runtime_circular_sccs,
        boundary_violations: rep.boundary_violations,
    }
}

pub(crate) fn analyze_backend_for_docs(root: &Path) -> BeDocsSnapshot {
    let empty_churn: HashMap<String, usize> = HashMap::new();
    let rep = analyze_backend(root, &empty_churn, 15);
    let mut service_files = BTreeMap::new();
    for s in rep.services {
        service_files.insert(s.service, (s.files, s.lines));
    }
    BeDocsSnapshot {
        service_files,
        shared_dto_enum_total_files: rep.shared_dto_enum_total_files,
        shared_unused_count: rep.shared_unused_count,
        shared_single_service_count: rep.shared_single_service_count,
        shared_single_service_lines: rep.shared_single_service_lines,
        shared_single_service_by_owner: rep.shared_single_service_by_owner,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_grpc_deps_includes_platform_protos_and_excludes_disabled_user_identity() {
        let code = r#"
            services.AddEnumLabels();
            services.AddSystemSettingsClient();
            services.AddScheduledTasks();
            services.AddHttpClient<UserIdentityClient>();
        "#;
        let deps = detect_grpc_deps(code, "HR");
        assert!(deps.contains(&"MasterData".to_string()));

        // Chỉ gọi HTTP UserIdentityClient không được tính là gRPC dep
        let http_only = "services.AddHttpClient<UserIdentityClient>();";
        assert!(detect_grpc_deps(http_only, "WorkFlow").is_empty());

        // MasterData gọi SettingReferenceCatalogGrpc sang 5 dịch vụ
        let md_code = r#"
            services.AddGrpcClient<SettingReferenceCatalogGrpc.SettingReferenceCatalogGrpcClient>("SettingRef:CRM");
            services.AddGrpcClient<SettingReferenceCatalogGrpc.SettingReferenceCatalogGrpcClient>("SettingRef:WorkFlow");
        "#;
        let md_deps = detect_grpc_deps(md_code, "MasterData");
        assert!(md_deps.contains(&"CRM".to_string()));
        assert!(md_deps.contains(&"WorkFlow".to_string()));
    }

    #[test]
    fn import_visitor_distinguishes_type_only_and_runtime_imports() {
        let src = r#"
            import type { Foo } from './foo';
            import { type Bar } from './bar';
            import { baz, type Qux } from './baz';
            export type * from './types';
            export * from './runtime-reexport';
            const lazy = () => import('./lazy');
        "#;
        let alloc = Allocator::default();
        let parsed = Parser::new(&alloc, src, SourceType::ts()).parse();
        let mut visitor = ImportVisitor {
            specifiers: Vec::new(),
        };
        visitor.visit_program(&parsed.program);
        let by_spec: BTreeMap<&str, (bool, bool)> = visitor
            .specifiers
            .iter()
            .map(|s| (s.specifier.as_str(), (s.is_type_only, s.is_dynamic)))
            .collect();
        assert_eq!(by_spec.get("./foo"), Some(&(true, false)));
        assert_eq!(by_spec.get("./bar"), Some(&(true, false)));
        assert_eq!(by_spec.get("./baz"), Some(&(false, false)));
        assert_eq!(by_spec.get("./types"), Some(&(true, false)));
        assert_eq!(by_spec.get("./runtime-reexport"), Some(&(false, false)));
        assert_eq!(by_spec.get("./lazy"), Some(&(false, true)));
    }
}

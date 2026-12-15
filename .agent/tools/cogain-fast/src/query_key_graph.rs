use crate::common::{
    byte_offset_to_line_col, collect_files, resolve_target_root, to_posix_rel, EXIT_FAIL,
    EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, CallExpression, Expression, ImportDeclarationSpecifier, ObjectProperty,
    ObjectPropertyKind, Statement,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const PRODUCER_HOOKS: &[&str] = &[
    "useQuery",
    "useInfiniteQuery",
    "useSuspenseQuery",
    "useSuspenseInfiniteQuery",
    "usePrefetchQuery",
    "usePrefetchInfiniteQuery",
    "queryOptions",
    "infiniteQueryOptions",
    "fetchQuery",
    "fetchInfiniteQuery",
    "prefetchQuery",
    "prefetchInfiniteQuery",
    "ensureQueryData",
    "ensureInfiniteQueryData",
];
const CONSUMER_METHODS: &[&str] = &[
    "invalidateQueries",
    "setQueryData",
    "setQueriesData",
    "getQueryData",
    "getQueriesData",
    "removeQueries",
    "refetchQueries",
    "resetQueries",
    "cancelQueries",
];

#[derive(Clone, Serialize)]
struct QueryItem {
    file: String,
    line: usize,
    call: String,
    #[serde(rename = "queryKey")]
    query_key: String,
}

fn normalize_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut prev_ws = false;
    for ch in s.chars() {
        if let Some(q) = in_quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            in_quote = Some(ch);
            prev_ws = false;
            out.push(ch);
        } else if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn source_type_for_ts(path: &Path) -> SourceType {
    match path.extension().and_then(|e| e.to_str()) {
        Some("tsx") => SourceType::tsx(),
        Some("jsx") => SourceType::jsx(),
        _ => SourceType::ts(),
    }
}

struct GraphVisitor<'a> {
    src: &'a str,
    rel: &'a str,
    key_filter: Option<&'a str>,
    producers: Vec<QueryItem>,
    consumers: Vec<QueryItem>,
}

impl<'a> GraphVisitor<'a> {
    fn extract_query_key(&self, arg: &Argument<'a>, is_consumer: bool) -> Option<String> {
        let raw: String = match arg {
            Argument::ObjectExpression(obj) => {
                let mut found_qk = None;
                let mut found_pred = None;
                let mut spreads = Vec::new();
                for prop in &obj.properties {
                    match prop {
                        ObjectPropertyKind::ObjectProperty(p) => {
                            let key_cow = p.key.static_name();
                            let key_name = key_cow.as_ref().and_then(|n| n.as_str());
                            if key_name == Some("queryKey") {
                                let sp = p.value.span();
                                found_qk = Some(self.src[sp.start as usize..sp.end as usize].to_string());
                                break;
                            } else if is_consumer && key_name == Some("predicate") {
                                let sp = p.value.span();
                                found_pred = Some(format!(
                                    "<predicate:{}>",
                                    &self.src[sp.start as usize..sp.end as usize]
                                ));
                            }
                        }
                        ObjectPropertyKind::SpreadProperty(sp_prop) => {
                            let sp = sp_prop.argument.span();
                            spreads.push(format!("...{}", &self.src[sp.start as usize..sp.end as usize]));
                        }
                        _ => {}
                    }
                }
                if let Some(qk) = found_qk {
                    qk
                } else if let Some(pred) = found_pred {
                    pred
                } else if !spreads.is_empty() {
                    format!("{{ {} }}", spreads.join(", "))
                } else if is_consumer && obj.properties.is_empty() {
                    "*".to_string()
                } else {
                    return None;
                }
            }
            _ => {
                let sp = arg.span();
                self.src[sp.start as usize..sp.end as usize].to_string()
            }
        };
        let norm = normalize_ws(&raw);
        if let Some(kf) = self.key_filter {
            if norm != "*" && !norm.to_lowercase().contains(kf) {
                return None;
            }
        }
        Some(norm)
    }
}

impl<'a> Visit<'a> for GraphVisitor<'a> {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let callee = match &it.callee {
            Expression::Identifier(id) => Some(id.name.as_str()),
            Expression::StaticMemberExpression(m) => Some(m.property.name.as_str()),
            _ => None,
        };
        if let Some(cname) = callee {
            let is_prod = PRODUCER_HOOKS.contains(&cname);
            let is_cons = !is_prod && CONSUMER_METHODS.contains(&cname);
            if is_prod || is_cons {
                let maybe_qkey = if it.arguments.is_empty() {
                    if is_cons {
                        match self.key_filter {
                            Some(_) => Some("*".to_string()),
                            None => Some("*".to_string()),
                        }
                    } else {
                        None
                    }
                } else {
                    self.extract_query_key(&it.arguments[0], is_cons)
                };
                if let Some(qkey) = maybe_qkey {
                    let (line, _) = byte_offset_to_line_col(self.src, it.span.start as usize);
                    let item = QueryItem {
                        file: self.rel.to_string(),
                        line,
                        call: cname.to_string(),
                        query_key: qkey,
                    };
                    if is_prod {
                        self.producers.push(item);
                    } else {
                        self.consumers.push(item);
                    }
                }
            }
        }
        walk::walk_call_expression(self, it);
    }
}

fn contains_any_query_hint(text: &str) -> bool {
    PRODUCER_HOOKS.iter().any(|k| text.contains(k))
        || CONSUMER_METHODS.iter().any(|k| text.contains(k))
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Cogain Query Key Family Graph CLI (Rust oxc AST, chỉ đọc)

Cách dùng:
  cogain-fast query-key-graph --path <dir-or-file> [--key <substr>] [--root <dir>] [--json]

Options:
  --path <rel>   Thư mục hoặc tệp frontend cần quét (mặc định: frontend/shared/hooks)
  --key <substr> Lọc các queryKey chứa chuỗi khóa (không phân biệt hoa thường)
  --root <dir>   Thư mục gốc checkout đích (mặc định: git toplevel hoặc cwd)
  --json         Xuất đúng 1 JSON document ra stdout
  -h, --help     Hiển thị trợ giúp và thoát 0"
        );
        return EXIT_OK;
    }

    let mut want_json = false;
    let mut path_arg = "frontend/shared/hooks".to_string();
    let mut key_filter: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut parse_err: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => want_json = true,
            "--path" if i + 1 < args.len() => {
                i += 1;
                path_arg = args[i].clone();
            }
            "--key" if i + 1 < args.len() => {
                i += 1;
                key_filter = Some(args[i].to_lowercase());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                if parse_err.is_none() {
                    parse_err = Some(format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}"));
                }
            }
        }
        i += 1;
    }
    if let Some(err) = parse_err {
        if want_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "invalid_args",
                    "error": err,
                    "scope": {},
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }))
                .unwrap()
            );
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let scan_target = if Path::new(&path_arg).is_absolute() {
        Path::new(&path_arg).to_path_buf()
    } else {
        root.join(&path_arg)
    };
    if !scan_target.exists() {
        let p = json!({
            "schema_version": SCHEMA_VERSION,
            "status": "invalid_args",
            "error": format!("Không tìm thấy đường dẫn: {path_arg}"),
            "scope": { "path": path_arg },
            "findings": [],
            "changes": [],
            "skipped": [],
            "verification": { "status": "not_run" }
        });
        if want_json {
            println!("{}", serde_json::to_string_pretty(&p).unwrap());
        } else {
            eprintln!("✖ {}", p["error"].as_str().unwrap());
        }
        return EXIT_INVALID_ARGS;
    }

    let files = collect_files(&scan_target, &[".ts", ".tsx", ".js", ".jsx", ".mts"], true);
    let key_ref = key_filter.as_deref();

    let per_file: Vec<(Vec<QueryItem>, Vec<QueryItem>, Option<serde_json::Value>)> = files
        .par_iter()
        .filter_map(|file| {
            let rel = to_posix_rel(&root, file);
            let text = match fs::read_to_string(file) {
                Ok(t) => t,
                Err(e) => {
                    return Some((
                        Vec::new(),
                        Vec::new(),
                        Some(json!({ "file": rel, "reason": format!("read_error: {e}") })),
                    ));
                }
            };
            if !contains_any_query_hint(&text) {
                return None;
            }
            let alloc = Allocator::default();
            let parsed = Parser::new(&alloc, &text, source_type_for_ts(file)).parse();
            let skip_note = if !parsed.diagnostics.is_empty() {
                Some(json!({
                    "file": rel,
                    "reason": format!("syntax_errors: {}", parsed.diagnostics.len())
                }))
            } else {
                None
            };
            let mut visitor = GraphVisitor {
                src: &text,
                rel: &rel,
                key_filter: key_ref,
                producers: Vec::new(),
                consumers: Vec::new(),
            };
            visitor.visit_program(&parsed.program);
            if visitor.producers.is_empty() && visitor.consumers.is_empty() && skip_note.is_none() {
                None
            } else {
                Some((visitor.producers, visitor.consumers, skip_note))
            }
        })
        .collect();

    let mut producers = Vec::new();
    let mut consumers = Vec::new();
    let mut skipped = Vec::new();
    for (p, c, sk) in per_file {
        producers.extend(p);
        consumers.extend(c);
        if let Some(s) = sk {
            skipped.push(s);
        }
    }
    producers.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
    consumers.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": "ok",
        "scope": {
            "path": path_arg,
            "key_filter": key_filter,
            "files_scanned": files.len()
        },
        "findings": [{ "producers": producers, "consumers": consumers }],
        "changes": [],
        "skipped": skipped,
        "verification": { "status": "static_ast_read" }
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        let prods = payload["findings"][0]["producers"].as_array().unwrap();
        let cons = payload["findings"][0]["consumers"].as_array().unwrap();
        println!("=== Query Key Graph ({path_arg}, {} files) ===", files.len());
        println!("Producers ({}):", prods.len());
        for p in prods {
            println!("  {}:{} [{}] {}", p["file"].as_str().unwrap(), p["line"], p["call"].as_str().unwrap(), p["queryKey"].as_str().unwrap());
        }
        println!("Consumers ({}):", cons.len());
        for c in cons {
            println!("  {}:{} [{}] {}", c["file"].as_str().unwrap(), c["line"], c["call"].as_str().unwrap(), c["queryKey"].as_str().unwrap());
        }
    }
    EXIT_OK
}

const HOOK_DEBT_APPS: &[&str] = &[
    "bizdoc",
    "crm",
    "erp",
    "helpdesk",
    "hrm",
    "interactive",
    "workflow",
];

fn is_tanstack_hook_debt_api(name: &str) -> bool {
    matches!(
        name,
        "useQuery"
            | "useSuspenseQuery"
            | "useInfiniteQuery"
            | "useSuspenseInfiniteQuery"
            | "useQueries"
            | "useSuspenseQueries"
            | "useMutation"
            | "queryOptions"
            | "infiniteQueryOptions"
    )
}

struct HookDebtVisitor {
    services: HashMap<String, String>,
    queries: HashSet<String>,
    in_query: bool,
    methods: BTreeSet<String>,
}

impl HookDebtVisitor {
    fn record_member_expr(&mut self, expr: &Expression<'_>) {
        if let Expression::StaticMemberExpression(mem) = expr {
            if let Expression::Identifier(obj_id) = &mem.object {
                if let Some(svc) = self.services.get(obj_id.name.as_str()) {
                    self.methods
                        .insert(format!("{svc}.{}", mem.property.name.as_str()));
                }
            }
        }
    }
}

impl<'a> Visit<'a> for HookDebtVisitor {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let prev = self.in_query;
        if let Expression::Identifier(ident) = &it.callee {
            if self.queries.contains(ident.name.as_str()) {
                self.in_query = true;
            }
        }
        if self.in_query {
            self.record_member_expr(&it.callee);
        }
        walk::walk_call_expression(self, it);
        self.in_query = prev;
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        if self.in_query {
            let key_cow = it.key.static_name();
            let key_name = key_cow.as_ref().and_then(|n| n.as_str());
            if matches!(key_name, Some("queryFn" | "mutationFn")) {
                self.record_member_expr(&it.value);
            }
        }
        walk::walk_object_property(self, it);
    }
}

pub fn extract_shared_service_query_methods(path: &Path, src: &str) -> Vec<String> {
    if !src.contains("@shared/services/") || !src.contains("@tanstack/react-query") {
        return Vec::new();
    }
    let alloc = Allocator::default();
    let parsed = Parser::new(&alloc, src, source_type_for_ts(path)).parse();
    let mut services: HashMap<String, String> = HashMap::new();
    let mut queries: HashSet<String> = HashSet::new();

    for stmt in &parsed.program.body {
        let Statement::ImportDeclaration(decl) = stmt else {
            continue;
        };
        if decl.import_kind.is_type() {
            continue;
        }
        let Some(module) = decl.source.value.as_str() else {
            continue;
        };
        let Some(specs) = &decl.specifiers else {
            continue;
        };
        for spec in specs {
            match spec {
                ImportDeclarationSpecifier::ImportDefaultSpecifier(def) => {
                    if module.starts_with("@shared/services/") {
                        services.insert(
                            def.local.name.as_str().to_string(),
                            format!("{module}:default"),
                        );
                    }
                }
                ImportDeclarationSpecifier::ImportSpecifier(named) => {
                    if named.import_kind.is_type() {
                        continue;
                    }
                    let imported = named.imported.name().as_str();
                    let local = named.local.name.as_str();
                    if module == "@tanstack/react-query" && is_tanstack_hook_debt_api(imported) {
                        queries.insert(local.to_string());
                    }
                    if module.starts_with("@shared/services/") {
                        services.insert(local.to_string(), format!("{module}:{imported}"));
                    }
                }
                _ => {}
            }
        }
    }
    if services.is_empty() || queries.is_empty() {
        return Vec::new();
    }
    let mut visitor = HookDebtVisitor {
        services,
        queries,
        in_query: false,
        methods: BTreeSet::new(),
    };
    visitor.visit_program(&parsed.program);
    visitor.methods.into_iter().collect()
}

fn collect_hook_debt_sources(root: &Path, rel_dir: &str, hook_only: bool, out: &mut Vec<PathBuf>) {
    let abs = root.join(rel_dir);
    let Ok(rd) = fs::read_dir(&abs) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for ent in entries {
        let name = ent.file_name();
        let name_s = name.to_string_lossy();
        let Ok(ft) = ent.file_type() else {
            continue;
        };
        let next_rel = format!("{rel_dir}/{name_s}");
        if ft.is_dir() {
            if name_s != "__tests__" && name_s != "node_modules" {
                collect_hook_debt_sources(root, &next_rel, hook_only, out);
            }
        } else if ft.is_file() {
            let is_ts = name_s.ends_with(".ts") || name_s.ends_with(".tsx");
            if !is_ts {
                continue;
            }
            let is_excluded = [".test.ts", ".test.tsx", ".spec.ts", ".spec.tsx", ".gen.ts", ".gen.tsx", ".d.ts", ".d.tsx"]
                .iter()
                .any(|suf| name_s.ends_with(suf));
            if is_excluded {
                continue;
            }
            if hook_only
                && !(next_rel.contains("/hooks/")
                    || next_rel.contains("/-hooks/")
                    || next_rel.contains("/_hooks/"))
            {
                continue;
            }
            out.push(ent.path());
        }
    }
}

pub fn scan_shared_hook_debt(root: &Path) -> BTreeMap<String, String> {
    let mut shared_files = Vec::new();
    collect_hook_debt_sources(root, "frontend/shared/hooks", false, &mut shared_files);

    let shared_results: Vec<(String, Vec<String>)> = shared_files
        .par_iter()
        .filter_map(|p| {
            let raw = fs::read_to_string(p).ok()?;
            let methods = extract_shared_service_query_methods(p, &raw);
            if methods.is_empty() {
                None
            } else {
                Some((to_posix_rel(root, p), methods))
            }
        })
        .collect();

    let mut shared_map: HashMap<String, String> = HashMap::new();
    for (rel, methods) in shared_results {
        for m in methods {
            shared_map.insert(m, rel.clone());
        }
    }
    if shared_map.is_empty() {
        return BTreeMap::new();
    }

    let mut app_files = Vec::new();
    for app in HOOK_DEBT_APPS {
        collect_hook_debt_sources(root, &format!("frontend/{app}/src"), true, &mut app_files);
    }

    let debt_pairs: Vec<(String, String)> = app_files
        .par_iter()
        .flat_map_iter(|p| {
            let methods = fs::read_to_string(p)
                .ok()
                .map(|raw| extract_shared_service_query_methods(p, &raw))
                .unwrap_or_default();
            let rel = if methods.is_empty() {
                String::new()
            } else {
                to_posix_rel(root, p)
            };
            methods
                .into_iter()
                .filter_map(|m| {
                    shared_map
                        .get(&m)
                        .map(|shared_file| (format!("{rel}|{m}"), shared_file.clone()))
                })
                .collect::<Vec<_>>()
        })
        .collect();

    debt_pairs.into_iter().collect()
}

fn parse_baseline_keys(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect()
}

fn print_hook_debt_help() {
    println!(
        "Cogain Shared Hook Debt Scanner (Rust oxc_parser + rayon, nhanh gấp ~100x so với Node ts.createSourceFile)

Cách dùng:
  cogain-fast hook-debt [check|new|resolved|list|prune] [--baseline <path>] [--base <git_ref>] [--root <dir>] [--json]

Modes:
  check      (Mặc định) Đối chiếu nợ hook app-local bọc trùng @shared/services so với baseline (và --base <commit>)
  new        Chỉ in các cặp `file|service:method` phát sinh mới chưa có trong baseline (thay thế hoàn toàn `node -e`)
  resolved   Chỉ in các cặp trong baseline đã được dọn sạch
  list       In toàn bộ các cặp `file|service:method -> shared_hook` hiện có
  prune      Cập nhật lại tệp baseline theo trạng thái đã thu gọn (cấm thêm nợ mới)"
    );
}

pub fn run_hook_debt(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_hook_debt_help();
        return EXIT_OK;
    }
    let t0 = Instant::now();
    let mut mode = "check";
    let mut baseline_rel = "frontend/scripts/shared-hook-debt.baseline.txt".to_string();
    let mut base_ref: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut want_json = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "check" | "new" | "resolved" | "list" | "prune" if i == 0 => mode = args[i].as_str(),
            "--new-only" | "--new" => mode = "new",
            "--resolved" => mode = "resolved",
            "--list" => mode = "list",
            "--prune" => mode = "prune",
            "--json" => want_json = true,
            "--baseline" if i + 1 < args.len() => {
                i += 1;
                baseline_rel = args[i].clone();
            }
            "--base" if i + 1 < args.len() => {
                i += 1;
                base_ref = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ cho hook-debt: {other}");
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

    let debt = scan_shared_hook_debt(&root);
    let current_keys: BTreeSet<String> = debt.keys().cloned().collect();
    let baseline_path = root.join(&baseline_rel);
    let baseline_keys = fs::read_to_string(&baseline_path)
        .map(|raw| parse_baseline_keys(&raw))
        .unwrap_or_default();

    let new_debt: Vec<String> = current_keys.difference(&baseline_keys).cloned().collect();
    let resolved_debt: Vec<String> = baseline_keys.difference(&current_keys).cloned().collect();

    let mut errors: Vec<String> = new_debt
        .iter()
        .map(|k| {
            format!(
                "{k}: tái dùng {}",
                debt.get(k).map(|s| s.as_str()).unwrap_or("@shared/hooks")
            )
        })
        .collect();

    if let Some(ref bref) = base_ref {
        let ls_ok = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["ls-tree", bref, "--", &baseline_rel])
            .output()
            .ok()
            .filter(|o| o.status.success() && !o.stdout.is_empty())
            .is_some();
        if ls_ok {
            let prev_raw = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["show", &format!("{bref}:{baseline_rel}")])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_default();
            let prev_keys = parse_baseline_keys(&prev_raw);
            for k in baseline_keys.difference(&prev_keys) {
                errors.push(format!("{k}: không được thêm vào baseline"));
            }
            let reduced_files: HashSet<&str> = prev_keys
                .difference(&current_keys)
                .filter_map(|k| k.split('|').next())
                .collect();
            let owed_files: HashSet<&str> =
                prev_keys.iter().filter_map(|k| k.split('|').next()).collect();
            if let Ok(diff_out) = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["diff", "--numstat", "--no-renames", bref, "--", "frontend"])
                .output()
            {
                if diff_out.status.success() {
                    for line in String::from_utf8_lossy(&diff_out.stdout).lines() {
                        let mut parts = line.split('\t');
                        let added = parts
                            .next()
                            .and_then(|n| n.parse::<u64>().ok())
                            .unwrap_or(0);
                        let _deleted = parts.next();
                        if let Some(file) = parts.next() {
                            if added > 0 && owed_files.contains(file) && !reduced_files.contains(file)
                            {
                                errors.push(format!(
                                    "{file}: chuyển ít nhất một method sang hook dùng chung trước khi thêm dòng vào bản sao"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    if mode == "check" && baseline_path.exists() {
        for k in &resolved_debt {
            errors.push(format!("{k}: đã hết nợ; chạy `cogain-fast hook-debt prune`"));
        }
    }

    if mode == "prune" && errors.is_empty() {
        let mut body: String = current_keys.iter().map(|k| format!("{k}\n")).collect();
        if current_keys.is_empty() {
            body.clear();
        }
        if let Err(e) = crate::common::atomic_write_bytes(&baseline_path, body.as_bytes()) {
            eprintln!("✖ Không ghi được baseline {}: {e}", baseline_path.display());
            return EXIT_FAIL;
        }
    }

    let elapsed_ms = t0.elapsed().as_millis();
    let unique_files: BTreeSet<&str> = current_keys
        .iter()
        .filter_map(|k| k.split('|').next())
        .collect();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "mode": mode,
                "elapsed_ms": elapsed_ms,
                "current_count": current_keys.len(),
                "unique_files": unique_files.len(),
                "baseline_count": baseline_keys.len(),
                "new_count": new_debt.len(),
                "resolved_count": resolved_debt.len(),
                "new_debt": new_debt,
                "resolved_debt": resolved_debt,
                "errors": errors,
            }))
            .unwrap()
        );
        return if mode == "check" && !errors.is_empty() {
            EXIT_FAIL
        } else {
            EXIT_OK
        };
    }

    match mode {
        "new" => {
            for k in &new_debt {
                println!("{k}");
            }
            EXIT_OK
        }
        "resolved" => {
            for k in &resolved_debt {
                println!("{k}");
            }
            EXIT_OK
        }
        "list" => {
            for (k, shared_f) in &debt {
                println!("{k} -> {shared_f}");
            }
            EXIT_OK
        }
        _ => {
            if !errors.is_empty() {
                eprintln!("[fe-single-feature-implementation]\n{}", errors.join("\n"));
                EXIT_FAIL
            } else {
                println!(
                    "[fe-single-feature-implementation] {} mục trong {} tệp ({elapsed_ms}ms Rust AST).",
                    current_keys.len(),
                    unique_files.len()
                );
                EXIT_OK
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_string_literal_spaces_and_captures_global_predicate_and_spread() {
        assert_eq!(normalize_ws("[\n  'a  b',\n  id\n]"), "[ 'a  b', id ]");
        let src = r#"
            useQuery({ ...orderQueryOptions(id), enabled: true });
            useSuspenseInfiniteQuery({ "queryKey": ['sales-orders', filter] });
            queryClient.invalidateQueries();
            queryClient.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'sales-orders' });
        "#;
        let alloc = Allocator::default();
        let parsed = Parser::new(&alloc, src, SourceType::tsx()).parse();
        let mut v = GraphVisitor {
            src,
            rel: "sample.tsx",
            key_filter: None,
            producers: Vec::new(),
            consumers: Vec::new(),
        };
        v.visit_program(&parsed.program);
        assert_eq!(v.producers.len(), 2);
        assert_eq!(v.producers[0].query_key, "{ ...orderQueryOptions(id) }");
        assert_eq!(v.producers[1].query_key, "['sales-orders', filter]");
        assert_eq!(v.consumers.len(), 2);
        assert_eq!(v.consumers[0].query_key, "*");
        assert!(v.consumers[1].query_key.starts_with("<predicate:"));
    }

    #[test]
    fn shared_hook_debt_ast_matches_ts_query_methods_specification() {
        let src = r#"
            import type { CurrencyDto } from '@shared/services/master-data/currency-service';
            import currencyService, { currencyApi } from '@shared/services/master-data/currency-service';
            import { useQuery, useMutation, queryOptions } from '@tanstack/react-query';

            // Không tính lời gọi ngoài React Query (vd event handler thường)
            export async function plainHandler() {
                return currencyService.getById('1');
            }

            export const currencyOpts = (p: unknown) =>
                queryOptions({
                    queryKey: ['currencies', p],
                    queryFn: () => currencyService.getPaged(p),
                });

            export function useLocalCurrency() {
                const q = useQuery({
                    queryKey: ['all-curr'],
                    queryFn: currencyApi.getAll,
                });
                const m = useMutation({
                    mutationFn: (dto: CurrencyDto) => currencyService.create(dto),
                });
                return { q, m };
            }
        "#;
        let methods = extract_shared_service_query_methods(Path::new("use-currency.tsx"), src);
        assert_eq!(
            methods,
            vec![
                "@shared/services/master-data/currency-service:currencyApi.getAll".to_string(),
                "@shared/services/master-data/currency-service:default.create".to_string(),
                "@shared/services/master-data/currency-service:default.getPaged".to_string(),
            ],
            "Rust oxc AST must capture queryFn/mutationFn/queryOptions and ignore plain handlers/type imports"
        );
    }
}

use crate::common::{
    byte_offset_to_line_col, collect_files, resolve_target_root, to_posix_rel, EXIT_INVALID_ARGS,
    EXIT_OK, SCHEMA_VERSION,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression, Expression, ObjectPropertyKind, PropertyKey};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::path::Path;

const PRODUCER_HOOKS: &[&str] = &[
    "useQuery",
    "useInfiniteQuery",
    "useSuspenseQuery",
    "queryOptions",
    "infiniteQueryOptions",
];
const CONSUMER_METHODS: &[&str] = &[
    "invalidateQueries",
    "setQueryData",
    "getQueryData",
    "removeQueries",
    "refetchQueries",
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
    s.split_whitespace().collect::<Vec<_>>().join(" ")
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
    fn extract_query_key(&self, arg: &Argument<'a>) -> Option<String> {
        let raw = match arg {
            Argument::ObjectExpression(obj) => {
                let mut found = None;
                for prop in &obj.properties {
                    if let ObjectPropertyKind::ObjectProperty(p) = prop {
                        let key_name = match &p.key {
                            PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
                            PropertyKey::StaticStringLiteral(s) => s.value.as_str(),
                            _ => None,
                        };
                        if key_name == Some("queryKey") {
                            let sp = p.value.span();
                            found = Some(&self.src[sp.start as usize..sp.end as usize]);
                            break;
                        }
                    }
                }
                found?
            }
            _ => {
                let sp = arg.span();
                &self.src[sp.start as usize..sp.end as usize]
            }
        };
        let norm = normalize_ws(raw);
        if let Some(kf) = self.key_filter {
            if !norm.to_lowercase().contains(kf) {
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
            if (is_prod || is_cons) && !it.arguments.is_empty() {
                if let Some(qkey) = self.extract_query_key(&it.arguments[0]) {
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
    let want_json = args.iter().any(|a| a == "--json");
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

    let mut path_arg = "frontend/shared/hooks".to_string();
    let mut key_filter: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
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
                let err = format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}");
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

    let files = collect_files(&scan_target, &[".ts", ".tsx"], true);
    let key_ref = key_filter.as_deref();

    let per_file: Vec<(Vec<QueryItem>, Vec<QueryItem>)> = files
        .par_iter()
        .filter_map(|file| {
            let text = fs::read_to_string(file).ok()?;
            if !contains_any_query_hint(&text) {
                return None;
            }
            let rel = to_posix_rel(&root, file);
            let alloc = Allocator::default();
            let parsed = Parser::new(&alloc, &text, source_type_for_ts(file)).parse();
            let mut visitor = GraphVisitor {
                src: &text,
                rel: &rel,
                key_filter: key_ref,
                producers: Vec::new(),
                consumers: Vec::new(),
            };
            visitor.visit_program(&parsed.program);
            if visitor.producers.is_empty() && visitor.consumers.is_empty() {
                None
            } else {
                Some((visitor.producers, visitor.consumers))
            }
        })
        .collect();

    let mut producers = Vec::new();
    let mut consumers = Vec::new();
    for (p, c) in per_file {
        producers.extend(p);
        consumers.extend(c);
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
        "skipped": [],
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

use crate::common::{
    byte_offset_to_line_col, collect_files, resolve_target_root, to_posix_rel, EXIT_INVALID_ARGS,
    EXIT_OK, SCHEMA_VERSION,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{Argument, CallExpression, Expression, ObjectPropertyKind};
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
}

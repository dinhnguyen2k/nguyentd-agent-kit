use crate::common::{
    byte_offset_to_line_col, collect_files, resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_OK,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Expression, ImportDeclarationSpecifier, JSXAttributeItem, JSXAttributeName, JSXAttributeValue,
    JSXElementName, JSXExpression, JSXOpeningElement, Program, Statement, VariableDeclarator,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use oxc_syntax::scope::ScopeFlags;
use rayon::prelude::*;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone)]
struct UiFinding {
    rule_id: &'static str,
    severity: &'static str,
    confidence: &'static str,
    file: String,
    line: usize,
    message: String,
    evidence: String,
}

impl UiFinding {
    fn severity_rank(&self) -> u8 {
        match self.severity {
            "broken" => 0,
            "warning" => 1,
            _ => 2,
        }
    }
    fn confidence_rank(&self) -> u8 {
        match self.confidence {
            "confirmed" => 0,
            _ => 1,
        }
    }
    fn to_json(&self) -> Value {
        json!({
            "rule_id": self.rule_id,
            "severity": self.severity,
            "confidence": self.confidence,
            "file": self.file,
            "line": self.line,
            "message": self.message,
            "evidence": self.evidence,
        })
    }
}

struct TagCollector {
    tags: HashSet<String>,
}

impl<'a> Visit<'a> for TagCollector {
    fn visit_jsx_opening_element(&mut self, it: &JSXOpeningElement<'a>) {
        let name = match &it.name {
            JSXElementName::Identifier(id) => Some(id.name.as_str().to_string()),
            JSXElementName::IdentifierReference(id) => Some(id.name.as_str().to_string()),
            JSXElementName::MemberExpression(m) => {
                if let oxc_ast::ast::JSXMemberExpressionObject::IdentifierReference(obj) = &m.object {
                    Some(format!("{}.{}", obj.name.as_str(), m.property.name.as_str()))
                } else {
                    Some(m.property.name.as_str().to_string())
                }
            }
            _ => None,
        };
        if let Some(n) = name {
            self.tags.insert(n);
        }
        walk::walk_jsx_opening_element(self, it);
    }
}

struct JsxPresenceChecker {
    found: bool,
}

impl<'a> Visit<'a> for JsxPresenceChecker {
    fn visit_jsx_element(&mut self, it: &oxc_ast::ast::JSXElement<'a>) {
        self.found = true;
        if !self.found {
            walk::walk_jsx_element(self, it);
        }
    }
    fn visit_jsx_fragment(&mut self, _it: &oxc_ast::ast::JSXFragment<'a>) {
        self.found = true;
    }
}

struct StringLiteralCollector<'a> {
    src: &'a str,
    hits: Vec<(usize, String)>,
}

impl<'a> Visit<'a> for StringLiteralCollector<'a> {
    fn visit_string_literal(&mut self, it: &oxc_ast::ast::StringLiteral<'a>) {
        if let Some(val) = it.value.as_str() {
            self.hits.push((it.span.start as usize, val.to_string()));
        }
    }
    fn visit_template_literal(&mut self, it: &oxc_ast::ast::TemplateLiteral<'a>) {
        if it.expressions.is_empty() && it.quasis.len() == 1 {
            let sp = it.span;
            let raw = self.src[sp.start as usize..sp.end as usize]
                .trim_matches('`')
                .to_string();
            self.hits.push((sp.start as usize, raw));
        } else {
            walk::walk_template_literal(self, it);
        }
    }
}

struct UiAstVisitor<'a> {
    src: &'a str,
    rel: &'a str,
    is_react_pdf: bool,
    is_shared: bool,
    resizable_tables: HashSet<String>,
    fetching_tables: HashSet<String>,
    tags_used: HashSet<String>,
    parent_component_depth: usize,
    fn_name_stack: Vec<String>,
    findings: Vec<UiFinding>,
}

impl<'a> UiAstVisitor<'a> {
    fn add(
        &mut self,
        rule_id: &'static str,
        severity: &'static str,
        confidence: &'static str,
        byte_pos: usize,
        message: String,
        snippet: &str,
    ) {
        let (line, _) = byte_offset_to_line_col(self.src, byte_pos);
        let ev: String = snippet.trim().chars().take(140).collect();
        self.findings.push(UiFinding {
            rule_id,
            severity,
            confidence,
            file: self.rel.to_string(),
            line,
            message,
            evidence: ev,
        });
    }

    fn check_color_literals(&mut self, text: &str, byte_pos: usize) {
        if self.is_react_pdf || self.is_shared {
            return;
        }
        static TW_COLOR_RE: OnceLock<Regex> = OnceLock::new();
        static LIT_COLOR_RE: OnceLock<Regex> = OnceLock::new();
        let tw_re = TW_COLOR_RE.get_or_init(|| {
            Regex::new(r"\b(?:bg|text|border|ring|from|via|to|fill|stroke)-(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)-\d{2,3}(?:/\d{1,3})?\b").unwrap()
        });
        let lit_re = LIT_COLOR_RE.get_or_init(|| {
            Regex::new(r"(?:#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\([^)]+\))").unwrap()
        });

        let tw_hits: Vec<String> = {
            let mut seen = Vec::new();
            for m in tw_re.find_iter(text) {
                let s = m.as_str().to_string();
                if !seen.contains(&s) {
                    seen.push(s);
                }
            }
            seen
        };
        if !tw_hits.is_empty() {
            let sample = tw_hits.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            self.add(
                "palette-hardcoded-color",
                "warning",
                "heuristic",
                byte_pos,
                format!("Chứa màu Tailwind cứng ({sample}); ưu tiên token semantic (--primary, --destructive, --muted-foreground, --border)."),
                text,
            );
            return;
        }

        let lit_hits: Vec<String> = {
            let mut seen = Vec::new();
            for m in lit_re.find_iter(text) {
                let s = m.as_str().to_string();
                if !seen.contains(&s) {
                    seen.push(s);
                }
            }
            seen
        };
        if !lit_hits.is_empty() {
            let sample = lit_hits.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            self.add(
                "palette-hardcoded-color",
                "warning",
                "heuristic",
                byte_pos,
                format!("Chứa mã màu literal ({sample}) ngoài CSS token của app."),
                text,
            );
        }
    }
}

fn is_pascal_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.all(|c| c.is_ascii_alphanumeric())
}

impl<'a> Visit<'a> for UiAstVisitor<'a> {
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        let pushed = if let oxc_ast::ast::BindingPattern::BindingIdentifier(bi) = &it.id {
            if matches!(
                it.init.as_ref(),
                Some(Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_))
            ) {
                self.fn_name_stack.push(bi.name.as_str().to_string());
                true
            } else {
                false
            }
        } else {
            false
        };
        walk::walk_variable_declarator(self, it);
        if pushed {
            self.fn_name_stack.pop();
        }
    }

    fn visit_function(&mut self, it: &oxc_ast::ast::Function<'a>, flags: ScopeFlags) {
        let fn_name = it
            .id
            .as_ref()
            .map(|id| id.name.as_str().to_string())
            .or_else(|| self.fn_name_stack.last().cloned())
            .unwrap_or_default();
        let mut entered_component = false;
        if let Some(body) = &it.body {
            if is_pascal_ident(&fn_name) {
                let mut checker = JsxPresenceChecker { found: false };
                checker.visit_function_body(body);
                if checker.found {
                    if self.parent_component_depth >= 1 && self.tags_used.contains(&fn_name) {
                        self.add(
                            "inline-component-in-render",
                            "broken",
                            "confirmed",
                            it.span.start as usize,
                            format!("Component '{fn_name}' được khai báo bên trong thân component cha và mount như <{fn_name} />; sẽ bị unmount/mất focus mỗi lần re-render."),
                            &fn_name,
                        );
                    }
                    self.parent_component_depth += 1;
                    entered_component = true;
                }
            }
        }
        walk::walk_function(self, it, flags);
        if entered_component {
            self.parent_component_depth -= 1;
        }
    }

    fn visit_arrow_function_expression(&mut self, it: &oxc_ast::ast::ArrowFunctionExpression<'a>) {
        let fn_name = self.fn_name_stack.last().cloned().unwrap_or_default();
        let mut entered_component = false;
        if is_pascal_ident(&fn_name) {
            let mut checker = JsxPresenceChecker { found: false };
            walk::walk_arrow_function_expression(&mut checker, it);
            if checker.found {
                if self.parent_component_depth >= 1 && self.tags_used.contains(&fn_name) {
                    self.add(
                        "inline-component-in-render",
                        "broken",
                        "confirmed",
                        it.span.start as usize,
                        format!("Component '{fn_name}' được khai báo bên trong thân component cha và mount như <{fn_name} />; sẽ bị unmount/mất focus mỗi lần re-render."),
                        &fn_name,
                    );
                }
                self.parent_component_depth += 1;
                entered_component = true;
            }
        }
        walk::walk_arrow_function_expression(self, it);
        if entered_component {
            self.parent_component_depth -= 1;
        }
    }

    fn visit_jsx_opening_element(&mut self, el: &JSXOpeningElement<'a>) {
        static SVG_GEOM_RE: OnceLock<Regex> = OnceLock::new();
        static IS_FETCHING_WORD_RE: OnceLock<Regex> = OnceLock::new();
        static IS_LOADING_WORD_RE: OnceLock<Regex> = OnceLock::new();
        static NEGATE_GUARD_RE: OnceLock<Regex> = OnceLock::new();

        let tag_name = match &el.name {
            JSXElementName::Identifier(id) => id.name.as_str().to_string(),
            JSXElementName::IdentifierReference(id) => id.name.as_str().to_string(),
            JSXElementName::MemberExpression(m) => m.property.name.as_str().to_string(),
            _ => String::new(),
        };

        let svg_re = SVG_GEOM_RE.get_or_init(|| {
            Regex::new(r"(?i)^(?:svg|path|rect|circle|ellipse|line|polygon|polyline|stop|linearGradient|radialGradient)$").unwrap()
        });
        let is_svg_geom = svg_re.is_match(&tag_name);

        if self.resizable_tables.contains(&tag_name) {
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                if attr_id.name.as_str() == "footer" {
                    let present = match &attr.value {
                        None => true,
                        Some(JSXAttributeValue::ExpressionContainer(ec)) => {
                            let txt = self.src[ec.span.start as usize..ec.span.end as usize]
                                .trim_matches(|c| c == '{' || c == '}')
                                .trim();
                            txt != "undefined" && txt != "null" && txt != "false" && !txt.is_empty()
                        }
                        Some(_) => true,
                    };
                    if present {
                        let ev = &self.src[attr.span.start as usize..attr.span.end as usize];
                        self.add(
                            "resizable-table-footer-outside-table",
                            "broken",
                            "confirmed",
                            attr.span.start as usize,
                            "`ResizableWrapTable` prop `footer=` hiện render `<tfoot>` nằm ngoài `</table>` (`resizable-wrap-table.tsx:1554`). Tránh dùng ở mã mới; dùng `CustomTable enableFooter` hoặc summary ngoài bảng.".to_string(),
                            ev,
                        );
                    }
                }
            }
        }

        if self.fetching_tables.contains(&tag_name) {
            let mut has_fetching = false;
            let mut loading_attr = None;
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                match attr_id.name.as_str() {
                    "fetching" => has_fetching = true,
                    "loading" => loading_attr = Some(attr.as_ref()),
                    _ => {}
                }
            }
            if let Some(attr) = loading_attr {
                if !has_fetching {
                    if let Some(JSXAttributeValue::ExpressionContainer(ec)) = &attr.value {
                        if let Some(expr) = ec.expression.as_expression() {
                            if !matches!(expr, Expression::BooleanLiteral(_) | Expression::NullLiteral(_)) {
                                let sp = expr.span();
                                let val_text = self.src[sp.start as usize..sp.end as usize].trim();
                                if val_text != "undefined" && val_text != "null" && val_text != "false" {
                                    let f_re = IS_FETCHING_WORD_RE.get_or_init(|| Regex::new(r"\bisFetching\b").unwrap());
                                    let l_re = IS_LOADING_WORD_RE.get_or_init(|| Regex::new(r"\bisLoading\b").unwrap());
                                    let neg_re = NEGATE_GUARD_RE.get_or_init(|| Regex::new(r"!\s*[A-Za-z0-9_.]+\s*&&").unwrap());
                                    if f_re.is_match(val_text) && !l_re.is_match(val_text) && !neg_re.is_match(val_text) {
                                        let ev = &self.src[attr.span.start as usize..attr.span.end as usize];
                                        self.add(
                                            "table-loading-uses-isfetching",
                                            "warning",
                                            "confirmed",
                                            attr.span.start as usize,
                                            format!("`{tag_name}` truyền `loading={{{val_text}}}` làm xóa trắng dữ liệu thành skeleton khi refetch; tách `loading={{query.isLoading}} fetching={{query.isFetching}}`."),
                                            ev,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !is_svg_geom {
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                let attr_name = attr_id.name.as_str();
                if attr_name != "className" && attr_name != "style" {
                    continue;
                }
                match &attr.value {
                    Some(JSXAttributeValue::StringLiteral(sl)) => {
                        if let Some(s) = sl.value.as_str() {
                            self.check_color_literals(s, sl.span.start as usize);
                        }
                    }
                    Some(JSXAttributeValue::ExpressionContainer(ec)) => {
                        if !matches!(ec.expression, JSXExpression::EmptyExpression(_)) {
                            let mut col = StringLiteralCollector { src: self.src, hits: Vec::new() };
                            col.visit_jsx_attribute_item(item);
                            for (pos, text) in col.hits {
                                self.check_color_literals(&text, pos);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        walk::walk_jsx_opening_element(self, el);
    }
}

fn audit_single_tsx(rel: &str, code: &str) -> (&'static str, Vec<UiFinding>) {
    let alloc = Allocator::default();
    let stype = if rel.to_lowercase().ends_with(".jsx") {
        SourceType::jsx()
    } else {
        SourceType::tsx()
    };
    let parsed = Parser::new(&alloc, code, stype).parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return ("incomplete", Vec::new());
    }
    let program: &Program<'_> = &parsed.program;
    let mut is_react_pdf = false;
    let mut resizable_tables = HashSet::from(["ResizableWrapTable".to_string()]);
    let mut fetching_tables = HashSet::from(["CustomTable".to_string(), "ReportDetailTable".to_string()]);

    for stmt in &program.body {
        if let Statement::ImportDeclaration(imp) = stmt {
            let Some(mod_spec) = imp.source.value.as_str() else { continue };
            if mod_spec.contains("@react-pdf/renderer") {
                is_react_pdf = true;
            }
            if let Some(specs) = &imp.specifiers {
                for sp in specs {
                    if let ImportDeclarationSpecifier::ImportSpecifier(spec) = sp {
                        let oxc_ast::ast::ImportSpecifier { imported: imp_id, local: loc_id, .. } = spec.as_ref();
                        let imported_name = imp_id.name().as_str();
                        let local_name = loc_id.name.as_str().to_string();
                        if mod_spec.contains("resizable-wrap-table") && imported_name == "ResizableWrapTable" {
                            resizable_tables.insert(local_name.clone());
                        }
                        if (mod_spec.contains("custom-table") || mod_spec.contains("report-layout"))
                            && (imported_name == "CustomTable" || imported_name == "ReportDetailTable")
                        {
                            fetching_tables.insert(local_name);
                        }
                    }
                }
            }
        }
    }

    let mut tc = TagCollector { tags: HashSet::new() };
    tc.visit_program(program);

    let mut v = UiAstVisitor {
        src: code,
        rel,
        is_react_pdf,
        is_shared: rel.starts_with("frontend/shared/"),
        resizable_tables,
        fetching_tables,
        tags_used: tc.tags,
        parent_component_depth: 0,
        fn_name_stack: Vec::new(),
        findings: Vec::new(),
    };
    v.visit_program(program);
    ("ok", v.findings)
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast ui-audit - Quét tĩnh AST UI-UX trên .tsx/.jsx bằng oxc_parser + rayon\n\nDùng:\n  cogain-fast ui-audit [--root <dir>] [--max <N>] [--confirmed-only] <path1> [path2...]"
        );
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut max_findings: usize = 25;
    let mut confirmed_only = false;
    let mut raw_paths: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--max" if i + 1 < args.len() => {
                i += 1;
                max_findings = args[i].parse::<usize>().unwrap_or(25).max(1);
            }
            "--confirmed-only" => confirmed_only = true,
            "--path" if i + 1 < args.len() => {
                i += 1;
                raw_paths.push(args[i].clone());
            }
            "--paths" if i + 1 < args.len() => {
                i += 1;
                for p in args[i].split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    raw_paths.push(p.to_string());
                }
            }
            s if !s.starts_with("--") => raw_paths.push(s.to_string()),
            _ => {}
        }
        i += 1;
    }

    if raw_paths.is_empty() {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status": "not_applicable",
                "parser_mode": "none",
                "skipped_rules": [],
                "findings": []
            }))
            .unwrap()
        );
        return EXIT_OK;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("cogain-ui error: {msg}");
            return EXIT_FAIL;
        }
    };

    let mut targets: BTreeSet<PathBuf> = BTreeSet::new();
    let mut non_tsx_statuses: Vec<Value> = Vec::new();
    for raw in &raw_paths {
        let abs = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            root.join(raw)
        };
        if !abs.exists() {
            non_tsx_statuses.push(json!({ "file": to_posix_rel(&root, &abs), "status": "not_applicable" }));
            continue;
        }
        if abs.is_dir() {
            for f in collect_files(&abs, &[".tsx", ".jsx"], true) {
                targets.insert(f);
            }
        } else {
            let lower = abs.to_string_lossy().to_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") {
                targets.insert(abs);
            } else {
                non_tsx_statuses.push(json!({ "file": to_posix_rel(&root, &abs), "status": "not_applicable" }));
            }
        }
    }

    let target_list: Vec<PathBuf> = targets.into_iter().collect();
    let scanned: Vec<(Value, Vec<UiFinding>)> = target_list
        .par_iter()
        .map(|abs| {
            let rel = to_posix_rel(&root, abs);
            match fs::read_to_string(abs) {
                Ok(code) => {
                    let (st, findings) = audit_single_tsx(&rel, &code);
                    (json!({ "file": rel, "status": st }), findings)
                }
                Err(_) => (json!({ "file": rel, "status": "not_applicable" }), Vec::new()),
            }
        })
        .collect();

    let mut file_statuses = non_tsx_statuses;
    let mut all_findings: Vec<UiFinding> = Vec::new();
    for (st, fnds) in scanned {
        file_statuses.push(st);
        all_findings.extend(fnds);
    }

    let has_incomplete = file_statuses
        .iter()
        .any(|s| s.get("status").and_then(|v| v.as_str()) == Some("incomplete"));
    let all_not_applicable = !file_statuses.is_empty()
        && file_statuses
            .iter()
            .all(|s| s.get("status").and_then(|v| v.as_str()) == Some("not_applicable"));

    let mut filtered: Vec<UiFinding> = if confirmed_only {
        all_findings
            .into_iter()
            .filter(|f| f.confidence == "confirmed")
            .collect()
    } else {
        all_findings
    };

    filtered.sort_by(|a, b| {
        a.confidence_rank()
            .cmp(&b.confidence_rank())
            .then_with(|| a.severity_rank().cmp(&b.severity_rank()))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });

    let total_findings = filtered.len();
    let overall_status = if all_not_applicable {
        "not_applicable"
    } else if has_incomplete && total_findings == 0 {
        "incomplete"
    } else {
        "ok"
    };

    let limited: Vec<Value> = filtered.into_iter().take(max_findings).map(|f| f.to_json()).collect();

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "status": overall_status,
            "parser_mode": "rust-oxc-ast",
            "skipped_rules": [],
            "fileStatuses": file_statuses,
            "totalFindings": total_findings,
            "findings": limited
        }))
        .unwrap()
    );
    EXIT_OK
}

struct CssScope {
    selector: String,
    vars: std::collections::HashMap<String, Vec<String>>,
}

fn parse_css_scopes(css_text: &str) -> (Vec<String>, Vec<CssScope>) {
    static CMT_RE: OnceLock<Regex> = OnceLock::new();
    static IMP_RE: OnceLock<Regex> = OnceLock::new();
    static STMT_RE: OnceLock<Regex> = OnceLock::new();
    static VAR_RE: OnceLock<Regex> = OnceLock::new();
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    let without_cmt = CMT_RE.get_or_init(|| Regex::new(r"(?s)/\*.*?\*/").unwrap()).replace_all(css_text, "");
    let mut imports = Vec::new();
    for cap in IMP_RE.get_or_init(|| Regex::new(r#"@import\s+["']([^"']+)["']\s*;"#).unwrap()).captures_iter(&without_cmt) {
        imports.push(cap[1].to_string());
    }
    let cleaned = STMT_RE.get_or_init(|| Regex::new(r"(?i)@(?:import|charset)\s+[^;\n]+;").unwrap()).replace_all(&without_cmt, "").to_string();
    let var_re = VAR_RE.get_or_init(|| Regex::new(r"(--[A-Za-z0-9_-]+)\s*:\s*([^;{}]+);").unwrap());
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());

    let bytes = cleaned.as_bytes();
    let mut scopes = Vec::new();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let Some(rel_open) = cleaned[idx..].find('{') else { break };
        let brace_open = idx + rel_open;
        let raw_hdr = &cleaned[idx..brace_open];
        let hdr_slice = match raw_hdr.rfind(';') {
            Some(p) => &raw_hdr[p + 1..],
            None => raw_hdr,
        };
        let selector = ws_re.replace_all(hdr_slice.trim(), " ").to_string();
        let mut depth = 1i32;
        let mut cur = brace_open + 1;
        while cur < bytes.len() && depth > 0 {
            if bytes[cur] == b'{' {
                depth += 1;
            } else if bytes[cur] == b'}' {
                depth -= 1;
            }
            cur += 1;
        }
        let body = &cleaned[brace_open + 1..cur.saturating_sub(1)];
        let mut vars: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        for vm in var_re.captures_iter(body) {
            let k = vm[1].trim().to_string();
            let v = ws_re.replace_all(vm[2].trim(), " ").to_string();
            vars.entry(k).or_default().push(v);
        }
        if !vars.is_empty() && (selector.starts_with(":root") || selector.starts_with(".dark") || selector.starts_with("@theme")) {
            scopes.push(CssScope { selector, vars });
        }
        idx = cur;
    }
    (imports, scopes)
}

fn resolve_css_var(
    token: &str,
    scope_vars: &std::collections::HashMap<String, Vec<String>>,
    fallback_map: &std::collections::HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) -> Option<String> {
    if !visited.insert(token.to_string()) {
        return None;
    }
    let list = scope_vars.get(token).or_else(|| fallback_map.get(token))?;
    let raw = list.last()?;
    static VAR_REF_RE: OnceLock<Regex> = OnceLock::new();
    let re = VAR_REF_RE.get_or_init(|| Regex::new(r"^var\(\s*(--[A-Za-z0-9_-]+)(?:\s*,\s*([^)]+))?\s*\)$").unwrap());
    if let Some(cap) = re.captures(raw) {
        if let Some(inner) = resolve_css_var(&cap[1], scope_vars, fallback_map, visited) {
            return Some(inner);
        }
        if let Some(fb) = cap.get(2) {
            return Some(fb.as_str().trim().to_string());
        }
        return Some(raw.clone());
    }
    Some(raw.clone())
}

fn inspect_app_palette(app_filter: Option<&str>, root: &Path) -> Value {
    let fe_dir = root.join("frontend");
    let mut apps: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&fe_dir) {
        for e in entries.flatten() {
            if !e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if name == "shared" || name.starts_with('.') {
                continue;
            }
            let css = e.path().join("src/index.css");
            if css.exists() {
                apps.push((name, css));
            }
        }
    }
    apps.sort_by(|a, b| a.0.cmp(&b.0));
    if apps.is_empty() {
        return json!({
            "status": "not_applicable",
            "reason": "Không tìm thấy frontend/*/src/index.css trong workspace hiện tại (standalone kit hoặc ngoài repo FE).",
            "apps": []
        });
    }
    let avail: Vec<String> = apps.iter().map(|a| a.0.clone()).collect();
    let targets: Vec<(String, PathBuf)> = match app_filter {
        Some(a) => apps.into_iter().filter(|x| x.0 == a).collect(),
        None => apps,
    };
    if let Some(a) = app_filter {
        if targets.is_empty() {
            return json!({
                "status": "confirmed",
                "error": format!("Không tìm thấy app '{a}'. Các app hiện có: {}.", avail.join(", ")),
                "availableApps": avail
            });
        }
    }

    static DARK_PRIMARY_RE: OnceLock<Regex> = OnceLock::new();
    let dp_re = DARK_PRIMARY_RE.get_or_init(|| Regex::new(r"^oklch\(0\.9\d+\s+0\s+0\)").unwrap());

    let mut results = Vec::new();
    for (app_name, css_path) in targets {
        let css_text = fs::read_to_string(&css_path).unwrap_or_default();
        let (imports, scopes) = parse_css_scopes(&css_text);
        let mut imp_light: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        let mut imp_dark: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        let mut imp_files = Vec::new();
        let css_dir = css_path.parent().unwrap_or(root);
        for imp in imports {
            if !imp.starts_with('.') {
                continue;
            }
            let imp_path = crate::common::lexically_normalize(&css_dir.join(&imp));
            if imp_path.exists() {
                imp_files.push(to_posix_rel(root, &imp_path));
                let imp_txt = fs::read_to_string(&imp_path).unwrap_or_default();
                let (_, imp_scopes) = parse_css_scopes(&imp_txt);
                for sc in imp_scopes {
                    let target_map = if sc.selector.starts_with(".dark") { &mut imp_dark } else { &mut imp_light };
                    for (k, v) in sc.vars {
                        target_map.insert(k, v);
                    }
                }
            }
        }

        let root_sc = scopes.iter().find(|s| s.selector.starts_with(":root"));
        let dark_sc = scopes.iter().find(|s| s.selector.starts_with(".dark"));
        let theme_sc = scopes.iter().find(|s| s.selector.starts_with("@theme"));
        let empty_map = std::collections::HashMap::new();
        let root_vars = root_sc.map(|s| &s.vars).unwrap_or(&empty_map);
        let dark_vars = dark_sc.map(|s| &s.vars).unwrap_or(&empty_map);

        let mut anomalies = Vec::new();
        for (sc_name, sc_opt) in [(":root", root_sc), (".dark", dark_sc)] {
            if let Some(sc) = sc_opt {
                for (k, list) in &sc.vars {
                    if list.len() > 1 {
                        anomalies.push(json!({
                            "severity": "warning",
                            "kind": "duplicate_declaration_in_scope",
                            "token": k,
                            "scope": sc_name,
                            "message": format!("{k} khai báo {} lần trong cùng scope {sc_name}: {}", list.len(), list.join(" -> "))
                        }));
                    }
                }
            }
        }

        let raw_root_primary = root_vars.get("--primary").and_then(|l| l.last()).cloned();
        let raw_dark_primary = dark_vars.get("--primary").and_then(|l| l.last()).cloned();
        if let (Some(rp), Some(dp)) = (&raw_root_primary, &raw_dark_primary) {
            if rp.contains("--figma-") && !dp.contains("--figma-") && dp_re.is_match(dp) {
                anomalies.push(json!({
                    "severity": "warning",
                    "kind": "dark_mode_primary_drift",
                    "token": "--primary",
                    "scope": ".dark",
                    "file": to_posix_rel(root, &css_path),
                    "message": format!(".dark dùng --primary trung tính mặc định ({dp}) trong khi :root dùng brand token ({rp}).")
                }));
            }
        }

        let mut merged_dark = imp_light.clone();
        for (k, v) in imp_dark {
            merged_dark.insert(k, v);
        }
        let mut key_tokens = serde_json::Map::new();
        for tok in ["--primary", "--primary-hover", "--primary-foreground", "--destructive", "--background", "--foreground", "--border", "--muted-foreground"] {
            let light = resolve_css_var(tok, root_vars, &imp_light, &mut HashSet::new());
            let dark = resolve_css_var(tok, dark_vars, &merged_dark, &mut HashSet::new());
            let rl = root_vars.get(tok).and_then(|l| l.last()).cloned();
            let rd = dark_vars.get(tok).and_then(|l| l.last()).cloned();
            key_tokens.insert(tok.to_string(), json!({ "light": light, "dark": dark, "rawLight": rl, "rawDark": rd }));
        }

        results.push(json!({
            "app": app_name,
            "file": to_posix_rel(root, &css_path),
            "importedThemeFiles": imp_files,
            "themeMappingTokens": theme_sc.map(|s| s.vars.len()).unwrap_or(0),
            "tokens": Value::Object(key_tokens),
            "anomalies": anomalies,
            "policyReminder": "Khóa token semantic (--primary, --background, --foreground, --destructive, --border, --muted-foreground) theo app đích; cấm mã hex hoặc bg-/text- Tailwind thô trong TSX."
        }));
    }

    json!({ "status": "confirmed", "apps": results })
}

fn catalog_ui_primitives(category: &str, root: &Path) -> Value {
    let shared_dir = root.join("frontend/shared");
    if !shared_dir.exists() {
        return json!({
            "status": "not_applicable",
            "reason": "Không tìm thấy frontend/shared trong workspace hiện tại.",
            "primitives": []
        });
    }
    let defs = [
        ("CustomTable", "table", "frontend/shared/components/custom-table.tsx", "@shared/components/custom-table",
         vec!["columns", "data", "loading", "fetching", "rowActions", "toolbarProps", "enableFooter", "totalCount", "onPaginationChange"],
         vec!["Dùng `loading={query.isLoading} fetching={query.isFetching}` để không xóa trắng dữ liệu bảng thành skeleton khi refetch (`custom-table.tsx:1697,1703`).", "Đặt prop `footer` trên ColumnDef kèm `enableFooter={true}` cho bảng tổng hợp."]),
        ("ResizableWrapTable", "table", "frontend/shared/components/resizable-wrap-table.tsx", "@shared/components/resizable-wrap-table",
         vec!["columns", "data", "rowActions", "editRowActions", "toolbarProps", "enableFooter"],
         vec!["KNOWN DEFECT (`resizable-wrap-table.tsx:1547-1558`): prop `footer=` hiện render `<TableFooter>` (`<tfoot>`) NGOÀI `</Table>`. Tránh thêm mới `footer=` ở màn mới; ưu tiên `CustomTable` `enableFooter` hoặc thanh tóm tắt riêng ngoài bảng.", "Mỗi nút `ActionItem` dùng `element` tùy biến bắt buộc khai báo `width` hữu hạn dương (`action-stack.tsx:73-78`)."]),
        ("ActionStack & RowActions", "actions", "frontend/shared/components/custom/action-stack.tsx", "@shared/components/custom/action-stack",
         vec!["actions", "mode='row'", "maxVisible", "columnWidth"],
         vec!["Công thức rộng cột thao tác: `16 + sum(action.width ?? 32) + (overflow ? 32 : 0) + max(0, count - 1) * 4`, tối thiểu 72px; tự co slot còn 2 (<768px) và 1 (<480px) (`table-row-actions.tsx:9-21`).", "KNOWN LEGACY CAVEAT (`action-stack.tsx:244-259`): nút icon mặc định còn class Tailwind thô (`text-blue-600`, `text-amber-600`) — không sao chép mẫu màu thô này ở code mới."]),
        ("TableToolbar", "table", "frontend/shared/components/custom/table-toolbar.tsx", "@shared/components/custom/table-toolbar",
         vec!["search", "filters", "subRow", "subRowActions", "summaryRow", "resourceCode", "extraRight"],
         vec!["Khi dùng `subRow` (tabs), bắt buộc bọc `<TableToolbar>` bên trong Radix `<Tabs>` (`table-toolbar.tsx:71`).", "Không gộp filter với nút mở hộp thoại tạo mới; dùng nút hành động chính tách biệt."]),
        ("WorkItemDetailLayout", "layout", "frontend/shared/components/work-item-detail-layout.tsx", "@shared/components/work-item-detail-layout",
         vec!["workItemId", "title", "status", "actions", "tabs", "stepTimeline", "sidebarExtra", "hideApprovalTree", "fillHeight"],
         vec!["Mặc định chia ngang 80% / 20% với thanh kéo `16px` (`DEFAULT_LEFT_PERCENT=80`, `RESIZER_HIT_WIDTH=16`) khi `!hideApprovalTree || sidebarExtra`; tắt cả hai thì cột chính lấy `100%`.", "`tabs` của component này render `<Button>`, không render `role='tablist'` (`work-item-detail-layout.tsx:241-268`)."]),
        ("MasterDetailLayout", "layout", "frontend/shared/components/master-detail-layout.tsx", "@shared/components/master-detail-layout",
         vec!["header", "main", "detail", "detailSelectionKey", "initialMainRatio", "minPanelHeight"],
         vec!["Chia **chiều dọc** (`DIVIDER_HEIGHT=28`, `minPanelHeight=140`), nên chiều ngang bảng `main` vẫn giữ nguyên 100% vùng nội dung.", "Hỗ trợ `MasterDetailBulkSelectionContext` tự ẩn pane chi tiết khi chọn nhiều dòng."]),
        ("ReportLayout & ReportPanel", "layout", "frontend/shared/components/report-layout.tsx", "@shared/components/report-layout",
         vec!["activeTab", "onTabChange", "toolbarProps", "contentLoading", "ReportPanel", "ReportSummaryTable", "ReportDetailTable"],
         vec!["`ReportPanel` có `min-h-[280px]`; `ReportSummaryTable` tắt phân trang/sắp xếp là chủ đích.", "KNOWN LEGACY CAVEAT (`report-layout.tsx:225-237`): `ReportMetricCard` hiện có bảng tone màu Tailwind cứng (`emerald`/`blue`/`amber`)."]),
        ("CustomSelect", "form", "frontend/shared/components/custom/custom-select.tsx", "@shared/components/custom/custom-select",
         vec!["options", "value", "onChangeValue", "clearable", "placeholder", "loading"],
         vec!["Dùng **`onChangeValue`** (KHÔNG phải `onValueChange` như Radix/LazyCombobox), `clearable=true` mặc định và dùng `ALL_SENTINEL='__ALL__'` (`custom-select.tsx:18,32,44`)."]),
        ("LazyCombobox", "form", "frontend/shared/components/lazy-combobox.tsx", "@shared/components/lazy-combobox",
         vec!["entityCode | optionsQuery", "value", "onValueChange", "onSelectOption", "selectedOption", "valueField", "extraFilters"],
         vec!["File đặt tại `frontend/shared/components/lazy-combobox.tsx` (KHÔNG nằm trong `custom/`).", "Khi edit bản ghi có sẵn giá trị, bắt buộc truyền `selectedOption` (`{ value, label, code }`) để hiển thị nhãn ngay và không gọi dư API."]),
        ("QueryStateGate", "state", "frontend/shared/components/query-state-gate.tsx", "@shared/components/query-state-gate",
         vec!["query", "selected", "children", "emptyMessage"],
         vec!["Đặt tại `frontend/shared/components/query-state-gate.tsx`; kiểm `selected`/dữ liệu trước `isLoading` để không treo skeleton khi đã có cache."]),
        ("Button, NumericInput, Dialog, Sheet, DeleteConfirm", "form", "frontend/shared/ui/button.tsx", "@shared/ui/button",
         vec!["Button (đã có whitespace-nowrap)", "NumericInput", "Dialog", "Sheet", "PopConfirm", "DeleteConfirm"],
         vec!["`Button` chuẩn đã bao gồm `whitespace-nowrap` (`ui/button.tsx:9`), không cần tự lặp ở callsite.", "Luôn dùng `NumericInput` thay `<input type='number'>`, dùng `CustomSelect`/`LazyCombobox` thay `<select>`."]),
    ];

    let mut primitives = Vec::new();
    for (name, cat, rel_path, imp_path, key_props, pitfalls) in defs {
        if category != "all" && cat != category {
            continue;
        }
        primitives.push(json!({
            "name": name,
            "category": cat,
            "path": rel_path,
            "importPath": imp_path,
            "keyProps": key_props,
            "pitfalls": pitfalls,
            "existsOnDisk": root.join(rel_path).exists()
        }));
    }
    json!({ "status": "confirmed", "rootSharedExists": true, "primitives": primitives })
}

fn calculate_viewport_budget(input: &Value, root: &Path) -> Value {
    let mut parent_collapsed = 66f64;
    let mut parent_expanded = 262f64;
    let mut child_sidebar_px = 256f64;
    let mut wi_left_pct = 80f64;
    let mut wi_resizer = 16f64;
    let mut min_action_w = 72f64;
    let mut source_backed = false;

    let sb_path = root.join("frontend/shared/components/layout/parent-sidebar-constants.ts");
    let wi_path = root.join("frontend/shared/components/work-item-detail-layout.tsx");
    let ra_path = root.join("frontend/shared/components/custom/table-row-actions.tsx");
    if sb_path.exists() && wi_path.exists() && ra_path.exists() {
        if let (Ok(sb), Ok(wi), Ok(ra)) = (fs::read_to_string(&sb_path), fs::read_to_string(&wi_path), fs::read_to_string(&ra_path)) {
            let cap_num = |txt: &str, pat: &str| -> Option<f64> {
                Regex::new(pat).ok()?.captures(txt)?.get(1)?.as_str().parse().ok()
            };
            if let Some(v) = cap_num(&sb, r"PARENT_SIDEBAR_WIDTH_COLLAPSED\s*=\s*(\d+)") { parent_collapsed = v; }
            if let Some(v) = cap_num(&sb, r"PARENT_SIDEBAR_WIDTH_EXPANDED\s*=\s*(\d+)") { parent_expanded = v; }
            if let Some(v) = cap_num(&sb, r#"CHILD_SIDEBAR_WIDTH\s*=\s*['"](\d+)rem['"]"#) { child_sidebar_px = v * 16.0; }
            if let Some(v) = cap_num(&wi, r"DEFAULT_LEFT_PERCENT\s*=\s*(\d+)") { wi_left_pct = v; }
            if let Some(v) = cap_num(&wi, r"RESIZER_HIT_WIDTH\s*=\s*(\d+)") { wi_resizer = v; }
            if let Some(v) = cap_num(&ra, r"MIN_ROW_ACTION_COLUMN_WIDTH\s*=\s*(\d+)") { min_action_w = v; }
            source_backed = true;
        }
    }

    let layout = input.get("layout").and_then(|v| v.as_str()).unwrap_or("list");
    let viewport_width = input.get("viewportWidth").and_then(|v| v.as_f64()).unwrap_or(1440.0);
    let viewport_height = input.get("viewportHeight").and_then(|v| v.as_f64()).unwrap_or(900.0);
    let zoom_explicit = input.get("zoomPercent").and_then(|v| v.as_f64()).is_some();
    let zoom_percent = input
        .get("zoomPercent")
        .and_then(|v| v.as_f64())
        .unwrap_or(if viewport_width < 1366.0 || viewport_height < 768.0 { 70.0 } else { 100.0 });

    if !viewport_width.is_finite() || viewport_width <= 0.0 || !zoom_percent.is_finite() || zoom_percent <= 0.0 {
        return json!({ "status": "confirmed", "verdict": "unknown", "reason": "viewportWidth và zoomPercent phải là số dương hữu hạn." });
    }

    let parent_expanded_flag = input.get("parentSidebarExpanded").and_then(|v| v.as_bool()).unwrap_or(false);
    let child_open = input.get("childSidebarOpen").and_then(|v| v.as_bool()).unwrap_or(true);
    let pad_x = input.get("contentPaddingX").and_then(|v| v.as_f64()).unwrap_or(40.0);
    let logical_w = (viewport_width / (zoom_percent / 100.0)).round();
    let logical_h = if viewport_height.is_finite() {
        Some((viewport_height / (zoom_percent / 100.0)).round())
    } else {
        None
    };

    let parent_w = if parent_expanded_flag { parent_expanded } else { parent_collapsed };
    let child_w = if child_open { child_sidebar_px } else { 0.0 };
    let page_content_w = match layout {
        "dialog" => input.get("dialogMaxWidth").and_then(|v| v.as_f64()).unwrap_or(512.0),
        "sheet" => (logical_w * input.get("sheetWidthRatio").and_then(|v| v.as_f64()).unwrap_or(0.75)).round(),
        _ => (logical_w - parent_w - child_w - pad_x).max(0.0),
    };

    let mut main_w = page_content_w;
    if layout == "detail-with-timeline" {
        let has_side = input.get("hasApprovalTree").and_then(|v| v.as_bool()).unwrap_or(true)
            || input.get("hasSidebarExtra").and_then(|v| v.as_bool()).unwrap_or(false);
        let ratio = input.get("leftRatio").and_then(|v| v.as_f64()).unwrap_or(wi_left_pct / 100.0).clamp(0.2, 0.9);
        if has_side {
            main_w = ((page_content_w - wi_resizer) * ratio).round();
        }
    }

    let mut action_col_w = 0f64;
    let mut invalid_reason: Option<String> = None;
    let raw_actions: Vec<&Value> = input
        .get("rowActions")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter(|a| !a.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false)).collect())
        .unwrap_or_default();

    if !raw_actions.is_empty() {
        let default_cap = if main_w < 480.0 { 1 } else if main_w < 768.0 { 2 } else { 3 };
        let cap = input
            .get("maxVisibleRowActions")
            .and_then(|v| v.as_f64())
            .map(|n| (n.floor() as usize).max(1))
            .unwrap_or(default_cap);
        let mut custom_count = 0usize;
        for a in &raw_actions {
            if a.get("hasCustomElement").and_then(|v| v.as_bool()).unwrap_or(false) {
                let w = a.get("width").and_then(|v| v.as_f64());
                if w.map(|n| !n.is_finite() || n <= 0.0).unwrap_or(true) {
                    let key = a.get("key").and_then(|v| v.as_str()).unwrap_or("unknown");
                    invalid_reason = Some(format!("Row action '{key}' có custom element nhưng thiếu width dương hữu hạn (ActionStack sẽ throw Error)."));
                    break;
                }
                custom_count += 1;
            }
        }
        if invalid_reason.is_none() {
            let overflow = raw_actions.len() > cap && custom_count < raw_actions.len();
            let max_std = if overflow { cap.saturating_sub(custom_count + 1) } else { raw_actions.len() };
            let mut std_cnt = 0usize;
            let mut sum_w = 0f64;
            let mut p_len = 0usize;
            for a in &raw_actions {
                if a.get("hasCustomElement").and_then(|v| v.as_bool()).unwrap_or(false) {
                    sum_w += a.get("width").and_then(|v| v.as_f64()).unwrap_or(32.0);
                    p_len += 1;
                } else if std_cnt < max_std {
                    sum_w += a.get("width").and_then(|v| v.as_f64()).unwrap_or(32.0);
                    std_cnt += 1;
                    p_len += 1;
                }
            }
            let count = p_len + usize::from(overflow);
            let computed = 16.0 + sum_w + (if overflow { 32.0 } else { 0.0 }) + ((count.saturating_sub(1)) as f64) * 4.0;
            let ov = input.get("actionColumnWidthOverride").and_then(|v| v.as_f64()).unwrap_or(0.0);
            action_col_w = min_action_w.max(ov).max(computed);
        }
    }

    let cols: Vec<&Value> = input
        .get("columns")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter(|c| !c.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false)).collect())
        .unwrap_or_default();
    let data_cols_w: f64 = cols
        .iter()
        .map(|c| c.get("minWidth").or_else(|| c.get("width")).and_then(|v| v.as_f64()).unwrap_or(120.0))
        .sum();
    let utility_w = (if input.get("hasSelection").and_then(|v| v.as_bool()).unwrap_or(false) { 40.0 } else { 0.0 })
        + (if input.get("hasExpander").and_then(|v| v.as_bool()).unwrap_or(false) { 36.0 } else { 0.0 });
    let total_req_w = utility_w + data_cols_w + action_col_w;

    let allow_scroll = input.get("allowHorizontalTableScroll").and_then(|v| v.as_bool()).unwrap_or(true);
    let verdict = if invalid_reason.is_some() {
        "invalid_action_config"
    } else if cols.is_empty() && raw_actions.is_empty() {
        if main_w > 0.0 { "fits" } else { "clips" }
    } else if total_req_w <= main_w {
        "fits"
    } else if allow_scroll {
        "requires_table_scroll"
    } else {
        "clips"
    };

    let height_estimate = if layout == "master-detail" {
        if let Some(mh) = input.get("measuredContainerHeight").and_then(|v| v.as_f64()) {
            json!({
                "measuredContainerHeight": mh,
                "mainRatio": input.get("mainHeightRatio").and_then(|v| v.as_f64()).unwrap_or(0.7),
                "note": "Ước lượng theo measuredContainerHeight truyền vào."
            })
        } else {
            json!("unknown (thiếu measuredContainerHeight thực tế)")
        }
    } else {
        json!("chỉ ước lượng chiều ngang; chiều cao phụ thuộc DOM trình duyệt")
    };

    let zoom_note = if zoom_explicit {
        format!("Dùng zoomPercent={zoom_percent}% do caller truyền.")
    } else {
        format!("Suy diễn zoomPercent={zoom_percent}% theo quy tắc use-zoom.tsx (<1366px hoặc <768px -> 70%, ngược lại 100%).")
    };

    let mut obj = json!({
        "status": "confirmed",
        "estimate_only": true,
        "verdict": verdict,
        "metrics": {
            "viewportWidth": viewport_width,
            "viewportHeight": viewport_height,
            "zoomPercent": zoom_percent,
            "logicalWidth": logical_w,
            "logicalHeight": logical_h,
            "pageContentWidth": page_content_w,
            "mainWidth": main_w,
            "utilityWidth": utility_w,
            "actionColumnWidth": action_col_w,
            "dataColumnsWidth": data_cols_w,
            "totalRequiredWidth": total_req_w,
            "remainingPx": main_w - total_req_w,
            "heightEstimate": height_estimate
        },
        "assumptions": [
            if source_backed {
                "Hằng số layout đọc trực tiếp từ parent-sidebar-constants.ts, work-item-detail-layout.tsx, table-row-actions.tsx."
            } else {
                "Dùng hằng số mặc định Cogain do không có frontend/shared trong thư mục làm việc."
            },
            zoom_note,
            "Kết quả là ước lượng tĩnh chiều ngang theo giả định 1rem=16px, chưa trừ thanh cuộn dọc nếu có; KHÔNG thay thế auditUiSurface trên trình duyệt."
        ]
    });
    if let Some(r) = invalid_reason {
        obj["reason"] = Value::String(r);
    }
    obj
}

fn validate_ux_blueprint(bp_opt: Option<&Value>, root: &Path) -> Value {
    let Some(bp) = bp_opt.filter(|v| v.is_object()) else {
        return json!({
            "status": "confirmed",
            "pre_code_blueprint": true,
            "schema_valid": false,
            "errors": ["blueprint phải là JSON object."]
        });
    };

    let mut errors = Vec::new();
    for field in ["user_goal", "screen_archetype", "app", "layout", "primary_actions"] {
        let missing = match bp.get(field) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            Some(Value::Bool(b)) => !*b,
            _ => false,
        };
        if missing {
            errors.push(format!("Thiếu trường bắt buộc '{field}'."));
        }
    }
    let states = bp.get("states");
    let missing_states: Vec<&str> = ["loading", "empty", "error"]
        .into_iter()
        .filter(|s| states.and_then(|st| st.get(*s)).and_then(|v| v.as_str()).map(|x| x.is_empty()).unwrap_or(true))
        .collect();
    if !missing_states.is_empty() {
        errors.push(format!("Thiếu mô tả xử lý trạng thái: {}.", missing_states.join(", ")));
    }

    let app_name = bp.get("app").and_then(|v| v.as_str());
    let palette = app_name.map(|a| inspect_app_palette(Some(a), root));
    if let Some(err) = palette.as_ref().and_then(|p| p.get("error")).and_then(|v| v.as_str()) {
        errors.push(err.to_string());
    }

    let mut budget_in = bp.get("viewport_budget_input").and_then(|v| v.as_object()).cloned().unwrap_or_default();
    if !budget_in.contains_key("layout") {
        if let Some(l) = bp.get("layout") {
            budget_in.insert("layout".to_string(), l.clone());
        }
    }
    let budget = calculate_viewport_budget(&Value::Object(budget_in), root);
    let verdict = budget.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
    if verdict == "invalid_action_config" || verdict == "clips" {
        let rem = budget["metrics"]["remainingPx"].as_f64().unwrap_or(0.0).abs();
        let reason = budget.get("reason").and_then(|v| v.as_str()).map(|s| s.to_string()).unwrap_or_else(|| format!("thiếu {rem}px"));
        errors.push(format!("Viewport budget không đạt ({verdict}): {reason}"));
    }

    let status = if palette.as_ref().and_then(|p| p.get("status")).and_then(|v| v.as_str()) == Some("not_applicable")
        && !root.join("frontend").exists()
    {
        "not_applicable"
    } else {
        "confirmed"
    };
    let anomalies = palette
        .as_ref()
        .and_then(|p| p.get("apps"))
        .and_then(|a| a.as_array())
        .and_then(|a| a.first())
        .and_then(|a| a.get("anomalies"))
        .cloned()
        .unwrap_or_else(|| json!([]));

    json!({
        "status": status,
        "pre_code_blueprint": true,
        "note": "Đây là cổng thiết kế tĩnh trước khi code, KHÔNG phải UI_GATE: PASS trên DOM/trình duyệt.",
        "schema_valid": errors.is_empty(),
        "errors": errors,
        "palette_anomalies": anomalies,
        "budget": budget
    })
}

pub fn run_ui(args: &[String]) -> i32 {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("");
    if sub.is_empty() || sub == "--help" || sub == "-h" {
        println!("Usage: cogain-ui <palette|primitives|budget|audit|blueprint> [flags|paths...]");
        return if sub.is_empty() { EXIT_FAIL } else { EXIT_OK };
    }
    if sub == "audit" {
        return run(&args[1..]);
    }

    let mut root_arg: Option<String> = None;
    let mut app_arg: Option<String> = None;
    let mut cat_arg: Option<String> = None;
    let mut json_str: Option<String> = None;
    let mut file_arg: Option<String> = None;
    let mut layout_arg: Option<String> = None;
    let mut width_arg: Option<f64> = None;
    let mut height_arg: Option<f64> = None;
    let mut zoom_arg: Option<f64> = None;
    let mut parent_exp = false;
    let mut child_closed = false;
    let mut no_timeline = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => { i += 1; root_arg = Some(args[i].clone()); }
            "--app" if i + 1 < args.len() => { i += 1; app_arg = Some(args[i].clone()); }
            "--category" if i + 1 < args.len() => { i += 1; cat_arg = Some(args[i].clone()); }
            "--json" if i + 1 < args.len() && !args[i + 1].starts_with("--") => { i += 1; json_str = Some(args[i].clone()); }
            "--file" if i + 1 < args.len() => { i += 1; file_arg = Some(args[i].clone()); }
            "--layout" if i + 1 < args.len() => { i += 1; layout_arg = Some(args[i].clone()); }
            "--width" if i + 1 < args.len() => { i += 1; width_arg = args[i].parse().ok(); }
            "--height" if i + 1 < args.len() => { i += 1; height_arg = args[i].parse().ok(); }
            "--zoom" if i + 1 < args.len() => { i += 1; zoom_arg = args[i].parse().ok(); }
            "--parent-expanded" => parent_exp = true,
            "--child-closed" => child_closed = true,
            "--no-timeline" => no_timeline = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("cogain-ui error: {msg}");
            return EXIT_FAIL;
        }
    };

    let out = match sub {
        "palette" => inspect_app_palette(app_arg.as_deref(), &root),
        "primitives" => catalog_ui_primitives(cat_arg.as_deref().unwrap_or("all"), &root),
        "budget" => {
            let payload: Value = if let Some(js) = json_str {
                match serde_json::from_str(&js) {
                    Ok(v) => v,
                    Err(e) => { eprintln!("cogain-ui error: {e}"); return EXIT_FAIL; }
                }
            } else if let Some(fp) = file_arg {
                match fs::read_to_string(&fp).and_then(|s| Ok(serde_json::from_str(&s))) {
                    Ok(Ok(v)) => v,
                    _ => { eprintln!("cogain-ui error: invalid --file {fp}"); return EXIT_FAIL; }
                }
            } else {
                let mut m = serde_json::Map::new();
                m.insert("layout".to_string(), json!(layout_arg.unwrap_or_else(|| "list".to_string())));
                m.insert("viewportWidth".to_string(), json!(width_arg.unwrap_or(1440.0)));
                m.insert("viewportHeight".to_string(), json!(height_arg.unwrap_or(900.0)));
                if let Some(z) = zoom_arg { m.insert("zoomPercent".to_string(), json!(z)); }
                m.insert("parentSidebarExpanded".to_string(), json!(parent_exp));
                m.insert("childSidebarOpen".to_string(), json!(!child_closed));
                m.insert("hasApprovalTree".to_string(), json!(!no_timeline));
                Value::Object(m)
            };
            calculate_viewport_budget(&payload, &root)
        }
        "blueprint" => {
            let bp: Option<Value> = if let Some(js) = json_str {
                match serde_json::from_str(&js) {
                    Ok(v) => Some(v),
                    Err(e) => { eprintln!("cogain-ui error: {e}"); return EXIT_FAIL; }
                }
            } else if let Some(fp) = file_arg {
                match fs::read_to_string(&fp).and_then(|s| Ok(serde_json::from_str(&s))) {
                    Ok(Ok(v)) => Some(v),
                    _ => { eprintln!("cogain-ui error: invalid --file {fp}"); return EXIT_FAIL; }
                }
            } else {
                None
            };
            validate_ux_blueprint(bp.as_ref(), &root)
        }
        _ => {
            println!("Usage: cogain-ui <palette|primitives|budget|audit|blueprint> [flags|paths...]");
            return EXIT_FAIL;
        }
    };

    println!("{}", serde_json::to_string_pretty(&out).unwrap());
    EXIT_OK
}

pub fn inspect_app_palette_pub(app_filter: Option<&str>, root: &Path) -> Value {
    inspect_app_palette(app_filter, root)
}

pub fn catalog_ui_primitives_pub(category: &str, root: &Path) -> Value {
    catalog_ui_primitives(category, root)
}

pub fn calculate_viewport_budget_pub(input: &Value, root: &Path) -> Value {
    calculate_viewport_budget(input, root)
}

pub fn validate_ux_blueprint_pub(bp_opt: Option<&Value>, root: &Path) -> Value {
    validate_ux_blueprint(bp_opt, root)
}

pub fn audit_tsx_ux_with_options(
    root: &Path,
    raw_paths: &[String],
    changed_lines_by_file: Option<&HashMap<String, HashSet<usize>>>,
    confirmed_only: bool,
    max_findings: usize,
) -> Value {
    if raw_paths.is_empty() {
        return json!({
            "status": "not_applicable",
            "parser_mode": "none",
            "skipped_rules": [],
            "fileStatuses": [],
            "totalFindings": 0,
            "findings": []
        });
    }
    let mut targets: BTreeSet<PathBuf> = BTreeSet::new();
    let mut non_tsx_statuses: Vec<Value> = Vec::new();
    for raw in raw_paths {
        let abs = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            root.join(raw)
        };
        if !abs.exists() {
            non_tsx_statuses
                .push(json!({ "file": to_posix_rel(root, &abs), "status": "not_applicable" }));
            continue;
        }
        if abs.is_dir() {
            for f in collect_files(&abs, &[".tsx", ".jsx"], true) {
                targets.insert(f);
            }
        } else {
            let lower = abs.to_string_lossy().to_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") {
                targets.insert(abs);
            } else {
                non_tsx_statuses
                    .push(json!({ "file": to_posix_rel(root, &abs), "status": "not_applicable" }));
            }
        }
    }

    let target_list: Vec<PathBuf> = targets.into_iter().collect();
    let scanned: Vec<(Value, Vec<UiFinding>)> = target_list
        .par_iter()
        .map(|abs| {
            let rel = to_posix_rel(root, abs);
            let abs_s = abs.to_string_lossy().to_string();
            match fs::read_to_string(abs) {
                Ok(code) => {
                    let (st, mut findings) = audit_single_tsx(&rel, &code);
                    if let Some(cl_map) = changed_lines_by_file {
                        let line_set = cl_map.get(&abs_s).or_else(|| cl_map.get(&rel));
                        if let Some(lines) = line_set {
                            if !lines.is_empty() {
                                findings.retain(|f| lines.contains(&f.line));
                            }
                        }
                    }
                    (json!({ "file": rel, "status": st }), findings)
                }
                Err(_) => (
                    json!({ "file": rel, "status": "not_applicable" }),
                    Vec::new(),
                ),
            }
        })
        .collect();

    let mut file_statuses = non_tsx_statuses;
    let mut all_findings: Vec<UiFinding> = Vec::new();
    for (st, fnds) in scanned {
        file_statuses.push(st);
        all_findings.extend(fnds);
    }

    let has_incomplete = file_statuses
        .iter()
        .any(|s| s.get("status").and_then(|v| v.as_str()) == Some("incomplete"));
    let all_not_applicable = !file_statuses.is_empty()
        && file_statuses
            .iter()
            .all(|s| s.get("status").and_then(|v| v.as_str()) == Some("not_applicable"));

    let mut filtered: Vec<UiFinding> = if confirmed_only {
        all_findings
            .into_iter()
            .filter(|f| f.confidence == "confirmed")
            .collect()
    } else {
        all_findings
    };
    filtered.sort_by(|a, b| {
        a.confidence_rank()
            .cmp(&b.confidence_rank())
            .then_with(|| a.severity_rank().cmp(&b.severity_rank()))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });

    let total_findings = filtered.len();
    let overall_status = if all_not_applicable {
        "not_applicable"
    } else if has_incomplete && total_findings == 0 {
        "incomplete"
    } else {
        "ok"
    };

    let limited: Vec<Value> = filtered
        .into_iter()
        .take(max_findings.max(1))
        .map(|f| f.to_json())
        .collect();

    json!({
        "status": overall_status,
        "parser_mode": "rust-oxc-ast",
        "skipped_rules": [],
        "fileStatuses": file_statuses,
        "totalFindings": total_findings,
        "findings": limited
    })
}

pub fn format_findings_compact(audit_result: &Value, limit: usize) -> String {
    let Some(arr) = audit_result.get("findings").and_then(|v| v.as_array()) else {
        return String::new();
    };
    if arr.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    for f in arr.iter().take(limit) {
        let conf = f.get("confidence").and_then(|v| v.as_str()).unwrap_or("");
        let sev = f.get("severity").and_then(|v| v.as_str()).unwrap_or("");
        let file = f.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let line = f.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
        let rule = f.get("rule_id").and_then(|v| v.as_str()).unwrap_or("");
        let msg = f.get("message").and_then(|v| v.as_str()).unwrap_or("");
        lines.push(format!("- [{conf}:{sev}] {file}:{line} ({rule}): {msg}"));
    }
    let mut out = lines.join("\n");
    if out.chars().count() > 580 {
        out = format!("{}...", out.chars().take(577).collect::<String>());
    }
    out
}

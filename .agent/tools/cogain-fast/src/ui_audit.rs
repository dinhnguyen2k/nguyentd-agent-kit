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
use std::collections::{BTreeSet, HashSet};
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

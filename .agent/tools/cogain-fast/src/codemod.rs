use crate::common::{
    byte_offset_to_line_col, lexically_normalize, resolve_target_root, sha256_hex, to_posix_rel,
    EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, EXIT_POLICY_DENY, EXIT_STALE, SCHEMA_VERSION,
};
use ignore::WalkBuilder;
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, BindingIdentifier, CallExpression, Expression, IdentifierReference, ImportDeclaration,
    ImportDeclarationSpecifier, ImportOrExportKind, JSXAttributeItem, JSXAttributeName,
    JSXAttributeValue, JSXClosingElement, JSXElementName, JSXExpression, JSXMemberExpressionObject,
    JSXOpeningElement, ObjectExpression, ObjectPropertyKind, Program, PropertyKey,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use oxc_syntax::scope::ScopeFlags;
use rayon::prelude::*;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone, Debug)]
struct TextEdit {
    start: usize,
    end: usize,
    new_text: String,
}

#[derive(Clone)]
struct ScopedFile {
    abs: PathBuf,
    rel: String,
}

#[derive(Clone, Deserialize)]
struct MappingEntry {
    file: String,
    sha256: Option<String>,
    allow: Option<bool>,
    #[serde(rename = "columnIds")]
    column_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct MappingFile {
    schema_version: Option<u32>,
    entries: Vec<MappingEntry>,
}

struct PlanResult {
    edits: Vec<TextEdit>,
    findings: Vec<Value>,
    skipped: Vec<Value>,
}

struct PlannedWrite {
    abs: PathBuf,
    rel: String,
    before_hash: String,
    after_hash: String,
    edits_count: usize,
    next_text: String,
}

#[derive(Clone, Copy)]
enum TransformId {
    QueryInitialLoading,
    ZodGuid,
    LucideNamedImport,
    RouteSearchOptional,
    ApplySortkeyMapping,
    VietnamDateKey,
}

impl TransformId {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "query-initial-loading" => Some(Self::QueryInitialLoading),
            "zod-guid" => Some(Self::ZodGuid),
            "lucide-named-import" => Some(Self::LucideNamedImport),
            "route-search-optional" => Some(Self::RouteSearchOptional),
            "apply-sortkey-mapping" => Some(Self::ApplySortkeyMapping),
            "vietnam-date-key" => Some(Self::VietnamDateKey),
            _ => None,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::QueryInitialLoading => "query-initial-loading",
            Self::ZodGuid => "zod-guid",
            Self::LucideNamedImport => "lucide-named-import",
            Self::RouteSearchOptional => "route-search-optional",
            Self::ApplySortkeyMapping => "apply-sortkey-mapping",
            Self::VietnamDateKey => "vietnam-date-key",
        }
    }

    fn extensions(&self) -> &'static [&'static str] {
        match self {
            Self::QueryInitialLoading => &[".tsx", ".jsx"],
            Self::ZodGuid | Self::RouteSearchOptional | Self::ApplySortkeyMapping | Self::VietnamDateKey => &[".ts", ".tsx"],
            Self::LucideNamedImport => &[".ts", ".tsx", ".js", ".jsx"],
        }
    }

    fn description(&self) -> &'static str {
        match self {
            Self::QueryInitialLoading => "Tách loading={q.isFetching} thành loading={q.isLoading} fetching={q.isFetching} trên CustomTable và ReportDetailTable khi binding đơn giản, an toàn và chưa có prop fetching.",
            Self::ZodGuid => "Chuyển z.string().uuid(...) sang z.guid(...) khi root AST là z và không có string mutator/constraint phía trước.",
            Self::LucideNamedImport => "Chuyển import * as Icons from 'lucide-react' sang named import khi 100% usage là Icons.IconName tĩnh và không trùng tên trong scope.",
            Self::RouteSearchOptional => "Chuyển .catch('') trên Zod SearchSchema / validateSearch sang .optional().catch(undefined) khi chưa có .default()/.nullable()/.nonempty() để tránh tràn query param rỗng lên URL.",
            Self::ApplySortkeyMapping => "Gỡ meta.sortKey trên ColumnDef chỉ có id (không có accessorKey/accessorFn/spread) theo mapping đã duyệt hoặc trên cột thuần id.",
            Self::VietnamDateKey => "Chuyển .toISOString().slice(0, 10) / .split('T')[0] sang toVietnamDateKey(...) và .toISOString().slice(0, 16) sang toVietnamDateTimeInput(...) theo múi giờ Asia/Ho_Chi_Minh.",
        }
    }
}

fn source_type_for_codemod(path: &Path) -> SourceType {
    match path.extension().and_then(|e| e.to_str()) {
        Some("tsx") => SourceType::tsx(),
        Some("jsx") => SourceType::jsx(),
        Some("mjs") => SourceType::mjs(),
        _ => SourceType::ts(),
    }
}

fn strip_bom(text: &str) -> (&str, usize) {
    if let Some(rest) = text.strip_prefix('\u{FEFF}') {
        (rest, 3)
    } else {
        (text, 0)
    }
}

fn has_comments_inside(program: &Program<'_>, start: u32, end: u32) -> bool {
    program
        .comments
        .iter()
        .any(|c| c.span.start >= start && c.span.end <= end)
}

fn apply_text_edits(source_text: &str, edits: &[TextEdit]) -> Result<String, String> {
    let mut ordered = edits.to_vec();
    ordered.sort_by(|a, b| b.start.cmp(&a.start).then_with(|| b.end.cmp(&a.end)));
    let mut last_start = usize::MAX;
    let mut out = source_text.to_string();
    for edit in ordered {
        if edit.end > last_start || edit.start > edit.end || edit.end > out.len() {
            return Err(format!("Overlapping or invalid edit at {}..{}", edit.start, edit.end));
        }
        out.replace_range(edit.start..edit.end, &edit.new_text);
        last_start = edit.start;
    }
    Ok(out)
}

fn verify_syntax(file_path: &Path, next_text: &str) -> bool {
    let (clean, _) = strip_bom(next_text);
    let alloc = Allocator::default();
    let parsed = Parser::new(&alloc, clean, source_type_for_codemod(file_path)).parse();
    !parsed.fatal_error && parsed.diagnostics.is_empty()
}

fn build_unified_diff(rel_path: &str, before_text: &str, after_text: &str) -> String {
    let before_lines: Vec<&str> = before_text.split('\n').map(|s| s.strip_suffix('\r').unwrap_or(s)).collect();
    let after_lines: Vec<&str> = after_text.split('\n').map(|s| s.strip_suffix('\r').unwrap_or(s)).collect();
    let mut first_diff: Option<usize> = None;
    let max_len = before_lines.len().max(after_lines.len());
    for i in 0..max_len {
        if before_lines.get(i) != after_lines.get(i) {
            first_diff = Some(i);
            break;
        }
    }
    let Some(first) = first_diff else {
        return String::new();
    };
    let mut last_before = before_lines.len() as isize - 1;
    let mut last_after = after_lines.len() as isize - 1;
    while last_before >= first as isize && last_after >= first as isize {
        if before_lines[last_before as usize] != after_lines[last_after as usize] {
            break;
        }
        last_before -= 1;
        last_after -= 1;
    }
    let ctx = 2usize;
    let start_ctx = first.saturating_sub(ctx);
    let end_b = ((last_before + 1 + ctx as isize) as usize).min(before_lines.len());
    let end_a = ((last_after + 1 + ctx as isize) as usize).min(after_lines.len());

    let mut out = vec![
        format!("--- a/{rel_path}"),
        format!("+++ b/{rel_path}"),
        format!("@@ -{},{} +{},{} @@", start_ctx + 1, end_b.saturating_sub(start_ctx), start_ctx + 1, end_a.saturating_sub(start_ctx)),
    ];
    for l in &before_lines[start_ctx..first] {
        out.push(format!(" {l}"));
    }
    for i in first..=((last_before.max(first as isize - 1)) as usize).min(before_lines.len().saturating_sub(1)) {
        if i <= last_before as usize && i < before_lines.len() {
            out.push(format!("-{}", before_lines[i]));
        }
    }
    for i in first..=((last_after.max(first as isize - 1)) as usize).min(after_lines.len().saturating_sub(1)) {
        if i <= last_after as usize && i < after_lines.len() {
            out.push(format!("+{}", after_lines[i]));
        }
    }
    let tail_start = (last_after + 1).max(0) as usize;
    for i in tail_start..end_a {
        out.push(format!(" {}", after_lines[i]));
    }
    out.join("\n")
}

// =========================================================================
// Transform 1: query-initial-loading
// =========================================================================

fn is_query_receiver_chain(expr: &Expression<'_>, is_leaf: bool) -> bool {
    match expr {
        Expression::Identifier(id) => {
            if !is_leaf {
                return true;
            }
            let n = id.name.as_str();
            n == "q" || n == "query" || n.ends_with("Query")
        }
        Expression::StaticMemberExpression(m) => {
            if is_leaf {
                let n = m.property.name.as_str();
                if !(n == "q" || n == "query" || n.ends_with("Query")) {
                    return false;
                }
            }
            is_query_receiver_chain(&m.object, false)
        }
        _ => false,
    }
}

struct QueryInitialLoadingVisitor<'a, 'p> {
    clean: &'a str,
    rel: &'a str,
    delta: usize,
    program: &'p Program<'a>,
    imported: HashSet<String>,
    edits: Vec<TextEdit>,
    findings: Vec<Value>,
    skipped: Vec<Value>,
}

impl<'a, 'p> Visit<'a> for QueryInitialLoadingVisitor<'a, 'p> {
    fn visit_jsx_opening_element(&mut self, el: &JSXOpeningElement<'a>) {
        let tag_name = match &el.name {
            JSXElementName::Identifier(id) => Some(id.name.as_str()),
            JSXElementName::IdentifierReference(id) => Some(id.name.as_str()),
            JSXElementName::MemberExpression(m) => Some(m.property.name.as_str()),
            _ => None,
        };
        if let Some(tag) = tag_name {
            if (tag == "CustomTable" || tag == "ReportDetailTable") && self.imported.contains(tag) {
                let mut loading_attr = None;
                let mut has_fetching = false;
                let mut spread_after_loading = false;
                for prop in &el.attributes {
                    match prop {
                        JSXAttributeItem::SpreadAttribute(_) => {
                            if loading_attr.is_some() {
                                spread_after_loading = true;
                            }
                        }
                        JSXAttributeItem::Attribute(attr) => {
                            if let JSXAttributeName::Identifier(name_id) = &attr.name {
                                match name_id.name.as_str() {
                                    "fetching" => has_fetching = true,
                                    "loading" => loading_attr = Some(attr.as_ref()),
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                if let Some(attr) = loading_attr {
                    let (line, _) = byte_offset_to_line_col(self.clean, attr.span.start as usize);
                    if has_fetching {
                        self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "reason": "already_has_fetching_prop" }));
                    } else if spread_after_loading {
                        self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "reason": "spread_after_loading_may_shadow_fetching" }));
                    } else if let Some(JSXAttributeValue::ExpressionContainer(ec)) = &attr.value {
                        if let Some(expr) = ec.expression.as_expression() {
                            if let Expression::StaticMemberExpression(mem) = expr {
                                if mem.property.name.as_str() == "isFetching" && !mem.optional {
                                    if is_query_receiver_chain(&mem.object, true) {
                                        if has_comments_inside(self.program, attr.span.start, attr.span.end) {
                                            self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "reason": "comment_inside_loading_attribute_span" }));
                                        } else {
                                            let rspan = mem.object.span();
                                            let recv_text = &self.clean[rspan.start as usize..rspan.end as usize];
                                            let repl = format!("loading={{{recv_text}.isLoading}} fetching={{{recv_text}.isFetching}}");
                                            let orig = &self.clean[attr.span.start as usize..attr.span.end as usize];
                                            if orig != repl {
                                                self.edits.push(TextEdit {
                                                    start: attr.span.start as usize + self.delta,
                                                    end: attr.span.end as usize + self.delta,
                                                    new_text: repl.clone(),
                                                });
                                                self.findings.push(json!({
                                                    "file": self.rel,
                                                    "line": line,
                                                    "component": tag,
                                                    "receiver": recv_text,
                                                    "before": orig,
                                                    "after": repl,
                                                }));
                                            }
                                        }
                                    } else {
                                        let sp = expr.span();
                                        self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "expression": &self.clean[sp.start as usize..sp.end as usize], "reason": "complex_receiver_expression" }));
                                    }
                                } else {
                                    let sp = expr.span();
                                    let raw = &self.clean[sp.start as usize..sp.end as usize];
                                    if raw.contains("isFetching") {
                                        self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "expression": raw, "reason": "compound_or_conditional_isFetching_expression" }));
                                    }
                                }
                            } else {
                                let sp = expr.span();
                                let raw = &self.clean[sp.start as usize..sp.end as usize];
                                if raw.contains("isFetching") {
                                    self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "expression": raw, "reason": "compound_or_conditional_isFetching_expression" }));
                                }
                            }
                        } else if !matches!(ec.expression, JSXExpression::EmptyExpression(_)) {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "reason": "non_expression_loading_prop" }));
                        } else {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "reason": "non_expression_loading_prop" }));
                        }
                    } else {
                        self.skipped.push(json!({ "file": self.rel, "line": line, "component": tag, "reason": "non_expression_loading_prop" }));
                    }
                }
            }
        }
        walk::walk_jsx_opening_element(self, el);
    }
}

fn plan_query_initial_loading(rel: &str, clean: &str, delta: usize, program: &Program<'_>) -> PlanResult {
    let mut imported = HashSet::new();
    for stmt in &program.body {
        if let oxc_ast::ast::Statement::ImportDeclaration(imp) = stmt {
            if let Some(specs) = &imp.specifiers {
                for sp in specs {
                    if let ImportDeclarationSpecifier::ImportSpecifier(s) = sp {
                        let oxc_ast::ast::ImportSpecifier { local: local_id, .. } = s.as_ref();
                        let local = local_id.name.as_str();
                        if local == "CustomTable" || local == "ReportDetailTable" {
                            imported.insert(local.to_string());
                        }
                    }
                }
            }
        }
    }
    let mut v = QueryInitialLoadingVisitor {
        clean,
        rel,
        delta,
        program,
        imported,
        edits: Vec::new(),
        findings: Vec::new(),
        skipped: Vec::new(),
    };
    v.visit_program(program);
    PlanResult { edits: v.edits, findings: v.findings, skipped: v.skipped }
}

// =========================================================================
// Helper for Zod chains (zod-guid & route-search-optional)
// =========================================================================

fn inspect_zod_chain<'a>(call: &'a CallExpression<'a>) -> (bool, Vec<(&'a str, &'a CallExpression<'a>)>) {
    let mut steps = Vec::new();
    let mut cur_expr: Option<&Expression<'a>> = None;
    if let Expression::StaticMemberExpression(m) = &call.callee {
        steps.push((m.property.name.as_str(), call));
        cur_expr = Some(&m.object);
    }
    let mut root_is_z = false;
    while let Some(expr) = cur_expr {
        match expr {
            Expression::CallExpression(c) => {
                if let Expression::StaticMemberExpression(m) = &c.callee {
                    steps.push((m.property.name.as_str(), c.as_ref()));
                    cur_expr = Some(&m.object);
                } else {
                    cur_expr = None;
                }
            }
            Expression::Identifier(id) => {
                root_is_z = id.name.as_str() == "z";
                cur_expr = None;
            }
            _ => cur_expr = None,
        }
    }
    steps.reverse();
    (root_is_z, steps)
}

// =========================================================================
// Transform 2: zod-guid
// =========================================================================

struct ZodGuidVisitor<'a, 'p> {
    clean: &'a str,
    rel: &'a str,
    delta: usize,
    program: &'p Program<'a>,
    edits: Vec<TextEdit>,
    findings: Vec<Value>,
    skipped: Vec<Value>,
}

const STRING_MUTATOR_OR_CONSTRAINT: &[&str] = &[
    "trim", "toLowerCase", "toUpperCase", "min", "max", "length", "regex", "startsWith", "endsWith",
];

impl<'a, 'p> Visit<'a> for ZodGuidVisitor<'a, 'p> {
    fn visit_call_expression(&mut self, node: &CallExpression<'a>) {
        if let Expression::StaticMemberExpression(mem) = &node.callee {
            if mem.property.name.as_str() == "uuid" {
                let (line, _) = byte_offset_to_line_col(self.clean, node.span.start as usize);
                let (root_is_z, steps) = inspect_zod_chain(node);
                if !root_is_z {
                    self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "non_zod_uuid_receiver" }));
                } else {
                    let has_mutator = steps.iter().take(steps.len().saturating_sub(1)).any(|(n, _)| STRING_MUTATOR_OR_CONSTRAINT.contains(n));
                    let valid_plain = steps.len() == 2 && steps[0].0 == "string" && steps[0].1.arguments.is_empty() && !has_mutator;
                    if !valid_plain {
                        let reason = if has_mutator { "pre_uuid_string_constraint_or_mutator" } else { "non_plain_z_string_uuid" };
                        self.skipped.push(json!({ "file": self.rel, "line": line, "reason": reason }));
                    } else if has_comments_inside(self.program, node.span.start, node.span.end) {
                        self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "comment_inside_uuid_span" }));
                    } else {
                        let args_text: Vec<&str> = node.arguments.iter().map(|a| {
                            let sp = a.span();
                            &self.clean[sp.start as usize..sp.end as usize]
                        }).collect();
                        let repl = format!("z.guid({})", args_text.join(", "));
                        let orig = &self.clean[node.span.start as usize..node.span.end as usize];
                        self.edits.push(TextEdit {
                            start: node.span.start as usize + self.delta,
                            end: node.span.end as usize + self.delta,
                            new_text: repl.clone(),
                        });
                        self.findings.push(json!({
                            "file": self.rel,
                            "line": line,
                            "before": orig,
                            "after": repl,
                        }));
                    }
                }
            }
        }
        walk::walk_call_expression(self, node);
    }
}

fn plan_zod_guid(rel: &str, clean: &str, delta: usize, program: &Program<'_>) -> PlanResult {
    let mut v = ZodGuidVisitor {
        clean,
        rel,
        delta,
        program,
        edits: Vec::new(),
        findings: Vec::new(),
        skipped: Vec::new(),
    };
    v.visit_program(program);
    PlanResult { edits: v.edits, findings: v.findings, skipped: v.skipped }
}

// =========================================================================
// Transform 3: lucide-named-import
// =========================================================================

const BUILTIN_GLOBAL_IDENTIFIERS: &[&str] = &[
    "Array", "Boolean", "Button", "Date", "Document", "Error", "Event", "Exclude", "Extract",
    "File", "Form", "Function", "Headers", "History", "Image", "Input", "JSON", "JSX", "Link",
    "Location", "Map", "Math", "Navigator", "Number", "Object", "Omit", "Option", "Partial",
    "Pick", "Promise", "Proxy", "React", "Record", "RegExp", "Request", "Response", "Select",
    "Set", "String", "Symbol", "Table", "Text", "URL", "Window",
];

struct LucideScanVisitor {
    declared: HashSet<String>,
    referenced: HashSet<String>,
    // Track namespace ident refs and binding positions for safety check
    binding_positions: Vec<(String, u32)>,
    ident_refs: Vec<(String, u32)>,
}

impl<'a> Visit<'a> for LucideScanVisitor {
    fn visit_binding_identifier(&mut self, id: &BindingIdentifier<'a>) {
        self.declared.insert(id.name.as_str().to_string());
        self.binding_positions.push((id.name.as_str().to_string(), id.span.start));
    }

    fn visit_identifier_reference(&mut self, id: &IdentifierReference<'a>) {
        self.referenced.insert(id.name.as_str().to_string());
        self.ident_refs.push((id.name.as_str().to_string(), id.span.start));
    }
}

struct LucideMemberCollector<'b> {
    ns_name: &'b str,
    usages: Vec<(u32, u32, String, u32)>, // (replace_start, replace_end, icon_name, obj_id_start)
}

impl<'a, 'b> Visit<'a> for LucideMemberCollector<'b> {
    fn visit_expression(&mut self, expr: &Expression<'a>) {
        if let Expression::StaticMemberExpression(mem) = expr {
            if let Expression::Identifier(id) = &mem.object {
                if id.name.as_str() == self.ns_name && !mem.optional {
                    self.usages.push((
                        mem.span.start,
                        mem.span.end,
                        mem.property.name.as_str().to_string(),
                        id.span.start,
                    ));
                }
            }
        }
        walk::walk_expression(self, expr);
    }

    fn visit_jsx_opening_element(&mut self, el: &JSXOpeningElement<'a>) {
        if let JSXElementName::MemberExpression(me) = &el.name {
            if let JSXMemberExpressionObject::IdentifierReference(id) = &me.object {
                if id.name.as_str() == self.ns_name {
                    self.usages.push((
                        me.span.start,
                        me.span.end,
                        me.property.name.as_str().to_string(),
                        id.span.start,
                    ));
                }
            }
        }
        walk::walk_jsx_opening_element(self, el);
    }

    fn visit_jsx_closing_element(&mut self, el: &JSXClosingElement<'a>) {
        if let JSXElementName::MemberExpression(me) = &el.name {
            if let JSXMemberExpressionObject::IdentifierReference(id) = &me.object {
                if id.name.as_str() == self.ns_name {
                    self.usages.push((
                        me.span.start,
                        me.span.end,
                        me.property.name.as_str().to_string(),
                        id.span.start,
                    ));
                }
            }
        }
        walk::walk_jsx_closing_element(self, el);
    }
}

fn plan_lucide_named_import(rel: &str, clean: &str, delta: usize, program: &Program<'_>) -> PlanResult {
    let mut scan = LucideScanVisitor {
        declared: HashSet::new(),
        referenced: HashSet::new(),
        binding_positions: Vec::new(),
        ident_refs: Vec::new(),
    };
    scan.visit_program(program);

    let mut edits = Vec::new();
    let mut findings = Vec::new();
    let mut skipped = Vec::new();

    for stmt in &program.body {
        let oxc_ast::ast::Statement::ImportDeclaration(imp) = stmt else {
            continue;
        };
        let imp: &ImportDeclaration<'_> = imp;
        if imp.import_kind == ImportOrExportKind::Type || imp.source.value.as_str() != Some("lucide-react") {
            continue;
        }
        let Some(specs) = &imp.specifiers else {
            continue;
        };
        let Some(ImportDeclarationSpecifier::ImportNamespaceSpecifier(ns_spec)) = specs.first() else {
            continue;
        };
        if specs.len() != 1 {
            continue;
        }
        let oxc_ast::ast::ImportNamespaceSpecifier { local: ns_local, .. } = ns_spec.as_ref();
        let ns_name = ns_local.name.as_str();
        let ns_decl_start = ns_local.span.start;
        let (line, _) = byte_offset_to_line_col(clean, imp.span.start as usize);

        if has_comments_inside(program, imp.span.start, imp.span.end) {
            skipped.push(json!({ "file": rel, "line": line, "reason": "comment_inside_import_declaration" }));
            continue;
        }

        let mut collector = LucideMemberCollector {
            ns_name,
            usages: Vec::new(),
        };
        collector.visit_program(program);

        // Verify ALL binding declarations & identifier refs of ns_name belong strictly to imp & static members
        let shadowed = scan
            .binding_positions
            .iter()
            .any(|(n, pos)| n == ns_name && *pos != ns_decl_start);
        if shadowed {
            skipped.push(json!({ "file": rel, "line": line, "reason": format!("shadowed_binding_{ns_name}") }));
            continue;
        }
        let valid_obj_starts: HashSet<u32> = collector.usages.iter().map(|u| u.3).collect();
        let bare_or_dynamic = scan
            .ident_refs
            .iter()
            .any(|(n, pos)| n == ns_name && !valid_obj_starts.contains(pos));
        if bare_or_dynamic {
            skipped.push(json!({ "file": rel, "line": line, "reason": format!("dynamic_or_bare_namespace_usage_{ns_name}") }));
            continue;
        }
        if collector.usages.is_empty() {
            skipped.push(json!({ "file": rel, "line": line, "reason": "unused_namespace_import" }));
            continue;
        }

        let mut icon_set = BTreeSet::new();
        for u in &collector.usages {
            icon_set.insert(u.2.clone());
        }
        let icon_names: Vec<String> = icon_set.into_iter().collect();
        let collision = icon_names.iter().find(|name| {
            scan.declared.contains(name.as_str())
                || scan.referenced.contains(name.as_str())
                || BUILTIN_GLOBAL_IDENTIFIERS.contains(&name.as_str())
        });
        if let Some(col) = collision {
            skipped.push(json!({ "file": rel, "line": line, "reason": format!("identifier_collision_or_shadowing:{col}") }));
            continue;
        }

        if let Some((start, end)) = collector
            .usages
            .iter()
            .find(|u| has_comments_inside(program, u.0, u.1))
            .map(|u| (u.0, u.1))
        {
            let _ = (start, end);
            skipped.push(json!({ "file": rel, "line": line, "reason": "comment_inside_icon_member_access" }));
            continue;
        }

        let quote = if clean.as_bytes().get(imp.source.span.start as usize) == Some(&b'"') {
            '"'
        } else {
            '\''
        };
        let orig_imp = &clean[imp.span.start as usize..imp.span.end as usize];
        let semi = if orig_imp.trim_end().ends_with(';') { ";" } else { "" };
        let new_imp = format!("import {{ {} }} from {quote}lucide-react{quote}{semi}", icon_names.join(", "));
        edits.push(TextEdit {
            start: imp.span.start as usize + delta,
            end: imp.span.end as usize + delta,
            new_text: new_imp.clone(),
        });
        for u in &collector.usages {
            edits.push(TextEdit {
                start: u.0 as usize + delta,
                end: u.1 as usize + delta,
                new_text: u.2.clone(),
            });
        }
        findings.push(json!({
            "file": rel,
            "line": line,
            "before": orig_imp,
            "after": new_imp,
            "icons": icon_names,
        }));
    }

    PlanResult { edits, findings, skipped }
}

// =========================================================================
// Transform 4: route-search-optional
// =========================================================================

struct RouteSearchVisitor<'a, 'p> {
    clean: &'a str,
    rel: &'a str,
    delta: usize,
    program: &'p Program<'a>,
    file_looks_search: bool,
    owner_re: &'static Regex,
    owner_stack: Vec<String>,
    edits: Vec<TextEdit>,
    findings: Vec<Value>,
    skipped: Vec<Value>,
}

const DISALLOWED_PRIOR_METHODS: &[&str] = &["default", "nonempty", "min", "nullable", "transform"];

impl<'a, 'p> RouteSearchVisitor<'a, 'p> {
    fn has_search_owner(&self) -> bool {
        self.owner_stack.iter().any(|n| self.owner_re.is_match(n))
    }
}

impl<'a, 'p> Visit<'a> for RouteSearchVisitor<'a, 'p> {
    fn visit_variable_declarator(&mut self, it: &oxc_ast::ast::VariableDeclarator<'a>) {
        let pushed = match &it.id {
            oxc_ast::ast::BindingPattern::BindingIdentifier(bi) => {
                self.owner_stack.push(bi.name.as_str().to_string());
                true
            }
            _ => false,
        };
        walk::walk_variable_declarator(self, it);
        if pushed {
            self.owner_stack.pop();
        }
    }

    fn visit_object_property(&mut self, it: &oxc_ast::ast::ObjectProperty<'a>) {
        let name = match &it.key {
            PropertyKey::StaticIdentifier(id) => Some(id.name.as_str().to_string()),
            PropertyKey::StaticStringLiteral(s) => s.value.as_str().map(|v| v.to_string()),
            _ => None,
        };
        let pushed = if let Some(n) = name {
            self.owner_stack.push(n);
            true
        } else {
            false
        };
        walk::walk_object_property(self, it);
        if pushed {
            self.owner_stack.pop();
        }
    }

    fn visit_function(&mut self, it: &oxc_ast::ast::Function<'a>, flags: ScopeFlags) {
        let pushed = if let Some(id) = &it.id {
            self.owner_stack.push(id.name.as_str().to_string());
            true
        } else {
            false
        };
        walk::walk_function(self, it, flags);
        if pushed {
            self.owner_stack.pop();
        }
    }

    fn visit_call_expression(&mut self, node: &CallExpression<'a>) {
        if let Expression::StaticMemberExpression(mem) = &node.callee {
            if mem.property.name.as_str() == "catch" && node.arguments.len() == 1 {
                if let Argument::StringLiteral(lit) = &node.arguments[0] {
                    if lit.value.as_str() == Some("") {
                        let (line, _) = byte_offset_to_line_col(self.clean, node.span.start as usize);
                        let (root_is_z, steps) = inspect_zod_chain(node);
                        let owner_search = self.has_search_owner();
                        if !root_is_z {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "non_zod_catch_empty_string" }));
                        } else if !self.file_looks_search && !owner_search {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "not_search_schema_scope" }));
                        } else if steps.first().map(|(n, _)| *n) != Some("string") {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "non_z_string_root_chain" }));
                        } else if steps.iter().take(steps.len().saturating_sub(1)).any(|(n, _)| DISALLOWED_PRIOR_METHODS.contains(n)) {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "preserves_non_optional_or_default_type" }));
                        } else {
                            let dot_start = (mem.property.span.start as usize).saturating_sub(1);
                            let call_end = node.span.end as usize;
                            if self.clean.as_bytes().get(dot_start) != Some(&b'.') {
                                self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "unexpected_dot_span" }));
                            } else if has_comments_inside(self.program, dot_start as u32, call_end as u32) {
                                self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "comment_inside_catch_span" }));
                            } else {
                                let already_opt = steps.iter().take(steps.len().saturating_sub(1)).any(|(n, _)| *n == "optional");
                                let repl = if already_opt { ".catch(undefined)" } else { ".optional().catch(undefined)" };
                                self.edits.push(TextEdit {
                                    start: dot_start + self.delta,
                                    end: call_end + self.delta,
                                    new_text: repl.to_string(),
                                });
                                self.findings.push(json!({
                                    "file": self.rel,
                                    "line": line,
                                    "before": &self.clean[dot_start..call_end],
                                    "after": repl,
                                }));
                            }
                        }
                    }
                }
            }
        }
        walk::walk_call_expression(self, node);
    }
}

fn plan_route_search_optional(rel: &str, clean: &str, delta: usize, program: &Program<'_>) -> PlanResult {
    static FILE_RE: OnceLock<Regex> = OnceLock::new();
    static OWNER_RE: OnceLock<Regex> = OnceLock::new();
    let file_re = FILE_RE.get_or_init(|| Regex::new(r"(?i)(?:^|[/_.-])search(?:[-_.]?(?:schema|params))?\.|\$search").unwrap());
    // Standard regex without lookbehind: word boundary / underscore / lowercase->Search transition
    let owner_re = OWNER_RE.get_or_init(|| Regex::new(r"(?:^|[^a-zA-Z])[sS]earch|[a-z0-9]Search|validateSearch").unwrap());
    let mut v = RouteSearchVisitor {
        clean,
        rel,
        delta,
        program,
        file_looks_search: file_re.is_match(&rel.replace('\\', "/")),
        owner_re,
        owner_stack: Vec::new(),
        edits: Vec::new(),
        findings: Vec::new(),
        skipped: Vec::new(),
    };
    v.visit_program(program);
    PlanResult { edits: v.edits, findings: v.findings, skipped: v.skipped }
}

// =========================================================================
// Transform 5: apply-sortkey-mapping
// =========================================================================

fn compute_property_delete_span(clean: &str, obj: &ObjectExpression<'_>, idx: usize) -> (usize, usize) {
    let props = &obj.properties;
    let prop_span = props[idx].span();
    let mut start = if idx > 0 {
        props[idx - 1].span().end as usize
    } else {
        (obj.span.start as usize) + 1
    };
    let mut end = prop_span.end as usize;

    // Include comma after this property if any, matching JS computePropertyDeleteSpan semantics
    let after_bytes = &clean.as_bytes()[end..];
    let mut ws = 0usize;
    while ws < after_bytes.len() && (after_bytes[ws] == b' ' || after_bytes[ws] == b'\t') {
        ws += 1;
    }
    if ws < after_bytes.len() && after_bytes[ws] == b',' {
        end += ws + 1;
    } else if idx > 0 {
        let prev_end = props[idx - 1].span().end as usize;
        let between = &clean[prev_end..prop_span.start as usize];
        if let Some(comma_off) = between.find(',') {
            start = prev_end + comma_off;
        }
    }
    if idx > 0 {
        let prev_end = props[idx - 1].span().end as usize;
        if let Some(comma_off) = clean[prev_end..prop_span.start as usize].find(',') {
            // Keep leading comma owned by previous property if we removed trailing comma after this property
            if end > prop_span.end as usize {
                start = prev_end + comma_off + 1;
            }
        }
    }
    (start, end)
}

struct SortkeyVisitor<'a, 'p> {
    clean: &'a str,
    rel: &'a str,
    delta: usize,
    program: &'p Program<'a>,
    allowed_col_ids: Option<HashSet<String>>,
    edits: Vec<TextEdit>,
    findings: Vec<Value>,
    skipped: Vec<Value>,
}

impl<'a, 'p> Visit<'a> for SortkeyVisitor<'a, 'p> {
    fn visit_object_expression(&mut self, node: &ObjectExpression<'a>) {
        let mut id_val: Option<String> = None;
        let mut has_accessor = false;
        let mut has_spread_or_computed = false;
        let mut meta_obj: Option<&ObjectExpression<'a>> = None;

        for prop in &node.properties {
            match prop {
                ObjectPropertyKind::SpreadProperty(_) => has_spread_or_computed = true,
                ObjectPropertyKind::ObjectProperty(p) => {
                    let name = match &p.key {
                        PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
                        PropertyKey::StaticStringLiteral(s) => s.value.as_str(),
                        _ => {
                            has_spread_or_computed = true;
                            None
                        }
                    };
                    if let Some(k) = name {
                        match k {
                            "id" => {
                                if let Expression::StringLiteral(s) = &p.value {
                                    id_val = s.value.as_str().map(|v| v.to_string());
                                }
                            }
                            "accessorKey" | "accessorFn" => has_accessor = true,
                            "meta" => {
                                if let Expression::ObjectExpression(m) = &p.value {
                                    meta_obj = Some(m.as_ref());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ObjectPropertyKind::MethodProperty(_) => {}
            }
        }

        if let (Some(col_id), Some(mobj)) = (id_val, meta_obj) {
            let (line, _) = byte_offset_to_line_col(self.clean, mobj.span.start as usize);
            let mut meta_spread_or_comp = false;
            let mut sortkey_idx = None;
            for (idx, p) in mobj.properties.iter().enumerate() {
                match p {
                    ObjectPropertyKind::SpreadProperty(_) => meta_spread_or_comp = true,
                    ObjectPropertyKind::ObjectProperty(op) => {
                        let k = match &op.key {
                            PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
                            PropertyKey::StaticStringLiteral(s) => s.value.as_str(),
                            _ => {
                                meta_spread_or_comp = true;
                                None
                            }
                        };
                        if k == Some("sortKey") {
                            sortkey_idx = Some(idx);
                        }
                    }
                    _ => {}
                }
            }

            if let Some(sk_idx) = sortkey_idx {
                if has_accessor {
                    self.skipped.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "reason": "column_has_accessor" }));
                } else if has_spread_or_computed || meta_spread_or_comp {
                    self.skipped.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "reason": "ambiguous_spread_or_computed_property" }));
                } else if let Some(allowed) = &self.allowed_col_ids {
                    if !allowed.contains(&col_id) {
                        self.skipped.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "reason": "not_in_approved_columnIds" }));
                    } else {
                        let (s, e) = compute_property_delete_span(self.clean, mobj, sk_idx);
                        if has_comments_inside(self.program, s as u32, e as u32) {
                            self.skipped.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "reason": "comment_inside_sortKey_span" }));
                        } else {
                            let sk_span = mobj.properties[sk_idx].span();
                            self.edits.push(TextEdit { start: s + self.delta, end: e + self.delta, new_text: String::new() });
                            self.findings.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "removed": self.clean[sk_span.start as usize..sk_span.end as usize].trim() }));
                        }
                    }
                } else {
                    let (s, e) = compute_property_delete_span(self.clean, mobj, sk_idx);
                    if has_comments_inside(self.program, s as u32, e as u32) {
                        self.skipped.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "reason": "comment_inside_sortKey_span" }));
                    } else {
                        let sk_span = mobj.properties[sk_idx].span();
                        self.edits.push(TextEdit { start: s + self.delta, end: e + self.delta, new_text: String::new() });
                        self.findings.push(json!({ "file": self.rel, "line": line, "columnId": col_id, "removed": self.clean[sk_span.start as usize..sk_span.end as usize].trim() }));
                    }
                }
            }
        }
        walk::walk_object_expression(self, node);
    }
}

fn plan_apply_sortkey_mapping(
    rel: &str,
    clean: &str,
    delta: usize,
    program: &Program<'_>,
    mapping_entry: Option<&MappingEntry>,
) -> PlanResult {
    let allowed = mapping_entry
        .and_then(|e| e.column_ids.as_ref())
        .map(|cols| cols.iter().cloned().collect::<HashSet<_>>());
    let mut v = SortkeyVisitor {
        clean,
        rel,
        delta,
        program,
        allowed_col_ids: allowed,
        edits: Vec::new(),
        findings: Vec::new(),
        skipped: Vec::new(),
    };
    v.visit_program(program);
    PlanResult { edits: v.edits, findings: v.findings, skipped: v.skipped }
}

fn date_utils_specifier_for_rel(rel: &str) -> String {
    if rel.starts_with("frontend/shared/") {
        let parts: Vec<&str> = rel.split('/').collect();
        let dir_parts = &parts[..parts.len().saturating_sub(1)];
        let target = ["frontend", "shared", "lib", "date-utils"];
        let mut common = 0usize;
        while common < dir_parts.len() && common < target.len() && dir_parts[common] == target[common] {
            common += 1;
        }
        let ups = dir_parts.len().saturating_sub(common);
        let prefix = if ups == 0 { "./".to_string() } else { "../".repeat(ups) };
        format!("{prefix}{}", target[common..].join("/"))
    } else {
        "@shared/lib/date-utils".to_string()
    }
}

fn is_date_utils_import_source(rel: &str, src: &str) -> bool {
    if rel.starts_with("frontend/shared/") {
        src == "@shared/lib/date-utils" || src == "./date-utils" || src.ends_with("/lib/date-utils")
    } else {
        src == "@shared/lib/date-utils"
    }
}

fn extract_to_iso_receiver<'a>(expr: &'a Expression<'a>) -> Option<&'a Expression<'a>> {
    let Expression::CallExpression(iso_call) = expr else { return None; };
    if !iso_call.arguments.is_empty() || iso_call.optional {
        return None;
    }
    let Expression::StaticMemberExpression(iso_mem) = &iso_call.callee else { return None; };
    if iso_mem.optional || iso_mem.property.name.as_str() != "toISOString" {
        return None;
    }
    Some(&iso_mem.object)
}

struct VietnamDateKeyVisitor<'a, 'p> {
    clean: &'a str,
    rel: &'a str,
    delta: usize,
    program: &'p Program<'a>,
    needed_helpers: BTreeSet<&'static str>,
    edits: Vec<TextEdit>,
    findings: Vec<Value>,
    skipped: Vec<Value>,
}

impl<'a, 'p> Visit<'a> for VietnamDateKeyVisitor<'a, 'p> {
    fn visit_expression(&mut self, expr: &Expression<'a>) {
        match expr {
            Expression::CallExpression(call) if !call.optional => {
                if let Expression::StaticMemberExpression(mem) = &call.callee {
                    if !mem.optional && mem.property.name.as_str() == "slice" && call.arguments.len() == 2 {
                        if let Some(recv) = extract_to_iso_receiver(&mem.object) {
                            let is_zero = matches!(&call.arguments[0], Argument::NumericLiteral(n) if n.value == 0.0);
                            let helper_opt = match &call.arguments[1] {
                                Argument::NumericLiteral(n) if n.value == 10.0 => Some("toVietnamDateKey"),
                                Argument::NumericLiteral(n) if n.value == 16.0 => Some("toVietnamDateTimeInput"),
                                _ => None,
                            };
                            if is_zero {
                                if let Some(helper) = helper_opt {
                                    let (line, _) = byte_offset_to_line_col(self.clean, call.span.start as usize);
                                    if has_comments_inside(self.program, call.span.start, call.span.end) {
                                        self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "comment_inside_iso_slice" }));
                                        return;
                                    }
                                    let rsp = recv.span();
                                    let recv_txt = &self.clean[rsp.start as usize..rsp.end as usize];
                                    let orig = &self.clean[call.span.start as usize..call.span.end as usize];
                                    let repl = format!("{helper}({recv_txt})");
                                    self.needed_helpers.insert(helper);
                                    self.edits.push(TextEdit {
                                        start: call.span.start as usize + self.delta,
                                        end: call.span.end as usize + self.delta,
                                        new_text: repl.clone(),
                                    });
                                    self.findings.push(json!({
                                        "file": self.rel,
                                        "line": line,
                                        "before": orig,
                                        "after": repl,
                                    }));
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            Expression::ComputedMemberExpression(comp) if !comp.optional => {
                let is_idx_zero = matches!(&comp.expression, Expression::NumericLiteral(n) if n.value == 0.0);
                if is_idx_zero {
                    if let Expression::CallExpression(split_call) = &comp.object {
                        if !split_call.optional && split_call.arguments.len() == 1 {
                            let is_t_sep = match &split_call.arguments[0] {
                                Argument::StringLiteral(sl) => sl.value.as_str() == Some("T"),
                                Argument::TemplateLiteral(tl) => {
                                    tl.expressions.is_empty()
                                        && tl.quasis.len() == 1
                                        && tl.quasis[0].value.raw.as_str() == "T"
                                }
                                _ => false,
                            };
                            if is_t_sep {
                                if let Expression::StaticMemberExpression(mem) = &split_call.callee {
                                    if !mem.optional && mem.property.name.as_str() == "split" {
                                        if let Some(recv) = extract_to_iso_receiver(&mem.object) {
                                            let (line, _) = byte_offset_to_line_col(self.clean, comp.span.start as usize);
                                            if has_comments_inside(self.program, comp.span.start, comp.span.end) {
                                                self.skipped.push(json!({ "file": self.rel, "line": line, "reason": "comment_inside_iso_split" }));
                                                return;
                                            }
                                            let rsp = recv.span();
                                            let recv_txt = &self.clean[rsp.start as usize..rsp.end as usize];
                                            let orig = &self.clean[comp.span.start as usize..comp.span.end as usize];
                                            let repl = format!("toVietnamDateKey({recv_txt})");
                                            self.needed_helpers.insert("toVietnamDateKey");
                                            self.edits.push(TextEdit {
                                                start: comp.span.start as usize + self.delta,
                                                end: comp.span.end as usize + self.delta,
                                                new_text: repl.clone(),
                                            });
                                            self.findings.push(json!({
                                                "file": self.rel,
                                                "line": line,
                                                "before": orig,
                                                "after": repl,
                                            }));
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        walk::walk_expression(self, expr);
    }
}

fn plan_vietnam_date_key(rel: &str, clean: &str, delta: usize, program: &Program<'_>) -> PlanResult {
    if rel == "frontend/shared/lib/date-utils.ts" || rel.starts_with("frontend/scripts/") {
        return PlanResult { edits: Vec::new(), findings: Vec::new(), skipped: Vec::new() };
    }
    let mut v = VietnamDateKeyVisitor {
        clean,
        rel,
        delta,
        program,
        needed_helpers: BTreeSet::new(),
        edits: Vec::new(),
        findings: Vec::new(),
        skipped: Vec::new(),
    };
    v.visit_program(program);
    if v.edits.is_empty() {
        return PlanResult { edits: Vec::new(), findings: v.findings, skipped: v.skipped };
    }

    let mut scan = LucideScanVisitor {
        declared: HashSet::new(),
        referenced: HashSet::new(),
        binding_positions: Vec::new(),
        ident_refs: Vec::new(),
    };
    scan.visit_program(program);

    let mut already_imported: HashSet<String> = HashSet::new();
    let mut mergeable_imp: Option<(&ImportDeclaration<'_>, Vec<String>)> = None;
    let mut last_import_end: Option<usize> = None;

    for stmt in &program.body {
        let oxc_ast::ast::Statement::ImportDeclaration(imp) = stmt else { continue; };
        let imp: &ImportDeclaration<'_> = imp;
        last_import_end = Some(imp.span.end as usize);
        let src_val = imp.source.value.as_str().unwrap_or("");
        if imp.import_kind == ImportOrExportKind::Type || !is_date_utils_import_source(rel, src_val) {
            continue;
        }
        let Some(specs) = &imp.specifiers else { continue; };
        let mut named_items = Vec::new();
        let mut all_named = !specs.is_empty();
        for sp in specs {
            match sp {
                ImportDeclarationSpecifier::ImportSpecifier(ispec) => {
                    already_imported.insert(ispec.local.name.as_str().to_string());
                    let sp_txt = clean[ispec.span.start as usize..ispec.span.end as usize].trim().to_string();
                    named_items.push(sp_txt);
                }
                _ => {
                    all_named = false;
                }
            }
        }
        if all_named && mergeable_imp.is_none() && !has_comments_inside(program, imp.span.start, imp.span.end) {
            mergeable_imp = Some((imp, named_items));
        }
    }

    let missing: Vec<&'static str> = v
        .needed_helpers
        .iter()
        .copied()
        .filter(|h| !already_imported.contains(*h))
        .collect();

    for h in &missing {
        if scan.declared.contains(*h) {
            return PlanResult {
                edits: Vec::new(),
                findings: Vec::new(),
                skipped: vec![json!({ "file": rel, "line": 1, "reason": format!("identifier_collision:{h}") })],
            };
        }
    }

    if !missing.is_empty() {
        if let Some((imp, mut items)) = mergeable_imp {
            for h in &missing {
                items.push((*h).to_string());
            }
            items.sort();
            items.dedup();
            let quote = if clean.as_bytes().get(imp.source.span.start as usize) == Some(&b'"') { '"' } else { '\'' };
            let orig_imp = &clean[imp.span.start as usize..imp.span.end as usize];
            let semi = if orig_imp.trim_end().ends_with(';') { ";" } else { "" };
            let src_val = imp.source.value.as_str().unwrap_or("@shared/lib/date-utils");
            let new_imp = format!("import {{ {} }} from {quote}{src_val}{quote}{semi}", items.join(", "));
            v.edits.push(TextEdit {
                start: imp.span.start as usize + delta,
                end: imp.span.end as usize + delta,
                new_text: new_imp,
            });
        } else {
            let target_spec = date_utils_specifier_for_rel(rel);
            let spec_list = missing.join(", ");
            if let Some(end_pos) = last_import_end {
                v.edits.push(TextEdit {
                    start: end_pos + delta,
                    end: end_pos + delta,
                    new_text: format!("\nimport {{ {spec_list} }} from '{target_spec}';"),
                });
            } else {
                v.edits.push(TextEdit {
                    start: delta,
                    end: delta,
                    new_text: format!("import {{ {spec_list} }} from '{target_spec}';\n"),
                });
            }
        }
    }

    PlanResult { edits: v.edits, findings: v.findings, skipped: v.skipped }
}

fn plan_for_file(
    tx: TransformId,
    file_path: &Path,
    rel: &str,
    source_text: &str,
    mapping_entry: Option<&MappingEntry>,
) -> PlanResult {
    let (clean, delta) = strip_bom(source_text);
    let alloc = Allocator::default();
    let parsed = Parser::new(&alloc, clean, source_type_for_codemod(file_path)).parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return PlanResult {
            edits: Vec::new(),
            findings: Vec::new(),
            skipped: vec![json!({ "file": rel, "line": 1, "reason": "parse_diagnostics" })],
        };
    }
    match tx {
        TransformId::QueryInitialLoading => plan_query_initial_loading(rel, clean, delta, &parsed.program),
        TransformId::ZodGuid => plan_zod_guid(rel, clean, delta, &parsed.program),
        TransformId::LucideNamedImport => plan_lucide_named_import(rel, clean, delta, &parsed.program),
        TransformId::RouteSearchOptional => plan_route_search_optional(rel, clean, delta, &parsed.program),
        TransformId::ApplySortkeyMapping => plan_apply_sortkey_mapping(rel, clean, delta, &parsed.program, mapping_entry),
        TransformId::VietnamDateKey => plan_vietnam_date_key(rel, clean, delta, &parsed.program),
    }
}

// =========================================================================
// Scope collection & security checks
// =========================================================================

fn is_excluded_rel(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| matches!(*p, "node_modules" | "dist" | "bin" | "obj" | ".git")) {
        return true;
    }
    let base = *parts.last().unwrap_or(&"");
    if base == "routeTree.gen.ts" || base == "CHANGELOG.md" || rel == ".agent/SKILLS.md" {
        return true;
    }
    static TEST_SPEC_RE: OnceLock<Regex> = OnceLock::new();
    let test_spec_re = TEST_SPEC_RE.get_or_init(|| Regex::new(r"\.(?:test|spec)\.(?:ts|tsx|js|jsx|mjs)$").unwrap());
    if rel.starts_with("backend/tests/")
        || rel.contains("/__tests__/")
        || rel.contains("/Migrations/")
        || test_spec_re.is_match(base)
    {
        return true;
    }
    false
}

fn collect_scoped_files(target_root: &Path, raw_paths: &[String], exts: &[&str]) -> (Vec<ScopedFile>, Vec<(String, String, i32)>) {
    let mut files = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut errs: Vec<(String, String, i32)> = Vec::new();

    for raw in raw_paths {
        let joined = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            target_root.join(raw)
        };
        let norm = lexically_normalize(&joined);
        if !norm.starts_with(target_root) {
            errs.push((raw.clone(), "path_outside_target_root".to_string(), EXIT_POLICY_DENY));
            continue;
        }
        let Ok(lmeta) = fs::symlink_metadata(&joined) else {
            errs.push((raw.clone(), "path_not_found".to_string(), EXIT_INVALID_ARGS));
            continue;
        };
        let Ok(real) = fs::canonicalize(&joined) else {
            errs.push((raw.clone(), "broken_symlink".to_string(), EXIT_POLICY_DENY));
            continue;
        };
        if !real.starts_with(target_root) {
            let reason = if lmeta.file_type().is_symlink() {
                "symlink_escape_outside_root"
            } else {
                "path_outside_target_root"
            };
            errs.push((raw.clone(), reason.to_string(), EXIT_POLICY_DENY));
            continue;
        }

        if real.is_file() {
            let rel = to_posix_rel(target_root, &real);
            if is_excluded_rel(&rel) {
                errs.push((rel, "excluded_protected_or_test_path".to_string(), EXIT_POLICY_DENY));
                continue;
            }
            if exts.iter().any(|e| rel.ends_with(e)) && seen.insert(real.clone()) {
                files.push(ScopedFile { abs: real, rel });
            }
        } else if real.is_dir() {
            let walk = WalkBuilder::new(&real)
                .hidden(false)
                .git_ignore(false)
                .git_global(false)
                .git_exclude(false)
                .filter_entry(|e| {
                    if let Some(name) = e.file_name().to_str() {
                        if e.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                            return !matches!(name, "node_modules" | "dist" | "bin" | "obj" | ".git");
                        }
                    }
                    true
                })
                .build();
            for entry in walk.flatten() {
                let p = entry.path();
                let Ok(lm) = fs::symlink_metadata(p) else { continue; };
                if lm.file_type().is_symlink() {
                    match fs::canonicalize(p) {
                        Ok(r) if !r.starts_with(target_root) => {
                            errs.push((p.to_string_lossy().to_string(), "symlink_escape_outside_root".to_string(), EXIT_POLICY_DENY));
                            continue;
                        }
                        Err(_) => {
                            errs.push((p.to_string_lossy().to_string(), "broken_symlink".to_string(), EXIT_POLICY_DENY));
                            continue;
                        }
                        _ => {}
                    }
                }
                if !lm.file_type().is_file() && !(lm.file_type().is_symlink() && p.is_file()) {
                    continue;
                }
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !exts.iter().any(|e| name.ends_with(e)) {
                    continue;
                }
                let Ok(r) = fs::canonicalize(p) else { continue; };
                if !r.starts_with(target_root) {
                    errs.push((p.to_string_lossy().to_string(), "real_path_outside_root".to_string(), EXIT_POLICY_DENY));
                    continue;
                }
                let rel = to_posix_rel(target_root, &r);
                if is_excluded_rel(&rel) || !seen.insert(r.clone()) {
                    continue;
                }
                files.push(ScopedFile { abs: r, rel });
            }
        }
    }
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    (files, errs)
}

fn check_strict_registry(target_root: &Path) -> Result<(), String> {
    let reg_path = target_root.join(".agent/contracts/agent-registry.json");
    if !reg_path.exists() {
        return Err(format!("Fail-closed: thiếu {}", reg_path.display()));
    }
    let raw = fs::read_to_string(&reg_path).map_err(|e| format!("Fail-closed: lỗi đọc agent-registry.json: {e}"))?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|e| format!("Fail-closed: lỗi parse agent-registry.json: {e}"))?;
    let ok = parsed.get("version").is_some()
        && parsed.get("agents").and_then(|v| v.as_array()).is_some()
        && parsed.get("protected_config_paths").and_then(|v| v.as_array()).is_some();
    if !ok {
        return Err("Fail-closed: agent-registry.json sai cấu trúc".to_string());
    }
    Ok(())
}

fn run_batch_boundary_guard(target_root: &Path, items: &[(&Path, &str)]) -> Result<Vec<Option<String>>, String> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let opts = crate::guard::GuardOptions {
        root: Some(target_root.to_path_buf()),
        sandbox: false,
        ..Default::default()
    };
    let out = items
        .iter()
        .map(|(abs, txt)| {
            let chk = json!({
                "tool_name": "Write",
                "tool_input": {
                    "file_path": abs.to_string_lossy(),
                    "new_content": txt
                }
            });
            crate::guard::evaluate_boundary_checks(&[chk], &opts)
        })
        .collect();
    Ok(out)
}

fn emit_out(want_json: bool, want_diff: bool, payload: &Value, diffs: &[String], exit_code: i32) -> i32 {
    if want_json {
        println!("{}", serde_json::to_string_pretty(payload).unwrap());
    } else if let Some(err) = payload.get("error").and_then(|v| v.as_str()) {
        eprintln!("✖ {err}");
    } else {
        let status = payload["status"].as_str().unwrap_or("-");
        let tx = payload["scope"]["transform"].as_str().unwrap_or("-");
        let scanned = payload["scope"]["files_scanned"].as_u64().unwrap_or(0);
        let changes = payload["changes"].as_array().map(|a| a.len()).unwrap_or(0);
        let skipped = payload["skipped"].as_array().map(|a| a.len()).unwrap_or(0);
        println!("[{status}] transform={tx} files={scanned} changes={changes} skipped={skipped}");
        if let Some(arr) = payload["changes"].as_array() {
            for c in arr {
                let tag = if c["applied"].as_bool() == Some(true) { "[APPLIED]" } else { "[PREVIEW]" };
                println!("  {}: {} edit(s) {tag}", c["file"].as_str().unwrap_or(""), c["edits_count"]);
            }
        }
        if let Some(arr) = payload["skipped"].as_array() {
            for s in arr {
                let ln = s.get("line").and_then(|v| v.as_u64()).map(|n| n.to_string()).unwrap_or_else(|| "-".to_string());
                println!("  [skip] {}:{} ({})", s["file"].as_str().unwrap_or(""), ln, s["reason"].as_str().unwrap_or(""));
            }
        }
        if want_diff && !diffs.is_empty() {
            println!("\n{}", diffs.join("\n\n"));
        }
    }
    exit_code
}

pub fn run(args: &[String]) -> i32 {
    let want_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Cogain AST Codemod Runner (Rust oxc_parser, dry-run mặc định, fail-closed khi --apply)\n\nDùng:\n  cogain-fast codemod list [--json]\n  cogain-fast codemod preview --transform <id> --paths <p1,p2> [--root <dir>] [--mapping <file>] [--diff] [--json]\n  cogain-fast codemod apply   --transform <id> --paths <p1,p2> [--root <dir>] [--mapping <file>] [--json]"
        );
        return EXIT_OK;
    }

    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    if cmd == "verify-fixtures" {
        let mut r_arg: Option<String> = None;
        let mut idx = 1;
        while idx < args.len() {
            if args[idx] == "--root" && idx + 1 < args.len() {
                idx += 1;
                r_arg = Some(args[idx].clone());
            }
            idx += 1;
        }
        let root = match resolve_target_root(r_arg.as_deref()) {
            Ok(r) => r,
            Err((msg, code)) => {
                println!("{}", serde_json::to_string_pretty(&json!({ "status": "failed", "error": msg })).unwrap());
                return code;
            }
        };
        struct FixCase {
            tx: TransformId,
            file: &'static str,
            exact_changes: Option<usize>,
            min_changes: Option<usize>,
            min_findings: Option<usize>,
            min_skipped: Option<usize>,
        }
        let cases = [
            FixCase { tx: TransformId::QueryInitialLoading, file: ".agent/skills/codemod/fixtures/sample-table.fixture.tsx", exact_changes: None, min_changes: Some(1), min_findings: Some(2), min_skipped: None },
            FixCase { tx: TransformId::QueryInitialLoading, file: ".agent/skills/codemod/fixtures/ambiguous-table.fixture.tsx", exact_changes: Some(0), min_changes: None, min_findings: None, min_skipped: Some(4) },
            FixCase { tx: TransformId::ZodGuid, file: ".agent/skills/codemod/fixtures/zod-and-route.fixture.ts", exact_changes: Some(1), min_changes: None, min_findings: Some(2), min_skipped: Some(2) },
            FixCase { tx: TransformId::RouteSearchOptional, file: ".agent/skills/codemod/fixtures/zod-and-route.fixture.ts", exact_changes: Some(1), min_changes: None, min_findings: Some(1), min_skipped: Some(2) },
            FixCase { tx: TransformId::LucideNamedImport, file: ".agent/skills/codemod/fixtures/lucide-ns.fixture.tsx", exact_changes: Some(1), min_changes: None, min_findings: Some(1), min_skipped: None },
            FixCase { tx: TransformId::LucideNamedImport, file: ".agent/skills/codemod/fixtures/lucide-ns-collision.fixture.tsx", exact_changes: Some(0), min_changes: None, min_findings: None, min_skipped: Some(1) },
            FixCase { tx: TransformId::ApplySortkeyMapping, file: ".agent/skills/codemod/fixtures/sortkey-columns.fixture.ts", exact_changes: Some(1), min_changes: None, min_findings: Some(1), min_skipped: Some(1) },
        ];
        let fix_errs: Vec<String> = cases
            .par_iter()
            .filter_map(|c| {
                let abs = root.join(c.file);
                if !abs.exists() {
                    return Some(format!(".agent/skills/codemod: missing fixture '{}'", c.file));
                }
                let Ok(src) = fs::read_to_string(&abs) else {
                    return Some(format!("codemod fixture {}:{}: read failed", c.tx.as_str(), c.file));
                };
                let plan = plan_for_file(c.tx, &abs, c.file, &src, None);
                let changes_len = usize::from(!plan.edits.is_empty());
                if let Some(ex) = c.exact_changes {
                    if changes_len != ex {
                        return Some(format!("codemod fixture {}:{}: expected {} changes, got {}", c.tx.as_str(), c.file, ex, changes_len));
                    }
                }
                if let Some(mc) = c.min_changes {
                    if changes_len < mc {
                        return Some(format!("codemod fixture {}:{}: expected >={} changes, got {}", c.tx.as_str(), c.file, mc, changes_len));
                    }
                }
                if let Some(mf) = c.min_findings {
                    if plan.findings.len() < mf {
                        return Some(format!("codemod fixture {}:{}: expected >={} findings, got {}", c.tx.as_str(), c.file, mf, plan.findings.len()));
                    }
                }
                if let Some(ms) = c.min_skipped {
                    if plan.skipped.len() < ms {
                        return Some(format!("codemod fixture {}:{}: expected >={} skipped, got {}", c.tx.as_str(), c.file, ms, plan.skipped.len()));
                    }
                }
                None
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status": if fix_errs.is_empty() { "ok" } else { "failed" },
                "checked": cases.len(),
                "errors": fix_errs
            }))
            .unwrap()
        );
        return if fix_errs.is_empty() { EXIT_OK } else { EXIT_FAIL };
    }
    if !matches!(cmd, "list" | "preview" | "apply") {
        return emit_out(want_json, false, &json!({
            "schema_version": SCHEMA_VERSION,
            "status": "invalid_args",
            "error": format!("Subcommand không hợp lệ '{cmd}'. Chỉ hỗ trợ: list | preview | apply"),
            "scope": {},
            "findings": [],
            "changes": [],
            "skipped": [],
            "verification": { "status": "not_run" }
        }), &[], EXIT_INVALID_ARGS);
    }

    let mut transform_id: Option<String> = None;
    let mut paths: Vec<String> = Vec::new();
    let mut root_arg: Option<String> = None;
    let mut mapping: Option<String> = None;
    let mut diff = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--diff" => diff = true,
            "--transform" if i + 1 < args.len() => {
                i += 1;
                transform_id = Some(args[i].clone());
            }
            "--paths" if i + 1 < args.len() => {
                i += 1;
                for p in args[i].split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    paths.push(p.to_string());
                }
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--mapping" if i + 1 < args.len() => {
                i += 1;
                mapping = Some(args[i].clone());
            }
            other => {
                return emit_out(want_json, false, &json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "invalid_args",
                    "error": format!("Tham số không hợp lệ hoặc thiếu giá trị: {other}"),
                    "scope": {},
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }), &[], EXIT_INVALID_ARGS);
            }
        }
        i += 1;
    }

    let all_tx = [
        TransformId::QueryInitialLoading,
        TransformId::ZodGuid,
        TransformId::LucideNamedImport,
        TransformId::RouteSearchOptional,
        TransformId::ApplySortkeyMapping,
        TransformId::VietnamDateKey,
    ];
    if cmd == "list" {
        let items: Vec<Value> = all_tx.iter().map(|t| json!({
            "id": t.as_str(),
            "extensions": t.extensions(),
            "description": t.description(),
        })).collect();
        if want_json {
            return emit_out(true, false, &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "ok",
                "scope": { "mode": "list" },
                "findings": items,
                "changes": [],
                "skipped": [],
                "verification": { "status": "not_applicable" }
            }), &[], EXIT_OK);
        } else {
            for t in all_tx {
                println!("  {:<24} [{}] - {}", t.as_str(), t.extensions().join(", "), t.description());
            }
            return EXIT_OK;
        }
    }

    let Some(tx) = transform_id.as_deref().and_then(TransformId::from_str) else {
        return emit_out(want_json, false, &json!({
            "schema_version": SCHEMA_VERSION,
            "status": "invalid_args",
            "error": format!("Transform không hợp lệ '{}'. Dùng 'codemod list' để xem danh sách.", transform_id.as_deref().unwrap_or("")),
            "scope": {},
            "findings": [],
            "changes": [],
            "skipped": [],
            "verification": { "status": "not_run" }
        }), &[], EXIT_INVALID_ARGS);
    };

    if paths.is_empty() {
        return emit_out(want_json, false, &json!({
            "schema_version": SCHEMA_VERSION,
            "status": "invalid_args",
            "error": "Bắt buộc truyền --paths <path1,path2,...> (cấm quét ngầm không phạm vi).",
            "scope": { "transform": tx.as_str() },
            "findings": [],
            "changes": [],
            "skipped": [],
            "verification": { "status": "not_run" }
        }), &[], EXIT_INVALID_ARGS);
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            return emit_out(want_json, false, &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "invalid_args",
                "error": msg,
                "scope": {},
                "findings": [],
                "changes": [],
                "skipped": [],
                "verification": { "status": "not_run" }
            }), &[], code);
        }
    };

    let (files, scope_errs) = collect_scoped_files(&root, &paths, tx.extensions());
    if !scope_errs.is_empty() {
        let deny = scope_errs.iter().find(|e| e.2 == EXIT_POLICY_DENY).unwrap_or(&scope_errs[0]);
        let skipped: Vec<Value> = scope_errs.iter().map(|(p, r, c)| json!({ "path": p, "reason": r, "code": c })).collect();
        return emit_out(want_json, false, &json!({
            "schema_version": SCHEMA_VERSION,
            "status": if deny.2 == EXIT_POLICY_DENY { "blocked" } else { "failed" },
            "error": format!("{}: {}", deny.1, deny.0),
            "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str(), "paths": paths },
            "findings": [],
            "changes": [],
            "skipped": skipped,
            "verification": { "status": "not_run" }
        }), &[], deny.2);
    }

    let mapping_by_file: Option<HashMap<String, MappingEntry>> = if let Some(mpath) = &mapping {
        let abs = if Path::new(mpath).is_absolute() {
            PathBuf::from(mpath)
        } else {
            root.join(mpath)
        };
        if !abs.exists() {
            return emit_out(want_json, false, &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "invalid_args",
                "error": format!("Không tìm thấy tệp --mapping: {mpath}"),
                "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str() },
                "findings": [],
                "changes": [],
                "skipped": [],
                "verification": { "status": "not_run" }
            }), &[], EXIT_INVALID_ARGS);
        }
        let Ok(raw) = fs::read_to_string(&abs) else {
            return emit_out(want_json, false, &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "invalid_args",
                "error": "Không đọc được tệp --mapping",
                "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str() },
                "findings": [],
                "changes": [],
                "skipped": [],
                "verification": { "status": "not_run" }
            }), &[], EXIT_INVALID_ARGS);
        };
        let parsed: Result<MappingFile, _> = serde_json::from_str(&raw);
        match parsed {
            Ok(mf) if mf.schema_version == Some(1) => {
                let mut map = HashMap::new();
                for e in mf.entries {
                    map.insert(e.file.replace('\\', "/"), e);
                }
                Some(map)
            }
            _ => {
                return emit_out(want_json, false, &json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "invalid_args",
                    "error": "Tệp --mapping phải có { schema_version: 1, entries: [...] }",
                    "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str() },
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }), &[], EXIT_INVALID_ARGS);
            }
        }
    } else {
        None
    };

    if cmd == "apply" {
        if let Err(err) = check_strict_registry(&root) {
            return emit_out(want_json, false, &json!({
                "schema_version": SCHEMA_VERSION,
                "status": "blocked",
                "error": err,
                "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str() },
                "findings": [],
                "changes": [],
                "skipped": [],
                "verification": { "status": "blocked" }
            }), &[], EXIT_POLICY_DENY);
        }
    }

    // Check stale mapping hashes sequentially if mapping provided, then plan AST transforms in parallel via rayon.
    let mut source_cache: Vec<(ScopedFile, String, String, Option<MappingEntry>)> = Vec::with_capacity(files.len());
    let mut all_skipped: Vec<Value> = Vec::new();
    for f in &files {
        let Ok(src) = fs::read_to_string(&f.abs) else { continue; };
        let shash = sha256_hex(src.as_bytes());
        let mut mentry = None;
        if let Some(m) = &mapping_by_file {
            match m.get(&f.rel) {
                None => {
                    all_skipped.push(json!({ "file": f.rel, "line": 1, "reason": "excluded_by_mapping" }));
                    continue;
                }
                Some(entry) if entry.allow == Some(false) => {
                    all_skipped.push(json!({ "file": f.rel, "line": 1, "reason": "excluded_by_mapping" }));
                    continue;
                }
                Some(entry) => {
                    if let Some(exp) = &entry.sha256 {
                        if exp != &shash {
                            return emit_out(want_json, false, &json!({
                                "schema_version": SCHEMA_VERSION,
                                "status": "stale",
                                "error": format!("Source hash lệch --mapping tại {} (expected {}, actual {})", f.rel, exp, shash),
                                "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str(), "files_scanned": files.len() },
                                "findings": [],
                                "changes": [],
                                "skipped": all_skipped,
                                "verification": { "status": "stale" }
                            }), &[], EXIT_STALE);
                        }
                    }
                    mentry = Some(entry.clone());
                }
            }
        }
        source_cache.push((f.clone(), src, shash, mentry));
    }

    enum FileOutcome {
        NoChange(Vec<Value>),
        Skipped(Vec<Value>, Vec<Value>),
        Planned(PlannedWrite, Vec<Value>, Vec<Value>),
    }

    let outcomes: Vec<FileOutcome> = source_cache
        .par_iter()
        .map(|(f, src, bhash, mentry)| {
            let res = plan_for_file(tx, &f.abs, &f.rel, src, mentry.as_ref());
            if res.edits.is_empty() {
                return FileOutcome::NoChange(res.skipped);
            }
            let Ok(next_text) = apply_text_edits(src, &res.edits) else {
                let mut sk = res.skipped;
                sk.push(json!({ "file": f.rel, "line": 1, "reason": "edit_apply_overlap" }));
                return FileOutcome::Skipped(res.findings, sk);
            };
            if !verify_syntax(&f.abs, &next_text) {
                let mut sk = res.skipped;
                sk.push(json!({ "file": f.rel, "line": 1, "reason": "post_transform_syntax_error" }));
                return FileOutcome::Skipped(res.findings, sk);
            }
            let pass2 = plan_for_file(tx, &f.abs, &f.rel, &next_text, mentry.as_ref());
            if !pass2.edits.is_empty() {
                let mut sk = res.skipped;
                sk.push(json!({ "file": f.rel, "line": 1, "reason": "non_idempotent_transform" }));
                return FileOutcome::Skipped(res.findings, sk);
            }
            let ahash = sha256_hex(next_text.as_bytes());
            FileOutcome::Planned(
                PlannedWrite {
                    abs: f.abs.clone(),
                    rel: f.rel.clone(),
                    before_hash: bhash.clone(),
                    after_hash: ahash,
                    edits_count: res.edits.len(),
                    next_text,
                },
                res.findings,
                res.skipped,
            )
        })
        .collect();

    let mut all_findings = Vec::new();
    let mut planned = Vec::new();
    for out in outcomes {
        match out {
            FileOutcome::NoChange(sk) => all_skipped.extend(sk),
            FileOutcome::Skipped(fd, sk) => {
                all_findings.extend(fd);
                all_skipped.extend(sk);
            }
            FileOutcome::Planned(pw, fd, sk) => {
                planned.push(pw);
                all_findings.extend(fd);
                all_skipped.extend(sk);
            }
        }
    }

    // Check R1-R10 boundary rules in one batched call ONLY for files that have edits!
    let mut approved_planned = Vec::new();
    if !planned.is_empty() {
        let batch_reqs: Vec<(&Path, &str)> = planned.iter().map(|p| (p.abs.as_path(), p.next_text.as_str())).collect();
        match run_batch_boundary_guard(&root, &batch_reqs) {
            Err(err) => {
                if cmd == "apply" {
                    return emit_out(want_json, false, &json!({
                        "schema_version": SCHEMA_VERSION,
                        "status": "blocked",
                        "error": err,
                        "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str(), "files_scanned": files.len() },
                        "findings": all_findings,
                        "changes": [],
                        "skipped": all_skipped,
                        "verification": { "status": "blocked" }
                    }), &[], EXIT_POLICY_DENY);
                }
                approved_planned = planned;
            }
            Ok(verdicts) => {
                for (pw, deny_opt) in planned.into_iter().zip(verdicts.into_iter()) {
                    if let Some(deny) = deny_opt {
                        if cmd == "apply" {
                            return emit_out(want_json, false, &json!({
                                "schema_version": SCHEMA_VERSION,
                                "status": "blocked",
                                "error": deny,
                                "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str(), "files_scanned": files.len() },
                                "findings": all_findings,
                                "changes": [],
                                "skipped": all_skipped,
                                "verification": { "status": "blocked" }
                            }), &[], EXIT_POLICY_DENY);
                        }
                        all_skipped.push(json!({ "file": pw.rel, "line": 1, "reason": format!("boundary_guard_preview_deny: {deny}") }));
                    } else {
                        approved_planned.push(pw);
                    }
                }
            }
        }
    }

    let mut diffs = Vec::new();
    let mut changes = Vec::new();
    if cmd == "apply" {
        for item in &approved_planned {
            let parent = item.abs.parent().unwrap_or(&root);
            let tmp = parent.join(format!(".codemod-{}-{}.tmp", std::process::id(), item.rel.replace('/', "_")));
            let prev_mode = fs::metadata(&item.abs).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o644);
            if let Err(e) = (|| -> Result<(), String> {
                fs::write(&tmp, &item.next_text).map_err(|e| e.to_string())?;
                fs::set_permissions(&tmp, fs::Permissions::from_mode(prev_mode)).map_err(|e| e.to_string())?;
                fs::rename(&tmp, &item.abs).map_err(|e| e.to_string())?;
                Ok(())
            })() {
                let _ = fs::remove_file(&tmp);
                return emit_out(want_json, diff, &json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "failed",
                    "error": format!("Ghi tệp thất bại tại {}: {e}", item.rel),
                    "scope": { "target_root": root.to_string_lossy(), "transform": tx.as_str(), "files_scanned": files.len() },
                    "findings": all_findings,
                    "changes": changes,
                    "skipped": all_skipped,
                    "verification": { "status": "partial_failure" }
                }), &diffs, EXIT_FAIL);
            }
            changes.push(json!({
                "file": item.rel,
                "edits_count": item.edits_count,
                "before_sha256": item.before_hash,
                "after_sha256": item.after_hash,
                "applied": true,
            }));
        }
    } else {
        for item in &approved_planned {
            let before_src = fs::read_to_string(&item.abs).unwrap_or_default();
            let dtext = build_unified_diff(&item.rel, &before_src, &item.next_text);
            if diff && !dtext.is_empty() {
                diffs.push(dtext.clone());
            }
            changes.push(json!({
                "file": item.rel,
                "edits_count": item.edits_count,
                "before_sha256": item.before_hash,
                "after_sha256": item.after_hash,
                "applied": false,
                "diff": if diff { Value::String(dtext) } else { Value::Null },
            }));
        }
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": if cmd == "apply" { "applied" } else { "planned" },
        "scope": {
            "target_root": root.to_string_lossy(),
            "transform": tx.as_str(),
            "paths": paths,
            "files_scanned": files.len(),
            "engine": "rust-oxc-0.161",
        },
        "findings": all_findings,
        "changes": changes,
        "skipped": all_skipped,
        "verification": {
            "status": if cmd == "apply" { "verified_syntax_and_idempotence" } else { "preview_only" }
        }
    });
    emit_out(want_json, diff, &payload, &diffs, EXIT_OK)
}

#[cfg(test)]
mod vietnam_date_key_tests {
    use super::*;
    use std::path::Path;

    fn apply_plan(rel: &str, src: &str) -> String {
        let p = Path::new(rel);
        let res = plan_for_file(TransformId::VietnamDateKey, p, rel, src, None);
        if res.edits.is_empty() {
            return src.to_string();
        }
        apply_text_edits(src, &res.edits).expect("valid edits")
    }

    #[test]
    fn vietnam_date_key_rewrites_slice_and_split_idempotently() {
        let src = "import { z } from 'zod';\nexport const f = (d: Date) => [d.toISOString().slice(0, 10), new Date().toISOString().split('T')[0], new Date().toISOString().split(`T`)[0], d.toISOString().slice(0, 16)];\n";
        let out1 = apply_plan("frontend/bizdoc/src/sample.ts", src);
        assert!(out1.contains("import { toVietnamDateKey, toVietnamDateTimeInput } from '@shared/lib/date-utils';"));
        assert!(out1.contains("[toVietnamDateKey(d), toVietnamDateKey(new Date()), toVietnamDateKey(new Date()), toVietnamDateTimeInput(d)]"));
        // Idempotent second pass
        let res2 = plan_for_file(TransformId::VietnamDateKey, Path::new("frontend/bizdoc/src/sample.ts"), "frontend/bizdoc/src/sample.ts", &out1, None);
        assert!(res2.edits.is_empty());

        // Relative import inside frontend/shared/**
        let out_shared = apply_plan("frontend/shared/components/foo/bar.tsx", "import React from 'react';\nconst x = new Date().toISOString().slice(0, 10);\n");
        assert!(out_shared.contains("import { toVietnamDateKey } from '../../lib/date-utils';"));

        // App-local @/lib/date-utils must NOT be confused with @shared/lib/date-utils
        let out_app_alias = apply_plan("frontend/bizdoc/src/page.tsx", "import { formatLocalDate } from '@/lib/date-utils';\nconst x = new Date().toISOString().split('T')[0];\n");
        assert!(out_app_alias.contains("import { formatLocalDate } from '@/lib/date-utils';"));
        assert!(out_app_alias.contains("import { toVietnamDateKey } from '@shared/lib/date-utils';"));
    }
}

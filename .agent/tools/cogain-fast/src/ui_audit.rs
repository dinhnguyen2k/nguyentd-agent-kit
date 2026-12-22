use crate::common::{
    byte_offset_to_line_col, collect_files, resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_OK,
    EXIT_POLICY_DENY,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    BinaryOperator, Expression, ImportDeclarationSpecifier, JSXAttributeItem, JSXAttributeName,
    JSXAttributeValue, JSXElement, JSXElementName, JSXExpression, JSXOpeningElement, ObjectProperty,
    Program, PropertyKey, Statement, VariableDeclarator,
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

/// Ghi nhận biểu thức có truy cập `.code`/`.name` (vd `item.code`, `x.employee?.name`).
struct CodeNameMemberCollector {
    has_code: bool,
    has_name: bool,
}

impl<'a> Visit<'a> for CodeNameMemberCollector {
    fn visit_static_member_expression(&mut self, it: &oxc_ast::ast::StaticMemberExpression<'a>) {
        match it.property.name.as_str() {
            "code" | "Code" => self.has_code = true,
            "name" | "Name" => self.has_name = true,
            _ => {}
        }
        walk::walk_static_member_expression(self, it);
    }
}

/// Luật `combobox-code-name-label`: option tự ghép mã và tên vào `label` trong khi Combobox đã tự hiển thị mã.
struct CodeNameLabelVisitor<'a> {
    rel: &'a str,
    code: &'a str,
    findings: Vec<UiFinding>,
}

impl<'a> Visit<'a> for CodeNameLabelVisitor<'a> {
    fn visit_object_property(&mut self, property: &ObjectProperty<'a>) {
        let is_label = matches!(&property.key, PropertyKey::StaticIdentifier(id) if id.name == "label");
        let is_concat = match &property.value {
            Expression::TemplateLiteral(_) => true,
            Expression::BinaryExpression(b) => b.operator == BinaryOperator::Addition,
            _ => false,
        };
        if is_label && is_concat {
            let mut members = CodeNameMemberCollector { has_code: false, has_name: false };
            members.visit_expression(&property.value);
            if members.has_code && members.has_name {
                let start = property.span.start as usize;
                let (line, _) = byte_offset_to_line_col(self.code, start);
                self.findings.push(UiFinding {
                    rule_id: "combobox-code-name-label",
                    severity: "warning",
                    confidence: "confirmed",
                    file: self.rel.to_string(),
                    line,
                    message: "Combobox/LazyCombobox đã tự hiển thị mã (showCode); label chỉ để tên, truyền mã qua `code` hoặc dùng `toCodeNameOption` (@shared/lib/code-name-option). Giữ ghép chỉ khi dùng CustomSelect/TreeSelect hoặc showCode={false}.".to_string(),
                    evidence: self.code[start..property.span.end as usize].chars().take(180).collect(),
                });
            }
        }
        walk::walk_object_property(self, property);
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

#[derive(Clone)]
struct JsxAncestorInfo {
    tag: String,
    is_card_or_border: bool,
    is_scroll: bool,
    is_interactive: bool,
    is_dialog_content: bool,
    is_sheet_header: bool,
    is_dialog_header: bool,
    dialog_hide_close: bool,
    is_svg: bool,
}

struct InteractiveChildDetector {
    has_input: bool,
    has_skeleton: bool,
}

impl<'a> Visit<'a> for InteractiveChildDetector {
    fn visit_jsx_opening_element(&mut self, el: &JSXOpeningElement<'a>) {
        let tag = match &el.name {
            JSXElementName::Identifier(id) => id.name.as_str(),
            JSXElementName::IdentifierReference(id) => id.name.as_str(),
            JSXElementName::MemberExpression(m) => m.property.name.as_str(),
            _ => "",
        };
        if matches!(
            tag,
            "Input"
                | "NumericInput"
                | "Textarea"
                | "CustomSelect"
                | "Select"
                | "Combobox"
                | "LazyCombobox"
                | "Checkbox"
                | "Switch"
                | "DatePicker"
                | "input"
                | "select"
                | "textarea"
        ) {
            self.has_input = true;
        }
        if tag.contains("Skeleton") {
            self.has_skeleton = true;
        }
        walk::walk_jsx_opening_element(self, el);
    }
}

struct BusyDirtySignalCollector {
    in_import: bool,
    has_signal: bool,
}

impl<'a> Visit<'a> for BusyDirtySignalCollector {
    fn visit_import_declaration(&mut self, _it: &oxc_ast::ast::ImportDeclaration<'a>) {
        let prev = self.in_import;
        self.in_import = true;
        walk::walk_import_declaration(self, _it);
        self.in_import = prev;
    }
    fn visit_binding_identifier(&mut self, it: &oxc_ast::ast::BindingIdentifier<'a>) {
        if !self.in_import
            && matches!(
                it.name.as_str(),
                "isPending" | "isDirty" | "isSubmitting" | "loading" | "isSaving" | "isUploading" | "isBusy"
            )
        {
            self.has_signal = true;
        }
    }
    fn visit_identifier_reference(&mut self, it: &oxc_ast::ast::IdentifierReference<'a>) {
        if !self.in_import
            && matches!(
                it.name.as_str(),
                "isPending" | "isDirty" | "isSubmitting" | "loading" | "isSaving" | "isUploading" | "isBusy"
            )
        {
            self.has_signal = true;
        }
    }
    fn visit_static_member_expression(&mut self, it: &oxc_ast::ast::StaticMemberExpression<'a>) {
        if !self.in_import
            && matches!(
                it.property.name.as_str(),
                "isPending" | "isDirty" | "isSubmitting" | "loading" | "isSaving" | "isUploading" | "isBusy"
            )
        {
            self.has_signal = true;
        }
        walk::walk_static_member_expression(self, it);
    }
}

struct NavigateSearchDetector {
    found_byte: Option<usize>,
}

impl<'a> Visit<'a> for NavigateSearchDetector {
    fn visit_call_expression(&mut self, it: &oxc_ast::ast::CallExpression<'a>) {
        if self.found_byte.is_some() {
            return;
        }
        let is_navigate = match &it.callee {
            Expression::Identifier(id) => id.name.as_str() == "navigate",
            Expression::StaticMemberExpression(m) => m.property.name.as_str() == "navigate",
            _ => false,
        };
        if is_navigate {
            if let Some(arg0) = it.arguments.first().and_then(|a| a.as_expression()) {
                if let Expression::ObjectExpression(obj) = arg0 {
                    let has_search = obj.properties.iter().any(|p| {
                        matches!(
                            p,
                            oxc_ast::ast::ObjectPropertyKind::ObjectProperty(op)
                                if matches!(&op.key, PropertyKey::StaticIdentifier(id) if id.name == "search")
                        )
                    });
                    if has_search {
                        self.found_byte = Some(it.span.start as usize);
                        return;
                    }
                }
            }
        }
        walk::walk_call_expression(self, it);
    }
}

fn is_generic_cta_text(raw: &str) -> bool {
    matches!(
        raw.trim().to_lowercase().as_str(),
        "xác nhận" | "ok" | "lưu" | "confirm" | "save" | "đồng ý" | "yes"
    )
}

fn expr_is_generic_cta(src: &str, expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::StringLiteral(sl) => sl
            .value
            .as_str()
            .filter(|s| is_generic_cta_text(s))
            .map(String::from),
        Expression::TemplateLiteral(tl) if tl.expressions.is_empty() && tl.quasis.len() == 1 => {
            let raw = src[tl.span.start as usize..tl.span.end as usize].trim_matches('`');
            is_generic_cta_text(raw).then(|| raw.to_string())
        }
        Expression::CallExpression(call) => {
            let is_t = matches!(&call.callee, Expression::Identifier(id) if id.name.as_str() == "t");
            if is_t && call.arguments.len() >= 2 {
                if let Some(Expression::StringLiteral(fb)) = call.arguments[1].as_expression() {
                    return fb
                        .value
                        .as_str()
                        .filter(|s| is_generic_cta_text(s))
                        .map(String::from);
                }
            }
            None
        }
        _ => None,
    }
}

fn is_unprefixed_large_dialog_max_w(tok: &str) -> bool {
    if tok.contains(':') || tok.ends_with('!') || tok.starts_with('!') {
        return false;
    }
    if matches!(
        tok,
        "max-w-xl"
            | "max-w-2xl"
            | "max-w-3xl"
            | "max-w-4xl"
            | "max-w-5xl"
            | "max-w-6xl"
            | "max-w-7xl"
            | "max-w-full"
    ) || tok.starts_with("max-w-screen-")
    {
        return true;
    }
    if let Some(inner) = tok.strip_prefix("max-w-[").and_then(|s| s.strip_suffix(']')) {
        let low = inner.to_ascii_lowercase();
        if let Some(px) = low.strip_suffix("px").and_then(|n| n.parse::<f64>().ok()) {
            return px > 512.0;
        }
        if let Some(rem) = low.strip_suffix("rem").and_then(|n| n.parse::<f64>().ok()) {
            return rem > 32.0;
        }
        if low.ends_with("vw") || low.ends_with("dvw") || low.ends_with('%') {
            return true;
        }
    }
    false
}

struct UiAstVisitor<'a> {
    src: &'a str,
    rel: &'a str,
    is_react_pdf: bool,
    is_shared: bool,
    has_busy_or_dirty_signal: bool,
    resizable_tables: HashSet<String>,
    fetching_tables: HashSet<String>,
    tags_used: HashSet<String>,
    field_array_vars: HashSet<String>,
    field_array_replace_fns: HashSet<String>,
    parent_component_depth: usize,
    fn_name_stack: Vec<String>,
    jsx_stack: Vec<JsxAncestorInfo>,
    component_use_state_counts: Vec<usize>,
    in_import: bool,
    in_jsx_attr: bool,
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

    fn check_color_and_slop_literals(&mut self, text: &str, byte_pos: usize, allow_slop: bool) {
        if self.is_react_pdf || self.is_shared {
            return;
        }
        if self.jsx_stack.iter().any(|a| a.is_svg) {
            return;
        }
        static TW_COLOR_RE: OnceLock<Regex> = OnceLock::new();
        static LIT_COLOR_RE: OnceLock<Regex> = OnceLock::new();
        static SLOP_RE: OnceLock<Regex> = OnceLock::new();
        let tw_re = TW_COLOR_RE.get_or_init(|| {
            Regex::new(r"\b(?:bg|text|border|ring|from|via|to|fill|stroke)-(?:(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)-\d{2,3}|white|black)(?:/\d{1,3})?\b").unwrap()
        });
        let lit_re = LIT_COLOR_RE.get_or_init(|| {
            Regex::new(r"(?:#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\([^)]+\))").unwrap()
        });

        let mut seen_tw = Vec::new();
        for m in tw_re.find_iter(text) {
            let s = m.as_str().to_string();
            if !seen_tw.contains(&s) {
                seen_tw.push(s);
            }
        }
        if !seen_tw.is_empty() {
            let sample = seen_tw.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
            self.add(
                "palette-hardcoded-color",
                "warning",
                "heuristic",
                byte_pos,
                format!("Chứa màu Tailwind cứng ({sample}); ưu tiên token semantic (--primary, --destructive, --muted-foreground, --border)."),
                text,
            );
        } else {
            let mut seen_lit = Vec::new();
            for m in lit_re.find_iter(text) {
                let s = m.as_str().to_string();
                if !seen_lit.contains(&s) {
                    seen_lit.push(s);
                }
            }
            if !seen_lit.is_empty() {
                let sample = seen_lit.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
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

        if allow_slop {
            let slop_re = SLOP_RE.get_or_init(|| {
                Regex::new(r"(?:\bbg-gradient-to-(?:r|l|t|b|tr|tl|br|bl)\b|\banimate-bounce\b|\bshadow-2xl\b|\bshadow-\[|\brounded-\[|\bw-2\s+h-2\s+rounded-full\b)").unwrap()
            });
            if let Some(m) = slop_re.find(text) {
                self.add(
                    "ai-slop-decorative-chrome",
                    "warning",
                    "heuristic",
                    byte_pos,
                    format!("Chứa class trang trí dư thừa kiểu AI slop ('{}'); dùng surface chuẩn và độ sâu tối giản của Cogain.", m.as_str()),
                    text,
                );
            }
        }
    }
}

fn is_pascal_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn jsx_tag_name(el: &JSXOpeningElement<'_>) -> String {
    match &el.name {
        JSXElementName::Identifier(id) => id.name.as_str().to_string(),
        JSXElementName::IdentifierReference(id) => id.name.as_str().to_string(),
        JSXElementName::MemberExpression(m) => m.property.name.as_str().to_string(),
        _ => String::new(),
    }
}

fn collect_attr_strings<'a>(src: &'a str, attr: &JSXAttributeItem<'a>) -> Vec<(usize, String)> {
    let JSXAttributeItem::Attribute(a) = attr else {
        return Vec::new();
    };
    match &a.value {
        Some(JSXAttributeValue::StringLiteral(sl)) => sl
            .value
            .as_str()
            .map(|s| vec![(sl.span.start as usize, s.to_string())])
            .unwrap_or_default(),
        Some(JSXAttributeValue::ExpressionContainer(ec)) => {
            if matches!(ec.expression, JSXExpression::EmptyExpression(_)) {
                Vec::new()
            } else {
                let mut col = StringLiteralCollector {
                    src,
                    hits: Vec::new(),
                };
                col.visit_jsx_attribute_item(attr);
                col.hits
            }
        }
        _ => Vec::new(),
    }
}

impl<'a> Visit<'a> for UiAstVisitor<'a> {
    fn visit_import_declaration(&mut self, it: &oxc_ast::ast::ImportDeclaration<'a>) {
        self.in_import = true;
        walk::walk_import_declaration(self, it);
        self.in_import = false;
    }

    fn visit_string_literal(&mut self, it: &oxc_ast::ast::StringLiteral<'a>) {
        if !self.in_import && !self.in_jsx_attr {
            if let Some(val) = it.value.as_str() {
                if val.contains('-') || val.starts_with('#') || val.contains("rgb(") || val.contains("oklch(") {
                    self.check_color_and_slop_literals(val, it.span.start as usize, false);
                }
            }
        }
    }

    fn visit_call_expression(&mut self, it: &oxc_ast::ast::CallExpression<'a>) {
        if let Expression::Identifier(id) = &it.callee {
            let cname = id.name.as_str();
            if cname == "useState" {
                if let Some(last) = self.component_use_state_counts.last_mut() {
                    *last += 1;
                }
            } else if cname == "useEffect" && it.arguments.len() >= 2 {
                if let Some(Expression::ArrayExpression(arr)) = it.arguments[1].as_expression() {
                    if arr.elements.is_empty() {
                        if let Some(cb) = it.arguments[0].as_expression() {
                            let mut det = NavigateSearchDetector { found_byte: None };
                            det.visit_expression(cb);
                            if let Some(pos) = det.found_byte {
                                let ev = &self.src[pos..it.span.end as usize];
                                self.add(
                                    "mount-effect-url-overwrite",
                                    "broken",
                                    "confirmed",
                                    pos,
                                    "Không gọi `navigate({ search: ... })` trong `useEffect(..., [])` khi mount: làm ghi đè query param URL khi người dùng mở link hoặc bấm F5.".to_string(),
                                    ev,
                                );
                            }
                        }
                    }
                }
            } else if self.field_array_replace_fns.contains(cname) {
                let ev = &self.src[it.span.start as usize..it.span.end as usize];
                self.add(
                    "field-array-replace-in-form",
                    "warning",
                    "confirmed",
                    it.span.start as usize,
                    format!("Gọi `{cname}(...)` từ `useFieldArray` sẽ hủy và dựng lại toàn bộ DOM dòng bảng (mất focus, reset state/dropdown). Dùng `append`/`insert`/`remove` hoặc `form.reset` có kiểm soát."),
                    ev,
                );
            }
        } else if let Expression::StaticMemberExpression(m) = &it.callee {
            if m.property.name.as_str() == "useEffect" && it.arguments.len() >= 2 {
                if let Some(Expression::ArrayExpression(arr)) = it.arguments[1].as_expression() {
                    if arr.elements.is_empty() {
                        if let Some(cb) = it.arguments[0].as_expression() {
                            let mut det = NavigateSearchDetector { found_byte: None };
                            det.visit_expression(cb);
                            if let Some(pos) = det.found_byte {
                                let ev = &self.src[pos..it.span.end as usize];
                                self.add(
                                    "mount-effect-url-overwrite",
                                    "broken",
                                    "confirmed",
                                    pos,
                                    "Không gọi `navigate({ search: ... })` trong `useEffect(..., [])` khi mount: làm ghi đè query param URL khi người dùng mở link hoặc bấm F5.".to_string(),
                                    ev,
                                );
                            }
                        }
                    }
                }
            } else if m.property.name.as_str() == "replace" {
                let is_fa_obj = match &m.object {
                    Expression::Identifier(id) => self.field_array_vars.contains(id.name.as_str()),
                    Expression::CallExpression(c) => matches!(&c.callee, Expression::Identifier(id) if id.name.as_str() == "useFieldArray"),
                    _ => false,
                };
                if is_fa_obj {
                    let ev = &self.src[it.span.start as usize..it.span.end as usize];
                    self.add(
                        "field-array-replace-in-form",
                        "warning",
                        "confirmed",
                        it.span.start as usize,
                        "Gọi `.replace(...)` trên kết quả `useFieldArray` sẽ hủy và dựng lại toàn bộ DOM dòng bảng (mất focus, reset state). Dùng `append`/`insert`/`remove` hoặc cập nhật từng dòng.".to_string(),
                        ev,
                    );
                }
            }
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let Some(Expression::CallExpression(call)) = it.init.as_ref() {
            let is_use_field_array = matches!(&call.callee, Expression::Identifier(id) if id.name.as_str() == "useFieldArray");
            if is_use_field_array {
                match &it.id {
                    oxc_ast::ast::BindingPattern::BindingIdentifier(bi) => {
                        self.field_array_vars.insert(bi.name.as_str().to_string());
                    }
                    oxc_ast::ast::BindingPattern::ObjectPattern(obj) => {
                        for prop in &obj.properties {
                            let is_replace_key = matches!(&prop.key, PropertyKey::StaticIdentifier(k) if k.name == "replace");
                            if is_replace_key {
                                if let oxc_ast::ast::BindingPattern::BindingIdentifier(bi) = &prop.value {
                                    self.field_array_replace_fns.insert(bi.name.as_str().to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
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
                    self.component_use_state_counts.push(0);
                    entered_component = true;
                }
            }
        }
        walk::walk_function(self, it, flags);
        if entered_component {
            self.parent_component_depth -= 1;
            if let Some(cnt) = self.component_use_state_counts.pop() {
                if !self.is_shared && cnt > 10 {
                    self.add(
                        "god-component-size",
                        "warning",
                        "heuristic",
                        it.span.start as usize,
                        format!("Component '{fn_name}' có {cnt} useState (> 10); nên gom về RHF/reducer hoặc tách sub-component."),
                        &fn_name,
                    );
                }
            }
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
                self.component_use_state_counts.push(0);
                entered_component = true;
            }
        }
        walk::walk_arrow_function_expression(self, it);
        if entered_component {
            self.parent_component_depth -= 1;
            if let Some(cnt) = self.component_use_state_counts.pop() {
                if !self.is_shared && cnt > 10 {
                    self.add(
                        "god-component-size",
                        "warning",
                        "heuristic",
                        it.span.start as usize,
                        format!("Component '{fn_name}' có {cnt} useState (> 10); nên gom về RHF/reducer hoặc tách sub-component."),
                        &fn_name,
                    );
                }
            }
        }
    }

    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        static SVG_GEOM_RE: OnceLock<Regex> = OnceLock::new();
        static IDX_KEY_RE: OnceLock<Regex> = OnceLock::new();
        let el = &it.opening_element;
        let tag_name = jsx_tag_name(el);
        let svg_re = SVG_GEOM_RE.get_or_init(|| {
            Regex::new(r"(?i)^(?:svg|path|rect|circle|ellipse|line|polygon|polyline|stop|linearGradient|radialGradient)$").unwrap()
        });
        let is_svg = svg_re.is_match(&tag_name);

        let mut class_texts = Vec::new();
        let mut dialog_hide_close = false;
        let mut key_is_index = false;
        for item in &el.attributes {
            let JSXAttributeItem::Attribute(attr) = item else { continue };
            let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
            let aname = attr_id.name.as_str();
            if aname == "className" {
                for (_, t) in collect_attr_strings(self.src, item) {
                    class_texts.push(t);
                }
            } else if aname == "showCloseButton" {
                if let Some(JSXAttributeValue::ExpressionContainer(ec)) = &attr.value {
                    let txt = self.src[ec.span.start as usize..ec.span.end as usize]
                        .trim_matches(|c| c == '{' || c == '}')
                        .trim();
                    if txt == "false" {
                        dialog_hide_close = true;
                    }
                }
            } else if aname == "key" {
                if let Some(JSXAttributeValue::ExpressionContainer(ec)) = &attr.value {
                    let txt = self.src[ec.span.start as usize..ec.span.end as usize]
                        .trim_matches(|c| c == '{' || c == '}')
                        .trim();
                    let k_re = IDX_KEY_RE.get_or_init(|| Regex::new(r"^(?:idx|index|i)$").unwrap());
                    if k_re.is_match(txt) {
                        key_is_index = true;
                    }
                }
            }
        }

        let joined_cls = class_texts.join(" ");
        let has_border = joined_cls.split_whitespace().any(|t| t == "border" || t.starts_with("border-"));
        let has_rounded_or_surface = joined_cls.split_whitespace().any(|t| {
            t.starts_with("rounded-") || t == "bg-card" || t.starts_with("shadow-")
        });
        let is_card_or_border = tag_name == "Card" || (has_border && has_rounded_or_surface);
        let is_scroll = tag_name == "ScrollArea"
            || tag_name == "DialogBody"
            || joined_cls.split_whitespace().any(|t| t == "overflow-y-auto" || t == "overflow-auto");
        let is_interactive = matches!(tag_name.as_str(), "button" | "Button" | "a" | "Checkbox");

        if !self.is_shared && !self.is_react_pdf {
            if is_interactive {
                if let Some(anc) = self.jsx_stack.iter().rev().find(|a| a.is_interactive) {
                    let conflict = (tag_name == "a" && anc.tag == "a")
                        || ((tag_name == "button" || tag_name == "Button")
                            && matches!(anc.tag.as_str(), "button" | "Button" | "a"))
                        || (tag_name == "Checkbox"
                            && matches!(anc.tag.as_str(), "button" | "Button" | "a"));
                    if conflict {
                        self.add(
                            "nested-interactive-element",
                            "broken",
                            "confirmed",
                            el.span.start as usize,
                            format!("Lồng thẻ tương tác <{tag_name}> bên trong <{}>; vi phạm HTML5 và gây lỗi focus/click.", anc.tag),
                            &tag_name,
                        );
                    }
                }
            }

            if tag_name == "Dialog"
                && self.jsx_stack.iter().any(|a| a.is_dialog_content)
            {
                self.add(
                    "dialog-inside-dialog",
                    "broken",
                    "confirmed",
                    el.span.start as usize,
                    "Mở <Dialog> lồng bên trong <DialogContent>; dùng Sheet/Tabs/Tooltip hoặc đóng dialog cha thay vì xếp chồng modal.".to_string(),
                    &tag_name,
                );
            }

            if tag_name == "SheetClose" && self.jsx_stack.iter().any(|a| a.is_sheet_header) {
                self.add(
                    "duplicate-overlay-close",
                    "broken",
                    "confirmed",
                    el.span.start as usize,
                    "<SheetContent> đã tự render nút đóng; không thêm <SheetClose> thứ hai trong <SheetHeader>.".to_string(),
                    &tag_name,
                );
            }
            if tag_name == "DialogClose"
                && self.jsx_stack.iter().any(|a| a.is_dialog_header)
                && self
                    .jsx_stack
                    .iter()
                    .rev()
                    .find(|a| a.is_dialog_content)
                    .is_some_and(|a| !a.dialog_hide_close)
            {
                self.add(
                    "duplicate-overlay-close",
                    "broken",
                    "confirmed",
                    el.span.start as usize,
                    "<DialogContent> mặc định đã có nút đóng; tắt showCloseButton={false} hoặc bỏ <DialogClose> trong <DialogHeader>.".to_string(),
                    &tag_name,
                );
            }

            if tag_name == "Card" && self.jsx_stack.iter().any(|a| a.tag == "Card") {
                self.add(
                    "excessive-border-nesting",
                    "warning",
                    "heuristic",
                    el.span.start as usize,
                    "Lồng <Card> bên trong <Card>; hãy làm phẳng thành FormSection/Separator.".to_string(),
                    &tag_name,
                );
            } else if is_card_or_border {
                let border_depth = self.jsx_stack.iter().filter(|a| a.is_card_or_border).count() + 1;
                if border_depth >= 3 {
                    self.add(
                        "excessive-border-nesting",
                        "warning",
                        "heuristic",
                        el.span.start as usize,
                        format!("Lồng quá {border_depth} lớp khung viền/bo góc; làm phẳng cấu trúc nhóm trường."),
                        &joined_cls,
                    );
                }
            }

            if is_scroll && tag_name != "DialogBody" && self.jsx_stack.iter().any(|a| a.is_scroll) {
                self.add(
                    "nested-scroll-container",
                    "warning",
                    "heuristic",
                    el.span.start as usize,
                    "Vùng cuộn lồng nhau (ScrollArea/overflow-y-auto nằm trong vùng cuộn khác); dễ kẹt thao tác cuộn.".to_string(),
                    &tag_name,
                );
            }
            if matches!(tag_name.as_str(), "CustomTable" | "ResizableWrapTable" | "MasterDetailLayout")
                && self.jsx_stack.iter().any(|a| a.is_scroll && a.tag != "DialogBody")
            {
                self.add(
                    "nested-scroll-container",
                    "warning",
                    "heuristic",
                    el.span.start as usize,
                    format!("<{tag_name}> tự quản lý thanh cuộn riêng; không bọc bên ngoài bằng overflow-y-auto/ScrollArea."),
                    &tag_name,
                );
            }

            if key_is_index {
                let mut det = InteractiveChildDetector {
                    has_input: false,
                    has_skeleton: false,
                };
                det.visit_jsx_element(it);
                if det.has_input && !det.has_skeleton {
                    self.add(
                        "array-index-as-key-input",
                        "warning",
                        "heuristic",
                        el.span.start as usize,
                        "Dùng chỉ số mảng (key={idx/index}) cho dòng có ô nhập liệu; sẽ lệch state/focus khi thêm/xóa dòng (dùng field.id hoặc khóa ổn định).".to_string(),
                        &tag_name,
                    );
                }
            }
        }

        let info = JsxAncestorInfo {
            is_dialog_content: tag_name == "DialogContent",
            is_sheet_header: tag_name == "SheetHeader",
            is_dialog_header: tag_name == "DialogHeader",
            dialog_hide_close,
            tag: tag_name,
            is_card_or_border,
            is_scroll,
            is_interactive,
            is_svg,
        };
        self.jsx_stack.push(info);
        walk::walk_jsx_element(self, it);
        self.jsx_stack.pop();
    }

    fn visit_jsx_opening_element(&mut self, el: &JSXOpeningElement<'a>) {
        static SVG_GEOM_RE: OnceLock<Regex> = OnceLock::new();
        static IS_FETCHING_WORD_RE: OnceLock<Regex> = OnceLock::new();
        static NEGATE_GUARD_RE: OnceLock<Regex> = OnceLock::new();
        static LOADING_AND_RE: OnceLock<Regex> = OnceLock::new();

        let tag_name = jsx_tag_name(el);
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
                            "`ResizableWrapTable` prop `footer=` hiện render `<tfoot>` nằm ngoài `</table>` (`resizable-wrap-table.tsx:1602`). Tránh dùng ở mã mới; dùng `CustomTable enableFooter` hoặc summary ngoài bảng.".to_string(),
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
                                    let neg_re = NEGATE_GUARD_RE.get_or_init(|| Regex::new(r"!\s*[A-Za-z0-9_.]+\s*&&").unwrap());
                                    let land_re = LOADING_AND_RE.get_or_init(|| Regex::new(r"\bisLoading\s*&&").unwrap());
                                    if f_re.is_match(val_text) && !neg_re.is_match(val_text) && !land_re.is_match(val_text) {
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

        if matches!(tag_name.as_str(), "Combobox" | "LazyCombobox" | "CustomSelect" | "Select") {
            let mut has_bottom_reached = false;
            let mut loading_attr = None;
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                match attr_id.name.as_str() {
                    "onBottomReached" => has_bottom_reached = true,
                    "loading" | "isLoading" => loading_attr = Some(attr.as_ref()),
                    _ => {}
                }
            }
            if !has_bottom_reached {
                if let Some(attr) = loading_attr {
                    if let Some(JSXAttributeValue::ExpressionContainer(ec)) = &attr.value {
                        let sp = ec.span;
                        let val_text = self.src[sp.start as usize..sp.end as usize]
                            .trim_matches(|c| c == '{' || c == '}')
                            .trim();
                        let f_re = IS_FETCHING_WORD_RE.get_or_init(|| Regex::new(r"\bisFetching\b").unwrap());
                        if f_re.is_match(val_text) {
                            self.add(
                                "combobox-loading-uses-isfetching",
                                "broken",
                                "confirmed",
                                attr.span.start as usize,
                                format!("`<{tag_name}>` không dùng `onBottomReached` nhưng truyền `loading={{{val_text}}}` gây nháy spinner khi refetch; chỉ truyền `query.isLoading` hoặc `query.isPending`."),
                                val_text,
                            );
                        }
                    }
                }
            }
        }

        if matches!(tag_name.as_str(), "ActionConfirmDialog" | "ActionReasonDialog") && !self.is_react_pdf {
            let mut confirm_attr: Option<&oxc_ast::ast::JSXAttribute<'a>> = None;
            let mut loading_active = false;
            let mut loading_pos = el.span.start as usize;
            let mut keep_open = false;

            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                match attr_id.name.as_str() {
                    "confirmText" | "confirmLabel" => confirm_attr = Some(attr.as_ref()),
                    "loading" => {
                        loading_pos = attr.span.start as usize;
                        loading_active = match &attr.value {
                            None => true,
                            Some(JSXAttributeValue::ExpressionContainer(ec)) => {
                                let txt = self.src[ec.span.start as usize..ec.span.end as usize]
                                    .trim_matches(|c| c == '{' || c == '}')
                                    .trim();
                                !matches!(txt, "false" | "undefined" | "null" | "")
                            }
                            Some(_) => true,
                        };
                    }
                    "keepOpenOnConfirm" => {
                        keep_open = match &attr.value {
                            None => true,
                            Some(JSXAttributeValue::ExpressionContainer(ec)) => {
                                let txt = self.src[ec.span.start as usize..ec.span.end as usize]
                                    .trim_matches(|c| c == '{' || c == '}')
                                    .trim();
                                txt != "false" && txt != "undefined" && txt != "null"
                            }
                            Some(_) => true,
                        };
                    }
                    _ => {}
                }
            }

            match confirm_attr {
                None => {
                    self.add(
                        "generic-cta-label",
                        "warning",
                        "confirmed",
                        el.span.start as usize,
                        format!("`<{tag_name}>` thiếu `confirmText`/`confirmLabel` mô tả hành động cụ thể (ví dụ \"Phê duyệt đơn\", \"Từ chối yêu cầu\") thay vì nút chung chung \"Xác nhận\"."),
                        &tag_name,
                    );
                }
                Some(attr) => {
                    let generic_hit = match &attr.value {
                        Some(JSXAttributeValue::StringLiteral(sl)) => sl
                            .value
                            .as_str()
                            .filter(|s| is_generic_cta_text(s))
                            .map(String::from),
                        Some(JSXAttributeValue::ExpressionContainer(ec)) => ec
                            .expression
                            .as_expression()
                            .and_then(|e| expr_is_generic_cta(self.src, e)),
                        _ => None,
                    };
                    if let Some(txt) = generic_hit {
                        self.add(
                            "generic-cta-label",
                            "warning",
                            "confirmed",
                            attr.span.start as usize,
                            format!("`<{tag_name}>` dùng nhãn CTA chung chung \"{txt}\"; hãy nêu rõ động từ nghiệp vụ (\"Phê duyệt\", \"Hủy phiếu\", \"Xóa bản ghi\")."),
                            &txt,
                        );
                    }
                }
            }

            if loading_active && !keep_open {
                self.add(
                    "confirm-dialog-async-autoclose",
                    "broken",
                    "confirmed",
                    loading_pos,
                    format!("`<{tag_name}>` có `loading={{...}}` nhưng thiếu `keepOpenOnConfirm`; hộp thoại sẽ tự đóng trước khi mutation hoàn tất hoặc thất bại."),
                    &tag_name,
                );
            }
        }

        if matches!(tag_name.as_str(), "Dialog" | "Sheet" | "AlertDialog")
            && self.has_busy_or_dirty_signal
            && !self.is_shared
            && !self.is_react_pdf
        {
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                if attr_id.name.as_str() != "onOpenChange" {
                    continue;
                }
                if let Some(JSXAttributeValue::ExpressionContainer(ec)) = &attr.value {
                    if let Some(expr) = ec.expression.as_expression() {
                        let ev = &self.src[attr.span.start as usize..attr.span.end as usize];
                        let unguarded = match expr {
                            Expression::Identifier(id) => matches!(
                                id.name.as_str(),
                                "onOpenChange" | "setOpen" | "setIsOpen" | "setDialogOpen" | "setSheetOpen"
                            ),
                            Expression::StaticMemberExpression(m) => m.property.name.as_str() == "onOpenChange",
                            Expression::ArrowFunctionExpression(af) => {
                                let mut det = BusyDirtySignalCollector { in_import: false, has_signal: false };
                                det.visit_arrow_function_expression(af);
                                let body_src = self.src[af.span.start as usize..af.span.end as usize].trim();
                                !det.has_signal && !body_src.ends_with("{}") && !body_src.ends_with("{ }")
                            }
                            Expression::FunctionExpression(fe) => {
                                let mut det = BusyDirtySignalCollector { in_import: false, has_signal: false };
                                det.visit_function(fe, ScopeFlags::empty());
                                !det.has_signal
                            }
                            _ => false,
                        };
                        if unguarded {
                            self.add(
                                "overlay-unguarded-close",
                                "warning",
                                "confirmed",
                                attr.span.start as usize,
                                format!("`<{tag_name}>` truyền `onOpenChange` không chặn đóng khi đang xử lý/dở dữ liệu (`isPending`/`isDirty`/`loading`); kiểm tra `!isPending && !isDirty` trước khi đóng."),
                                ev,
                            );
                        }
                    }
                }
            }
        }

        if matches!(tag_name.as_str(), "DialogContent" | "AlertDialogContent") && !self.is_react_pdf {
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                if attr_id.name.as_str() != "className" {
                    continue;
                }
                for (pos, text) in collect_attr_strings(self.src, item) {
                    let has_sm_prefix = text.split_whitespace().any(|t| t.starts_with("sm:max-w-"));
                    if !has_sm_prefix {
                        if let Some(bad_tok) = text.split_whitespace().find(|t| is_unprefixed_large_dialog_max_w(t)) {
                            self.add(
                                "dialog-max-width-unprefixed",
                                "broken",
                                "confirmed",
                                pos,
                                format!("`<{tag_name}>` dùng `{bad_tok}` không có tiền tố `sm:`, sẽ bị `sm:max-w-lg` mặc định của DialogContent ghi đè trên desktop; đổi thành `sm:{bad_tok}`."),
                                bad_tok,
                            );
                        }
                    }
                }
            }
        }

        if tag_name == "CustomSelect" {
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                if attr_id.name.as_str() == "onValueChange" {
                    self.add(
                        "custom-select-wrong-handler",
                        "broken",
                        "confirmed",
                        attr.span.start as usize,
                        "`CustomSelect` dùng prop `onChangeValue`, KHÔNG nhận `onValueChange` (sẽ không cập nhật giá trị khi chọn).".to_string(),
                        "onValueChange",
                    );
                }
            }
        }

        if !self.is_shared && !self.is_react_pdf {
            if tag_name == "table" {
                let has_print = el.attributes.iter().any(|item| {
                    matches!(item, JSXAttributeItem::Attribute(a) if matches!(&a.name, JSXAttributeName::Identifier(id) if id.name.as_str() == "data-print-table"))
                });
                if !has_print {
                    self.add(
                        "raw-html-control",
                        "warning",
                        "heuristic",
                        el.span.start as usize,
                        "Dùng thẻ `<table>` HTML thô; ưu tiên `CustomTable` hoặc `ResizableWrapTable` (gắn `data-print-table` nếu là mẫu in).".to_string(),
                        "<table>",
                    );
                }
            } else if tag_name == "input" {
                let mut input_type: Option<String> = None;
                for item in &el.attributes {
                    let JSXAttributeItem::Attribute(attr) = item else { continue };
                    let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                    if attr_id.name.as_str() == "type" {
                        if let Some(JSXAttributeValue::StringLiteral(sl)) = &attr.value {
                            input_type = sl.value.as_str().map(|s| s.to_ascii_lowercase());
                        }
                    }
                }
                let is_exempt = matches!(
                    input_type.as_deref(),
                    Some("hidden" | "file" | "radio" | "checkbox" | "number")
                );
                if !is_exempt {
                    self.add(
                        "raw-html-control",
                        "warning",
                        "heuristic",
                        el.span.start as usize,
                        "Dùng `<input>` HTML thô; ưu tiên `Input` / `NumericInput` từ `@shared/ui`.".to_string(),
                        "<input>",
                    );
                }
            }
        }

        if !is_svg_geom {
            self.in_jsx_attr = true;
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                let attr_name = attr_id.name.as_str();
                if attr_name != "className" && attr_name != "style" {
                    continue;
                }
                for (pos, text) in collect_attr_strings(self.src, item) {
                    self.check_color_and_slop_literals(&text, pos, attr_name == "className");
                }
            }
            walk::walk_jsx_opening_element(self, el);
            self.in_jsx_attr = false;
            return;
        }

        walk::walk_jsx_opening_element(self, el);
    }
}

fn audit_single_tsx(rel: &str, code: &str) -> (&'static str, Vec<UiFinding>) {
    let alloc = Allocator::default();
    let lower = rel.to_ascii_lowercase();
    // Tệp .ts (hook dựng option dropdown) chỉ chạy luật code-name-label, không chạy luật JSX.
    let is_ts = lower.ends_with(".ts");
    if is_ts && !(lower.starts_with("frontend/") || lower.contains("/frontend/")) {
        return ("ok", Vec::new());
    }
    let stype = if is_ts {
        SourceType::ts()
    } else if lower.ends_with(".jsx") {
        SourceType::jsx()
    } else {
        SourceType::tsx()
    };
    let parsed = Parser::new(&alloc, code, stype).parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return ("incomplete", Vec::new());
    }
    let program: &Program<'_> = &parsed.program;
    let mut code_name = CodeNameLabelVisitor { rel, code, findings: Vec::new() };
    code_name.visit_program(program);
    if is_ts {
        return ("ok", code_name.findings);
    }
    let is_shared = rel.starts_with("frontend/shared/");
    let mut is_react_pdf = false;
    let mut resizable_tables = HashSet::from(["ResizableWrapTable".to_string()]);
    let mut fetching_tables = HashSet::from(["CustomTable".to_string(), "ReportDetailTable".to_string()]);
    let mut import_findings: Vec<UiFinding> = Vec::new();

    for stmt in &program.body {
        if let Statement::ImportDeclaration(imp) = stmt {
            let Some(mod_spec) = imp.source.value.as_str() else { continue };
            if mod_spec.contains("@react-pdf/renderer") {
                is_react_pdf = true;
            }
            if !is_shared {
                let replacement = if mod_spec.contains("async-combobox") {
                    Some("`@shared/components/lazy-combobox` (`LazyCombobox`)")
                } else if mod_spec.ends_with("/ui/radio") || mod_spec.contains("@shared/ui/radio-group") {
                    None
                } else if mod_spec.contains("@shared/ui/radio") {
                    Some("`@shared/ui/radio-group` (`RadioGroup` / `RadioGroupItem`)")
                } else if mod_spec.contains("components/filter-field") {
                    Some("`TableToolbar` `filters` prop hoặc `@shared/components/custom/filter-controls`")
                } else if mod_spec.contains("components/action-confirm") && !mod_spec.contains("action-confirm-dialog") {
                    Some("`@shared/components/action-confirm-dialog` (`ActionConfirmDialog`) hoặc `DeleteConfirm`")
                } else {
                    None
                };
                if let Some(repl) = replacement {
                    let (line, _) = byte_offset_to_line_col(code, imp.span.start as usize);
                    import_findings.push(UiFinding {
                        rule_id: "deprecated-shared-component",
                        severity: "warning",
                        confidence: "heuristic",
                        file: rel.to_string(),
                        line,
                        message: format!("Import '{mod_spec}' đã lỗi thời; ưu tiên {repl}."),
                        evidence: mod_spec.chars().take(140).collect(),
                    });
                }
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
    let mut busy_det = BusyDirtySignalCollector {
        in_import: false,
        has_signal: false,
    };
    busy_det.visit_program(program);

    let mut v = UiAstVisitor {
        src: code,
        rel,
        is_react_pdf,
        is_shared,
        has_busy_or_dirty_signal: busy_det.has_signal,
        resizable_tables,
        fetching_tables,
        tags_used: tc.tags,
        field_array_vars: HashSet::new(),
        field_array_replace_fns: HashSet::new(),
        parent_component_depth: 0,
        fn_name_stack: Vec::new(),
        jsx_stack: Vec::new(),
        component_use_state_counts: Vec::new(),
        in_import: false,
        in_jsx_attr: false,
        findings: import_findings,
    };
    v.visit_program(program);
    v.findings.extend(code_name.findings);
    ("ok", v.findings)
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast ui-audit - Quét tĩnh AST UI-UX trên .tsx/.jsx bằng oxc_parser + rayon\n\nDùng:\n  cogain-fast ui-audit [--root <dir>] [--max <N>] [--confirmed-only] [--strict] <path1> [path2...]"
        );
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut max_findings: usize = 25;
    let mut confirmed_only = false;
    let mut strict = false;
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
            "--strict" => strict = true,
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
            for f in collect_files(&abs, &[".tsx", ".jsx", ".ts"], true) {
                targets.insert(f);
            }
        } else {
            let lower = abs.to_string_lossy().to_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") || lower.ends_with(".ts") {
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

    let has_confirmed_broken = filtered
        .iter()
        .any(|f| f.confidence == "confirmed" && f.severity == "broken");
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
    if strict && has_confirmed_broken {
        EXIT_POLICY_DENY
    } else {
        EXIT_OK
    }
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
            for f in collect_files(&abs, &[".tsx", ".jsx", ".ts"], true) {
                targets.insert(f);
            }
        } else {
            let lower = abs.to_string_lossy().to_lowercase();
            if lower.ends_with(".tsx") || lower.ends_with(".jsx") || lower.ends_with(".ts") {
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
    if out.chars().count() > 900 {
        out = format!("{}...", out.chars().take(897).collect::<String>());
    }
    out
}

#[cfg(test)]
mod combobox_code_name_label_tests {
    use super::audit_single_tsx;

    fn count_findings(path: &str, source: &str) -> usize {
        let (status, findings) = audit_single_tsx(path, source);
        assert_eq!(status, "ok");
        findings.iter().filter(|f| f.rule_id == "combobox-code-name-label").count()
    }

    #[test]
    fn flags_code_name_label_in_tsx_and_ts() {
        assert_eq!(count_findings("frontend/app/form.tsx", "const option = { label: `${item.code} - ${item.name}` };"), 1);
        assert_eq!(count_findings("frontend/app/use-options.ts", "const option = { label: item.code + ' - ' + item.name };"), 1);
        assert_eq!(count_findings("frontend/app/table.tsx", "const option = { label: `${item.employee?.code} - ${item.employee?.name}` };"), 1);
    }

    #[test]
    fn ignores_name_only_helper_and_incomplete_templates() {
        assert_eq!(count_findings("frontend/app/form.tsx", "const option = { label: item.name };"), 0);
        assert_eq!(count_findings("frontend/app/form.tsx", "const option = toCodeNameOption(item, item.id);"), 0);
        assert_eq!(count_findings("frontend/app/form.tsx", "const option = { label: `${item.code} - unavailable` };"), 0);
        assert_eq!(count_findings("frontend/app/form.tsx", "const text = [item.code, item.name].join(' - ');"), 0);
        assert_eq!(count_findings("backend/tools/script.ts", "const option = { label: `${item.code} - ${item.name}` };"), 0);
    }

    fn count_rule(path: &str, source: &str, rule_id: &str) -> usize {
        let (status, findings) = audit_single_tsx(path, source);
        assert_eq!(status, "ok");
        findings.iter().filter(|f| f.rule_id == rule_id).count()
    }

    #[test]
    fn new_ux_cta_rules_catch_counterexamples_and_accept_valid_code() {
        // 1. generic-cta-label
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                "export const A = () => <ActionConfirmDialog open={true} onOpenChange={() => {}} onConfirm={() => {}} />;",
                "generic-cta-label"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = () => <ActionReasonDialog open={true} onOpenChange={() => {}} onConfirm={() => {}} confirmText="Xác nhận" />;"#,
                "generic-cta-label"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = () => <ActionConfirmDialog open={true} onOpenChange={() => {}} onConfirm={() => {}} confirmText="Phê duyệt đơn" />;"#,
                "generic-cta-label"
            ),
            0
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = () => <ActionConfirmDialog open={true} onOpenChange={() => {}} onConfirm={() => {}} confirmLabel={t('action:approve')} />;"#,
                "generic-cta-label"
            ),
            0
        );

        // 2. confirm-dialog-async-autoclose
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = ({ m }: any) => <ActionConfirmDialog open={true} onOpenChange={() => {}} onConfirm={() => {}} loading={m.isPending} confirmText="Duyệt" />;"#,
                "confirm-dialog-async-autoclose"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = ({ m }: any) => <ActionConfirmDialog open={true} onOpenChange={() => {}} onConfirm={() => {}} loading={m.isPending} keepOpenOnConfirm confirmText="Duyệt" />;"#,
                "confirm-dialog-async-autoclose"
            ),
            0
        );

        // 3. overlay-unguarded-close
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                "export const A = ({ open, onOpenChange, isPending }: any) => <Dialog open={open} onOpenChange={onOpenChange}><div /></Dialog>;",
                "overlay-unguarded-close"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                "export const A = ({ open, onClose, isDirty }: any) => <Sheet open={open} onOpenChange={(o) => !o && onClose()}><div /></Sheet>;",
                "overlay-unguarded-close"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                "export const A = ({ open, onClose, isPending }: any) => <Dialog open={open} onOpenChange={(o) => { if (!o && !isPending) onClose(); }}><div /></Dialog>;",
                "overlay-unguarded-close"
            ),
            0
        );

        // 4. dialog-max-width-unprefixed
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = () => <DialogContent className="max-w-4xl p-0"><div /></DialogContent>;"#,
                "dialog-max-width-unprefixed"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/hrm/src/demo.tsx",
                r#"export const A = () => <DialogContent className="sm:max-w-4xl p-0"><div /></DialogContent>;"#,
                "dialog-max-width-unprefixed"
            ),
            0
        );

        // 5. mount-effect-url-overwrite
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/routes/leave.tsx",
                "export function P() { useEffect(() => { navigate({ search: (prev: any) => ({ ...prev, filterType: 'mine' }) }); }, []); return <div />; }",
                "mount-effect-url-overwrite"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/routes/leave.tsx",
                "export function P() { useEffect(() => { setMounted(true); }, []); return <div />; }",
                "mount-effect-url-overwrite"
            ),
            0
        );

        // 6. field-array-replace-in-form
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/routes/form.tsx",
                "export function F({ form }: any) { const { replace: replaceDetails } = useFieldArray({ control: form.control, name: 'details' }); return <button onClick={() => replaceDetails([])} />; }",
                "field-array-replace-in-form"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/routes/form.tsx",
                "export function F({ form }: any) { const arr = useFieldArray({ control: form.control, name: 'details' }); return <button onClick={() => arr.replace([])} />; }",
                "field-array-replace-in-form"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/routes/form.tsx",
                "export function F({ form }: any) { const { append } = useFieldArray({ control: form.control, name: 'details' }); return <button onClick={() => append({})} />; }",
                "field-array-replace-in-form"
            ),
            0
        );

        // E12 & E22b AST parity
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/demo.tsx",
                "export const A = () => <Button onClick={() => {}}><Checkbox checked={true} />Chọn</Button>;",
                "nested-interactive-element"
            ),
            1
        );
        assert_eq!(
            count_rule(
                "frontend/bizdoc/src/demo.tsx",
                "export const A = ({ q }: any) => <Combobox options={[]} loading={q.isFetching} />;",
                "combobox-loading-uses-isfetching"
            ),
            1
        );
    }
}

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
            if id.name.as_str() == "useState" {
                if let Some(last) = self.component_use_state_counts.last_mut() {
                    *last += 1;
                }
            }
        }
        walk::walk_call_expression(self, it);
    }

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
        let is_interactive = matches!(tag_name.as_str(), "button" | "Button" | "a");

        if !self.is_shared && !self.is_react_pdf {
            if is_interactive {
                if let Some(anc) = self.jsx_stack.iter().rev().find(|a| a.is_interactive) {
                    let conflict = (tag_name == "a" && anc.tag == "a")
                        || ((tag_name == "button" || tag_name == "Button")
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

        if tag_name == "Combobox" {
            let mut has_bottom_reached = false;
            let mut loading_attr = None;
            for item in &el.attributes {
                let JSXAttributeItem::Attribute(attr) = item else { continue };
                let JSXAttributeName::Identifier(attr_id) = &attr.name else { continue };
                match attr_id.name.as_str() {
                    "onBottomReached" => has_bottom_reached = true,
                    "loading" => loading_attr = Some(attr.as_ref()),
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
                                format!("`<Combobox>` không dùng `onBottomReached` nhưng truyền `loading={{{val_text}}}` gây nháy spinner khi refetch; chỉ truyền `query.isLoading` hoặc dùng `LazyCombobox`."),
                                val_text,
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

    let mut v = UiAstVisitor {
        src: code,
        rel,
        is_react_pdf,
        is_shared,
        resizable_tables,
        fetching_tables,
        tags_used: tc.tags,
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
        let body_end = if depth == 0 {
            cur.saturating_sub(1)
        } else {
            cur
        };
        let mut safe_end = body_end.min(bytes.len());
        while safe_end > brace_open + 1 && !cleaned.is_char_boundary(safe_end) {
            safe_end -= 1;
        }
        let body = if brace_open + 1 <= safe_end {
            &cleaned[brace_open + 1..safe_end]
        } else {
            ""
        };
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
        for tok in [
            "--primary",
            "--primary-hover",
            "--primary-foreground",
            "--secondary",
            "--secondary-foreground",
            "--destructive",
            "--background",
            "--foreground",
            "--card",
            "--card-foreground",
            "--popover",
            "--border",
            "--input",
            "--ring",
            "--muted",
            "--muted-foreground",
            "--accent",
            "--accent-foreground",
        ] {
            let light = resolve_css_var(tok, root_vars, &imp_light, &mut HashSet::new());
            let dark = resolve_css_var(tok, dark_vars, &merged_dark, &mut HashSet::new());
            let rl = root_vars.get(tok).and_then(|l| l.last()).cloned();
            let rd = dark_vars.get(tok).and_then(|l| l.last()).cloned();
            key_tokens.insert(tok.to_string(), json!({ "light": light, "dark": dark, "rawLight": rl, "rawDark": rd }));
        }

        let status_tokens_present = ["--success", "--warning", "--info", "--Colors-Foreground-error", "--Colors-Foreground-warning"]
            .iter()
            .any(|t| root_vars.contains_key(*t) || imp_light.contains_key(*t));
        if !status_tokens_present && app_filter.is_some() {
            anomalies.push(json!({
                "severity": "info",
                "kind": "missing_theme_status_tokens",
                "scope": ":root",
                "file": to_posix_rel(root, &css_path),
                "message": "Chưa khai báo status tokens (--success/--warning/--info hoặc --Colors-Foreground-*); dùng token badge chuẩn thay màu Tailwind thô."
            }));
        }
        if let (Some(dp), Some(dpf)) = (
            key_tokens.get("--primary").and_then(|v| v.get("dark")).and_then(|v| v.as_str()),
            key_tokens.get("--primary-foreground").and_then(|v| v.get("dark")).and_then(|v| v.as_str()),
        ) {
            if let Some(ratio) = css_contrast_ratio(dp, dpf) {
                if ratio < 4.5 {
                    anomalies.push(json!({
                        "severity": "warning",
                        "kind": "dark_primary_foreground_low_contrast",
                        "token": "--primary / --primary-foreground",
                        "scope": ".dark",
                        "file": to_posix_rel(root, &css_path),
                        "message": format!("Độ tương phản .dark --primary ({dp}) trên --primary-foreground ({dpf}) chỉ đạt {ratio:.2}:1 (< 4.5:1).")
                    }));
                }
            }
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

fn parse_css_srgb(raw: &str) -> Option<(f64, f64, f64)> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).ok()? as f64 / 255.0;
            let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).ok()? as f64 / 255.0;
            let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).ok()? as f64 / 255.0;
            return Some((r, g, b));
        }
        if hex.len() >= 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()? as f64 / 255.0;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()? as f64 / 255.0;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()? as f64 / 255.0;
            return Some((r, g, b));
        }
    }
    if let Some(inner) = s.strip_prefix("oklch(").and_then(|x| x.strip_suffix(')')) {
        let head = inner.split('/').next()?.trim();
        let parts: Vec<&str> = head.split_whitespace().collect();
        if parts.len() >= 3 {
            let l_raw = parts[0];
            let l = if let Some(p) = l_raw.strip_suffix('%') {
                p.parse::<f64>().ok()? / 100.0
            } else {
                l_raw.parse::<f64>().ok()?
            };
            let c = parts[1].parse::<f64>().ok()?;
            let h_deg = parts[2].trim_end_matches("deg").parse::<f64>().ok()?;
            let h_rad = h_deg.to_radians();
            let a = c * h_rad.cos();
            let b = c * h_rad.sin();
            let l_ = l + 0.3963377774 * a + 0.2158037573 * b;
            let m_ = l - 0.1055613458 * a - 0.0638541728 * b;
            let s_ = l - 0.0894841775 * a - 1.2914855480 * b;
            let lc = l_ * l_ * l_;
            let mc = m_ * m_ * m_;
            let sc = s_ * s_ * s_;
            let r_lin = 4.0767416621 * lc - 3.3077115913 * mc + 0.2309699292 * sc;
            let g_lin = -1.2684380046 * lc + 2.6097574011 * mc - 0.3413193965 * sc;
            let b_lin = -0.0041960863 * lc - 0.7034186147 * mc + 1.7076147010 * sc;
            let enc = |v: f64| {
                let x = v.clamp(0.0, 1.0);
                if x <= 0.0031308 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
            };
            return Some((enc(r_lin), enc(g_lin), enc(b_lin)));
        }
    }
    None
}

fn css_contrast_ratio(c1: &str, c2: &str) -> Option<f64> {
    let (r1, g1, b1) = parse_css_srgb(c1)?;
    let (r2, g2, b2) = parse_css_srgb(c2)?;
    let lum = |(r, g, b): (f64, f64, f64)| -> f64 {
        let lin = |c: f64| if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    };
    let l1 = lum((r1, g1, b1));
    let l2 = lum((r2, g2, b2));
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    Some((hi + 0.05) / (lo + 0.05))
}

fn catalog_ui_primitives(category: &str, query: Option<&str>, root: &Path) -> Value {
    let shared_dir = root.join("frontend/shared");
    if !shared_dir.exists() {
        return json!({
            "status": "not_applicable",
            "reason": "Không tìm thấy frontend/shared trong workspace hiện tại.",
            "primitives": []
        });
    }
    let defs: Vec<(&str, &str, &str, &str, Vec<&str>, Vec<&str>)> = vec![
        ("CustomTable", "table", "frontend/shared/components/custom-table.tsx", "@shared/components/custom-table",
         vec!["columns", "data", "loading", "fetching", "rowActions", "toolbarProps", "enableFooter", "totalCount", "onPaginationChange"],
         vec!["Dùng `loading={query.isLoading} fetching={query.isFetching}` để không xóa trắng dữ liệu bảng thành skeleton khi refetch (`custom-table.tsx:1697,1703`).", "Đặt prop `footer` trên ColumnDef kèm `enableFooter={true}` cho bảng tổng hợp."]),
        ("ResizableWrapTable", "table", "frontend/shared/components/resizable-wrap-table.tsx", "@shared/components/resizable-wrap-table",
         vec!["columns", "data", "rowActions", "editRowActions", "toolbarProps", "enableFooter"],
         vec!["KNOWN DEFECT (`resizable-wrap-table.tsx:1602`): prop `footer=` hiện render `<TableFooter>` (`<tfoot>`) NGOÀI `</Table>`. Tránh thêm mới `footer=` ở màn mới; ưu tiên `CustomTable` `enableFooter` hoặc thanh tóm tắt riêng ngoài bảng.", "Mỗi nút `ActionItem` dùng `element` tùy biến bắt buộc khai báo `width` hữu hạn dương (`action-stack.tsx:73-78`)."]),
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
        ("FormSection & FormSectionTitle", "form", "frontend/shared/components/form-section.tsx", "@shared/components/form-section",
         vec!["title", "index", "columns (1|2|3|4|5|8)", "variant ('card' | 'plain')", "collapsible", "defaultOpen", "actions", "contentClassName"],
         vec!["Dùng `FormSection` (`@shared/components/form-section`) thay thế `<Card>` lồng nhau hay `<section className='bg-[#f9f9f9]...'>` cho nhóm trường; dùng `variant='plain'` khi bọc `ResizableWrapTable`/tab nội dung."]),
        ("FormFooterAction", "form", "frontend/shared/components/custom/form-footer-action.tsx", "@shared/components/custom/form-footer-action",
         vec!["formId", "isPending", "isLoading", "canSave", "onCancel", "saveLabel", "cancelLabel", "saveDisabled", "saveType", "onSave"],
         vec!["Thanh nút Lưu/Hủy chuẩn đặt trong `SheetFooter`/`DialogFooter` hoặc cuối form; tự khóa nút khi `isLoading || isPending`."]),
        ("FormTitle, FormTabsSection & CollapsibleInfoGrid", "form", "frontend/shared/ui/form-title.tsx", "@shared/ui/form-title",
         vec!["FormTitle", "FormTabsSection", "CollapsibleInfoGrid"],
         vec!["`FormTitle` tại `@shared/ui/form-title`; `FormTabsSection` tại `@shared/components/form-tabs-section`; `CollapsibleInfoGrid` tại `@shared/components/custom/collapsible-info-grid`."]),
        ("Dialog, DialogBody, Sheet & ActionConfirmDialog", "dialog", "frontend/shared/ui/dialog.tsx", "@shared/ui/dialog",
         vec!["Dialog", "DialogContent (showCloseButton)", "DialogHeader", "DialogFooter", "DialogBody", "Sheet", "ActionConfirmDialog", "DeleteConfirm", "PopConfirm"],
         vec!["`DialogContent` mặc định `showCloseButton = true`; `SheetContent` LUÔN render nút đóng (KHÔNG nhận prop `showCloseButton`). Không tự vẽ nút X thứ hai trong header.", "Dùng `DialogBody` export ngay trong `@shared/ui/dialog` (`@shared/ui`) cho vùng cuộn sạch bên trong Dialog."]),
        ("CustomSelect", "form", "frontend/shared/components/custom/custom-select.tsx", "@shared/components/custom/custom-select",
         vec!["options", "value", "onChangeValue", "clearable", "placeholder", "loading"],
         vec!["Dùng **`onChangeValue`** (KHÔNG phải `onValueChange` như Radix/LazyCombobox), `clearable=true` mặc định và dùng `ALL_SENTINEL='__ALL__'` (`custom-select.tsx:18,32,44`)."]),
        ("LazyCombobox", "form", "frontend/shared/components/lazy-combobox.tsx", "@shared/components/lazy-combobox",
         vec!["entityCode | optionsQuery", "value", "onValueChange", "onSelectOption", "selectedOption", "valueField", "extraFilters"],
         vec!["File đặt tại `frontend/shared/components/lazy-combobox.tsx` (KHÔNG nằm trong `custom/`).", "Khi edit bản ghi có sẵn giá trị, bắt buộc truyền `selectedOption` (`{ value, label, code }`) để hiển thị nhãn ngay và không gọi dư API."]),
        ("SwitchButton & FilterControls", "filter", "frontend/shared/ui/switch-button.tsx", "@shared/ui/switch-button",
         vec!["options", "value", "onChange", "FilterPopover", "FilterSelect"],
         vec!["Ưu tiên `SwitchButton` (`@shared/ui/switch-button`) hoặc `Tabs` cho <= 5 phương án ngắn thay vì dropdown; không dùng deprecated `@shared/components/filter-field`."]),
        ("InfoTooltip & Tooltip", "display", "frontend/shared/components/info-tooltip.tsx", "@shared/components/info-tooltip",
         vec!["content", "side", "Tooltip", "TooltipTrigger", "Badge"],
         vec!["Dùng `InfoTooltip` (`@shared/components/info-tooltip`) hoặc `Tooltip` cho giải thích nghiệp vụ ngắn thay chèn đoạn văn dài vào form/cột bảng."]),
        ("QueryStateGate", "state", "frontend/shared/components/query-state-gate.tsx", "@shared/components/query-state-gate",
         vec!["query", "selected", "children", "emptyMessage"],
         vec!["Đặt tại `frontend/shared/components/query-state-gate.tsx`; kiểm `selected`/dữ liệu trước `isLoading` để không treo skeleton khi đã có cache."]),
        ("Button, NumericInput, Checkbox, Switch, RadioGroup, DatePicker", "ui", "frontend/shared/ui/button.tsx", "@shared/ui/button",
         vec!["Button (whitespace-nowrap)", "NumericInput", "Input", "Textarea", "Checkbox", "Switch", "RadioGroup", "DatePicker"],
         vec!["`Button` chuẩn đã bao gồm `whitespace-nowrap` (`ui/button.tsx:9`), không cần tự lặp ở callsite.", "Luôn dùng `NumericInput` thay `<input type='number'>`, `RadioGroup` (`@shared/ui/radio-group`) thay `@shared/ui/radio` cũ, `CustomSelect`/`LazyCombobox` thay `<select>`."]),
    ];

    let cat_norm = category.trim().to_ascii_lowercase();
    let q_norm = query.map(|q| q.trim().to_ascii_lowercase()).filter(|q| !q.is_empty());
    let mut primitives = Vec::new();
    let mut covered_paths: HashSet<String> = HashSet::new();
    covered_paths.insert("frontend/shared/components/form-tabs-section.tsx".to_string());
    covered_paths.insert("frontend/shared/components/custom/collapsible-info-grid.tsx".to_string());

    for (name, cat, rel_path, imp_path, key_props, pitfalls) in defs {
        covered_paths.insert(rel_path.to_string());
        let cat_match = cat_norm == "all"
            || cat == cat_norm
            || (cat_norm == "dialog" && rel_path.contains("dialog"))
            || (cat_norm == "feedback" && (cat == "dialog" || cat == "state" || cat == "display"))
            || (cat_norm == "ui" && (rel_path.starts_with("frontend/shared/ui/") || cat == "dialog" || cat == "form"));
        if !cat_match {
            continue;
        }
        if let Some(q) = &q_norm {
            let hay = format!("{name} {cat} {rel_path} {imp_path} {}", key_props.join(" ")).to_ascii_lowercase();
            if !hay.contains(q) {
                continue;
            }
        }
        primitives.push(json!({
            "name": name,
            "category": cat,
            "path": rel_path,
            "importPath": imp_path,
            "keyProps": key_props,
            "pitfalls": pitfalls,
            "deprecated": false,
            "existsOnDisk": root.join(rel_path).exists()
        }));
    }

    let scan_roots = [
        ("ui", shared_dir.join("ui")),
        ("ui", shared_dir.join("components")),
        ("ui", shared_dir.join("components/custom")),
        ("ui", shared_dir.join("components/common")),
        ("layout", shared_dir.join("components/layout")),
    ];
    for (default_cat, dir) in scan_roots {
        if !dir.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
            files.sort();
            for p in files {
                let ext_ok = p.extension().and_then(|e| e.to_str()) == Some("tsx");
                if !ext_ok {
                    continue;
                }
                let rel = to_posix_rel(root, &p);
                if covered_paths.contains(&rel) {
                    continue;
                }
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if stem.ends_with(".test") || stem.ends_with(".spec") || stem == "index" {
                    continue;
                }
                let inferred_cat = if rel.contains("dialog") || rel.contains("sheet") || rel.contains("confirm") || rel.contains("modal") {
                    "dialog"
                } else if rel.contains("table") {
                    "table"
                } else if rel.contains("filter") {
                    "filter"
                } else if rel.contains("form") || rel.contains("select") || rel.contains("input") || rel.contains("date") || rel.contains("picker") {
                    "form"
                } else if rel.contains("layout") || rel.contains("sidebar") || rel.contains("section") || rel.contains("grid") {
                    "layout"
                } else if rel.contains("tooltip") || rel.contains("badge") || rel.contains("toast") || rel.contains("sonner") || rel.contains("alert") {
                    "feedback"
                } else {
                    default_cat
                };
                if cat_norm != "all" && inferred_cat != cat_norm && !(cat_norm == "ui" && rel.starts_with("frontend/shared/ui/")) {
                    continue;
                }
                let imp_path = rel.replace("frontend/shared/", "@shared/").trim_end_matches(".tsx").to_string();
                let deprecated = matches!(stem, "async-combobox" | "radio" | "filter-field" | "action-confirm");
                if let Some(q) = &q_norm {
                    if !format!("{stem} {inferred_cat} {imp_path}").to_ascii_lowercase().contains(q) {
                        continue;
                    }
                }
                covered_paths.insert(rel.clone());
                let mut pitfalls: Vec<String> = Vec::new();
                if deprecated {
                    pitfalls.push(format!("DEPRECATED: Tránh dùng mới `{imp_path}`; ưu tiên component chuẩn thay thế trong `@shared`."));
                }
                primitives.push(json!({
                    "name": stem,
                    "category": inferred_cat,
                    "path": rel,
                    "importPath": imp_path,
                    "keyProps": [],
                    "pitfalls": pitfalls,
                    "deprecated": deprecated,
                    "existsOnDisk": true
                }));
            }
        }
    }

    json!({
        "status": "confirmed",
        "rootSharedExists": true,
        "count": primitives.len(),
        "primitives": primitives
    })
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

    let strict_v2 = bp.get("strict").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut errors: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut push_diag = |is_hard_error: bool, msg: String| {
        if is_hard_error || strict_v2 {
            errors.push(msg);
        } else {
            warnings.push(msg);
        }
    };

    for field in ["user_goal", "screen_archetype", "app", "layout", "primary_actions"] {
        let missing = match bp.get(field) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            Some(Value::Bool(b)) => !*b,
            _ => false,
        };
        if missing {
            push_diag(true, format!("Thiếu trường bắt buộc '{field}'."));
        }
    }

    if let Some(actions) = bp.get("primary_actions").and_then(|v| v.as_array()) {
        if actions.len() > 2 {
            push_diag(
                true,
                format!(
                    "Quá {} hành động chính cùng cấp trên thanh đầu ({}); chỉ giữ tối đa 1-2 CTA chính, phần còn lại gom vào menu `...`.",
                    actions.len(),
                    2
                ),
            );
        }
    }

    let states = bp.get("states");
    let mut missing_states = Vec::new();
    let mut weak_states = Vec::new();
    for s in ["loading", "empty", "error"] {
        let val = states.and_then(|st| st.get(s)).and_then(|v| v.as_str()).map(|x| x.trim()).unwrap_or("");
        if val.is_empty() {
            missing_states.push(s);
        } else if val.len() < 8 && matches!(val.to_ascii_lowercase().as_str(), "ok" | "done" | "yes" | "tbd" | "todo" | "none") {
            weak_states.push(s);
        }
    }
    if !missing_states.is_empty() {
        push_diag(true, format!("Thiếu mô tả xử lý trạng thái: {}.", missing_states.join(", ")));
    }
    if !weak_states.is_empty() {
        push_diag(
            false,
            format!(
                "Mô tả trạng thái ({}) quá chung chung; cần nêu rõ cơ chế (`QueryStateGate`, câu empty CTA tiếng Việt, toast/inline retry).",
                weak_states.join(", ")
            ),
        );
    }

    let layout_str = bp.get("layout").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
    let surface_str = bp.get("surface").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
    let field_count = bp.get("field_count").and_then(|v| v.as_u64());
    let has_child_table = bp.get("has_child_table").and_then(|v| v.as_bool()).unwrap_or(false);
    let max_lines_est = bp.get("estimated_max_file_lines").and_then(|v| v.as_u64());

    if surface_str == "dialog" && (has_child_table || field_count.unwrap_or(0) > 12) {
        push_diag(
            true,
            "Dialog bị quá tải (>12 trường hoặc chứa child table); hãy chuyển sang Sheet rộng hơn hoặc Route Detail Page."
                .to_string(),
        );
    }
    if !surface_str.is_empty() && !matches!(surface_str.as_str(), "page" | "dialog" | "sheet" | "drawer" | "panel" | "inline") {
        push_diag(true, format!("'surface' không hợp lệ: '{surface_str}' (chấp nhận page|dialog|sheet|drawer|panel|inline)."));
    }
    if let Some(lines) = max_lines_est {
        if lines > 500 && bp.get("component_split").and_then(|v| v.as_array()).map(|a| a.is_empty()).unwrap_or(true) {
            push_diag(
                false,
                format!("File ước lượng {lines} dòng (>500); kiểm tra tính cố kết theo solution-complexity.md (chỉ tách khi có nhiều mối lo độc lập hoặc cần tái sử dụng, tránh chia file vụn)."),
            );
        }
    }

    if let Some(controls) = bp.get("controls").and_then(|v| v.as_array()) {
        for c in controls {
            let kind = c.get("control").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
            let card = c.get("cardinality").and_then(|v| v.as_u64()).unwrap_or(0);
            if matches!(kind.as_str(), "select" | "customselect" | "dropdown" | "combobox") && card > 0 && card <= 3 && c.get("switch_button_reason").is_none() {
                push_diag(
                    false,
                    format!("Control với {card} lựa chọn (<=3) dùng '{kind}' thay vì SwitchButton/RadioGroup; cân nhắc dùng SwitchButton hoặc ghi rõ `switch_button_reason`."),
                );
            }
            if matches!(kind.as_str(), "select" | "customselect") && card > 30 {
                push_diag(
                    true,
                    format!("Control với {card} mục (>30) bắt buộc dùng `LazyCombobox` thay `CustomSelect` để tránh tải hết danh mục."),
                );
            }
            if kind.contains("async-combobox") || kind.contains("filter-field") || kind == "ui/radio" {
                push_diag(true, format!("Control '{kind}' đã deprecated trong @shared; đổi sang `LazyCombobox`/`TableToolbar`/`RadioGroup`."));
            }
        }
    }

    if let Some(comps) = bp.get("components_used").and_then(|v| v.as_array()) {
        for c in comps {
            if let Some(name) = c.as_str() {
                if matches!(name, "async-combobox" | "AsyncCombobox" | "FilterField" | "ActionConfirm") {
                    push_diag(true, format!("Component '{name}' đã deprecated; thay bằng `@shared` chuẩn."));
                }
            }
        }
    } else if layout_str.contains("list") || layout_str.contains("detail") {
        warnings.push("Nên khai báo `components_used` và `surface` từ catalog_ui_primitives để khóa reuse component @shared.".to_string());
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
    let is_v2 = bp.get("surface").is_some() || bp.get("components_used").is_some() || bp.get("controls").is_some();

    json!({
        "status": status,
        "pre_code_blueprint": true,
        "blueprint_tier": if is_v2 { "v2-architectural" } else { "v1-minimal" },
        "note": "Đây là cổng thiết kế tĩnh trước khi code, KHÔNG phải UI_GATE: PASS trên DOM/trình duyệt.",
        "schema_valid": errors.is_empty(),
        "errors": errors,
        "warnings": warnings,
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
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        let help = match sub {
            "palette" => "Usage: cogain-fast ui palette [--app <app>|<app>] [--root <dir>]",
            "primitives" => "Usage: cogain-fast ui primitives [--category <all|table|layout|form|dialog|filter|display|state|actions|ui|feedback>] [--query <text>] [--root <dir>]",
            "budget" => "Usage: cogain-fast ui budget [--layout <list|detail|report>] [--width <px>] [--height <px>] [--zoom <pct>] [--json <payload>|--file <path>]",
            "blueprint" => "Usage: cogain-fast ui blueprint [--json <payload>|--file <path>] [--root <dir>]",
            _ => "Usage: cogain-fast ui <palette|primitives|budget|audit|blueprint> [flags|paths...]",
        };
        println!("{help}");
        return EXIT_OK;
    }

    let mut root_arg: Option<String> = None;
    let mut app_arg: Option<String> = None;
    let mut cat_arg: Option<String> = None;
    let mut query_arg: Option<String> = None;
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
            "--query" if i + 1 < args.len() => { i += 1; query_arg = Some(args[i].clone()); }
            "--json" if i + 1 < args.len() && !args[i + 1].starts_with("--") => { i += 1; json_str = Some(args[i].clone()); }
            "--file" if i + 1 < args.len() => { i += 1; file_arg = Some(args[i].clone()); }
            "--layout" if i + 1 < args.len() => { i += 1; layout_arg = Some(args[i].clone()); }
            "--width" if i + 1 < args.len() => { i += 1; width_arg = args[i].parse().ok(); }
            "--height" if i + 1 < args.len() => { i += 1; height_arg = args[i].parse().ok(); }
            "--zoom" if i + 1 < args.len() => { i += 1; zoom_arg = args[i].parse().ok(); }
            "--parent-expanded" => parent_exp = true,
            "--child-closed" => child_closed = true,
            "--no-timeline" => no_timeline = true,
            s if !s.starts_with("--") => {
                if sub == "palette" && app_arg.is_none() {
                    app_arg = Some(s.to_string());
                } else if sub == "primitives" && cat_arg.is_none() {
                    cat_arg = Some(s.to_string());
                }
            }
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
        "primitives" => catalog_ui_primitives(cat_arg.as_deref().unwrap_or("all"), query_arg.as_deref(), &root),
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
    catalog_ui_primitives(category, None, root)
}

pub fn catalog_ui_primitives_with_query_pub(category: &str, query: Option<&str>, root: &Path) -> Value {
    catalog_ui_primitives(category, query, root)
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

    #[test]
    fn css_and_hex_parsers_never_panic_on_truncated_vietnamese_utf8() {
        let (_imports, scopes) = super::parse_css_scopes(":root { --label: Đ");
        assert!(scopes.len() <= 1);
        assert_eq!(super::parse_css_srgb("#Đa"), None);
        assert_eq!(super::parse_css_srgb("#ệ"), None);
        assert!(super::parse_css_srgb("#fff").is_some());
    }
}

use crate::i18n_locale::{self, Locales};
use oxc_ast::ast::{
    Argument, BindingPattern, CallExpression, Expression, JSXAttributeName, JSXAttributeValue,
    JSXChild, ObjectProperty, ObjectPropertyKind, Program, PropertyKey, Statement, TSType, TSTypeName,
};
use oxc_ast_visit::{walk, Visit};
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_syntax::{operator::{BinaryOperator, LogicalOperator}, symbol::SymbolId};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::cell::RefCell;

type Values = Vec<String>;
type Bindings = HashMap<SymbolId, Values>;
type Consts<'a> = HashMap<SymbolId, (&'a Expression<'a>, bool)>;
type ObjectValues<'a> = Vec<(String, &'a Expression<'a>)>;

fn source_line(source: &str, offset: u32) -> usize {
    source.as_bytes()[..(offset as usize).min(source.len())]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}

fn report_span(source: &str, span: oxc_span::Span, message: impl Into<String>, report: &mut dyn FnMut(usize, String, usize)) {
    let line = source_line(source, span.start); report(line, message.into(), line);
}

fn symbol_for_identifier(semantic: &Semantic, identifier: &oxc_ast::ast::IdentifierReference) -> Option<SymbolId> {
    semantic.scoping().get_reference(identifier.reference_id()).symbol_id()
}

fn unique(values: Values) -> Values {
    let mut out = Vec::new();
    for value in values {
        if !out.contains(&value) { out.push(value); }
    }
    out
}

fn expression_values<'a>(
    expression: Option<&'a Expression<'a>>,
    semantic: &Semantic,
    constants: &Consts<'a>,
    bindings: &Bindings,
    seen: &mut HashSet<SymbolId>,
) -> Values {
    let Some(expression) = expression else { return Vec::new() };
    match expression {
        Expression::StringLiteral(s) => vec![s.value.as_str().unwrap_or_default().to_owned()],
        Expression::TemplateLiteral(t) => {
            let mut values = vec![t.quasis.first().and_then(|q| q.value.cooked.and_then(|s| s.as_str())).unwrap_or_default().to_owned()];
            for (i, part) in t.expressions.iter().enumerate() {
                let substitutions = expression_values(Some(part), semantic, constants, bindings, seen);
                if substitutions.is_empty() || values.len().saturating_mul(substitutions.len()) > 256 { return Vec::new() }
                let suffix = t.quasis.get(i + 1).and_then(|q| q.value.cooked.and_then(|s| s.as_str())).unwrap_or_default();
                values = values.iter().flat_map(|prefix| substitutions.iter().map(move |value| format!("{prefix}{value}{suffix}"))).collect();
            }
            unique(values)
        }
        Expression::Identifier(id) => {
            let Some(symbol) = symbol_for_identifier(semantic, id) else { return Vec::new() };
            if let Some(values) = bindings.get(&symbol) { return values.clone() }
            let Some((initializer, is_const)) = constants.get(&symbol) else { return Vec::new() };
            if !is_const || !seen.insert(symbol) { return Vec::new() }
            let values = expression_values(Some(initializer), semantic, constants, bindings, seen);
            seen.remove(&symbol);
            values
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            let left = expression_values(Some(&binary.left), semantic, constants, bindings, seen);
            let right = expression_values(Some(&binary.right), semantic, constants, bindings, seen);
            if left.is_empty() || right.is_empty() || left.len().saturating_mul(right.len()) > 256 { return Vec::new() }
            unique(left.iter().flat_map(|a| right.iter().map(move |b| format!("{a}{b}"))).collect())
        }
        Expression::ArrayExpression(array) => {
            let mut values = Vec::new();
            for element in &array.elements {
                let Some(element) = element.as_expression() else { return Vec::new() };
                let resolved = expression_values(Some(element), semantic, constants, bindings, seen);
                if resolved.is_empty() { return Vec::new() }
                values.extend(resolved);
            }
            unique(values)
        }
        Expression::ObjectExpression(object) => {
            let mut values = Vec::new();
            for item in &object.properties {
                let ObjectPropertyKind::ObjectProperty(property) = item else { return Vec::new() };
                if property.key.is_computed() && property_key(property).is_none()
                    && !matches!(property.key, PropertyKey::Identifier(_)) { return Vec::new() }
                let resolved = expression_values(Some(&property.value), semantic, constants, bindings, seen);
                if resolved.is_empty() { return Vec::new() }
                values.extend(resolved);
            }
            unique(values)
        }
        Expression::StaticMemberExpression(member) => {
            let value = object_values(Some(&member.object), semantic, constants, seen)
                .and_then(|properties| properties.into_iter().find(|(key, _)| key == member.property.name.as_str()))
                .map(|(_, value)| value);
            expression_values(value, semantic, constants, bindings, seen)
        }
        Expression::ComputedMemberExpression(member) => {
            let mut keys = expression_values(Some(&member.expression), semantic, constants, bindings, seen);
            let fallback = static_key(&member.expression);
            if keys.is_empty() { keys.extend(fallback.iter().cloned()); }
            let properties = object_values(Some(&member.object), semantic, constants, seen).unwrap_or_default();
            let mut values = Vec::new();
            for key in keys {
                let value = properties.iter().find(|(candidate, _)| *candidate == key || Some(candidate) == fallback.as_ref())
                    .map(|(_, value)| *value).or_else(|| {
                        let Expression::ArrayExpression(array) = &member.object else { return None };
                        array.elements.get(key.parse::<usize>().ok()?)?.as_expression()
                    });
                let resolved = expression_values(value, semantic, constants, bindings, seen);
                if resolved.is_empty() { return Vec::new() }
                values.extend(resolved);
            }
            unique(values)
        }
        Expression::CallExpression(call) => {
            let Expression::StaticMemberExpression(member) = &call.callee else { return Vec::new() };
            if member.property.name != "map" { return Vec::new() }
            let Some((parameter, body)) = call.arguments.first().and_then(Argument::as_expression).and_then(callback) else { return Vec::new() };
            let values = collection_items(&member.object, semantic, constants, bindings, seen);
            let mut output = Vec::new();
            for item in values {
                let mut mapped = bindings.clone();
                match item {
                    CollectionItem::Value(values) => bind_value(parameter, values, &mut mapped),
                    CollectionItem::Entry(key, values) => {
                        if let BindingPattern::ArrayPattern(pattern) = parameter {
                            if let Some(first) = pattern.elements.first().and_then(Option::as_ref) {
                                bind_value(first, vec![key], &mut mapped);
                            }
                            if let Some(second) = pattern.elements.get(1).and_then(Option::as_ref) {
                                bind_value(second, values, &mut mapped);
                            }
                        }
                    }
                }
                let resolved = expression_values(Some(body), semantic, constants, &mapped, seen);
                if resolved.is_empty() { return Vec::new() }
                output.extend(resolved);
            }
            unique(output)
        }
        Expression::ConditionalExpression(value) => {
            let a = expression_values(Some(&value.consequent), semantic, constants, bindings, seen);
            let b = expression_values(Some(&value.alternate), semantic, constants, bindings, seen);
            if a.is_empty() || b.is_empty() { Vec::new() } else { unique(a.into_iter().chain(b).collect()) }
        }
        Expression::LogicalExpression(value) => {
            let left = match &value.left {
                Expression::ComputedMemberExpression(member) if value.operator == LogicalOperator::Coalesce
                    && expression_values(Some(&member.expression), semantic, constants, bindings, seen).is_empty() => &member.object,
                left => left,
            };
            let a = expression_values(Some(left), semantic, constants, bindings, seen);
            let b = expression_values(Some(&value.right), semantic, constants, bindings, seen);
            if a.is_empty() || b.is_empty() { Vec::new() } else { unique(a.into_iter().chain(b).collect()) }
        }
        Expression::ParenthesizedExpression(value) => expression_values(Some(&value.expression), semantic, constants, bindings, seen),
        Expression::TSAsExpression(value) => expression_values(Some(&value.expression), semantic, constants, bindings, seen),
        Expression::TSSatisfiesExpression(value) => expression_values(Some(&value.expression), semantic, constants, bindings, seen),
        Expression::TSNonNullExpression(value) => expression_values(Some(&value.expression), semantic, constants, bindings, seen),
        _ => Vec::new(),
    }
}

fn bind_value(pattern: &BindingPattern<'_>, values: Values, bindings: &mut Bindings) {
    if let Some(symbol) = binding_symbol(pattern) { bindings.insert(symbol, values); }
}

fn callback_parameter<'a, 'n>(expression: &'n Expression<'a>) -> Option<&'n BindingPattern<'a>> {
    let params = match expression {
        Expression::ArrowFunctionExpression(function) => &function.params,
        Expression::FunctionExpression(function) => &function.params,
        _ => return None,
    };
    Some(&params.items.first()?.pattern)
}

fn callback<'a, 'n>(expression: &'n Expression<'a>) -> Option<(&'n BindingPattern<'a>, &'n Expression<'a>)> {
    fn return_value<'a, 'n>(statements: &'n [Statement<'a>]) -> Option<&'n Expression<'a>> {
        let Statement::ReturnStatement(statement) = statements.iter().find(|statement| matches!(statement, Statement::ReturnStatement(_)))? else { return None };
        statement.argument.as_ref()
    }
    let parameter = callback_parameter(expression)?;
    let value = match expression {
        Expression::ArrowFunctionExpression(function) => {
            match &function.body {
                oxc_ast::ast::ArrowFunctionBody::FunctionBody(body) => return_value(&body.statements)?,
                body => body.as_expression()?,
            }
        }
        Expression::FunctionExpression(function) => return_value(&function.body.as_ref()?.statements)?,
        _ => return None,
    };
    Some((parameter, value))
}

enum CollectionItem {
    Value(Values),
    Entry(String, Values),
}

fn collection_items<'a>(
    collection: &'a Expression<'a>, semantic: &Semantic, constants: &Consts<'a>, bindings: &Bindings,
    seen: &mut HashSet<SymbolId>,
) -> Vec<CollectionItem> {
    if let Expression::CallExpression(call) = collection {
        if let Expression::StaticMemberExpression(method) = &call.callee {
            let name = method.property.name.as_str();
            if matches!(name, "keys" | "values" | "entries") && matches!(&method.object, Expression::Identifier(id) if id.name == "Object") {
                return object_values(call.arguments.first().and_then(Argument::as_expression), semantic, constants, seen)
                    .unwrap_or_default().into_iter().map(|(key, value)| {
                        if name == "keys" {
                            return CollectionItem::Value(vec![key]);
                        }
                        let values = expression_values(Some(value), semantic, constants, bindings, seen);
                        if name == "values" { CollectionItem::Value(values) } else { CollectionItem::Entry(key, values) }
                    }).collect();
            }
        }
    }
    expression_values(Some(collection), semantic, constants, bindings, seen).into_iter()
        .map(|value| CollectionItem::Value(vec![value])).collect()
}

fn fragments<'a>(expression: Option<&'a Expression<'a>>, semantic: &Semantic, constants: &Consts<'a>, seen: &mut HashSet<SymbolId>) -> Values {
    let Some(expression) = expression else { return Vec::new() };
    match expression {
        Expression::StringLiteral(s) => vec![s.value.as_str().unwrap_or_default().to_owned()],
        Expression::TemplateLiteral(t) => t.quasis.iter().map(|q| q.value.cooked.and_then(|s| s.as_str()).unwrap_or_default().to_owned()).collect(),
        Expression::BinaryExpression(x) if x.operator == BinaryOperator::Addition => fragments(Some(&x.left), semantic, constants, seen).into_iter().chain(fragments(Some(&x.right), semantic, constants, seen)).collect(),
        Expression::ConditionalExpression(x) => fragments(Some(&x.consequent), semantic, constants, seen).into_iter().chain(fragments(Some(&x.alternate), semantic, constants, seen)).collect(),
        Expression::LogicalExpression(x) => fragments(Some(&x.left), semantic, constants, seen).into_iter().chain(fragments(Some(&x.right), semantic, constants, seen)).collect(),
        Expression::Identifier(id) => {
            let Some(symbol) = symbol_for_identifier(semantic, id) else { return Vec::new() };
            let Some((initializer, _)) = constants.get(&symbol) else { return Vec::new() };
            if !seen.insert(symbol) { return Vec::new() }
            let result = fragments(Some(initializer), semantic, constants, seen);
            seen.remove(&symbol);
            result
        }
        Expression::ParenthesizedExpression(x) => fragments(Some(&x.expression), semantic, constants, seen),
        Expression::TSAsExpression(x) => fragments(Some(&x.expression), semantic, constants, seen),
        Expression::TSSatisfiesExpression(x) => fragments(Some(&x.expression), semantic, constants, seen),
        Expression::TSNonNullExpression(x) => fragments(Some(&x.expression), semantic, constants, seen),
        _ => Vec::new(),
    }
}

fn property_key(property: &ObjectProperty<'_>) -> Option<String> {
    match &property.key {
        PropertyKey::StaticIdentifier(key) => Some(key.name.as_str().to_owned()),
        PropertyKey::StaticStringLiteral(key) => Some(key.value.as_str().unwrap_or_default().to_owned()),
        PropertyKey::StaticNumericLiteral(key) => Some(key.value.to_string()),
        key => key.as_expression().and_then(static_key),
    }
}

fn static_key(expression: &Expression<'_>) -> Option<String> {
    match expression {
        Expression::StringLiteral(value) => value.value.as_str().map(str::to_owned),
        Expression::NumericLiteral(value) => Some(value.value.to_string()),
        Expression::StaticMemberExpression(value) => match &value.object {
            Expression::Identifier(object) => Some(format!("@{}.{}", object.name.as_str(), value.property.name.as_str())),
            _ => None,
        },
        _ => None,
    }
}

fn object_values<'a>(expression: Option<&'a Expression<'a>>, semantic: &Semantic, constants: &Consts<'a>, seen: &mut HashSet<SymbolId>) -> Option<ObjectValues<'a>> {
    match expression? {
        Expression::ObjectExpression(object) => {
            let mut result = Vec::new();
            for item in &object.properties {
                let ObjectPropertyKind::ObjectProperty(property) = item else { return None };
                let key = property_key(property)?;
                if result.iter().any(|item: &(String, _)| item.0 == key) { return None }
                result.push((key, &property.value));
            }
            Some(result)
        }
        Expression::Identifier(id) => {
            let symbol = symbol_for_identifier(semantic, id)?;
            let (initializer, is_const) = constants.get(&symbol)?;
            if !is_const || !seen.insert(symbol) { return None }
            let result = object_values(Some(initializer), semantic, constants, seen);
            seen.remove(&symbol);
            result
        }
        Expression::ParenthesizedExpression(x) => object_values(Some(&x.expression), semantic, constants, seen),
        Expression::TSAsExpression(x) => object_values(Some(&x.expression), semantic, constants, seen),
        Expression::TSSatisfiesExpression(x) => object_values(Some(&x.expression), semantic, constants, seen),
        Expression::TSNonNullExpression(x) => object_values(Some(&x.expression), semantic, constants, seen),
        _ => None,
    }
}

fn prop<'a>(expression: &'a Expression<'a>, key: &str) -> Option<&'a Expression<'a>> {
    let Expression::ObjectExpression(object) = expression else { return None };
    object.properties.iter().find_map(|item| {
        let ObjectPropertyKind::ObjectProperty(property) = item else { return None };
        matches!(&property.key, PropertyKey::StaticIdentifier(id) if id.name == key).then_some(&property.value)
    })
}

fn binding_symbol(pattern: &BindingPattern<'_>) -> Option<SymbolId> {
    if let BindingPattern::BindingIdentifier(identifier) = pattern {
        Some(identifier.symbol_id())
    } else { None }
}

struct ConstCollector<'a> { constants: Consts<'a> }
impl<'a> Visit<'a> for ConstCollector<'a> {
    fn visit_variable_declaration(&mut self, declaration: &oxc_ast::ast::VariableDeclaration<'a>) {
        let declaration = self.alloc(declaration);
        let is_const = declaration.kind == oxc_ast::ast::VariableDeclarationKind::Const;
        for item in &declaration.declarations {
            if let (Some(symbol), Some(initializer)) = (binding_symbol(&item.id), item.init.as_ref()) {
                self.constants.insert(symbol, (initializer, is_const));
            }
        }
        walk::walk_variable_declaration(self, declaration);
    }
}

#[derive(Clone)]
struct TBinding { namespace: Option<String>, unknown_namespace: bool, dynamic_namespace: bool, prefix: Option<String>, dynamic_prefix: bool }

struct Checker<'a, 's> {
    source: &'s str,
    app: Option<&'s str>,
    shared: bool,
    semantic: &'s Semantic<'s>,
    locales: &'s Locales<'s>,
    constants: &'s Consts<'a>,
    report: &'s mut dyn FnMut(usize, String, usize),
    translations: HashMap<SymbolId, TBinding>,
    i18next: HashSet<SymbolId>,
    schemas: HashSet<SymbolId>,
    map_bindings: Bindings,
    locale_error: RefCell<Option<String>>,
}
impl<'a, 's> Checker<'a, 's> {
    fn resolve(&self, expression: Option<&'a Expression<'a>>) -> Values { expression_values(expression, self.semantic, self.constants, &self.map_bindings, &mut HashSet::new()) }
    fn text_fragments(&self, expression: Option<&'a Expression<'a>>) -> Values { fragments(expression, self.semantic, self.constants, &mut HashSet::new()) }
    fn default_ns(&self, app: &str) -> Option<String> { match self.locales.default_namespace(app) { Ok(value) => value, Err(error) => { self.locale_error.borrow_mut().get_or_insert_with(|| error.to_string()); None } } }
    fn locale(&self, app: &str, ns: &str, language: &str) -> Option<Rc<serde_json::Value>> { match self.locales.resources(app, ns, language) { Ok(value) => value, Err(error) => { self.locale_error.borrow_mut().get_or_insert_with(|| error.to_string()); None } } }
    fn emit(&mut self, span: oxc_span::Span, message: impl Into<String>) { report_span(self.source, span, message, self.report); }
    fn hardcoded(&mut self, span: oxc_span::Span, values: Values, message: &str) { if values.iter().any(|value| has_language_text(value)) { self.emit(span, message.to_owned()); } }
    fn schema_chain(&self, expression: &Expression<'a>) -> bool {
        match expression {
            Expression::Identifier(id) => symbol_for_identifier(self.semantic, id).is_some_and(|symbol| self.schemas.contains(&symbol)),
            Expression::StaticMemberExpression(x) => self.schema_chain(&x.object),
            Expression::ComputedMemberExpression(x) => self.schema_chain(&x.object),
            Expression::CallExpression(x) => self.schema_chain(&x.callee),
            _ => false,
        }
    }
    fn translation_binding(&self, call: &CallExpression<'a>) -> Option<TBinding> {
        let Expression::Identifier(callee) = &call.callee else { return None };
        symbol_for_identifier(self.semantic, callee).and_then(|symbol| self.translations.get(&symbol).cloned())
    }
    fn i18next_call(&self, call: &CallExpression<'a>) -> bool {
        let Expression::StaticMemberExpression(member) = &call.callee else { return false };
        if member.property.name != "t" { return false }
        let Expression::Identifier(object) = &member.object else { return false };
        symbol_for_identifier(self.semantic, object).is_some_and(|symbol| self.i18next.contains(&symbol))
    }
    fn check_t(&mut self, call: &'a CallExpression<'a>, binding: Option<&TBinding>) {
        let fallback_string = call.arguments.get(1).is_some_and(|arg| matches!(arg, Argument::StringLiteral(_)));
        if fallback_string { self.emit(call.span, "Không dùng chuỗi fallback làm đối số thứ hai của hàm dịch."); }
        let options = call.arguments.get(1).and_then(Argument::as_expression);
        if options.is_some_and(|options| prop(options, "defaultValue").is_some()) { self.emit(call.span, "Không dùng defaultValue làm fallback cho khóa i18n."); }
        let keys = self.resolve(call.arguments.first().and_then(Argument::as_expression));
        if keys.is_empty() {
            let name = match &call.callee { Expression::Identifier(id) => id.name.as_str(), _ => "undefined" };
            self.emit(call.span, format!("Không phân giải được khóa i18n động của \"{name}\"; chỉ chấp nhận literal hoặc tập hữu hạn."));
            return;
        }
        let namespace_option = options.and_then(|options| prop(options, "ns"));
        let option_namespaces = namespace_option.map(|value| self.resolve(Some(value)));
        let context = options.and_then(|options| prop(options, "context"));
        let contexts = context.map(|value| self.resolve(Some(value))).unwrap_or_else(|| vec![String::new()]);
        let plural = options.is_some_and(|options| prop(options, "count").is_some());
        for raw in keys {
            let mut namespace = binding.and_then(|value| value.namespace.clone()).or_else(|| self.app.and_then(|app| self.default_ns(app)));
            let mut dynamic_ns = binding.is_some_and(|value| value.dynamic_namespace);
            if let Some(values) = &option_namespaces { namespace = (values.len() == 1).then(|| values[0].clone()); dynamic_ns = namespace.is_none(); }
            let (mut key, explicit_ns) = raw.split_once(':').map(|(ns, key)| (key.split(':').next().unwrap_or_default().to_owned(), Some(ns.to_owned()))).unwrap_or((raw.clone(), None));
            if let Some(ns) = explicit_ns.as_ref() { namespace = Some(ns.clone()); dynamic_ns = false; }
            if explicit_ns.is_none() {
                if binding.is_some_and(|value| value.dynamic_prefix) { self.emit(call.span, format!("Không phân giải được keyPrefix của khóa i18n \"{raw}\".")); continue; }
                if let Some(prefix) = binding.and_then(|value| value.prefix.as_deref()) { key = format!("{prefix}.{key}"); }
            }
            if dynamic_ns || (binding.is_some_and(|value| value.unknown_namespace) && namespace_option.is_none() && explicit_ns.is_none()) || (namespace.as_deref().is_none_or(str::is_empty) && !self.shared) {
                self.emit(call.span, format!("Không phân giải được namespace i18n của khóa \"{raw}\".")); continue;
            }
            if key.is_empty() || (namespace.is_none() && !self.shared) { self.emit(call.span, format!("Khóa i18n \"{raw}\" không có namespace hoặc key hợp lệ.")); continue; }
            if contexts.is_empty() { self.emit(call.span, format!("Không phân giải được context i18n của khóa \"{}:{}\".", namespace.as_deref().unwrap_or(""), key)); continue; }
            let apps: Vec<&str> = if self.shared {
                i18n_locale::APPS.iter().copied().filter(|candidate| {
                    namespace.clone().or_else(|| self.default_ns(candidate)).is_some_and(|ns| ["en", "vi"].iter().any(|lang| self.locale(candidate, &ns, lang).is_some()))
                }).collect()
            } else { self.app.into_iter().collect() };
            if apps.is_empty() { self.emit(call.span, format!("Không tìm thấy ứng dụng tiêu thụ có bundle i18n cho namespace \"{}\".", namespace.as_deref().unwrap_or("mặc định"))); continue; }
            for app in apps {
                let Some(ns) = namespace.clone().or_else(|| self.default_ns(app)) else { continue };
                for ctx in &contexts {
                    for language in ["en", "vi"] {
                        let resources = self.locale(app, &ns, language);
                        let context_key = if ctx.is_empty() { key.clone() } else { format!("{key}_{ctx}") };
                        let categories: &[&str] = if plural { if language == "en" { &["one", "other"] } else { &["other"] } } else { &[] };
                        let exists = i18n_locale::has_key(resources.as_deref(), &context_key, categories) || (!ctx.is_empty() && i18n_locale::has_key(resources.as_deref(), &key, categories));
                        if resources.is_none() {
                            self.emit(call.span, format!("Namespace \"{ns}\" chưa được đăng ký đúng locale {language} trong ứng dụng {app}."));
                        } else if !exists {
                            self.emit(call.span, format!("Thiếu hoặc rỗng khóa i18n \"{ns}:{context_key}\" trong locale {language} của ứng dụng {app}."));
                        }
                    }
                }
            }
        }
    }
}

fn regex_placeholder(value: &str) -> bool {
    static REGEX: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^\^\[(?:[A-Za-z]-[A-Za-z]|[0-9]-[0-9]|_|\\[dws])+\](?:[+*?]|\{\d+(?:,\d*)?\})\$$").unwrap()
    });
    REGEX.is_match(value)
}

fn has_language_text(value: &str) -> bool {
    static LETTER: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| Regex::new(r"\p{L}").unwrap());
    LETTER.is_match(value)
}

impl<'a> Visit<'a> for Checker<'a, '_> {
    fn visit_import_declaration(&mut self, item: &oxc_ast::ast::ImportDeclaration<'a>) {
        let module = item.source.value.as_str().unwrap_or_default();
        for specifier in item.specifiers.iter().flatten() {
            let local = match specifier {
                oxc_ast::ast::ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => &s.local,
                oxc_ast::ast::ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => &s.local,
                oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(s) => &s.local,
            };
            let symbol = local.symbol_id();
            if module.starts_with("i18next") {
                if matches!(specifier, oxc_ast::ast::ImportDeclarationSpecifier::ImportDefaultSpecifier(_)) { self.i18next.insert(symbol); }
            }
            if module == "zod" || module.starts_with("zod/") || module == "yup" || module.starts_with("yup/") {
                self.schemas.insert(symbol);
            }
        }
        walk::walk_import_declaration(self, item);
    }
    fn visit_formal_parameter(&mut self, item: &oxc_ast::ast::FormalParameter<'a>) {
        if let Some(annotation) = &item.type_annotation {
            if let TSType::TSTypeReference(reference) = &annotation.type_annotation {
                let name = match &reference.type_name {
                    TSTypeName::IdentifierReference(id) => id.name.as_str(),
                    TSTypeName::QualifiedName(name) => name.right.name.as_str(),
                    _ => "",
                };
                if name == "TFunction" {
                    if let Some(symbol) = binding_symbol(&item.pattern) {
                        self.translations.insert(symbol, TBinding { namespace: None, unknown_namespace: true, dynamic_namespace: false, prefix: None, dynamic_prefix: false });
                    }
                }
            }
        }
        walk::walk_formal_parameter(self, item);
    }
    fn visit_variable_declarator(&mut self, item: &oxc_ast::ast::VariableDeclarator<'a>) {
        let item = self.alloc(item);
        if let (BindingPattern::ObjectPattern(pattern), Some(Expression::CallExpression(call))) = (&item.id, item.init.as_ref()) {
            if matches!(&call.callee, Expression::Identifier(id) if id.name == "useTranslation") {
                let has_ns = !call.arguments.is_empty();
                let namespace = if has_ns {
                    call.arguments.first().and_then(Argument::as_expression).and_then(|value| {
                        let value = match value { Expression::ArrayExpression(array) => array.elements.first()?.as_expression()?, _ => value };
                        match value { Expression::StringLiteral(literal) => literal.value.as_str().map(str::to_owned), _ => None }
                    })
                } else { self.app.and_then(|app| self.default_ns(app)) };
                let options = call.arguments.get(1).and_then(Argument::as_expression);
                let prefix_expr = options.and_then(|options| prop(options, "keyPrefix"));
                let prefixes = prefix_expr.map(|value| self.resolve(Some(value))).unwrap_or_default();
                for property in &pattern.properties {
                    if property.key.static_name().is_some_and(|name| name == "t") {
                        if let Some(symbol) = binding_symbol(&property.value) {
                            self.translations.insert(symbol, TBinding { namespace: namespace.clone(), unknown_namespace: false, dynamic_namespace: has_ns && namespace.is_none(), prefix: (prefixes.len() == 1).then(|| prefixes[0].clone()), dynamic_prefix: prefix_expr.is_some() && prefixes.len() != 1 });
                        }
                    }
                }
            }
        }
        walk::walk_variable_declarator(self, item);
    }
    fn visit_call_expression(&mut self, item: &CallExpression<'a>) {
        let item = self.alloc(item);
        let binding = self.translation_binding(item);
        if binding.is_some() || self.i18next_call(item) { self.check_t(item, binding.as_ref()); }
        let (name, object) = match &item.callee {
            Expression::StaticMemberExpression(member) => match &member.object {
                Expression::Identifier(id) => (Some(member.property.name.as_str()), Some(id.name.as_str())),
                _ => (None, None),
            },
            Expression::Identifier(id) => (Some(id.name.as_str()), None),
            _ => (None, None),
        };
        if name.is_some_and(|name| matches!(name, "toast" | "notify" | "notification" | "success" | "error" | "warning" | "info")) {
            if !object.is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "console" | "logger" | "log")) {
                for argument in &item.arguments {
                    let values = self.text_fragments(argument.as_expression());
                    self.hardcoded(item.span, values, "Thông báo giao diện hoặc thông báo kiểm tra dữ liệu phải dùng khóa i18n.");
                }
            }
        }
        if let Expression::StaticMemberExpression(member) = &item.callee {
            if member.property.name == "map" {
                let symbol = item.arguments.first().and_then(Argument::as_expression)
                    .and_then(callback_parameter).and_then(binding_symbol);
                if let Some(symbol) = symbol {
                    let values = self.resolve(Some(&member.object));
                    if !values.is_empty() {
                        let previous = self.map_bindings.insert(symbol, values);
                        walk::walk_call_expression(self, item);
                        if let Some(previous) = previous {
                            self.map_bindings.insert(symbol, previous);
                        } else {
                            self.map_bindings.remove(&symbol);
                        }
                        return;
                    }
                }
            }
            if matches!(member.property.name.as_str(), "min" | "max" | "email" | "regex" | "required") && self.schema_chain(&member.object) {
                let index = if matches!(member.property.name.as_str(), "email" | "required") { 0 } else { 1 };
                let values = item.arguments.get(index).and_then(Argument::as_expression).map(|value| self.text_fragments(Some(value))).unwrap_or_default();
                self.hardcoded(item.span, values, "Thông báo giao diện hoặc thông báo kiểm tra dữ liệu phải dùng khóa i18n.");
            }
        }
        walk::walk_call_expression(self, item);
    }
    fn visit_jsx_text(&mut self, item: &oxc_ast::ast::JSXText<'a>) {
        if has_language_text(item.value.as_str()) { self.emit(item.span, "Văn bản giao diện JSX phải dùng khóa i18n."); }
        walk::walk_jsx_text(self, item);
    }
    fn visit_jsx_child(&mut self, item: &JSXChild<'a>) {
        let item = self.alloc(item);
        if let JSXChild::ExpressionContainer(container) = item {
            let values = self.text_fragments(container.expression.as_expression());
            self.hardcoded(container.span, values, "Văn bản giao diện JSX phải dùng khóa i18n.");
        }
        walk::walk_jsx_child(self, item);
    }
    fn visit_jsx_attribute(&mut self, item: &oxc_ast::ast::JSXAttribute<'a>) {
        let item = self.alloc(item);
        let name = match &item.name { JSXAttributeName::Identifier(name) => name.name.as_str(), _ => "" };
        if matches!(name, "title" | "placeholder" | "tooltip" | "aria-label" | "aria-description" | "label" | "description" | "helperText" | "emptyText" | "noOptionsMessage" | "loadingMessage" | "alt") {
            let hardcoded = |value: &str| has_language_text(value) && !(name == "placeholder" && regex_placeholder(value));
            let present = match &item.value {
                Some(JSXAttributeValue::StringLiteral(value)) => value.value.as_str().is_some_and(hardcoded),
                Some(JSXAttributeValue::ExpressionContainer(value)) => self.text_fragments(value.expression.as_expression()).iter().any(|value| hardcoded(value)),
                _ => false,
            };
            if present {
                self.emit(item.span, format!("Thuộc tính giao diện \"{name}\" không được chứa văn bản hardcode."));
            }
        }
        walk::walk_jsx_attribute(self, item);
    }
    fn visit_object_property(&mut self, item: &ObjectProperty<'a>) {
        let item = self.alloc(item);
        if let PropertyKey::StaticIdentifier(name) = &item.key {
            if matches!(name.name.as_str(), "label" | "title" | "placeholder" | "tooltip" | "description" | "message" | "error" | "success" | "emptyText" | "ariaLabel" | "header") {
                let values = self.text_fragments(Some(&item.value));
                self.hardcoded(item.span, values, &format!("Giá trị giao diện \"{}\" không được chứa văn bản hardcode.", name.name));
            }
        }
        walk::walk_object_property(self, item);
    }
}

pub(crate) fn check(file: &str, source: &str, program: &Program<'_>, locales: &Locales<'_>, report: &mut dyn FnMut(usize, String, usize)) -> Result<(), String> {
    let app = file.strip_prefix("frontend/").and_then(|rest| rest.split('/').next()).filter(|app| i18n_locale::APPS.contains(app));
    let shared = file.starts_with("frontend/shared/");
    let in_app_source = app.is_some_and(|app| file.starts_with(&format!("frontend/{app}/src/")));
    if !shared && !in_app_source { return Ok(()) }
    let semantic_return = SemanticBuilder::new().build(program);
    if !semantic_return.diagnostics.is_empty() {
        return Err(format!("Không thể phân tích scope i18n trong {file}: {}", semantic_return.diagnostics.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")));
    }
    let semantic = semantic_return.semantic;
    let mut collector = ConstCollector { constants: HashMap::new() };
    collector.visit_program(program);
    let constants = collector.constants;
    let mut checker = Checker { source, app, shared, semantic: &semantic, locales, constants: &constants, report, translations: HashMap::new(), i18next: HashSet::new(), schemas: HashSet::new(), map_bindings: HashMap::new(), locale_error: RefCell::new(None) };
    checker.visit_program(program);
    if let Some(error) = checker.locale_error.borrow().as_ref() { return Err(format!("Không thể tải locale i18n: {error}")); }
    Ok(())
}

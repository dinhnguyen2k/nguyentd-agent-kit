use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

pub(crate) const APPS: [&str; 7] = ["bizdoc", "crm", "erp", "helpdesk", "hrm", "interactive", "workflow"];
const LANGUAGES: [&str; 2] = ["en", "vi"];
type Read<'a> = &'a dyn Fn(&str) -> Result<Option<Rc<str>>, String>;
type Report<'a> = &'a mut dyn FnMut(usize, String, usize);

#[derive(Clone)]
struct Module {
    value: Rc<Value>,
    files: BTreeSet<String>,
}

struct Import {
    language: &'static str,
    target: String,
    line: usize,
}

struct Namespace {
    name: Option<String>,
    binding: Option<String>,
    line: usize,
}

#[derive(Default)]
struct Config {
    default_ns: Option<String>,
    imports: Vec<Import>,
    bindings: HashMap<String, usize>,
    namespaces: HashMap<&'static str, Vec<Namespace>>,
    line: usize,
}

pub(crate) struct Locales<'a> {
    read: Read<'a>,
    configs: RefCell<HashMap<String, Option<Rc<Config>>>>,
    modules: RefCell<HashMap<String, Rc<Module>>>,
}

impl<'a> Locales<'a> {
    pub(crate) fn new(read: Read<'a>) -> Self {
        Self { read, configs: RefCell::new(HashMap::new()), modules: RefCell::new(HashMap::new()) }
    }

    fn config(&self, app: &str) -> Result<Option<Rc<Config>>, String> {
        if let Some(config) = self.configs.borrow().get(app) {
            return Ok(config.clone());
        }
        let file = format!("frontend/{app}/src/i18n/index.ts");
        let config = (self.read)(&file)?.and_then(|source| {
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, &source, SourceType::ts()).parse();
            (!parsed.fatal_error && parsed.diagnostics.is_empty())
                .then(|| Rc::new(read_config(&source, &parsed.program)))
        });
        self.configs.borrow_mut().insert(app.into(), config.clone());
        Ok(config)
    }

    pub(crate) fn default_namespace(&self, app: &str) -> Result<Option<String>, String> {
        Ok(self.config(app)?.and_then(|config| config.default_ns.clone()))
    }

    pub(crate) fn resources(&self, app: &str, namespace: &str, language: &str) -> Result<Option<Rc<Value>>, String> {
        let Some(config) = self.config(app)? else { return Ok(None) };
        let Some(import) = config.namespaces.get(language).and_then(|namespaces| {
            let entry = namespaces.iter().find(|entry| entry.name.as_deref() == Some(namespace))?;
            imported(&config, entry, language)
        }) else { return Ok(None) };
        Ok(self.load_import(&format!("frontend/{app}/src/i18n"), &import.target, &mut HashSet::new())?
            .map(|module| Rc::clone(&module.value)))
    }

    fn load_import(&self, directory: &str, target: &str, seen: &mut HashSet<String>) -> Result<Option<Rc<Module>>, String> {
        let base = if let Some(target) = target.strip_prefix("@shared/locales/") {
            Path::new("frontend/shared/locales").join(target)
        } else {
            Path::new(directory).join(target)
        };
        let base = crate::common::lexically_normalize(&base);
        let Some(base) = base.to_str().filter(|base| base.starts_with("frontend/")) else {
            return Ok(None);
        };
        if Path::new(base).extension().is_some() {
            return self.load_module(base, seen);
        }
        let json = format!("{base}.json");
        if (self.read)(&json)?.is_some() {
            return self.load_module(&json, seen);
        }
        self.load_module(&format!("{base}.ts"), seen)
    }

    fn load_module(&self, file: &str, seen: &mut HashSet<String>) -> Result<Option<Rc<Module>>, String> {
        if seen.contains(file) {
            return Ok(None);
        }
        if let Some(module) = self.modules.borrow().get(file) {
            return Ok(Some(Rc::clone(module)));
        }
        let Some(source) = (self.read)(file)? else { return Ok(None) };
        let module = if file.ends_with(".json") {
            serde_json::from_str(&source).ok().map(|value| Module { value: Rc::new(value), files: BTreeSet::new() })
        } else if file.ends_with(".ts") {
            seen.insert(file.into());
            let module = self.load_ts(file, &source, seen);
            seen.remove(file);
            module?
        } else {
            None
        };
        Ok(module.map(|mut module| {
            module.files.insert(file.into());
            let module = Rc::new(module);
            self.modules.borrow_mut().insert(file.into(), Rc::clone(&module));
            module
        }))
    }

    fn load_ts(&self, file: &str, source: &str, seen: &mut HashSet<String>) -> Result<Option<Module>, String> {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        if parsed.fatal_error || !parsed.diagnostics.is_empty() {
            return Ok(None);
        }
        let directory = file.rsplit_once('/').map_or("", |(directory, _)| directory);
        let mut imports = HashMap::new();
        for statement in &parsed.program.body {
            let Statement::ImportDeclaration(import) = statement else { continue };
            if import.import_kind == ImportOrExportKind::Type {
                continue;
            }
            let binding = import.specifiers.iter().flatten().find_map(|specifier| {
                let ImportDeclarationSpecifier::ImportDefaultSpecifier(specifier) = specifier else { return None };
                Some(specifier.local.name.as_str())
            });
            if let (Some(binding), Some(target)) = (binding, import.source.value.as_str()) {
                if let Some(module) = self.load_import(directory, target, seen)? {
                    imports.insert(binding, module);
                }
            }
        }
        for statement in &parsed.program.body {
            match statement {
                Statement::ExportDefaultDeclaration(export) => {
                    return Ok(export.declaration.as_expression().and_then(|expression| resolve_expression(expression, &imports)));
                }
                Statement::ExportFromDeclaration(export) => {
                    if let Some(target) = export.source.value.as_str() {
                        if export.specifiers.iter().any(|specifier| specifier.exported.name() == "default") {
                            return Ok(self.load_import(directory, target, seen)?.as_deref().cloned());
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(None)
    }

    fn registered(&self, file: &str, language: &str) -> Result<bool, String> {
        let owner = file.split('/').nth(1).unwrap_or_default();
        for app in APPS.into_iter().filter(|app| owner == "shared" || *app == owner) {
            let Some(config) = self.config(app)? else { continue };
            if let Some(namespaces) = config.namespaces.get(language) {
                let directory = format!("frontend/{app}/src/i18n");
                for import in namespaces.iter().filter_map(|namespace| imported(&config, namespace, language)) {
                    if self.load_import(&directory, &import.target, &mut HashSet::new())?
                        .is_some_and(|module| module.files.contains(file)) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn check_registration(&self, file: &str, source: &str, program: &Program<'_>, report: Report<'_>) -> Result<(), String> {
        let config = read_config(source, program);
        let directory = file.rsplit_once('/').map_or("", |(directory, _)| directory);
        let used_imports: BTreeSet<_> = config.bindings.values().copied().collect();
        for index in used_imports {
            let import = &config.imports[index];
            if self.load_import(directory, &import.target, &mut HashSet::new())?.is_none() {
                report(import.line, format!("Không đọc được locale tĩnh {} từ module {}.", import.language, import.target), import.line);
            }
        }
        let mut namespace_languages: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for language in LANGUAGES {
            let Some(namespaces) = config.namespaces.get(language) else {
                report(config.line, format!("Thiếu resources cho locale {language} trong {file}."), config.line);
                continue;
            };
            for namespace in namespaces {
                match namespace.name.as_deref().filter(|_| imported(&config, namespace, language).is_some()) {
                    Some(name) => { namespace_languages.entry(name).or_default().insert(language); }
                    None => report(namespace.line, format!("Namespace i18n đăng ký không khớp locale {language} trong {file}."), namespace.line),
                }
            }
        }
        for (namespace, registered) in namespace_languages {
            for language in LANGUAGES {
                if !registered.contains(language) {
                    report(config.line, format!("Namespace \"{namespace}\" chưa được đăng ký cho locale {language} trong {file}."), config.line);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_json(&self, file: &str, source: &str, report: Report<'_>) -> Result<(), String> {
        let json: Value = match serde_json::from_str(source) {
            Ok(json) => json,
            Err(error) => {
                report(1, format!("JSON locale không hợp lệ: {error}"), 1);
                return Ok(());
            }
        };
        let Some(object) = json.as_object() else {
            report(1, "Locale JSON phải có root object chứa các bản dịch.".into(), 1);
            return Ok(());
        };
        if object.is_empty() {
            report(1, "Locale JSON không được rỗng.".into(), 1);
        }
        let Some((directory, suffix)) = file.split_once("/locales/") else { return Ok(()) };
        let Some((language, name)) = suffix.split_once('/') else { return Ok(()) };
        if !LANGUAGES.contains(&language) {
            return Ok(());
        }
        if !self.registered(file, language)? {
            report(1, format!("Locale không được đăng ký trong resources của app nào: {file}."), 1);
        }
        let opposite = if language == "en" { "vi" } else { "en" };
        let counterpart = format!("{directory}/locales/{opposite}/{name}");
        let Some(other) = (self.read)(&counterpart)?.filter(|text| !text.is_empty()) else {
            report(1, format!("Thiếu locale {opposite} tương ứng: {counterpart}."), 1);
            return Ok(());
        };
        let Ok(other) = serde_json::from_str(&other) else {
            report(1, format!("Locale đối ứng không phải JSON hợp lệ: {counterpart}."), 1);
            return Ok(());
        };
        let current_entries = grouped_entries(&json, report);
        let opposite_entries = grouped_entries(&other, report);
        for (entries, lang, path) in [
            (&current_entries, language, file), (&opposite_entries, opposite, counterpart.as_str()),
        ] {
            let required: &[&str] = if lang == "en" { &["one", "other"] } else { &["other"] };
            for (key, categories) in entries.iter().filter(|(_, categories)| !categories.is_empty()) {
                for category in required.iter().filter(|category| !categories.contains(**category)) {
                    report(1, format!("Locale {lang} thiếu plural category \"_{category}\" cho \"{key}\" trong {path}."), 1);
                }
            }
        }
        for key in current_entries.keys().filter(|key| !opposite_entries.contains_key(*key)) {
            report(1, format!("Locale {counterpart} thiếu key \"{key}\"."), 1);
        }
        for key in opposite_entries.keys().filter(|key| !current_entries.contains_key(*key)) {
            report(1, format!("Locale {file} thiếu key \"{key}\"."), 1);
        }
        Ok(())
    }
}

fn read_config(source: &str, program: &Program<'_>) -> Config {
    let mut config = Config { line: 1, ..Config::default() };
    for statement in &program.body {
        if let Statement::ImportDeclaration(import) = statement {
            let Some(target) = import.source.value.as_str() else { continue };
            let mut parts = target.rsplit('/');
            let Some(name) = parts.next() else { continue };
            let previous = parts.next();
            let Some(language) = LANGUAGES.into_iter().find(|lang| Some(*lang) == previous) else { continue };
            if name.is_empty() {
                continue;
            }
            let index = config.imports.len();
            config.imports.push(Import { language, target: target.into(), line: line_at(source, import.span.start) });
            for specifier in import.specifiers.iter().flatten() {
                let binding = match specifier {
                    ImportDeclarationSpecifier::ImportSpecifier(specifier) => &specifier.local,
                    ImportDeclarationSpecifier::ImportDefaultSpecifier(specifier) => &specifier.local,
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(specifier) => &specifier.local,
                };
                config.bindings.insert(binding.name.as_str().into(), index);
            }
        }
    }
    for statement in &program.body {
        let Statement::ExpressionStatement(expression) = statement else { continue };
        let Expression::CallExpression(call) = &expression.expression else { continue };
        let Expression::StaticMemberExpression(callee) = &call.callee else { continue };
        if callee.property.name != "init" {
            continue;
        }
        config.line = line_at(source, statement.span().start);
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else { break };
        config.default_ns = property(argument, "defaultNS").and_then(|value| match value {
            Expression::StringLiteral(literal) => literal.value.as_str().map(str::to_owned),
            _ => None,
        });
        for language in LANGUAGES {
            let Some(Expression::ObjectExpression(resources)) = property(argument, "resources").and_then(|v| property(v, language)) else { continue };
            let namespaces = resources.properties.iter().filter_map(|prop| {
                let ObjectPropertyKind::ObjectProperty(prop) = prop else { return None };
                let binding = match &prop.value {
                    Expression::Identifier(id) => Some(id.name.as_str().into()),
                    _ => None,
                };
                Some(Namespace {
                    name: key_name(&prop.key).map(str::to_owned),
                    binding,
                    line: line_at(source, prop.span.start),
                })
            }).collect();
            config.namespaces.insert(language, namespaces);
        }
        break;
    }
    config
}

fn imported<'a>(config: &'a Config, namespace: &Namespace, language: &str) -> Option<&'a Import> {
    let index = config.bindings.get(namespace.binding.as_deref()?)?;
    let import = &config.imports[*index];
    (import.language == language).then_some(import)
}

fn resolve_expression(expression: &Expression<'_>, imports: &HashMap<&str, Rc<Module>>) -> Option<Module> {
    let mut files = BTreeSet::new();
    let value = match expression {
        Expression::StringLiteral(literal) => Value::String(literal.value.as_str()?.into()),
        Expression::NumericLiteral(literal) => Value::Number(serde_json::Number::from_f64(literal.value)?),
        Expression::BooleanLiteral(literal) => Value::Bool(literal.value),
        Expression::NullLiteral(_) => Value::Null,
        Expression::Identifier(id) => return imports.get(id.name.as_str()).map(|module| module.as_ref().clone()),
        Expression::ObjectExpression(object) => {
            let mut values = Map::new();
            for prop in &object.properties {
                match prop {
                    ObjectPropertyKind::SpreadProperty(spread) => {
                        let child = resolve_expression(&spread.argument, imports)?;
                        values.extend(child.value.as_object()?.clone());
                        files.extend(child.files);
                    }
                    ObjectPropertyKind::ObjectProperty(prop) if !prop.key.is_computed() => {
                        let child = resolve_expression(&prop.value, imports)?;
                        values.insert(key_name(&prop.key)?.into(), child.value.as_ref().clone());
                        files.extend(child.files);
                    }
                    _ => return None,
                }
            }
            Value::Object(values)
        }
        _ => return None,
    };
    Some(Module { value: Rc::new(value), files })
}

fn key_name<'a>(key: &'a PropertyKey<'_>) -> Option<&'a str> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
        PropertyKey::StaticStringLiteral(literal) => literal.value.as_str(),
        _ => None,
    }
}

fn property<'a, 'b>(value: &'a Expression<'b>, name: &str) -> Option<&'a Expression<'b>> {
    let Expression::ObjectExpression(object) = value else { return None };
    object.properties.iter().find_map(|prop| {
        let ObjectPropertyKind::ObjectProperty(prop) = prop else { return None };
        matches!(&prop.key, PropertyKey::StaticIdentifier(id) if id.name == name).then_some(&prop.value)
    })
}

fn line_at(source: &str, offset: u32) -> usize {
    crate::common::byte_offset_to_line_col(source, offset as usize).0
}

fn grouped_entries(value: &Value, report: Report<'_>) -> BTreeMap<String, BTreeSet<&'static str>> {
    fn flatten<'a>(value: &'a Value, prefix: String, result: &mut BTreeMap<String, &'a Value>) {
        if let Value::Object(object) = value {
            for (key, child) in object {
                let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
                flatten(child, path, result);
            }
        } else {
            result.insert(prefix, value);
        }
    }
    let mut flattened = BTreeMap::new();
    flatten(value, String::new(), &mut flattened);
    let mut groups = BTreeMap::<String, BTreeSet<&str>>::new();
    for (key, text) in flattened {
        if !text.as_str().is_some_and(|text| !text.trim().is_empty()) {
            report(1, format!("Locale key \"{key}\" phải có nội dung chuỗi không rỗng."), 1);
        }
        let plural = key.rsplit_once('_').and_then(|(key, suffix)| {
            let category = ["zero", "one", "two", "few", "many", "other"].into_iter().find(|category| *category == suffix)?;
            Some((key.strip_suffix("_ordinal").unwrap_or(key), category))
        });
        if let Some((key, category)) = plural {
            groups.entry(key.into()).or_default().insert(category);
        } else {
            groups.entry(key).or_default();
        }
    }
    groups
}

pub(crate) fn has_key(resources: Option<&Value>, key: &str, plural_categories: &[&str]) -> bool {
    let Some(mut value) = resources.filter(|value| value.is_object() || value.is_array()) else { return false };
    fn lookup<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
        match value {
            Value::Object(map) => map.get(key),
            Value::Array(items) => key.parse::<usize>().ok().and_then(|index| items.get(index)),
            _ => None,
        }
    }
    let mut parts = key.split('.').peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        let Some(child) = lookup(value, part) else {
            return last && !plural_categories.is_empty() && plural_categories.iter().all(|category| {
                lookup(value, &format!("{part}_{category}")).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            });
        };
        if last {
            return child.as_str().is_some_and(|s| !s.trim().is_empty());
        }
        value = child;
    }
    false
}

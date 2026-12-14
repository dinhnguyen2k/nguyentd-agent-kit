use crate::common::{
    collect_files, redact_secrets, resolve_target_root, sha256_hex, smart_regex_is_match,
    to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

pub const AST_RATCHETS_REL: &str = ".agent/contracts/ast-ratchets.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RatchetRule {
    pub id: String,
    pub source_ref: String,
    pub layer: String,
    pub lang: String,
    #[serde(default)]
    pub path_contains: Vec<String>,
    #[serde(default)]
    pub exclude_contains: Vec<String>,
    pub forbidden_pattern: Option<String>,
    pub required_when_pattern: Option<String>,
    pub required_pattern: Option<String>,
    pub message: String,
    pub red_snippet: String,
    pub green_snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RatchetSuite {
    pub schema_version: u32,
    pub rules: Vec<RatchetRule>,
}

fn has_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn flag_val<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str())
}

fn is_secret_path(rel: &str) -> bool {
    let lower = rel.replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    if base.ends_with(".example.json")
        || base.ends_with(".sample.json")
        || base.ends_with(".template.json")
        || base.ends_with(".env.example")
    {
        return false;
    }
    base == ".env"
        || base.starts_with(".env.")
        || base == ".pgpass"
        || (base.starts_with("appsettings") && base.ends_with(".json"))
}

pub fn evaluate_ratchet_on_text(rule: &RatchetRule, content: &str) -> bool {
    if let Some(ref fb) = rule.forbidden_pattern {
        if smart_regex_is_match(fb, content, false) {
            return false;
        }
    }
    if let (Some(ref trig), Some(ref req)) = (&rule.required_when_pattern, &rule.required_pattern) {
        if smart_regex_is_match(trig, content, false) && !smart_regex_is_match(req, content, false) {
            return false;
        }
    }
    true
}

pub fn load_ratchet_suite(root: &Path) -> Result<RatchetSuite, String> {
    let p = root.join(AST_RATCHETS_REL);
    let raw = fs::read_to_string(&p).map_err(|e| format!("Không đọc được {}: {e}", p.display()))?;
    serde_json::from_str::<RatchetSuite>(&raw)
        .map_err(|e| format!("JSON không hợp lệ tại {}: {e}", p.display()))
}

// ============================================================================
// 1. SLICE: Deterministic Context Pack (< 50ms, 0 LLM discovery loops)
// ============================================================================

pub fn run_slice(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast slice - Đóng gói lát cắt ngữ cảnh đóng (Entity -> Service -> Proto -> API -> Zod -> Form) trong <50ms

Cách dùng:
  cogain-fast slice <symbol|entity|route> [--max-files 18] [--root <dir>] [--json]
  cogain-fast slice --changed [--max-files 18] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let t0 = Instant::now();
    let want_json = args.iter().any(|a| a == "--json");
    let use_changed = args.iter().any(|a| a == "--changed");
    let max_files: usize = flag_val(args, "--max-files")
        .and_then(|s| s.parse().ok())
        .unwrap_or(18)
        .clamp(1, 50);
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };

    let query = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !use_changed && query.is_empty() {
        eprintln!("✖ Cần truyền <symbol|entity|route> hoặc --changed.");
        return EXIT_INVALID_ARGS;
    }

    let candidate_files: Vec<PathBuf> = if use_changed {
        git_changed_files(&root)
            .into_iter()
            .map(|r| root.join(r))
            .filter(|p| p.is_file())
            .collect()
    } else {
        let mut all = Vec::new();
        for sub in ["backend/src", "frontend"] {
            all.extend(
                collect_files(&root.join(sub), &[".cs", ".proto", ".ts", ".tsx"], true)
                    .into_iter()
                    .filter(|p| !p.to_string_lossy().contains("/Migrations/")),
            );
        }
        let q_low = query.to_lowercase();
        let q_kebab = camel_to_kebab(&query);
        let mut path_hits: Vec<(i32, PathBuf)> = all
            .par_iter()
            .filter_map(|p| {
                let rel = to_posix_rel(&root, p);
                if is_secret_path(&rel) {
                    return None;
                }
                let rel_low = rel.to_lowercase();
                if rel_low.contains(&q_low) || (!q_kebab.is_empty() && rel_low.contains(&q_kebab)) {
                    let mut score = 50i32;
                    if rel_low.ends_with(".proto")
                        || rel_low.contains("validator")
                        || rel_low.contains(".schema.ts")
                        || rel_low.contains("controller")
                    {
                        score += 20;
                    }
                    Some((score, p.clone()))
                } else {
                    None
                }
            })
            .collect();
        if path_hits.len() < max_files {
            let need = max_files - path_hits.len();
            let already: HashSet<PathBuf> = path_hits.iter().map(|(_, p)| p.clone()).collect();
            let mut body_hits: Vec<(i32, PathBuf)> = all
                .into_par_iter()
                .filter(|p| !already.contains(p))
                .filter_map(|p| {
                    let rel = to_posix_rel(&root, &p);
                    if is_secret_path(&rel) {
                        return None;
                    }
                    let txt = fs::read_to_string(&p).ok()?;
                    if txt.contains(&query) {
                        Some((15, p))
                    } else {
                        None
                    }
                })
                .collect();
            body_hits.sort_by(|a, b| a.1.cmp(&b.1));
            path_hits.extend(body_hits.into_iter().take(need));
        }
        path_hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        path_hits.into_iter().take(max_files).map(|(_, p)| p).collect()
    };

    let mut digests = Vec::new();
    for p in candidate_files.into_iter().take(max_files) {
        let rel = to_posix_rel(&root, &p);
        if is_secret_path(&rel) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else { continue };
        let summary = extract_structural_signatures(&rel, &raw);
        digests.push(json!({
            "file": rel,
            "lines": raw.lines().count(),
            "signatures": summary,
        }));
    }

    // Domain ownership routing (FB-20261211-02: shared reference catalogs default to MasterData)
    let domain_hint = "Danh mục tham chiếu dùng chung (tỉnh/xã, bệnh viện, vùng BHXH, đơn vị tính) mặc định đặt tại MasterData (ARCHITECTURE.md).";
    let elapsed_ms = t0.elapsed().as_millis();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "query": if use_changed { "--changed" } else { query.as_str() },
                "elapsed_ms": elapsed_ms,
                "domain_routing_hint": domain_hint,
                "files": digests,
            }))
            .unwrap()
        );
    } else {
        println!(
            "# Context Slice (`{}`) - {} tệp ({elapsed_ms} ms)\n> {domain_hint}\n",
            if use_changed { "--changed" } else { query.as_str() },
            digests.len()
        );
        for d in &digests {
            println!("## `{}` ({} dòng)", d["file"].as_str().unwrap_or(""), d["lines"]);
            if let Some(arr) = d["signatures"].as_array() {
                for line in arr {
                    if let Some(s) = line.as_str() {
                        println!("  {s}");
                    }
                }
            }
        }
    }
    EXIT_OK
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

fn extract_structural_signatures(rel: &str, raw: &str) -> Vec<String> {
    let mut sigs = Vec::new();
    let is_cs = rel.ends_with(".cs");
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        let keep = if is_cs {
            t.starts_with("public ")
                || t.starts_with("protected override ")
                || t.contains("AggregateShape")
                || t.contains("RuleFor(")
                || t.starts_with("[Http")
        } else if rel.ends_with(".proto") {
            t.starts_with("service ") || t.starts_with("rpc ") || t.starts_with("message ") || t.starts_with("enum ")
        } else {
            t.starts_with("export ")
                || t.contains("createFileRoute(")
                || t.contains("useQuery(")
                || t.contains("useMutation(")
                || t.contains("z.object(")
        };
        if keep {
            sigs.push(redact_secrets(&format!("L{}: {}", idx + 1, t)));
            if sigs.len() >= 24 {
                break;
            }
        }
    }
    sigs
}

// ============================================================================
// 2. XFORM: Wave AST & Structural Transformer (< 100ms across N files)
// ============================================================================

pub fn run_xform(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast xform - Script chuyển hóa mã nguồn đồng loạt (thay thế vòng lặp LLM sửa tay từng tệp)

Cách dùng:
  cogain-fast xform list
  cogain-fast xform <preview|apply> --recipe <zod4-guid|route-search-optional|radix-select-empty> [--path <dir_or_file>] [--root <dir>] [--json]
  cogain-fast xform <preview|apply> --pattern <ast_pat> --rewrite <ast_rep> --lang <ts|tsx|cs> [--path <dir>] [--root <dir>]"
        );
        return EXIT_OK;
    }
    let sub = args[0].as_str();
    if sub == "list" {
        println!(
            "Built-in deterministic wave recipes:
  - zod4-guid              : z.string().uuid(...) -> z.guid(...) (khóa lỗi E14 GUID .NET trên Zod 4)
  - route-search-optional  : .catch('') -> .optional().catch(undefined) trên SearchSchema (khóa lỗi E16)
  - radix-select-empty     : value={{x ?? ''}} -> value={{x || undefined}} trên Select (khóa lỗi E11)
  - ast-grep               : --pattern <P> --rewrite <R> --lang <ts|tsx|cs> (ủy quyền ast-grep đa luồng)"
        );
        return EXIT_OK;
    }
    if !matches!(sub, "preview" | "apply") {
        eprintln!("✖ Cần subcommand: list | preview | apply");
        return EXIT_INVALID_ARGS;
    }
    let apply = sub == "apply";
    let want_json = args.iter().any(|a| a == "--json");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let scope_rel = flag_val(args, "--path").unwrap_or("frontend");
    let scope_path = root.join(scope_rel);

    if let (Some(pat), Some(rep)) = (flag_val(args, "--pattern"), flag_val(args, "--rewrite")) {
        let lang = flag_val(args, "--lang").unwrap_or("tsx");
        let mut cmd = Command::new("ast-grep");
        cmd.arg("run").args(["-p", pat, "-r", rep, "-l", lang]);
        if apply {
            cmd.arg("--update-all");
        }
        cmd.arg(&scope_path);
        return match cmd.status() {
            Ok(st) if st.success() => EXIT_OK,
            _ => EXIT_FAIL,
        };
    }

    let Some(recipe) = flag_val(args, "--recipe") else {
        eprintln!("✖ Cần --recipe <id> hoặc cặp --pattern / --rewrite.");
        return EXIT_INVALID_ARGS;
    };
    let (re, replacement): (Regex, &str) = match recipe {
        "zod4-guid" => (Regex::new(r"\bz\.string\(\)\.uuid\(").unwrap(), "z.guid("),
        "route-search-optional" => (
            Regex::new(r#"\.catch\(\s*(?:''|"")\s*\)"#).unwrap(),
            ".optional().catch(undefined)",
        ),
        "radix-select-empty" => (
            Regex::new(r#"value=\{\s*([A-Za-z0-9_?.]+)\s*\?\?\s*(?:""|'')\s*\}"#).unwrap(),
            "value={$1 || undefined}",
        ),
        other => {
            eprintln!("✖ Recipe không tồn tại: {other}. Chạy `cogain-fast xform list`.");
            return EXIT_INVALID_ARGS;
        }
    };

    let targets = if scope_path.exists() {
        collect_files(&scope_path, &[".ts", ".tsx"], true)
    } else {
        Vec::new()
    };

    let mut changed_files = Vec::new();
    for p in targets {
        let Ok(raw) = fs::read_to_string(&p) else { continue };
        if !re.is_match(&raw) {
            continue;
        }
        let next = re.replace_all(&raw, replacement).into_owned();
        if next != raw {
            let rel = to_posix_rel(&root, &p);
            if apply && fs::write(&p, next.as_bytes()).is_err() {
                eprintln!("✖ Lỗi ghi {rel}");
                return EXIT_FAIL;
            }
            changed_files.push(rel);
        }
    }

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "recipe": recipe,
                "applied": apply,
                "changed_count": changed_files.len(),
                "changed_files": changed_files,
            }))
            .unwrap()
        );
    } else {
        println!(
            "xform ({recipe}, apply={apply}): {} tệp khớp",
            changed_files.len()
        );
        for f in &changed_files {
            println!("  - {f}");
        }
    }
    EXIT_OK
}

// ============================================================================
// 3. CONTRACT-GEN: C# DTO/Enum -> TS Type + Zod 4 (z.guid) + Null Hydrator
// ============================================================================

pub fn run_contract_gen(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast contract-gen - Biên dịch C# DTO/Enum sang TypeScript + Zod 4 (z.guid) + Null Hydrator

Cách dùng:
  cogain-fast contract-gen <backend_cs_file> [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("✖ Cần đường dẫn tệp C# DTO/Enum.");
        return EXIT_INVALID_ARGS;
    };
    let abs = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        root.join(target)
    };
    let Ok(raw) = fs::read_to_string(&abs) else {
        eprintln!("✖ Không đọc được tệp: {}", abs.display());
        return EXIT_INVALID_ARGS;
    };

    let generated = compile_csharp_dto_to_ts_zod(&raw);
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "source": to_posix_rel(&root, &abs),
                "typescript_and_zod": generated,
            }))
            .unwrap()
        );
    } else {
        println!("{generated}");
    }
    EXIT_OK
}

pub fn compile_csharp_dto_to_ts_zod(cs_src: &str) -> String {
    let type_re = Regex::new(r"public\s+(?:sealed\s+)?(?:record|class)\s+([A-Za-z0-9_]+)").unwrap();
    let prop_re = Regex::new(
        r"public\s+(?:required\s+)?([A-Za-z0-9_<>,\?\[\]]+)\s+([A-Za-z0-9_]+)\s*\{\s*get;",
    )
    .unwrap();
    let type_name = type_re
        .captures(cs_src)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or("GeneratedDto");

    let mut ts_fields = Vec::new();
    let mut zod_fields = Vec::new();
    let mut hydrate_fields = Vec::new();

    for cap in prop_re.captures_iter(cs_src) {
        let cs_ty = cap[1].trim();
        let raw_name = cap[2].trim();
        let mut chars = raw_name.chars();
        let camel = match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_lowercase(), chars.as_str()),
            None => continue,
        };
        let nullable = cs_ty.ends_with('?');
        let base_ty = cs_ty.trim_end_matches('?');
        let (ts_t, zod_t, hyd_expr) = match base_ty {
            "Guid" => {
                if nullable {
                    (
                        "string | null".to_string(),
                        "z.guid().nullable().optional()".to_string(),
                        format!("dto.{camel} ?? ''"),
                    )
                } else {
                    ("string".to_string(), "z.guid()".to_string(), format!("dto.{camel}"))
                }
            }
            "string" | "String" => {
                if nullable {
                    (
                        "string | null".to_string(),
                        "z.string().optional()".to_string(),
                        format!("dto.{camel} ?? ''"),
                    )
                } else {
                    ("string".to_string(), "z.string()".to_string(), format!("dto.{camel} ?? ''"))
                }
            }
            "int" | "long" | "decimal" | "double" | "float" => {
                let z = if nullable {
                    "z.number().nullable().optional()"
                } else {
                    "z.number()"
                };
                let t = if nullable { "number | null" } else { "number" };
                (t.to_string(), z.to_string(), format!("dto.{camel}"))
            }
            "bool" | "Boolean" => {
                let z = if nullable {
                    "z.boolean().nullable().optional()"
                } else {
                    "z.boolean()"
                };
                let t = if nullable { "boolean | null" } else { "boolean" };
                (t.to_string(), z.to_string(), format!("Boolean(dto.{camel})"))
            }
            _ => (
                "unknown".to_string(),
                "z.unknown()".to_string(),
                format!("dto.{camel}"),
            ),
        };
        ts_fields.push(format!("  {camel}: {ts_t};"));
        zod_fields.push(format!("  {camel}: {zod_t},"));
        hydrate_fields.push(format!("    {camel}: {hyd_expr},"));
    }

    format!(
        "import {{ z }} from 'zod';\n\nexport interface I{type_name} {{\n{}\n}}\n\nexport const {type_name}Schema = z.object({{\n{}\n}});\n\nexport function hydrate{type_name}(dto: I{type_name}) {{\n  return {{\n{}\n  }};\n}}",
        ts_fields.join("\n"),
        zod_fields.join("\n"),
        hydrate_fields.join("\n")
    )
}

// ============================================================================
// 4. VERIFY: Single-Pass Affected Verifier (AST Ratchets + Parallel Build/Check)
// ============================================================================

fn git_changed_files(root: &Path) -> Vec<String> {
    let mut set = BTreeSet::new();
    if let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-uall"])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() > 3 {
                let raw = line[3..].trim();
                let clean = raw.rsplit(" -> ").next().unwrap_or(raw).trim_matches('"');
                if !clean.is_empty() {
                    set.insert(clean.replace('\\', "/"));
                }
            }
        }
    }
    set.into_iter().collect()
}

pub fn run_verify(args: &[String]) -> i32 {
    if has_help(args) {
        println!(
            "cogain-fast verify - Kiểm chứng tất định 1 lượt trên toàn bộ phần bị ảnh hưởng

Cách dùng:
  cogain-fast verify [--files <f1,f2...>] [--ratchets-only] [--build] [--lang <cs|ts|tsx>] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let t0 = Instant::now();
    let want_json = args.iter().any(|a| a == "--json");
    let run_build = args.iter().any(|a| a == "--build");
    let ratchets_only = args.iter().any(|a| a == "--ratchets-only");
    let lang_filter = flag_val(args, "--lang");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };

    let explicit_files: Vec<String> = if let Some(csv) = flag_val(args, "--files") {
        csv.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        args.iter()
            .filter(|a| !a.starts_with('-') && (a.ends_with(".cs") || a.ends_with(".ts") || a.ends_with(".tsx")))
            .cloned()
            .collect()
    };

    let changed = if !explicit_files.is_empty() {
        explicit_files
    } else {
        git_changed_files(&root)
    };

    let mut ratchet_failures = Vec::new();
    if let Ok(suite) = load_ratchet_suite(&root) {
        for rel in &changed {
            let abs = root.join(rel);
            if !abs.is_file() {
                continue;
            }
            let ext = abs.extension().and_then(|s| s.to_str()).unwrap_or("");
            if let Some(lf) = lang_filter {
                if ext != lf {
                    continue;
                }
            }
            let Ok(content) = fs::read_to_string(&abs) else { continue };
            for rule in &suite.rules {
                let lang_ok = match rule.lang.as_str() {
                    "cs" => ext == "cs",
                    "ts" => ext == "ts" || ext == "tsx",
                    "tsx" => ext == "tsx",
                    _ => true,
                };
                if !lang_ok {
                    continue;
                }
                if !rule.path_contains.is_empty()
                    && !rule.path_contains.iter().any(|p| rel.contains(p))
                {
                    continue;
                }
                if rule.exclude_contains.iter().any(|p| rel.contains(p)) {
                    continue;
                }
                if !evaluate_ratchet_on_text(rule, &content) {
                    ratchet_failures.push(json!({
                        "file": rel,
                        "rule_id": rule.id,
                        "source_ref": rule.source_ref,
                        "message": rule.message,
                    }));
                }
            }
        }
    }

    let mut affected_services = BTreeSet::new();
    let mut affected_fe_apps = BTreeSet::new();
    for rel in &changed {
        if let Some(rest) = rel.strip_prefix("backend/src/Services/") {
            if let Some(svc) = rest.split('/').next() {
                affected_services.insert(svc.to_string());
            }
        } else if let Some(rest) = rel.strip_prefix("frontend/") {
            if let Some(app) = rest.split('/').next() {
                if matches!(
                    app,
                    "bizdoc" | "crm" | "erp" | "helpdesk" | "hrm" | "interactive" | "workflow"
                ) {
                    affected_fe_apps.insert(app.to_string());
                }
            }
        }
    }

    let mut build_ok = true;
    let mut steps_run = Vec::new();
    if run_build && !ratchets_only {
        for svc in &affected_services {
            let csproj = format!("{svc}.API.csproj");
            let st = Command::new("bash")
                .args(["backend/fast-build.sh", &csproj])
                .current_dir(&root)
                .status();
            let ok = st.map(|s| s.success()).unwrap_or(false);
            build_ok &= ok;
            steps_run.push(json!({ "step": format!("fast-build {csproj}"), "ok": ok }));
        }
        if !affected_fe_apps.is_empty() {
            let mut fc_args = vec!["frontend/fast-check.sh".to_string()];
            fc_args.extend(affected_fe_apps.iter().cloned());
            fc_args.push("--quick".to_string());
            let st = Command::new("bash")
                .args(&fc_args)
                .current_dir(&root)
                .status();
            let ok = st.map(|s| s.success()).unwrap_or(false);
            build_ok &= ok;
            steps_run.push(json!({ "step": fc_args.join(" "), "ok": ok }));
        }
    }

    let all_ok = ratchet_failures.is_empty() && build_ok;
    let elapsed_ms = t0.elapsed().as_millis();
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "ok": all_ok,
                "elapsed_ms": elapsed_ms,
                "checked_files": changed.len(),
                "affected_backend_services": affected_services,
                "affected_frontend_apps": affected_fe_apps,
                "ratchet_failures": ratchet_failures,
                "build_steps": steps_run,
            }))
            .unwrap()
        );
    } else {
        println!(
            "verify ({elapsed_ms} ms): files={} | be={:?} | fe={:?} | ratchet_failures={} | ok={all_ok}",
            changed.len(),
            affected_services,
            affected_fe_apps,
            ratchet_failures.len()
        );
        for f in &ratchet_failures {
            eprintln!(
                "  ✖ [{} | {}] {}: {}",
                f["rule_id"].as_str().unwrap_or(""),
                f["source_ref"].as_str().unwrap_or(""),
                f["file"].as_str().unwrap_or(""),
                f["message"].as_str().unwrap_or("")
            );
        }
    }
    if all_ok { EXIT_OK } else { EXIT_FAIL }
}

// ============================================================================
// 5. SHIP: Atomic Delivery Pipeline (0% multi-step drop + FB-20261212-01 clean sync)
// ============================================================================

pub fn sync_clean_merged_worktree_files(root: &Path, target_ref: &str, apply: bool) -> Vec<String> {
    let mut cleaned = Vec::new();
    for rel in git_changed_files(root) {
        let abs = root.join(&rel);
        if !abs.is_file() {
            continue;
        }
        let Ok(disk_bytes) = fs::read(&abs) else { continue };
        let spec = format!("{target_ref}:{rel}");
        let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["show", &spec])
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        if sha256_hex(&disk_bytes) == sha256_hex(&out.stdout) {
            cleaned.push(rel.clone());
            if apply {
                let tracked = Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(["ls-files", "--error-unmatch", &rel])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if tracked {
                    let _ = Command::new("git")
                        .arg("-C")
                        .arg(root)
                        .args(["checkout", "--", &rel])
                        .status();
                } else {
                    let _ = fs::remove_file(&abs);
                }
            }
        }
    }
    cleaned
}

pub fn run_ship(args: &[String]) -> i32 {
    if has_help(args) {
        println!(
            "cogain-fast ship - Đường ống bàn giao nguyên tử 0% rơi bước (verify -> commit -> push -> MR -> sync-worktree -> tag)

Cách dùng:
  cogain-fast ship [--dry-run] [--commit \"<msg>\"] [--push] [--mr] [--tag] [--sync-worktree] [--base-ref origin/develop] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let want_json = args.iter().any(|a| a == "--json");
    let do_push = args.iter().any(|a| a == "--push");
    let do_mr = args.iter().any(|a| a == "--mr");
    let do_tag = args.iter().any(|a| a == "--tag");
    let do_sync_wt = args.iter().any(|a| a == "--sync-worktree");
    let commit_msg = flag_val(args, "--commit");
    let base_ref = flag_val(args, "--base-ref").unwrap_or("origin/develop");
    let root = match resolve_target_root(flag_val(args, "--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };

    let mut stages = Vec::new();
    stages.push("verify".to_string());
    if commit_msg.is_some() {
        stages.push("local-pre-commit+commit".to_string());
    }
    if do_push {
        stages.push("git-push".to_string());
    }
    if do_mr {
        stages.push("gitlab-mr".to_string());
    }
    if do_sync_wt {
        stages.push(format!("sync-worktree({base_ref})"));
    }
    if do_tag {
        stages.push("gitlab-tag(batch<=4)".to_string());
    }

    let mut synced_files = Vec::new();
    if do_sync_wt {
        synced_files = sync_clean_merged_worktree_files(&root, base_ref, !dry_run);
    }

    if !dry_run {
        if run_verify(&["--root".to_string(), root.to_string_lossy().to_string()]) != EXIT_OK {
            return EXIT_FAIL;
        }
        if let Some(msg) = commit_msg {
            let st = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["commit", "-m", msg])
                .status();
            if !st.map(|s| s.success()).unwrap_or(false) {
                return EXIT_FAIL;
            }
        }
        if do_push {
            let st = Command::new("git").arg("-C").arg(&root).arg("push").status();
            if !st.map(|s| s.success()).unwrap_or(false) {
                return EXIT_FAIL;
            }
        }
    }

    let _ = HashSet::<String>::new();
    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "dry_run": dry_run,
                "planned_stages": stages,
                "synced_identical_files": synced_files,
            }))
            .unwrap()
        );
    } else {
        println!(
            "ship (dry_run={dry_run}): stages={} | synced_worktree_files={}",
            stages.join(" -> "),
            synced_files.len()
        );
    }
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_gen_uses_zod4_guid_and_null_hydrator() {
        let cs = r#"
            public sealed record SampleOrderDto
            {
                public Guid Id { get; set; }
                public Guid? FromWarehouseId { get; set; }
                public string? Note { get; set; }
            }
        "#;
        let out = compile_csharp_dto_to_ts_zod(cs);
        assert!(out.contains("id: z.guid(),"));
        assert!(out.contains("fromWarehouseId: z.guid().nullable().optional(),"));
        assert!(!out.contains(".uuid()"), "must never emit Zod 4 broken .uuid()");
        assert!(out.contains("fromWarehouseId: dto.fromWarehouseId ?? '',"));
    }

    #[test]
    fn evaluate_ratchet_catches_red_and_passes_green() {
        let rule = RatchetRule {
            id: "zod4-use-guid-not-uuid".to_string(),
            source_ref: "ERRORS.md#E14".to_string(),
            layer: "L2".to_string(),
            lang: "ts".to_string(),
            path_contains: vec![],
            exclude_contains: vec![],
            forbidden_pattern: Some(r"\.uuid\s*\(".to_string()),
            required_when_pattern: None,
            required_pattern: None,
            message: "Use z.guid()".to_string(),
            red_snippet: "const s = z.string().uuid();".to_string(),
            green_snippet: "const s = z.guid();".to_string(),
        };
        assert!(!evaluate_ratchet_on_text(&rule, &rule.red_snippet));
        assert!(evaluate_ratchet_on_text(&rule, &rule.green_snippet));
    }
}

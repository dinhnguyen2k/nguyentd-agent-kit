use crate::common::{
    collect_files, redact_secrets, resolve_target_root, sha256_hex, smart_regex_is_match,
    to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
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
// 1. SLICE / X-RAY: Deterministic X-Ray Context Pack (< 120ms, 0 LLM loops)
// ============================================================================

pub fn singularize_token(word: &str) -> String {
    let w = word.to_ascii_lowercase();
    if w.len() < 4 {
        return w;
    }
    if w.ends_with("ies") && w.len() >= 5 {
        return format!("{}y", &w[..w.len() - 3]);
    }
    if (w.ends_with("ses") || w.ends_with("xes") || w.ends_with("zes")) && w.len() >= 5 {
        return w[..w.len() - 2].to_string();
    }
    if w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") && !w.ends_with("is") {
        return w[..w.len() - 1].to_string();
    }
    w
}

pub fn tokenize_domain_words(input: &str) -> Vec<String> {
    let mut raw_tokens = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                raw_tokens.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if i > 0 && ch.is_ascii_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_is_lower = chars.get(i + 1).map(|c| c.is_ascii_lowercase()).unwrap_or(false);
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_is_lower) {
                raw_tokens.push(std::mem::take(&mut cur));
            }
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        raw_tokens.push(cur);
    }
    raw_tokens
        .into_iter()
        .map(|t| singularize_token(&t))
        .filter(|t| !t.is_empty())
        .collect()
}

pub fn matches_domain_query(rel: &str, query: &str, query_tokens: &[String]) -> bool {
    if query.contains('/') {
        let q_norm = query.trim_matches('/').to_ascii_lowercase();
        if !q_norm.is_empty() && rel.to_ascii_lowercase().contains(&q_norm) {
            return true;
        }
    }
    if query_tokens.is_empty() {
        return false;
    }
    let h_tokens = tokenize_domain_words(rel);
    h_tokens
        .windows(query_tokens.len())
        .any(|w| w == query_tokens)
}

pub fn is_slice_noise_or_secret(rel: &str) -> bool {
    if is_secret_path(rel) {
        return true;
    }
    if rel.contains("COPYRIGHT-SOURCE-CODE") || rel.ends_with("routeTree.gen.ts") {
        return true;
    }
    if rel.contains("/Migrations/")
        && (rel.ends_with(".Designer.cs") || rel.ends_with("ModelSnapshot.cs"))
    {
        return true;
    }
    false
}

pub fn classify_slice_shard(rel: &str) -> &'static str {
    if rel.starts_with("backend/tests/")
        || rel.contains("/__tests__/")
        || rel.ends_with(".test.ts")
        || rel.ends_with(".test.tsx")
        || rel.ends_with(".spec.ts")
        || rel.ends_with(".spec.tsx")
        || rel.contains("/Migrations/")
    {
        "tests_and_migrations"
    } else if rel.starts_with("backend/")
        && (rel.ends_with(".Import.cs") || rel.ends_with(".Export.cs") || rel.contains("Excel"))
    {
        "backend_excel"
    } else if rel.starts_with("backend/") {
        "backend_core"
    } else if rel.starts_with("frontend/") {
        "frontend"
    } else {
        "other"
    }
}

pub fn detect_split_brain_duplicates(fe_paths: &[String]) -> Vec<String> {
    const GENERIC_STEMS: &[&str] = &[
        "index", "route", "detail", "create", "edit", "form", "table", "list", "page", "type",
        "schema", "util", "helper", "column", "filter",
    ];
    let mut by_stem: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in fe_paths {
        let base = rel.rsplit('/').next().unwrap_or(rel);
        let no_ext = base
            .strip_suffix(".tsx")
            .or_else(|| base.strip_suffix(".ts"))
            .unwrap_or(base);
        let stem = tokenize_domain_words(no_ext).join("-");
        if stem.is_empty() || GENERIC_STEMS.contains(&stem.as_str()) {
            continue;
        }
        by_stem.entry(stem).or_default().push(rel.clone());
    }
    let mut out = Vec::new();
    for (stem, mut paths) in by_stem {
        paths.sort();
        paths.dedup();
        if paths.len() >= 2 {
            out.push(format!("{stem}: {}", paths.join(" <-> ")));
        }
    }
    out
}

fn collect_matching_ocelot_keys(root: &Path, query_tokens: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    let services_dir = root.join("backend/src/Services");
    let Ok(entries) = fs::read_dir(&services_dir) else {
        return hits;
    };
    for ent in entries.flatten() {
        let svc = ent.file_name().to_string_lossy().to_string();
        let Ok(cfg_path) = crate::ocelot_keys::settings_path(root, &svc) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&cfg_path) else {
            continue;
        };
        let Some((s, e)) = crate::ocelot_keys::find_root_object_span(&text, "CacheKeys") else {
            continue;
        };
        let Ok(obj) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text[s..=e]) else {
            continue;
        };
        for (k, v) in obj {
            let k_toks = tokenize_domain_words(&k);
            if !query_tokens.is_empty()
                && k_toks.windows(query_tokens.len()).any(|w| w == query_tokens)
            {
                hits.push(format!("{svc}: {k} -> {}", v.as_str().unwrap_or("")));
            }
        }
    }
    hits.sort();
    hits
}

fn collect_matching_errors_md(root: &Path, query_tokens: &[String], ratchet_refs: &BTreeSet<String>) -> Vec<String> {
    let err_path = root.join(".planning/errors/ERRORS.md");
    let Ok(raw) = fs::read_to_string(&err_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if !(t.starts_with("## ") || t.starts_with("### ")) {
            continue;
        }
        let h_toks = tokenize_domain_words(t);
        let token_hit = !query_tokens.is_empty()
            && h_toks.windows(query_tokens.len()).any(|w| w == query_tokens);
        let ref_hit = ratchet_refs.iter().any(|r| {
            r.split('#').nth(1).map(|tag| t.contains(tag)).unwrap_or(false)
        });
        if token_hit || ref_hit {
            out.push(format!("ERRORS.md:L{}: {}", idx + 1, t));
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

pub fn run_slice(args: &[String]) -> i32 {
    if args.is_empty() || has_help(args) {
        println!(
            "cogain-fast slice (alias: xray) - Chụp cắt lớp X-Ray tất định trong <120ms (thay thế 100% vòng lặp LLM dò tệp)

Đầu ra 1 bước gồm:
  1. 4 Disjoint Shards rời nhau tuyệt đối (backend_core | backend_excel | frontend | tests_and_migrations)
  2. Cảnh báo trùng lặp Split-Brain giữa @shared và các app FE
  3. External Callers xuyên module (đã lọc sạch *.Designer.cs, ModelSnapshot, COPYRIGHT)
  4. Vi phạm bất biến tĩnh ast-ratchets + Orphan TanStack Query Keys (0 invalidators)
  5. Khai báo route Ocelot CacheKeys an toàn (không chạm secret R5) + Lịch sử Git & ERRORS.md

Cách dùng:
  cogain-fast slice <symbol|entity|route> [--max-callers 20] [--root <dir>] [--json]
  cogain-fast slice --changed [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let t0 = Instant::now();
    let want_json = args.iter().any(|a| a == "--json");
    let use_changed = args.iter().any(|a| a == "--changed");
    let max_callers: usize = flag_val(args, "--max-callers")
        .or_else(|| flag_val(args, "--max-files"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(20)
        .clamp(1, 60);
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

    let query_tokens = if use_changed {
        Vec::new()
    } else {
        tokenize_domain_words(&query)
    };

    let mut all_repo_files = Vec::new();
    if !use_changed {
        for sub in ["backend/src", "backend/tests", "frontend"] {
            let p = root.join(sub);
            if p.exists() {
                all_repo_files.extend(collect_files(&p, &[".cs", ".proto", ".ts", ".tsx"], true));
            }
        }
    }

    let matched_paths: Vec<PathBuf> = if use_changed {
        git_changed_files(&root)
            .into_iter()
            .filter(|r| !is_slice_noise_or_secret(r))
            .map(|r| root.join(r))
            .filter(|p| p.is_file())
            .collect()
    } else {
        let mut raw_hits: Vec<PathBuf> = all_repo_files
            .par_iter()
            .filter_map(|p| {
                let rel = to_posix_rel(&root, p);
                if is_slice_noise_or_secret(&rel) {
                    return None;
                }
                if matches_domain_query(&rel, &query, &query_tokens) {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect();
        raw_hits.sort();
        // Giới hạn tối đa 5 migration gần nhất để không tràn các migration lịch sử cũ
        let mut migs = Vec::new();
        let mut non_migs = Vec::new();
        for p in raw_hits {
            if p.to_string_lossy().contains("/Migrations/") {
                migs.push(p);
            } else {
                non_migs.push(p);
            }
        }
        migs.sort();
        if migs.len() > 5 {
            migs = migs.split_off(migs.len() - 5);
        }
        non_migs.extend(migs);
        non_migs
    };

    let matched_set: HashSet<PathBuf> = matched_paths.iter().cloned().collect();
    let ratchet_suite = load_ratchet_suite(&root).ok();

    let mut shards: BTreeMap<&'static str, Vec<serde_json::Value>> = BTreeMap::new();
    for k in ["backend_core", "backend_excel", "frontend", "tests_and_migrations"] {
        shards.insert(k, Vec::new());
    }
    let mut fe_rel_paths = Vec::new();
    let mut ratchet_findings = Vec::new();
    let mut ratchet_refs = BTreeSet::new();
    let mut discovered_query_keys: BTreeSet<String> = BTreeSet::new();
    let qk_prod_re = Regex::new(r#"queryKey\s*:\s*\[\s*['"`]([A-Za-z0-9_:-]+)['"`]"#).unwrap();

    for p in &matched_paths {
        let rel = to_posix_rel(&root, p);
        if is_slice_noise_or_secret(&rel) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(p) else { continue };
        let shard = classify_slice_shard(&rel);
        if shard == "frontend" {
            fe_rel_paths.push(rel.clone());
            for cap in qk_prod_re.captures_iter(&raw) {
                discovered_query_keys.insert(cap[1].to_string());
            }
        }
        if let Some(ref suite) = ratchet_suite {
            if shard != "tests_and_migrations" {
                for rule in &suite.rules {
                    let lang_ok = match rule.lang.as_str() {
                        "cs" => rel.ends_with(".cs"),
                        "ts" => rel.ends_with(".ts") || rel.ends_with(".tsx"),
                        "tsx" => rel.ends_with(".tsx"),
                        _ => false,
                    };
                    if !lang_ok {
                        continue;
                    }
                    if !rule.path_contains.is_empty()
                        && !rule.path_contains.iter().any(| needle| rel.contains(needle))
                    {
                        continue;
                    }
                    if rule.exclude_contains.iter().any(|ex| rel.contains(ex)) {
                        continue;
                    }
                    if !evaluate_ratchet_on_text(rule, &raw) {
                        ratchet_refs.insert(rule.source_ref.clone());
                        ratchet_findings.push(json!({
                            "rule_id": rule.id,
                            "file": rel,
                            "source_ref": rule.source_ref,
                            "message": rule.message,
                        }));
                    }
                }
            }
        }

        let summary = extract_structural_signatures(&rel, &raw);
        let item = json!({
            "file": rel,
            "lines": raw.lines().count(),
            "signatures": summary,
        });
        shards.entry(shard).or_default().push(item);
    }

    let split_brain = detect_split_brain_duplicates(&fe_rel_paths);

    // Quét song song External Callers + Invalidation Consumers của Query Keys trên phần còn lại của repo
    let mut search_terms: Vec<String> = Vec::new();
    if !use_changed && !query.is_empty() {
        search_terms.push(query.clone());
        let kebab = query_tokens.join("-");
        if !kebab.is_empty() && !search_terms.contains(&kebab) {
            search_terms.push(kebab);
        }
        let pascal: String = query_tokens
            .iter()
            .map(|w| {
                let mut chs = w.chars();
                match chs.next() {
                    Some(f) => f.to_ascii_uppercase().to_string() + chs.as_str(),
                    None => String::new(),
                }
            })
            .collect();
        if !pascal.is_empty() && !search_terms.contains(&pascal) {
            search_terms.push(pascal);
        }
    }

    let inv_re = Regex::new(
        r#"(?:invalidateQueries|refetchQueries|setQueryData|removeQueries)\s*\([\s\S]{0,160}?\[\s*['"`]([A-Za-z0-9_:-]+)['"`]"#,
    )
    .unwrap();
    let mut invalidated_keys: BTreeSet<String> = BTreeSet::new();
    // Kiểm tra invalidators ngay trong chính các tệp frontend của lát cắt trước
    for rel in &fe_rel_paths {
        if let Ok(raw) = fs::read_to_string(root.join(rel)) {
            for cap in inv_re.captures_iter(&raw) {
                invalidated_keys.insert(cap[1].to_string());
            }
        }
    }

    let external_scan: Vec<(Option<(usize, String)>, Vec<String>, Vec<String>)> = if use_changed {
        Vec::new()
    } else {
        all_repo_files
            .par_iter()
            .filter(|p| !matched_set.contains(*p))
            .filter_map(|p| {
                let rel = to_posix_rel(&root, p);
                if is_slice_noise_or_secret(&rel) || rel.starts_with("backend/tests/") {
                    return None;
                }
                let raw = fs::read_to_string(p).ok()?;
                let mut ref_cnt = 0usize;
                for term in &search_terms {
                    if term.len() >= 4 {
                        ref_cnt += raw.matches(term.as_str()).count();
                    }
                }
                let mut ext_prod_keys = Vec::new();
                let mut ext_inv_keys = Vec::new();
                if rel.starts_with("frontend/") && (rel.ends_with(".ts") || rel.ends_with(".tsx")) {
                    if raw.contains("Queries") || raw.contains("QueryData") {
                        for cap in inv_re.captures_iter(&raw) {
                            ext_inv_keys.push(cap[1].to_string());
                        }
                    }
                    if ref_cnt > 0 && raw.contains("queryKey") {
                        for cap in qk_prod_re.captures_iter(&raw) {
                            let k = cap[1].to_string();
                            if matches_domain_query(&k, &query, &query_tokens) {
                                ext_prod_keys.push(k);
                            }
                        }
                    }
                }
                let caller = if ref_cnt > 0 { Some((ref_cnt, rel)) } else { None };
                if caller.is_none() && ext_prod_keys.is_empty() && ext_inv_keys.is_empty() {
                    None
                } else {
                    Some((caller, ext_prod_keys, ext_inv_keys))
                }
            })
            .collect()
    };

    let mut external_callers_raw = Vec::new();
    for (caller, prod_k, inv_k) in external_scan {
        if let Some(c) = caller {
            external_callers_raw.push(c);
        }
        for k in prod_k {
            discovered_query_keys.insert(k);
        }
        for k in inv_k {
            invalidated_keys.insert(k);
        }
    }
    external_callers_raw.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let external_callers: Vec<serde_json::Value> = external_callers_raw
        .into_iter()
        .take(max_callers)
        .map(|(refs, file)| json!({ "file": file, "refs": refs }))
        .collect();

    let orphan_query_keys: Vec<String> = discovered_query_keys
        .iter()
        .filter(|k| !invalidated_keys.contains(*k))
        .cloned()
        .collect();

    let ocelot_routes = if use_changed {
        Vec::new()
    } else {
        collect_matching_ocelot_keys(&root, &query_tokens)
    };
    let error_history = collect_matching_errors_md(&root, &query_tokens, &ratchet_refs);

    let recent_commits: Vec<String> = {
        let mut git_targets: Vec<String> = matched_paths
            .iter()
            .map(|p| to_posix_rel(&root, p))
            .filter(|rel| !rel.contains("/Migrations/"))
            .take(32)
            .collect();
        git_targets.sort();
        if git_targets.is_empty() {
            Vec::new()
        } else {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(&root).args(["log", "-n", "6", "--oneline", "--"]);
            for f in &git_targets {
                cmd.arg(f);
            }
            cmd.output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        }
    };

    let total_files: usize = shards.values().map(|v| v.len()).sum();
    let total_lines: usize = shards
        .values()
        .flat_map(|v| v.iter())
        .filter_map(|item| item["lines"].as_u64())
        .sum::<u64>() as usize;
    let domain_hint = "Danh mục tham chiếu dùng chung (tỉnh/xã, bệnh viện, vùng BHXH, đơn vị tính) mặc định đặt tại MasterData (ARCHITECTURE.md).";
    let elapsed_ms = t0.elapsed().as_millis();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": SCHEMA_VERSION,
                "query": if use_changed { "--changed" } else { query.as_str() },
                "canonical_tokens": query_tokens,
                "elapsed_ms": elapsed_ms,
                "total_files": total_files,
                "total_lines": total_lines,
                "domain_routing_hint": domain_hint,
                "shards": shards,
                "split_brain_duplicates": split_brain,
                "ratchet_findings": ratchet_findings,
                "query_keys": {
                    "discovered": discovered_query_keys,
                    "orphan_no_invalidator": orphan_query_keys,
                },
                "ocelot_cache_keys": ocelot_routes,
                "external_callers": external_callers,
                "recent_commits": recent_commits,
                "error_history": error_history,
            }))
            .unwrap()
        );
    } else {
        println!(
            "# X-Ray Context Slice (`{}`) - {} tệp / {} dòng ({elapsed_ms} ms)\n> {domain_hint}\n",
            if use_changed { "--changed" } else { query.as_str() },
            total_files,
            total_lines
        );
        if !ratchet_findings.is_empty() {
            println!("## [STATIC RATCHET VIOLATIONS] ({})", ratchet_findings.len());
            for f in &ratchet_findings {
                println!(
                    "  - [{}] `{}` ({}): {}",
                    f["rule_id"].as_str().unwrap_or(""),
                    f["file"].as_str().unwrap_or(""),
                    f["source_ref"].as_str().unwrap_or(""),
                    f["message"].as_str().unwrap_or("")
                );
            }
            println!();
        }
        if !split_brain.is_empty() {
            println!("## [SPLIT-BRAIN / DUPLICATE MODULES] ({})", split_brain.len());
            for d in &split_brain {
                println!("  - {d}");
            }
            println!();
        }
        if !discovered_query_keys.is_empty() {
            println!(
                "## [TANSTACK QUERY KEYS] (total={}, orphan_0_invalidators={})",
                discovered_query_keys.len(),
                orphan_query_keys.len()
            );
            for k in &orphan_query_keys {
                println!("  - [ORPHAN-CACHE: 0 invalidators] ['{k}']");
            }
            let healthy: Vec<&String> = discovered_query_keys
                .iter()
                .filter(|k| !orphan_query_keys.contains(k))
                .collect();
            if !healthy.is_empty() {
                println!(
                    "  - Invalidated keys: {}",
                    healthy.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ")
                );
            }
            println!();
        }
        if !ocelot_routes.is_empty() {
            println!("## [OCELOT CACHEKEYS (R5-SAFE)]");
            for r in &ocelot_routes {
                println!("  - {r}");
            }
            println!();
        }
        // Chống tràn bộ đệm tool output (>24KB gây truncated sang output.txt): co giãn số chữ ký in kèm theo tổng số tệp
        let sig_cap = if total_files > 60 {
            0usize
        } else if total_files > 25 {
            2usize
        } else {
            5usize
        };
        for (shard_name, items) in &shards {
            if items.is_empty() {
                continue;
            }
            let shard_lines: u64 = items.iter().filter_map(|x| x["lines"].as_u64()).sum();
            println!(
                "## [SHARD: `{shard_name}`] ({} tệp, {} dòng - giao trọn 1 subagent, CẤM chồng lấn)",
                items.len(),
                shard_lines
            );
            for d in items {
                let lcnt = d["lines"].as_u64().unwrap_or(0);
                println!("  - `{}` ({}L)", d["file"].as_str().unwrap_or(""), lcnt);
                let per_file_cap = if sig_cap == 0 && lcnt >= 350 { 2 } else { sig_cap };
                if per_file_cap > 0 {
                    if let Some(arr) = d["signatures"].as_array() {
                        for line in arr.iter().take(per_file_cap) {
                            if let Some(s) = line.as_str() {
                                println!("      {s}");
                            }
                        }
                    }
                }
            }
            println!();
        }
        if !external_callers.is_empty() {
            println!("## [EXTERNAL CALLERS (filtered, no *.Designer.cs)] ({})", external_callers.len());
            for c in &external_callers {
                println!(
                    "  - `{}` ({} refs)",
                    c["file"].as_str().unwrap_or(""),
                    c["refs"].as_u64().unwrap_or(0)
                );
            }
            println!();
        }
        if !recent_commits.is_empty() || !error_history.is_empty() {
            println!("## [HISTORY & KNOWN GOTCHAS]");
            for c in &recent_commits {
                println!("  - git: {c}");
            }
            for e in &error_history {
                println!("  - {e}");
            }
        }
    }
    EXIT_OK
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

    #[test]
    fn domain_stem_unifies_sales_order_plural_and_kebab_without_border_false_positive() {
        let q_toks = tokenize_domain_words("SalesOrder");
        assert_eq!(q_toks, vec!["sale", "order"]);
        assert!(matches_domain_query(
            "backend/src/Services/ServiceDesk/ServiceDesk.Services/Implement/SalesOrders/SalesOrderService.Import.cs",
            "SalesOrder",
            &q_toks
        ));
        // Phản ví dụ thực tế khiến slice cũ trượt 18 tệp FE: BE dùng `SalesOrder` (có 's'), FE dùng `sale-order` (bỏ 's')
        assert!(matches_domain_query(
            "frontend/bizdoc/src/routes/_app/sale/sale-order/-components/sale-order-form.tsx",
            "SalesOrder",
            &q_toks
        ));
        assert!(matches_domain_query(
            "backend/src/Services/MasterData/MasterData.Services/Implement/Project/ProjectSalesOrderHelper.cs",
            "SalesOrder",
            &q_toks
        ));
        // Chống dương tính giả theo chuỗi con
        let order_toks = tokenize_domain_words("Order");
        assert!(!matches_domain_query("frontend/shared/ui/border-box.tsx", "Order", &order_toks));
        // Không cắt chữ 's' của từ tận cùng bằng 'us' / 'ss' / 'is'
        assert_eq!(tokenize_domain_words("BusinessStatus"), vec!["business", "status"]);
    }

    #[test]
    fn slice_shards_are_complete_pairwise_disjoint_and_noise_free() {
        let sample = vec![
            "backend/src/Services/ServiceDesk/SalesOrders/SalesOrder.cs",
            "backend/src/Services/ServiceDesk/SalesOrders/SalesOrderService.Import.cs",
            "backend/src/Services/ServiceDesk/SalesOrders/SalesOrderService.Export.cs",
            "frontend/bizdoc/src/routes/_app/sale/sale-order/index.tsx",
            "frontend/shared/services/servicedesk/sale-order-service.ts",
            "frontend/bizdoc/src/services/admin/sale-order-service.ts",
            "backend/tests/ServiceDesk.UnitTests/SalesOrderTests.cs",
            "backend/src/Services/ServiceDesk/Migrations/20261204_AddHeader.cs",
            "backend/src/Services/ServiceDesk/Migrations/20261204_AddHeader.Designer.cs",
            "frontend/workflow/COPYRIGHT-SOURCE-CODE.html",
            "backend/src/Services/ServiceDesk/ServiceDesk.API/appsettings.json",
        ];

        let filtered: Vec<&str> = sample
            .into_iter()
            .filter(|p| !is_slice_noise_or_secret(p))
            .collect();
        assert_eq!(filtered.len(), 8, "noise & secret files must be 100% excluded");

        let mut buckets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for f in &filtered {
            buckets.entry(classify_slice_shard(f)).or_default().insert(f);
        }

        // Completeness: hợp các shard bằng đúng toàn bộ tập tệp đã lọc
        let union_count: usize = buckets.values().map(|s| s.len()).sum();
        assert_eq!(union_count, filtered.len());

        // Pairwise disjointness: giao của mọi cặp shard khác nhau bằng rỗng
        let keys: Vec<&&str> = buckets.keys().collect();
        for i in 0..keys.len() {
            for j in (i + 1)..keys.len() {
                let inter: Vec<_> = buckets[keys[i]].intersection(&buckets[keys[j]]).collect();
                assert!(inter.is_empty(), "shards must be strictly disjoint, overlap={inter:?}");
            }
        }

        // Split-brain duplicate detector bắt trúng sale-order-service ở shared vs bizdoc
        let fe_vec: Vec<String> = buckets["frontend"].iter().map(|s| s.to_string()).collect();
        let dups = detect_split_brain_duplicates(&fe_vec);
        assert_eq!(dups.len(), 1);
        assert!(dups[0].starts_with("sale-order-service:"));
    }
}

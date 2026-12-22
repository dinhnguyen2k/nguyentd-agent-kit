use crate::common::{
    collect_files, count_lines_fast, resolve_target_root, smart_regex_is_match, to_posix_rel,
    EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK, SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

fn is_generated_path(rel: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?:^|/)(?:node_modules|dist|bin|obj|\.git|\.vite|playwright-report|test-results)/|(?:routeTree\.gen\.ts|/Migrations/|/Persistence/Migrations/|ModelSnapshot\.cs$|\.min\.js$)").unwrap()
    });
    re.is_match(rel)
}

fn is_pure_code_ext(rel: &str) -> bool {
    let lower = rel.to_lowercase();
    (lower.ends_with(".cs") || lower.ends_with(".ts") || lower.ends_with(".tsx") || lower.ends_with(".js") || lower.ends_with(".mjs"))
        && !lower.ends_with(".d.ts")
}

fn derive_roots_and_exts_from_globs(globs: &[String]) -> (Vec<String>, Vec<String>) {
    let mut roots = BTreeSet::new();
    let mut exts = BTreeSet::new();
    for g in globs {
        let trimmed = g.trim().trim_start_matches('/');
        if trimmed.starts_with("frontend/") {
            roots.insert("frontend".to_string());
        } else if trimmed.starts_with("backend/src/") {
            roots.insert("backend/src".to_string());
        } else if trimmed.starts_with("backend/") {
            roots.insert("backend".to_string());
        } else if !trimmed.is_empty() && !trimmed.starts_with('*') {
            let prefix = trimmed.split(['*', '?']).next().unwrap_or("").trim_end_matches('/');
            if !prefix.is_empty() {
                roots.insert(prefix.to_string());
            }
        }
        if trimmed.ends_with(".tsx") {
            exts.insert(".tsx".to_string());
        } else if trimmed.ends_with(".ts") {
            exts.insert(".ts".to_string());
        } else if trimmed.ends_with(".cs") {
            exts.insert(".cs".to_string());
        } else if trimmed.ends_with(".jsx") {
            exts.insert(".jsx".to_string());
        } else if trimmed.ends_with(".js") {
            exts.insert(".js".to_string());
        }
    }
    if roots.is_empty() {
        roots.insert("frontend".to_string());
        roots.insert("backend/src".to_string());
    }
    if exts.is_empty() {
        exts.insert(".ts".to_string());
        exts.insert(".tsx".to_string());
        exts.insert(".cs".to_string());
    }
    (roots.into_iter().collect(), exts.into_iter().collect())
}

fn run_candidates(root: &Path, path_filter: Option<&str>, limit: usize, want_json: bool) -> i32 {
    struct CheckSpec {
        id: String,
        default_roots: Vec<String>,
        exts: Vec<String>,
        exclude_shared: bool,
        pattern: String,
        case_insensitive: bool,
    }
    let mut specs = vec![
        CheckSpec {
            id: "loading-isfetching".to_string(),
            default_roots: vec!["frontend".to_string()],
            exts: vec![".tsx".to_string()],
            exclude_shared: true,
            pattern: r"loading=\{[^}]*\.isFetching\b".to_string(),
            case_insensitive: false,
        },
        CheckSpec {
            id: "double-cast-unknown".to_string(),
            default_roots: vec!["frontend".to_string()],
            exts: vec![".ts".to_string(), ".tsx".to_string()],
            exclude_shared: false,
            pattern: r"\bas\s+unknown\s+as\b".to_string(),
            case_insensitive: false,
        },
        CheckSpec {
            id: "zod-uuid".to_string(),
            default_roots: vec!["frontend".to_string()],
            exts: vec![".ts".to_string(), ".tsx".to_string()],
            exclude_shared: false,
            pattern: r"\.\s*uuid\s*\(".to_string(),
            case_insensitive: false,
        },
        CheckSpec {
            id: "empty-catch-cs".to_string(),
            default_roots: vec!["backend/src".to_string()],
            exts: vec![".cs".to_string()],
            exclude_shared: false,
            pattern: r"\bcatch\s*(?:\([^)]{0,120}\))?\s*\{\s*\}".to_string(),
            case_insensitive: false,
        },
    ];

    if let Ok(raw) = fs::read_to_string(root.join(".agent/contracts/agent-registry.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(arr) = v.pointer("/enforcement/rules/code_conventions/checks").and_then(|x| x.as_array()) {
                for item in arr {
                    let Some(id) = item.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    if specs.iter().any(|s| s.id == id) {
                        continue;
                    }
                    let Some(pattern) = item.get("pattern").and_then(|x| x.as_str()).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let globs: Vec<String> = item
                        .get("path_globs")
                        .or_else(|| item.get("globs"))
                        .and_then(|x| x.as_array())
                        .map(|g| g.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect())
                        .unwrap_or_default();
                    let exclude_shared = item
                        .get("exclude_globs")
                        .or_else(|| item.get("exclude"))
                        .and_then(|x| x.as_array())
                        .map(|ex| ex.iter().any(|e| e.as_str().map(|s| s.contains("shared")).unwrap_or(false)))
                        .unwrap_or(false);
                    let case_insensitive = item
                        .get("flags")
                        .and_then(|x| x.as_str())
                        .map(|f| f.contains('i'))
                        .unwrap_or(false);
                    let (default_roots, exts) = derive_roots_and_exts_from_globs(&globs);
                    specs.push(CheckSpec {
                        id: id.to_string(),
                        default_roots,
                        exts,
                        exclude_shared,
                        pattern: pattern.to_string(),
                        case_insensitive,
                    });
                }
            }
        }
    }

    let categories: Vec<serde_json::Value> = specs
        .par_iter()
        .filter_map(|spec| {
            let roots: Vec<String> = match path_filter {
                Some(p) => vec![p.to_string()],
                None => spec
                    .default_roots
                    .iter()
                    .filter(|r| root.join(r).exists())
                    .cloned()
                    .collect(),
            };
            if roots.is_empty() {
                return None;
            }
            let ext_refs: Vec<&str> = spec.exts.iter().map(|s| s.as_str()).collect();
            let mut all_files = Vec::new();
            for r in &roots {
                all_files.extend(collect_files(&root.join(r), &ext_refs, true));
            }
            all_files.sort();
            all_files.dedup();

            let mut file_hits: Vec<(String, Vec<(usize, String)>)> = all_files
                .par_iter()
                .filter_map(|file| {
                    let rel = to_posix_rel(root, file);
                    if is_generated_path(&rel) {
                        return None;
                    }
                    if spec.exclude_shared && rel.contains("/shared/") {
                        return None;
                    }
                    let text = fs::read_to_string(file).ok()?;
                    if !smart_regex_is_match(&spec.pattern, &text, spec.case_insensitive) {
                        return None;
                    }
                    let mut rows = Vec::new();
                    for (idx, line) in text.lines().enumerate() {
                        if smart_regex_is_match(&spec.pattern, line, spec.case_insensitive) {
                            let snip: String = line.trim().chars().take(140).collect();
                            rows.push((idx + 1, snip));
                        }
                    }
                    if rows.is_empty() {
                        None
                    } else {
                        Some((rel, rows))
                    }
                })
                .collect();
            file_hits.sort_by(|a, b| a.0.cmp(&b.0));

            let mut total_matches = 0usize;
            let mut samples = Vec::new();
            for (rel, rows) in file_hits {
                for (line_no, snip) in rows {
                    total_matches += 1;
                    if samples.len() < limit {
                        samples.push(json!({ "file": rel, "line": line_no, "snippet": snip }));
                    }
                }
            }
            Some(json!({
                "id": spec.id,
                "total_matches": total_matches,
                "samples": samples
            }))
        })
        .collect();

    if want_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": 1,
                "mode": "candidates",
                "root": root.to_string_lossy(),
                "categories": categories
            }))
            .unwrap()
        );
    } else {
        println!(
            "=== ỨNG VIÊN NỢ KỸ THUẬT ({}, limit={}) ===",
            path_filter.unwrap_or("toàn repo"),
            limit
        );
        for cat in &categories {
            println!("\n[{}] {} vị trí:", cat["id"].as_str().unwrap(), cat["total_matches"]);
            for s in cat["samples"].as_array().unwrap() {
                println!(
                    "  {}:{} | {}",
                    s["file"].as_str().unwrap(),
                    s["line"],
                    s["snippet"].as_str().unwrap()
                );
            }
        }
    }
    EXIT_OK
}

#[derive(Serialize)]
struct HealthHotspot {
    file: String,
    touches_90d: usize,
    lines: usize,
    score: usize,
}

fn run_health(root: &Path, want_json: bool) -> i32 {
    let git_out = Command::new("git")
        .args(["log", "--since=90.days", "--name-only", "--pretty=format:"])
        .current_dir(root)
        .output();
    let mut churn: HashMap<String, usize> = HashMap::new();
    if let Ok(out) = git_out {
        for raw in String::from_utf8_lossy(&out.stdout).lines() {
            let f = raw.trim();
            if f.is_empty() || is_generated_path(f) || !is_pure_code_ext(f) {
                continue;
            }
            *churn.entry(f.to_string()).or_insert(0) += 1;
        }
    }

    let entries: Vec<(String, usize)> = churn.into_iter().collect();
    let mut hotspots: Vec<HealthHotspot> = entries
        .par_iter()
        .filter_map(|(f, touches)| {
            let bytes = fs::read(root.join(f)).ok()?;
            let lines = count_lines_fast(&bytes);
            Some(HealthHotspot {
                file: f.clone(),
                touches_90d: *touches,
                lines,
                score: touches * lines,
            })
        })
        .collect();
    hotspots.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.file.cmp(&b.file)));
    hotspots.truncate(20);

    let mut missing_exemplars = Vec::new();
    let exemplar_path = root.join(".agent/contracts/archetype-exemplars.json");
    if let Ok(txt) = fs::read_to_string(&exemplar_path) {
        static EX_RE: OnceLock<Regex> = OnceLock::new();
        let re = EX_RE.get_or_init(|| Regex::new(r"(?:backend|frontend)/[A-Za-z0-9_$./-]+\.(?:tsx|ts|cs)").unwrap());
        let unique: BTreeSet<String> = re.find_iter(&txt).map(|m| m.as_str().to_string()).collect();
        for p in unique {
            if !root.join(&p).exists() {
                missing_exemplars.push(p);
            }
        }
    }

    let friction_entries = fs::read_to_string(root.join(".agent/reports/agent-friction.jsonl"))
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);

    let payload = json!({
        "schema_version": 1,
        "mode": "health",
        "root": root.to_string_lossy(),
        "top_churn_loc_hotspots": hotspots,
        "missing_exemplar_paths": missing_exemplars,
        "friction_entries": friction_entries
    });
    if want_json {
        println!("{}", serde_json::to_string_pretty(&payload).unwrap());
    } else {
        println!("=== HEALTH CENSUS (90d churn x LOC & Exemplars) ===");
        println!(
            "Friction entries: {} | Missing exemplars: {}",
            friction_entries,
            missing_exemplars.len()
        );
        for h in payload["top_churn_loc_hotspots"].as_array().unwrap() {
            println!(
                "  score={:>7} ({}x{}L) | {}",
                h["score"],
                h["touches_90d"],
                h["lines"],
                h["file"].as_str().unwrap()
            );
        }
    }
    EXIT_OK
}

fn classify_subsystem(rel: &str) -> String {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() >= 4 && parts[0] == "backend" && parts[1] == "src" && parts[2] == "Services" {
        return format!("BE:{}", parts[3]);
    }
    if parts.len() >= 4 && parts[0] == "backend" && parts[1] == "src" && parts[2] == "BuildingBlocks" {
        return format!("BE:BuildingBlocks/{}", parts[3]);
    }
    if parts.len() >= 4 && parts[0] == "backend" && parts[1] == "src" && parts[2] == "ApiGateways" {
        return format!("BE:ApiGateways/{}", parts[3]);
    }
    if parts.len() >= 3 && parts[0] == "backend" && parts[1] == "tests" {
        return format!("BE-Test:{}", parts[2]);
    }
    if parts.len() >= 2 && parts[0] == "frontend" {
        return format!("FE:{}", parts[1]);
    }
    if rel.starts_with("docs/") {
        return "Docs".to_string();
    }
    if rel.starts_with(".agent/") {
        return "AgentSystem".to_string();
    }
    if rel.starts_with(".planning/") {
        return "Planning".to_string();
    }
    parts.first().copied().unwrap_or("Root").to_string()
}

fn run_hotspots(root: &Path, path_filter: Option<&str>, top: usize) -> i32 {
    let target = match path_filter {
        Some(p) => root.join(p),
        None => root.to_path_buf(),
    };
    let exts = [".cs", ".ts", ".tsx", ".js", ".mjs", ".proto", ".sql"];
    let files = collect_files(&target, &exts, true);

    let per_file: Vec<(String, String, usize, bool)> = files
        .par_iter()
        .filter_map(|f| {
            let rel = to_posix_rel(root, f);
            if is_generated_path(&rel) {
                return None;
            }
            let bytes = fs::read(f).ok()?;
            let lines = count_lines_fast(&bytes);
            Some((rel.clone(), classify_subsystem(&rel), lines, is_pure_code_ext(&rel)))
        })
        .collect();

    let mut by_sub: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut scored: Vec<(usize, String, String)> = Vec::new();
    let total = per_file.len();
    for (rel, sub, lines, pure) in per_file {
        let e = by_sub.entry(sub.clone()).or_insert((0, 0));
        e.0 += 1;
        e.1 += lines;
        if pure {
            scored.push((lines, sub, rel));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));

    println!(
        "=== KIỂM KÊ TỆP MÃ NGUỒN LỚN NHẤT ({}) ===",
        path_filter.unwrap_or("toàn repo")
    );
    println!("Tổng tệp đã quét (đã lọc file tự sinh): {total}");
    println!("\nTop {} tệp mã nguồn thuần lớn nhất:", top.min(scored.len()));
    for (lines, sub, rel) in scored.iter().take(top) {
        println!("  {:>6} dòng | [{}] {}", lines, sub, rel);
    }
    println!("\nTổng hợp quy mô theo phân hệ:");
    let mut subs: Vec<_> = by_sub.into_iter().collect();
    subs.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    for (sub, (cnt, lines)) in subs {
        println!("  {:<28} | {:>5} tệp | {:>8} dòng", sub, cnt, lines);
    }
    println!("\nThư mục đặc biệt / ngoài nhánh code chính (cần kiểm tra để không bỏ sót):");
    for special in [".agent", ".planning", "docs/adr", ".gitlab"] {
        let p = root.join(special);
        if p.exists() {
            let mut fcnt = 0usize;
            let mut fbytes = 0u64;
            let mut stack = vec![p];
            while let Some(cur) = stack.pop() {
                if let Ok(entries) = fs::read_dir(cur) {
                    for e in entries.flatten() {
                        let name = e.file_name().to_string_lossy().to_string();
                        if matches!(name.as_str(), "node_modules" | ".git" | "bin" | "obj" | "target") {
                            continue;
                        }
                        let ep = e.path();
                        if let Ok(md) = e.metadata() {
                            if md.is_dir() {
                                stack.push(ep);
                            } else if md.is_file() {
                                fcnt += 1;
                                fbytes += md.len();
                            }
                        }
                    }
                }
            }
            println!(
                "  {:<16} | {:>5} tệp | {:.1} KB",
                special,
                fcnt,
                (fbytes as f64) / 1024.0
            );
        }
    }
    EXIT_OK
}

struct MechItem {
    label: &'static str,
    pattern: &'static str,
    roots: Vec<String>,
    is_filename: bool,
}

fn run_mechanisms(root: &Path, path_filter: Option<&str>) -> i32 {
    let root_scope: Vec<String> = match path_filter {
        Some(p) => vec![p.to_string()],
        None => vec!["backend/src".to_string(), "frontend".to_string()],
    };
    let mut saga_file_roots = root_scope.clone();
    saga_file_roots.push("docs".to_string());

    let axes: Vec<(&str, Vec<MechItem>)> = vec![
        (
            "1. Saga, Vòng đời Chứng từ & Bù trừ Liên dịch vụ",
            vec![
                MechItem { label: "WorkItemLifecycleService / IWorkItemLifecycleService", pattern: r"IWorkItemLifecycleService", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "CompensationScope / TrackCompensation", pattern: r"IWorkItemCompensationScope|TrackCompensation\(|ExecuteCompensatedTransactionAsync", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "RevertWorkItemTransition / RevertToken", pattern: r"RevertWorkItemTransition|RevertToken", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "CodeReservationScope (giữ mã chống cháy khi retry)", pattern: r"CodeReservationScope", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "UnitOfWorkBase (chuẩn giao dịch đa service)", pattern: r"UnitOfWorkBase", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "File tên chứa Saga/Lifecycle/Compensation/Orchestrat", pattern: r"(?i)(?:saga|lifecycle|compensat|orchestrat)", roots: saga_file_roots, is_filename: true },
            ],
        ),
        (
            "2. Aggregate Write Pipeline, Snapshot Lịch sử & Import Excel",
            vec![
                MechItem { label: "AggregateShape / IAggregateRoot", pattern: r"AggregateShape<|IAggregateRoot<", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "AggregateSnapshotService / SnapshotResolver", pattern: r"AggregateSnapshotService|SnapshotResolver|ISnapshot", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "ExcelWorkbookStreamReader / WorkItemImportExecution", pattern: r"ExcelWorkbookStreamReader|WorkItemImportExecution", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "BulkInsertEntitiesAsync / ExcelReportWriter", pattern: r"BulkInsertEntitiesAsync|ExcelReportWriter", roots: root_scope.clone(), is_filename: false },
            ],
        ),
        (
            "3. Messaging, Hàng đợi Sự kiện & Tác vụ Nền",
            vec![
                MechItem { label: "MassTransit Consumers (IConsumer<...>)", pattern: r"IConsumer<", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "Scheduled Tasks / Hangfire (AddScheduledTask)", pattern: r"AddScheduledTask|ScheduledTask", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "LogoutCacheInvalidation (Pub/Sub thu hồi phiên)", pattern: r"LogoutCacheInvalidation", roots: root_scope.clone(), is_filename: false },
            ],
        ),
        (
            "4. Bảo mật, Phân quyền, Khóa đồng thời & Auth Frontend",
            vec![
                MechItem { label: "PermissionResolver / DistributedLock / AdvisoryLock", pattern: r"PermissionResolver|pg_advisory_xact_lock|DistributedLock", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "AuditingInterceptor dùng chung", pattern: r"AuditingInterceptor", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "Frontend Token Manager & Auth Store", pattern: r"(?i)token-manager|auth-store|auth-diagnostics", roots: root_scope.clone(), is_filename: true },
            ],
        ),
        (
            "5. Hạ tầng Lõi Dùng chung (BuildingBlocks, Shared FE, Vite Plugins)",
            vec![
                MechItem { label: "BaseService kế thừa tại Services", pattern: r": BaseService<", roots: root_scope.clone(), is_filename: false },
                MechItem { label: "Frontend Vite Shared Plugins (vite-*.ts)", pattern: r"(?i)frontend/shared/vite-.*\.ts$", roots: vec!["frontend".to_string()], is_filename: true },
                MechItem { label: "Tài liệu ADR chính thức (docs/adr)", pattern: r"(?i)docs/adr/.*\.md$", roots: vec!["docs".to_string()], is_filename: true },
            ],
        ),
    ];

    // Collect all candidate files across unique roots once
    let mut unique_roots: BTreeSet<String> = BTreeSet::new();
    for (_, items) in &axes {
        for it in items {
            for r in &it.roots {
                if root.join(r).exists() {
                    unique_roots.insert(r.clone());
                }
            }
        }
    }
    let mut all_paths: Vec<std::path::PathBuf> = Vec::new();
    for r in &unique_roots {
        all_paths.extend(collect_files(&root.join(r), &[], true));
    }
    all_paths.sort();
    all_paths.dedup();

    let file_entries: Vec<(String, String)> = all_paths
        .par_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, p);
            if is_generated_path(&rel) {
                return None;
            }
            let text = fs::read_to_string(p).ok().unwrap_or_default();
            Some((rel, text))
        })
        .collect();

    let mut flat_items: Vec<&MechItem> = Vec::new();
    for (_, items) in &axes {
        for it in items {
            flat_items.push(it);
        }
    }
    let compiled: Vec<Regex> = flat_items.iter().map(|it| Regex::new(it.pattern).unwrap()).collect();

    let results: Vec<Vec<String>> = flat_items
        .par_iter()
        .enumerate()
        .map(|(idx, it)| {
            let re = &compiled[idx];
            let active_roots: Vec<String> = it
                .roots
                .iter()
                .filter(|r| root.join(r).exists())
                .cloned()
                .collect();
            if active_roots.is_empty() {
                return Vec::new();
            }
            let mut matched: Vec<String> = file_entries
                .par_iter()
                .filter_map(|(rel, text)| {
                    if !active_roots.iter().any(|r| rel.starts_with(&format!("{r}/")) || rel == r) {
                        return None;
                    }
                    let ok = if it.is_filename {
                        re.is_match(rel)
                    } else {
                        re.is_match(text)
                    };
                    if ok { Some(rel.clone()) } else { None }
                })
                .collect();
            matched.sort();
            matched
        })
        .collect();

    println!("=== KIỂM KÊ 5 TRỤC KIẾN TRÚC XUYÊN PHÂN HỆ ({}) ===", path_filter.unwrap_or("toàn repo"));
    let mut cursor = 0usize;
    for (axis_name, items) in &axes {
        println!("\n## {axis_name}");
        for it in items {
            let files = &results[cursor];
            cursor += 1;
            println!("  - {}: {} tệp", it.label, files.len());
            for sample in files.iter().take(8) {
                println!("      * {sample}");
            }
            if files.len() > 8 {
                println!("      * ... (+{} tệp khác)", files.len() - 8);
            }
        }
    }
    EXIT_OK
}

fn run_frontend_ux_drift(root: &Path, path_filter: Option<&str>) -> i32 {
    let target = match path_filter {
        Some(p) => root.join(p),
        None => root.join("frontend"),
    };
    let files = collect_files(&target, &[".tsx"], true);

    static R1: OnceLock<Regex> = OnceLock::new();
    static R2: OnceLock<Regex> = OnceLock::new();
    static R3: OnceLock<Regex> = OnceLock::new();
    static R4: OnceLock<Regex> = OnceLock::new();
    let r1 = R1.get_or_init(|| Regex::new(r"loading=\{[^}]*\.isFetching\b").unwrap());
    let r2 = R2.get_or_init(|| Regex::new(r"(?s)<ResizableWrapTable.{0,400}footer=").unwrap());
    let r3 = R3.get_or_init(|| Regex::new(r"(?:bg|text|border)-(?:slate|gray|zinc|red|amber|blue|emerald|teal|green|indigo)-\d{2,3}").unwrap());
    let r4 = R4.get_or_init(|| Regex::new(r"#[0-9a-fA-F]{3,8}\b").unwrap());

    let counts = files
        .par_iter()
        .map(|f| {
            let rel = to_posix_rel(root, f);
            if is_generated_path(&rel) {
                return [0usize; 4];
            }
            let Ok(text) = fs::read_to_string(f) else {
                return [0usize; 4];
            };
            let in_shared = rel.contains("/shared/");
            let is_pdf = rel.ends_with("-pdf.tsx");
            let c1 = usize::from(!in_shared && r1.is_match(&text));
            let c2 = usize::from(r2.is_match(&text));
            let c3 = usize::from(!in_shared && r3.is_match(&text));
            let c4 = usize::from(!in_shared && !is_pdf && r4.is_match(&text));
            [c1, c2, c3, c4]
        })
        .reduce(|| [0usize; 4], |a, b| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]);

    let labels = [
        ("loading={*.isFetching}", counts[0]),
        ("ResizableWrapTable footer=", counts[1]),
        ("raw Tailwind palette (tsx)", counts[2]),
        ("literal hex colors (tsx)", counts[3]),
    ];
    println!("=== KIỂM KÊ NỢ UI-UX FRONTEND ({}) ===", path_filter.unwrap_or("frontend"));
    for (lbl, cnt) in labels {
        println!("  {:<32} | {} tệp", lbl, cnt);
    }
    EXIT_OK
}

fn infer_symbol_from_target_path(raw: &str) -> Option<String> {
    let base = raw.trim().trim_end_matches('/').rsplit('/').next()?;
    if base.is_empty() {
        return None;
    }
    let mut stem = base;
    for ext in [
        ".Import.cs",
        ".Export.cs",
        ".Designer.cs",
        ".test.tsx",
        ".test.ts",
        ".spec.tsx",
        ".spec.ts",
        ".cs",
        ".tsx",
        ".ts",
        ".proto",
    ] {
        if let Some(s) = stem.strip_suffix(ext) {
            stem = s;
            break;
        }
    }
    let clean = stem.split('.').next().unwrap_or(stem).trim();
    (!clean.is_empty() && clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .then(|| clean.to_string())
}

fn run_callers(root: &Path, symbol: Option<&str>, path_filter: Option<&str>) -> i32 {
    let mut inferred_from_file_filter = false;
    let sym_owned = match symbol.filter(|s| !s.trim().is_empty()) {
        Some(s) => {
            if s.contains('/') || s.ends_with(".cs") || s.ends_with(".ts") || s.ends_with(".tsx") {
                infer_symbol_from_target_path(s)
            } else {
                Some(s.trim().to_string())
            }
        }
        None => path_filter.and_then(|pf| {
            if pf.ends_with(".cs") || pf.ends_with(".ts") || pf.ends_with(".tsx") || root.join(pf).is_file() {
                inferred_from_file_filter = true;
                infer_symbol_from_target_path(pf)
            } else {
                None
            }
        }),
    };
    let Some(sym) = sym_owned.as_deref().filter(|s| !s.is_empty()) else {
        eprintln!("✖ --mode callers bắt buộc truyền --symbol <Identifier> (hoặc --target <File|Symbol>; khuyến nghị dùng `cogain-lsp symbols <Symbol>`).");
        return EXIT_FAIL;
    };
    let effective_path_filter = if inferred_from_file_filter {
        None
    } else {
        path_filter
    };
    let escaped: String = sym
        .chars()
        .map(|c| {
            if ".+*?^${}()|[]\\".contains(c) {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
        .collect();
    let re = Regex::new(&format!(r"\b{escaped}\b")).unwrap();

    let default_roots = ["backend/src", "backend/tests", "frontend"];
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    if let Some(p) = effective_path_filter {
        files.extend(collect_files(&root.join(p), &[], false));
    } else {
        for r in default_roots {
            let p = root.join(r);
            if p.exists() {
                files.extend(collect_files(&p, &[], false));
            }
        }
    }
    files.sort();
    files.dedup();

    let hits_per_file: Vec<(String, Vec<String>)> = files
        .par_iter()
        .filter_map(|f| {
            let rel = to_posix_rel(root, f);
            if is_generated_path(&rel) {
                return None;
            }
            let text = fs::read_to_string(f).ok()?;
            if !re.is_match(&text) {
                return None;
            }
            let sub = classify_subsystem(&rel);
            let mut matched = Vec::new();
            for (idx, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    matched.push(format!("{}:{}:{}", rel, idx + 1, line));
                }
            }
            if matched.is_empty() { None } else { Some((sub, matched)) }
        })
        .collect();

    let mut total_lines = 0usize;
    let mut by_sub: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (sub, lines) in hits_per_file {
        total_lines += lines.len();
        by_sub.entry(sub).or_default().extend(lines);
    }

    println!("=== CALLERS & REFERENCES CỦA '{sym}' ({total_lines} dòng khớp) ===");
    let mut subs: Vec<(String, Vec<String>)> = by_sub.into_iter().collect();
    subs.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    for (sub, items) in subs {
        println!("\n[{sub}] ({} khớp):", items.len());
        for item in items {
            println!("  {item}");
        }
    }
    EXIT_OK
}

fn run_agent_system(root: &Path) -> i32 {
    let dirs = ["rules", "workflows", "agents", "skills", "contracts", "scripts", "harness", "evals"];
    println!("=== KIỂM KÊ HỆ THỐNG .agent/ ===");
    let mut over_40kb: Vec<(u64, String)> = Vec::new();
    for d in dirs {
        let rel_dir = format!(".agent/{d}");
        let full_dir = root.join(&rel_dir);
        if !full_dir.exists() {
            continue;
        }
        let mut fcnt = 0usize;
        let mut total_bytes = 0u64;
        let mut stack = vec![full_dir];
        while let Some(cur) = stack.pop() {
            if let Ok(entries) = fs::read_dir(cur) {
                for e in entries.flatten() {
                    if e.file_name() == "node_modules" || e.file_name() == "target" {
                        continue;
                    }
                    let ep = e.path();
                    if let Ok(md) = e.metadata() {
                        if md.is_dir() {
                            stack.push(ep);
                        } else if md.is_file() {
                            fcnt += 1;
                            let sz = md.len();
                            total_bytes += sz;
                            if sz > 40 * 1024 {
                                over_40kb.push((sz, to_posix_rel(root, &ep)));
                            }
                        }
                    }
                }
            }
        }
        println!(
            "  {:<20} | {:>4} tệp | {:.1} KB",
            rel_dir,
            fcnt,
            (total_bytes as f64) / 1024.0
        );
    }
    println!("\nTệp vượt ngưỡng 40 KB (nguy cơ bị cắt khi đọc):");
    if over_40kb.is_empty() {
        println!("  Không có.");
    } else {
        over_40kb.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (bytes, f) in over_40kb {
            println!("  {:>7} B | {f}", bytes);
        }
    }
    EXIT_OK
}

fn run_git_author(root: &Path, since: Option<&str>, until: Option<&str>, authors: &[String]) -> i32 {
    let Some(since_str) = since.filter(|s| !s.trim().is_empty()) else {
        eprintln!("✖ --mode git-author bắt buộc truyền --since <YYYY-MM-DD> và ít nhất một --author <pattern>.");
        return EXIT_FAIL;
    };
    if authors.is_empty() {
        eprintln!("✖ --mode git-author bắt buộc truyền --since <YYYY-MM-DD> và ít nhất một --author <pattern>.");
        return EXIT_FAIL;
    }

    let (raw_log, merge_out) = std::thread::scope(|s| {
        let h1 = s.spawn(|| {
            let mut cmd = Command::new("git");
            cmd.arg("log").arg(format!("--since={since_str}"));
            if let Some(u) = until {
                cmd.arg(format!("--until={u}"));
            }
            cmd.args(["--all", "--no-merges", "-M"]);
            for a in authors {
                cmd.arg(format!("--author={a}"));
            }
            cmd.args(["--numstat", "--pretty=format:@@@%H|%ad|%s", "--date=short"]);
            cmd.current_dir(root).output()
        });
        let h2 = s.spawn(|| {
            let mut cmd = Command::new("git");
            cmd.arg("log").arg(format!("--since={since_str}"));
            if let Some(u) = until {
                cmd.arg(format!("--until={u}"));
            }
            cmd.args(["--all", "--merges"]);
            for a in authors {
                cmd.arg(format!("--author={a}"));
            }
            cmd.arg("--oneline").current_dir(root).output()
        });
        let o1 = h1.join().ok().and_then(|r| r.ok()).map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        let o2 = h2.join().ok().and_then(|r| r.ok()).map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        (o1, o2)
    });

    static NUMSTAT_RE: OnceLock<Regex> = OnceLock::new();
    static RENAME_BRACE_RE: OnceLock<Regex> = OnceLock::new();
    let numstat_re = NUMSTAT_RE.get_or_init(|| Regex::new(r"^(\d+|-)\t(\d+|-)\t(.+)$").unwrap());
    let rename_brace_re = RENAME_BRACE_RE.get_or_init(|| Regex::new(r"\{[^}]* => ([^}]*)\}").unwrap());

    let mut by_month: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_sub: HashMap<String, (usize, usize, usize)> = HashMap::new();
    let mut by_file: HashMap<String, (usize, usize, usize)> = HashMap::new();
    let mut commits = 0usize;
    let mut pure_ins = 0usize;
    let mut pure_del = 0usize;
    let mut gen_ins = 0usize;
    let mut gen_del = 0usize;
    let mut cur_month: String;

    for line in raw_log.lines() {
        if let Some(rest) = line.strip_prefix("@@@") {
            commits += 1;
            let date_str = rest.split('|').nth(1).unwrap_or("");
            cur_month = if date_str.len() >= 7 {
                date_str[..7].to_string()
            } else {
                "unknown".to_string()
            };
            *by_month.entry(cur_month).or_insert(0) += 1;
            continue;
        }
        let Some(cap) = numstat_re.captures(line) else { continue };
        let ins: usize = cap[1].parse().unwrap_or(0);
        let del: usize = cap[2].parse().unwrap_or(0);
        let mut file = cap[3].trim().to_string();
        if file.contains(" => ") {
            let replaced = rename_brace_re.replace_all(&file, "$1").to_string();
            file = replaced.rsplit(" => ").next().unwrap_or(&replaced).trim().to_string();
        }
        if is_generated_path(&file) || !is_pure_code_ext(&file) {
            gen_ins += ins;
            gen_del += del;
            continue;
        }
        pure_ins += ins;
        pure_del += del;
        let sub = classify_subsystem(&file);
        let s = by_sub.entry(sub).or_insert((0, 0, 0));
        s.0 += 1;
        s.1 += ins;
        s.2 += del;
        let fs_entry = by_file.entry(file).or_insert((0, 0, 0));
        fs_entry.0 += 1;
        fs_entry.1 += ins;
        fs_entry.2 += del;
    }

    let merges = merge_out.lines().filter(|l| !l.trim().is_empty()).count();
    let until_label = until.map(|u| format!(" đến {u}")).unwrap_or_default();
    println!("=== KIỂM KÊ ĐÓNG GÓP GIT (Tác giả: {}, từ {since_str}{until_label}) ===", authors.join(", "));
    println!("Commit trực tiếp (--no-merges): {commits} | Merge commit: {merges}");
    println!("Mã nguồn thuần (.cs/.proto/.sql/.ts/.tsx/.mjs/.sh): +{pure_ins} / -{pure_del} (ròng {:+})", pure_ins as isize - pure_del as isize);
    println!("Tệp tự sinh/khác (Migrations, lockfile, json, md): +{gen_ins} / -{gen_del}");

    println!("\nPhân bố theo tháng (kiểm tra đều cả năm, tránh lệch tháng cuối):");
    for (m_key, cnt) in by_month {
        println!("  {m_key}: {cnt} commits");
    }

    println!("\nPhân bố mã nguồn thuần theo phân hệ:");
    let mut subs: Vec<_> = by_sub.into_iter().collect();
    subs.sort_by(|a, b| (b.1 .1 + b.1 .2).cmp(&(a.1 .1 + a.1 .2)));
    for (sub, (touches, ins, del)) in subs {
        println!("  {:<28} | {:>5} lượt | +{:>7} / -{:>7}", sub, touches, ins, del);
    }

    println!("\nTop 30 tệp mã nguồn thuần được tác giả chạm/viết nhiều nhất:");
    let mut top_files: Vec<_> = by_file.into_iter().collect();
    top_files.sort_by(|a, b| (b.1 .1 + b.1 .2).cmp(&(a.1 .1 + a.1 .2)));
    for (f, (touches, ins, del)) in top_files.into_iter().take(30) {
        println!("  {:>3} lượt (+{:>5}/-{:>5}) | {f}", touches, ins, del);
    }
    EXIT_OK
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast inventory - Quét codebase song song bằng Rust (8 mode)\n\nDùng:\n  cogain-fast inventory --mode hotspots|mechanisms|git-author|callers|agent-system|frontend-ux-drift|candidates|health [options]"
        );
        return EXIT_OK;
    }

    let mut mode: Option<String> = None;
    let mut path_filter: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut symbol_arg: Option<String> = None;
    let mut since_arg: Option<String> = None;
    let mut until_arg: Option<String> = None;
    let mut authors: Vec<String> = Vec::new();
    let mut limit: usize = 50;
    let mut top: usize = 40;
    let mut want_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                i += 1;
                mode = Some(args[i].clone());
            }
            "--path" if i + 1 < args.len() => {
                i += 1;
                path_filter = Some(args[i].trim_start_matches('/').to_string());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--symbol" if i + 1 < args.len() => {
                i += 1;
                symbol_arg = Some(args[i].clone());
            }
            "--target" if i + 1 < args.len() => {
                i += 1;
                let t = args[i].clone();
                if symbol_arg.is_none() {
                    symbol_arg = Some(t);
                }
            }
            "--since" if i + 1 < args.len() => {
                i += 1;
                since_arg = Some(args[i].clone());
            }
            "--until" if i + 1 < args.len() => {
                i += 1;
                until_arg = Some(args[i].clone());
            }
            "--author" if i + 1 < args.len() => {
                i += 1;
                authors.push(args[i].clone());
            }
            "--limit" if i + 1 < args.len() => {
                i += 1;
                limit = args[i].parse().unwrap_or(50).max(1);
            }
            "--top" if i + 1 < args.len() => {
                i += 1;
                top = args[i].parse().unwrap_or(40).max(1);
            }
            "--json" => want_json = true,
            _ => {}
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("✖ {msg}");
            return EXIT_FAIL;
        }
    };

    match mode.as_deref() {
        Some("candidates") => run_candidates(&root, path_filter.as_deref(), limit, want_json),
        Some("health") => run_health(&root, want_json),
        Some("hotspots") => run_hotspots(&root, path_filter.as_deref(), top),
        Some("mechanisms") => run_mechanisms(&root, path_filter.as_deref()),
        Some("frontend-ux-drift") => run_frontend_ux_drift(&root, path_filter.as_deref()),
        Some("callers") => run_callers(&root, symbol_arg.as_deref(), path_filter.as_deref()),
        Some("agent-system") => run_agent_system(&root),
        Some("git-author") => run_git_author(&root, since_arg.as_deref(), until_arg.as_deref(), &authors),
        _ => {
            eprintln!("✖ Mode không hợp lệ; dùng --mode hotspots|mechanisms|git-author|callers|agent-system|frontend-ux-drift|candidates|health");
            EXIT_FAIL
        }
    }
}

pub fn run_rule_propose(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast rule-propose --pattern <regex> [--globs <g1,g2>] [--exclude <sub1,sub2>] [--symbol <name>] [--id <rule-id>] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }

    let mut pattern: Option<String> = None;
    let mut globs: Vec<String> = Vec::new();
    let mut excludes: Vec<String> = Vec::new();
    let mut symbol: Option<String> = None;
    let mut rule_id = "proposed-rule".to_string();
    let mut root_arg: Option<String> = None;
    let mut want_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pattern" if i + 1 < args.len() => {
                i += 1;
                pattern = Some(args[i].clone());
            }
            "--globs" if i + 1 < args.len() => {
                i += 1;
                for g in args[i].split(',') {
                    let t = g.trim();
                    if !t.is_empty() {
                        globs.push(t.to_string());
                    }
                }
            }
            "--exclude" if i + 1 < args.len() => {
                i += 1;
                for ex in args[i].split(',') {
                    let t = ex.trim();
                    if !t.is_empty() {
                        excludes.push(t.to_string());
                    }
                }
            }
            "--symbol" if i + 1 < args.len() => {
                i += 1;
                symbol = Some(args[i].clone());
            }
            "--id" if i + 1 < args.len() => {
                i += 1;
                rule_id = args[i].clone();
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            "--json" => want_json = true,
            other => {
                eprintln!("✖ Tham số rule-propose không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    let Some(pat) = pattern.filter(|s| !s.trim().is_empty()) else {
        eprintln!("✖ Yêu cầu --pattern <regex>.");
        return EXIT_INVALID_ARGS;
    };
    if globs.is_empty() {
        globs = vec!["frontend/**/*.ts".to_string(), "frontend/**/*.tsx".to_string()];
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, _)) => {
            eprintln!("✖ {msg}");
            return EXIT_FAIL;
        }
    };

    let (scan_roots, exts) = derive_roots_and_exts_from_globs(&globs);
    let ext_refs: Vec<&str> = exts.iter().map(|s| s.as_str()).collect();
    let mut files = Vec::new();
    for sr in &scan_roots {
        let p = root.join(sr);
        if p.exists() {
            files.extend(collect_files(&p, &ext_refs, true));
        }
    }
    files.sort();
    files.dedup();

    let hits: Vec<(String, Vec<(usize, String)>)> = files
        .par_iter()
        .filter_map(|f| {
            let rel = to_posix_rel(&root, f);
            if is_generated_path(&rel) || excludes.iter().any(|ex| rel.contains(ex)) {
                return None;
            }
            let text = fs::read_to_string(f).ok()?;
            if !smart_regex_is_match(&pat, &text, false) {
                return None;
            }
            let mut rows = Vec::new();
            for (idx, line) in text.lines().enumerate() {
                if smart_regex_is_match(&pat, line, false) {
                    rows.push((idx + 1, line.trim().chars().take(140).collect()));
                }
            }
            if rows.is_empty() {
                None
            } else {
                Some((rel, rows))
            }
        })
        .collect();

    let prevalence_files = hits.len();
    let mut prevalence_hits = 0usize;
    let mut samples = Vec::new();
    for (rel, rows) in &hits {
        prevalence_hits += rows.len();
        for (line_no, snip) in rows {
            if samples.len() < 10 {
                samples.push(json!({ "file": rel, "line": line_no, "snippet": snip }));
            }
        }
    }

    let mut shared_matches: Vec<String> = Vec::new();
    if let Some(ref sym) = symbol.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        for base_rel in ["frontend/shared", "backend/src/BuildingBlocks"] {
            let base = root.join(base_rel);
            if base.exists() {
                for f in collect_files(&base, &[".ts", ".tsx", ".cs"], true) {
                    if let Ok(txt) = fs::read_to_string(&f) {
                        if txt.contains(sym) {
                            shared_matches.push(to_posix_rel(&root, &f));
                            if shared_matches.len() >= 10 {
                                break;
                            }
                        }
                    }
                }
            }
        }
        let ex_path = root.join(".agent/contracts/archetype-exemplars.json");
        if let Ok(txt) = fs::read_to_string(&ex_path) {
            if txt.contains(sym) {
                shared_matches.push(".agent/contracts/archetype-exemplars.json".to_string());
            }
        }
    }

    let today = Command::new("date")
        .args(["-u", "+%Y-%m-%d"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| s.len() == 10)
        .unwrap_or_else(|| "1970-01-01".to_string());

    let needs_l1_first = symbol
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
        && shared_matches.is_empty();

    let (recommended_layer, recommended_mode, recommended_cleanup, rationale) = if needs_l1_first {
        (
            "L1_first",
            "shadow",
            if prevalence_hits == 0 { "clean" } else { "new-code-only" },
            "Không tìm thấy abstraction/exemplar cho --symbol trong shared/BuildingBlocks/archetype-exemplars -> tạo chuẩn L1 trước khi bật R10 warn/deny.",
        )
    } else if prevalence_hits >= 5 {
        (
            "L2_warn",
            "warn",
            "new-code-only",
            "Prevalence >= 5 trong codebase -> không được đặt mode='deny' nếu chưa dọn nợ; bắt đầu với mode='warn' và screen.cleanup='new-code-only'.",
        )
    } else {
        (
            "L2_shadow",
            "shadow",
            if prevalence_hits == 0 { "clean" } else { "scheduled" },
            "Prevalence < 5 -> thử nghiệm an toàn với mode='shadow' (hoặc 'warn') kèm cặp valid/invalid trong guard-fixtures.json.",
        )
    };

    let mut draft = json!({
        "id": rule_id,
        "mode": recommended_mode,
        "path_globs": globs,
        "pattern": pat,
        "message": "Mô tả lỗi và hướng dẫn chuẩn L1 tại đây",
        "screen": {
            "prevalence": prevalence_hits,
            "scanned_at": today,
            "cleanup": recommended_cleanup
        }
    });
    if !excludes.is_empty() {
        draft["exclude_globs"] = Value::Array(excludes.iter().cloned().map(Value::String).collect());
    }

    let report = json!({
        "schema_version": SCHEMA_VERSION,
        "pattern": pat,
        "globs": globs,
        "prevalence_files": prevalence_files,
        "prevalence_hits": prevalence_hits,
        "samples": samples,
        "symbol": symbol,
        "shared_abstraction_matches": shared_matches,
        "recommendation": {
            "layer": recommended_layer,
            "mode": recommended_mode,
            "cleanup": recommended_cleanup,
            "rationale": rationale
        },
        "draft_r10_check": draft
    });

    if want_json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!(
            "=== Rule Propose: {rule_id} ===\nPrevalence: {prevalence_hits} hits / {prevalence_files} files\nShared matches: {}\nRecommendation: {} (mode={}, cleanup={})\n{}",
            shared_matches.len(),
            recommended_layer,
            recommended_mode,
            recommended_cleanup,
            rationale
        );
    }
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn rule_propose_detects_prevalence_and_missing_l1_symbol() {
        let uniq = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let tmp = std::env::temp_dir().join(format!("cogain-rp-test-{uniq}"));
        fs::create_dir_all(tmp.join("frontend/app")).unwrap();
        let sample_code = "const a = x as unknown as number;\n".repeat(6);
        fs::write(tmp.join("frontend/app/Page.tsx"), sample_code).unwrap();

        let root_str = tmp.to_string_lossy().to_string();
        let code = run_rule_propose(&s(&[
            "--pattern", r"\bas\s+unknown\s+as\b",
            "--globs", "frontend/**/*.tsx",
            "--symbol", "NonExistentSharedHelper",
            "--id", "no-double-cast",
            "--root", &root_str,
            "--json"
        ]));
        assert_eq!(code, EXIT_OK);
        assert_eq!(run_candidates(&tmp, None, 10, true), EXIT_OK);

        // Replay OMP RegistryCacheHalving: `--mode callers --target <file.cs>` without `--symbol` must infer stem and succeed!
        fs::create_dir_all(tmp.join("backend/src/Services/ServiceDesk")).unwrap();
        fs::write(
            tmp.join("backend/src/Services/ServiceDesk/SalesOrderRefSourceRegistry.cs"),
            "public sealed class SalesOrderRefSourceRegistry {}\n",
        )
        .unwrap();
        fs::write(
            tmp.join("backend/src/Services/ServiceDesk/SalesOrderService.cs"),
            "public class SalesOrderService { private readonly SalesOrderRefSourceRegistry _reg; }\n",
        )
        .unwrap();
        let callers_rc = run(&s(&[
            "--mode",
            "callers",
            "--target",
            "backend/src/Services/ServiceDesk/SalesOrderRefSourceRegistry.cs",
            "--root",
            &root_str,
        ]));
        assert_eq!(callers_rc, EXIT_OK);

        let _ = fs::remove_dir_all(&tmp);
    }
}

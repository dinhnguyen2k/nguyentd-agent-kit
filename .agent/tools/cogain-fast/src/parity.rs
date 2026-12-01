use crate::common::{
    collect_files, resolve_target_root, to_posix_rel, EXIT_DEGRADED, EXIT_INVALID_ARGS, EXIT_OK,
    SCHEMA_VERSION,
};
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Clone, Serialize)]
struct EnumMember {
    name: String,
    value: i64,
    has_description: bool,
}

#[derive(Clone)]
struct ParsedEnum {
    name: String,
    file: String,
    members: Vec<EnumMember>,
}

fn parse_cs_enums(text: &str, rel: &str) -> Vec<ParsedEnum> {
    static CS_ENUM_RE: OnceLock<Regex> = OnceLock::new();
    static CS_DESC_RE: OnceLock<Regex> = OnceLock::new();
    static CS_MEM_RE: OnceLock<Regex> = OnceLock::new();
    static CS_CMT_RE: OnceLock<Regex> = OnceLock::new();
    let enum_re = CS_ENUM_RE.get_or_init(|| Regex::new(r"(?s)public\s+enum\s+([A-Za-z_][A-Za-z0-9_]*)[^{]*\{(.*?)\}").unwrap());
    let desc_re = CS_DESC_RE.get_or_init(|| Regex::new(r"\[Description\s*\(").unwrap());
    let mem_re = CS_MEM_RE.get_or_init(|| Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)(?:\s*=\s*(-?\d+))?\s*,?$").unwrap());
    let comment_re = CS_CMT_RE.get_or_init(|| Regex::new(r"//.*$").unwrap());

    let mut out = Vec::new();
    for cap in enum_re.captures_iter(text) {
        let name = cap[1].to_string();
        let body = &cap[2];
        let mut members = Vec::new();
        let mut next_val: i64 = 0;
        let mut has_desc = false;
        for line in body.lines() {
            let clean = comment_re.replace(line, "").trim().to_string();
            if clean.is_empty() {
                continue;
            }
            if desc_re.is_match(&clean) {
                has_desc = true;
            }
            if let Some(mc) = mem_re.captures(&clean) {
                let val = mc
                    .get(2)
                    .and_then(|m| m.as_str().parse::<i64>().ok())
                    .unwrap_or(next_val);
                next_val = val + 1;
                members.push(EnumMember {
                    name: mc[1].to_string(),
                    value: val,
                    has_description: has_desc,
                });
                has_desc = false;
            }
        }
        out.push(ParsedEnum {
            name,
            file: rel.to_string(),
            members,
        });
    }
    out
}

fn parse_ts_enums(text: &str, rel: &str) -> Vec<ParsedEnum> {
    static TS_ENUM_RE: OnceLock<Regex> = OnceLock::new();
    static TS_MEM_RE: OnceLock<Regex> = OnceLock::new();
    static TS_CMT_RE: OnceLock<Regex> = OnceLock::new();
    let enum_re = TS_ENUM_RE.get_or_init(|| Regex::new(r"(?s)export\s+enum\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{(.*?)\}").unwrap());
    let mem_re = TS_MEM_RE.get_or_init(|| Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)(?:\s*=\s*(-?\d+))?\s*,?$").unwrap());
    let comment_re = TS_CMT_RE.get_or_init(|| Regex::new(r"//.*$").unwrap());

    let mut out = Vec::new();
    for cap in enum_re.captures_iter(text) {
        let name = cap[1].to_string();
        let body = &cap[2];
        let mut members = Vec::new();
        let mut next_val: i64 = 0;
        for line in body.lines() {
            let clean = comment_re.replace(line, "").trim().to_string();
            if clean.is_empty() {
                continue;
            }
            if let Some(mc) = mem_re.captures(&clean) {
                let val = mc
                    .get(2)
                    .and_then(|m| m.as_str().parse::<i64>().ok())
                    .unwrap_or(next_val);
                next_val = val + 1;
                members.push(EnumMember {
                    name: mc[1].to_string(),
                    value: val,
                    has_description: true,
                });
            }
        }
        out.push(ParsedEnum {
            name,
            file: rel.to_string(),
            members,
        });
    }
    out
}

fn check_enums_parity(root: &Path) -> Result<(serde_json::Value, serde_json::Value), (String, i32)> {
    let be_dir = root.join("backend/src/BuildingBlocks/Shared/Enums");
    let fe_shared_dir = root.join("frontend/shared/enums");
    if !be_dir.exists() {
        return Err((format!("Không tìm thấy thư mục BE enums: {}", be_dir.display()), EXIT_DEGRADED));
    }

    let cs_files = collect_files(&be_dir, &[".cs"], false);
    let mut cs_parsed: Vec<ParsedEnum> = cs_files
        .par_iter()
        .flat_map_iter(|f| {
            let rel = to_posix_rel(root, f);
            fs::read_to_string(f)
                .map(|t| parse_cs_enums(&t, &rel))
                .unwrap_or_default()
        })
        .collect();
    cs_parsed.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.name.cmp(&b.name)));

    let mut be_by_name: BTreeMap<String, ParsedEnum> = BTreeMap::new();
    let mut missing_description = Vec::new();
    for en in cs_parsed {
        let without_desc: Vec<String> = en
            .members
            .iter()
            .filter(|m| !m.has_description)
            .map(|m| m.name.clone())
            .collect();
        if !without_desc.is_empty() {
            missing_description.push(json!({
                "enum": en.name,
                "file": en.file,
                "members": without_desc
            }));
        }
        be_by_name.insert(en.name.clone(), en);
    }

    let ts_files = collect_files(&fe_shared_dir, &[".ts"], false);
    let mut ts_parsed: Vec<ParsedEnum> = ts_files
        .par_iter()
        .flat_map_iter(|f| {
            let rel = to_posix_rel(root, f);
            fs::read_to_string(f)
                .map(|t| parse_ts_enums(&t, &rel))
                .unwrap_or_default()
        })
        .collect();
    ts_parsed.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.name.cmp(&b.name)));

    let mut fe_by_name: BTreeMap<String, ParsedEnum> = BTreeMap::new();
    for en in ts_parsed {
        fe_by_name.insert(en.name.clone(), en);
    }

    let mut value_mismatches = Vec::new();
    for (name, fe) in &fe_by_name {
        let Some(be) = be_by_name.get(name) else {
            continue;
        };
        let be_map: HashMap<&str, i64> = be.members.iter().map(|m| (m.name.as_str(), m.value)).collect();
        for fm in &fe.members {
            if let Some(&bv) = be_map.get(fm.name.as_str()) {
                if bv != fm.value {
                    value_mismatches.push(json!({
                        "enum": name,
                        "member": fm.name,
                        "be_value": bv,
                        "fe_value": fm.value,
                        "be_file": be.file,
                        "fe_file": fe.file,
                    }));
                }
            }
        }
    }

    let mut app_occ: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let fe_root = root.join("frontend");
    if fe_root.exists() {
        for f in collect_files(&fe_root, &[".enum.ts"], false) {
            let rel = to_posix_rel(root, &f);
            if rel.starts_with("frontend/shared/") {
                continue;
            }
            let base = f
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            app_occ.entry(base).or_default().push(rel);
        }
    }
    let duplicated_app_enums: Vec<_> = app_occ
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|(file_name, files)| json!({ "fileName": file_name, "files": files }))
        .collect();

    Ok((
        json!({ "be_enums": be_by_name.len(), "fe_shared_enums": fe_by_name.len() }),
        json!([{
            "missing_description": missing_description,
            "value_mismatches": value_mismatches,
            "duplicated_app_enums": duplicated_app_enums
        }]),
    ))
}

fn check_proto_compat(root: &Path, explicit_base: Option<&str>) -> Result<(serde_json::Value, serde_json::Value), (String, i32)> {
    let mut base = explicit_base.map(|s| s.to_string());
    if base.is_none() {
        for cand in ["origin/develop", "develop", "HEAD~1"] {
            if let Ok(st) = Command::new("git")
                .args(["rev-parse", "--verify", "--quiet", cand])
                .current_dir(root)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                if st.success() {
                    base = Some(cand.to_string());
                    break;
                }
            }
        }
    }
    let Some(base_ref) = base else {
        return Err(("Không tìm thấy nhánh base để so .proto.".to_string(), EXIT_DEGRADED));
    };
    let out = Command::new("git")
        .args(["diff", "--unified=0", &format!("{base_ref}...HEAD"), "--", "*.proto"])
        .current_dir(root)
        .output()
        .map_err(|e| (format!("git diff lỗi: {e}"), EXIT_DEGRADED))?;
    let diff_out = String::from_utf8_lossy(&out.stdout).to_string();
    if diff_out.trim().is_empty() {
        return Ok((
            json!({ "base": base_ref, "proto_files_changed": 0 }),
            json!([{ "classification": "no_proto_changes", "breaking": [], "backward_compatible": [] }]),
        ));
    }

    let rpc_re = Regex::new(r"\brpc\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(([^)]+)\)\s*returns\s*\(([^)]+)\)").unwrap();
    let field_re = Regex::new(r"^(?:repeated\s+|optional\s+)?([A-Za-z0-9_.]+)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(\d+)\s*;").unwrap();

    #[derive(Clone)]
    struct FieldInfo {
        file: String,
        ty: String,
        name: String,
        number: String,
    }

    let mut current_file = String::new();
    let mut removed: BTreeMap<String, FieldInfo> = BTreeMap::new();
    let mut added: BTreeMap<String, FieldInfo> = BTreeMap::new();
    let mut breaking = Vec::new();
    let mut compatible = Vec::new();

    for line in diff_out.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current_file = rest.trim().to_string();
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("@@") {
            continue;
        }
        let (is_minus, body) = if let Some(b) = line.strip_prefix('-') {
            (true, b.trim())
        } else if let Some(b) = line.strip_prefix('+') {
            (false, b.trim())
        } else {
            continue;
        };
        if body.is_empty() || body.starts_with("//") {
            continue;
        }
        if rpc_re.is_match(body) {
            if is_minus {
                breaking.push(json!({ "file": current_file, "kind": "rpc_removed_or_changed", "detail": body }));
            } else {
                compatible.push(json!({ "file": current_file, "kind": "rpc_added_or_updated", "detail": body }));
            }
            continue;
        }
        if let Some(cap) = field_re.captures(body) {
            let key = format!("{}:{}", current_file, &cap[3]);
            let info = FieldInfo {
                file: current_file.clone(),
                ty: cap[1].to_string(),
                name: cap[2].to_string(),
                number: cap[3].to_string(),
            };
            if is_minus {
                removed.insert(key, info);
            } else {
                added.insert(key, info);
            }
        }
    }

    for (key, rem) in &removed {
        if let Some(add) = added.get(key) {
            if add.ty != rem.ty {
                breaking.push(json!({
                    "file": rem.file,
                    "kind": "field_type_changed",
                    "detail": format!("#{}: {} -> {}", rem.number, rem.ty, add.ty)
                }));
            } else {
                compatible.push(json!({
                    "file": rem.file,
                    "kind": "field_renamed_same_type_tag",
                    "detail": format!("#{}: {} -> {}", rem.number, rem.name, add.name)
                }));
            }
        } else {
            breaking.push(json!({
                "file": rem.file,
                "kind": "field_deleted_or_renumbered",
                "detail": format!("{} {} = {}", rem.ty, rem.name, rem.number)
            }));
        }
    }
    for (key, add) in &added {
        if !removed.contains_key(key) {
            compatible.push(json!({
                "file": add.file,
                "kind": "field_added",
                "detail": format!("{} {} = {}", add.ty, add.name, add.number)
            }));
        }
    }

    let classification = if breaking.is_empty() {
        "backward_compatible"
    } else {
        "breaking"
    };
    Ok((
        json!({ "base": base_ref, "proto_diff_bytes": diff_out.len() }),
        json!([{
            "classification": classification,
            "breaking": breaking,
            "backward_compatible": compatible
        }]),
    ))
}

pub fn run(args: &[String]) -> i32 {
    let want_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Cogain BE <-> FE Contract Parity CLI (Rust, chỉ đọc)\n\nCách dùng:\n  cogain-fast check-parity enums [--root <dir>] [--json]\n  cogain-fast check-parity proto [--base <ref>] [--root <dir>] [--json]"
        );
        return EXIT_OK;
    }
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        let err = "Subcommand không hợp lệ ''. Cần: enums | proto";
        if want_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "invalid_args",
                    "error": err,
                    "scope": {},
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }))
                .unwrap()
            );
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    };
    if !matches!(cmd, "enums" | "proto") {
        let err = format!("Subcommand không hợp lệ '{cmd}'. Cần: enums | proto");
        if want_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "invalid_args",
                    "error": err,
                    "scope": {},
                    "findings": [],
                    "changes": [],
                    "skipped": [],
                    "verification": { "status": "not_run" }
                }))
                .unwrap()
            );
        } else {
            eprintln!("✖ {err}");
        }
        return EXIT_INVALID_ARGS;
    }

    let mut base: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--base" if i + 1 < args.len() => {
                i += 1;
                base = Some(args[i].clone());
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }

    let root = match resolve_target_root(root_arg.as_deref()) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("✖ {msg}");
            return code;
        }
    };

    let res = match cmd {
        "enums" => check_enums_parity(&root),
        _ => check_proto_compat(&root, base.as_deref()),
    };

    match res {
        Ok((scope, findings)) => {
            let payload = json!({
                "schema_version": SCHEMA_VERSION,
                "status": "ok",
                "scope": scope,
                "findings": findings,
                "changes": [],
                "skipped": [],
                "verification": { "status": "static_parity_check" }
            });
            println!("{}", serde_json::to_string_pretty(&payload).unwrap());
            EXIT_OK
        }
        Err((err, code)) => {
            let payload = json!({
                "schema_version": SCHEMA_VERSION,
                "status": "degraded",
                "error": err,
                "scope": {},
                "findings": [],
                "changes": [],
                "skipped": [],
                "verification": { "status": "blocked" }
            });
            if want_json {
                println!("{}", serde_json::to_string_pretty(&payload).unwrap());
            } else {
                eprintln!("✖ {}", payload["error"].as_str().unwrap());
            }
            code
        }
    }
}

use crate::arch_graph::{analyze_backend_for_docs, analyze_frontend_for_docs};
use crate::common::{
    collect_files, resolve_target_root, to_posix_rel, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
    EXIT_STALE, SCHEMA_VERSION,
};
use crate::formal_specs::{path_matches_covered_pattern, render_spec_graph_for_docs};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Instant;

const SERVICES: &[&str] = &["CRM", "ERP", "HR", "MasterData", "ServiceDesk", "WorkFlow"];
const FE_APPS: &[&str] = &[
    "bizdoc",
    "crm",
    "erp",
    "helpdesk",
    "hrm",
    "interactive",
    "workflow",
];
const GENERATED_HEADER: &str =
    "<!-- Tự động đồng bộ từ mã nguồn - không chỉnh sửa trực tiếp tệp này -->\n\n";
const AUTO_STATUS_BEGIN: &str = "<!-- BEGIN:AUTO-STATUS -->";
const AUTO_STATUS_END: &str = "<!-- END:AUTO-STATUS -->";
const DEFAULT_MAX_ER_TABLES: usize = 22;

fn print_help() {
    println!(
        "cogain-fast docs-sync - Tự động sinh sơ đồ Mermaid chuẩn hoá, kiểm cú pháp và phát hiện lệch tài liệu

Cách dùng:
  cogain-fast docs-sync [--check | --apply | --post-merge] [options]

Chế độ:
  --check                  Chỉ kiểm tra lệch so với đĩa & xác thực cú pháp Mermaid (exit 5 nếu có tệp tự sinh cần cập nhật)
  --apply                  Tự sinh cập nhật docs/architecture/generated/** và bảng trạng thái trong docs/architecture/INDEX.md
  --post-merge             Chế độ an toàn cho git hook post-merge (lọc theo ORIG_HEAD..HEAD; chỉ tự ghi trên nhánh develop/docs/* sạch)

Tùy chọn:
  --since <rev>            Chỉ kích hoạt các bộ sinh bị chạm từ <rev>..HEAD
  --only <list>            Chỉ chạy một số nhóm: deps,fe-deps,runtime,er,state,drift,index,validate (ngăn cách dấu phẩy)
  --er-cluster <Svc:Name>  Sinh sơ đồ ER tức thời ra stdout cho 1 cụm (vd: ERP:Inventory, HR:Payroll, ServiceDesk:Production)
  --max-tables <N>         Giới hạn số bảng mỗi sơ đồ ER cụm (mặc định: {DEFAULT_MAX_ER_TABLES})
  --fe-full                Ép chạy quét toàn bộ AST Frontend khi có --since
  --drift                  In báo cáo chi tiết các sơ đồ vẽ tay bị chạm tệp lõi (covers)
  --json                   Xuất kết quả JSON
  --root <dir>             Thư mục gốc repo
  -h, --help               Hiển thị hướng dẫn"
    );
}

// ============================================================================
// Git & File Utilities
// ============================================================================

fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn current_branch(root: &Path) -> String {
    run_git(root, &["symbolic-ref", "--short", "HEAD"]).unwrap_or_default()
}

fn docs_arch_is_clean(root: &Path) -> bool {
    match run_git(root, &["status", "--porcelain", "--", "docs/architecture"]) {
        Some(s) => s.trim().is_empty(),
        None => false,
    }
}

fn is_git_operation_in_progress(root: &Path) -> bool {
    // Lưu ý: Git gọi hook `post-merge` sau khi merge thành công nhưng TRƯỚC khi xóa `.git/MERGE_HEAD`,
    // và không bao giờ gọi `post-merge` khi có xung đột. Do đó KHÔNG bỏ qua theo `MERGE_HEAD`.
    for marker in ["rebase-merge", "rebase-apply", "CHERRY_PICK_HEAD"] {
        if let Some(p) = run_git(root, &["rev-parse", "--git-path", marker]) {
            let full = if Path::new(&p).is_absolute() {
                PathBuf::from(p)
            } else {
                root.join(p)
            };
            if full.exists() {
                return true;
            }
        }
    }
    false
}

fn git_changed_files(root: &Path, since_rev: &str) -> Vec<String> {
    let range = format!("{since_rev}..HEAD");
    let Some(out) = run_git(root, &["diff", "--name-only", &range]) else {
        return Vec::new();
    };
    out.lines()
        .map(|l| l.trim().replace('\\', "/"))
        .filter(|l| !l.is_empty())
        .collect()
}

fn write_if_changed(path: &Path, content: &str, apply: bool) -> Result<bool, String> {
    let existing = fs::read_to_string(path).ok();
    if existing.as_deref() == Some(content) {
        return Ok(false);
    }
    if apply {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Không tạo được thư mục {}: {e}", parent.display()))?;
        }
        fs::write(path, content)
            .map_err(|e| format!("Không ghi được tệp {}: {e}", path.display()))?;
    }
    Ok(true)
}

fn sanitize_mermaid_label(raw: &str) -> String {
    raw.replace('"', "'")
        .replace('\r', "")
        .replace('\n', " ")
        .replace('—', "-")
        .trim()
        .to_string()
}

fn mermaid_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        out.insert(0, 'N');
    }
    out
}

fn service_prefix(svc: &str) -> &'static str {
    match svc {
        "CRM" => "CRM",
        "ERP" => "ERP",
        "HR" => "HR",
        "MasterData" => "MD",
        "ServiceDesk" => "SD",
        "WorkFlow" => "WF",
        _ => "EXT",
    }
}

// ============================================================================
// Incremental Target Selection (--since / --post-merge)
// ============================================================================

#[derive(Default, Clone, Debug)]
struct SyncPlan {
    deps: bool,
    fe_deps: bool,
    runtime: bool,
    er_services: BTreeSet<String>,
    state: bool,
    drift: bool,
    index: bool,
    validate: bool,
}

impl SyncPlan {
    fn all() -> Self {
        Self {
            deps: true,
            fe_deps: true,
            runtime: true,
            er_services: SERVICES.iter().map(|s| s.to_string()).collect(),
            state: true,
            drift: true,
            index: true,
            validate: true,
        }
    }

    fn is_empty(&self) -> bool {
        !self.deps
            && !self.fe_deps
            && !self.runtime
            && self.er_services.is_empty()
            && !self.state
            && !self.drift
            && !self.index
            && !self.validate
    }

    fn from_only_list(list: &str) -> Result<Self, String> {
        let mut p = Self::default();
        for raw in list.split(',') {
            match raw.trim().to_ascii_lowercase().as_str() {
                "deps" => p.deps = true,
                "fe-deps" | "fe_deps" => p.fe_deps = true,
                "runtime" => p.runtime = true,
                "er" => {
                    for s in SERVICES {
                        p.er_services.insert((*s).to_string());
                    }
                }
                "state" => p.state = true,
                "drift" => p.drift = true,
                "index" => {
                    p.drift = true;
                    p.index = true;
                }
                "validate" => p.validate = true,
                "" => {}
                other => {
                    return Err(format!(
                        "Nhóm --only không hợp lệ '{other}'. Dùng: deps,fe-deps,runtime,er,state,drift,index,validate"
                    ));
                }
            }
        }
        Ok(p)
    }

    fn from_changed_files(changed: &[String], fe_full: bool, index_covers: &[String]) -> Self {
        let mut p = Self::default();
        for f in changed {
            if f.ends_with(".proto")
                || f.contains("GrpcServices/")
                || f.contains("/Grpc/")
                || f.ends_with("GrpcService.cs")
                || f.ends_with("ServiceExtensions.cs")
                || f.ends_with("Program.cs")
                || f.ends_with("Consumer.cs")
                || f.contains("Kafka")
                || f.ends_with(".csproj")
            {
                p.deps = true;
            }
            if f.ends_with("ocelot.json")
                || f.contains("OcelotApiGw/")
                || f.ends_with("Program.cs")
                || f.ends_with("ServiceExtensions.cs")
                || f.ends_with("ApplicationExtentions.cs")
                || f.starts_with(".gitlab/")
                || f.ends_with("package.json")
                || f.ends_with("required-backend-versions.ts")
            {
                p.runtime = true;
            }
            if f.ends_with("AppDbContextModelSnapshot.cs")
                || f.ends_with("SnapshotKinds.cs")
                || (f.starts_with("backend/src/Services/") && f.contains("/Entities/") && f.ends_with(".cs"))
            {
                if let Some(rest) = f.strip_prefix("backend/src/Services/") {
                    if let Some(svc) = rest.split('/').next() {
                        if SERVICES.contains(&svc) {
                            p.er_services.insert(svc.to_string());
                        }
                    }
                } else {
                    for s in SERVICES {
                        p.er_services.insert((*s).to_string());
                    }
                }
            }
            if f.ends_with(".tla") || f.ends_with(".cfg") {
                p.state = true;
            }
            if f.starts_with("frontend/")
                && (fe_full
                    || f.ends_with("required-backend-versions.ts")
                    || f.starts_with("frontend/shared/")
                    || f.ends_with("package.json"))
            {
                p.fe_deps = true;
            }
            if f.starts_with("docs/architecture/") {
                p.validate = true;
                p.drift = true;
                p.index = true;
            }
            if index_covers.iter().any(|pat| path_matches_covered_pattern(f, pat)) {
                p.drift = true;
                p.index = true;
            }
        }
        if !p.is_empty() {
            p.validate = true;
            p.drift = true;
            p.index = true;
        }
        p
    }
}

// ============================================================================
// 1. Backend Service Dependencies (gRPC / Kafka / .csproj)
// ============================================================================

#[derive(Clone, Debug)]
struct ProtoInfo {
    file: String,
    service_name: String,
    active: bool,
    rpcs: Vec<String>,
    dead_rpcs: Vec<String>,
    host_services: Vec<String>,
}

fn parse_proto_inventory(root: &Path, cs_texts: &[(String, String)]) -> Vec<ProtoInfo> {
    let csproj = fs::read_to_string(
        root.join("backend/src/BuildingBlocks/Contracts/Contracts.csproj"),
    )
    .unwrap_or_default();
    let proto_re =
        Regex::new(r#"Protobuf\s+Include="Protos[/\\]+([^"]+)"[^>]*GrpcServices="([^"]+)""#)
            .unwrap();
    let mut grpc_mode: BTreeMap<String, String> = BTreeMap::new();
    for cap in proto_re.captures_iter(&csproj) {
        grpc_mode.insert(cap[1].to_string(), cap[2].to_string());
    }

    let svc_re = Regex::new(r"(?m)^\s*service\s+([A-Za-z0-9_]+)\s*\{").unwrap();
    let rpc_re = Regex::new(r"(?m)^\s*rpc\s+([A-Za-z0-9_]+)\s*\(").unwrap();

    let proto_dir = root.join("backend/src/BuildingBlocks/Contracts/Protos");
    let proto_files = collect_files(&proto_dir, &[".proto"], false);

    // Dựng tập gọi RPC trên toàn backend/src (loại trừ file định nghĩa server GrpcService)
    let caller_corpus: Vec<&str> = cs_texts
        .iter()
        .filter(|(rel, _)| {
            !rel.ends_with("GrpcService.cs")
                && !rel.contains("/Protos/")
                && !rel.contains("/obj/")
        })
        .map(|(_, text)| text.as_str())
        .collect();

    let mut out = Vec::new();
    for pf in proto_files {
        let fname = pf
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let text = fs::read_to_string(&pf).unwrap_or_default();
        let service_name = svc_re
            .captures(&text)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| "(messages only)".to_string());
        let mode = grpc_mode.get(&fname).map(|s| s.as_str()).unwrap_or("None");
        let active = mode != "None" && service_name != "(messages only)";

        let rpcs: Vec<String> = rpc_re
            .captures_iter(&text)
            .map(|c| c[1].to_string())
            .collect();

        let mut dead_rpcs = Vec::new();
        if active {
            for rpc in &rpcs {
                let sync_pat = format!(".{rpc}(");
                let async_pat = format!(".{rpc}Async(");
                let found = caller_corpus
                    .iter()
                    .any(|body| body.contains(&sync_pat) || body.contains(&async_pat));
                if !found {
                    dead_rpcs.push(rpc.clone());
                }
            }
        }

        let host_services = match fname.as_str() {
            "crm_info.proto" => vec!["CRM".to_string()],
            "erp_info.proto" => vec!["ERP".to_string()],
            "hr_info.proto" => vec!["HR".to_string()],
            "masterdata_info.proto"
            | "scheduled_task.proto"
            | "system_settings.proto"
            | "enum_labels.proto" => vec!["MasterData".to_string()],
            "servicedesk_info.proto" => vec!["ServiceDesk".to_string()],
            "workflow_info.proto" => vec!["WorkFlow".to_string()],
            "setting_reference_catalog.proto" => SERVICES.iter().map(|s| s.to_string()).collect(),
            _ => Vec::new(),
        };

        out.push(ProtoInfo {
            file: fname,
            service_name,
            active,
            rpcs,
            dead_rpcs,
            host_services,
        });
    }
    out.sort_by(|a, b| b.rpcs.len().cmp(&a.rpcs.len()).then_with(|| a.file.cmp(&b.file)));
    out
}

fn scan_grpc_mesh(
    cs_texts: &[(String, String)],
) -> BTreeMap<(String, String), BTreeSet<String>> {
    // Trả về (CallerService, CalleeService) -> tập kênh gRPC sử dụng
    let mut mesh: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let needles: &[(&str, &str, &str)] = &[
        ("MasterDataInfoGrpcClient", "MasterData", "MasterDataInfo"),
        ("HrInfoGrpcClient", "HR", "HrInfo"),
        ("ServiceDeskInfoGrpcClient", "ServiceDesk", "ServiceDeskInfo"),
        ("ErpInfoGrpcClient", "ERP", "ErpInfo"),
        ("CrmInfoGrpcClient", "CRM", "CrmInfo"),
        ("WorkflowInfoGrpcClient", "WorkFlow", "WorkflowInfo"),
        ("WorkFlowInfoGrpcClient", "WorkFlow", "WorkflowInfo"),
        ("AddSystemSettingsClient", "MasterData", "SystemSettings"),
        ("SystemSettingsGrpcClient", "MasterData", "SystemSettings"),
        ("AddEnumLabels", "MasterData", "EnumLabels"),
        ("EnumLabelsGrpcClient", "MasterData", "EnumLabels"),
        ("AddScheduledTasks", "MasterData", "ScheduledTask"),
        ("ScheduledTaskGrpcClient", "MasterData", "ScheduledTask"),
        ("AddGrpcPermissionFallbackLoader", "MasterData", "PermissionFallback"),
    ];
    let setref_re = Regex::new(r#"SettingRef:(CRM|ERP|HR|MasterData|ServiceDesk|WorkFlow)"#).unwrap();

    for (rel, text) in cs_texts {
        let Some(rest) = rel.strip_prefix("backend/src/Services/") else {
            continue;
        };
        let Some(caller) = rest.split('/').next() else {
            continue;
        };
        if !SERVICES.contains(&caller) {
            continue;
        }
        // Bỏ qua file định nghĩa server để tránh tự nhận sai
        if rel.ends_with("GrpcService.cs") {
            continue;
        }
        for (needle, callee, label) in needles {
            if text.contains(needle) {
                mesh.entry((caller.to_string(), (*callee).to_string()))
                    .or_default()
                    .insert((*label).to_string());
            }
        }
        for cap in setref_re.captures_iter(text) {
            let callee = cap[1].to_string();
            if callee != caller {
                mesh.entry((caller.to_string(), callee))
                    .or_default()
                    .insert("SettingReferenceCatalog".to_string());
            }
        }
        // Xử lý vòng lặp đăng ký động $"SettingRef:{serviceName}" trong MasterData.Services
        if caller == "MasterData"
            && text.contains("SettingReferenceCatalogGrpcClient")
            && text.contains("SettingRef:{")
        {
            for svc in ["CRM", "ERP", "HR", "ServiceDesk", "WorkFlow"] {
                if text.contains(&format!("\"{svc}\"")) {
                    mesh.entry(("MasterData".to_string(), svc.to_string()))
                        .or_default()
                        .insert("SettingReferenceCatalog".to_string());
                }
            }
        }
    }
    mesh
}

#[derive(Clone, Debug, Default)]
struct KafkaFlowSummary {
    producers: BTreeMap<String, BTreeSet<String>>, // topic/msg -> services
    consumers: BTreeMap<String, BTreeSet<String>>, // topic/msg -> services
    raw_producers: BTreeMap<String, BTreeSet<String>>,
    erp_unused_masstransit_ref: bool,
}

fn canonical_kafka_message(raw: &str) -> String {
    let stripped = raw.trim_end_matches("Sync");
    match stripped {
        "PermissionChanged" | "PermissionChangedEvent" | "PermissionChangedMessage" => {
            "PermissionChangedEvent".to_string()
        }
        "ProjectOrder" | "ProjectOrderMessage" => {
            "ProjectOrder{Created,Updated,Deleted}Event".to_string()
        }
        other if other.ends_with("Message") || other.ends_with("Event") => other.to_string(),
        other => format!("{other}Message"),
    }
}

fn scan_kafka_topology(root: &Path, cs_texts: &[(String, String)]) -> KafkaFlowSummary {
    let mut sum = KafkaFlowSummary::default();
    let mt_prod_re = Regex::new(r"AddProducer<([A-Za-z0-9_]+)>\s*\(\s*([^,)]+)").unwrap();
    let mt_cons_re = Regex::new(r"TopicEndpoint<([A-Za-z0-9_]+)>\s*\(\s*([^,]+)").unwrap();
    let mt_helper_re = Regex::new(r"Add([A-Za-z0-9_]+)SyncProducer\s*\(").unwrap();
    let mt_cons_helper_re = Regex::new(r"Configure([A-Za-z0-9_]+)ConsumerEndpoint\s*[<(]").unwrap();
    let raw_pub_re = Regex::new(r"PublishAsync\s*\(\s*([^,]+),\s*").unwrap();

    for (rel, text) in cs_texts {
        let Some(rest) = rel.strip_prefix("backend/src/Services/") else {
            continue;
        };
        let Some(svc) = rest.split('/').next() else {
            continue;
        };
        if !SERVICES.contains(&svc) {
            continue;
        }
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with("//") {
                continue;
            }
            for cap in mt_prod_re.captures_iter(t) {
                let msg = canonical_kafka_message(&cap[1]);
                sum.producers.entry(msg).or_default().insert(svc.to_string());
            }
            for cap in mt_helper_re.captures_iter(t) {
                let msg = canonical_kafka_message(&cap[1]);
                sum.producers.entry(msg).or_default().insert(svc.to_string());
            }
            for cap in mt_cons_re.captures_iter(t) {
                let msg = canonical_kafka_message(&cap[1]);
                sum.consumers.entry(msg).or_default().insert(svc.to_string());
            }
            for cap in mt_cons_helper_re.captures_iter(t) {
                let msg = canonical_kafka_message(&cap[1]);
                sum.consumers.entry(msg).or_default().insert(svc.to_string());
            }
        }
        if text.contains("ProjectOrderCreatedEvent") && rel.contains("ProjectOrderConsumer.cs") {
            sum.consumers
                .entry("ProjectOrder{Created,Updated,Deleted}Event".to_string())
                .or_default()
                .insert(svc.to_string());
        }
        if text.contains("PermissionChangedEvent") && rel.contains("PermissionChangedConsumer.cs") {
            sum.consumers
                .entry("PermissionChangedEvent".to_string())
                .or_default()
                .insert(svc.to_string());
        }
        if text.contains("ProjectOrderCreatedEvent")
            && !rel.contains("Consumer")
            && text.contains("PublishAsync")
        {
            sum.raw_producers
                .entry("ProjectOrder{Created,Updated,Deleted}Event".to_string())
                .or_default()
                .insert(svc.to_string());
        }
        if rel.contains("OutboxWorker.cs")
            && raw_pub_re.is_match(text)
            && text.contains("PermissionChanged")
        {
            sum.raw_producers
                .entry("PermissionChangedEvent".to_string())
                .or_default()
                .insert(svc.to_string());
        }
    }

    let erp_svc_csproj =
        fs::read_to_string(root.join("backend/src/Services/ERP/ERP.Services/ERP.Services.csproj"))
            .unwrap_or_default();
    let erp_api_has_mt = cs_texts.iter().any(|(rel, text)| {
        rel.starts_with("backend/src/Services/ERP/ERP.API/") && text.contains("AddMassTransit")
    });
    sum.erp_unused_masstransit_ref = erp_svc_csproj.contains("MassTransit.Kafka") && !erp_api_has_mt;
    sum
}

fn scan_csproj_layer_anomalies(root: &Path) -> Vec<(String, String)> {
    let mut anomalies = Vec::new();
    let proj_ref_re = Regex::new(r#"ProjectReference\s+Include="([^"]+)""#).unwrap();
    for svc in SERVICES {
        let data_proj = format!("backend/src/Services/{svc}/{svc}.Data/{svc}.Data.csproj");
        if let Ok(txt) = fs::read_to_string(root.join(&data_proj)) {
            if txt.contains("Infrastructure.csproj") {
                anomalies.push((data_proj, "Data tham chiếu ngược lên BuildingBlocks/Infrastructure".to_string()));
            }
        }
        let api_proj = format!("backend/src/Services/{svc}/{svc}.API/{svc}.API.csproj");
        if let Ok(txt) = fs::read_to_string(root.join(&api_proj)) {
            let mut skipped = Vec::new();
            for cap in proj_ref_re.captures_iter(&txt) {
                let inc = &cap[1];
                if inc.ends_with(".Data.csproj") {
                    skipped.push("Data");
                } else if inc.ends_with(".Repositories.csproj") {
                    skipped.push("Repositories");
                }
            }
            if !skipped.is_empty() {
                skipped.sort();
                skipped.dedup();
                anomalies.push((
                    api_proj,
                    format!("API tham chiếu trực tiếp tầng sâu ({})", skipped.join(", ")),
                ));
            }
        }
    }
    anomalies
}

fn generate_service_dependencies_md(root: &Path) -> String {
    let be_src = root.join("backend/src");
    let cs_files = collect_files(&be_src, &[".cs"], false);
    let cs_texts: Vec<(String, String)> = cs_files
        .par_iter()
        .filter_map(|p| {
            let rel = to_posix_rel(root, p);
            if rel.contains("/Migrations/") || rel.contains("/obj/") || rel.contains("/bin/") {
                return None;
            }
            let text = fs::read_to_string(p).ok()?;
            Some((rel, text))
        })
        .collect();

    let protos = parse_proto_inventory(root, &cs_texts);
    let grpc_mesh = scan_grpc_mesh(&cs_texts);
    let kafka = scan_kafka_topology(root, &cs_texts);
    let be_snap = analyze_backend_for_docs(root);
    let csproj_anomalies = scan_csproj_layer_anomalies(root);

    let total_active_rpcs: usize = protos.iter().filter(|p| p.active).map(|p| p.rpcs.len()).sum();
    let total_dead_rpcs: usize = protos.iter().filter(|p| p.active).map(|p| p.dead_rpcs.len()).sum();

    // Tính số cặp 2 chiều giữa 6 dịch vụ
    let mut bidir_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (a, b) in grpc_mesh.keys() {
        if a < b && grpc_mesh.contains_key(&(b.clone(), a.clone())) {
            bidir_pairs.insert((a.clone(), b.clone()));
        }
    }

    let mut md = String::from(GENERATED_HEADER);
    md.push_str("# Phụ Thuộc Liên Dịch Vụ Backend (gRPC, Kafka & Shared)\n\n");
    md.push_str(&format!(
        "- Tổng hợp từ `backend/src/`: **6 microservices**, **{} RPC hoạt động** (**{} RPC chưa có nơi gọi**), **{} cặp gọi gRPC hai chiều**.\n",
        total_active_rpcs,
        total_dead_rpcs,
        bidir_pairs.len()
    ));
    md.push_str(&format!(
        "- `BuildingBlocks/Shared/{{Dto,Enums}}` ({} tệp): **{} tệp chỉ 1 dịch vụ dùng** ({} dòng) | **{} tệp chưa có dịch vụ dùng**.\n\n",
        be_snap.shared_dto_enum_total_files,
        be_snap.shared_single_service_count,
        be_snap.shared_single_service_lines,
        be_snap.shared_unused_count
    ));

    md.push_str("## 1. Đồ thị mạng lưới gRPC giữa 6 Microservices\n\n");
    md.push_str("```mermaid\nflowchart LR\n");
    for svc in SERVICES {
        let (files, lines) = be_snap.service_files.get(*svc).copied().unwrap_or((0, 0));
        md.push_str(&format!(
            "  {svc}[\"{svc} ({files} tệp / {lines} dòng)\"]\n"
        ));
    }
    // Gom cạnh 2 chiều vs 1 chiều
    let mut emitted_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for ((caller, callee), channels) in &grpc_mesh {
        if caller == callee {
            let lbl = sanitize_mermaid_label(&channels.iter().cloned().collect::<Vec<_>>().join(", "));
            md.push_str(&format!("  {caller} -. \"{lbl} (tự gọi)\" .-> {callee}\n"));
            continue;
        }
        let ordered = if caller < callee {
            (caller.clone(), callee.clone())
        } else {
            (callee.clone(), caller.clone())
        };
        if bidir_pairs.contains(&ordered) {
            if emitted_pairs.insert(ordered.clone()) {
                let fwd = grpc_mesh.get(&(ordered.0.clone(), ordered.1.clone())).map(|s| s.len()).unwrap_or(0);
                let rev = grpc_mesh.get(&(ordered.1.clone(), ordered.0.clone())).map(|s| s.len()).unwrap_or(0);
                md.push_str(&format!(
                    "  {} <-->|\"2 chiều ({} / {} kênh)\"| {}\n",
                    ordered.0, fwd, rev, ordered.1
                ));
            }
        } else {
            let lbl = sanitize_mermaid_label(&channels.iter().cloned().collect::<Vec<_>>().join(", "));
            md.push_str(&format!("  {caller} -->|\"{lbl}\"| {callee}\n"));
        }
    }
    md.push_str("```\n\n");

    md.push_str("## 2. Thống kê các tệp `.proto`\n\n");
    md.push_str("| Tệp `.proto` | Service | Trạng thái | Host | Số RPC | RPC chưa có nơi gọi |\n");
    md.push_str("| --- | --- | --- | --- | ---: | ---: |\n");
    for p in &protos {
        let st = if p.active { "Hoạt động" } else { "Không sinh server" };
        let hosts = if p.host_services.is_empty() {
            "-".to_string()
        } else {
            p.host_services.join(", ")
        };
        md.push_str(&format!(
            "| `{}` | `{}` | {} | {} | {} | {} |\n",
            p.file,
            p.service_name,
            st,
            hosts,
            p.rpcs.len(),
            p.dead_rpcs.len()
        ));
    }
    md.push('\n');

    md.push_str("## 3. Đồ thị sự kiện bất đồng bộ Kafka (MassTransit & Confluent thuần)\n\n");
    md.push_str("```mermaid\nflowchart LR\n");
    for svc in SERVICES {
        md.push_str(&format!("  {svc}[\"{svc}\"]\n"));
    }
    let mut all_msgs: BTreeSet<String> = BTreeSet::new();
    all_msgs.extend(kafka.producers.keys().cloned());
    all_msgs.extend(kafka.consumers.keys().cloned());
    all_msgs.extend(kafka.raw_producers.keys().cloned());

    for msg in &all_msgs {
        let mid = format!("K_{}", mermaid_id(msg));
        let lbl = sanitize_mermaid_label(msg);
        let has_prod = kafka.producers.contains_key(msg) || kafka.raw_producers.contains_key(msg);
        let has_cons = kafka.consumers.contains_key(msg);
        let suffix = match (has_prod, has_cons) {
            (true, true) => "",
            (true, false) => " [chưa có consumer]",
            (false, true) => " [chưa có producer]",
            (false, false) => "",
        };
        md.push_str(&format!("  {mid}([\"{lbl}{suffix}\"])\n"));
        if let Some(svcs) = kafka.producers.get(msg) {
            for s in svcs {
                md.push_str(&format!("  {s} -->|\"MassTransit\"| {mid}\n"));
            }
        }
        if let Some(svcs) = kafka.raw_producers.get(msg) {
            for s in svcs {
                md.push_str(&format!("  {s} -->|\"KafkaEventBus\"| {mid}\n"));
            }
        }
        if let Some(svcs) = kafka.consumers.get(msg) {
            for s in svcs {
                md.push_str(&format!("  {mid} -->|\"Consume\"| {s}\n"));
            }
        }
    }
    md.push_str("```\n\n");

    if kafka.erp_unused_masstransit_ref {
        md.push_str("> Lưu ý: `ERP.Services.csproj` còn tham chiếu gói `MassTransit.Kafka`, nhưng `ERP.API` hiện không đăng ký producer hoặc consumer Kafka nào lúc chạy.\n\n");
    }

    md.push_str("## 4. Bất thường phân tầng `.csproj` & Sở hữu `BuildingBlocks/Shared`\n\n");
    if !csproj_anomalies.is_empty() {
        md.push_str("| Tệp dự án | Ghi nhận phân tầng |\n| --- | --- |\n");
        for (p, note) in &csproj_anomalies {
            md.push_str(&format!("| `{p}` | {note} |\n"));
        }
        md.push('\n');
    }
    if !be_snap.shared_single_service_by_owner.is_empty() {
        md.push_str("| Dịch vụ sở hữu duy nhất | Số tệp trong `BuildingBlocks/Shared/{Dto,Enums}` |\n| --- | ---: |\n");
        for (svc, cnt) in &be_snap.shared_single_service_by_owner {
            md.push_str(&format!("| `{svc}` | {cnt} |\n"));
        }
        md.push('\n');
    }

    md
}

// ============================================================================
// 2. Frontend Dependencies & FE <-> BE Version Parity
// ============================================================================

fn parse_required_backend_versions(root: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    let entry_re = Regex::new(r"(?m)^\s*(CRM|ERP|HR|MasterData|ServiceDesk|WorkFlow)\s*:\s*['\x22]([^'\x22]+)['\x22]").unwrap();
    let mut out = BTreeMap::new();
    for app in FE_APPS {
        let p = root.join(format!("frontend/{app}/src/lib/required-backend-versions.ts"));
        let mut map = BTreeMap::new();
        if let Ok(txt) = fs::read_to_string(&p) {
            for cap in entry_re.captures_iter(&txt) {
                map.insert(cap[1].to_string(), cap[2].to_string());
            }
        }
        out.insert((*app).to_string(), map);
    }
    out
}

fn parse_ocelot_port(route: &Value) -> u16 {
    let Some(val) = route.pointer("/DownstreamHostAndPorts/0/Port") else {
        return 0;
    };
    if let Some(n) = val.as_u64() {
        return n as u16;
    }
    if let Some(s) = val.as_str() {
        return s.trim().parse::<u16>().unwrap_or(0);
    }
    0
}

fn scan_fe_app_be_calls(root: &Path) -> BTreeMap<String, BTreeMap<String, usize>> {
    // Quét đường dẫn API trong mã nguồn dịch vụ/hook của từng ứng dụng FE theo tiền tố Ocelot thực tế
    let endpoint_re = Regex::new(
        r#"['"`](?:/v1)?/(crm|erp|hr|master-data|servicedesk|workflow)/[a-z0-9][a-z0-9/_-]*"#,
    )
    .unwrap();
    let mut result: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for app in FE_APPS {
        let dir = root.join(format!("frontend/{app}/src"));
        let files = collect_files(&dir, &[".ts", ".tsx"], true);
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for f in files {
            let Ok(txt) = fs::read_to_string(&f) else {
                continue;
            };
            for line in txt.lines() {
                let t = line.trim();
                if t.starts_with("import ") || t.starts_with("export ") || t.starts_with("//") {
                    continue;
                }
                for cap in endpoint_re.captures_iter(t) {
                    let svc = match &cap[1] {
                        "crm" => "CRM",
                        "erp" => "ERP",
                        "hr" => "HR",
                        "master-data" => "MasterData",
                        "servicedesk" => "ServiceDesk",
                        "workflow" => "WorkFlow",
                        _ => continue,
                    };
                    *counts.entry(svc.to_string()).or_insert(0) += 1;
                }
            }
        }
        result.insert((*app).to_string(), counts);
    }
    result
}

fn generate_frontend_dependencies_md(root: &Path) -> String {
    let fe = analyze_frontend_for_docs(root);
    let req_versions = parse_required_backend_versions(root);
    let actual_calls = scan_fe_app_be_calls(root);

    let mut md = String::from(GENERATED_HEADER);
    md.push_str("# Phụ Thuộc Frontend & Ma Trận Tương Thích Phiên Bản FE - BE\n\n");
    md.push_str(&format!(
        "- Tổng số tệp TypeScript/TSX đã quét: **{} tệp** | Tổng cạnh import AST: **{} cạnh** (runtime: `{}`, type-only: `{}`).\n",
        fe.total_files, fe.total_edges, fe.runtime_edges, fe.type_only_edges
    ));
    md.push_str(&format!(
        "- `frontend/shared/` ({} tệp ứng viên): **{} tệp chỉ 1 ứng dụng dùng** ({} dòng) | **{} tệp mồ côi** (0 ứng dụng dùng).\n",
        fe.shared_total_files,
        fe.shared_single_app_count,
        fe.shared_single_app_lines,
        fe.shared_orphan_count
    ));
    md.push_str(&format!(
        "- Import chéo thư mục nội bộ của route khác: **{} cạnh** từ **{} tệp** | Vi phạm ranh giới `@shared`: **{} cạnh**.\n",
        fe.cross_route_edges,
        fe.cross_route_importer_files,
        fe.boundary_violations.len()
    ));
    md.push_str(&format!(
        "- Vòng lặp phụ thuộc (Circular SCC): **{} vòng tổng** ({} tệp) | **{} vòng runtime thực sự** ({} tệp, sau khi tách `import type`).\n\n",
        fe.circular_scc_count,
        fe.circular_files_count,
        fe.runtime_circular_scc_count,
        fe.runtime_circular_files_count
    ));

    md.push_str("## 1. Đồ thị 7 Ứng dụng Frontend -> `@shared` -> Ocelot Gateway -> 6 Dịch vụ Backend\n\n");
    md.push_str("```mermaid\nflowchart LR\n");
    md.push_str("  subgraph FE[\"7 Ứng dụng Frontend (React 19 + Vite)\"]\n");
    for app in FE_APPS {
        let single = fe.shared_single_app_by_app.get(*app).copied().unwrap_or(0);
        md.push_str(&format!(
            "    FE_{app}[\"frontend/{app} (shared riêng: {single})\"]\n"
        ));
    }
    md.push_str("  end\n");
    md.push_str(&format!(
        "  SHARED[\"frontend/shared ({} tệp ứng viên)\"]\n",
        fe.shared_total_files
    ));
    md.push_str("  GW[\"Ocelot API Gateway (:5000)\"]\n");
    md.push_str("  subgraph BE[\"6 Microservices Backend (.NET 8)\"]\n");
    for svc in SERVICES {
        md.push_str(&format!("    BE_{svc}[\"{svc}\"]\n"));
    }
    md.push_str("  end\n");
    for app in FE_APPS {
        md.push_str(&format!("  FE_{app} --> SHARED\n"));
        md.push_str(&format!("  FE_{app} --> GW\n"));
    }
    for svc in SERVICES {
        md.push_str(&format!("  GW --> BE_{svc}\n"));
    }
    md.push_str("```\n\n");

    md.push_str("## 2. Đối soát `REQUIRED_BACKEND_VERSIONS` so với lời gọi API thực tế\n\n");
    md.push_str("| Ứng dụng FE | Khai báo trong `REQUIRED_BACKEND_VERSIONS` | Gọi trực tiếp từ mã nguồn app | Dịch vụ BE đang khai thiếu |\n");
    md.push_str("| --- | --- | --- | --- |\n");
    for app in FE_APPS {
        let declared = req_versions.get(*app).cloned().unwrap_or_default();
        let called = actual_calls.get(*app).cloned().unwrap_or_default();
        let declared_str = if declared.is_empty() {
            "-".to_string()
        } else {
            declared
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let called_str = if called.is_empty() {
            "-".to_string()
        } else {
            called
                .iter()
                .map(|(k, c)| format!("{k} ({c})"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let missing: Vec<String> = called
            .keys()
            .filter(|svc| !declared.contains_key(*svc))
            .cloned()
            .collect();
        let missing_str = if missing.is_empty() {
            "Đủ".to_string()
        } else {
            format!("**{}**", missing.join(", "))
        };
        md.push_str(&format!(
            "| `{app}` | {declared_str} | {called_str} | {missing_str} |\n"
        ));
    }
    md.push('\n');

    md.push_str("## 3. Top vòng lặp phụ thuộc Runtime (đã loại bỏ `import type`)\n\n");
    if fe.top_runtime_circular_sccs.is_empty() {
        md.push_str("- Không phát hiện vòng lặp runtime.\n\n");
    } else {
        md.push_str("| # | Số tệp | Tệp tiêu biểu trong vòng lặp |\n| ---: | ---: | --- |\n");
        for (idx, scc) in fe.top_runtime_circular_sccs.iter().take(10).enumerate() {
            let preview: Vec<String> = scc
                .files
                .iter()
                .take(4)
                .map(|f| format!("`{f}`"))
                .collect();
            let extra = if scc.size > 4 {
                format!(" (+{} tệp)", scc.size - 4)
            } else {
                String::new()
            };
            md.push_str(&format!(
                "| {} | {} | {}{} |\n",
                idx + 1,
                scc.size,
                preview.join(", "),
                extra
            ));
        }
        md.push('\n');
    }

    if !fe.boundary_violations.is_empty() {
        md.push_str("## 4. Vi phạm ranh giới `@shared`\n\n");
        md.push_str("| Quy tắc | Tệp nguồn | Tệp đích |\n| --- | --- | --- |\n");
        for b in &fe.boundary_violations {
            md.push_str(&format!("| `{}` | `{}` | `{}` |\n", b.rule, b.from, b.to));
        }
        md.push('\n');
    }

    md
}

// ============================================================================
// 3. Runtime Topology Extractor (Ocelot / SignalR / ScheduledJobs / CI)
// ============================================================================

#[derive(Default)]
struct ServiceRuntimeFacts {
    http_port: u16,
    grpc_port: u16,
    ocelot_routes: usize,
    live_hubs: Vec<(String, bool)>,   // (route, has_require_auth)
    ocelot_hubs: Vec<String>,
    active_jobs: Vec<String>,
    commented_jobs: Vec<String>,
    hosted_services: Vec<String>,
    permission_filter_enabled: bool,
}

fn generate_runtime_topology_md(root: &Path) -> String {
    let ports: &[(&str, u16, u16)] = &[
        ("HR", 5001, 5011),
        ("WorkFlow", 5002, 5012),
        ("MasterData", 5003, 5013),
        ("ServiceDesk", 5004, 5014),
        ("ERP", 5006, 5016),
        ("CRM", 5007, 5017),
    ];
    let mut facts: BTreeMap<String, ServiceRuntimeFacts> = BTreeMap::new();
    for (svc, hp, gp) in ports {
        facts.insert(
            (*svc).to_string(),
            ServiceRuntimeFacts {
                http_port: *hp,
                grpc_port: *gp,
                ..Default::default()
            },
        );
    }

    // 1. Ocelot routes & WS hubs
    let mut total_ocelot_routes = 0usize;
    let mut ocelot_auth_routes = 0usize;
    let ocelot_path = root.join("backend/src/ApiGateways/OcelotApiGw/ocelot.json");
    if let Ok(raw) = fs::read_to_string(&ocelot_path) {
        if let Ok(v) = serde_json::from_str::<Value>(&raw) {
            if let Some(routes) = v.get("Routes").and_then(|r| r.as_array()) {
                total_ocelot_routes = routes.len();
                for r in routes {
                    if r.get("AuthenticationOptions")
                        .and_then(|a| a.get("AuthenticationProviderKey"))
                        .and_then(|s| s.as_str())
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                    {
                        ocelot_auth_routes += 1;
                    }
                    let port = parse_ocelot_port(r);
                    let scheme = r
                        .get("DownstreamScheme")
                        .and_then(|x| x.as_str())
                        .unwrap_or("http");
                    let up = r
                        .get("UpstreamPathTemplate")
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    if let Some((_, f)) = facts.iter_mut().find(|(_, f)| f.http_port == port) {
                        f.ocelot_routes += 1;
                        if scheme == "ws" && !up.contains('{') {
                            let clean = up.trim_end_matches('/').to_string();
                            if !f.ocelot_hubs.contains(&clean) {
                                f.ocelot_hubs.push(clean);
                            }
                        }
                    }
                }
            }
        }
    }

    let gw_app_ext = fs::read_to_string(
        root.join("backend/src/ApiGateways/OcelotApiGw/Extensions/ApplicationExtentions.cs"),
    )
    .unwrap_or_default();
    let gw_has_use_auth = gw_app_ext
        .lines()
        .any(|l| !l.trim_start().starts_with("//") && l.contains("UseAuthentication("));

    // 2. Scan 6 Service APIs
    let hub_re = Regex::new(r#"MapHub<([A-Za-z0-9_.]+)>\s*\(\s*"([^"]+)"\s*\)([^;]*);"#).unwrap();
    let job_re = Regex::new(r"AddScheduledJob<([A-Za-z0-9_.]+)>\s*\(").unwrap();
    let hosted_re = Regex::new(r"AddHostedService<([A-Za-z0-9_.<>]+)>\s*\(").unwrap();

    let mut live_hub_auth_classes: BTreeSet<(String, String)> = BTreeSet::new();
    for svc in SERVICES {
        let api_dir = root.join(format!("backend/src/Services/{svc}/{svc}.API"));
        for f in collect_files(&api_dir, &[".cs"], false) {
            if let Ok(txt) = fs::read_to_string(&f) {
                let mut prev_has_auth = false;
                for line in txt.lines() {
                    let t = line.trim();
                    if t.starts_with("[Authorize") {
                        prev_has_auth = true;
                    } else if prev_has_auth && t.contains("class ") && t.contains("Hub") {
                        if let Some(after) = t.split("class ").nth(1) {
                            let cname = after
                                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                                .next()
                                .unwrap_or("");
                            if !cname.is_empty() {
                                live_hub_auth_classes.insert(((*svc).to_string(), cname.to_string()));
                            }
                        }
                        prev_has_auth = false;
                    } else if !t.is_empty() && !t.starts_with('[') && !t.starts_with("//") {
                        prev_has_auth = false;
                    }
                }
            }
        }
    }

    for svc in SERVICES {
        let api_dir = root.join(format!("backend/src/Services/{svc}/{svc}.API"));
        let files = collect_files(&api_dir, &[".cs"], false);
        let entry = facts.get_mut(*svc).unwrap();
        let mut active_jobs = BTreeSet::new();
        let mut commented_jobs = BTreeSet::new();
        let mut hosted = BTreeSet::new();

        // Kiểm tra hàm ConfigureBackgroundWorkers có bị comment lời gọi không
        let mut bg_workers_disabled = false;
        for f in &files {
            if let Ok(txt) = fs::read_to_string(f) {
                for line in txt.lines() {
                    let t = line.trim();
                    if t.starts_with("//") && t.contains("ConfigureBackgroundWorkers(") {
                        bg_workers_disabled = true;
                    }
                }
            }
        }

        for f in &files {
            let Ok(txt) = fs::read_to_string(f) else {
                continue;
            };
            let mut in_bg_method = false;
            let mut bg_brace_depth: i32 = 0;
            for line in txt.lines() {
                let t = line.trim();
                if t.contains("ConfigureBackgroundWorkers(") && t.contains("IServiceCollection") {
                    in_bg_method = true;
                    bg_brace_depth = 0;
                }
                if in_bg_method {
                    bg_brace_depth += t.matches('{').count() as i32;
                    bg_brace_depth -= t.matches('}').count() as i32;
                    if bg_brace_depth <= 0 && t.contains('}') {
                        in_bg_method = false;
                    }
                }
                let is_comment = t.starts_with("//");
                if !is_comment && t.contains("EntityPermissionActionFilter") {
                    entry.permission_filter_enabled = true;
                }
                if !is_comment {
                    if let Some(cap) = hub_re.captures(t) {
                        let hub_cls = short_clr(&cap[1]);
                        let route = cap[2].to_string();
                        let req_auth = cap[3].contains("RequireAuthorization")
                            || live_hub_auth_classes.contains(&((*svc).to_string(), hub_cls));
                        entry.live_hubs.push((route, req_auth));
                    }
                    if let Some(cap) = hosted_re.captures(t) {
                        hosted.insert(short_clr(&cap[1]));
                    }
                }
                if let Some(cap) = job_re.captures(t) {
                    let jname = short_clr(&cap[1]);
                    if is_comment || (in_bg_method && bg_workers_disabled) {
                        commented_jobs.insert(jname);
                    } else {
                        active_jobs.insert(jname);
                    }
                }
            }
        }
        // Xóa khỏi commented nếu cũng có trong active
        for j in &active_jobs {
            commented_jobs.remove(j);
        }
        entry.live_hubs.sort();
        entry.live_hubs.dedup();
        entry.ocelot_hubs.sort();
        entry.active_jobs = active_jobs.into_iter().collect();
        entry.commented_jobs = commented_jobs.into_iter().collect();
        entry.hosted_services = hosted.into_iter().collect();
    }

    // 3. Sentry & CI facts
    let be_sentry = fs::read_to_string(
        root.join("backend/src/BuildingBlocks/Common.Logging/Common.Logging.csproj"),
    )
    .map(|s| s.contains("Sentry.Serilog"))
    .unwrap_or(false);
    let fe_sentry = fs::read_to_string(root.join("frontend/shared/package.json"))
        .map(|s| s.contains("@sentry/react"))
        .unwrap_or(false);
    let ci_publish = fs::read_to_string(root.join(".gitlab/ci/publish.yml")).unwrap_or_default();
    let ci_has_skopeo = ci_publish.contains("skopeo copy");
    let ci_has_check_version = ci_publish.contains("check-version:");
    let ci_migrate = fs::read_to_string(root.join(".gitlab/ci/migrate.yml")).unwrap_or_default();
    let ci_has_efbundle = ci_migrate.contains("efbundle");
    let ci_has_tests = ["build-backend.yml", "build-frontend.yml", "publish.yml", "migrate.yml"]
        .iter()
        .any(|f| {
            fs::read_to_string(root.join(".gitlab/ci").join(f))
                .map(|s| s.contains("dotnet test") || s.contains("vitest"))
                .unwrap_or(false)
        });

    let total_active_jobs: usize = facts.values().map(|f| f.active_jobs.len()).sum();
    let total_commented_jobs: usize = facts.values().map(|f| f.commented_jobs.len()).sum();

    let mut md = String::from(GENERATED_HEADER);
    md.push_str("# Thành Phần Runtime & Hạ Tầng Thực Tế (Trích Xuất Tự Động)\n\n");
    md.push_str(&format!(
        "- **OcelotApiGw**: **{} routes** | `UseAuthentication()` trong pipeline Gateway: `{}` | Routes khai `AuthenticationOptions`: `{}`.\n",
        total_ocelot_routes,
        if gw_has_use_auth { "Có" } else { "Không (xác thực JWT chạy ở từng dịch vụ phía sau)" },
        ocelot_auth_routes
    ));
    md.push_str(&format!(
        "- **Scheduled Tasks**: **{} tác vụ định kỳ đang bật** (+ {} tác vụ đã khai báo nhưng đang tắt/chưa nối).\n",
        total_active_jobs, total_commented_jobs
    ));
    md.push_str(&format!(
        "- **Error Tracking (GlitchTip / Sentry)**: Backend `Sentry.Serilog`: `{}` | Frontend `@sentry/react`: `{}`.\n",
        if be_sentry { "Đang tích hợp" } else { "Không" },
        if fe_sentry { "Đang tích hợp" } else { "Không" }
    ));
    md.push_str(&format!(
        "- **GitLab CI**: `efbundle` migration: `{}` | `skopeo` nâng hạng ảnh không build lại: `{}` | Job `check-version`: `{}` | Job chạy unit/integration test: `{}`.\n\n",
        if ci_has_efbundle { "Có" } else { "Không" },
        if ci_has_skopeo { "Có" } else { "Không" },
        if ci_has_check_version { "Có" } else { "Không có" },
        if ci_has_tests { "Có" } else { "Chưa có (chỉ build + migrate + publish)" }
    ));

    md.push_str("## 1. Sơ đồ Biên, Cổng API & SignalR Hubs (tự trích từ mã sống)\n\n");
    md.push_str("```mermaid\nflowchart TB\n");
    md.push_str("  FE[\"7 Frontend SPAs (Nginx + /config.json runtime)\"]\n");
    md.push_str(&format!(
        "  GW[\"OcelotApiGw :5000 ({total_ocelot_routes} routes, RateLimit, X-Versions-Hash)\"]\n"
    ));
    md.push_str("  FE -->|\"HTTPS + WebSocket\"| GW\n");
    md.push_str("  subgraph SERVICES[\"6 Microservices Backend\"]\n");
    for (svc, f) in &facts {
        let perm = if f.permission_filter_enabled {
            "PermFilter:ON"
        } else {
            "PermFilter:OFF"
        };
        md.push_str(&format!(
            "    S_{svc}[\"{svc} :{}/:{} ({} routes, {}, {} jobs)\"]\n",
            f.http_port,
            f.grpc_port,
            f.ocelot_routes,
            perm,
            f.active_jobs.len()
        ));
    }
    md.push_str("  end\n");
    for svc in facts.keys() {
        md.push_str(&format!("  GW --> S_{svc}\n"));
    }
    md.push_str("  subgraph HUBS[\"SignalR Hubs đang hoạt động\"]\n");
    for (svc, f) in &facts {
        for (route, req_auth) in &f.live_hubs {
            let hid = format!("H_{}_{}", svc, mermaid_id(route));
            let auth_tag = if *req_auth { "Auth" } else { "Open" };
            let lbl = sanitize_mermaid_label(&format!("{route} [{auth_tag}]"));
            md.push_str(&format!("    {hid}([\"{lbl}\"])\n"));
            md.push_str(&format!("    S_{svc} -.-> {hid}\n"));
        }
    }
    md.push_str("  end\n");
    md.push_str("```\n\n");

    md.push_str("## 2. Bảng kiểm kê Runtime chi tiết 6 Microservices\n\n");
    md.push_str("| Dịch vụ | Port HTTP / gRPC | Routes Ocelot | `EntityPermissionActionFilter` | SignalR Hubs (Live) | SignalR trên Ocelot | Scheduled Jobs đang bật |\n");
    md.push_str("| --- | --- | ---: | --- | --- | --- | --- |\n");
    for (svc, f) in &facts {
        let live_h = if f.live_hubs.is_empty() {
            "-".to_string()
        } else {
            f.live_hubs
                .iter()
                .map(|(r, a)| {
                    if *a {
                        format!("`{r}` (Auth)")
                    } else {
                        format!("`{r}` (Open)")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let o_h = if f.ocelot_hubs.is_empty() {
            "-".to_string()
        } else {
            f.ocelot_hubs
                .iter()
                .map(|r| format!("`{r}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let jobs = if f.active_jobs.is_empty() {
            "0".to_string()
        } else {
            format!(
                "{} ({})",
                f.active_jobs.len(),
                f.active_jobs
                    .iter()
                    .map(|j| format!("`{j}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let pf = if f.permission_filter_enabled {
            "Bật"
        } else {
            "**Đang tắt**"
        };
        md.push_str(&format!(
            "| `{svc}` | `{}` / `{}` | {} | {} | {} | {} | {} |\n",
            f.http_port, f.grpc_port, f.ocelot_routes, pf, live_h, o_h, jobs
        ));
    }
    md.push('\n');

    // Cảnh báo ghost Ocelot WS routes
    let mut ghost_hubs = Vec::new();
    for (svc, f) in &facts {
        let live_set: BTreeSet<&str> = f.live_hubs.iter().map(|(r, _)| r.as_str()).collect();
        for oh in &f.ocelot_hubs {
            if !live_set.contains(oh.as_str()) {
                ghost_hubs.push((svc.clone(), oh.clone()));
            }
        }
    }
    if !ghost_hubs.is_empty() {
        md.push_str("## 3. Cảnh báo sai lệch Route WebSocket (Ocelot vs Mã sống)\n\n");
        for (svc, route) in ghost_hubs {
            md.push_str(&format!(
                "- `OcelotApiGw/ocelot.json` định tuyến WebSocket `{route}` sang `{svc}`, nhưng không tìm thấy `MapHub(\"{route}\")` trong `{svc}.API`.\n"
            ));
        }
        md.push('\n');
    }

    md
}

// ============================================================================
// 4. ER Cluster Generator (ModelSnapshot + AggregateShape + SnapshotReference)
// ============================================================================

#[derive(Clone, Debug, Default)]
struct SnapshotEntity {
    clr_name: String,
    short_name: String,
    table_name: String,
    pk_props: Vec<String>,
    guid_id_props: Vec<String>, // non-PK Guid *Id properties
    has_created_by_id: bool,
    fks: Vec<SnapshotFk>,
}

#[derive(Clone, Debug)]
struct SnapshotFk {
    target_clr: String,
    fk_prop: String,
    fk_props: Vec<String>,
    is_one_to_one: bool,
    delete_behavior: String,
    is_owned_many: bool,
}

#[derive(Clone, Debug, Default)]
struct ServiceSchemaModel {
    service: String,
    entities: BTreeMap<String, SnapshotEntity>, // clr_name -> entity
    table_to_clr: BTreeMap<String, String>,
    physical_table_count: usize,
    physical_fk_count: usize,
    business_guid_id_count: usize,
    non_fk_business_guid_id_count: usize,
    aggregate_children: BTreeSet<(String, String)>, // (parent_short, child_short)
    snapshot_refs: BTreeMap<String, BTreeSet<(String, String)>>, // entity_short -> {(kind, owner_svc)}
}

fn find_matching_brace(bytes: &[u8], open_pos: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    let mut i = open_pos;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn short_clr(clr: &str) -> String {
    clr.rsplit('.').next().unwrap_or(clr).to_string()
}

fn parse_model_snapshot(service: &str, text: &str) -> ServiceSchemaModel {
    static ENTITY_RE: OnceLock<Regex> = OnceLock::new();
    static PROP_GUID_RE: OnceLock<Regex> = OnceLock::new();
    static HAS_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static TO_TABLE_RE: OnceLock<Regex> = OnceLock::new();
    static HAS_ONE_RE: OnceLock<Regex> = OnceLock::new();
    static OWNS_MANY_RE: OnceLock<Regex> = OnceLock::new();

    let entity_re = ENTITY_RE
        .get_or_init(|| Regex::new(r#"modelBuilder\.Entity\("([^"]+)",\s*b\s*=>\s*\{"#).unwrap());
    let prop_guid_re = PROP_GUID_RE
        .get_or_init(|| Regex::new(r#"b\.Property<Guid\??>\("([^"]+)"\)"#).unwrap());
    let has_key_re = HAS_KEY_RE
        .get_or_init(|| Regex::new(r#"b\.HasKey\(([^)]+)\)"#).unwrap());
    let to_table_re = TO_TABLE_RE
        .get_or_init(|| Regex::new(r#"b\.ToTable\("([^"]+)"(?:\s*,\s*"([^"]+)")?"#).unwrap());
    let has_one_re = HAS_ONE_RE.get_or_init(|| {
        Regex::new(r#"(?s)b\.HasOne\("([^"]+)",[^)]*\)\s*\.(WithMany|WithOne)\([^)]*\)(.*?);"#)
            .unwrap()
    });
    let owns_many_re = OWNS_MANY_RE.get_or_init(|| {
        Regex::new(r#"(?s)OwnsMany\("([^"]+)",\s*"([^"]+)",\s*b\d+\s*=>\s*\{"#).unwrap()
    });
    let quoted_re = Regex::new(r#""([^"]+)""#).unwrap();
    let fk_call_re = Regex::new(r#"HasForeignKey\(([^)]+)\)"#).unwrap();
    let del_re = Regex::new(r"OnDelete\(DeleteBehavior\.([A-Za-z]+)\)").unwrap();

    let mut model = ServiceSchemaModel {
        service: service.to_string(),
        ..Default::default()
    };

    let bytes = text.as_bytes();
    for cap in entity_re.captures_iter(text) {
        let clr = cap[1].to_string();
        let m = cap.get(0).unwrap();
        let open_brace = m.end() - 1;
        let Some(close_brace) = find_matching_brace(bytes, open_brace) else {
            continue;
        };
        let block = &text[open_brace + 1..close_brace];

        let entry = model.entities.entry(clr.clone()).or_insert_with(|| SnapshotEntity {
            clr_name: clr.clone(),
            short_name: short_clr(&clr),
            ..Default::default()
        });

        // Parse bảng, PK và thuộc tính Guid *Id ở block định nghĩa bảng
        if let Some(tcap) = to_table_re.captures(block) {
            entry.table_name = tcap[1].to_string();
        }
        if let Some(kcap) = has_key_re.captures(block) {
            let mut pks = Vec::new();
            for q in quoted_re.captures_iter(&kcap[1]) {
                pks.push(q[1].to_string());
            }
            if !pks.is_empty() {
                entry.pk_props = pks;
            }
        }
        for pcap in prop_guid_re.captures_iter(block) {
            let prop = pcap[1].to_string();
            if prop == "Id" || entry.pk_props.contains(&prop) {
                continue;
            }
            if prop == "CreatedById" {
                entry.has_created_by_id = true;
            } else if prop.ends_with("Id") && !entry.guid_id_props.contains(&prop) {
                entry.guid_id_props.push(prop);
            }
        }

        // Parse HasOne FKs (hỗ trợ cả Composite FK 2+ cột)
        for fcap in has_one_re.captures_iter(block) {
            let target_clr = fcap[1].to_string();
            let is_one_to_one = &fcap[2] == "WithOne";
            let chain = &fcap[3];
            let fk_props: Vec<String> = fk_call_re
                .captures(chain)
                .map(|c| {
                    quoted_re
                        .captures_iter(&c[1])
                        .map(|q| q[1].to_string())
                        .filter(|s| !s.contains('.'))
                        .collect()
                })
                .unwrap_or_default();
            let fk_prop = fk_props.join("+");
            let delete_behavior = del_re
                .captures(chain)
                .map(|c| c[1].to_string())
                .unwrap_or_else(|| "ClientSetNull".to_string());
            entry.fks.push(SnapshotFk {
                target_clr,
                fk_prop,
                fk_props,
                is_one_to_one,
                delete_behavior,
                is_owned_many: false,
            });
        }

        // Parse OwnsMany nested tables (vd HR payroll_template_meal_rule)
        let mut owned_entities = Vec::new();
        for ocap in owns_many_re.captures_iter(block) {
            let owned_clr = format!("{}#{}", clr, &ocap[2]);
            let om = ocap.get(0).unwrap();
            let ob = om.end() - 1;
            if let Some(cb) = find_matching_brace(block.as_bytes(), ob) {
                let oblock = &block[ob + 1..cb];
                let table_re = Regex::new(r#"b\d+\.ToTable\("([^"]+)""#).unwrap();
                let owned_table = table_re
                    .captures(oblock)
                    .map(|c| c[1].to_string())
                    .unwrap_or_default();
                if !owned_table.is_empty() {
                    let fk_ps: Vec<String> = fk_call_re
                        .captures(oblock)
                        .map(|c| {
                            quoted_re
                                .captures_iter(&c[1])
                                .map(|q| q[1].to_string())
                                .filter(|s| !s.contains('.'))
                                .collect()
                        })
                        .filter(|v: &Vec<String>| !v.is_empty())
                        .unwrap_or_else(|| vec!["OwnerId".to_string()]);
                    let fk_p = fk_ps.join("+");
                    owned_entities.push(SnapshotEntity {
                        clr_name: owned_clr.clone(),
                        short_name: ocap[2].to_string(),
                        table_name: owned_table,
                        pk_props: vec!["Id".to_string()],
                        guid_id_props: fk_ps.clone(),
                        has_created_by_id: false,
                        fks: vec![SnapshotFk {
                            target_clr: clr.clone(),
                            fk_prop: fk_p,
                            fk_props: fk_ps,
                            is_one_to_one: false,
                            delete_behavior: "Cascade".to_string(),
                            is_owned_many: true,
                        }],
                    });
                }
            }
        }
        for oe in owned_entities {
            model.entities.insert(oe.clr_name.clone(), oe);
        }
    }

    // Tổng hợp thống kê vật lý chính xác
    let mut unique_tables: BTreeSet<String> = BTreeSet::new();
    for ent in model.entities.values() {
        if !ent.table_name.is_empty() {
            unique_tables.insert(ent.table_name.clone());
            model
                .table_to_clr
                .entry(ent.table_name.clone())
                .or_insert_with(|| ent.clr_name.clone());
        }
        model.physical_fk_count += ent.fks.len();
        let fk_props: BTreeSet<&str> = ent
            .fks
            .iter()
            .flat_map(|f| f.fk_props.iter().map(|s| s.as_str()))
            .collect();
        for p in &ent.guid_id_props {
            model.business_guid_id_count += 1;
            if !fk_props.contains(p.as_str()) {
                model.non_fk_business_guid_id_count += 1;
            }
        }
    }
    model.physical_table_count = unique_tables.len();
    model
}

fn parse_snapshot_kind_owners(root: &Path) -> BTreeMap<String, String> {
    let mut owners = BTreeMap::new();
    let p = root.join("backend/src/BuildingBlocks/Contracts/Snapshots/SnapshotKinds.cs");
    let Ok(txt) = fs::read_to_string(&p) else {
        return owners;
    };
    let arr_re = Regex::new(
        r"(?s)public\s+static\s+readonly\s+string\[\]\s+(MasterData|Hr|Erp|Crm|ServiceDesk)Owned\s*=\s*\[([^\]]+)\]",
    )
    .unwrap();
    let ident_re = Regex::new(r"\b([A-Z][A-Za-z0-9_]+)\b").unwrap();
    for cap in arr_re.captures_iter(&txt) {
        let svc = match &cap[1] {
            "Hr" => "HR",
            "Erp" => "ERP",
            "Crm" => "CRM",
            other => other,
        };
        for ic in ident_re.captures_iter(&cap[2]) {
            owners.insert(ic[1].to_string(), svc.to_string());
        }
    }
    owners
}

fn enrich_schema_semantics(root: &Path, model: &mut ServiceSchemaModel, kind_owners: &BTreeMap<String, String>) {
    let ent_dir = root.join(format!(
        "backend/src/Services/{0}/{0}.Data/Entities",
        model.service
    ));
    let files = collect_files(&ent_dir, &[".cs"], false);
    let root_re = Regex::new(r"IAggregateRoot<([A-Za-z0-9_]+)>").unwrap();
    let child_prop_re = Regex::new(r"ICollection<([A-Za-z0-9_]+)>\s+([A-Za-z0-9_]+)").unwrap();
    let shape_child_re = Regex::new(r"ChildrenBy(?:Id|Key)\s*\(\s*[a-zA-Z_]\w*\s*=>\s*[a-zA-Z_]\w*\.([A-Za-z0-9_]+)").unwrap();
    let snap_re = Regex::new(r"\[SnapshotReference\(\s*SnapshotKinds\.([A-Za-z0-9_]+)").unwrap();
    let type_decl_re = Regex::new(r"\b(?:record|class)\s+([A-Za-z0-9_]+)\b").unwrap();

    for f in files {
        let Ok(txt) = fs::read_to_string(&f) else {
            continue;
        };
        // Lọc bỏ dòng comment // để tránh đếm nhầm như bug cũ
        let active_code: String = txt
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");

        let entity_name = type_decl_re
            .captures(&active_code)
            .map(|c| c[1].to_string())
            .unwrap_or_default();
        if entity_name.is_empty() {
            continue;
        }

        // SnapshotReference annotations
        for sc in snap_re.captures_iter(&active_code) {
            let kind = sc[1].to_string();
            let owner = kind_owners
                .get(&kind)
                .cloned()
                .unwrap_or_else(|| "MasterData".to_string());
            model
                .snapshot_refs
                .entry(entity_name.clone())
                .or_default()
                .insert((kind, owner));
        }

        // AggregateShape child edges
        if let Some(rcap) = root_re.captures(&active_code) {
            let root_name = rcap[1].to_string();
            let mut prop_to_type: BTreeMap<String, String> = BTreeMap::new();
            for cp in child_prop_re.captures_iter(&active_code) {
                prop_to_type.insert(cp[2].to_string(), cp[1].to_string());
            }
            for sc in shape_child_re.captures_iter(&active_code) {
                let prop = &sc[1];
                if let Some(child_t) = prop_to_type.get(prop) {
                    model
                        .aggregate_children
                        .insert((root_name.clone(), child_t.clone()));
                }
            }
        }
    }
}

struct ErClusterSpec {
    slug: &'static str,
    title: &'static str,
    service: &'static str,
    seed_keywords: &'static [&'static str],
    description: &'static str,
}

const ER_CLUSTERS: &[ErClusterSpec] = &[
    ErClusterSpec {
        slug: "crm-business-partner",
        title: "CRM - Đối tác, Giai đoạn & Yêu cầu duyệt ERP",
        service: "CRM",
        seed_keywords: &["BusinessPartner", "PurchaseQuotation", "SalesQuotation"],
        description: "Cụm thực thể đối tác khách hàng/nhà cung cấp, lịch sử chuyển giai đoạn và luồng báo giá CRM.",
    },
    ErClusterSpec {
        slug: "erp-inventory-accounting",
        title: "ERP - Kho, Nhập/Xuất & Đề nghị Thanh toán / Hạch toán",
        service: "ERP",
        seed_keywords: &[
            "FinishedGoodsReceipt",
            "GoodsReceiptPo",
            "InventoryTransfer",
            "PaymentRequest",
            "PaymentVoucher",
            "JournalEntry",
            "Warehouse",
        ],
        description: "Cụm chứng từ kho, điều chuyển, nhập kho thành phẩm/PO, thanh toán và bút toán kế toán ERP.",
    },
    ErClusterSpec {
        slug: "hr-employee-payroll",
        title: "HR - Nhân sự, Chấm công & Chốt công / Bảng lương",
        service: "HR",
        seed_keywords: &[
            "Employee",
            "Organization",
            "BiometricLog",
            "PayrollTimesheet",
            "TimesheetLock",
            "AttendanceClosing",
            "EmploymentInsuranceDeclaration",
        ],
        description: "Cụm hồ sơ nhân sự, cơ cấu tổ chức, dữ liệu quẹt công, chốt công 2 pha và tính lương.",
    },
    ErClusterSpec {
        slug: "masterdata-workitem-rbac",
        title: "MasterData - Lõi WorkItem, Quy trình duyệt & Phân quyền RBAC",
        service: "MasterData",
        seed_keywords: &[
            "WorkItem",
            "WorkItemProcess",
            "StepTransition",
            "UserEmployee",
            "Permission",
            "OutboxMessage",
            "ScheduledTask",
        ],
        description: "Cụm điều phối vòng đời WorkItem, cấu hình bước duyệt động, phân quyền 3 tầng và Outbox.",
    },
    ErClusterSpec {
        slug: "servicedesk-production-orders",
        title: "ServiceDesk - Đơn hàng, Lệnh SX, Dự toán, Nghiệm thu & Đóng gói",
        service: "ServiceDesk",
        seed_keywords: &[
            "SalesOrder",
            "ProductionOrder",
            "ProductionEstimate",
            "AcceptanceMinute",
            "DeliveryPackaging",
            "InstallationOrder",
            "PurchaseOrder",
        ],
        description: "Cụm chuỗi chứng từ cốt lõi từ Đơn hàng -> Lệnh sản xuất / Lắp đặt -> Dự toán -> Nghiệm thu -> Đóng gói.",
    },
    ErClusterSpec {
        slug: "workflow-docflow",
        title: "WorkFlow - Hồ sơ luân chuyển & Phiếu chuyển (DocFlow)",
        service: "WorkFlow",
        seed_keywords: &["DocumentInstance", "TransferTicket", "TransferProcess", "RequestTicket"],
        description: "Cụm quản lý hồ sơ luân chuyển, phiếu chuyển bước và mốc thời gian SLA trên WorkFlow.",
    },
];

fn render_er_cluster_mermaid(
    model: &ServiceSchemaModel,
    seed_keywords: &[&str],
    max_tables: usize,
) -> (String, usize, usize, Vec<String>) {
    let pfx = service_prefix(&model.service);

    // Tính bậc vào (in-degree) để áp quy tắc Hub-Collapsing cho bảng danh mục siêu kết nối
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    for ent in model.entities.values() {
        for fk in &ent.fks {
            if fk.target_clr != ent.clr_name {
                *in_degree.entry(fk.target_clr.clone()).or_insert(0) += 1;
            }
        }
    }

    // Chọn seed entities khớp từ khóa
    let mut selected: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut seeds_matched: Vec<String> = Vec::new();
    for (clr, ent) in &model.entities {
        if ent.table_name.is_empty() {
            continue;
        }
        let matched = seed_keywords.iter().any(|kw| {
            let kw_l = kw.to_ascii_lowercase().replace('_', "");
            let short_l = ent.short_name.to_ascii_lowercase().replace('_', "");
            let table_l = ent.table_name.to_ascii_lowercase().replace('_', "");
            short_l == kw_l || short_l.starts_with(&kw_l) || table_l == kw_l || table_l.starts_with(&kw_l)
        });
        if matched {
            seeds_matched.push(clr.clone());
        }
    }
    // Ưu tiên khớp chính xác tên ngắn trước, rồi đến tên gần
    seeds_matched.sort_by(|a, b| {
        let sa = &model.entities[a].short_name;
        let sb = &model.entities[b].short_name;
        let exact_a = seed_keywords.iter().any(|kw| sa.eq_ignore_ascii_case(kw));
        let exact_b = seed_keywords.iter().any(|kw| sb.eq_ignore_ascii_case(kw));
        exact_b
            .cmp(&exact_a)
            .then_with(|| sa.len().cmp(&sb.len()))
            .then_with(|| sa.cmp(sb))
    });

    for clr in seeds_matched {
        if selected.len() >= max_tables {
            break;
        }
        if selected.insert(clr.clone()) {
            queue.push_back((clr, 0));
        }
    }

    // Mở rộng BFS độ sâu 1 ưu tiên bảng con Aggregate / Cascade, bỏ qua siêu-hub ngoài cụm (in-degree >= 10)
    let mut collapsed_hubs: BTreeSet<String> = BTreeSet::new();
    let mut adj: BTreeMap<String, Vec<(String, bool)>> = BTreeMap::new();
    for ent in model.entities.values() {
        for fk in &ent.fks {
            if fk.target_clr == ent.clr_name || !model.entities.contains_key(&fk.target_clr) {
                continue;
            }
            let target_short = &model.entities[&fk.target_clr].short_name;
            let is_agg = model
                .aggregate_children
                .contains(&(target_short.clone(), ent.short_name.clone()))
                || fk.delete_behavior == "Cascade"
                || fk.is_owned_many;
            adj.entry(fk.target_clr.clone())
                .or_default()
                .push((ent.clr_name.clone(), is_agg));
            adj.entry(ent.clr_name.clone())
                .or_default()
                .push((fk.target_clr.clone(), is_agg));
        }
    }
    for nbrs in adj.values_mut() {
        nbrs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }

    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= 1 || selected.len() >= max_tables {
            continue;
        }
        if let Some(nbrs) = adj.get(&cur) {
            for (nxt, is_agg) in nbrs {
                if selected.len() >= max_tables {
                    break;
                }
                let deg = in_degree.get(nxt).copied().unwrap_or(0);
                if deg >= 10 && !is_agg && !selected.contains(nxt) {
                    collapsed_hubs.insert(model.entities[nxt].table_name.clone());
                    continue;
                }
                if selected.insert(nxt.clone()) {
                    queue.push_back((nxt.clone(), depth + 1));
                }
            }
        }
    }

    // Dựng Mermaid erDiagram thuần (CẤM subgraph trong erDiagram!)
    let mut lines = vec!["erDiagram".to_string()];
    let mut node_names: BTreeMap<String, String> = BTreeMap::new();
    for clr in &selected {
        let ent = &model.entities[clr];
        let ename = format!("{}_{}", pfx, mermaid_id(&ent.table_name));
        node_names.insert(clr.clone(), ename.clone());

        lines.push(format!("  {ename} {{"));
        for pk in &ent.pk_props {
            lines.push(format!("    uuid {} PK", mermaid_id(pk)));
        }
        // Hiển thị tối đa 5 cột FK / khóa logic đại diện để đồ thị gọn, đọc rõ
        let fk_props: BTreeSet<&str> = ent
            .fks
            .iter()
            .flat_map(|f| f.fk_props.iter().map(|s| s.as_str()))
            .collect();
        let mut shown = 0usize;
        for prop in &ent.guid_id_props {
            if shown >= 5 {
                break;
            }
            let tag = if fk_props.contains(prop.as_str()) {
                "FK"
            } else {
                "\"cross-db\""
            };
            lines.push(format!("    uuid {} {}", mermaid_id(prop), tag));
            shown += 1;
        }
        lines.push("  }".to_string());
    }

    let mut edge_set: BTreeSet<String> = BTreeSet::new();
    for clr in &selected {
        let ent = &model.entities[clr];
        let child_node = &node_names[clr];
        for fk in &ent.fks {
            let Some(parent_node) = node_names.get(&fk.target_clr) else {
                continue;
            };
            let parent_short = &model.entities[&fk.target_clr].short_name;
            let is_agg = model
                .aggregate_children
                .contains(&(parent_short.clone(), ent.short_name.clone()))
                || fk.is_owned_many;
            let rel = if fk.is_one_to_one {
                "||--o|"
            } else if is_agg {
                "||--o{"
            } else {
                "}o--||"
            };
            let lbl = if is_agg {
                format!("agg-child {}", fk.fk_prop)
            } else if fk.target_clr == *clr {
                format!("self {}", fk.fk_prop)
            } else {
                format!("fk {}", fk.fk_prop)
            };
            let edge_line = if rel == "}o--||" {
                format!("  {child_node} }}o--|| {parent_node} : \"{lbl}\"")
            } else {
                format!("  {parent_node} {rel} {child_node} : \"{lbl}\"")
            };
            edge_set.insert(edge_line);
        }
    }

    // Bổ sung tối đa 6 nút ngoại biên [SnapshotReference] xuyên DB (nét đứt ..)
    let mut ext_refs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for clr in &selected {
        let ent = &model.entities[clr];
        if let Some(refs) = model.snapshot_refs.get(&ent.short_name) {
            for (kind, owner) in refs {
                if owner != &model.service {
                    let ext_node = format!("{}_{}", service_prefix(owner), mermaid_id(kind));
                    ext_refs
                        .entry(ext_node)
                        .or_default()
                        .insert(node_names[clr].clone());
                }
            }
        }
    }
    for (ext_node, callers) in ext_refs.into_iter().take(6) {
        for c in callers.into_iter().take(3) {
            edge_set.insert(format!("  {c} }}o..|| {ext_node} : \"snapshot\""));
        }
    }

    for e in &edge_set {
        lines.push(e.clone());
    }

    (
        lines.join("\n"),
        selected.len(),
        edge_set.len(),
        collapsed_hubs.into_iter().collect(),
    )
}

fn load_all_service_schemas(root: &Path) -> BTreeMap<String, ServiceSchemaModel> {
    let kind_owners = parse_snapshot_kind_owners(root);
    let mut schemas = BTreeMap::new();
    for svc in SERVICES {
        let snap_path = root.join(format!(
            "backend/src/Services/{0}/{0}.Migrations/Persistence/Migrations/AppDbContextModelSnapshot.cs",
            svc
        ));
        let txt = fs::read_to_string(&snap_path).unwrap_or_default();
        let mut model = parse_model_snapshot(svc, &txt);
        enrich_schema_semantics(root, &mut model, &kind_owners);
        schemas.insert((*svc).to_string(), model);
    }
    schemas
}

fn generate_er_overview_md(schemas: &BTreeMap<String, ServiceSchemaModel>) -> String {
    let total_tables: usize = schemas.values().map(|s| s.physical_table_count).sum();
    let total_fks: usize = schemas.values().map(|s| s.physical_fk_count).sum();
    let total_biz_ids: usize = schemas.values().map(|s| s.business_guid_id_count).sum();
    let total_blind_ids: usize = schemas.values().map(|s| s.non_fk_business_guid_id_count).sum();
    let blind_pct = if total_biz_ids > 0 {
        (total_blind_ids as f64) * 100.0 / (total_biz_ids as f64)
    } else {
        0.0
    };

    // Tìm tên bảng trùng trên >= 2 DB
    let mut table_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (svc, s) in schemas {
        for t in s.table_to_clr.keys() {
            table_owners.entry(t.clone()).or_default().insert(svc.clone());
        }
    }
    let dup_tables: Vec<(String, Vec<String>)> = table_owners
        .into_iter()
        .filter(|(_, svcs)| svcs.len() >= 2)
        .map(|(t, svcs)| (t, svcs.into_iter().collect()))
        .collect();

    let mut md = String::from(GENERATED_HEADER);
    md.push_str("# Tổng Quan Schema 6 Cơ Sở Dữ Liệu PostgreSQL (Tự Sinh Từ EF ModelSnapshot)\n\n");
    md.push_str(&format!(
        "- Tổng cộng: **{} bảng vật lý**, **{} khóa ngoại vật lý**, **{} cột `*Id` nghiệp vụ** trong đó **{} cột ({:.1}%) không có khóa ngoại PostgreSQL** (tham chiếu logic xuyên DB hoặc khóa mềm).\n\n",
        total_tables, total_fks, total_biz_ids, total_blind_ids, blind_pct
    ));

    md.push_str("## 1. Thống kê theo từng dịch vụ\n\n");
    md.push_str("| Dịch vụ | Bảng vật lý | FK vật lý | Cột `*Id` nghiệp vụ | Không có FK PG | % mù FK | Cạnh `AggregateShape` | Entity có `[SnapshotReference]` |\n");
    md.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for (svc, s) in schemas {
        let pct = if s.business_guid_id_count > 0 {
            (s.non_fk_business_guid_id_count as f64) * 100.0 / (s.business_guid_id_count as f64)
        } else {
            0.0
        };
        md.push_str(&format!(
            "| `{svc}` | {} | {} | {} | {} | {:.1}% | {} | {} |\n",
            s.physical_table_count,
            s.physical_fk_count,
            s.business_guid_id_count,
            s.non_fk_business_guid_id_count,
            pct,
            s.aggregate_children.len(),
            s.snapshot_refs.len()
        ));
    }
    md.push('\n');

    md.push_str("## 2. Danh mục 6 sơ đồ ER cụm tự động (mỗi hình giới hạn bảng để hiển thị rõ)\n\n");
    md.push_str("| Cụm nghiệp vụ | Dịch vụ | Tệp sơ đồ | Mô tả |\n| --- | --- | --- | --- |\n");
    for c in ER_CLUSTERS {
        md.push_str(&format!(
            "| {} | `{}` | [`er/{}.md`](er/{}.md) | {} |\n",
            c.title, c.service, c.slug, c.slug, c.description
        ));
    }
    md.push('\n');

    if !dup_tables.is_empty() {
        md.push_str("## 3. Các tên bảng xuất hiện trùng trên nhiều cơ sở dữ liệu\n\n");
        md.push_str("| Tên bảng | Các DB đang chứa |\n| --- | --- |\n");
        for (t, svcs) in dup_tables {
            md.push_str(&format!("| `{t}` | {} |\n", svcs.join(", ")));
        }
        md.push('\n');
    }

    md
}

fn generate_er_cluster_doc(
    spec: &ErClusterSpec,
    model: &ServiceSchemaModel,
    max_tables: usize,
) -> String {
    let (mermaid, nodes, edges, collapsed) =
        render_er_cluster_mermaid(model, spec.seed_keywords, max_tables);
    let mut md = String::from(GENERATED_HEADER);
    md.push_str(&format!("# ER Cụm: {}\n\n", spec.title));
    md.push_str(&format!("- Dịch vụ nguồn: `{}` | Số bảng hiển thị: **{} / {}** | Số quan hệ: **{}**.\n", spec.service, nodes, model.physical_table_count, edges));
    md.push_str(&format!("- Mô tả: {}\n", spec.description));
    md.push_str("- Quy ước ký hiệu: `agg-child` là bảng con thuộc `AggregateShape`/`OwnsMany`, `fk` là khóa ngoại cùng DB, đường nét đứt `..` (`snapshot`) là liên kết logic xuyên DB từ `[SnapshotReference]`.\n");
    if !collapsed.is_empty() {
        md.push_str(&format!(
            "- Các bảng danh mục siêu kết nối đã thu gọn (Hub-Collapsing): {}.\n",
            collapsed
                .iter()
                .take(10)
                .map(|t| format!("`{t}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    md.push_str("\n```mermaid\n");
    md.push_str(&mermaid);
    md.push_str("\n```\n");
    md
}

// ============================================================================
// 5. Formal State Machines Generator (TLA+ -> Mermaid stateDiagram-v2)
// ============================================================================

fn generate_formal_states_md(root: &Path) -> Result<Option<String>, String> {
    let idx_path = ["docs/formal-specs/index.json", ".planning/formal-specs/index.json"]
        .iter()
        .map(|rel| root.join(rel))
        .find(|p| p.is_file());
    let Some(idx_path) = idx_path else {
        return Ok(None);
    };
    let raw = fs::read_to_string(&idx_path).map_err(|e| e.to_string())?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let flows = val
        .get("flows")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if flows.is_empty() {
        return Ok(None);
    }

    let mut md = String::from(GENERATED_HEADER);
    md.push_str("# Máy Trạng Thái Hình Thức (Kiểm Chứng Toán Học TLA+ / TLC)\n\n");
    md.push_str("Các sơ đồ dưới đây được sinh tự động từ không gian trạng thái đã kiểm chứng bất biến bằng mô hình TLA+ (chiếu theo các biến trạng thái nghiệp vụ cốt lõi và cắt bằng duyệt chiều rộng từ trạng thái khởi đầu).\n\n");

    let mut rendered_any = false;
    for flow in flows {
        let id = flow.get("id").and_then(|v| v.as_str()).unwrap_or("Spec");
        let model = flow.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let cfg = flow.get("config").and_then(|v| v.as_str());
        let desc = flow.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let invariants: Vec<String> = flow
            .get("invariants")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let covered: Vec<String> = flow
            .get("covered_files")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let mut view_vars: Vec<String> = flow
            .get("view_vars")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if view_vars.is_empty() && id == "WorkItemCompensationAccept" {
            view_vars = vec![
                "hrIntakeStatus".to_string(),
                "mdWorkItem".to_string(),
                "acceptPhase".to_string(),
                "hasSignedScan".to_string(),
                "hrConfirmed".to_string(),
            ];
        }

        md.push_str(&format!("## {id}\n\n"));
        if !desc.is_empty() {
            md.push_str(&format!("- Mô tả: {desc}\n"));
        }
        if !covered.is_empty() {
            md.push_str(&format!(
                "- Tệp mã nguồn được bảo vệ: {}\n",
                covered
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !invariants.is_empty() {
            md.push_str("- Các bất biến đã kiểm chứng:\n");
            for inv in &invariants {
                md.push_str(&format!("  - {inv}\n"));
            }
        }
        md.push('\n');

        match render_spec_graph_for_docs(root, model, cfg, 25, &view_vars) {
            Ok((mermaid, nodes, edges, truncated)) => {
                rendered_any = true;
                md.push_str(&format!(
                    "- Không gian trạng thái sau khi chiếu (`{}`): **{} trạng thái**, **{} chuyển tiếp**{}.\n\n",
                    view_vars.join(", "),
                    nodes,
                    edges,
                    if truncated { " (đã giới hạn BFS)" } else { "" }
                ));
                md.push_str("```mermaid\n");
                md.push_str(&mermaid);
                md.push_str("\n```\n\n");
            }
            Err(err) => {
                md.push_str(&format!(
                    "> Chưa xuất được đồ thị trạng thái do môi trường cục bộ thiếu bộ kiểm TLC ({err}).\n\n"
                ));
            }
        }
    }

    if !rendered_any && !md.contains("Chưa xuất được") {
        return Ok(None);
    }
    Ok(Some(md))
}

// ============================================================================
// 6. Curated Drift Tracking (docs/architecture/index.json -> INDEX.md)
// ============================================================================

#[derive(Deserialize, Serialize, Clone, Debug)]
struct CuratedDiagramEntry {
    id: String,
    title: String,
    category: String,
    file: String,
    owner: String,
    last_verified_commit: String,
    #[serde(default)]
    adr_refs: Vec<String>,
    #[serde(default)]
    covers: Vec<String>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
struct ArchitectureIndexFile {
    schema_version: u32,
    #[serde(default)]
    diagrams: Vec<CuratedDiagramEntry>,
}

#[derive(Serialize, Clone, Debug)]
struct DiagramDriftStatus {
    id: String,
    title: String,
    category: String,
    file: String,
    status: String, // ok | warn | stale
    badge: String,
    commits_behind: usize,
    missing_covers: Vec<String>,
    touched_files: Vec<String>,
}

fn load_arch_index(root: &Path) -> Option<ArchitectureIndexFile> {
    let p = root.join("docs/architecture/index.json");
    let raw = fs::read_to_string(p).ok()?;
    serde_json::from_str(&raw).ok()
}

fn evaluate_curated_drift(root: &Path, idx: &ArchitectureIndexFile) -> Vec<DiagramDriftStatus> {
    let mut out = Vec::new();
    for d in &idx.diagrams {
        let mut missing_covers = Vec::new();
        let mut existing_covers = Vec::new();
        for c in &d.covers {
            if c.contains('*') {
                existing_covers.push(c.clone());
            } else if root.join(c).exists() {
                existing_covers.push(c.clone());
            } else {
                missing_covers.push(c.clone());
            }
        }
        if !root.join(&d.file).is_file() {
            missing_covers.push(d.file.clone());
        }

        let mut commits_behind = 0usize;
        let mut touched_files = Vec::new();
        let mut commit_unknown = false;
        if !d.last_verified_commit.is_empty() && !existing_covers.is_empty() {
            let verify_ref = format!("{}^{{commit}}", d.last_verified_commit);
            if run_git(root, &["rev-parse", "--verify", "--quiet", &verify_ref]).is_none() {
                commit_unknown = true;
            } else {
                let range = format!("{}..HEAD", d.last_verified_commit);
                let mut count_args: Vec<&str> = vec!["rev-list", "--count", &range, "--"];
                for c in &existing_covers {
                    count_args.push(c.as_str());
                }
                if let Some(cnt_str) = run_git(root, &count_args) {
                    commits_behind = cnt_str.parse().unwrap_or(0);
                }
                if commits_behind > 0 {
                    let mut diff_args: Vec<&str> = vec!["diff", "--name-only", &range, "--"];
                    for c in &existing_covers {
                        diff_args.push(c.as_str());
                    }
                    if let Some(diff_out) = run_git(root, &diff_args) {
                        touched_files = diff_out
                            .lines()
                            .map(|l| l.trim().to_string())
                            .filter(|l| !l.is_empty())
                            .collect();
                    }
                }
            }
        }
        if commit_unknown {
            missing_covers.push(format!("commit không tồn tại: {}", d.last_verified_commit));
        }

        let (status, badge) = if !missing_covers.is_empty() || commits_behind > 5 {
            ("stale", "🔴 Cảnh báo lệch")
        } else if commits_behind > 0 {
            ("warn", "🟡 Cần rà soát")
        } else {
            ("ok", "🟢 Khớp")
        };

        out.push(DiagramDriftStatus {
            id: d.id.clone(),
            title: d.title.clone(),
            category: d.category.clone(),
            file: d.file.clone(),
            status: status.to_string(),
            badge: badge.to_string(),
            commits_behind,
            missing_covers,
            touched_files,
        });
    }
    out
}

fn update_index_status_block(
    root: &Path,
    statuses: &[DiagramDriftStatus],
    apply: bool,
) -> Result<bool, String> {
    let idx_md_path = root.join("docs/architecture/INDEX.md");
    let Ok(existing) = fs::read_to_string(&idx_md_path) else {
        return Ok(false);
    };
    let (Some(b_pos), Some(e_pos)) = (
        existing.find(AUTO_STATUS_BEGIN),
        existing.find(AUTO_STATUS_END),
    ) else {
        return Ok(false);
    };
    if e_pos < b_pos {
        return Ok(false);
    }

    let mut table = String::new();
    table.push_str(AUTO_STATUS_BEGIN);
    table.push('\n');
    table.push_str("| Mã | Sơ đồ | Loại | Trạng thái | Commit chạm tệp lõi | Ghi chú |\n");
    table.push_str("| --- | --- | --- | --- | ---: | --- |\n");
    for s in statuses {
        let rel_link = s.file.strip_prefix("docs/architecture/").unwrap_or(&s.file);
        let note = if !s.missing_covers.is_empty() {
            format!("Thiếu tệp: {}", s.missing_covers.join(", "))
        } else if !s.touched_files.is_empty() {
            format!(
                "Chạm: {}",
                s.touched_files
                    .iter()
                    .take(2)
                    .map(|f| Path::new(f)
                        .file_name()
                        .and_then(|x| x.to_str())
                        .unwrap_or(f))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            "Đã đồng bộ".to_string()
        };
        table.push_str(&format!(
            "| `{}` | [{}]({}) | {} | {} | {} | {} |\n",
            s.id, s.title, rel_link, s.category, s.badge, s.commits_behind, note
        ));
    }
    table.push_str(AUTO_STATUS_END);

    let updated = format!(
        "{}{}{}",
        &existing[..b_pos],
        table,
        &existing[e_pos + AUTO_STATUS_END.len()..]
    );
    write_if_changed(&idx_md_path, &updated, apply)
}

// ============================================================================
// 7. Mermaid Syntax & Local-Path Hygiene Validator
// ============================================================================

#[derive(Serialize, Clone, Debug)]
struct ValidationIssue {
    file: String,
    line: usize,
    severity: String, // error | warn
    message: String,
}

fn validate_mermaid_and_hygiene_text(rel: &str, text: &str) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let leak_markers = [".agent/", ".planning/", "cogain-fast", "/home/"];
    let unquoted_paren_re =
        Regex::new(r#"\b[A-Za-z0-9_]+\[[^"\]\[]*\([^)\]]*\)[^"\]\[]*\]"#).unwrap();
    let html_tag_in_label_re = Regex::new(r#""[^"]*<[a-z][a-z0-9_-]*>[^"]*""#).unwrap();

    let mut in_mermaid = false;
    let mut diagram_kind = String::new();
    let mut fence_start_line = 0usize;
    let mut subgraph_depth: i32 = 0;

    for (idx, line) in text.lines().enumerate() {
        let ln = idx + 1;
        let trimmed = line.trim();

        for marker in leak_markers {
            if line.contains(marker) {
                issues.push(ValidationIssue {
                    file: rel.to_string(),
                    line: ln,
                    severity: "error".to_string(),
                    message: format!("Rò rỉ đường dẫn/công cụ cục bộ '{marker}' vào tài liệu Git"),
                });
            }
        }
        if line.contains('—') {
            issues.push(ValidationIssue {
                file: rel.to_string(),
                line: ln,
                severity: "warn".to_string(),
                message: "Nên dùng dấu gạch ngang thường '-' thay vì em dash '—'".to_string(),
            });
        }

        if !in_mermaid {
            if trimmed == "```mermaid" {
                in_mermaid = true;
                diagram_kind.clear();
                fence_start_line = ln;
                subgraph_depth = 0;
            }
            continue;
        }

        if trimmed == "```" {
            if (diagram_kind == "flowchart" || diagram_kind == "graph") && subgraph_depth != 0 {
                issues.push(ValidationIssue {
                    file: rel.to_string(),
                    line: fence_start_line,
                    severity: "error".to_string(),
                    message: format!(
                        "Khối subgraph/end không cân bằng trong {diagram_kind} (dư {subgraph_depth})"
                    ),
                });
            }
            in_mermaid = false;
            continue;
        }

        if trimmed.is_empty() || trimmed.starts_with("%%") {
            continue;
        }
        if diagram_kind.is_empty() {
            let first = trimmed.split_whitespace().next().unwrap_or("");
            diagram_kind = first.to_string();
            if matches!(
                first,
                "C4Context" | "C4Container" | "C4Component" | "C4Dynamic" | "C4Deployment"
            ) {
                issues.push(ValidationIssue {
                    file: rel.to_string(),
                    line: ln,
                    severity: "error".to_string(),
                    message: format!(
                        "Cấm dùng cú pháp thử nghiệm '{first}'; hãy dùng 'flowchart' kết hợp 'subgraph'"
                    ),
                });
            }
            continue;
        }

        if diagram_kind == "erDiagram" && trimmed.starts_with("subgraph ") {
            issues.push(ValidationIssue {
                file: rel.to_string(),
                line: ln,
                severity: "error".to_string(),
                message: "Mermaid erDiagram không hỗ trợ 'subgraph' ổn định; hãy dùng tiền tố tên dịch vụ hoặc flowchart".to_string(),
            });
        }
        if diagram_kind == "flowchart" || diagram_kind == "graph" {
            if trimmed.starts_with("subgraph ") || trimmed == "subgraph" {
                subgraph_depth += 1;
            } else if trimmed == "end" {
                subgraph_depth -= 1;
                if subgraph_depth < 0 {
                    issues.push(ValidationIssue {
                        file: rel.to_string(),
                        line: ln,
                        severity: "error".to_string(),
                        message: "Thừa từ khóa 'end' không khớp với 'subgraph'".to_string(),
                    });
                }
            }
            if unquoted_paren_re.is_match(trimmed) {
                issues.push(ValidationIssue {
                    file: rel.to_string(),
                    line: ln,
                    severity: "error".to_string(),
                    message: "Nhãn node chứa ngoặc đơn (...) trong [...] phải bọc bằng ngoặc kép [\"...\"]".to_string(),
                });
            }
            if html_tag_in_label_re.is_match(trimmed) {
                issues.push(ValidationIssue {
                    file: rel.to_string(),
                    line: ln,
                    severity: "error".to_string(),
                    message: "Nhãn flowchart chứa thẻ góc '<tag>' sẽ bị GitLab Mermaid (htmlLabels) nuốt chữ; hãy đổi sang '{tag}'".to_string(),
                });
            }
        }
    }

    if in_mermaid {
        issues.push(ValidationIssue {
            file: rel.to_string(),
            line: fence_start_line,
            severity: "error".to_string(),
            message: "Khối ```mermaid chưa được đóng bằng ```".to_string(),
        });
    }
    issues
}

fn validate_all_arch_docs(root: &Path) -> Vec<ValidationIssue> {
    let dir = root.join("docs/architecture");
    let files = collect_files(&dir, &[".md"], false);
    let mut issues = Vec::new();
    for f in files {
        let rel = to_posix_rel(root, &f);
        if let Ok(txt) = fs::read_to_string(&f) {
            issues.extend(validate_mermaid_and_hygiene_text(&rel, &txt));
        }
    }
    issues
}

// ============================================================================
// CLI Entrypoint
// ============================================================================

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }

    let mut apply = false;
    let mut check = false;
    let mut post_merge = false;
    let mut drift_only = false;
    let mut fe_full = false;
    let mut want_json = false;
    let mut since_rev: Option<String> = None;
    let mut only_arg: Option<String> = None;
    let mut er_cluster_arg: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut max_tables = DEFAULT_MAX_ER_TABLES;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => apply = true,
            "--check" => check = true,
            "--post-merge" => post_merge = true,
            "--drift" => drift_only = true,
            "--fe-full" => fe_full = true,
            "--json" => want_json = true,
            "--since" if i + 1 < args.len() => {
                i += 1;
                since_rev = Some(args[i].clone());
            }
            "--only" if i + 1 < args.len() => {
                i += 1;
                only_arg = Some(args[i].clone());
            }
            "--er-cluster" if i + 1 < args.len() => {
                i += 1;
                er_cluster_arg = Some(args[i].clone());
            }
            "--max-tables" if i + 1 < args.len() => {
                i += 1;
                max_tables = args[i].parse().unwrap_or(DEFAULT_MAX_ER_TABLES).clamp(5, 40);
            }
            "--root" if i + 1 < args.len() => {
                i += 1;
                root_arg = Some(args[i].clone());
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ: '{other}'. Dùng --help để xem hướng dẫn.");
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

    // Chế độ sinh ER cụm tức thời ra stdout (--er-cluster Service:Keyword1,Keyword2)
    if let Some(cluster_req) = er_cluster_arg {
        let Some((svc, kws)) = cluster_req.split_once(':') else {
            eprintln!("✖ Sai cú pháp --er-cluster. Dùng dạng <Service>:<Keyword> (vd: ERP:Inventory)");
            return EXIT_INVALID_ARGS;
        };
        if !SERVICES.contains(&svc) {
            eprintln!("✖ Dịch vụ không hợp lệ '{svc}'. Dùng: {}", SERVICES.join(", "));
            return EXIT_INVALID_ARGS;
        }
        let kind_owners = parse_snapshot_kind_owners(&root);
        let snap_path = root.join(format!(
            "backend/src/Services/{svc}/{svc}.Migrations/Persistence/Migrations/AppDbContextModelSnapshot.cs"
        ));
        let Ok(txt) = fs::read_to_string(&snap_path) else {
            eprintln!("✖ Không đọc được {}", snap_path.display());
            return EXIT_FAIL;
        };
        let mut model = parse_model_snapshot(svc, &txt);
        enrich_schema_semantics(&root, &mut model, &kind_owners);
        let kw_vec: Vec<&str> = kws.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        let (mermaid, nodes, edges, collapsed) =
            render_er_cluster_mermaid(&model, &kw_vec, max_tables);
        if want_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "service": svc,
                    "keywords": kw_vec,
                    "nodes": nodes,
                    "edges": edges,
                    "collapsed_hubs": collapsed,
                    "mermaid": mermaid,
                }))
                .unwrap_or_default()
            );
        } else {
            println!("```mermaid\n{mermaid}\n```");
        }
        return EXIT_OK;
    }

    let t0 = Instant::now();

    // Chế độ --post-merge an toàn tuyệt đối
    let mut post_merge_branch_note = String::new();
    if post_merge {
        if std::env::var("GITLAB_CI").is_ok()
            || std::env::var("COGAIN_DOCS_SYNC").as_deref() == Ok("0")
            || is_git_operation_in_progress(&root)
        {
            return EXIT_OK;
        }
        if since_rev.is_none() {
            if run_git(&root, &["rev-parse", "--verify", "--quiet", "ORIG_HEAD^{commit}"]).is_some()
            {
                since_rev = Some("ORIG_HEAD".to_string());
            } else {
                return EXIT_OK;
            }
        }
        let branch = current_branch(&root);
        let auto_env = std::env::var("COGAIN_DOCS_SYNC_AUTO_APPLY").as_deref() == Ok("1");
        let is_sync_branch = branch == "develop" || branch.starts_with("docs/") || auto_env;
        if is_sync_branch && docs_arch_is_clean(&root) {
            apply = true;
            post_merge_branch_note = format!("tự đồng bộ trên nhánh '{branch}'");
        } else {
            apply = false;
            check = true;
            post_merge_branch_note = format!(
                "chỉ kiểm tra trên nhánh '{branch}' (không ghi đè working tree)"
            );
        }
    }

    if !apply && !check && !drift_only {
        check = true;
    }

    let arch_index = load_arch_index(&root);
    let all_covers: Vec<String> = arch_index
        .as_ref()
        .map(|i| {
            i.diagrams
                .iter()
                .flat_map(|d| d.covers.iter().cloned())
                .collect()
        })
        .unwrap_or_default();

    let plan = if drift_only {
        SyncPlan {
            drift: true,
            ..Default::default()
        }
    } else if let Some(ref only_list) = only_arg {
        match SyncPlan::from_only_list(only_list) {
            Ok(p) => p,
            Err(msg) => {
                eprintln!("✖ {msg}");
                return EXIT_INVALID_ARGS;
            }
        }
    } else if let Some(ref rev) = since_rev {
        let changed = git_changed_files(&root, rev);
        SyncPlan::from_changed_files(&changed, fe_full, &all_covers)
    } else {
        SyncPlan::all()
    };

    if plan.is_empty() {
        if want_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "schema_version": SCHEMA_VERSION,
                    "status": "skipped",
                    "reason": "no_relevant_changes",
                    "elapsed_ms": t0.elapsed().as_millis(),
                }))
                .unwrap_or_default()
            );
        }
        return EXIT_OK;
    }

    let mut changed_files: Vec<String> = Vec::new();
    let mut generated_checked: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    // 1. Backend Service Dependencies
    if plan.deps {
        let rel = "docs/architecture/generated/service-dependencies.md";
        let md = generate_service_dependencies_md(&root);
        generated_checked.push(rel.to_string());
        match write_if_changed(&root.join(rel), &md, apply) {
            Ok(true) => changed_files.push(rel.to_string()),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }

    // 2. Frontend Dependencies
    if plan.fe_deps {
        let rel = "docs/architecture/generated/frontend-dependencies.md";
        let md = generate_frontend_dependencies_md(&root);
        generated_checked.push(rel.to_string());
        match write_if_changed(&root.join(rel), &md, apply) {
            Ok(true) => changed_files.push(rel.to_string()),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }

    // 3. Runtime Topology
    if plan.runtime {
        let rel = "docs/architecture/generated/runtime-topology.md";
        let md = generate_runtime_topology_md(&root);
        generated_checked.push(rel.to_string());
        match write_if_changed(&root.join(rel), &md, apply) {
            Ok(true) => changed_files.push(rel.to_string()),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }

    // 4. ER Overview & Clusters
    if !plan.er_services.is_empty() {
        let schemas = load_all_service_schemas(&root);
        let ov_rel = "docs/architecture/generated/er-overview.md";
        let ov_md = generate_er_overview_md(&schemas);
        generated_checked.push(ov_rel.to_string());
        match write_if_changed(&root.join(ov_rel), &ov_md, apply) {
            Ok(true) => changed_files.push(ov_rel.to_string()),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
        for spec in ER_CLUSTERS {
            if !plan.er_services.contains(spec.service) {
                continue;
            }
            if let Some(model) = schemas.get(spec.service) {
                let rel = format!("docs/architecture/generated/er/{}.md", spec.slug);
                let md = generate_er_cluster_doc(spec, model, max_tables);
                generated_checked.push(rel.clone());
                match write_if_changed(&root.join(&rel), &md, apply) {
                    Ok(true) => changed_files.push(rel),
                    Ok(false) => {}
                    Err(e) => errors.push(e),
                }
            }
        }
    }

    // 5. Formal State Machines (TLA+)
    if plan.state {
        match generate_formal_states_md(&root) {
            Ok(Some(md)) => {
                let rel = "docs/architecture/generated/formal-state-machines.md";
                generated_checked.push(rel.to_string());
                match write_if_changed(&root.join(rel), &md, apply) {
                    Ok(true) => changed_files.push(rel.to_string()),
                    Ok(false) => {}
                    Err(e) => errors.push(e),
                }
            }
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }

    // 6. Curated Drift & INDEX.md auto-status block
    let drift_statuses: Vec<DiagramDriftStatus> = if plan.drift {
        arch_index
            .as_ref()
            .map(|idx| evaluate_curated_drift(&root, idx))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if plan.index && !drift_statuses.is_empty() {
        match update_index_status_block(&root, &drift_statuses, apply) {
            Ok(true) => changed_files.push("docs/architecture/INDEX.md".to_string()),
            Ok(false) => {}
            Err(e) => errors.push(e),
        }
    }

    // 7. Mermaid & Hygiene Validation
    let validation_issues = if plan.validate {
        validate_all_arch_docs(&root)
    } else {
        Vec::new()
    };
    let validation_errors: Vec<&ValidationIssue> = validation_issues
        .iter()
        .filter(|i| i.severity == "error")
        .collect();

    let drift_flagged: Vec<&DiagramDriftStatus> = drift_statuses
        .iter()
        .filter(|s| s.status != "ok")
        .collect();
    let elapsed_ms = t0.elapsed().as_millis();

    let mode_label = if post_merge {
        "post-merge"
    } else if apply {
        "apply"
    } else if drift_only {
        "drift"
    } else {
        "check"
    };

    if want_json {
        let payload = json!({
            "schema_version": SCHEMA_VERSION,
            "mode": mode_label,
            "applied": apply,
            "elapsed_ms": elapsed_ms,
            "checked_generated": generated_checked,
            "changed_files": changed_files,
            "curated_drift": drift_statuses,
            "validation_issues": validation_issues,
            "errors": errors,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else if post_merge {
        if !changed_files.is_empty() || !drift_flagged.is_empty() || !validation_errors.is_empty() {
            println!(
                "[docs-sync] {} ({} ms): {} tệp tự sinh {} | {} sơ đồ vẽ tay cần rà | {} lỗi cú pháp.",
                post_merge_branch_note,
                elapsed_ms,
                changed_files.len(),
                if apply { "đã cập nhật" } else { "cần cập nhật" },
                drift_flagged.len(),
                validation_errors.len()
            );
            for d in &drift_flagged {
                println!(
                    "  - {} {} ({} commit): {}",
                    d.badge, d.id, d.commits_behind, d.file
                );
            }
        }
    } else {
        println!(
            "=== cogain-fast docs-sync ({mode_label}, {elapsed_ms} ms) ==="
        );
        println!(
            "Tệp tự sinh đã kiểm: {} | {} : {}",
            generated_checked.len(),
            if apply { "Đã cập nhật" } else { "Đang lệch đĩa" },
            changed_files.len()
        );
        for f in &changed_files {
            println!("  * {f}");
        }
        if !drift_statuses.is_empty() {
            println!(
                "Sơ đồ vẽ tay (docs/architecture/index.json): {} tổng | {} cần rà/lệch",
                drift_statuses.len(),
                drift_flagged.len()
            );
            for d in &drift_statuses {
                if drift_only || d.status != "ok" {
                    let detail = if !d.missing_covers.is_empty() {
                        format!(" [thiếu: {}]", d.missing_covers.join(", "))
                    } else if !d.touched_files.is_empty() {
                        format!(" [chạm: {}]", d.touched_files.join(", "))
                    } else {
                        String::new()
                    };
                    println!(
                        "  - {} `{}` ({} commit) -> `{}`{}",
                        d.badge, d.id, d.commits_behind, d.file, detail
                    );
                }
            }
        }
        if !validation_issues.is_empty() {
            println!(
                "Kiểm tra cú pháp Mermaid & vệ sinh tài liệu: {} lỗi, {} cảnh báo",
                validation_errors.len(),
                validation_issues.len() - validation_errors.len()
            );
            for iss in &validation_issues {
                println!(
                    "  [{}] {}:{} - {}",
                    iss.severity, iss.file, iss.line, iss.message
                );
            }
        } else if plan.validate {
            println!("Kiểm tra cú pháp Mermaid & vệ sinh tài liệu: 0 lỗi.");
        }
        for e in &errors {
            eprintln!("✖ {e}");
        }
    }

    if !errors.is_empty() || !validation_errors.is_empty() {
        return if post_merge { EXIT_OK } else { EXIT_FAIL };
    }
    if check && !apply && !post_merge && !changed_files.is_empty() {
        return EXIT_STALE;
    }
    EXIT_OK
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_snapshot_parser_uses_has_key_and_handles_owns_many() {
        let sample = r#"
            modelBuilder.Entity("HR.Data.Entities.HR.PayrollColumnTemplate", b =>
                {
                    b.Property<Guid>("Id")
                        .ValueGeneratedOnAdd();
                    b.Property<Guid>("OrganizationId")
                        .ValueGeneratedOnAdd();
                    b.Property<Guid?>("CreatedById");
                    b.HasKey("Id");
                    b.ToTable("payroll_column_template");
                });
            modelBuilder.Entity("HR.Data.Entities.HR.PayrollColumnTemplate", b =>
                {
                    b.OwnsOne("Shared.Dto.HR.Rules", "Rules", b1 =>
                        {
                            b1.OwnsMany("Shared.Dto.HR.MealTier", "MealTiers", b2 =>
                                {
                                    b2.Property<Guid>("Id").ValueGeneratedOnAdd();
                                    b2.Property<Guid>("OwnerId").ValueGeneratedOnAdd();
                                    b2.HasKey("Id");
                                    b2.ToTable("payroll_template_meal_rule", (string)null);
                                    b2.WithOwner().HasForeignKey("OwnerId");
                                });
                        });
                });
            modelBuilder.Entity("HR.Data.Entities.HR.PayrollItem", b =>
                {
                    b.Property<Guid>("Id").ValueGeneratedOnAdd();
                    b.Property<Guid>("TemplateId").ValueGeneratedOnAdd();
                    b.HasKey("Id");
                    b.ToTable("payroll_item");
                });
            modelBuilder.Entity("HR.Data.Entities.HR.PayrollItem", b =>
                {
                    b.HasOne("HR.Data.Entities.HR.PayrollColumnTemplate", "Template")
                        .WithMany("Items")
                        .HasForeignKey("TemplateId")
                        .OnDelete(DeleteBehavior.Cascade);
                });
        "#;

        let model = parse_model_snapshot("HR", sample);
        assert_eq!(model.physical_table_count, 3);
        assert_eq!(model.physical_fk_count, 2);
        let tpl = &model.entities["HR.Data.Entities.HR.PayrollColumnTemplate"];
        assert_eq!(tpl.pk_props, vec!["Id"]);
        assert_eq!(tpl.guid_id_props, vec!["OrganizationId"]);
        assert!(tpl.has_created_by_id);
        assert_eq!(model.non_fk_business_guid_id_count, 1);

        let (er, nodes, edges, _) = render_er_cluster_mermaid(&model, &["PayrollColumnTemplate"], 10);
        assert!(er.starts_with("erDiagram"));
        assert!(!er.contains("subgraph"));
        assert_eq!(nodes, 3);
        assert_eq!(edges, 2);
    }

    #[test]
    fn mermaid_validator_rejects_er_subgraph_c4_and_local_leaks() {
        let bad_md = r#"# Test
Xem .agent/tools/cogain-fast để chạy.

```mermaid
erDiagram
  subgraph DB1
    MD_WORK_ITEM { uuid id PK }
  end
```

```mermaid
C4Context
  Person(u, "User")
```

```mermaid
flowchart LR
  A[Label (chưa bọc ngoặc)] --> B["Tag <svc> bị nuốt"]
```
"#;
        let issues = validate_mermaid_and_hygiene_text("docs/architecture/test.md", bad_md);
        let msgs: Vec<&str> = issues.iter().map(|i| i.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains(".agent/")));
        assert!(msgs.iter().any(|m| m.contains("cogain-fast")));
        assert!(msgs.iter().any(|m| m.contains("erDiagram không hỗ trợ 'subgraph'")));
        assert!(msgs.iter().any(|m| m.contains("C4Context")));
        assert!(msgs.iter().any(|m| m.contains("bọc bằng ngoặc kép")));
        assert!(msgs.iter().any(|m| m.contains("thẻ góc '<tag>'")));
    }

    #[test]
    fn incremental_sync_plan_scopes_by_changed_files() {
        let only_css = vec!["frontend/bizdoc/src/index.css".to_string()];
        let p0 = SyncPlan::from_changed_files(&only_css, false, &[]);
        assert!(p0.is_empty());

        let only_proto = vec!["backend/src/BuildingBlocks/Contracts/Protos/erp_info.proto".to_string()];
        let p1 = SyncPlan::from_changed_files(&only_proto, false, &[]);
        assert!(p1.deps);
        assert!(!p1.fe_deps);
        assert!(p1.er_services.is_empty());

        let only_hr_snap = vec![
            "backend/src/Services/HR/HR.Migrations/Persistence/Migrations/AppDbContextModelSnapshot.cs".to_string(),
        ];
        let p2 = SyncPlan::from_changed_files(&only_hr_snap, false, &[]);
        assert!(p2.er_services.contains("HR"));
        assert_eq!(p2.er_services.len(), 1);
        assert!(!p2.deps);
    }
}

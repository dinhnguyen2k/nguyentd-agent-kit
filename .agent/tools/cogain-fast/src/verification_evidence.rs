use crate::common::{acquire_file_lock, lexically_normalize, now_ms};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

const PROOF_SCHEMA_VERSION: u32 = 1;
const MAX_PROOF_RECORDS: usize = 256;

/// Các loại bằng chứng kiểm chứng tách biệt hoàn toàn — không bao giờ trộn chung thành 1 cờ `passed: true`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckKind {
    /// Chẩn đoán cục bộ theo tệp (Warm LSP / native file check) — CẤM dùng để chứng nhận merge.
    FileDiagnostics,
    /// Kiểm tra kiểu toàn project (đủ 6 nhóm chẩn đoán compiler).
    ProjectTypes,
    /// Chứng nhận bundler (phân biệt rõ fast vs prod-parity và capability routes).
    Bundle { prod_parity: bool, routes: bool },
    /// Biên dịch target .NET kèm phạm vi dependency.
    BackendCompile,
    /// Bằng chứng chạy bộ kiểm thử (`dotnet test` / `vitest` / `cargo test` / `playwright test`).
    TestRun {
        #[serde(default)]
        command: String,
        #[serde(default)]
        exit_code: i32,
        #[serde(default)]
        total_tests: u64,
        #[serde(default)]
        test_tree_sha256: String,
    },
    /// Bằng chứng kiểm thử giao diện trực quan qua `ui-probe.cjs` (ảnh + `telemetry.json` + `session.webm`).
    UiProbe {
        #[serde(default)]
        exit_code: i32,
        #[serde(default)]
        hard_fails: u64,
        #[serde(default)]
        telemetry_path: String,
        #[serde(default)]
        video_sha256: String,
    },
    /// Bằng chứng mutation testing (`fastmut` / `cogain-mutate`) sẵn sàng cho Đợt 2.
    MutationRun {
        #[serde(default)]
        target_file: String,
        #[serde(default)]
        diff_lines: u64,
        #[serde(default)]
        killed: u64,
        #[serde(default)]
        survived: u64,
        #[serde(default)]
        compile_errors: u64,
        #[serde(default)]
        score_pct: u64,
    },
}

/// Trạng thái kết thúc chuẩn hóa — tách biệt hoàn toàn `Task completed` khỏi `Verification passed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalOutcome {
    Pending,
    Passed,
    Failed,
    Cancelled,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredCheck {
    pub kind: CheckKind,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofRecord {
    pub schema_version: u32,
    pub recorded_at_ms: u128,
    pub root: String,
    pub kind: CheckKind,
    pub target: String,
    pub outcome: TerminalOutcome,
    pub toolchain_digest: String,
    #[serde(default)]
    pub file_hashes: BTreeMap<String, String>,
    #[serde(default)]
    pub scope_prefixes: Vec<String>,
}

impl ProofRecord {
    pub fn passed(
        root: &Path,
        kind: CheckKind,
        target: impl Into<String>,
        toolchain_digest: impl Into<String>,
        file_hashes: BTreeMap<String, String>,
        scope_prefixes: Vec<String>,
    ) -> Self {
        let canon = fs::canonicalize(root).unwrap_or_else(|_| lexically_normalize(root));
        Self {
            schema_version: PROOF_SCHEMA_VERSION,
            recorded_at_ms: now_ms(),
            root: canon.to_string_lossy().replace('\\', "/"),
            kind,
            target: target.into(),
            outcome: TerminalOutcome::Passed,
            toolchain_digest: toolchain_digest.into(),
            file_hashes,
            scope_prefixes,
        }
    }
}

/// Quan hệ bao phủ có kiểu (`passed ⊒ required`):
/// - `FileDiagnostics` TUYỆT ĐỐI KHÔNG bao phủ `ProjectTypes` hoặc `Bundle`.
/// - `Bundle { prod_parity: false }` KHÔNG bao phủ `Bundle { prod_parity: true }`.
/// - `Bundle { routes: false }` KHÔNG bao phủ `Bundle { routes: true }`.
pub fn check_kind_satisfies(passed: &CheckKind, required: &CheckKind) -> bool {
    match (passed, required) {
        (CheckKind::FileDiagnostics, CheckKind::FileDiagnostics) => true,
        (CheckKind::ProjectTypes, CheckKind::FileDiagnostics | CheckKind::ProjectTypes) => true,
        (
            CheckKind::Bundle {
                prod_parity: gp,
                routes: gr,
            },
            CheckKind::Bundle {
                prod_parity: rp,
                routes: rr,
            },
        ) => (!*rp || *gp) && (!*rr || *gr),
        (CheckKind::BackendCompile, CheckKind::BackendCompile) => true,
        (
            CheckKind::TestRun {
                exit_code: pe,
                total_tests: pt,
                test_tree_sha256: psha,
                ..
            },
            CheckKind::TestRun {
                exit_code: re,
                total_tests: rt,
                test_tree_sha256: rsha,
                ..
            },
        ) => {
            *pe == 0
                && *pe == *re
                && *pt >= (*rt).max(1)
                && (rsha.trim().is_empty() || psha == rsha)
        }
        (
            CheckKind::UiProbe {
                exit_code: pe,
                hard_fails: ph,
                video_sha256: pv,
                ..
            },
            CheckKind::UiProbe {
                exit_code: re,
                hard_fails: rh,
                video_sha256: rv,
                ..
            },
        ) => {
            *pe == 0
                && *pe == *re
                && *ph <= *rh
                && !pv.trim().is_empty()
                && (rv.trim().is_empty() || pv == rv)
        }
        (
            CheckKind::MutationRun {
                score_pct: ps,
                target_file: pf,
                ..
            },
            CheckKind::MutationRun {
                score_pct: rs,
                target_file: rf,
                ..
            },
        ) => (rf.trim().is_empty() || pf == rf) && *ps >= *rs,
        _ => false,
    }
}

/// Công thức cốt lõi cho MR gate & stop-gate: `required_checks - valid_passed_checks`.
/// Trả về danh sách các yêu cầu CÒN THIẾU; chỉ đạt khi kết quả rỗng.
pub fn evaluate_missing_coverage(
    required: &[RequiredCheck],
    evidence: &[ProofRecord],
    expected_toolchain: Option<&str>,
) -> Vec<RequiredCheck> {
    required
        .iter()
        .filter(|req| {
            !evidence.iter().any(|ev| {
                ev.schema_version == PROOF_SCHEMA_VERSION
                    && ev.outcome == TerminalOutcome::Passed
                    && ev.target == req.target
                    && check_kind_satisfies(&ev.kind, &req.kind)
                    && expected_toolchain
                        .map(|tc| ev.toolchain_digest == tc)
                        .unwrap_or(true)
            })
        })
        .cloned()
        .collect()
}

/// Ranh giới toán học của `FileDiagnostics` / Warm LSP (5 phản ví dụ):
/// Chỉ tin nhánh file-level khi thay đổi cục bộ trong thân `.ts/.tsx` thuộc 1 app,
/// KHÔNG đổi export signature, KHÔNG chạm `.d.ts`, `tsconfig*`, `package.json`, `vite.config.*`,
/// `routeTree*`, `src/routes/**`, `frontend/shared/**`, hoặc CSS/style.
pub fn can_trust_file_diagnostics_only(
    changed_files: &[String],
    export_surface_changed: bool,
) -> bool {
    if export_surface_changed || changed_files.is_empty() {
        return false;
    }
    let mut apps = BTreeSet::new();
    for raw in changed_files {
        let f = raw.replace('\\', "/");
        let lower = f.to_ascii_lowercase();
        if !(lower.ends_with(".ts") || lower.ends_with(".tsx")) {
            return false;
        }
        if lower.ends_with(".d.ts")
            || lower.contains("routetree.gen.")
            || lower.contains("/routes/")
            || lower.starts_with("frontend/shared/")
            || lower.contains("tsconfig")
            || lower.ends_with("vite.config.ts")
            || lower.ends_with("package.json")
        {
            return false;
        }
        if let Some(rest) = f.strip_prefix("frontend/") {
            if let Some(app) = rest.split('/').next() {
                apps.insert(app.to_string());
            } else {
                return false;
            }
        } else {
            return false;
        }
    }
    apps.len() == 1
}

/// Tính SHA-256 nội dung tệp trên đĩa (dùng cho Proof Stamp bất biến theo nội dung, chống stale mtime/size).
pub fn sha256_file_hex(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(hex::encode(hasher.finalize()))
}

pub fn proof_ledger_path(root: &Path) -> std::path::PathBuf {
    root.join(".agent")
        .join("scratch")
        .join(".runtime")
        .join("verify-proofs.jsonl")
}

/// Xác định loại bằng chứng tối thiểu bắt buộc để chứng nhận 1 tệp mã nguồn.
pub fn required_check_for_file(rel_path: &str) -> CheckKind {
    let norm = rel_path.replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    if lower.ends_with(".cs") {
        return CheckKind::BackendCompile;
    }
    if lower.ends_with(".css")
        || lower.ends_with(".scss")
        || lower.ends_with("vite.config.ts")
        || lower.ends_with("package.json")
    {
        return CheckKind::Bundle {
            prod_parity: false,
            routes: false,
        };
    }
    if can_trust_file_diagnostics_only(std::slice::from_ref(&norm), false) {
        CheckKind::FileDiagnostics
    } else if lower.starts_with("frontend/") {
        CheckKind::ProjectTypes
    } else {
        CheckKind::FileDiagnostics
    }
}

/// Tính SHA-256 cho các tệp đang thay đổi trong git working tree thuộc danh sách `prefixes`.
/// Giúp `check-fe` và `build-be` ghi SHA-256 thật vào `ProofRecord.file_hashes` thay vì map rỗng.
pub fn compute_git_dirty_hashes_under_prefixes(
    root: &Path,
    prefixes: &[String],
) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if prefixes.is_empty() {
        return map;
    }
    let out = Command::new("git")
        .args(["status", "--porcelain", "-uall"])
        .current_dir(root)
        .output();
    let Ok(out) = out else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut matched = Vec::new();
    for line in stdout.lines() {
        if line.len() < 4 {
            continue;
        }
        let raw = line[3..].trim();
        let rel = raw
            .rsplit_once(" -> ")
            .map(|(_, dst)| dst)
            .unwrap_or(raw)
            .trim_matches('"')
            .replace('\\', "/");
        if prefixes.iter().any(|p| rel.starts_with(p)) {
            matched.push(rel);
        }
    }
    for rel in matched {
        if let Some(h) = sha256_file_hex(&root.join(&rel)) {
            map.insert(rel, h);
        }
    }
    map
}

/// Ghi 1 ProofRecord đã xác thực vào sổ bằng chứng dưới khóa `flock` (chống mất bản ghi khi chạy song song).
pub fn append_proof_record(root: &Path, record: &ProofRecord) -> Result<(), String> {
    if record.outcome != TerminalOutcome::Passed {
        return Ok(());
    }
    let path = proof_ledger_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
    }
    let lock_path = path.with_extension("jsonl.lock");
    let _lock = acquire_file_lock(&lock_path, 3_000, 15_000)
        .map_err(|e| format!("acquire proof ledger lock: {e}"))?;

    let line = serde_json::to_string(record).map_err(|e| format!("serialize proof: {e}"))?;
    let mut existing: Vec<String> = fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|s| s.to_string())
        .collect();
    existing.push(line);
    if existing.len() > MAX_PROOF_RECORDS {
        let drop_n = existing.len() - MAX_PROOF_RECORDS;
        existing.drain(0..drop_n);
    }
    let tmp = path.with_extension(format!(
        "jsonl.tmp.{}.{}",
        std::process::id(),
        now_ms()
    ));
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("open tmp proof: {e}"))?;
        for l in &existing {
            writeln!(f, "{l}").map_err(|e| format!("write proof: {e}"))?;
        }
    }
    fs::rename(&tmp, &path).map_err(|e| format!("rename proof: {e}"))
}

pub fn load_proof_records(root: &Path) -> Vec<ProofRecord> {
    let path = proof_ledger_path(root);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let canon = fs::canonicalize(root)
        .unwrap_or_else(|_| lexically_normalize(root))
        .to_string_lossy()
        .replace('\\', "/");
    raw.lines()
        .filter_map(|l| serde_json::from_str::<ProofRecord>(l).ok())
        .filter(|r| r.schema_version == PROOF_SCHEMA_VERSION && r.root == canon)
        .collect()
}

/// Kiểm tra xem tệp `rel_path` hiện tại trên đĩa đã có bằng chứng `Passed` khớp chính xác SHA-256 nội dung
/// (chống tuyệt đối sửa thêm 1 byte sau khi check xanh, và miễn nhiễm mọi lỗi parse `toolResult` / background task).
pub fn file_verified_by_proof_ledger(root: &Path, rel_path: &str, min_ts_ms: u128) -> bool {
    let norm_rel = rel_path.replace('\\', "/");
    let abs = root.join(&norm_rel);
    let Some(current_sha) = sha256_file_hex(&abs) else {
        return false;
    };
    let current_mtime_ms: Option<u128> = fs::metadata(&abs)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis());

    let required_kind = required_check_for_file(&norm_rel);
    let records = load_proof_records(root);
    for rec in records.iter().rev() {
        if rec.outcome != TerminalOutcome::Passed || rec.recorded_at_ms < min_ts_ms {
            continue;
        }
        // Bảo đảm quan hệ bao phủ có kiểu (ví dụ FileDiagnostics KHÔNG được chứng nhận cho frontend/shared/** hay vite.config.ts)
        let kind_ok = check_kind_satisfies(&rec.kind, &required_kind)
            || (matches!(required_kind, CheckKind::BackendCompile)
                && matches!(rec.kind, CheckKind::FileDiagnostics)
                && rec.file_hashes.contains_key(&norm_rel));
        if !kind_ok {
            continue;
        }
        // 1. Khớp chính xác content hash của chính file -> chứng minh mạnh nhất (kể cả cùng mtime/size).
        if let Some(proof_sha) = rec.file_hashes.get(&norm_rel) {
            if proof_sha == &current_sha {
                return true;
            }
            // File đã bị sửa khác nội dung so với lúc chứng nhận này -> không tin bản ghi này.
            continue;
        }
        // 2. Bằng chứng mức project (ProjectTypes / Bundle / BackendCompile) phủ prefix và file không mới hơn proof.
        let is_project_proof = matches!(
            rec.kind,
            CheckKind::ProjectTypes | CheckKind::Bundle { .. } | CheckKind::BackendCompile
        );
        if is_project_proof
            && rec.scope_prefixes.iter().any(|p| norm_rel.starts_with(p))
            && current_mtime_ms.is_some_and(|mt| mt <= rec.recorded_at_ms)
        {
            return true;
        }
    }
    false
}

/// Tạo map SHA-256 cho danh sách đường dẫn tương đối thuộc repo.
pub fn compute_file_hashes(root: &Path, rel_paths: &[String]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for rel in rel_paths {
        let norm = rel.replace('\\', "/");
        if let Some(h) = sha256_file_hex(&root.join(&norm)) {
            map.insert(norm, h);
        }
    }
    map
}

/// Tính SHA-256 ổn định của các tệp test hiện có (hoặc lệnh test) làm dấu vết `test_tree_sha256`.
#[cfg(test)]
pub fn compute_test_tree_sha256(root: &Path, command: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(command.trim().as_bytes());
    let mut paths = Vec::new();
    for sub in ["backend/tests", "frontend"] {
        let base = root.join(sub);
        if base.is_dir() {
            for ent in ignore::WalkBuilder::new(&base)
                .standard_filters(false)
                .filter_entry(|e| {
                    !matches!(
                        e.file_name().to_str(),
                        Some("node_modules" | "bin" | "obj" | "dist" | "TestResults" | ".git")
                    )
                })
                .build()
                .flatten()
            {
                let p = ent.path();
                if !p.is_file() {
                    continue;
                }
                let s = p.to_string_lossy();
                if sub == "backend/tests"
                    || s.ends_with(".test.ts")
                    || s.ends_with(".test.tsx")
                    || s.ends_with(".spec.ts")
                    || s.ends_with(".spec.tsx")
                    || s.contains("/__tests__/")
                {
                    if let Ok(rel) = p.strip_prefix(root) {
                        paths.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
    }
    paths.sort();
    for rel in paths.into_iter().take(500) {
        hasher.update(b"\n");
        hasher.update(rel.as_bytes());
        if let Ok(md) = fs::metadata(root.join(&rel)) {
            hasher.update(format!(":{}", md.len()).as_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

/// Ghi nhận bằng chứng `TestRun` vào `verify-proofs.jsonl`.
#[cfg(test)]
pub fn record_test_run_proof(
    root: &Path,
    command: &str,
    exit_code: i32,
    total_tests: u64,
    target: &str,
) -> Result<(), String> {
    if exit_code != 0 || total_tests == 0 {
        return Ok(());
    }
    let tree_sha = compute_test_tree_sha256(root, command);
    let rec = ProofRecord::passed(
        root,
        CheckKind::TestRun {
            command: command.trim().to_string(),
            exit_code,
            total_tests,
            test_tree_sha256: tree_sha,
        },
        target,
        "cogain-test-run",
        BTreeMap::new(),
        vec![],
    );
    append_proof_record(root, &rec)
}

fn is_valid_png_file(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() < 24 {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    bytes.len() >= 24 && bytes[0..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
}

fn resolve_safe_evidence_asset(
    root: &Path,
    base_dir: Option<&Path>,
    raw_rel: &str,
) -> Result<std::path::PathBuf, String> {
    let norm = raw_rel.trim().replace('\\', "/");
    if norm.is_empty() || norm.starts_with('/') || norm.contains("..") {
        return Err(format!("Đường dẫn bằng chứng UI không hợp lệ: '{raw_rel}'"));
    }
    let cand = if norm.starts_with(".agent/") {
        root.join(&norm)
    } else if let Some(b) = base_dir {
        b.join(&norm)
    } else {
        root.join(&norm)
    };
    let meta = fs::symlink_metadata(&cand)
        .map_err(|_| format!("Không tìm thấy tệp bằng chứng UI: '{raw_rel}'"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("Bằng chứng UI không được là symlink: '{raw_rel}'"));
    }
    Ok(cand)
}

fn load_ui_probe_policy(root: &Path) -> (Vec<String>, Vec<String>) {
    let default_fatal = vec![
        "Maximum update depth exceeded",
        "Hydration failed",
        "Cannot update a component",
        "Invalid hook call",
        "ErrorBoundary",
        "DialogTitle",
        "Uncaught",
    ]
    .into_iter()
    .map(String::from)
    .collect::<Vec<_>>();
    let policy_path = root.join(".agent/contracts/ui-probe-policy.json");
    let Ok(raw) = fs::read_to_string(&policy_path) else {
        return (default_fatal, Vec::new());
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (default_fatal, Vec::new());
    };
    let to_list = |k: &str| -> Vec<String> {
        val.get(k)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };
    let fatal = to_list("fatalConsolePatterns");
    let allowed = to_list("allowedConsolePatterns");
    (if fatal.is_empty() { default_fatal } else { fatal }, allowed)
}

pub fn run_proof(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast proof - Single Proof Producer cho UiProbe & MutationRun

Cách dùng:
  cogain-fast proof record-ui --telemetry <path> [--root <dir>]
  cogain-fast proof record-mutation --json <path> [--root <dir>]"
        );
        return crate::common::EXIT_OK;
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    let flag_val = |k: &str| rest.windows(2).find(|w| w[0] == k).map(|w| w[1].as_str());
    let root = match crate::common::resolve_target_root(flag_val("--root")) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("✖ {m}");
            return c;
        }
    };
    match sub {
        "record-ui" => {
            let Some(tel) = flag_val("--telemetry") else {
                eprintln!("✖ Thiếu --telemetry <path>");
                return crate::common::EXIT_INVALID_ARGS;
            };
            match validate_ui_probe_evidence(&root, &[tel.to_string()]) {
                Ok(proofs) => {
                    let count = proofs.len();
                    for p in proofs {
                        if let Err(e) = append_proof_record(&root, &p) {
                            eprintln!("✖ Ghi ProofLedger thất bại: {e}");
                            return crate::common::EXIT_FAIL;
                        }
                    }
                    println!("✓ Đã ghi {count} UiProbe proof từ '{tel}'.");
                    crate::common::EXIT_OK
                }
                Err(errs) => {
                    eprintln!("[ui-probe-proof-rejected] {}", errs.join("; "));
                    crate::common::EXIT_FAIL
                }
            }
        }
        "record-mutation" => {
            let Some(jp) = flag_val("--json") else {
                eprintln!("✖ Thiếu --json <path>");
                return crate::common::EXIT_INVALID_ARGS;
            };
            let abs = if Path::new(jp).is_absolute() {
                Path::new(jp).to_path_buf()
            } else {
                root.join(jp)
            };
            let Ok(raw) = fs::read_to_string(&abs) else {
                eprintln!("✖ Không đọc được JSON mutation: {}", abs.display());
                return crate::common::EXIT_FAIL;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                eprintln!("✖ JSON mutation không hợp lệ: {}", abs.display());
                return crate::common::EXIT_FAIL;
            };
            let target_file = val.get("target_file").and_then(|v| v.as_str()).unwrap_or(jp).to_string();
            let diff_lines = val.get("diff_lines").and_then(|v| v.as_u64()).unwrap_or(0);
            let killed = val.get("killed").and_then(|v| v.as_u64()).unwrap_or(0);
            let survived = val.get("survived").and_then(|v| v.as_u64()).unwrap_or(0);
            let compile_errors = val.get("compile_errors").and_then(|v| v.as_u64()).unwrap_or(0);
            let score_pct = val
                .get("mutation_score")
                .and_then(|v| v.as_f64())
                .map(|s| s.round() as u64)
                .unwrap_or_else(|| {
                    let denom = killed + survived;
                    if denom == 0 { 0 } else { (killed * 100) / denom }
                });
            let rec = ProofRecord::passed(
                &root,
                CheckKind::MutationRun {
                    target_file: target_file.clone(),
                    diff_lines,
                    killed,
                    survived,
                    compile_errors,
                    score_pct,
                },
                target_file,
                "cogain-mutate",
                BTreeMap::new(),
                vec![],
            );
            if let Err(e) = append_proof_record(&root, &rec) {
                eprintln!("✖ Ghi ProofLedger thất bại: {e}");
                return crate::common::EXIT_FAIL;
            }
            println!("✓ Đã ghi MutationRun proof (score={score_pct}%, killed={killed}, survived={survived}).");
            crate::common::EXIT_OK
        }
        other => {
            eprintln!("✖ Subcommand proof không hợp lệ: '{other}'. Cần: record-ui | record-mutation.");
            crate::common::EXIT_INVALID_ARGS
        }
    }
}

/// Kiểm tra nhanh `telemetry.json` (từ `ui-probe.cjs`) hoặc JSON evidence trong `.agent/reports/ui-evidence/`.
/// Khi hợp lệ, trả danh sách `ProofRecord` kiểu `UiProbe` tương ứng.
pub fn validate_ui_probe_evidence(
    root: &Path,
    paths: &[String],
) -> Result<Vec<ProofRecord>, Vec<String>> {
    if paths.is_empty() {
        return Err(vec![
            "Thiếu tệp telemetry.json / bằng chứng UI trong .agent/reports/ui-evidence/."
                .to_string(),
        ]);
    }
    let mut errors = Vec::new();
    let mut proofs = Vec::new();

    for raw in paths {
        let mut file_errors: Vec<String> = Vec::new();
        let abs = if Path::new(raw).is_absolute() {
            Path::new(raw).to_path_buf()
        } else {
            root.join(raw)
        };
        let Ok(txt) = fs::read_to_string(&abs) else {
            errors.push(format!("Không đọc được tệp bằng chứng UI '{raw}'"));
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
            errors.push(format!("JSON bằng chứng UI không hợp lệ '{raw}'"));
            continue;
        };
        let Some(obj) = val.as_object() else {
            errors.push(format!("Bằng chứng UI '{raw}' phải là JSON object"));
            continue;
        };

        // Plan file (nếu còn sót) chỉ kiểm tối thiểu, không tính là telemetry đạt
        if obj.get("kind").and_then(|v| v.as_str()) == Some("plan") {
            continue;
        }

        let status = obj
            .get("status")
            .or_else(|| obj.get("verdict"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(status.as_str(), "fail" | "failed" | "error" | "blocked") {
            file_errors.push(format!("Bằng chứng UI '{raw}' báo status='{status}'"));
        }

        // Support BOTH array form (ui-probe.cjs emits `hardFails: [...]`) and integer form
        let hard_fails = obj
            .get("hard_fails")
            .or_else(|| obj.get("hardFails"))
            .map(|v| {
                if let Some(arr) = v.as_array() {
                    arr.len() as u64
                } else {
                    v.as_u64().unwrap_or(0)
                }
            })
            .unwrap_or(0);
        if hard_fails > 0 {
            file_errors.push(format!("Bằng chứng UI '{raw}' có hard_fails={hard_fails}"));
        }

        let count_field = |v: Option<&serde_json::Value>| -> u64 {
            match v {
                Some(x) => {
                    if let Some(a) = x.as_array() {
                        a.len() as u64
                    } else {
                        x.as_u64().unwrap_or(0)
                    }
                }
                None => 0,
            }
        };

        let (fatal_patterns, allowed_patterns) = load_ui_probe_policy(root);
        let console_errs = count_field(
            obj.get("console_errors")
                .or_else(|| val.pointer("/consoleCounts/error"))
                .or_else(|| val.pointer("/runtime/consoleErrors")),
        );
        let mut fatal_console_hits = 0u64;
        if let Some(arr) = val.pointer("/runtime/consoleErrors").and_then(|v| v.as_array()) {
            for entry in arr {
                let msg = entry.as_str().unwrap_or("");
                let allowed = allowed_patterns.iter().any(|p| msg.contains(p));
                if !allowed && fatal_patterns.iter().any(|p| msg.contains(p)) {
                    fatal_console_hits += 1;
                    file_errors.push(format!(
                        "Bằng chứng UI '{raw}' có fatal_console_error khớp policy: '{}'",
                        msg.chars().take(120).collect::<String>()
                    ));
                }
            }
        }
        if console_errs > 0 && fatal_console_hits == 0 {
            let has_console_array = val
                .pointer("/runtime/consoleErrors")
                .and_then(|v| v.as_array())
                .is_some();
            if !has_console_array {
                file_errors.push(format!(
                    "Bằng chứng UI '{raw}' có console_errors={console_errs}"
                ));
            }
        }

        let page_errs = count_field(
            obj.get("page_errors")
                .or_else(|| val.pointer("/consoleCounts/pageerror"))
                .or_else(|| val.pointer("/runtime/pageErrors")),
        );
        if page_errs > 0 {
            file_errors.push(format!("Bằng chứng UI '{raw}' có page_errors={page_errs}"));
        }

        let http_errs = count_field(val.pointer("/runtime/httpErrors"));
        if http_errs > 0 {
            file_errors.push(format!("Bằng chứng UI '{raw}' có http_errors={http_errs}"));
        }

        let failed_reqs = count_field(
            obj.get("failed_requests")
                .or_else(|| val.pointer("/runtime/requestFailures")),
        );
        if failed_reqs > 0 {
            file_errors.push(format!(
                "Bằng chứng UI '{raw}' có failed_requests={failed_reqs}"
            ));
        }

        // Kiểm tra ít nhất 1 ảnh PNG hợp lệ (captures[], screenshots[], hoặc viewports.*.screenshot)
        let mut png_ok = false;
        let base_dir = abs.parent();
        for arr_key in ["screenshots", "captures"] {
            if let Some(arr) = obj.get(arr_key).and_then(|v| v.as_array()) {
                for item in arr {
                    let spath = item
                        .as_str()
                        .or_else(|| item.get("path").and_then(|v| v.as_str()))
                        .or_else(|| item.get("screenshot").and_then(|v| v.as_str()))
                        .unwrap_or("");
                    if spath.is_empty() {
                        continue;
                    }
                    match resolve_safe_evidence_asset(root, base_dir, spath) {
                        Ok(p) if is_valid_png_file(&p) => png_ok = true,
                        Ok(_) => file_errors.push(format!("Ảnh PNG hỏng hoặc không hợp lệ: '{spath}'")),
                        Err(e) => file_errors.push(e),
                    }
                }
            }
        }
        if !png_ok {
            if let Some(vps) = obj.get("viewports").and_then(|v| v.as_object()) {
                for vp in vps.values() {
                    if let Some(spath) = vp.get("screenshot").and_then(|v| v.as_str()) {
                        match resolve_safe_evidence_asset(root, base_dir, spath) {
                            Ok(p) if is_valid_png_file(&p) => png_ok = true,
                            Ok(_) => file_errors.push(format!("Ảnh PNG hỏng hoặc không hợp lệ: '{spath}'")),
                            Err(e) => file_errors.push(e),
                        }
                    }
                }
            }
        }
        if !png_ok {
            file_errors.push(format!(
                "Bằng chứng UI '{raw}' chưa có ảnh chụp màn hình PNG hợp lệ"
            ));
        }

        // Video đối soát (.webm)
        let vid_rel = obj
            .get("video")
            .and_then(|v| v.as_str())
            .or_else(|| val.pointer("/video/path").and_then(|v| v.as_str()))
            .or_else(|| obj.get("video_path").and_then(|v| v.as_str()))
            .unwrap_or("");
        let mut vid_sha = obj
            .get("video_sha256")
            .and_then(|v| v.as_str())
            .or_else(|| val.pointer("/video/sha256").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();
        if vid_rel.is_empty() {
            file_errors.push(format!(
                "Bằng chứng UI '{raw}' thiếu video đối soát (.webm)"
            ));
        } else {
            match resolve_safe_evidence_asset(root, base_dir, vid_rel) {
                Ok(vp) => {
                    let actual_sha = sha256_file_hex(&vp).unwrap_or_default();
                    if actual_sha.is_empty() {
                        file_errors.push(format!("Video UI rỗng hoặc không đọc được: '{vid_rel}'"));
                    } else if !vid_sha.is_empty() && vid_sha != actual_sha {
                        file_errors.push(format!(
                            "SHA-256 video UI không khớp cho '{vid_rel}' (expected {vid_sha}, got {actual_sha})"
                        ));
                    } else if vid_sha.is_empty() {
                        vid_sha = actual_sha;
                    }
                }
                Err(e) => file_errors.push(e),
            }
        }

        let rel_telemetry = crate::common::to_posix_rel(root, &abs);
        let exit_code = obj
            .get("exit_code")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        if exit_code != 0 {
            file_errors.push(format!(
                "Bằng chứng UI '{raw}' có exit_code={exit_code}"
            ));
        }
        if file_errors.is_empty() {
            proofs.push(ProofRecord::passed(
                root,
                CheckKind::UiProbe {
                    exit_code,
                    hard_fails,
                    telemetry_path: rel_telemetry.clone(),
                    video_sha256: vid_sha,
                },
                rel_telemetry,
                "cogain-ui-probe",
                BTreeMap::new(),
                vec![],
            ));
        } else {
            errors.extend(file_errors);
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    if proofs.is_empty() {
        return Err(vec![
            "Không tìm thấy bản ghi telemetry.json hợp lệ trong .agent/reports/ui-evidence/."
                .to_string(),
        ]);
    }
    Ok(proofs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_tmp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cogain-ev-test-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn inv_file_diagnostics_never_satisfies_project_or_bundle_merge_gate() {
        assert!(!check_kind_satisfies(
            &CheckKind::FileDiagnostics,
            &CheckKind::ProjectTypes
        ));
        assert!(!check_kind_satisfies(
            &CheckKind::FileDiagnostics,
            &CheckKind::Bundle {
                prod_parity: false,
                routes: false
            }
        ));
        assert!(check_kind_satisfies(
            &CheckKind::ProjectTypes,
            &CheckKind::FileDiagnostics
        ));
    }

    #[test]
    fn inv_bundle_monotonic_prod_parity_and_routes() {
        let fast_no_routes = CheckKind::Bundle {
            prod_parity: false,
            routes: false,
        };
        let fast_with_routes = CheckKind::Bundle {
            prod_parity: false,
            routes: true,
        };
        let prod_with_routes = CheckKind::Bundle {
            prod_parity: true,
            routes: true,
        };
        assert!(!check_kind_satisfies(&fast_no_routes, &fast_with_routes));
        assert!(!check_kind_satisfies(&fast_with_routes, &prod_with_routes));
        assert!(check_kind_satisfies(&prod_with_routes, &fast_with_routes));
        assert!(check_kind_satisfies(&prod_with_routes, &fast_no_routes));
    }

    #[test]
    fn inv_evaluate_missing_coverage_rejects_non_passed_and_wrong_toolchain() {
        let tmp = unique_tmp_dir("cov");
        let req = vec![
            RequiredCheck {
                kind: CheckKind::ProjectTypes,
                target: "hrm".into(),
            },
            RequiredCheck {
                kind: CheckKind::Bundle {
                    prod_parity: true,
                    routes: true,
                },
                target: "hrm".into(),
            },
        ];
        let mut p1 = ProofRecord::passed(
            &tmp,
            CheckKind::ProjectTypes,
            "hrm",
            "tc-v1",
            BTreeMap::new(),
            vec![],
        );
        let mut p2 = ProofRecord::passed(
            &tmp,
            CheckKind::Bundle {
                prod_parity: true,
                routes: true,
            },
            "hrm",
            "tc-v1",
            BTreeMap::new(),
            vec![],
        );
        p2.outcome = TerminalOutcome::Cancelled;
        assert_eq!(
            evaluate_missing_coverage(&req, &[p1.clone(), p2.clone()], Some("tc-v1")).len(),
            1
        );
        p2.outcome = TerminalOutcome::Passed;
        assert!(evaluate_missing_coverage(&req, &[p1.clone(), p2.clone()], Some("tc-v1")).is_empty());
        assert_eq!(
            evaluate_missing_coverage(&req, &[p1.clone(), p2], Some("tc-v2")).len(),
            2
        );
        p1.schema_version = 999;
        assert_eq!(
            evaluate_missing_coverage(&req, &[p1], Some("tc-v1")).len(),
            2
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inv_proof_ledger_detects_one_byte_post_proof_edit_even_same_size() {
        let tmp = unique_tmp_dir("sha256");
        let rel = "frontend/hrm/src/demo.ts";
        let abs = tmp.join(rel);
        fs::create_dir_all(abs.parent().unwrap()).unwrap();
        fs::write(&abs, "export const x = 1;\n").unwrap();

        let hashes = compute_file_hashes(&tmp, &[rel.to_string()]);
        let rec = ProofRecord::passed(
            &tmp,
            CheckKind::FileDiagnostics,
            "hrm",
            "tc-1",
            hashes,
            vec!["frontend/hrm/".to_string()],
        );
        let ts = rec.recorded_at_ms;
        append_proof_record(&tmp, &rec).unwrap();
        assert!(file_verified_by_proof_ledger(&tmp, rel, ts));

        // Sửa đúng 1 byte (cùng độ dài file!) -> proof cũ PHẢI bị vô hiệu hóa ngay lập tức
        fs::write(&abs, "export const x = 2;\n").unwrap();
        assert!(!file_verified_by_proof_ledger(&tmp, rel, ts));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inv_warm_lsp_boundary_truth_table_blocks_all_five_counterexamples() {
        assert!(can_trust_file_diagnostics_only(
            &["frontend/hrm/src/components/foo.tsx".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/hrm/src/lib/foo.ts".into()],
            true
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/hrm/src/types/global.d.ts".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/hrm/src/routeTree.gen.ts".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/hrm/tsconfig.app.json".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/hrm/src/routes/_app/index.tsx".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/hrm/src/index.css".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &["frontend/shared/lib/auth-util.ts".into()],
            false
        ));
        assert!(!can_trust_file_diagnostics_only(
            &[
                "frontend/hrm/src/a.ts".into(),
                "frontend/bizdoc/src/b.ts".into()
            ],
            false
        ));
    }

    #[test]
    fn inv_append_proof_record_is_locked_zero_lost_updates() {
        let tmp = unique_tmp_dir("concurrent-proof");
        std::thread::scope(|s| {
            for t in 0..8usize {
                let root = &tmp;
                s.spawn(move || {
                    for k in 0..20usize {
                        let rec = ProofRecord::passed(
                            root,
                            CheckKind::ProjectTypes,
                            format!("app-{t}-{k}"),
                            "tc-lock",
                            BTreeMap::new(),
                            vec![],
                        );
                        append_proof_record(root, &rec).unwrap();
                    }
                });
            }
        });
        let loaded = load_proof_records(&tmp);
        assert_eq!(loaded.len(), 160, "Concurrent locked proof writes must lose 0 records");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inv_file_diagnostics_cannot_verify_shared_file_via_ledger() {
        let tmp = unique_tmp_dir("shared-guard");
        let rel = "frontend/shared/lib/date-key.ts";
        let abs = tmp.join(rel);
        fs::create_dir_all(abs.parent().unwrap()).unwrap();
        fs::write(&abs, "export const x = 1;\n").unwrap();
        let hashes = compute_file_hashes(&tmp, &[rel.to_string()]);
        let file_only = ProofRecord::passed(
            &tmp,
            CheckKind::FileDiagnostics,
            "shared",
            "tc-1",
            hashes.clone(),
            vec!["frontend/shared/".to_string()],
        );
        let ts = file_only.recorded_at_ms;
        append_proof_record(&tmp, &file_only).unwrap();
        assert!(
            !file_verified_by_proof_ledger(&tmp, rel, ts),
            "FileDiagnostics must NOT certify frontend/shared/** files"
        );
        let proj = ProofRecord::passed(
            &tmp,
            CheckKind::ProjectTypes,
            "shared",
            "tc-1",
            hashes,
            vec!["frontend/shared/".to_string()],
        );
        append_proof_record(&tmp, &proj).unwrap();
        assert!(file_verified_by_proof_ledger(&tmp, rel, ts));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inv_test_run_and_ui_probe_proof_records_and_telemetry_validation() {
        let tmp = unique_tmp_dir("ui-probe-proof");
        let ev_dir = tmp.join(".agent/reports/ui-evidence/demo");
        fs::create_dir_all(&ev_dir).unwrap();

        let png = ev_dir.join("desktop.png");
        let mut png_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png_bytes.extend_from_slice(&[0u8; 32]);
        fs::write(&png, &png_bytes).unwrap();

        let webm = ev_dir.join("session.webm");
        fs::write(&webm, b"\x1a\x45\xdf\xa3demo-webm-payload").unwrap();
        let vid_sha = sha256_file_hex(&webm).unwrap();

        let tel_rel = ".agent/reports/ui-evidence/demo/telemetry.json";
        fs::write(
            tmp.join(tel_rel),
            serde_json::json!({
                "status": "ok",
                "exit_code": 0,
                "hard_fails": 0,
                "console_errors": 0,
                "page_errors": 0,
                "failed_requests": 0,
                "screenshots": ["desktop.png"],
                "video": { "path": "session.webm", "sha256": vid_sha }
            })
            .to_string(),
        )
        .unwrap();

        let proofs = validate_ui_probe_evidence(&tmp, &[tel_rel.to_string()]).unwrap();
        assert_eq!(proofs.len(), 1);
        append_proof_record(&tmp, &proofs[0]).unwrap();
        record_test_run_proof(&tmp, "dotnet test --filter LeaveTests", 0, 12, "HR.UnitTests").unwrap();

        let loaded = load_proof_records(&tmp);
        assert_eq!(loaded.len(), 2);
        assert!(check_kind_satisfies(
            &loaded[0].kind,
            &CheckKind::UiProbe {
                exit_code: 0,
                hard_fails: 0,
                telemetry_path: tel_rel.to_string(),
                video_sha256: String::new(),
            }
        ));
        assert!(check_kind_satisfies(
            &loaded[1].kind,
            &CheckKind::TestRun {
                command: String::new(),
                exit_code: 0,
                total_tests: 1,
                test_tree_sha256: String::new(),
            }
        ));
        // 0 tests executed must NOT satisfy TestRun
        assert!(!check_kind_satisfies(
            &CheckKind::TestRun {
                command: "dotnet test".into(),
                exit_code: 0,
                total_tests: 0,
                test_tree_sha256: "abc".into(),
            },
            &CheckKind::TestRun {
                command: "dotnet test".into(),
                exit_code: 0,
                total_tests: 1,
                test_tree_sha256: String::new(),
            }
        ));

        // Corrupt hard_fails -> rejected
        fs::write(
            tmp.join(tel_rel),
            serde_json::json!({
                "status": "ok",
                "exit_code": 0,
                "hard_fails": 1,
                "screenshots": ["desktop.png"],
                "video": { "path": "session.webm" }
            })
            .to_string(),
        )
        .unwrap();
        assert!(validate_ui_probe_evidence(&tmp, &[tel_rel.to_string()]).is_err());

        // Array-form `hardFails` (actual ui-probe.cjs schema) with 1 entry -> MUST reject
        fs::write(
            tmp.join(tel_rel),
            serde_json::json!({
                "verdict": "PASS",
                "exit_code": 0,
                "hardFails": [{ "code": "contrast_fail" }],
                "screenshots": ["desktop.png"],
                "video": { "path": "session.webm" }
            })
            .to_string(),
        )
        .unwrap();
        let arr_err = validate_ui_probe_evidence(&tmp, &[tel_rel.to_string()]);
        assert!(arr_err.is_err(), "non-empty hardFails array must reject");
        assert!(arr_err.unwrap_err().iter().any(|e| e.contains("hard_fails=1")));

        // 1 bad file + 1 valid file: valid file still isolates its own error check without leaking into bad file
        let bad_rel = ".agent/reports/ui-evidence/bad-telemetry.json";
        fs::write(tmp.join(bad_rel), "{not-json").unwrap();
        fs::write(
            tmp.join(tel_rel),
            serde_json::json!({
                "verdict": "PASS",
                "exit_code": 0,
                "hardFails": [],
                "viewports": { "1440x900": { "screenshot": "desktop.png" } },
                "video": { "path": "session.webm" }
            })
            .to_string(),
        )
        .unwrap();
        let mixed = validate_ui_probe_evidence(&tmp, &[bad_rel.to_string(), tel_rel.to_string()]);
        assert!(mixed.is_err());
        let mixed_errs = mixed.unwrap_err();
        assert_eq!(mixed_errs.len(), 1, "only the broken file should error, got: {mixed_errs:?}");
        assert!(mixed_errs[0].contains("bad-telemetry.json"));

        // Fatal console error matching ui-probe-policy.json -> MUST reject
        fs::write(
            tmp.join(tel_rel),
            serde_json::json!({
                "verdict": "PASS",
                "exit_code": 0,
                "hardFails": [],
                "runtime": { "consoleErrors": ["Error: Maximum update depth exceeded in CustomSelect"] },
                "viewports": { "1440x900": { "screenshot": "desktop.png" } },
                "video": { "path": "session.webm" }
            })
            .to_string(),
        )
        .unwrap();
        let fatal_err = validate_ui_probe_evidence(&tmp, &[tel_rel.to_string()]);
        assert!(fatal_err.is_err(), "fatal console error matching policy must reject");
        assert!(fatal_err.unwrap_err().iter().any(|e| e.contains("fatal_console_error")));

        let _ = fs::remove_dir_all(&tmp);
    }
}

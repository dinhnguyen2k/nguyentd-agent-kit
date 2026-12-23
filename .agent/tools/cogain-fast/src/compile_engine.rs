use crate::common::{
    acquire_file_lock, lexically_normalize, now_ms, resolve_target_root, sha256_hex, to_posix_rel,
    EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK,
};
use crate::shell_accel::{
    cached_local_toolchain_digest, cached_runtime_versions, compute_restore_stamp_in_process,
    has_cone_receipt_from_digest as has_valid_cone_receipt_digest, is_canonical_ci_csproj,
    write_cone_receipt_digest, write_minimal_slnf, CiTarget, GitRepoSnapshot, CANONICAL_FE_APPS,
};
use crate::verification_evidence::{
    append_proof_record, compute_git_dirty_hashes_under_prefixes, CheckKind, ProofRecord,
};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use std::time::{Duration, Instant};

const LOCK_TIMEOUT_MS: u64 = 25_000;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

const EXPECTED_TSGO_VERSION: &str = "7.0.0-dev.20260707.2";

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn active_pgids() -> &'static Mutex<Vec<i32>> {
    static PGIDS: OnceLock<Mutex<Vec<i32>>> = OnceLock::new();
    PGIDS.get_or_init(|| Mutex::new(Vec::new()))
}

#[cfg(unix)]
extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn signal(sig: i32, handler: usize) -> usize;
}

#[cfg(unix)]
extern "C" fn handle_termination_signal(_sig: i32) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_signal_handlers() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| unsafe {
        let handler = handle_termination_signal as *const () as usize;
        let _ = signal(2 /* SIGINT */, handler);
        let _ = signal(15 /* SIGTERM */, handler);
    });
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

#[cfg(unix)]
pub(crate) fn kill_process_group(pgid: i32) {
    if pgid <= 0 {
        return;
    }
    unsafe {
        let _ = kill(-pgid, 15 /* SIGTERM */);
    }
    for _ in 0..10 {
        let alive = unsafe { kill(-pgid, 0) == 0 };
        if !alive {
            return;
        }
        thread::sleep(Duration::from_millis(15));
    }
    unsafe {
        let _ = kill(-pgid, 9 /* SIGKILL */);
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_process_group(_pgid: i32) {}

fn register_pgid(pgid: i32) {
    if let Ok(mut guard) = active_pgids().lock() {
        guard.push(pgid);
    }
}

fn unregister_pgid(pgid: i32) {
    if let Ok(mut guard) = active_pgids().lock() {
        guard.retain(|&p| p != pgid);
    }
}

fn kill_all_active_pgids() {
    let list: Vec<i32> = active_pgids()
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    for pgid in list {
        kill_process_group(pgid);
    }
}


/// RAII Guard cho thư mục tạm `/dev/shm` hoặc `node_modules/.tmp` (INV-12):
/// Chỉ chấp nhận xóa đường dẫn thuộc đúng prefix whitelist, tự dọn ngay cả khi early-return/panic.
pub(crate) struct ShmStagingGuard {
    path: Option<PathBuf>,
}

impl ShmStagingGuard {
    fn is_whitelisted_temp_path(p: &Path) -> bool {
        let s = p.to_string_lossy();
        s.starts_with("/dev/shm/cogain-fastcheck-")
            || s.starts_with("/tmp/fastcheck-")
            || s.contains("/node_modules/.tmp/fastcheck-")
    }

    pub(crate) fn create_for_app(app: &str, app_dir: &Path) -> Self {
        let stamp = format!("{}-{}", std::process::id(), now_ms());
        let shm_root = Path::new("/dev/shm");
        if shm_root.is_dir() && Self::has_enough_shm_space() {
            let cand = shm_root.join(format!("cogain-fastcheck-{app}-{stamp}"));
            if fs::create_dir_all(&cand).is_ok() {
                return Self { path: Some(cand) };
            }
        }
        let fallback = app_dir
            .join("node_modules")
            .join(".tmp")
            .join(format!("fastcheck-dist-{app}-{stamp}"));
        let _ = fs::create_dir_all(&fallback);
        Self {
            path: Some(fallback),
        }
    }

    fn has_enough_shm_space() -> bool {
        Command::new("df")
            .args(["-Pk", "/dev/shm"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.lines().nth(1)?.split_whitespace().nth(3)?.parse::<u64>().ok())
            .is_some_and(|kb| kb >= 1_048_576)
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Drop for ShmStagingGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            if Self::is_whitelisted_temp_path(&p) {
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypecheckMode {
    Tsgo,
    Tsc,
    TscBuild,
}

#[derive(Debug, Clone)]
pub struct CheckFeOptions {
    pub root: PathBuf,
    pub apps: Vec<String>,
    pub check_all: bool,
    pub quick: bool,
    pub generate_routes: bool,
    pub typecheck_mode: TypecheckMode,
    pub cold: bool,
    pub prod_parity: bool,
    pub skip_cone_receipt: bool,
}

fn available_mem_mb() -> u64 {
    if let Ok(raw) = fs::read_to_string("/proc/meminfo") {
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("MemAvailable:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<u64>() {
                        return kb / 1024;
                    }
                }
            }
        }
    }
    16384
}

fn cpu_count() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

/// Pure function tính số slot song song theo RAM sẵn có + hard cap (INV-10).
pub(crate) fn compute_max_jobs(
    total: usize,
    mem_mb: u64,
    quick: bool,
    prod_parity: bool,
    mode: TypecheckMode,
) -> usize {
    if total == 0 {
        return 1;
    }
    let (per_slot, hard_cap): (u64, usize) = if quick {
        (if mode == TypecheckMode::Tsgo { 2500 } else { 3500 }, 4)
    } else if prod_parity {
        (if mode == TypecheckMode::Tsgo { 8500 } else { 10500 }, 2)
    } else {
        (if mode == TypecheckMode::Tsgo { 7500 } else { 9500 }, 3)
    };
    let slots = ((mem_mb / per_slot) as usize).clamp(1, hard_cap);
    slots.min(total).max(1)
}

/// Không còn bóp cứng `GOMAXPROCS=4` khi chạy 1 app trên máy 12 core!
pub(crate) fn compute_gomaxprocs(cpus: usize, active_slots: usize) -> usize {
    (cpus / active_slots.max(1)).max(2)
}

/// Sắp xếp LPT giảm dần theo trọng số nặng đã đo thực tế (giữ nguyên thứ tự gốc khi tie).
pub(crate) fn lpt_order_apps(apps: &[String]) -> Vec<String> {
    fn default_weight(app: &str) -> u32 {
        match app {
            "bizdoc" => 100,
            "interactive" => 80,
            "hrm" => 70,
            "erp" => 55,
            "workflow" => 45,
            "helpdesk" => 40,
            "crm" => 35,
            "shared" => 30,
            _ => 20,
        }
    }
    let mut indexed: Vec<(usize, u32, String)> = apps
        .iter()
        .enumerate()
        .map(|(i, a)| (i, default_weight(a), a.clone()))
        .collect();
    indexed.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    indexed.into_iter().map(|(_, _, a)| a).collect()
}

fn pkg_name_for_app(app: &str) -> String {
    match app {
        "interactive" | "inter" => "@cogain/inter".to_string(),
        other => format!("@cogain/{other}"),
    }
}

fn resolve_tsgo_binary(root: &Path) -> Option<PathBuf> {
    if let Ok(env_bin) = env::var("COGAIN_TSGO_BIN") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut cands = Vec::new();
    // Ưu tiên tuyệt đối local workspace node_modules/.bin/tsgo (0ms, không tốn 4.4s pnpm dlx!)
    cands.push(root.join("node_modules/.bin/tsgo"));
    cands.push(root.join("frontend/node_modules/.bin/tsgo"));
    for app in CANONICAL_FE_APPS {
        cands.push(root.join("frontend").join(app).join("node_modules/.bin/tsgo"));
    }
    cands.push(root.join("frontend/shared/node_modules/.bin/tsgo"));
    if let Ok(out) = Command::new("which").arg("tsgo").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                cands.push(PathBuf::from(s));
            }
        }
    }
    if let Ok(home) = env::var("HOME") {
        cands.push(
            PathBuf::from(home)
                .join(".local/share/agy-lsp/tsgo-lib/tsgo"),
        );
    }
    for c in cands {
        if !c.is_file() {
            continue;
        }
        if let Ok(out) = Command::new(&c).arg("--version").output() {
            let v = String::from_utf8_lossy(&out.stdout);
            if v.contains(EXPECTED_TSGO_VERSION) {
                return Some(c);
            }
        }
    }
    None
}

// =============================================================================
// Child Process Helpers (process_group(0) + signal/cancel aware)
// =============================================================================

fn spawn_in_group(cmd: &mut Command) -> Result<Child, String> {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    register_pgid(child.id() as i32);
    Ok(child)
}

fn wait_child_output(child: Child) -> (bool, String) {
    let pgid = child.id() as i32;
    let out = child.wait_with_output();
    unregister_pgid(pgid);
    match out {
        Ok(o) => {
            let mut txt = String::from_utf8_lossy(&o.stdout).to_string();
            let err = String::from_utf8_lossy(&o.stderr);
            if !err.is_empty() {
                if !txt.is_empty() {
                    txt.push('\n');
                }
                txt.push_str(&err);
            }
            (o.status.success(), txt)
        }
        Err(e) => (false, format!("wait error: {e}")),
    }
}

fn run_tsgo_cli_single(
    app_dir: &Path,
    tsgo_bin: Option<&Path>,
    gomaxprocs: usize,
    args: &[&str],
) -> (bool, String) {
    let mut cmd = if let Some(bin) = tsgo_bin {
        let mut c = Command::new(bin);
        c.args(args);
        c
    } else {
        let mut c = Command::new("pnpm");
        c.args([
            "dlx",
            "--package",
            &format!("@typescript/native-preview@{EXPECTED_TSGO_VERSION}"),
            "tsgo",
        ])
        .args(args);
        c
    };
    cmd.current_dir(app_dir)
        .env("GOMAXPROCS", gomaxprocs.to_string());
    match spawn_in_group(&mut cmd) {
        Ok(ch) => wait_child_output(ch),
        Err(e) => (false, e),
    }
}

/// Chỉ cần kiểm `tsconfig.node.json` khi tsbuildinfo chưa có hoặc cấu hình gốc/vite/vitest/eslint/package.json mới hơn nó.
/// Rủi ro đã biết: module mà vite.config.ts import gián tiếp không kích hoạt kiểm tra lại (dùng `--cold` để ép).
fn tsconfig_node_stale(app_dir: &Path, node_bf: &Path) -> bool {
    let Ok(bf_mtime) = fs::metadata(node_bf).and_then(|m| m.modified()) else {
        return true;
    };
    [
        "tsconfig.node.json",
        "tsconfig.json",
        "vite.config.ts",
        "vitest.config.ts",
        "eslint.config.js",
        "eslint.config.mjs",
        "package.json",
    ]
    .iter()
    .any(|name| {
        fs::metadata(app_dir.join(name))
            .and_then(|m| m.modified())
            .map(|t| t > bf_mtime)
            .unwrap_or(false)
    })
}

fn run_typecheck_cli(
    root: &Path,
    app: &str,
    opts: &CheckFeOptions,
    tsgo_bin: Option<&Path>,
    gomaxprocs: usize,
) -> (bool, String) {
    let app_dir = root.join("frontend").join(app);
    let tmp_dir = app_dir.join("node_modules").join(".tmp");
    let _ = fs::create_dir_all(&tmp_dir);

    if opts.cold {
        if let Ok(rd) = fs::read_dir(&tmp_dir) {
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if name.ends_with(".tsbuildinfo") {
                    let _ = fs::remove_file(ent.path());
                }
            }
        }
    }

    let _lock = match acquire_file_lock(&tmp_dir.join("tsgo.lock"), LOCK_TIMEOUT_MS, 0) {
        Ok(guard) => guard,
        Err(e) => return (false, e),
    };

    if app == "shared" {
        return match opts.typecheck_mode {
            TypecheckMode::Tsgo => {
                let bf = tmp_dir.join("tsgo-shared.tsbuildinfo");
                let bf_s = bf.to_string_lossy().to_string();
                run_tsgo_cli_single(
                    &app_dir,
                    tsgo_bin,
                    gomaxprocs,
                    &["-p", "tsconfig.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &bf_s],
                )
            }
            _ => {
                let tsc = app_dir.join("node_modules/typescript/bin/tsc");
                let bf = tmp_dir.join("tsc-shared.tsbuildinfo");
                let bf_s = bf.to_string_lossy().to_string();
                let mut cmd = Command::new("node");
                cmd.arg(&tsc)
                    .args(["-p", "tsconfig.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &bf_s])
                    .current_dir(&app_dir)
                    .env("NODE_OPTIONS", "--max-old-space-size=4096");
                match spawn_in_group(&mut cmd) {
                    Ok(ch) => wait_child_output(ch),
                    Err(e) => (false, e),
                }
            }
        };
    }

    match opts.typecheck_mode {
        TypecheckMode::Tsgo => {
            // Chạy tsconfig.app.json và tsconfig.node.json SONG SONG để giảm latency mỗi app!
            let node_bf_path = tmp_dir.join("tsgo-node.tsbuildinfo");
            let has_node = app_dir.join("tsconfig.node.json").is_file()
                && (opts.cold || tsconfig_node_stale(&app_dir, &node_bf_path));
            let app_bf = tmp_dir.join("tsgo-app.tsbuildinfo").to_string_lossy().to_string();
            let node_bf = node_bf_path.to_string_lossy().to_string();
            if has_node {
                let app_dir_n = app_dir.clone();
                let tsgo_n = tsgo_bin.map(|p| p.to_path_buf());
                let handle = thread::spawn(move || {
                    run_tsgo_cli_single(
                        &app_dir_n,
                        tsgo_n.as_deref(),
                        2,
                        &["-p", "tsconfig.node.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &node_bf],
                    )
                });
                let (ok_app, out_app) = run_tsgo_cli_single(
                    &app_dir,
                    tsgo_bin,
                    gomaxprocs,
                    &["-p", "tsconfig.app.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &app_bf],
                );
                let (ok_node, out_node) = handle.join().unwrap_or((false, "node thread panic".into()));
                let mut combined = out_app;
                if !out_node.is_empty() {
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&out_node);
                }
                (ok_app && ok_node, combined)
            } else {
                run_tsgo_cli_single(
                    &app_dir,
                    tsgo_bin,
                    gomaxprocs,
                    &["-p", "tsconfig.app.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &app_bf],
                )
            }
        }
        TypecheckMode::TscBuild => {
            let tsc = app_dir.join("node_modules/typescript/bin/tsc");
            let mut cmd = Command::new("node");
            cmd.arg(&tsc)
                .args(["-b", "--incremental"])
                .current_dir(&app_dir)
                .env("NODE_OPTIONS", "--max-old-space-size=4096");
            match spawn_in_group(&mut cmd) {
                Ok(ch) => wait_child_output(ch),
                Err(e) => (false, e),
            }
        }
        TypecheckMode::Tsc => {
            let tsc = app_dir.join("node_modules/typescript/bin/tsc");
            let app_bf = tmp_dir.join("tsc-app.tsbuildinfo").to_string_lossy().to_string();
            let mut cmd = Command::new("node");
            cmd.arg(&tsc)
                .args(["-p", "tsconfig.app.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &app_bf])
                .current_dir(&app_dir)
                .env("NODE_OPTIONS", "--max-old-space-size=4096");
            let (ok1, mut out1) = match spawn_in_group(&mut cmd) {
                Ok(ch) => wait_child_output(ch),
                Err(e) => (false, e),
            };
            if !ok1 {
                return (false, out1);
            }
            if app_dir.join("tsconfig.node.json").is_file() {
                let node_bf = tmp_dir.join("tsc-node.tsbuildinfo").to_string_lossy().to_string();
                let mut cmd2 = Command::new("node");
                cmd2.arg(&tsc)
                    .args(["-p", "tsconfig.node.json", "--noEmit", "--incremental", "--tsBuildInfoFile", &node_bf])
                    .current_dir(&app_dir)
                    .env("NODE_OPTIONS", "--max-old-space-size=4096");
                let (ok2, out2) = match spawn_in_group(&mut cmd2) {
                    Ok(ch) => wait_child_output(ch),
                    Err(e) => (false, e),
                };
                if !out2.is_empty() {
                    out1.push('\n');
                    out1.push_str(&out2);
                }
                return (ok2, out1);
            }
            (true, out1)
        }
    }
}

fn run_route_gen_app(root: &Path, app: &str) -> (bool, String) {
    let app_dir = root.join("frontend").join(app);
    let tsr_bin = app_dir.join("node_modules/@tanstack/router-cli/bin/tsr.cjs");
    if !tsr_bin.is_file() {
        return (false, format!("Thiếu tsr binary tại {}", tsr_bin.display()));
    }
    let mut cmd = Command::new("node");
    cmd.arg(&tsr_bin).arg("generate").current_dir(&app_dir);
    match spawn_in_group(&mut cmd) {
        Ok(ch) => wait_child_output(ch),
        Err(e) => (false, e),
    }
}

fn spawn_vite_app(
    root: &Path,
    app: &str,
    out_dir: &Path,
    prod_parity: bool,
) -> Result<Child, String> {
    let app_dir = root.join("frontend").join(app);
    let vite_bin = app_dir.join("node_modules/vite/bin/vite.js");
    let cfg = root.join(".agent/harness/fastcheck/vite.fastcheck.config.mjs");
    if !vite_bin.is_file() {
        return Err(format!("Thiếu Vite binary tại {}", vite_bin.display()));
    }
    if !cfg.is_file() {
        return Err(format!("Thiếu Vite fastcheck config tại {}", cfg.display()));
    }
    let fc_mode = if prod_parity { "prod-parity" } else { "fast" };
    let mut cmd = Command::new("node");
    cmd.arg(&vite_bin)
        .args(["build", "--config"])
        .arg(&cfg)
        .args(["--logLevel", "warn"])
        .current_dir(&app_dir)
        .env("NODE_OPTIONS", "--max-old-space-size=6144")
        .env("COGAIN_FASTCHECK_APP_DIR", &app_dir)
        .env("COGAIN_FASTCHECK_OUTDIR", out_dir)
        .env("COGAIN_FASTCHECK_MODE", fc_mode);
    spawn_in_group(&mut cmd)
}

fn format_error_tail(raw: &str, ts_filter: bool) -> String {
    let lines: Vec<&str> = if ts_filter {
        let filtered: Vec<&str> = raw
            .lines()
            .filter(|l| l.contains("error TS"))
            .take(40)
            .collect();
        if filtered.is_empty() {
            raw.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect()
        } else {
            filtered
        }
    } else {
        raw.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect()
    };
    lines.join("\n")
}

fn check_single_fe_app(
    app: &str,
    opts: &CheckFeOptions,
    tsgo_bin: Option<&Path>,
    gomaxprocs: usize,
    toolchain_digest: &str,
    pre_cone_digest: Option<&str>,
) -> (bool, String) {
    let t0 = Instant::now();
    let app_dir = opts.root.join("frontend").join(app);
    let pkg = pkg_name_for_app(app);
    let mut buf = format!("\n🔍 [{app} ({pkg})]:\n");

    if !app_dir.is_dir() {
        buf.push_str(&format!("  └─ ❌ Thư mục không tồn tại: frontend/{app}\n"));
        return (false, buf);
    }

    // Bước 0: Merkle Cone v2 Short-Circuit (chỉ dùng khi không --cold, không --prod-parity, dùng tsgo)
    if !opts.cold && !opts.prod_parity && opts.typecheck_mode == TypecheckMode::Tsgo {
        if let Some(cd) = pre_cone_digest {
            let target = CiTarget::FrontendApp(app.to_string());
            if has_valid_cone_receipt_digest(&target, cd, toolchain_digest, opts.generate_routes) {
                let ms = t0.elapsed().as_millis();
                buf.push_str(&format!(
                    "  ├─ ⚡ Merkle Cone v2: PASS tức thì ({ms}ms, 0 spawn)\n"
                ));
                buf.push_str(&format!("  └─ ✅ Hoàn thành sau: {ms}ms\n"));
                // Ghi ProofRecord để stop-gate đồng bộ tức thì
                let prefix = format!("frontend/{app}/");
                let prefixes = vec![prefix];
                let dirty_hashes = compute_git_dirty_hashes_under_prefixes(&opts.root, &prefixes);
                let kind = if opts.quick {
                    CheckKind::ProjectTypes
                } else {
                    CheckKind::Bundle {
                        prod_parity: false,
                        routes: opts.generate_routes,
                    }
                };
                let rec = ProofRecord::passed(
                    &opts.root,
                    kind,
                    app,
                    toolchain_digest,
                    dirty_hashes,
                    prefixes,
                );
                let _ = append_proof_record(&opts.root, &rec);
                return (true, buf);
            }
        }
    }

    // Bước 1: Generate routes nếu được yêu cầu hoặc worktree mới chưa có routeTree.gen.ts
    let need_routes = opts.generate_routes
        || (app != "shared"
            && !app_dir.join("src/routeTree.gen.ts").is_file()
            && !app_dir.join("src/types/routeTree.gen.ts").is_file());
    if need_routes && app != "shared" {
        let r0 = Instant::now();
        let (rok, rout) = run_route_gen_app(&opts.root, app);
        let rms = r0.elapsed().as_millis();
        if rok {
            buf.push_str(&format!("  ├─ 🧭 Route generation: PASS ({rms}ms)\n"));
        } else {
            buf.push_str(&format!("  ├─ 🧭 Route generation: FAIL ({rms}ms)\n"));
            buf.push_str(&format_error_tail(&rout, false));
            buf.push('\n');
            return (false, buf);
        }
    }

    let run_typecheck = || -> (bool, String, String, u128) {
        let ts0 = Instant::now();
        let (ok, out) = run_typecheck_cli(&opts.root, app, opts, tsgo_bin, gomaxprocs);
        let label = match opts.typecheck_mode {
            TypecheckMode::Tsgo => "tsgo native --incremental",
            TypecheckMode::TscBuild => "tsc -b --incremental",
            TypecheckMode::Tsc => "tsc -p --incremental",
        };
        (ok, out, label.to_string(), ts0.elapsed().as_millis())
    };

    let (ts_ok, ts_out, vite_ok, vite_out) = if opts.quick || app == "shared" {
        let (ok, out, label, ms) = run_typecheck();
        buf.push_str(&format!(
            "  ├─ 📘 TypeScript ({label}): {} ({ms}ms)\n",
            if ok { "PASS" } else { "FAIL" }
        ));
        (ok, out, true, String::new())
    } else if opts.prod_parity {
        let staging = ShmStagingGuard::create_for_app(app, &app_dir);
        let (ok, out, label, ms) = run_typecheck();
        buf.push_str(&format!(
            "  ├─ 📘 TypeScript ({label}): {} ({ms}ms)\n",
            if ok { "PASS" } else { "FAIL" }
        ));
        if !ok {
            buf.push_str("  ├─ 📦 Bundle (Vite prod-parity): SKIP (tsgo fail)\n");
            (false, out, true, String::new())
        } else {
            let v0 = Instant::now();
            let (vok, vout) = match staging
                .path()
                .ok_or_else(|| "no staging dir".to_string())
                .and_then(|p| spawn_vite_app(&opts.root, app, p, true))
            {
                Ok(ch) => wait_child_output(ch),
                Err(e) => (false, e),
            };
            let vms = v0.elapsed().as_millis();
            buf.push_str(&format!(
                "  ├─ 📦 Bundle (Vite prod-parity): {} ({vms}ms)\n",
                if vok { "PASS" } else { "FAIL" }
            ));
            (true, out, vok, vout)
        }
    } else {
        // Full fast-check: chạy TypeScript và Vite SONG SONG, fail-fast kill Vite process group nếu tsgo lỗi!
        let staging = ShmStagingGuard::create_for_app(app, &app_dir);
        let vite_spawned = staging
            .path()
            .ok_or_else(|| "no staging dir".to_string())
            .and_then(|p| spawn_vite_app(&opts.root, app, p, false));
        let (vite_pgid, vite_handle) = match vite_spawned {
            Ok(ch) => {
                let pgid = ch.id() as i32;
                let v0 = Instant::now();
                let h = thread::spawn(move || {
                    let (ok, out) = wait_child_output(ch);
                    (ok, out, v0.elapsed().as_millis())
                });
                (Some(pgid), Some(h))
            }
            Err(e) => (None, Some(thread::spawn(move || (false, e, 0u128)))),
        };

        let (ok, out, label, ms) = run_typecheck();
        buf.push_str(&format!(
            "  ├─ 📘 TypeScript ({label}): {} ({ms}ms)\n",
            if ok { "PASS" } else { "FAIL" }
        ));
        if !ok {
            if let Some(pgid) = vite_pgid {
                kill_process_group(pgid);
            }
            if let Some(h) = vite_handle {
                let _ = h.join();
            }
            buf.push_str("  ├─ 📦 Bundle (Vite fast-check): SKIP (tsgo fail)\n");
            (false, out, true, String::new())
        } else {
            let (vok, vout, vms) = vite_handle
                .and_then(|h| h.join().ok())
                .unwrap_or((false, "vite thread panic".into(), 0));
            buf.push_str(&format!(
                "  ├─ 📦 Bundle (Vite fast-check): {} ({vms}ms)\n",
                if vok { "PASS" } else { "FAIL" }
            ));
            (true, out, vok, vout)
        }
    };

    let total_ms = t0.elapsed().as_millis();
    if ts_ok && vite_ok {
        buf.push_str(&format!("  └─ ✅ Hoàn thành sau: {total_ms}ms\n"));
        // Ghi ProofRecord cho ProjectTypes (và Bundle nếu Full) kèm SHA-256 thật của file dirty
        let prefix = format!("frontend/{app}/");
        let prefixes = vec![prefix];
        let dirty_hashes = compute_git_dirty_hashes_under_prefixes(&opts.root, &prefixes);
        let rec_ts = ProofRecord::passed(
            &opts.root,
            CheckKind::ProjectTypes,
            app,
            toolchain_digest,
            dirty_hashes.clone(),
            prefixes.clone(),
        );
        let _ = append_proof_record(&opts.root, &rec_ts);
        if !opts.quick && app != "shared" {
            let rec_bundle = ProofRecord::passed(
                &opts.root,
                CheckKind::Bundle {
                    prod_parity: opts.prod_parity,
                    routes: opts.generate_routes,
                },
                app,
                toolchain_digest,
                dirty_hashes,
                prefixes,
            );
            let _ = append_proof_record(&opts.root, &rec_bundle);
        }
        (true, buf)
    } else {
        buf.push_str(&format!("  └─ ❌ Thất bại sau: {total_ms}ms\n"));
        if !ts_ok {
            buf.push_str(&format!("  --- TypeScript Errors ({app}) ---\n"));
            buf.push_str(&format_error_tail(&ts_out, true));
            buf.push('\n');
        }
        if !vite_ok {
            buf.push_str(&format!("  --- Vite Errors ({app}) ---\n"));
            buf.push_str(&format_error_tail(&vite_out, false));
            buf.push('\n');
        }
        (false, buf)
    }
}

pub(crate) fn run_check_fe_options(opts: &CheckFeOptions) -> i32 {
    install_signal_handlers();
    INTERRUPTED.store(false, Ordering::SeqCst);

    let t_total = Instant::now();
    println!("⚡ Cogain Frontend Fast-Check (Rust Unified Engine)");
    println!("==================================================");
    if opts.check_all {
        println!("📦 Phạm vi: Toàn bộ 7 apps Frontend (+ @cogain/shared)");
    } else {
        println!("📦 Phạm vi: {}", opts.apps.join(" "));
    }
    if opts.quick {
        println!("🚀 Chế độ: Quick Mode (Typecheck: {:?})", opts.typecheck_mode);
    } else if opts.prod_parity {
        println!(
            "🛡️ Chế độ: Full Mode ({:?} + Vite prod-parity [tuần tự])",
            opts.typecheck_mode
        );
    } else {
        println!(
            "🛡️ Chế độ: Full Mode ({:?} + Vite fast-check [song song])",
            opts.typecheck_mode
        );
    }
    println!("==================================================");

    let tsgo_bin = if opts.typecheck_mode == TypecheckMode::Tsgo {
        resolve_tsgo_binary(&opts.root)
    } else {
        None
    };
    let toolchain_digest = cached_local_toolchain_digest(&opts.root);

    let apps_list: Vec<String> = if opts.check_all {
        CANONICAL_FE_APPS.iter().map(|s| s.to_string()).collect()
    } else {
        opts.apps.clone()
    };

    // Chụp Pre-Build Merkle Cone Snapshot 1 lần trên stack (0 file /tmp/*.json!)
    let ci_targets: Vec<CiTarget> = apps_list
        .iter()
        .filter(|a| a.as_str() != "shared")
        .map(|a| CiTarget::FrontendApp(a.clone()))
        .collect();
    let mut pre_digests: BTreeMap<String, String> = BTreeMap::new();
    let can_snapshot = !opts.cold && opts.typecheck_mode == TypecheckMode::Tsgo && !ci_targets.is_empty();
    if can_snapshot {
        if let Ok(snap) = GitRepoSnapshot::capture_for_targets(&opts.root, None, &ci_targets) {
            if snap.uncertifiable_reason.is_none() {
                for t in &ci_targets {
                    if let Ok(d) = snap.cone_digest_for(t, &toolchain_digest) {
                        if let CiTarget::FrontendApp(app) = t {
                            pre_digests.insert(app.clone(), d);
                        }
                    }
                }
            }
        }
    }

    let mut failed_apps: Vec<String> = Vec::new();
    let cpus = cpu_count();

    if opts.check_all {
        let (ok, out) = check_single_fe_app(
            "shared",
            opts,
            tsgo_bin.as_deref(),
            compute_gomaxprocs(cpus, 1),
            &toolchain_digest,
            None,
        );
        print!("{out}");
        if !ok {
            println!("\n❌ @cogain/shared thất bại!");
            return EXIT_FAIL;
        }
    }

    let ordered = lpt_order_apps(&apps_list);
    if ordered.len() > 1 {
        let max_jobs = compute_max_jobs(
            ordered.len(),
            available_mem_mb(),
            opts.quick,
            opts.prod_parity,
            opts.typecheck_mode,
        );
        let per_gm = compute_gomaxprocs(cpus, max_jobs);
        println!(
            "\n⚡ Đang kiểm tra {} apps với tối đa {} tiến trình song song (LPT, GOMAXPROCS={})...",
            ordered.len(),
            max_jobs,
            per_gm
        );

        let queue = Arc::new(Mutex::new(ordered.into_iter()));
        let results: Arc<Mutex<Vec<(String, bool, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let mut workers = Vec::new();
        for _ in 0..max_jobs {
            let q = Arc::clone(&queue);
            let res = Arc::clone(&results);
            let opts_c = opts.clone();
            let tsgo_c = tsgo_bin.clone();
            let tc_c = toolchain_digest.clone();
            let digests_c = pre_digests.clone();
            workers.push(thread::spawn(move || loop {
                if INTERRUPTED.load(Ordering::SeqCst) {
                    break;
                }
                let next_app = q.lock().ok().and_then(|mut it| it.next());
                let Some(app) = next_app else { break };
                let cd = digests_c.get(&app).map(|s| s.as_str());
                let (ok, out) =
                    check_single_fe_app(&app, &opts_c, tsgo_c.as_deref(), per_gm, &tc_c, cd);
                print!("{out}");
                if let Ok(mut guard) = res.lock() {
                    guard.push((app, ok, out));
                }
            }));
        }
        for w in workers {
            let _ = w.join();
        }
        if INTERRUPTED.load(Ordering::SeqCst) {
            kill_all_active_pgids();
            return 130;
        }
        if let Ok(guard) = results.lock() {
            for (app, ok, _) in guard.iter() {
                if !*ok {
                    failed_apps.push(app.clone());
                }
            }
        };
    } else if let Some(app) = ordered.first() {
        let per_gm = compute_gomaxprocs(cpus, 1);
        let cd = pre_digests.get(app).map(|s| s.as_str());
        let (ok, out) =
            check_single_fe_app(app, opts, tsgo_bin.as_deref(), per_gm, &toolchain_digest, cd);
        print!("{out}");
        if !ok {
            failed_apps.push(app.clone());
        }
    }

    let elapsed_ms = t_total.elapsed().as_millis();
    println!("\n==================================================");
    if failed_apps.is_empty() {
        // INV-06/07 Anti-TOCTOU: chỉ cấp Merkle Cone receipt khi Full mode (!quick) và S_pre == S_post!
        let can_certify = !opts.quick
            && !opts.skip_cone_receipt
            && env::var("COGAIN_SKIP_CONE_RECEIPT").as_deref() != Ok("1")
            && !pre_digests.is_empty();
        if can_certify {
            if let Ok(post_snap) = GitRepoSnapshot::capture_for_targets(&opts.root, None, &ci_targets)
            {
                if post_snap.uncertifiable_reason.is_none() {
                    let post_tc = cached_local_toolchain_digest(&opts.root);
                    if post_tc == toolchain_digest {
                        for t in &ci_targets {
                            if let CiTarget::FrontendApp(app) = t {
                                if let Some(pre_d) = pre_digests.get(app) {
                                    if post_snap.cone_digest_for(t, &post_tc).ok().as_ref()
                                        == Some(pre_d)
                                    {
                                        let _ = write_cone_receipt_digest(
                                            t,
                                            pre_d,
                                            &post_tc,
                                            "check-fe-rust",
                                            opts.generate_routes,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("🎉 KIỂM TRA THÀNH CÔNG TRONG {elapsed_ms}ms!");
        EXIT_OK
    } else {
        println!(
            "❌ CÓ LỖI TẠI CÁC APP: {} ({elapsed_ms}ms)",
            failed_apps.join(" ")
        );
        EXIT_FAIL
    }
}

pub fn run_check_fe(args: &[String]) -> i32 {
    let mut root_opt: Option<PathBuf> = None;
    let mut quick = false;
    let mut check_all = false;
    let mut generate_routes = false;
    let mut typecheck_mode = TypecheckMode::Tsgo;
    let mut cold = false;
    let mut prod_parity = false;
    let mut apps: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--quick" | "-q" => {
                quick = true;
                i += 1;
            }
            "--all" | "-a" => {
                check_all = true;
                i += 1;
            }
            "--routes" | "-r" => {
                generate_routes = true;
                i += 1;
            }
            "--tsgo" => {
                typecheck_mode = TypecheckMode::Tsgo;
                i += 1;
            }
            "--tsc" => {
                typecheck_mode = TypecheckMode::Tsc;
                i += 1;
            }
            "--tsc-build" => {
                typecheck_mode = TypecheckMode::TscBuild;
                i += 1;
            }
            "--cold" => {
                cold = true;
                i += 1;
            }
            "--prod-parity" => {
                prod_parity = true;
                i += 1;
            }
            "--no-daemon" => {
                // No-op: daemon TypeScript đã bị gỡ; giữ cờ để tương thích CLI cũ.
                i += 1;
            }
            "--root" if i + 1 < args.len() => {
                root_opt = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "-h" | "--help" => {
                println!("⚡ Cogain Frontend Fast-Check (Rust Unified Engine)");
                println!("==================================================");
                println!("Usage: cogain-fast check-fe [app_name...] [options]");
                println!("");
                println!("Options:");
                println!("  --quick, -q     Chỉ kiểm tra TypeScript (tsgo)");
                println!("  --all, -a       Kiểm tra @cogain/shared trước rồi toàn bộ 7 apps (LPT song song)");
                println!("  --routes, -r    Chạy tsr generate trước khi kiểm tra");
                println!("  --tsgo          Mặc định: native tsgo CLI (app + node song song)");
                println!("  --tsc           Dùng tsc -p --noEmit --incremental");
                println!("  --tsc-build     Dùng tsc -b --incremental");
                println!("  --cold          Bỏ qua Merkle Cone, xóa tsbuildinfo trước khi kiểm");
                println!("  --prod-parity   Dùng cấu hình Vite đầy đủ (tuần tự), chỉ tắt minify");
                println!("  --no-daemon     No-op (giữ tương thích CLI cũ; daemon đã gỡ)");
                println!("  --root <dir>    Thư mục gốc repo");
                println!("  --help, -h      Xem hướng dẫn");
                return EXIT_OK;
            }
            other if other.starts_with('-') => {
                eprintln!("❌ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
            other => {
                let norm = if other == "inter" {
                    "interactive".to_string()
                } else {
                    other.to_string()
                };
                if !apps.contains(&norm) {
                    apps.push(norm);
                }
                i += 1;
            }
        }
    }

    if !check_all && apps.is_empty() {
        eprintln!("❌ Phải chỉ định app hoặc dùng --all một cách explicit.");
        eprintln!("Ví dụ: cogain-fast check-fe erp --quick");
        return EXIT_INVALID_ARGS;
    }

    let root = match root_opt {
        Some(p) => lexically_normalize(&p),
        None => match resolve_target_root(None) {
            Ok(r) => r,
            Err((m, c)) => {
                eprintln!("❌ {m}");
                return c;
            }
        },
    };
    let opts = CheckFeOptions {
        root,
        apps,
        check_all,
        quick,
        generate_routes,
        typecheck_mode,
        cold,
        prod_parity,
        skip_cone_receipt: false,
    };
    run_check_fe_options(&opts)
}

// =============================================================================
// Unified Backend Build Engine (`cogain-fast build-be`)
// =============================================================================

#[derive(Debug, Clone)]
pub struct BuildBeOptions {
    pub root: PathBuf,
    pub project: Option<String>,
    pub use_full_sln: bool,
    pub do_restore: bool,
    pub leaf_mode: bool,
    pub no_msbuild_server: bool,
    pub resolve_only: bool,
    pub extra_args: Vec<String>,
    pub skip_cone_receipt: bool,
}

fn has_arg_lc(extra_args: &[String], pred: impl Fn(&str) -> bool) -> bool {
    extra_args
        .iter()
        .any(|a| pred(&a.to_ascii_lowercase()))
}

pub(crate) fn can_certify_be(leaf_mode: bool, skip_cone: bool, extra_args: &[String]) -> bool {
    if leaf_mode || skip_cone || env::var("COGAIN_SKIP_CONE_RECEIPT").as_deref() == Ok("1") {
        return false;
    }
    !has_arg_lc(extra_args, |lc| {
        lc == "--no-dependencies"
            || lc == "--no-build"
            || lc.starts_with("-t:")
            || lc.starts_with("/t:")
            || lc.starts_with("-target:")
            || lc.starts_with("/target:")
            || lc.contains("buildprojectreferences")
            || lc.contains("defineconstants")
    })
}

pub(crate) fn should_enable_msbuild_server(no_msbuild_server: bool, extra_args: &[String]) -> bool {
    if no_msbuild_server || env::var("COGAIN_DISABLE_MSBUILD_SERVER").as_deref() == Ok("1") {
        return false;
    }
    !has_arg_lc(extra_args, |lc| {
        lc.ends_with("nodereuse:false")
            || lc == "-nr:false"
            || lc == "/nr:false"
            || lc == "--disable-build-servers"
    })
}

fn collect_restore_props(extra_args: &[String]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < extra_args.len() {
        let arg = &extra_args[i];
        let lc = arg.to_ascii_lowercase();
        if matches!(
            lc.as_str(),
            "-c" | "--configuration"
                | "-r"
                | "--runtime"
                | "-f"
                | "--framework"
                | "--arch"
                | "--os"
                | "--source"
                | "-s"
        ) {
            let next = extra_args.get(i + 1).map(|s| s.as_str()).unwrap_or("");
            out.push_str(&format!("{arg}={next};"));
            i += if i + 1 < extra_args.len() { 2 } else { 1 };
        } else if lc.starts_with("/p:")
            || lc.starts_with("-p:")
            || lc.starts_with("/property:")
            || lc.starts_with("-property:")
            || lc.starts_with("--configuration=")
            || lc.starts_with("-c:")
            || lc.starts_with("--runtime=")
            || lc.starts_with("-r:")
            || lc.starts_with("--framework=")
            || lc.starts_with("-f:")
            || lc.starts_with("--arch=")
            || lc.starts_with("--os=")
            || lc.starts_with("--source=")
            || lc.starts_with("-s:")
            || lc.starts_with("--self-contained")
            || lc == "--use-current-runtime"
            || lc == "--ucr"
        {
            out.push_str(&format!("{arg};"));
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

pub(crate) fn resolve_short_backend_target(root: &Path, raw: &str) -> PathBuf {
    let backend_dir = root.join("backend");
    let raw_p = Path::new(raw);
    if raw_p.is_absolute() && raw_p.exists() {
        return lexically_normalize(raw_p);
    }
    let from_root = root.join(raw);
    if from_root.exists() {
        return lexically_normalize(&from_root);
    }
    let from_be = backend_dir.join(raw);
    if from_be.exists() {
        return lexically_normalize(&from_be);
    }
    if raw.ends_with(".csproj") {
        let stem = raw.trim_end_matches(".csproj");
        let svc_prefix = raw.split('.').next().unwrap_or("");
        for cand in [
            backend_dir.join("src/Services").join(svc_prefix).join(stem).join(raw),
            backend_dir.join("src/ApiGateways").join(stem).join(raw),
            backend_dir.join("src/BuildingBlocks").join(stem).join(raw),
            backend_dir.join("tests").join(stem).join(raw),
        ] {
            if cand.is_file() {
                return lexically_normalize(&cand);
            }
        }
    } else {
        let cand = backend_dir
            .join("src/Services")
            .join(raw)
            .join(format!("{raw}.API"))
            .join(format!("{raw}.API.csproj"));
        if cand.is_file() {
            return lexically_normalize(&cand);
        }
    }
    lexically_normalize(&from_root)
}

pub(crate) fn run_build_be_options(opts: &BuildBeOptions) -> i32 {
    install_signal_handlers();
    let backend_dir = opts.root.join("backend");
    let default_slnf = backend_dir.join(".local-aspire/dev-run.slnf");
    let full_sln = backend_dir.join("CogainSolution.sln");

    let target = if let Some(proj) = &opts.project {
        resolve_short_backend_target(&opts.root, proj)
    } else if opts.use_full_sln || !default_slnf.is_file() {
        full_sln
    } else {
        default_slnf
    };

    if opts.resolve_only {
        if !target.exists() {
            eprintln!(
                "✖ Không tìm thấy project target: {} (resolved={})",
                opts.project.as_deref().unwrap_or(""),
                target.display()
            );
            return EXIT_FAIL;
        }
        println!("{}", target.display());
        return EXIT_OK;
    }

    let rel_from_root = target
        .strip_prefix(&opts.root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| target.to_string_lossy().replace('\\', "/"));
    let display_target = target
        .strip_prefix(&backend_dir)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| rel_from_root.clone());

    let certifiable = can_certify_be(opts.leaf_mode, opts.skip_cone_receipt, &opts.extra_args);
    let toolchain_digest = cached_local_toolchain_digest(&opts.root);
    let canonical_target = if is_canonical_ci_csproj(&rel_from_root) {
        Some(CiTarget::BackendCsproj(rel_from_root.clone()))
    } else {
        None
    };

    // Bước 0: Merkle Cone Short-Circuit cho target canonical BE!
    let mut pre_digest: Option<String> = None;
    if certifiable && !opts.do_restore {
        if let Some(ref ct) = canonical_target {
            if let Ok(snap) =
                GitRepoSnapshot::capture_for_targets(&opts.root, None, std::slice::from_ref(ct))
            {
                if snap.uncertifiable_reason.is_none() {
                    if let Ok(cd) = snap.cone_digest_for(ct, &toolchain_digest) {
                        if has_valid_cone_receipt_digest(ct, &cd, &toolchain_digest, false) {
                            println!("⚡ Cogain Fast Build (Rust Unified Engine)");
                            println!("=================================");
                            println!("📦 Building: {display_target}");
                            println!("⚡ Merkle Cone v2: PASS tức thì (0 spawn)!");
                            let prefixes = be_scope_prefixes(&rel_from_root);
                            let dirty_hashes =
                                compute_git_dirty_hashes_under_prefixes(&opts.root, &prefixes);
                            let rec = ProofRecord::passed(
                                &opts.root,
                                CheckKind::BackendCompile,
                                &rel_from_root,
                                &toolchain_digest,
                                dirty_hashes,
                                prefixes,
                            );
                            let _ = append_proof_record(&opts.root, &rec);
                            return EXIT_OK;
                        }
                        pre_digest = Some(cd);
                    }
                }
            }
        }
    }

    let user_no_restore = has_arg_lc(&opts.extra_args, |lc| {
        lc == "--no-restore" || lc == "-no-restore"
    });
    let (dotnet_ver, _, _, _) = cached_runtime_versions();
    let props = collect_restore_props(&opts.extra_args);
    let (mut skip_restore, restore_digest, stamp_file) = if !user_no_restore {
        compute_restore_stamp_in_process(&backend_dir, &target, opts.leaf_mode, &dotnet_ver, &props)
    } else {
        (false, String::new(), PathBuf::new())
    };
    if opts.do_restore || has_arg_lc(&opts.extra_args, |lc| lc == "--restore") {
        skip_restore = false;
    }

    let mut build_flags: Vec<String> = vec!["/nologo".into()];
    if !has_arg_lc(&opts.extra_args, |lc| lc.starts_with("/clp:") || lc.starts_with("-clp:")) {
        build_flags.push("/clp:ErrorsOnly".into());
    }
    if !has_arg_lc(&opts.extra_args, |lc| {
        lc == "-m"
            || lc == "/m"
            || lc.starts_with("-m:")
            || lc.starts_with("/m:")
            || lc.starts_with("-maxcpucount")
            || lc.starts_with("/maxcpucount")
    }) {
        build_flags.push("-m".into());
    }
    if opts.leaf_mode && opts.project.is_some()
        && !has_arg_lc(&opts.extra_args, |lc| lc == "--no-dependencies")
    {
        build_flags.push("--no-dependencies".into());
    }
    if skip_restore && !user_no_restore {
        build_flags.push("--no-restore".into());
    }

    println!("⚡ Cogain Fast Build (Rust Unified Engine)");
    println!("=================================");
    println!("📦 Building: {display_target}");

    let t0 = Instant::now();
    // Tuần tự hóa build BE: nhiều phiên cùng ghi backend/obj sẽ tranh khóa MSBuild và phá incremental.
    let _build_lock = match acquire_file_lock(
        &backend_dir.join("obj/.cogain-be-build.lock"),
        LOCK_TIMEOUT_MS,
        0,
    ) {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("❌ {e}");
            return EXIT_FAIL;
        }
    };
    let mut cmd = Command::new("dotnet");
    cmd.arg("build")
        .arg(&target)
        .args(&build_flags)
        .args(&opts.extra_args)
        .current_dir(&opts.root);
    if should_enable_msbuild_server(opts.no_msbuild_server, &opts.extra_args) {
        cmd.env("DOTNET_CLI_USE_MSBUILD_SERVER", "1");
    }
    let status = cmd.status();
    let elapsed_ms = t0.elapsed().as_millis();
    let ok = status.map(|s| s.success()).unwrap_or(false);
    if !ok {
        return EXIT_FAIL;
    }

    if !skip_restore && !user_no_restore && !restore_digest.is_empty() {
        if let Some(parent) = stamp_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = stamp_file.with_extension(format!("sha256.tmp.{}", std::process::id()));
        if fs::write(&tmp, format!("{restore_digest}\n")).is_ok() {
            let _ = fs::rename(&tmp, &stamp_file);
        }
    }

    if certifiable {
        if let (Some(ct), Some(pre_d)) = (canonical_target.as_ref(), pre_digest.as_ref()) {
            if let Ok(post_snap) =
                GitRepoSnapshot::capture_for_targets(&opts.root, None, std::slice::from_ref(ct))
            {
                if post_snap.uncertifiable_reason.is_none() {
                    let post_tc = cached_local_toolchain_digest(&opts.root);
                    if post_tc == toolchain_digest
                        && post_snap.cone_digest_for(ct, &post_tc).ok().as_ref() == Some(pre_d)
                    {
                        let _ = write_cone_receipt_digest(ct, pre_d, &post_tc, "build-be-rust", false);
                    }
                }
            }
        }
    }

    let prefixes = be_scope_prefixes(&rel_from_root);
    let dirty_hashes = compute_git_dirty_hashes_under_prefixes(&opts.root, &prefixes);
    let rec = ProofRecord::passed(
        &opts.root,
        CheckKind::BackendCompile,
        &rel_from_root,
        &toolchain_digest,
        dirty_hashes,
        prefixes,
    );
    let _ = append_proof_record(&opts.root, &rec);
    println!("\n✅ Build completed in {elapsed_ms}ms!");
    EXIT_OK
}

fn be_scope_prefixes(rel_from_root: &str) -> Vec<String> {
    if let Some(rest) = rel_from_root.strip_prefix("backend/src/Services/") {
        if let Some(svc) = rest.split('/').next() {
            return vec![format!("backend/src/Services/{svc}/")];
        }
    }
    if rel_from_root.ends_with(".sln") || rel_from_root.ends_with(".slnf") {
        return vec!["backend/src/".to_string()];
    }
    if let Some(parent) = Path::new(rel_from_root).parent() {
        return vec![format!("{}/", parent.to_string_lossy().replace('\\', "/"))];
    }
    vec!["backend/src/".to_string()]
}

/// Giai đoạn 5 — Xây dựng 1 MSBuild graph (`.slnf`) duy nhất cho danh sách target BE chưa có receipt hợp lệ.
/// Dùng chung trực tiếp cho cả `verify --build` và `gitlab-mr` (không còn vòng lặp build rời từng service).
pub(crate) fn build_backend_targets_unified(
    root: &Path,
    csprojs: &[String],
    extra_args: &[String],
    skip_cone_receipt: bool,
) -> Result<(bool, String), String> {
    if csprojs.is_empty() {
        return Ok((true, "no-op".to_string()));
    }
    let toolchain_digest = cached_local_toolchain_digest(root);
    let ci_targets: Vec<CiTarget> = csprojs
        .iter()
        .map(|p| CiTarget::BackendCsproj(p.clone()))
        .collect();
    let mut uncertified: Vec<String> = Vec::new();
    let mut pre_digests: BTreeMap<String, String> = BTreeMap::new();

    if let Ok(snap) = GitRepoSnapshot::capture_for_targets(root, None, &ci_targets) {
        if snap.uncertifiable_reason.is_none() {
            for t in &ci_targets {
                if let CiTarget::BackendCsproj(rel) = t {
                    if let Ok(cd) = snap.cone_digest_for(t, &toolchain_digest) {
                        if !skip_cone_receipt
                            && has_valid_cone_receipt_digest(t, &cd, &toolchain_digest, false)
                        {
                            continue;
                        }
                        pre_digests.insert(rel.clone(), cd);
                    }
                    uncertified.push(rel.clone());
                }
            }
        } else {
            uncertified = csprojs.to_vec();
        }
    } else {
        uncertified = csprojs.to_vec();
    }

    if uncertified.is_empty() {
        return Ok((true, "merkle-cone-hit".to_string()));
    }

    let build_target = if uncertified.len() == 1 {
        uncertified[0].clone()
    } else {
        let slnf_rel = "backend/obj/.cogain-unified.slnf";
        let slnf_abs = root.join(slnf_rel);
        write_minimal_slnf(root, &slnf_abs, &uncertified)?;
        slnf_rel.to_string()
    };

    let opts = BuildBeOptions {
        root: root.to_path_buf(),
        project: Some(build_target.clone()),
        use_full_sln: false,
        do_restore: false,
        leaf_mode: false,
        no_msbuild_server: false,
        resolve_only: false,
        extra_args: extra_args.to_vec(),
        skip_cone_receipt: true, // Cấp receipt đồng loạt sau khi verify S_post
    };
    let rc = run_build_be_options(&opts);
    if rc != EXIT_OK {
        return Ok((false, format!("build failed on {build_target}")));
    }

    // Cấp receipt cho từng target trong uncertified nếu S_pre == S_post
    if !skip_cone_receipt && !pre_digests.is_empty() {
        let uncert_targets: Vec<CiTarget> = uncertified
            .iter()
            .map(|p| CiTarget::BackendCsproj(p.clone()))
            .collect();
        if let Ok(post_snap) = GitRepoSnapshot::capture_for_targets(root, None, &uncert_targets) {
            if post_snap.uncertifiable_reason.is_none() {
                let post_tc = cached_local_toolchain_digest(root);
                if post_tc == toolchain_digest {
                    for t in &uncert_targets {
                        if let CiTarget::BackendCsproj(rel) = t {
                            if let Some(pre_d) = pre_digests.get(rel) {
                                if post_snap.cone_digest_for(t, &post_tc).ok().as_ref()
                                    == Some(pre_d)
                                {
                                    let _ = write_cone_receipt_digest(
                                        t,
                                        pre_d,
                                        &post_tc,
                                        "unified-slnf",
                                        false,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok((true, build_target))
}

pub fn run_build_be(args: &[String]) -> i32 {
    let mut root_opt: Option<PathBuf> = None;
    let mut project: Option<String> = None;
    let mut use_full_sln = false;
    let mut do_restore = false;
    let mut leaf_mode = false;
    let mut no_msbuild_server = false;
    let mut resolve_only = false;
    let mut extra_args: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sln" | "--with-migrations" => {
                use_full_sln = true;
                i += 1;
            }
            "--restore" => {
                do_restore = true;
                i += 1;
            }
            "--leaf" => {
                leaf_mode = true;
                i += 1;
            }
            "--no-graph" => {
                i += 1;
            }
            "--no-msbuild-server" => {
                no_msbuild_server = true;
                i += 1;
            }
            "--dry-run" | "--resolve-only" => {
                resolve_only = true;
                i += 1;
            }
            "--root" if i + 1 < args.len() => {
                root_opt = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "-h" | "--help" => {
                println!("Usage: cogain-fast build-be [project.csproj|.slnf|.sln|dir] [options] [msbuild args...]");
                println!("");
                println!("Options:");
                println!("  --sln, --with-migrations  Build toàn bộ CogainSolution.sln");
                println!("  --restore                 Ép chạy NuGet restore và bỏ qua Merkle Cone");
                println!("  --leaf                    Build 1 project đơn lẻ (--no-dependencies)");
                println!("  --no-graph                Giữ tương thích CLI");
                println!("  --no-msbuild-server       Không bật DOTNET_CLI_USE_MSBUILD_SERVER=1");
                println!("  --dry-run, --resolve-only Chỉ in đường dẫn target sau phân giải");
                println!("  --root <dir>              Thư mục gốc repo");
                println!("  -h, --help                Xem hướng dẫn");
                return EXIT_OK;
            }
            other if other.starts_with('-') || other.starts_with('/') => {
                if other.starts_with('/') && project.is_none() && Path::new(other).exists() {
                    project = Some(other.to_string());
                } else {
                    extra_args.push(other.to_string());
                }
                i += 1;
            }
            other => {
                if project.is_none() {
                    project = Some(other.to_string());
                } else {
                    extra_args.push(other.to_string());
                }
                i += 1;
            }
        }
    }

    let root = match root_opt {
        Some(p) => lexically_normalize(&p),
        None => match resolve_target_root(None) {
            Ok(r) => r,
            Err((m, c)) => {
                eprintln!("❌ {m}");
                return c;
            }
        },
    };
    let opts = BuildBeOptions {
        root,
        project,
        use_full_sln,
        do_restore,
        leaf_mode,
        no_msbuild_server,
        resolve_only,
        extra_args,
        skip_cone_receipt: false,
    };
    run_build_be_options(&opts)
}

/// Ghép filter VSTest: lọc người dùng + (với `Excel.UnitTests` khi không `--include-slow`) loại suite import/benchmark chậm.
pub(crate) fn compose_test_filter(user: Option<&str>, assembly: &str, include_slow: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(f) = user.map(str::trim).filter(|f| !f.is_empty()) {
        parts.push(format!("({f})"));
    }
    if assembly == "Excel.UnitTests" && !include_slow {
        parts.push("FullyQualifiedName!~MasterDataImport".into());
        parts.push("FullyQualifiedName!~Benchmarks".into());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("&"))
    }
}

/// Đọc giá trị thẻ đơn giản trong csproj (`<AssemblyName>`, `<TargetFramework>`), không dùng XML parser.
fn csproj_tag_value(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    let v = text[start..end].trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// Đường dẫn DLL test sau build Debug: `bin/Debug/<tfm>/<AssemblyName>.dll`.
pub(crate) fn test_dll_path(csproj: &Path, text: &str) -> PathBuf {
    let stem = csproj.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let asm = csproj_tag_value(text, "AssemblyName").unwrap_or_else(|| stem.to_string());
    let tfm = csproj_tag_value(text, "TargetFramework").unwrap_or_else(|| "net8.0".into());
    csproj
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("bin/Debug")
        .join(tfm)
        .join(format!("{asm}.dll"))
}

const TEST_BE_USAGE: &str = "Usage: cogain-fast test-be <TestProject.csproj|ShortName> [--filter <expr>] [--no-build] [--include-slow]\n  --filter <expr>   Biểu thức TestCaseFilter của VSTest (vd: FullyQualifiedName~Foo)\n  --no-build        Bỏ qua build, chạy DLL hiện có\n  --include-slow    Không loại suite MasterDataImport/Benchmarks của Excel.UnitTests";
const TEST_FE_USAGE: &str = "Usage: cogain-fast test-fe <app> [path_or_filter...] [--root <dir>]\n  Chạy Vitest với --reporter=json, từ chối PASS nếu total == 0, và ghi TestRun vào verify-proofs.jsonl.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestRunCounts {
    pub total: u64,
    pub executed: u64,
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
}

fn extract_xml_attr_u64(tag: &str, attr: &str) -> Option<u64> {
    let needle = format!(r#"{attr}=""#);
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    tag[start..end].parse::<u64>().ok()
}

pub fn parse_trx_counts(xml: &str) -> Option<TestRunCounts> {
    let start = xml.find("<Counters")?;
    let rest = &xml[start..];
    let end = rest.find("/>").or_else(|| rest.find('>'))?;
    let tag = &rest[..end];
    let total = extract_xml_attr_u64(tag, "total")?;
    let executed = extract_xml_attr_u64(tag, "executed").unwrap_or(total);
    let passed = extract_xml_attr_u64(tag, "passed").unwrap_or(0);
    let failed = extract_xml_attr_u64(tag, "failed").unwrap_or(0);
    let skipped = total.saturating_sub(executed);
    Some(TestRunCounts {
        total,
        executed,
        passed,
        failed,
        skipped,
    })
}

pub fn parse_vitest_json_counts(json_text: &str) -> Option<TestRunCounts> {
    let val: serde_json::Value = serde_json::from_str(json_text).ok()?;
    let total = val.get("numTotalTests")?.as_u64()?;
    let passed = val.get("numPassedTests").and_then(|v| v.as_u64()).unwrap_or(0);
    let failed = val.get("numFailedTests").and_then(|v| v.as_u64()).unwrap_or(0);
    let pending = val
        .get("numPendingTests")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let todo = val
        .get("numTodoTests")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let skipped = pending + todo;
    let executed = passed + failed;
    Some(TestRunCounts {
        total,
        executed,
        passed,
        failed,
        skipped,
    })
}

pub fn hash_test_dir_sha256(root: &Path, dir: &Path) -> String {
    let mut entries: Vec<(String, String)> = Vec::new();
    fn walk_hash(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for ent in rd.flatten() {
            let p = ent.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "bin" | "obj" | "node_modules" | ".git" | "dist") {
                continue;
            }
            if p.is_dir() {
                walk_hash(root, &p, out);
                continue;
            }
            let low = name.to_ascii_lowercase();
            if !(low.ends_with(".cs")
                || low.ends_with(".ts")
                || low.ends_with(".tsx")
                || low.ends_with(".js")
                || low.ends_with(".mjs"))
            {
                continue;
            }
            if let Ok(bytes) = fs::read(&p) {
                let rel = to_posix_rel(root, &p);
                out.push((rel, sha256_hex(&bytes)));
            }
        }
    }
    walk_hash(root, dir, &mut entries);
    entries.sort();
    let mut combined = String::new();
    for (rel, h) in entries {
        combined.push_str(&rel);
        combined.push(':');
        combined.push_str(&h);
        combined.push('\n');
    }
    sha256_hex(combined.as_bytes())
}

fn record_verified_test_run_proof(
    root: &Path,
    command_str: &str,
    target: &str,
    counts: TestRunCounts,
    toolchain_digest: &str,
    test_tree_sha256: String,
    scope_prefix: &str,
) {
    let rec = ProofRecord::passed(
        root,
        CheckKind::TestRun {
            command: command_str.to_string(),
            exit_code: 0,
            total_tests: counts.total,
            test_tree_sha256,
        },
        target,
        toolchain_digest,
        BTreeMap::new(),
        vec![scope_prefix.to_string()],
    );
    if let Err(e) = append_proof_record(root, &rec) {
        eprintln!("⚠️ Không ghi được TestRun proof vào ProofLedger: {e}");
    }
}

/// Build (tùy chọn) rồi chạy 1 test project qua `dotnet vstest` trên DLL đã biên dịch (kèm TRX reporter để xác thực total > 0 và ghi ProofLedger).
pub fn run_test_be(args: &[String]) -> i32 {
    let mut target: Option<String> = None;
    let mut filter: Option<String> = None;
    let mut no_build = false;
    let mut include_slow = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--filter" if i + 1 < args.len() => {
                filter = Some(args[i + 1].clone());
                i += 2;
            }
            "--no-build" => {
                no_build = true;
                i += 1;
            }
            "--include-slow" => {
                include_slow = true;
                i += 1;
            }
            "-h" | "--help" => {
                println!("{TEST_BE_USAGE}");
                return EXIT_OK;
            }
            other if target.is_none() && !other.starts_with('-') => {
                target = Some(other.to_string());
                i += 1;
            }
            other => {
                eprintln!("❌ test-be: tham số không hợp lệ `{other}`\n{TEST_BE_USAGE}");
                return EXIT_FAIL;
            }
        }
    }
    let Some(target) = target else {
        eprintln!("❌ test-be: thiếu tên project test\n{TEST_BE_USAGE}");
        return EXIT_FAIL;
    };

    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("❌ {m}");
            return c;
        }
    };
    let csproj = resolve_short_backend_target(&root, &target);
    if !csproj.is_file() {
        eprintln!("❌ test-be: không tìm thấy project `{target}`");
        return EXIT_FAIL;
    }

    if !no_build {
        let opts = BuildBeOptions {
            root: root.clone(),
            project: Some(csproj.to_string_lossy().to_string()),
            use_full_sln: false,
            do_restore: false,
            leaf_mode: false,
            no_msbuild_server: false,
            resolve_only: false,
            extra_args: Vec::new(),
            skip_cone_receipt: false,
        };
        let code = run_build_be_options(&opts);
        if code != EXIT_OK {
            return code;
        }
    }

    let text = fs::read_to_string(&csproj).unwrap_or_default();
    let dll = test_dll_path(&csproj, &text);
    if !dll.is_file() {
        eprintln!("❌ test-be: thiếu DLL test {} (chạy lại không kèm --no-build)", dll.display());
        return EXIT_FAIL;
    }
    let assembly = dll.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
    let filter_expr = compose_test_filter(filter.as_deref(), &assembly, include_slow);

    let tmp_dir = env::temp_dir().join(format!("cogain-test-be-{}-{}", std::process::id(), now_ms()));
    let _ = fs::create_dir_all(&tmp_dir);
    let trx_path = tmp_dir.join("result.trx");

    let mut cmd = Command::new("dotnet");
    cmd.arg("vstest")
        .arg(&dll)
        .arg(format!("--ResultsDirectory:{}", tmp_dir.display()))
        .arg("--logger:trx;LogFileName=result.trx")
        .env("DOTNET_NOLOGO", "1")
        .current_dir(&root);
    if let Some(ref f) = filter_expr {
        cmd.arg(format!("--TestCaseFilter:{f}"));
    }
    let status = cmd.status();
    let counts = fs::read_to_string(&trx_path).ok().and_then(|x| parse_trx_counts(&x));
    let _ = fs::remove_dir_all(&tmp_dir);

    let ok = matches!(status, Ok(s) if s.success());
    if !ok {
        return EXIT_FAIL;
    }
    let Some(counts) = counts else {
        eprintln!("❌ test-be: không đọc được kết quả TRX hợp lệ từ vstest");
        return EXIT_FAIL;
    };
    if counts.total == 0 || counts.executed == 0 {
        eprintln!(
            "❌ test-be: 0 test được chạy (total={}, executed={}) — từ chối ghi PASS!",
            counts.total, counts.executed
        );
        return EXIT_FAIL;
    }
    if counts.failed > 0 {
        eprintln!("❌ test-be: {} test thất bại trên tổng {}", counts.failed, counts.total);
        return EXIT_FAIL;
    }

    let proj_dir = csproj.parent().unwrap_or(&root);
    let scope_prefix = to_posix_rel(&root, proj_dir);
    let test_tree_sha = hash_test_dir_sha256(&root, proj_dir);
    let cmd_str = match filter_expr {
        Some(ref f) => format!("cogain-fast test-be {assembly} --filter {f}"),
        None => format!("cogain-fast test-be {assembly}"),
    };
    record_verified_test_run_proof(
        &root,
        &cmd_str,
        &assembly,
        counts,
        "vstest-trx",
        test_tree_sha,
        &scope_prefix,
    );
    println!(
        "✓ test-be PASS: {} (total={}, executed={}, passed={}, skipped={})",
        assembly, counts.total, counts.executed, counts.passed, counts.skipped
    );
    EXIT_OK
}

/// Chạy Vitest cho 1 ứng dụng FE với JSON reporter, từ chối PASS nếu total == 0, và ghi `TestRun` vào `verify-proofs.jsonl`.
pub fn run_test_fe(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{TEST_FE_USAGE}");
        return EXIT_OK;
    }
    let mut app: Option<String> = None;
    let mut root_override: Option<String> = None;
    let mut extra: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                root_override = Some(args[i + 1].clone());
                i += 2;
            }
            other if app.is_none() && !other.starts_with('-') => {
                app = Some(other.to_string());
                i += 1;
            }
            other => {
                extra.push(other.to_string());
                i += 1;
            }
        }
    }
    let Some(app) = app else {
        eprintln!("❌ test-fe: thiếu tên app (vd: bizdoc, hrm, crm)\n{TEST_FE_USAGE}");
        return EXIT_INVALID_ARGS;
    };
    let root = match resolve_target_root(root_override.as_deref()) {
        Ok(r) => r,
        Err((m, c)) => {
            eprintln!("❌ {m}");
            return c;
        }
    };
    let app_dir = root.join("frontend").join(&app);
    if !app_dir.is_dir() {
        eprintln!("❌ test-fe: không tìm thấy thư mục {}", app_dir.display());
        return EXIT_FAIL;
    }

    let tmp_dir = env::temp_dir().join(format!("cogain-test-fe-{}-{}", std::process::id(), now_ms()));
    let _ = fs::create_dir_all(&tmp_dir);
    let out_json = tmp_dir.join("vitest-report.json");

    let mut cmd = Command::new("pnpm");
    cmd.args(["exec", "vitest", "run", "--reporter=json"])
        .arg(format!("--outputFile={}", out_json.display()))
        .args(&extra)
        .current_dir(&app_dir);
    let status = cmd.status();
    let counts = fs::read_to_string(&out_json).ok().and_then(|j| parse_vitest_json_counts(&j));
    let _ = fs::remove_dir_all(&tmp_dir);

    let ok = matches!(status, Ok(s) if s.success());
    if !ok {
        eprintln!("❌ test-fe: Vitest trả lỗi cho app `{app}`");
        return EXIT_FAIL;
    }
    let Some(counts) = counts else {
        eprintln!("❌ test-fe: không đọc được báo cáo JSON từ Vitest");
        return EXIT_FAIL;
    };
    if counts.total == 0 || counts.executed == 0 {
        eprintln!(
            "❌ test-fe: 0 test được chạy (total={}, executed={}) — từ chối ghi PASS!",
            counts.total, counts.executed
        );
        return EXIT_FAIL;
    }
    if counts.failed > 0 {
        eprintln!("❌ test-fe: {} test thất bại trên tổng {}", counts.failed, counts.total);
        return EXIT_FAIL;
    }

    let test_dir = app_dir.join("src");
    let scope_prefix = format!("frontend/{app}");
    let test_tree_sha = hash_test_dir_sha256(&root, if test_dir.is_dir() { &test_dir } else { &app_dir });
    let cmd_str = if extra.is_empty() {
        format!("cogain-fast test-fe {app}")
    } else {
        format!("cogain-fast test-fe {app} {}", extra.join(" "))
    };
    record_verified_test_run_proof(
        &root,
        &cmd_str,
        &scope_prefix,
        counts,
        "vitest-json",
        test_tree_sha,
        &scope_prefix,
    );
    println!(
        "✓ test-fe PASS: {} (total={}, executed={}, passed={}, failed={}, skipped={})",
        app, counts.total, counts.executed, counts.passed, counts.failed, counts.skipped
    );
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn inv_compose_test_filter_excludes_slow_suites_only_for_excel_unit_tests() {
        assert_eq!(
            compose_test_filter(Some("FullyQualifiedName~Foo"), "Excel.UnitTests", false).as_deref(),
            Some("(FullyQualifiedName~Foo)&FullyQualifiedName!~MasterDataImport&FullyQualifiedName!~Benchmarks")
        );
        assert_eq!(compose_test_filter(None, "Excel.UnitTests", true), None);
        assert_eq!(compose_test_filter(None, "HR.UnitTests", false), None);
        assert_eq!(compose_test_filter(Some("  "), "HR.UnitTests", false), None);
    }

    #[test]
    fn inv_test_dll_path_reads_assembly_name_and_target_framework() {
        let csproj = Path::new("/r/backend/tests/Excel.UnitTests/Excel.UnitTests.csproj");
        let custom = "<AssemblyName>Custom.Asm</AssemblyName><TargetFramework>net8.0</TargetFramework>";
        assert_eq!(
            test_dll_path(csproj, custom),
            PathBuf::from("/r/backend/tests/Excel.UnitTests/bin/Debug/net8.0/Custom.Asm.dll")
        );
        assert_eq!(
            test_dll_path(csproj, "<Project></Project>"),
            PathBuf::from("/r/backend/tests/Excel.UnitTests/bin/Debug/net8.0/Excel.UnitTests.dll")
        );
    }

    #[test]
    fn inv_can_certify_be_blocks_all_partial_and_custom_target_flags() {
        assert!(can_certify_be(false, false, &[]));
        assert!(can_certify_be(false, false, &["/nodeReuse:false".into()]));
        assert!(!can_certify_be(true, false, &[]));
        assert!(!can_certify_be(false, true, &[]));
        for bad in [
            "--no-dependencies",
            "--no-build",
            "-t:Clean",
            "/t:Restore",
            "-target:Rebuild",
            "/p:BuildProjectReferences=false",
            "/p:DefineConstants=FOO",
        ] {
            assert!(
                !can_certify_be(false, false, &[bad.to_string()]),
                "Flag '{bad}' must NOT be certifiable"
            );
        }
    }

    #[test]
    fn inv_msbuild_server_guard_respects_nodereuse_and_disable_flags() {
        assert!(should_enable_msbuild_server(false, &[]));
        assert!(!should_enable_msbuild_server(true, &[]));
        assert!(!should_enable_msbuild_server(false, &["/nodeReuse:false".into()]));
        assert!(!should_enable_msbuild_server(false, &["-nr:false".into()]));
        assert!(!should_enable_msbuild_server(false, &["/nr:false".into()]));
        assert!(!should_enable_msbuild_server(
            false,
            &["--disable-build-servers".into()]
        ));
    }

    #[test]
    fn inv_compute_max_jobs_and_gomaxprocs_monotonic_and_unthrottled_single() {
        // Single app on 12 cores gets all 12 cores (not throttled to 4!)
        assert_eq!(compute_gomaxprocs(12, 1), 12);
        assert_eq!(compute_gomaxprocs(12, 4), 3);
        assert_eq!(compute_gomaxprocs(4, 4), 2); // floor at 2

        // Monotonic with available memory and bounded by total & hard_cap
        let low = compute_max_jobs(7, 2000, true, false, TypecheckMode::Tsgo);
        let mid = compute_max_jobs(7, 6000, true, false, TypecheckMode::Tsgo);
        let high = compute_max_jobs(7, 32000, true, false, TypecheckMode::Tsgo);
        assert_eq!(low, 1);
        assert!(low <= mid && mid <= high);
        assert_eq!(high, 4);
        assert_eq!(compute_max_jobs(2, 32000, true, false, TypecheckMode::Tsgo), 2);
        assert_eq!(compute_max_jobs(7, 64000, false, true, TypecheckMode::Tsgo), 2);
    }

    #[test]
    fn inv_lpt_order_places_heavy_apps_first_and_preserves_ties() {
        let input = vec![
            "crm".into(),
            "hrm".into(),
            "bizdoc".into(),
            "custom_a".into(),
            "custom_b".into(),
        ];
        let ordered = lpt_order_apps(&input);
        assert_eq!(ordered[0], "bizdoc");
        assert_eq!(ordered[1], "hrm");
        assert_eq!(ordered[2], "crm");
        // Tie stability preserved
        assert_eq!(ordered[3], "custom_a");
        assert_eq!(ordered[4], "custom_b");
    }

    #[test]
    fn inv_shm_staging_guard_whitelists_and_cleans_on_drop() {
        assert!(ShmStagingGuard::is_whitelisted_temp_path(Path::new(
            "/dev/shm/cogain-fastcheck-hrm-1"
        )));
        assert!(ShmStagingGuard::is_whitelisted_temp_path(Path::new(
            "/tmp/fastcheck-1"
        )));
        assert!(!ShmStagingGuard::is_whitelisted_temp_path(Path::new(
            "/var/data/important"
        )));
        assert!(!ShmStagingGuard::is_whitelisted_temp_path(Path::new("/")));

        let tmp = env::temp_dir().join(format!("fastcheck-raii-test-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        {
            let _g = ShmStagingGuard {
                path: Some(tmp.clone()),
            };
            assert!(tmp.exists());
        }
        assert!(!tmp.exists(), "ShmStagingGuard must remove temp dir on Drop");
    }

    #[cfg(unix)]
    #[test]
    fn inv_process_group_kill_reaps_grandchild_under_500ms() {
        // Spawn 2-level child tree: sh -> sleep 60; verify kill_process_group reaps grandchild cleanly.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 60 & echo $!; wait"]);
        let mut ch = spawn_in_group(&mut cmd).unwrap();
        let pgid = ch.id() as i32;
        let mut stdout = ch.stdout.take().unwrap();
        let mut buf = [0u8; 32];
        let n = stdout.read(&mut buf).unwrap_or(0);
        let grandchild_pid: i32 = String::from_utf8_lossy(&buf[..n])
            .trim()
            .parse()
            .unwrap_or(0);
        assert!(grandchild_pid > 0, "Expected grandchild pid from sh");

        let t0 = Instant::now();
        kill_process_group(pgid);
        let _ = ch.wait();
        unregister_pgid(pgid);
        assert!(t0.elapsed() < Duration::from_millis(500));

        // Verify grandchild is gone (ESRCH)
        let alive = unsafe { kill(grandchild_pid, 0) == 0 };
        assert!(!alive, "Grandchild process {grandchild_pid} leaked after kill_process_group");
    }

    #[test]
    fn inv_trx_and_vitest_json_parsers_extract_real_counts_and_reject_zero() {
        let trx_ok = r#"<TestRun><ResultSummary><Counters total="12" executed="10" passed="10" failed="0" error="0" /></ResultSummary></TestRun>"#;
        assert_eq!(
            parse_trx_counts(trx_ok),
            Some(TestRunCounts {
                total: 12,
                executed: 10,
                passed: 10,
                failed: 0,
                skipped: 2,
            })
        );
        let trx_zero = r#"<TestRun><ResultSummary><Counters total="0" executed="0" passed="0" failed="0" /></ResultSummary></TestRun>"#;
        assert_eq!(parse_trx_counts(trx_zero).map(|c| c.total), Some(0));
        assert!(parse_trx_counts("<TestRun />").is_none());

        let vitest_ok = r#"{"numTotalTests":8,"numPassedTests":7,"numFailedTests":0,"numPendingTests":1,"numTodoTests":0}"#;
        assert_eq!(
            parse_vitest_json_counts(vitest_ok),
            Some(TestRunCounts {
                total: 8,
                executed: 7,
                passed: 7,
                failed: 0,
                skipped: 1,
            })
        );
        let vitest_zero = r#"{"numTotalTests":0,"numPassedTests":0,"numFailedTests":0}"#;
        assert_eq!(parse_vitest_json_counts(vitest_zero).map(|c| c.total), Some(0));
        assert!(parse_vitest_json_counts("not json").is_none());
    }
}

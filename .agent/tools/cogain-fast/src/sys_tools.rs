use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const SHARED_PATHS: &[&str] = &[
    "AGENTS.md",
    "AI_RULES.md",
    "OPINION.md",
    ".agent/agents",
    ".agent/rules",
    ".agent/skills",
    ".agent/workflows",
    ".agent/harness/claude",
    ".agent/harness/codex",
    ".agent/harness/omp",
    ".agent/harness/agy",
    ".agent/harness/lsp",
    ".agent/harness/README.md",
    ".agent/contracts/agent-registry.json",
    ".agent/contracts/archetype-exemplars.json",
    ".agent/contracts/ast-ratchets.json",
    ".agent/contracts/cli-registry.json",
    ".agent/contracts/context-budget.json",
    ".agent/contracts/task-manifest.schema.json",
    ".agent/tools/cogain-fast",
    ".agent/scripts/ensure-rust-tools.sh",
    ".agent/scripts/cogain-fast.sh",
];

const OPTIONAL_SHARED_PATHS: &[&str] = &[".omp/agents", ".agents/agents"];

const LOCAL_LINKS: &[(&str, &str)] = &[
    ("CLAUDE.md", "AGENTS.md"),
    ("GEMINI.md", "AGENTS.md"),
    ("ANTIGRAVITY.md", "AGENTS.md"),
    (".claude/settings.json", ".agent/harness/claude/settings.json"),
    (".codex/config.toml", ".agent/harness/codex/config.toml"),
    (".codex/hooks.json", ".agent/harness/codex/hooks.json"),
    (".omp/WATCHDOG.md", ".agent/harness/omp/WATCHDOG.md"),
    (".omp/WATCHDOG.yml", ".agent/harness/omp/WATCHDOG.yml"),
    (".omp/config.yml", ".agent/harness/omp/config.yml"),
    (".omp/lsp.json", ".agent/harness/omp/lsp.json"),
    (".omp/rules", ".agent/harness/omp/rules"),
    (".omp/hooks", ".agent/harness/omp/hooks"),
    (".agents/hooks.json", ".agent/harness/agy/hooks.json"),
    (".agents/skills", ".agent/skills"),
    (".agents/workflows", ".agent/workflows"),
];

const PRIVATE_STATE: &[&str] = &[
    ".agent/planning",
    ".agent/archive",
    ".agent/artifacts",
    ".agent/reports",
    ".agent/scratch",
    ".agent/task-manifests",
];

fn print_treehouse_help() {
    println!(
        "Nối policy dùng chung vào Treehouse worktree (~/.treehouse); không dùng chung trạng thái riêng.

Cách dùng:
  cogain-fast treehouse (--all | --worktree <path>) [--seed] [--check] [-h|--help]"
    );
}

fn git_stdout(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("git failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

fn registered_worktrees(root: &Path) -> Result<BTreeSet<PathBuf>, String> {
    let raw = git_stdout(root, &["worktree", "list", "--porcelain", "-z"])?;
    let mut out = BTreeSet::new();
    for field in raw.split(|&b| b == 0) {
        if let Some(rest) = field.strip_prefix(b"worktree ") {
            let p = PathBuf::from(String::from_utf8_lossy(rest).into_owned());
            if let Ok(canon) = fs::canonicalize(&p) {
                out.insert(canon);
            }
        }
    }
    Ok(out)
}

fn treehouse_base_dir() -> Result<PathBuf, String> {
    let home = env::var("HOME").map_err(|_| "Thiếu biến môi trường HOME".to_string())?;
    let p = PathBuf::from(home).join(".treehouse");
    Ok(fs::canonicalize(&p).unwrap_or(p))
}

fn validate_worktree(
    root: &Path,
    target: &Path,
    registered: &BTreeSet<PathBuf>,
    treehouse_base: &Path,
) -> Result<(), String> {
    if !target.is_dir() || target == root || !registered.contains(target) {
        return Err(format!(
            "Không phải linked worktree đang tồn tại: {}",
            target.display()
        ));
    }
    if !target.starts_with(treehouse_base) {
        return Err(format!(
            "Từ chối worktree ngoài ~/.treehouse: {}",
            target.display()
        ));
    }
    let common_root = String::from_utf8_lossy(&git_stdout(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .trim()
    .to_string();
    let common_target = String::from_utf8_lossy(&git_stdout(
        target,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?)
    .trim()
    .to_string();
    let r_canon = fs::canonicalize(&common_root).unwrap_or_else(|_| PathBuf::from(common_root));
    let t_canon =
        fs::canonicalize(&common_target).unwrap_or_else(|_| PathBuf::from(common_target));
    if r_canon != t_canon {
        return Err(format!("Worktree không thuộc cùng repo: {}", target.display()));
    }
    Ok(())
}

fn relative_from(from_dir: &Path, to_path: &Path) -> PathBuf {
    let mut from_comps = from_dir.components().peekable();
    let mut to_comps = to_path.components().peekable();
    while let (Some(a), Some(b)) = (from_comps.peek(), to_comps.peek()) {
        if a != b {
            break;
        }
        from_comps.next();
        to_comps.next();
    }
    let mut out = PathBuf::new();
    for c in from_comps {
        if matches!(c, Component::Normal(_)) {
            out.push("..");
        }
    }
    for c in to_comps {
        out.push(c);
    }
    out
}

fn canonicalize_existing_ancestor(path: &Path) -> Result<PathBuf, String> {
    let mut cur = path;
    while !cur.exists() {
        cur = cur
            .parent()
            .ok_or_else(|| format!("Không tìm thấy parent cho {}", path.display()))?;
    }
    fs::canonicalize(cur).map_err(|e| format!("canonicalize failed: {e}"))
}

fn link_matches(dest: &Path, source: &Path) -> bool {
    let Ok(st) = fs::symlink_metadata(dest) else {
        return false;
    };
    if !st.file_type().is_symlink() {
        return false;
    }
    match (fs::canonicalize(dest), fs::canonicalize(source)) {
        (Ok(d), Ok(s)) => d == s,
        _ => false,
    }
}

fn build_link_plan(root: &Path, target: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let mut all_shared: Vec<&str> = SHARED_PATHS.to_vec();
    for &opt in OPTIONAL_SHARED_PATHS {
        if root.join(opt).exists() {
            all_shared.push(opt);
        }
    }
    let shared_set: BTreeSet<&str> = all_shared.iter().copied().collect();

    for &rel in &all_shared {
        let resolved = fs::canonicalize(root.join(rel))
            .map_err(|_| format!("Thiếu nguồn dùng chung bắt buộc: {rel}"))?;
        if !resolved.starts_with(root) {
            return Err(format!("Nguồn dùng chung thoát repo: {rel}"));
        }
    }
    for &(_, target_rel) in LOCAL_LINKS {
        let resolved = fs::canonicalize(root.join(target_rel))
            .map_err(|_| format!("Thiếu đích LOCAL_LINKS bắt buộc: {target_rel}"))?;
        if !resolved.starts_with(root) {
            return Err(format!("Nguồn dùng chung thoát repo: {target_rel}"));
        }
    }

    let mut sources: Vec<(&str, PathBuf)> =
        all_shared.iter().map(|&r| (r, root.join(r))).collect();
    for &(rel, src) in LOCAL_LINKS {
        sources.push((rel, target.join(src)));
    }

    let mut plan = Vec::new();
    for (rel, source) in sources {
        let dest = target.join(rel);
        if link_matches(&dest, &source) {
            continue;
        }
        let parent = dest
            .parent()
            .ok_or_else(|| format!("Đích không có parent: {}", dest.display()))?;
        let anc = canonicalize_existing_ancestor(parent)?;
        if !anc.starts_with(target) {
            return Err(format!(
                "Từ chối ghi qua parent symlink ngoài worktree: {}",
                parent.display()
            ));
        }
        if !anc.is_dir() {
            return Err(format!("Parent không phải thư mục: {}", anc.display()));
        }
        let link_val = if shared_set.contains(rel) {
            source
        } else {
            relative_from(parent, &source)
        };
        plan.push((dest, link_val));
    }
    Ok(plan)
}

fn share_worktree(root: &Path, target: &Path, check_only: bool) -> Result<(), String> {
    let plan = build_link_plan(root, target)?;
    if plan.is_empty() {
        println!("Đã dùng đúng nguồn chung: {}", target.display());
        return Ok(());
    }
    if check_only {
        println!(
            "[check] Sẽ nối {} đường dẫn trên: {}",
            plan.len(),
            target.display()
        );
        return Ok(());
    }

    let parent_dir = target
        .parent()
        .ok_or_else(|| "Target không có parent".to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let backup = parent_dir.join(format!("harness-shared-backup.{}.{stamp}", std::process::id()));
    fs::create_dir_all(&backup).map_err(|e| format!("Không tạo được backup: {e}"))?;

    let mut applied: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = Vec::new();
    let op_res: Result<(), String> = (|| {
        for (dest, link_val) in &plan {
            if let Some(p) = dest.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let original = if fs::symlink_metadata(dest).is_ok() {
                let rel = dest.strip_prefix(target).map_err(|e| e.to_string())?;
                let orig = backup.join(rel);
                if let Some(op) = orig.parent() {
                    fs::create_dir_all(op).map_err(|e| e.to_string())?;
                }
                fs::rename(dest, &orig).map_err(|e| e.to_string())?;
                Some(orig)
            } else {
                None
            };
            applied.push((dest.clone(), link_val.clone(), original));
            symlink(link_val, dest).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();

    if let Err(err) = op_res {
        let mut rollback_errs = Vec::new();
        for (dest, link_val, original) in applied.into_iter().rev() {
            if let Ok(st) = fs::symlink_metadata(&dest) {
                if !st.file_type().is_symlink() || fs::read_link(&dest).ok().as_ref() != Some(&link_val) {
                    rollback_errs.push(format!("Đích đã đổi khi rollback: {}", dest.display()));
                    continue;
                }
                if let Err(e) = fs::remove_file(&dest) {
                    rollback_errs.push(e.to_string());
                    continue;
                }
            }
            if let Some(orig) = original {
                if let Err(e) = fs::rename(orig, dest) {
                    rollback_errs.push(e.to_string());
                }
            }
        }
        return Err(format!(
            "Không nối xong {}; backup: {}. {err} {}",
            target.display(),
            backup.display(),
            rollback_errs.join("; ")
        ));
    }

    println!("Đã nối {} đường dẫn: {}", plan.len(), target.display());
    println!("Bản trước chuyển đổi: {}", backup.display());
    Ok(())
}

fn excluded_seed_path(rel_posix: &str) -> bool {
    SHARED_PATHS
        .iter()
        .chain(OPTIONAL_SHARED_PATHS.iter())
        .chain(LOCAL_LINKS.iter().map(|(k, _)| k))
        .chain(PRIVATE_STATE.iter())
        .any(|p| rel_posix == *p || rel_posix.starts_with(&format!("{p}/")))
}

fn copy_seed_tree(root: &Path, src: &Path, target: &Path) -> io::Result<()> {
    let rel = src
        .strip_prefix(root)
        .unwrap_or(src)
        .to_string_lossy()
        .replace('\\', "/");
    if excluded_seed_path(&rel) {
        return Ok(());
    }
    let dest = target.join(&rel);
    if fs::symlink_metadata(&dest)
        .map(|s| s.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Ok(());
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        if dest.exists() && !dest.is_dir() {
            return Ok(());
        }
        fs::create_dir_all(&dest)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_seed_tree(root, &entry.path(), target)?;
        }
    } else if meta.is_file() && fs::symlink_metadata(&dest).is_err() {
        if let Some(p) = dest.parent() {
            fs::create_dir_all(p)?;
        }
        fs::copy(src, &dest)?;
    }
    Ok(())
}

fn seed_worktree(root: &Path, target: &Path) -> Result<(), String> {
    let manifest = root.join(".worktreeinclude");
    let raw = fs::read_to_string(&manifest).map_err(|e| format!("Không đọc được .worktreeinclude: {e}"))?;
    for line in raw.lines() {
        let pat = line.trim();
        if pat.is_empty() || pat.starts_with('#') {
            continue;
        }
        let p = Path::new(pat);
        if p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(format!("Pattern seed không nằm trong repo: {pat}"));
        }
        let clean = pat.trim_end_matches('/').trim_end_matches("/**").trim_end_matches("/*");
        let src = root.join(clean);
        if src.exists() {
            copy_seed_tree(root, &src, target).map_err(|e| e.to_string())?;
        }
    }
    println!(
        "Đã seed file riêng còn thiếu theo .worktreeinclude: {}",
        target.display()
    );
    Ok(())
}

pub fn run_treehouse(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_treehouse_help();
        return EXIT_OK;
    }
    let mut all = false;
    let mut worktree: Option<PathBuf> = None;
    let mut seed = false;
    let mut check_only = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--all" => all = true,
            "--seed" => seed = true,
            "--check" => check_only = true,
            "--worktree" if i + 1 < args.len() => {
                i += 1;
                worktree = Some(PathBuf::from(&args[i]));
            }
            other => {
                eprintln!("✖ Tham số không hợp lệ: {other}");
                return EXIT_INVALID_ARGS;
            }
        }
        i += 1;
    }
    if all && worktree.is_some() {
        eprintln!("✖ Không kết hợp --all và --worktree.");
        return EXIT_INVALID_ARGS;
    }
    if !all && worktree.is_none() && !check_only {
        eprintln!("✖ Cần truyền --all hoặc --worktree <path>.");
        return EXIT_INVALID_ARGS;
    }
    if check_only && !all && worktree.is_none() {
        all = true;
    }
    if seed && all {
        eprintln!("✖ --seed chỉ dùng với --worktree.");
        return EXIT_INVALID_ARGS;
    }

    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((e, c)) => {
            eprintln!("✖ {e}");
            return c;
        }
    };
    let registered = match registered_worktrees(&root) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Không hoàn tất chia sẻ harness: {e}");
            return EXIT_FAIL;
        }
    };
    let treehouse_base = match treehouse_base_dir() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Không hoàn tất chia sẻ harness: {e}");
            return EXIT_FAIL;
        }
    };

    let targets: Vec<PathBuf> = if all {
        registered
            .iter()
            .filter(|p| *p != &root && p.is_dir() && p.starts_with(&treehouse_base))
            .cloned()
            .collect()
    } else {
        let wt = worktree.unwrap();
        match fs::canonicalize(&wt) {
            Ok(c) => vec![c],
            Err(e) => {
                eprintln!("Không hoàn tất chia sẻ harness: {e}");
                return EXIT_FAIL;
            }
        }
    };

    for t in &targets {
        if let Err(e) = validate_worktree(&root, t, &registered, &treehouse_base) {
            eprintln!("Không hoàn tất chia sẻ harness: {e}");
            return EXIT_FAIL;
        }
        if let Err(e) = build_link_plan(&root, t) {
            eprintln!("Không hoàn tất chia sẻ harness: {e}");
            return EXIT_FAIL;
        }
    }
    for t in &targets {
        if let Err(e) = share_worktree(&root, t, check_only) {
            eprintln!("Không hoàn tất chia sẻ harness: {e}");
            return EXIT_FAIL;
        }
        if seed && !check_only {
            if let Err(e) = seed_worktree(&root, t) {
                eprintln!("Không hoàn tất chia sẻ harness: {e}");
                return EXIT_FAIL;
            }
        }
    }

    println!(
        "Hoàn tất: {} Treehouse; không generate profile, không chạy app/build/test.",
        targets.len()
    );
    EXIT_OK
}

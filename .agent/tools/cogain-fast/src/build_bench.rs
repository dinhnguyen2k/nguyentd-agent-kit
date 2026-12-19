//! `cogain-fast bench-build`: đo build .NET trong treehouse tạm và luôn dọn sau khi xong.
//!
//! Bất biến: worktree `~/.treehouse/bench-build-<pid>` do lệnh này tạo phải biến mất khi kết thúc
//! (`Drop`), kể cả khi lỗi/panic. Nếu tiến trình bị giết cứng (SIGKILL), lần chạy sau tự dọn
//! các worktree `bench-build-<pid>` có pid đã chết (`prune_stale`) hoặc dùng `--prune`.

use crate::common::{resolve_target_root, EXIT_FAIL, EXIT_INVALID_ARGS, EXIT_OK};
use serde_json::json;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PREFIX: &str = "bench-build-";
const DEFAULT_CSPROJ: &str = "backend/tests/ServiceDesk.UnitTests/ServiceDesk.UnitTests.csproj";

fn print_help() {
    println!(
        "Dùng: cogain-fast bench-build [--csproj <path>] [--runs N] [--timeout <giây>] [--json] [--prune]

Tạo worktree tạm ~/.treehouse/bench-build-<pid> từ HEAD, restore rồi build `--no-incremental`
N lần (mặc định 1), in thời gian restore/build, tải nền trước-sau, số cảnh báo MSB3026 (file bị khóa).
Luôn dọn worktree khi kết thúc. Chỉ thấy phần đã commit (HEAD), không thấy thay đổi chưa commit.
  --prune   chỉ dọn các worktree bench-build-* mồ côi (pid đã chết) rồi thoát"
    );
}

struct Opts {
    csproj: String,
    runs: u32,
    timeout: Duration,
    json: bool,
    prune_only: bool,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        csproj: DEFAULT_CSPROJ.into(),
        runs: 1,
        timeout: Duration::from_secs(290),
        json: false,
        prune_only: false,
    };
    let mut i = 0;
    while i < args.len() {
        let value = || args.get(i + 1).cloned().ok_or_else(|| format!("Thiếu giá trị cho {}", args[i]));
        match args[i].as_str() {
            "--csproj" => {
                o.csproj = value()?;
                i += 1;
            }
            "--runs" => {
                o.runs = value()?.parse().map_err(|_| "--runs phải là số".to_string())?;
                if o.runs == 0 {
                    return Err("--runs phải >= 1".into());
                }
                i += 1;
            }
            "--timeout" => {
                let s: u64 = value()?.parse().map_err(|_| "--timeout phải là số giây".to_string())?;
                o.timeout = Duration::from_secs(s);
                i += 1;
            }
            "--json" => o.json = true,
            "--prune" => o.prune_only = true,
            other => return Err(format!("Tham số không hợp lệ: {other}")),
        }
        i += 1;
    }
    Ok(o)
}

fn git(root: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git {} lỗi: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Worktree tạm; `Drop` luôn gỡ worktree và thư mục.
struct TempTreehouse {
    root: PathBuf,
    path: PathBuf,
}

impl TempTreehouse {
    fn create(root: &Path, base: &Path) -> Result<Self, String> {
        fs::create_dir_all(base).map_err(|e| format!("tạo {}: {e}", base.display()))?;
        let path = base.join(format!("{PREFIX}{}", std::process::id()));
        git(
            root,
            &["worktree", "add", "--detach", &path.to_string_lossy(), "HEAD"],
        )?;
        Ok(Self { root: root.into(), path })
    }
}

impl Drop for TempTreehouse {
    fn drop(&mut self) {
        let _ = git(&self.root, &["worktree", "remove", "--force", &self.path.to_string_lossy()]);
        let _ = fs::remove_dir_all(&self.path);
        let _ = git(&self.root, &["worktree", "prune"]);
    }
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Dọn worktree `bench-build-<pid>` có pid đã chết. Trả về số thư mục đã dọn.
fn prune_stale(root: &Path, base: &Path) -> usize {
    let Ok(rd) = fs::read_dir(base) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(pid) = name.strip_prefix(PREFIX).and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == std::process::id() || pid_alive(pid) {
            continue;
        }
        let p = e.path();
        let _ = git(root, &["worktree", "remove", "--force", &p.to_string_lossy()]);
        let _ = fs::remove_dir_all(&p);
        n += 1;
    }
    let _ = git(root, &["worktree", "prune"]);
    n
}

/// Đếm tiến trình có dòng lệnh chứa `needle` (đọc /proc, không gọi pgrep).
fn count_procs(needle: &str) -> usize {
    let Ok(rd) = fs::read_dir("/proc") else { return 0 };
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter(|e| {
            fs::read(e.path().join("cmdline"))
                .map(|b| String::from_utf8_lossy(&b).contains(needle))
                .unwrap_or(false)
        })
        .count()
}

struct Load {
    load1: f64,
    msbuild: usize,
    testhost: usize,
}

impl Load {
    fn snapshot() -> Self {
        let load1 = fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()))
            .unwrap_or(0.0);
        Self { load1, msbuild: count_procs("MSBuild.dll"), testhost: count_procs("testhost") }
    }

    /// Ngưỡng dùng khi đo thủ công: load1 < 1,5 và không có build/test khác.
    fn label(&self) -> &'static str {
        if self.load1 < 1.5 && self.msbuild == 0 && self.testhost == 0 {
            "rảnh"
        } else {
            "có phiên khác"
        }
    }
}

struct Step {
    secs: f64,
    ok: bool,
    output: String,
}

fn run_timed(cmd: &mut Command, timeout: Duration) -> Step {
    let start = Instant::now();
    let mut child = match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Step { secs: 0.0, ok: false, output: format!("spawn: {e}") },
    };
    // Đọc output ở luồng riêng để pipe không nghẽn khi chờ.
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        if let Some(o) = so.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        if let Some(e) = se.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(_) => break false,
        }
    };
    let output = reader.join().unwrap_or_default();
    Step { secs: start.elapsed().as_secs_f64(), ok, output }
}

fn count(output: &str, needle: &str) -> usize {
    output.lines().filter(|l| l.contains(needle)).count()
}

pub fn run(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return EXIT_OK;
    }
    let o = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("✖ {e}");
            return EXIT_INVALID_ARGS;
        }
    };
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((e, c)) => {
            eprintln!("✖ {e}");
            return c;
        }
    };
    let Ok(home) = env::var("HOME") else {
        eprintln!("✖ Thiếu biến môi trường HOME");
        return EXIT_FAIL;
    };
    let base = PathBuf::from(home).join(".treehouse");
    let pruned = prune_stale(&root, &base);
    if o.prune_only {
        println!("Đã dọn {pruned} worktree bench-build mồ côi.");
        return EXIT_OK;
    }
    if pruned > 0 {
        eprintln!("Đã dọn {pruned} worktree bench-build mồ côi.");
    }

    let (before, restore, runs) = {
        let th = match TempTreehouse::create(&root, &base) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("✖ {e}");
                return EXIT_FAIL;
            }
        };
        let csproj = th.path.join(&o.csproj);
        if !csproj.is_file() {
            eprintln!("✖ Không thấy {} trong HEAD.", o.csproj);
            return EXIT_INVALID_ARGS;
        }
        let before = Load::snapshot();
        let restore = run_timed(
            Command::new("dotnet").arg("restore").arg(&csproj).arg("-v:q").current_dir(&th.path),
            o.timeout,
        );
        let mut runs = Vec::new();
        if restore.ok {
            for _ in 0..o.runs {
                let pre = Load::snapshot();
                let b = run_timed(
                    Command::new("dotnet")
                        .arg("build")
                        .arg(&csproj)
                        .args([
                            "--no-restore",
                            "--no-incremental",
                            "-nodeReuse:false",
                            "-v:q",
                            "-clp:Summary",
                        ])
                        .current_dir(&th.path),
                    o.timeout,
                );
                let post = Load::snapshot();
                runs.push((pre, post, b));
            }
        } else {
            eprintln!("✖ Restore lỗi hoặc quá {}s:\n{}", o.timeout.as_secs(), restore.output.trim());
        }
        (before, restore, runs)
        // `th` bị drop ở đây: dọn worktree trước khi in kết quả.
    };
    let left = base.join(format!("{PREFIX}{}", std::process::id())).exists();

    if o.json {
        let r: Vec<_> = runs
            .iter()
            .map(|(pre, post, b)| {
                json!({
                    "label": pre.label(), "load1_pre": pre.load1, "load1_post": post.load1,
                    "msbuild_pre": pre.msbuild, "testhost_pre": pre.testhost,
                    "build_secs": b.secs, "ok": b.ok,
                    "msb3026": count(&b.output, "MSB3026"),
                })
            })
            .collect();
        println!(
            "{}",
            json!({"restore_secs": restore.secs, "restore_ok": restore.ok, "load_before": before.load1,
                   "runs": r, "leftover_worktree": left})
        );
    } else {
        println!(
            "Restore: {:.1}s (ok={}), tải nền trước: {} (load1 {:.2})",
            restore.secs, restore.ok, before.label(), before.load1
        );
        println!("| Lần | Tải nền | load1 trước→sau | MSBuild/testhost | Build (s) | MSB3026 | Kết quả |");
        println!("|---|---|---|---|---|---|---|");
        for (i, (pre, post, b)) in runs.iter().enumerate() {
            println!(
                "| {} | {} | {:.2}→{:.2} | {}/{} | {:.1} | {} | {} |",
                i + 1,
                pre.label(),
                pre.load1,
                post.load1,
                pre.msbuild,
                pre.testhost,
                b.secs,
                count(&b.output, "MSB3026"),
                if b.ok { "ok" } else { "lỗi" }
            );
        }
        println!("Worktree bench-build còn sót sau khi dọn: {}", if left { "CÓ" } else { "không" });
    }
    if !left && restore.ok && runs.iter().all(|r| r.2.ok) {
        EXIT_OK
    } else {
        EXIT_FAIL
    }
}

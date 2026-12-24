// Cổng gate Node: chạy `scripts/gate/*.mjs` lấy từ git ref (origin/develop) qua worker `gate-worker.mjs`.
// Đường lạnh: mỗi lần kiểm spawn một worker, gửi cả lô NDJSON, đọc đủ kết quả trong hạn cứng.
// Không kiểm được (không có node, worker chết, quá hạn, gate lỗi) thì trả `Unavailable`, không bao giờ báo đạt.
use crate::intel_engine::LintViolation;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

pub const GATE_REF: &str = "origin/develop";
const HARD_DEADLINE: Duration = Duration::from_millis(2500);

pub enum GateOutcome {
    Checked(Vec<LintViolation>),
    Unavailable(String),
}

/// Tệp thuộc phạm vi gate: FE `frontend/**` đuôi ts/tsx/mts/cts, BE `backend/src/**/*.cs`.
pub fn is_gate_scope(rel: &str) -> bool {
    let l = rel.to_ascii_lowercase();
    (l.starts_with("frontend/") && [".ts", ".tsx", ".mts", ".cts"].iter().any(|e| l.ends_with(e)))
        || (l.starts_with("backend/src/") && l.ends_with(".cs"))
}

/// Kiểm các tệp `files` (đường dẫn tương đối với `root`) so với `base`, rule lấy từ `GATE_REF`.
pub fn check_gate(root: &Path, files: &[String], base: &str) -> GateOutcome {
    let home = match home_of(root) {
        Ok(h) => h,
        Err(e) => return GateOutcome::Unavailable(e),
    };
    let worker = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("gate-worker.mjs");
    if !worker.is_file() {
        return GateOutcome::Unavailable(format!("thiếu {}", worker.display()));
    }
    let run = GateRun { node: "node", worker: &worker, home: &home, ref_name: GATE_REF, deadline: HARD_DEADLINE };
    check_gate_with(&run, root, files, base)
}

/// Tham số chạy worker; tách ra để test thay node, worker, home, ref và hạn.
pub struct GateRun<'a> {
    pub node: &'a str,
    pub worker: &'a Path,
    pub home: &'a Path,
    pub ref_name: &'a str,
    pub deadline: Duration,
}

pub fn check_gate_with(run: &GateRun, root: &Path, files: &[String], base: &str) -> GateOutcome {
    let scope: Vec<&String> = files.iter().filter(|f| is_gate_scope(f) && root.join(f).is_file()).collect();
    if scope.is_empty() {
        return GateOutcome::Checked(Vec::new());
    }
    let started = Instant::now();
    let mut last = String::new();
    // Stale (gate đổi giữa chừng) hoặc worker thoát sớm: thử lại đúng một lần, trong cùng hạn.
    for _ in 0..2 {
        let left = run.deadline.saturating_sub(started.elapsed());
        match run_batch(run, root, &scope, base, left) {
            Batch::Done(v) => return GateOutcome::Checked(v),
            Batch::Fail(reason) => return GateOutcome::Unavailable(reason),
            Batch::Retry(reason) => last = reason,
        }
    }
    GateOutcome::Unavailable(last)
}

enum Batch {
    Done(Vec<LintViolation>),
    Fail(String),
    Retry(String),
}

fn run_batch(run: &GateRun, root: &Path, files: &[&String], base: &str, timeout: Duration) -> Batch {
    let mut child = match Command::new(run.node)
        .arg(run.worker)
        .arg(run.home)
        .arg(run.ref_name)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Batch::Fail(format!("không chạy được node `{}`: {e}", run.node)),
    };
    let mut stdin = child.stdin.take().expect("stdin piped");
    let stdout = child.stdout.take().expect("stdout piped");
    let requests: Vec<String> = files
        .iter()
        .enumerate()
        .map(|(id, f)| json!({"id": id, "root": root, "file": f, "base": base}).to_string())
        .collect();
    // Ghi lô trên luồng riêng để không khóa khi stdout đầy; đóng stdin để worker tự thoát sau khi xong.
    thread::spawn(move || {
        for r in requests {
            if writeln!(stdin, "{r}").is_err() {
                return;
            }
        }
    });
    // Đọc theo `\n` (BufRead::lines); không dùng readline vì U+2028/U+2029 có thể nằm trong chuỗi JSON.
    let (tx, rx) = mpsc::channel::<Option<String>>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(Some(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(None);
    });

    let outcome = collect(&rx, files, timeout);
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

fn collect(rx: &mpsc::Receiver<Option<String>>, files: &[&String], timeout: Duration) -> Batch {
    let started = Instant::now();
    let mut ready = false;
    let mut answered = vec![false; files.len()];
    let mut out = Vec::new();
    while answered.iter().any(|a| !a) {
        let left = timeout.saturating_sub(started.elapsed());
        let msg = match rx.recv_timeout(left) {
            Ok(Some(line)) => line,
            Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                return Batch::Retry("gate-worker thoát trước khi trả đủ kết quả".into());
            }
            Err(RecvTimeoutError::Timeout) => {
                return Batch::Fail(format!("gate-worker quá hạn {} ms", timeout.as_millis()));
            }
        };
        let Ok(v) = serde_json::from_str::<Value>(&msg) else {
            return Batch::Fail("gate-worker trả dòng không phải JSON".into());
        };
        if !ready {
            if v.get("ready").and_then(Value::as_bool) != Some(true) {
                return Batch::Fail("gate-worker không báo sẵn sàng".into());
            }
            ready = true;
            continue;
        }
        if v.get("stale").and_then(Value::as_bool) == Some(true) {
            return Batch::Retry("gate đổi trong lúc kiểm".into());
        }
        let Some(idx) = v.get("id").and_then(Value::as_u64).map(|i| i as usize).filter(|&i| i < files.len()) else {
            return Batch::Fail("gate-worker trả id không hợp lệ".into());
        };
        if let Some(err) = v.get("error").and_then(Value::as_str) {
            return Batch::Fail(format!("gate lỗi ở {}: {err}", files[idx]));
        }
        let Some(list) = v.get("violations").and_then(Value::as_array) else {
            return Batch::Fail("gate-worker thiếu violations".into());
        };
        for item in list {
            match to_violation(item) {
                Some(lv) => out.push(lv),
                None => return Batch::Fail(format!("gate trả vi phạm thiếu trường ở {}", files[idx])),
            }
        }
        answered[idx] = true;
    }
    Batch::Done(out)
}

fn to_violation(v: &Value) -> Option<LintViolation> {
    Some(LintViolation {
        rule: v.get("rule")?.as_str()?.to_string(),
        file: v.get("file")?.as_str()?.to_string(),
        line: v.get("line")?.as_u64()? as usize,
        message: v.get("reason")?.as_str()?.to_string(),
        warn: v.get("warn").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Checkout chính: thư mục cha của git common dir (worktree trỏ về cùng `.git`).
fn home_of(root: &Path) -> Result<PathBuf, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .map_err(|e| format!("không chạy được git: {e}"))?;
    if !out.status.success() {
        return Err(format!("{} không phải repo git", root.display()));
    }
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    common
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("git common dir không có thư mục cha: {}", common.display()))
}

/// Gốc so sánh của cổng: merge-base của `reference` với HEAD.
pub fn merge_base_with_head(root: &Path, reference: &str) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["merge-base", reference, "HEAD"])
        .output()
        .map_err(|e| format!("không chạy được git: {e}"))?;
    if !out.status.success() {
        return Err(format!("không tìm được merge-base của {reference} với HEAD"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    // Gate giả: đánh dấu dòng thêm chứa BADTOKEN (FE) hoặc BADTOKEN/WARNTOKEN (BE).
    const FAKE_FE: &str = r#"export function analyzeDiff(diffText) {
  const out = [];
  let file = '';
  let line = 0;
  for (const raw of diffText.split('\n')) {
    if (raw.startsWith('+++ b/')) { file = raw.slice(6); continue; }
    const h = /^@@ -\d+(?:,\d+)? \+(\d+)/.exec(raw);
    if (h) { line = Number(h[1]); continue; }
    if (raw.startsWith('+') && !raw.startsWith('+++')) {
      if (raw.includes('BADTOKEN')) out.push({ file, line, reason: `[fake-rule] ${raw.slice(1)}` });
      line += 1;
    }
  }
  return out;
}
"#;

    const FAKE_BE: &str = r#"export function analyzeBackendDiff({ entries, diffOutput }) {
  const errors = [];
  const warnings = [];
  const file = entries[0].path;
  let line = 0;
  for (const raw of diffOutput.split('\n')) {
    const h = /^@@ -\d+(?:,\d+)? \+(\d+)/.exec(raw);
    if (h) { line = Number(h[1]); continue; }
    if (raw.startsWith('+') && !raw.startsWith('+++')) {
      if (raw.includes('BADTOKEN')) errors.push({ file, line, rule: 'fake-be-error', lines: [raw.slice(1)] });
      if (raw.includes('WARNTOKEN')) warnings.push({ file, lineNumbers: [line], rule: 'fake-be-warn', lines: [raw.slice(1)] });
      line += 1;
    }
  }
  return { errors, warnings };
}
"#;

    /// Repo git tạm; tự xóa khi rơi khỏi phạm vi.
    struct Repo {
        dir: PathBuf,
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl Repo {
        fn new() -> Repo {
            let n = SEQ.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!("gate-worker-test-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let r = Repo { dir };
            r.git(&["init", "-q", "-b", "main"]);
            r.git(&["config", "user.email", "t@t"]);
            r.git(&["config", "user.name", "t"]);
            r.git(&["config", "commit.gpgsign", "false"]);
            r
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git").arg("-C").arg(&self.dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.dir.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content).unwrap();
        }

        fn commit(&self, msg: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", msg]);
        }

        fn install_gate(&self) {
            self.write("scripts/gate/fe-diff-rules.mjs", FAKE_FE);
            self.write("scripts/gate/be-conventions.mjs", FAKE_BE);
        }

        fn run<'a>(&'a self, worker: &'a Path, node: &'a str) -> GateRun<'a> {
            GateRun { node, worker, home: &self.dir, ref_name: "develop", deadline: Duration::from_secs(20) }
        }
    }

    fn real_worker() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("gate-worker.mjs")
    }

    /// Worker giả viết vào repo; trả đường dẫn tới tệp đó.
    fn fake_worker(repo: &Repo, name: &str, src: &str) -> PathBuf {
        repo.write(name, src);
        repo.dir.join(name)
    }

    fn violations(out: GateOutcome) -> Vec<LintViolation> {
        match out {
            GateOutcome::Checked(v) => v,
            GateOutcome::Unavailable(r) => panic!("phải kiểm được, lại Unavailable: {r}"),
        }
    }

    fn reason(out: GateOutcome) -> String {
        match out {
            GateOutcome::Unavailable(r) => r,
            GateOutcome::Checked(v) => panic!("không được báo đạt khi không kiểm được, lại Checked({} vi phạm)", v.len()),
        }
    }

    /// Repo có gate trên nhánh `develop`, còn checkout `main` không có scripts/gate.
    fn repo_with_gate_only_on_develop() -> Repo {
        let r = Repo::new();
        r.write("frontend/app/a.tsx", "export const a = 1;\n");
        r.commit("base");
        r.git(&["checkout", "-q", "-b", "develop"]);
        r.install_gate();
        r.commit("gate");
        r.git(&["checkout", "-q", "main"]);
        r
    }

    #[test]
    fn gate_worker_reads_rule_from_ref_not_from_checkout() {
        // I1: checkout không có scripts/gate, rule vẫn lấy từ ref nên dòng BADTOKEN phải bị bắt.
        let r = repo_with_gate_only_on_develop();
        r.write("frontend/app/a.tsx", "export const a = 1;\nconst x = BADTOKEN;\n");
        let v = violations(check_gate_with(&r.run(&real_worker(), "node"), &r.dir, &["frontend/app/a.tsx".into()], "HEAD"));
        assert_eq!(v.len(), 1, "phải bắt đúng một vi phạm từ rule ở ref");
        assert_eq!((v[0].rule.as_str(), v[0].file.as_str(), v[0].line), ("fake-rule", "frontend/app/a.tsx", 2));
    }

    #[test]
    fn gate_worker_missing_node_is_unavailable_not_pass() {
        let r = repo_with_gate_only_on_develop();
        r.write("frontend/app/a.tsx", "BADTOKEN\n");
        let reason = reason(check_gate_with(
            &r.run(&real_worker(), "/nonexistent/node-bin"),
            &r.dir,
            &["frontend/app/a.tsx".into()],
            "HEAD",
        ));
        assert!(reason.contains("không chạy được node"), "lý do: {reason}");
    }

    #[test]
    fn gate_worker_error_response_is_unavailable_not_pass() {
        let r = repo_with_gate_only_on_develop();
        r.write("frontend/app/a.tsx", "BADTOKEN\n");
        let w = fake_worker(
            &r,
            "fake-error.mjs",
            "process.stdout.write(JSON.stringify({ready:true,gateTree:'x'})+'\\n');\n\
             let b='';process.stdin.setEncoding('utf8');\n\
             process.stdin.on('data',d=>{b+=d;let i;while((i=b.indexOf('\\n'))>=0){const q=JSON.parse(b.slice(0,i));b=b.slice(i+1);\
             process.stdout.write(JSON.stringify({id:q.id,error:'boom'})+'\\n');}});\n",
        );
        let reason = reason(check_gate_with(&r.run(&w, "node"), &r.dir, &["frontend/app/a.tsx".into()], "HEAD"));
        assert!(reason.contains("boom"), "lý do: {reason}");
    }

    #[test]
    fn gate_worker_exit_without_answer_is_unavailable() {
        let r = repo_with_gate_only_on_develop();
        r.write("frontend/app/a.tsx", "BADTOKEN\n");
        let w = fake_worker(&r, "fake-exit.mjs", "process.exit(3);\n");
        let reason = reason(check_gate_with(&r.run(&w, "node"), &r.dir, &["frontend/app/a.tsx".into()], "HEAD"));
        assert!(reason.contains("thoát"), "lý do: {reason}");
    }

    #[test]
    fn gate_worker_hung_worker_hits_deadline_and_is_unavailable() {
        let r = repo_with_gate_only_on_develop();
        r.write("frontend/app/a.tsx", "BADTOKEN\n");
        let w = fake_worker(&r, "fake-hang.mjs", "setInterval(() => {}, 1000);\n");
        let mut run = r.run(&w, "node");
        run.deadline = Duration::from_millis(400);
        let started = Instant::now();
        let reason = reason(check_gate_with(&run, &r.dir, &["frontend/app/a.tsx".into()], "HEAD"));
        assert!(reason.contains("quá hạn"), "lý do: {reason}");
        assert!(started.elapsed() < Duration::from_secs(2), "phải dừng theo hạn, không chờ worker treo");
    }

    #[test]
    fn gate_worker_stale_gate_restarts_once_then_unavailable() {
        let r = repo_with_gate_only_on_develop();
        r.write("frontend/app/a.tsx", "BADTOKEN\n");
        let w = fake_worker(
            &r,
            "fake-stale.mjs",
            "process.stdout.write(JSON.stringify({ready:true,gateTree:'x'})+'\\n');\n\
             let b='';process.stdin.setEncoding('utf8');\n\
             process.stdin.on('data',d=>{b+=d;let i;while((i=b.indexOf('\\n'))>=0){const q=JSON.parse(b.slice(0,i));b=b.slice(i+1);\
             process.stdout.write(JSON.stringify({id:q.id,stale:true})+'\\n');}});\n",
        );
        let reason = reason(check_gate_with(&r.run(&w, "node"), &r.dir, &["frontend/app/a.tsx".into()], "HEAD"));
        assert!(reason.contains("đổi"), "lý do: {reason}");
    }

    #[test]
    fn gate_worker_renamed_fe_file_reports_nothing_for_old_code() {
        // I3 + đổi tên: nội dung BADTOKEN có sẵn ở commit cũ, đổi tên không được báo lại.
        let r = Repo::new();
        r.install_gate();
        r.write("frontend/app/old.tsx", "const x = BADTOKEN;\n");
        r.commit("old");
        r.git(&["mv", "frontend/app/old.tsx", "frontend/app/new.tsx"]);
        r.commit("rename");
        r.git(&["branch", "develop", "HEAD"]);
        let v = violations(check_gate_with(&r.run(&real_worker(), "node"), &r.dir, &["frontend/app/new.tsx".into()], "HEAD~1"));
        assert!(v.is_empty(), "đổi tên không được báo mã cũ, lại có {v:?}");
    }

    #[test]
    fn gate_worker_reports_only_added_lines_and_untracked_files() {
        // I3: dòng BADTOKEN cũ không báo lại; chỉ dòng thêm mới và tệp mới chưa add được báo.
        let r = Repo::new();
        r.install_gate();
        r.write("frontend/app/a.tsx", "const old = BADTOKEN;\nok\n");
        r.commit("base");
        r.git(&["branch", "develop", "HEAD"]);
        r.write("frontend/app/a.tsx", "const old = BADTOKEN;\nok\nconst fresh = BADTOKEN;\n");
        r.write("frontend/app/b.tsx", "BADTOKEN\n");
        let v = violations(check_gate_with(
            &r.run(&real_worker(), "node"),
            &r.dir,
            &["frontend/app/a.tsx".into(), "frontend/app/b.tsx".into()],
            "HEAD",
        ));
        let got: Vec<(&str, usize)> = v.iter().map(|x| (x.file.as_str(), x.line)).collect();
        assert_eq!(got, vec![("frontend/app/a.tsx", 3), ("frontend/app/b.tsx", 1)]);
    }

    #[test]
    fn gate_worker_u2028_in_path_and_message_keeps_following_ids_aligned() {
        // I4: U+2028 trong đường dẫn và thông điệp không được làm lệch id của request sau.
        let r = repo_with_gate_only_on_develop();
        let odd = "frontend/app/a\u{2028}x.tsx";
        r.write(odd, "const s = 'p\u{2028}q' + BADTOKEN;\n");
        r.write("frontend/app/c.tsx", "BADTOKEN\n");
        let v = violations(check_gate_with(
            &r.run(&real_worker(), "node"),
            &r.dir,
            &[odd.into(), "frontend/app/c.tsx".into()],
            "HEAD",
        ));
        assert_eq!(v.len(), 2, "cả hai request phải có kết quả: {v:?}");
        assert_eq!(v[0].file, odd);
        assert!(v[0].message.contains('\u{2028}'), "thông điệp phải giữ nguyên U+2028");
        assert_eq!(v[1].file, "frontend/app/c.tsx");
    }

    #[test]
    fn gate_worker_backend_warning_is_marked_warn_and_error_is_not() {
        let r = Repo::new();
        r.install_gate();
        r.commit("gate");
        r.git(&["branch", "develop", "HEAD"]);
        r.write("backend/src/A/B.cs", "class B { BADTOKEN WARNTOKEN }\n");
        let v = violations(check_gate_with(&r.run(&real_worker(), "node"), &r.dir, &["backend/src/A/B.cs".into()], "HEAD"));
        let err = v.iter().find(|x| x.rule == "fake-be-error").expect("thiếu lỗi BE");
        let warn = v.iter().find(|x| x.rule == "fake-be-warn").expect("thiếu cảnh báo BE");
        assert!(!err.warn && warn.warn);
    }

    #[test]
    fn gate_worker_scope_covers_mts_cts_and_backend_src_only() {
        for ok in ["frontend/x/a.mts", "frontend/x/b.cts", "frontend/x/c.tsx", "backend/src/A/B.cs"] {
            assert!(is_gate_scope(ok), "{ok} phải thuộc phạm vi gate");
        }
        for no in ["backend/tests/A.cs", "frontend/x/d.js", "scripts/x.ts"] {
            assert!(!is_gate_scope(no), "{no} không thuộc phạm vi gate");
        }
    }
}

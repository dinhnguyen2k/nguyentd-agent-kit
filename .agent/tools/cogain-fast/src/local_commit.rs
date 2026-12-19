use crate::{common, i18n_locale, i18n_source};
use oxc_allocator::Allocator;
use oxc_parser::Parser;
use oxc_span::SourceType;
use regex::Regex;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::OnceLock;

struct StagedPath {
    status: String,
    path: String,
}

pub(crate) fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git").current_dir(root).args(args).output()
        .map_err(|err| format!("Không chạy được Git: {err}"))?;
    if !output.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()));
    }
    String::from_utf8(output.stdout).map_err(|err| format!("Git trả dữ liệu không phải UTF-8: {err}"))
}

fn staged_paths(root: &Path) -> Result<Vec<StagedPath>, String> {
    let raw = git(root, &["diff", "--cached", "--name-status", "-z", "--diff-filter=ACMRD"])?;
    let mut fields = raw.split_terminator('\0');
    let mut entries = Vec::new();
    while let Some(status) = fields.next() {
        if status.starts_with(['R', 'C']) {
            fields.next().ok_or("Git không trả đường dẫn cũ của tệp.")?;
        }
        let path = fields.next().ok_or("Git không trả đường dẫn của tệp.")?;
        entries.push(StagedPath { status: status.into(), path: path.into() });
    }
    Ok(entries)
}

struct Blobs {
    process: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Blobs {
    fn open(root: &Path) -> Result<Self, String> {
        let mut process = Command::new("git").current_dir(root).args(["cat-file", "--batch", "-Z"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
            .map_err(|err| format!("Không mở được trình đọc blob Git: {err}"))?;
        let input = process.stdin.take();
        let output = BufReader::new(process.stdout.take().expect("stdout đã được pipe"));
        Ok(Self { process, input, output })
    }

    fn read_bytes(&mut self, object: &str) -> Result<Option<Vec<u8>>, String> {
        let input = self.input.as_mut().expect("stdin đã được pipe");
        let mut header = Vec::new();
        write!(input, "{object}\0").and_then(|_| self.output.read_until(0, &mut header))
            .map_err(|err| format!("Không đọc được blob {object}: {err}"))?;
        if header.ends_with(b" missing\0") {
            return Ok(None);
        }
        let header = std::str::from_utf8(&header).map_err(|err| err.to_string())?;
        let (_, size) = header.trim_end_matches('\0').split_once(" blob ")
            .ok_or_else(|| format!("Git không trả blob hợp lệ cho {object}: {header:?}"))?;
        let size = size.parse::<usize>().map_err(|err| err.to_string())?;
        let mut contents = vec![0; size];
        let mut delimiter = [0];
        self.output.read_exact(&mut contents).and_then(|_| self.output.read_exact(&mut delimiter))
            .map_err(|err| format!("Không đọc hết blob {object}: {err}"))?;
        if delimiter != [0] {
            return Err(format!("Thiếu byte kết thúc blob {object}."));
        }
        Ok(Some(contents))
    }

    fn read(&mut self, object: &str) -> Result<Option<Rc<str>>, String> {
        let Some(contents) = self.read_bytes(object)? else {
            return Ok(None);
        };
        let text = String::from_utf8(contents).map_err(|err| format!("{object} không phải UTF-8: {err}"))?;
        Ok(Some(text.into()))
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[derive(Clone, Copy)]
enum Snapshot<'a> { Worktree, Git(&'a str) }

struct Reader<'a> {
    root: &'a Path,
    snapshot: Snapshot<'a>,
    blobs: &'a RefCell<Option<Blobs>>,
    cache: RefCell<HashMap<String, Option<Rc<str>>>>,
}

impl<'a> Reader<'a> {
    fn new(root: &'a Path, snapshot: Snapshot<'a>, blobs: &'a RefCell<Option<Blobs>>) -> Self {
        Self { root, snapshot, blobs, cache: RefCell::new(HashMap::new()) }
    }

    fn read(&self, file: &str) -> Result<Option<Rc<str>>, String> {
        if let Some(value) = self.cache.borrow().get(file) {
            return Ok(value.clone());
        }
        let value = match self.snapshot {
            Snapshot::Worktree => match fs::read_to_string(self.root.join(file)) {
                Ok(text) => Some(Rc::from(text)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(format!("Không đọc được {file}: {err}")),
            },
            Snapshot::Git(reference) => {
                let mut blobs = self.blobs.borrow_mut();
                if blobs.is_none() {
                    *blobs = Some(Blobs::open(self.root)?);
                }
                blobs.as_mut().unwrap().read(&format!("{reference}:{file}"))?
            }
        };
        self.cache.borrow_mut().insert(file.into(), value.clone());
        Ok(value)
    }

    fn read_text_if_utf8(&self, file: &str) -> Result<Option<Rc<str>>, String> {
        if let Some(value) = self.cache.borrow().get(file) {
            return Ok(value.clone());
        }
        let raw_bytes = match self.snapshot {
            Snapshot::Worktree => match fs::read(self.root.join(file)) {
                Ok(bytes) => Some(bytes),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(format!("Không đọc được {file}: {err}")),
            },
            Snapshot::Git(reference) => {
                let mut blobs = self.blobs.borrow_mut();
                if blobs.is_none() {
                    *blobs = Some(Blobs::open(self.root)?);
                }
                blobs.as_mut().unwrap().read_bytes(&format!("{reference}:{file}"))?
            }
        };
        let Some(bytes) = raw_bytes else {
            self.cache.borrow_mut().insert(file.into(), None);
            return Ok(None);
        };
        if bytes.contains(&0) {
            return Ok(None);
        }
        match String::from_utf8(bytes) {
            Ok(text) => {
                let rc: Rc<str> = Rc::from(text);
                self.cache.borrow_mut().insert(file.into(), Some(rc.clone()));
                Ok(Some(rc))
            }
            Err(_) => Ok(None),
        }
    }
}

fn source_type(file: &str) -> Option<SourceType> {
    match file.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "ts" => Some(SourceType::ts()),
        "tsx" => Some(SourceType::tsx()),
        "js" | "jsx" => Some(SourceType::jsx()),
        _ => None,
    }
}

fn locale_json(file: &str) -> bool {
    file.ends_with(".json") && (file.contains("/locales/en/") || file.contains("/locales/vi/"))
}

/// Nguồn sự thật duy nhất cho mẫu loại trừ tệp test frontend cục bộ trong `.git/info/exclude`.
pub(crate) const LOCAL_FRONTEND_TEST_EXCLUDES: &[&str] = &[
    "frontend/**/*.test.*",
    "frontend/**/*.spec.*",
    "frontend/**/*.e2e.*",
    "frontend/**/test.tsx",
    "frontend/**/__tests__/",
];

pub(crate) fn is_local_frontend_test_path(file: &str) -> bool {
    let normalized = file.trim_start_matches("./").replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    if !lower.starts_with("frontend/") {
        return false;
    }
    let file_name = lower.rsplit('/').next().unwrap_or("");
    lower.contains("/__tests__/")
        || lower.contains("/__mocks__/")
        || file_name == "test.tsx"
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
        || file_name.contains(".e2e.")
}

fn find_blocked_staged_local_frontend_tests<'a>(entries: &'a [StagedPath]) -> Vec<&'a str> {
    entries
        .iter()
        .filter(|entry| entry.status == "A" && is_local_frontend_test_path(&entry.path))
        .map(|entry| entry.path.as_str())
        .collect()
}

fn local_frontend_test_staged(entries: &[StagedPath]) -> bool {
    if std::env::var("COGAIN_ALLOW_PUBLIC_FRONTEND_TESTS").as_deref() == Ok("1") {
        return true;
    }
    let blocked = find_blocked_staged_local_frontend_tests(entries);
    if blocked.is_empty() {
        return true;
    }
    for path in &blocked {
        eprintln!(
            "[local-test-guard] Chặn commit tệp test frontend cục bộ mới '{path}' (chỉ dùng kiểm tra local, không đẩy lên nhánh)."
        );
    }
    eprintln!(
        "[local-test-guard] Gỡ khỏi staging: git reset HEAD -- {} (nếu thật sự muốn public test lên nhánh, chạy lại với COGAIN_ALLOW_PUBLIC_FRONTEND_TESTS=1).",
        blocked.join(" ")
    );
    false
}

fn is_test_or_story_file(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    lower.ends_with(".d.ts")
        || lower.contains("/__tests__/")
        || lower.contains("/__mocks__/")
        || lower.contains("/src/test/")
        || lower.contains("/src/tests/")
        || lower.contains("/fixtures/")
        || lower.contains("/stories/")
        || [".test.", ".spec.", ".mock.", ".mocks.", ".stories.", ".story.", ".e2e."]
            .iter()
            .any(|marker| lower.contains(marker))
}

fn relevant(file: &str) -> bool {
    if is_test_or_story_file(file) {
        return false;
    }
    let Some((app, path)) = file.strip_prefix("frontend/").and_then(|p| p.split_once('/')) else {
        return false;
    };
    if app == "shared" {
        return if path.starts_with("locales/") { locale_json(file) } else { source_type(file).is_some() };
    }
    i18n_locale::APPS.contains(&app) && path.starts_with("src/")
        && (locale_json(file) || source_type(file).is_some())
}

#[derive(PartialEq, Eq, Hash)]
struct Identity<'a> {
    file: &'a str,
    rule: String,
    code: Option<String>,
}

struct Finding<'a> {
    identity: Identity<'a>,
    line: usize,
    reason: String,
}

fn collect<'a>(reader: &Reader<'_>, files: &[&'a str], deleted_locales: bool) -> Result<Vec<Finding<'a>>, String> {
    let read = |file: &str| reader.read(file);
    let locales = i18n_locale::Locales::new(&read);
    let mut findings = Vec::new();
    let positions = regex::Regex::new(r"\s*\(\d+:\d+\)\s*$").unwrap();
    for &file in files {
        let source = read(file)?;
        let lines: Vec<_> = source.as_deref().unwrap_or_default().split('\n').collect();
        let mut report = |line, reason: String, identity_line: usize| {
            let rule = positions.replace(&reason, "").into_owned();
            let code = source.as_ref().and_then(|_| lines.get(identity_line.saturating_sub(1)))
                .map(|line| line.trim().to_owned());
            findings.push(Finding { line, reason, identity: Identity { file, rule, code } });
        };
        let Some(source) = source.as_deref() else {
            if deleted_locales && locale_json(file) {
                report(1, "Locale đã bị xóa; phải giữ đủ bản dịch en/vi và đăng ký resource tương ứng.".into(), 1);
            }
            continue;
        };
        if locale_json(file) {
            locales.check_json(file, source, &mut report)?;
        } else if let Some(stype) = source_type(file) {
            let allocator = Allocator::default();
            let parsed = Parser::new(&allocator, source, stype).parse();
            if parsed.fatal_error || !parsed.diagnostics.is_empty() {
                for diagnostic in parsed.diagnostics {
                    let offset = diagnostic.labels.first().map_or(0, |label| label.offset() as usize);
                    let line = common::byte_offset_to_line_col(source, offset).0;
                    report(line, format!("Không phân tích được cú pháp: {diagnostic}"), line);
                }
                continue;
            }
            i18n_source::check(file, source, &parsed.program, &locales, &mut report)?;
            if file.ends_with("/src/i18n/index.ts") && !file.starts_with("frontend/shared/") {
                locales.check_registration(file, source, &parsed.program, &mut report)?;
            }
        }
    }
    Ok(findings)
}

fn check_i18n<'a>(
    current: &Reader<'_>, files: impl Iterator<Item = &'a str>, baseline: Option<&Reader<'_>>,
) -> Result<bool, String> {
    let files: Vec<_> = files.filter(|file| relevant(file)).collect::<BTreeSet<_>>().into_iter().collect();
    if files.is_empty() {
        return Ok(true);
    }
    let mut findings = collect(current, &files, true)?;
    if findings.is_empty() {
        return Ok(true);
    }
    if let Some(baseline) = baseline {
        let mut counts = HashMap::new();
        for finding in collect(baseline, &files, false)? {
            *counts.entry(finding.identity).or_insert(0usize) += 1;
        }
        findings.retain(|finding| {
            if finding.reason.starts_with("Không phân tích được cú pháp:")
                || finding.reason.starts_with("JSON locale không hợp lệ:") {
                return true;
            }
            if let Some(count) = counts.get_mut(&finding.identity) {
                if *count > 0 {
                    *count -= 1;
                    return false;
                }
            }
            true
        });
    }
    findings.sort_by_key(|finding| (finding.identity.file, finding.line));
    let mut printed = BTreeSet::new();
    for finding in &findings {
        if printed.insert((finding.identity.file, finding.line, &finding.reason)) {
            eprintln!("[check-i18n] {}:{}  {}", finding.identity.file, finding.line, finding.reason);
        }
    }
    Ok(findings.is_empty())
}

fn repo_root() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
    Ok(PathBuf::from(git(&cwd, &["rev-parse", "--show-toplevel"])?.trim_end_matches('\n')))
}

fn baseline_ref(root: &Path, value: &str, allow_unborn: bool) -> Result<Option<String>, String> {
    if value.is_empty() || value.starts_with('-') || value.bytes().all(|b| b == b'0') {
        return Err(format!("Tham số --baseline không hợp lệ: {value:?}"));
    }
    let commit = format!("{value}^{{commit}}");
    match git(root, &["rev-parse", "--verify", "--end-of-options", &commit]) {
        Ok(sha) => Ok(Some(sha.trim().into())),
        Err(_) if allow_unborn => Ok(None),
        Err(err) => Err(err),
    }
}

fn i18n_staged(root: &Path, index: &Reader<'_>, entries: &[StagedPath], blobs: &RefCell<Option<Blobs>>) -> Result<bool, String> {
    let sha = baseline_ref(root, "HEAD", true)?;
    let baseline = sha.as_deref().map(|sha| Reader::new(root, Snapshot::Git(sha), blobs));
    check_i18n(index, entries.iter().map(|entry| entry.path.as_str()), baseline.as_ref())
}

fn i18n_cli(args: &[String]) -> Result<bool, String> {
    if args.iter().any(|arg| matches!(arg.as_str(), "--help" | "-h")) {
        println!("cogain-fast check-i18n --staged | [--baseline <ref>] --file <tệp>... | --worktree [<thư mục>...]");
        return Ok(true);
    }
    let root = repo_root()?;
    let blobs = RefCell::new(None);
    if args == ["--staged"] {
        return i18n_staged(&root, &Reader::new(&root, Snapshot::Git(""), &blobs), &staged_paths(&root)?, &blobs);
    }
    let mut reference = None;
    let mut worktree = false;
    let mut paths = Vec::new();
    let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--baseline" => reference = Some(args.next().ok_or("Thiếu Git ref sau --baseline.")?.as_str()),
            "--file" => (),
            "--worktree" => worktree = true,
            _ if arg.starts_with('-') => return Err(format!("Tham số không hợp lệ: {arg}.")),
            _ => {
                let path = common::lexically_normalize(&cwd.join(arg));
                let relative = path.strip_prefix(&root).map_err(|_| format!("{arg} nằm ngoài repo."))?;
                paths.push(relative.to_str().ok_or("Đường dẫn không phải UTF-8.")?.to_owned());
            }
        }
    }
    let sha = match reference {
        Some(value) => baseline_ref(&root, value, false)?,
        None if worktree => baseline_ref(&root, "HEAD", true)?,
        None => None,
    };
    let current = Reader::new(&root, Snapshot::Worktree, &blobs);
    let baseline = sha.as_deref().map(|sha| Reader::new(&root, Snapshot::Git(sha), &blobs));
    let files = if worktree {
        let tracked = if let Some(head) = baseline_ref(&root, "HEAD", true)? {
            git(&root, &["diff", "--name-only", "-z", &head])?
        } else {
            git(&root, &["ls-files", "--cached", "-z"])?
        };
        let untracked = git(&root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        tracked.split_terminator('\0').chain(untracked.split_terminator('\0'))
            .filter(|file| paths.is_empty() || paths.iter().any(|prefix| Path::new(file).starts_with(prefix)))
            .map(str::to_owned).collect()
    } else if paths.is_empty() {
        return Err("Cần chỉ định --staged, --worktree hoặc ít nhất một tệp.".into());
    } else {
        paths
    };
    check_i18n(&current, files.iter().map(String::as_str), baseline.as_ref())
}

pub(crate) fn run_i18n(args: &[String]) -> i32 {
    exit_result("check-i18n", i18n_cli(args))
}

fn check_format(index: &Reader<'_>, entries: &[StagedPath], config: &str) -> Result<bool, String> {
    let mut pass = true;
    let formatter = std::env::var_os("COGAIN_DPRINT_BIN").unwrap_or_else(|| "dprint".into());
    for entry in entries {
        let file = &entry.path;
        if entry.status == "D" || !file.ends_with(".json") && !file.ends_with(".css") && !file.ends_with(".md") {
            continue;
        }
        let source = index.read(file)?.ok_or_else(|| format!("Không tìm thấy {file} trong Git index."))?;
        let filename = Path::new(file).file_name().and_then(|name| name.to_str()).unwrap();
        let mut command = Command::new(&formatter).current_dir(index.root)
            .args(["fmt", "--config", config, "--stdin", filename])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
            .map_err(|err| format!("Không chạy được bộ định dạng Rust dprint: {err}"))?;
        let sent = command.stdin.take().unwrap().write_all(source.as_bytes());
        let output = command.wait_with_output().map_err(|err| err.to_string())?;
        if !output.status.success() {
            return Err(format!("dprint không định dạng được {file}: {}", output.status));
        }
        sent.map_err(|err| format!("Không gửi được nội dung {file} tới dprint: {err}"))?;
        if output.stdout != source.as_bytes() {
            eprintln!("[dprint] {file}: nội dung đã stage chưa khớp định dạng; hãy định dạng rồi stage lại.");
            pass = false;
        }
    }
    Ok(pass)
}

fn is_git_operation(root: &Path, name: &str) -> Result<bool, String> {
    let marker = git(root, &["rev-parse", "--git-path", name])?;
    Ok(root.join(marker.trim_end_matches('\n')).is_file())
}

fn pre_commit(args: &[String]) -> Result<bool, String> {
    let [format_config] = args else {
        return Err("Cách dùng: cogain-fast local-pre-commit <đường dẫn cấu hình dprint>.".into());
    };
    let root = repo_root()?;
    for name in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
        if is_git_operation(&root, name)? {
            eprintln!("[pre-commit] Đang thực hiện {name}, bỏ qua kiểm tra cục bộ.");
            return Ok(true);
        }
    }
    let entries = staged_paths(&root)?;
    let staged = || entries.iter().filter(|entry| entry.status != "D").map(|entry| entry.path.as_str());
    // Luật quy ước chạy đúng script Node của team (không port) nên không bao giờ lệch; chạy song song với phần Rust.
    let mut jobs = Vec::new();
    // `.husky/pre-commit`: script tự lọc phạm vi backend nên chỉ cần có tệp `.cs` được stage.
    if staged().any(|path| path.ends_with(".cs")) {
        jobs.push(NodeJob::spawn(&root, &root, "check-backend-conventions", "backend/scripts/check-backend-conventions.mjs", ["--staged".into()])?);
    }
    // `frontend/.lintstagedrc.json` `*.{ts,tsx}`: oxlint + check-staged-additions.
    let frontend: Vec<&str> = staged()
        .filter_map(|path| path.strip_prefix("frontend/"))
        .filter(|path| path.ends_with(".ts") || path.ends_with(".tsx"))
        .collect();
    let _index_tree = if frontend.is_empty() {
        None
    } else {
        let absolute = frontend.iter().map(|file| root.join("frontend").join(file).into_os_string());
        jobs.push(NodeJob::spawn(&root, &root.join("frontend"), "check-staged-additions", "frontend/scripts/check-staged-additions.mjs", absolute)?);
        let tree = index_tree(&root, &frontend)?;
        let args = ["-c", ".oxlintrc.json", "--no-error-on-unmatched-pattern"].into_iter().chain(frontend.iter().copied()).map(Into::into);
        jobs.push(NodeJob::spawn(&root, &tree.0.join("frontend"), "oxlint", "node_modules/oxlint/bin/oxlint", args)?);
        Some(tree)
    };
    let blobs = RefCell::new(None);
    let index = Reader::new(&root, Snapshot::Git(""), &blobs);
    let mut pass = i18n_staged(&root, &index, &entries, &blobs)?;
    pass &= stealth_staged(&root, &index, &entries, &blobs)?;
    pass &= local_frontend_test_staged(&entries);
    pass &= check_format(&index, &entries, format_config)?;
    for job in jobs {
        pass &= job.finish()?;
    }
    Ok(pass)
}

/// Tiến trình Node của team (script/công cụ) chạy nền; output được gom và in theo thứ tự cố định khi xong.
struct NodeJob {
    name: &'static str,
    child: Child,
}

impl NodeJob {
    fn spawn(
        root: &Path, cwd: &Path, name: &'static str, script: &str, args: impl IntoIterator<Item = std::ffi::OsString>,
    ) -> Result<Self, String> {
        let script = root.join(script);
        if !script.is_file() {
            return Err(format!("Không thấy {}; chạy `pnpm install` hoặc cập nhật repo.", script.display()));
        }
        let child = Command::new("node").current_dir(cwd).arg(&script).args(args)
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
            .map_err(|err| format!("Không chạy được node cho {name}: {err}"))?;
        Ok(Self { name, child })
    }

    fn finish(self) -> Result<bool, String> {
        let output = self.child.wait_with_output().map_err(|err| format!("{}: {err}", self.name))?;
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(&output.stdout).and_then(|_| stderr.write_all(&output.stderr));
        if !output.status.success() {
            let _ = writeln!(stderr, "[{}] Chặn commit ({}).", self.name, output.status);
        }
        Ok(output.status.success())
    }
}

/// Cây tạm ngoài repo, tự xóa khi drop; `remove_dir_all` không đi theo symlink nên `node_modules` thật an toàn.
struct TempTree(PathBuf);

impl TempTree {
    fn new(label: &str) -> Result<Self, String> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("cogain-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir(&dir).map_err(|err| format!("Không tạo được thư mục tạm {}: {err}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// lint-staged ẩn phần chưa stage rồi lint worktree; oxlint không đọc stdin nên ở đây dựng cây tạm `git checkout-index`
/// chứa đúng nội dung Git index (kể cả `frontend/.oxlintrc.json`), không chạm worktree/index như stash của lint-staged.
fn index_tree(root: &Path, files: &[&str]) -> Result<TempTree, String> {
    let tree = TempTree::new("oxlint")?;
    let mut checkout = Command::new("git").current_dir(root)
        .args(["checkout-index", "-z", "--stdin"]).arg(format!("--prefix={}/", tree.0.display()))
        .stdin(Stdio::piped()).spawn()
        .map_err(|err| format!("Không chạy được git checkout-index: {err}"))?;
    let mut list = String::from("frontend/.oxlintrc.json\0");
    for file in files {
        list.push_str("frontend/");
        list.push_str(file);
        list.push('\0');
    }
    let sent = checkout.stdin.take().unwrap().write_all(list.as_bytes());
    let status = checkout.wait().map_err(|err| err.to_string())?;
    sent.map_err(|err| format!("Không gửi được danh sách tệp cho git checkout-index: {err}"))?;
    if !status.success() {
        return Err(format!("git checkout-index thất bại ({status})."));
    }
    // jsPlugins (`oxlint-plugin-eslint`) được resolve từ thư mục cấu hình nên cây tạm cần thấy `node_modules` của repo.
    std::os::unix::fs::symlink(root.join("node_modules"), tree.0.join("node_modules"))
        .map_err(|err| format!("Không liên kết được node_modules vào cây tạm: {err}"))?;
    Ok(tree)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StealthLeak {
    pub file: String,
    pub line: usize,
    pub token: String,
    pub snippet: String,
}

fn stealth_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:^|[\s"'`(/,=:])(\.agent(?:/|["'`\s,;.)]|$)|\.planning/|\.omp/|\.treehouse\b|\.local-aspire\b)"#,
        )
        .unwrap()
    })
}

fn stealth_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(AI_RULES\.md|ANTIGRAVITY\.md|OPINIONS?\.md|AGENTS\.md|CLAUDE\.md|GEMINI\.md|ERRORS\.md|FEEDBACK\.jsonl|FB-20\d{6}-\d+|cogain-(?:fast|lsp|ui|hook|mcp-bridge))\b",
        )
        .unwrap()
    })
}

fn is_stealth_harness_path_itself(file: &str) -> bool {
    let normalized = file.trim_start_matches("./");
    normalized == ".agent"
        || normalized.starts_with(".agent/")
        || normalized == ".planning"
        || normalized.starts_with(".planning/")
        || normalized == ".omp"
        || normalized.starts_with(".omp/")
        || matches!(
            normalized,
            "AI_RULES.md"
                | "AGENTS.md"
                | "CLAUDE.md"
                | "GEMINI.md"
                | "ANTIGRAVITY.md"
                | "OPINION.md"
                | "OPINIONS.md"
                | "agent.md"
                | "fast-build.sh"
                | "fast-check.sh"
                | "backend/fast-build.sh"
                | "backend/dev.sh"
                | "backend/benchmark.sh"
                | "frontend/fast-check.sh"
                | "frontend/bizdoc/GEMINI.md"
        )
}

pub(crate) fn scan_stealth_leaks_in_text(file: &str, source: &str) -> Vec<StealthLeak> {
    let normalized = file.trim_start_matches("./");
    let mut leaks = Vec::new();
    if is_stealth_harness_path_itself(normalized) {
        leaks.push(StealthLeak {
            file: normalized.to_owned(),
            line: 1,
            token: normalized.to_owned(),
            snippet: "Tệp thuộc harness nội bộ (.git/info/exclude) không được phép đưa lên Git công khai.".into(),
        });
        return leaks;
    }

    let is_gitignore = normalized == ".gitignore" || normalized.ends_with("/.gitignore");
    let path_re = stealth_path_re();
    let token_re = stealth_token_re();

    for (idx, raw_line) in source.split('\n').enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(cap) = path_re.captures(raw_line) {
            let token = cap.get(1).map_or("", |m| m.as_str()).trim().to_owned();
            leaks.push(StealthLeak {
                file: normalized.to_owned(),
                line: line_no,
                token,
                snippet: trimmed.chars().take(160).collect(),
            });
            continue;
        }
        if let Some(cap) = token_re.captures(raw_line) {
            let token = cap.get(1).map_or("", |m| m.as_str());
            if is_gitignore
                && matches!(
                    token.to_ascii_uppercase().as_str(),
                    "AGENTS.MD" | "CLAUDE.MD" | "GEMINI.MD"
                )
            {
                continue;
            }
            leaks.push(StealthLeak {
                file: normalized.to_owned(),
                line: line_no,
                token: token.to_owned(),
                snippet: trimmed.chars().take(160).collect(),
            });
        }
    }

    leaks
}

fn collect_stealth<'a>(
    reader: &Reader<'_>,
    files: &[&'a str],
) -> Result<Vec<(Identity<'a>, StealthLeak)>, String> {
    let mut out = Vec::new();
    for &file in files {
        if is_stealth_harness_path_itself(file) {
            let leak = StealthLeak {
                file: file.to_owned(),
                line: 1,
                token: file.to_owned(),
                snippet: "Tệp thuộc harness nội bộ (.git/info/exclude) không được phép stage/commit.".into(),
            };
            let id = Identity {
                file,
                rule: format!("stealth-path:{}", leak.token),
                code: Some(file.to_owned()),
            };
            out.push((id, leak));
            continue;
        }
        let Some(source) = reader.read_text_if_utf8(file)? else {
            continue;
        };
        for leak in scan_stealth_leaks_in_text(file, &source) {
            let id = Identity {
                file,
                rule: format!("stealth-token:{}", leak.token.to_ascii_lowercase()),
                code: Some(leak.snippet.clone()),
            };
            out.push((id, leak));
        }
    }
    Ok(out)
}

fn check_stealth<'a>(
    current: &Reader<'_>,
    files: impl Iterator<Item = &'a str>,
    baseline: Option<&Reader<'_>>,
) -> Result<bool, String> {
    let files: Vec<_> = files.collect::<BTreeSet<_>>().into_iter().collect();
    if files.is_empty() {
        return Ok(true);
    }
    let mut findings = collect_stealth(current, &files)?;
    if findings.is_empty() {
        return Ok(true);
    }
    if let Some(baseline) = baseline {
        let mut counts = HashMap::new();
        for (id, _) in collect_stealth(baseline, &files)? {
            *counts.entry(id).or_insert(0usize) += 1;
        }
        findings.retain(|(id, _)| {
            if id.rule.starts_with("stealth-path:") {
                return true;
            }
            if let Some(count) = counts.get_mut(id) {
                if *count > 0 {
                    *count -= 1;
                    return false;
                }
            }
            true
        });
    }
    findings.sort_by(|a, b| (&a.1.file, a.1.line).cmp(&(&b.1.file, b.1.line)));
    let mut printed = BTreeSet::new();
    for (_, leak) in &findings {
        if printed.insert((leak.file.as_str(), leak.line, leak.token.as_str())) {
            eprintln!(
                "[check-stealth] {}:{}  Phát hiện tham chiếu nội bộ '{}' không được phép đưa lên Git công khai: {}",
                leak.file, leak.line, leak.token, leak.snippet
            );
        }
    }
    Ok(findings.is_empty())
}

fn stealth_staged(
    _root: &Path,
    index: &Reader<'_>,
    entries: &[StagedPath],
    _blobs: &RefCell<Option<Blobs>>,
) -> Result<bool, String> {
    let active_paths: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.status != "D")
        .map(|entry| entry.path.as_str())
        .collect();
    if active_paths.is_empty() {
        return Ok(true);
    }
    // Chặn tuyệt đối không miễn trừ baseline: mọi tệp được stage lên Git công khai phải sạch 100%.
    check_stealth(index, active_paths.into_iter(), None)
}

fn stealth_cli(args: &[String]) -> Result<bool, String> {
    if args.iter().any(|arg| matches!(arg.as_str(), "--help" | "-h")) {
        println!(
            "cogain-fast check-stealth --staged | --public [<thư mục>...] | [--baseline <ref>] --file <tệp>... | --worktree [<thư mục>...]"
        );
        return Ok(true);
    }
    let root = repo_root()?;
    let blobs = RefCell::new(None);
    if args == ["--staged"] {
        return stealth_staged(
            &root,
            &Reader::new(&root, Snapshot::Git(""), &blobs),
            &staged_paths(&root)?,
            &blobs,
        );
    }
    let mut reference = None;
    let mut worktree = false;
    let mut public_all = false;
    let mut paths = Vec::new();
    let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--baseline" => reference = Some(iter.next().ok_or("Thiếu Git ref sau --baseline.")?.as_str()),
            "--file" => (),
            "--worktree" => worktree = true,
            "--public" => public_all = true,
            _ if arg.starts_with('-') => return Err(format!("Tham số không hợp lệ: {arg}.")),
            _ => {
                let path = common::lexically_normalize(&cwd.join(arg));
                let relative = path.strip_prefix(&root).map_err(|_| format!("{arg} nằm ngoài repo."))?;
                paths.push(relative.to_str().ok_or("Đường dẫn không phải UTF-8.")?.to_owned());
            }
        }
    }
    let current = Reader::new(&root, Snapshot::Worktree, &blobs);
    if public_all {
        let tracked = git(&root, &["ls-files", "--cached", "-z"])?;
        let untracked = git(&root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        let files: Vec<String> = tracked
            .split_terminator('\0')
            .chain(untracked.split_terminator('\0'))
            .filter(|file| {
                paths.is_empty() || paths.iter().any(|prefix| Path::new(file).starts_with(prefix))
            })
            .map(str::to_owned)
            .collect();
        let sha = reference.map(|value| baseline_ref(&root, value, false)).transpose()?.flatten();
        let baseline = sha.as_deref().map(|sha| Reader::new(&root, Snapshot::Git(sha), &blobs));
        return check_stealth(&current, files.iter().map(String::as_str), baseline.as_ref());
    }
    let sha = match reference {
        Some(value) => baseline_ref(&root, value, false)?,
        None if worktree => baseline_ref(&root, "HEAD", true)?,
        None => None,
    };
    let baseline = sha.as_deref().map(|sha| Reader::new(&root, Snapshot::Git(sha), &blobs));
    let files = if worktree {
        let tracked = if let Some(head) = baseline_ref(&root, "HEAD", true)? {
            git(&root, &["diff", "--name-only", "-z", &head])?
        } else {
            git(&root, &["ls-files", "--cached", "-z"])?
        };
        let untracked = git(&root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
        tracked
            .split_terminator('\0')
            .chain(untracked.split_terminator('\0'))
            .filter(|file| {
                paths.is_empty() || paths.iter().any(|prefix| Path::new(file).starts_with(prefix))
            })
            .map(str::to_owned)
            .collect()
    } else if paths.is_empty() {
        return Err("Cần chỉ định --staged, --public, --worktree hoặc ít nhất một tệp.".into());
    } else {
        paths
    };
    check_stealth(&current, files.iter().map(String::as_str), baseline.as_ref())
}

pub(crate) fn run_stealth(args: &[String]) -> i32 {
    exit_result("check-stealth", stealth_cli(args))
}

#[cfg(test)]
mod temp_tree_tests {
    use super::*;

    /// Bất biến an toàn: dọn cây tạm của oxlint không bao giờ xóa đích của symlink (node_modules thật).
    #[test]
    fn dropping_temp_tree_never_deletes_symlink_target() {
        let target = TempTree::new("target").unwrap();
        fs::write(target.0.join("keep.txt"), "x").unwrap();
        let tree = TempTree::new("tree").unwrap();
        fs::create_dir_all(tree.0.join("frontend/a")).unwrap();
        std::os::unix::fs::symlink(&target.0, tree.0.join("node_modules")).unwrap();
        let path = tree.0.clone();
        drop(tree);
        assert!(!path.exists());
        assert!(target.0.join("keep.txt").is_file());
    }

    #[test]
    fn stealth_scanner_catches_private_harness_references_and_ignores_domain_planning_fields() {
        let clean_ts = r#"
            const start = row.planning?.startDate;
            const end = row.planning.endDate;
            export const ok = true;
        "#;
        assert!(scan_stealth_leaks_in_text("frontend/bizdoc/src/gantt.tsx", clean_ts).is_empty());

        let gitignore = "node_modules/\nAGENTS.md\nCLAUDE.md\n";
        assert!(scan_stealth_leaks_in_text(".gitignore", gitignore).is_empty());

        let leaked_test = r#"
            /// Đặc tả cho .agent/planning/snapshot-auto-resolve/SPEC.md
            /// Xem AI_RULES.md mục 5.4 và ERRORS.md:78 (FB-20261212-05)
            /// Chạy cogain-fast verify hoặc .planning/errors/FEEDBACK.jsonl
        "#;
        let leaks = scan_stealth_leaks_in_text(
            "backend/tests/Architecture.Tests/SampleTests.cs",
            leaked_test,
        );
        assert_eq!(leaks.len(), 3);
        assert!(leaks[0].token.starts_with(".agent/"));
        assert_eq!(leaks[1].token, "AI_RULES.md");
        assert_eq!(leaks[2].token, ".planning/");

        let direct_agent_file = scan_stealth_leaks_in_text(".agent/rules/backend.md", "# Backend");
        assert_eq!(direct_agent_file.len(), 1);

        assert!(!relevant("frontend/bizdoc/src/lib/__tests__/version-watch.test.ts"));
        assert!(!relevant("frontend/interactive/src/test/setup.ts"));
        assert!(!relevant("frontend/bizdoc/src/routes/_app/sale/sale-order.spec.tsx"));
        assert!(relevant("frontend/bizdoc/src/routes/_app/sale/sale-order.tsx"));
    }

    #[test]
    fn local_frontend_test_guard_blocks_new_local_tests_and_allows_production_and_tracked_edits() {
        for blocked in [
            "frontend/bizdoc/src/routes/_app/rnd/design-profile/__tests__/tech-spec-sync-contract.spec.ts",
            "frontend/interactive/src/routes/_app/admin/business-configuration/__tests__/business-configuration-page.test.tsx",
            "frontend/bizdoc/src/lib/__tests__/version-watch.test.ts",
            "frontend/hrm/e2e/employee-core.e2e.cjs",
            "frontend/bizdoc/src/routes/test.tsx",
            "frontend/bizdoc/src/foo/__tests__/mock-helper.ts",
            "frontend/shared/lib/demo.spec.mjs",
        ] {
            assert!(is_local_frontend_test_path(blocked), "phải nhận diện là test cục bộ: {blocked}");
        }

        for allowed in [
            "frontend/bizdoc/src/routes/_app/rnd/design-profile/-hooks/use-design-profile-tech-spec-sync.ts",
            "frontend/bizdoc/src/services/servicedesk/qa-qc/qc-testing-method-service.ts",
            "frontend/shared/e2e/auth-driver.cjs",
            "frontend/bizdoc/vitest.config.ts",
            "scripts/gate/__tests__/gate-properties.test.mjs",
            "backend/tests/Architecture.Tests/EmployeeInvariantsTests.cs",
        ] {
            assert!(!is_local_frontend_test_path(allowed), "không được báo nhầm tệp hợp lệ: {allowed}");
        }

        let staged = vec![
            StagedPath {
                status: "A".into(),
                path: "frontend/bizdoc/src/routes/_app/rnd/design-profile/__tests__/tech-spec-sync-contract.spec.ts".into(),
            },
            StagedPath {
                status: "M".into(),
                path: "frontend/bizdoc/__tests__/employee-date-and-guard-invariants.test.ts".into(),
            },
            StagedPath {
                status: "A".into(),
                path: "frontend/shared/lib/employee-qr.ts".into(),
            },
        ];
        assert_eq!(
            find_blocked_staged_local_frontend_tests(&staged),
            vec!["frontend/bizdoc/src/routes/_app/rnd/design-profile/__tests__/tech-spec-sync-contract.spec.ts"]
        );
    }
}

fn exit_result(name: &str, result: Result<bool, String>) -> i32 {
    match result {
        Ok(true) => common::EXIT_OK,
        Ok(false) => common::EXIT_FAIL,
        Err(err) => {
            eprintln!("[{name}] {err}");
            common::EXIT_FAIL
        }
    }
}

pub(crate) fn run_hook(args: &[String]) -> i32 {
    exit_result("pre-commit", pre_commit(args))
}

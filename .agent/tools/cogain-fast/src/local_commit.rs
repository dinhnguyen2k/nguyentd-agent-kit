use crate::{common, i18n_locale, i18n_source, staged_backend, staged_frontend};
use oxc_allocator::Allocator;
use oxc_parser::Parser;
use oxc_span::SourceType;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;

pub(crate) struct StagedPath {
    pub(crate) status: String,
    pub(crate) path: String,
}

/// Phạm vi diff của kiểm tra quy ước: Git index hoặc thay đổi mới so với một ref gốc (`--base`).
#[derive(Clone, Copy)]
pub(crate) enum DiffRange<'a> {
    Staged,
    Base(&'a str),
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
    diff_paths(root, &["--cached", "--diff-filter=ACMRD"])
}

fn diff_paths(root: &Path, args: &[&str]) -> Result<Vec<StagedPath>, String> {
    let raw = git(root, &[&["diff", "--name-status", "-z"], args].concat())?;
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

    fn read(&mut self, object: &str) -> Result<Option<Rc<str>>, String> {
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

fn relevant(file: &str) -> bool {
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
    let blobs = RefCell::new(None);
    let index = Reader::new(&root, Snapshot::Git(""), &blobs);
    let i18n = i18n_staged(&root, &index, &entries, &blobs)?;
    let read = |file: &str| index.read(file);
    let backend = staged_backend::check(&root, DiffRange::Staged, &entries, &read)?;
    let frontend = !entries.iter().any(|entry| entry.status != "D" && staged_frontend::is_candidate(&entry.path))
        || staged_frontend::check(&root, DiffRange::Staged)?;
    let oxlint = check_oxlint(&root, &entries)?;
    let format = check_format(&index, &entries, format_config)?;
    Ok(i18n && backend && frontend && oxlint && format)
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

/// Bước oxlint của `frontend/.lintstagedrc.json` (`*.{ts,tsx}`). lint-staged ẩn phần chưa stage rồi lint worktree;
/// ở đây lint đúng nội dung Git index (kể cả `.oxlintrc.json`) trên cây `git checkout-index` tạm, không chạm worktree/index.
fn check_oxlint(root: &Path, entries: &[StagedPath]) -> Result<bool, String> {
    let files: Vec<&str> = entries.iter()
        .filter(|entry| entry.status != "D")
        .filter_map(|entry| entry.path.strip_prefix("frontend/"))
        .filter(|path| path.ends_with(".ts") || path.ends_with(".tsx"))
        .collect();
    if files.is_empty() {
        return Ok(true);
    }
    let oxlint = root.join("node_modules/oxlint/bin/oxlint");
    if !oxlint.is_file() {
        return Err("Thiếu node_modules/oxlint; chạy `pnpm install` ở gốc repo.".into());
    }
    let tree = TempTree::new("oxlint")?;
    let mut checkout = Command::new("git").current_dir(root)
        .args(["checkout-index", "-z", "--stdin"]).arg(format!("--prefix={}/", tree.0.display()))
        .stdin(Stdio::piped()).spawn()
        .map_err(|err| format!("Không chạy được git checkout-index: {err}"))?;
    let mut list = String::from("frontend/.oxlintrc.json\0");
    for file in &files {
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
    let status = Command::new("node").current_dir(tree.0.join("frontend")).arg(&oxlint)
        .args(["-c", ".oxlintrc.json", "--no-error-on-unmatched-pattern"]).args(&files)
        .status().map_err(|err| format!("Không chạy được oxlint qua node: {err}"))?;
    if !status.success() {
        eprintln!("[oxlint] Chặn commit: oxlint báo lỗi trên nội dung đã stage (cấu hình frontend/.oxlintrc.json).");
    }
    Ok(status.success())
}

fn conventions_cli(args: &[String]) -> Result<bool, String> {
    let base = match args {
        [] => None,
        [flag] if flag == "--staged" => None,
        [flag, value] if flag == "--base" => Some(value.as_str()),
        [flag] if flag.starts_with("--base=") => Some(&flag["--base=".len()..]),
        [flag] if matches!(flag.as_str(), "--help" | "-h") => {
            println!("cogain-fast check-conventions [--staged | --base <ref>]\n  Quy ước backend (check-backend-conventions) + frontend (check-staged-additions) trên Git index hoặc so với <ref>.\n  SKIP_BACKEND_CONVENTION_CHECK=1 bỏ qua phần backend.");
            return Ok(true);
        }
        _ => return Err(format!("Tham số không hợp lệ: {}. Dùng --staged hoặc --base <ref>.", args.join(" "))),
    };
    if base.is_some_and(|value| value.trim().is_empty() || value.starts_with('-')) {
        return Err("Thiếu giá trị <ref> hợp lệ sau --base.".into());
    }
    let root = repo_root()?;
    let blobs = RefCell::new(None);
    let (range, entries, reader) = match base {
        None => (DiffRange::Staged, staged_paths(&root)?, Reader::new(&root, Snapshot::Git(""), &blobs)),
        Some(base) => (
            DiffRange::Base(base),
            diff_paths(&root, &["--diff-filter=ACMR", &format!("{base}...HEAD")])?,
            Reader::new(&root, Snapshot::Git("HEAD"), &blobs),
        ),
    };
    let read = |file: &str| reader.read(file);
    let backend = staged_backend::check(&root, range, &entries, &read)?;
    let frontend = staged_frontend::check(&root, range)?;
    Ok(backend && frontend)
}

pub(crate) fn run_conventions(args: &[String]) -> i32 {
    exit_result("check-conventions", conventions_cli(args))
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

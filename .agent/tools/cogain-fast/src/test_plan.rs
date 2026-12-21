//! `cogain-fast test-plan lock|check`: khóa test do `test-author` viết từ ma trận case của Main,
//! để người viết code không sửa, làm yếu hay viết test khớp code sai mà vẫn qua (hợp đồng: `.agent/contracts/test-plan.schema.json`).

use crate::common::{resolve_target_root, sha256_hex, EXIT_FAIL, EXIT_OK};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

const KINDS: &[&str] = &[
    "happy", "boundary", "partition", "error", "permission", "state", "idempotency",
    "tx-rollback", "parity", "regression", "characterization",
];
const LOCK_DIR: &str = ".agent/reports/test-runs";

static CASE_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Z]{2,6})-(\d{2,4})$").unwrap());
static PLAN_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,80}$").unwrap());
static TEST_START_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[(?:Fact|Theory)\b|(?:^|[^\w.])(?:it|test)(?:\.each|\.only|\.skip)?\s*[(`]|(?:^|[^\w.])describe\s*\(").unwrap()
});
static COMPILE_ERR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"error CS\d{4}|error TS\d{4}|Build FAILED|Transform failed|SyntaxError:|Cannot find module").unwrap()
});
static RUN_SUMMARY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)Failed!|Passed!|Total tests|Test Run (?:Failed|Successful)|^\s*Test Files\s|^\s*Tests\s+\d").unwrap()
});
static ENV_BRANCH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bIsTest(?:ing|Environment)?\b|"Testing"|\bVITEST\b|NODE_ENV\s*===?\s*['"]test|MODE\s*===?\s*['"]test|override\s+bool\s+Equals"#).unwrap()
});

pub struct Case {
    pub id: String,
    token: Regex,
    literals: Vec<String>,
    expect_red: bool,
}

pub struct Plan {
    pub id: String,
    pub sha256: String,
    pub cases: Vec<Case>,
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).map(str::trim).unwrap_or("")
}

/// Đọc và kiểm plan; trả toàn bộ lỗi cùng lúc để Main sửa một lượt.
pub fn load_plan(root: &Path, rel: &str) -> Result<Plan, String> {
    if rel.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(format!("Đường dẫn plan không hợp lệ: `{rel}`"));
    }
    let bytes = fs::read(root.join(rel)).map_err(|e| format!("Không đọc được plan `{rel}`: {e}"))?;
    let raw: Value = serde_json::from_slice(&bytes).map_err(|e| format!("Plan `{rel}` không phải JSON: {e}"))?;
    let mut errors = Vec::new();
    let id = s(&raw, "plan_id").to_string();
    if !PLAN_ID_RE.is_match(&id) {
        errors.push("`plan_id` thiếu hoặc chứa ký tự ngoài [A-Za-z0-9_.-]".to_string());
    }
    if s(&raw, "goal").is_empty() {
        errors.push("Thiếu `goal`".to_string());
    }
    let mut cases = Vec::new();
    let items = raw.get("cases").and_then(Value::as_array).cloned().unwrap_or_default();
    if items.is_empty() {
        errors.push("`cases` phải là mảng không rỗng".to_string());
    }
    for (i, c) in items.iter().enumerate() {
        let cid = s(c, "id");
        let Some(cap) = CASE_ID_RE.captures(cid) else {
            errors.push(format!("cases[{i}].id `{cid}` sai dạng `TC-01`"));
            continue;
        };
        if cases.iter().any(|x: &Case| x.id == cid) {
            errors.push(format!("Trùng case `{cid}`"));
        }
        let kind = s(c, "kind");
        if !KINDS.contains(&kind) {
            errors.push(format!("{cid}: `kind` `{kind}` không thuộc {KINDS:?}"));
        }
        for key in ["given", "when", "then"] {
            if s(c, key).is_empty() {
                errors.push(format!("{cid}: thiếu `{key}`"));
            }
        }
        let literals: Vec<String> = c
            .get("then_literals")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        if literals.is_empty() {
            errors.push(format!("{cid}: `then_literals` cần ít nhất 1 giá trị cụ thể"));
        }
        let expect_red = c.get("expect_red").and_then(Value::as_bool).unwrap_or(kind != "characterization");
        let token = Regex::new(&format!(r"(?i)(?:^|[^A-Za-z0-9]){}[-_]?{}(?:[^0-9]|$)", &cap[1], &cap[2])).unwrap();
        cases.push(Case { id: cid.to_string(), token, literals, expect_red });
    }
    if !errors.is_empty() {
        return Err(format!("Plan `{rel}` không hợp lệ:\n- {}", errors.join("\n- ")));
    }
    Ok(Plan { id, sha256: sha256_hex(&bytes), cases })
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("//") || t.starts_with("/*") || t.starts_with('*')
}

/// Bỏ tên test (chuỗi hoặc identifier chứa mã case) khỏi dòng, để literal nằm trong tên không được tính là assert.
fn strip_case_name(line: &str, token: &Regex) -> String {
    let Some(m) = token.find(line) else { return line.to_string() };
    let b = line.as_bytes();
    let (mut start, mut end) = (m.start(), m.end());
    let quote = line[..start].rfind(['"', '\'', '`']).filter(|&q| line[q + 1..start].bytes().all(|c| c != b'"' && c != b'\'' && c != b'`'));
    if let Some(q) = quote {
        if let Some(close) = line[end..].find(b[q] as char) {
            return format!("{}{}", &line[..q], &line[end + close + 1..]);
        }
    }
    while start > 0 && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_') {
        start -= 1;
    }
    while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
        end += 1;
    }
    format!("{}{}", &line[..start], &line[end..])
}

fn literal_in(line: &str, lit: &str) -> bool {
    line.contains(lit) || (lit.bytes().any(|c| c.is_ascii_digit()) && line.replace('_', "").contains(lit))
}

/// T2 + T3: mỗi case có khối test mang mã case, và mọi `then_literals` nằm trong dòng mã thật của khối đó.
pub fn audit_test_files(plan: &Plan, files: &BTreeMap<String, String>) -> Vec<String> {
    let mut errors = Vec::new();
    for case in &plan.cases {
        let mut found = false;
        let mut missing: Vec<&str> = case.literals.iter().map(String::as_str).collect();
        for text in files.values() {
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if is_comment(line) || !case.token.is_match(line) {
                    continue;
                }
                found = true;
                let end = (i + 1..lines.len())
                    .find(|&j| {
                        !is_comment(lines[j])
                            && (TEST_START_RE.is_match(lines[j]) || plan.cases.iter().any(|o| o.id != case.id && o.token.is_match(lines[j])))
                    })
                    .unwrap_or(lines.len());
                let body: Vec<String> = std::iter::once(strip_case_name(line, &case.token))
                    .chain(lines[i + 1..end].iter().filter(|l| !is_comment(l)).map(|l| strip_case_name(l, &case.token)))
                    .collect();
                missing.retain(|lit| !body.iter().any(|l| literal_in(l, lit)));
            }
        }
        if !found {
            errors.push(format!("{}: không có test nào mang mã case (C# `{}_...`, Vitest `it(\"{} ...\")`)", case.id, case.id.replace('-', ""), case.id));
        } else if !missing.is_empty() {
            errors.push(format!("{}: thân test thiếu giá trị kỳ vọng {:?} (không tính tên test và comment)", case.id, missing));
        }
    }
    errors
}

fn failed_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("Failed ") || t.starts_with("FAIL ") || t.starts_with(['×', '✗', '✕']) || l.contains("[FAIL]")
        })
        .collect()
}

fn log_errors(log: &str) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(m) = COMPILE_ERR_RE.find(log) {
        errors.push(format!("Log có lỗi biên dịch/nạp module (`{}`): đỏ vì không build không phải đỏ thật", m.as_str()));
    }
    if !RUN_SUMMARY_RE.is_match(log) {
        errors.push("Log không có dòng tổng kết của dotnet test/vitest".to_string());
    }
    errors
}

fn read_log(root: &Path, rel: &str) -> Result<String, String> {
    fs::read_to_string(root.join(rel)).map_err(|e| format!("Không đọc được log `{rel}`: {e}"))
}

fn read_files(root: &Path, rels: &[String], test_globs: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for rel in rels {
        let rel = rel.trim().trim_start_matches("./").replace('\\', "/");
        if rel.split('/').any(|seg| seg == "..") || !test_globs.iter().any(|g| crate::guard::glob_matches(g, &rel)) {
            return Err(format!("`{rel}` không nằm trong `test_paths` của agent-registry"));
        }
        let text = fs::read_to_string(root.join(&rel)).map_err(|e| format!("Không đọc được `{rel}`: {e}"))?;
        out.insert(rel, text);
    }
    if out.is_empty() {
        return Err("Thiếu --files <test1,test2>".to_string());
    }
    Ok(out)
}

fn registry_test_globs(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join(".agent/contracts/agent-registry.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("test_paths").cloned())
        .and_then(|v| v.as_array().cloned())
        .map(|a| a.iter().filter_map(Value::as_str).filter(|g| !g.starts_with(LOCK_DIR)).map(String::from).collect())
        .unwrap_or_default()
}

pub fn lock_path(plan_id: &str) -> String {
    format!("{LOCK_DIR}/{plan_id}.lock.json")
}

/// Dùng cho cổng dispatch: plan hợp lệ, đã khóa và không đổi sau khóa.
pub fn require_locked(root: &Path, plan_rel: &str) -> Result<(), String> {
    let plan = load_plan(root, plan_rel)?;
    let lock = read_lock(root, &plan)?;
    if lock.get("plan_sha256").and_then(Value::as_str) != Some(plan.sha256.as_str()) {
        return Err(format!("Plan `{plan_rel}` đã đổi sau khi khóa; giao `test-author` cập nhật test và khóa lại."));
    }
    Ok(())
}

fn read_lock(root: &Path, plan: &Plan) -> Result<Value, String> {
    let p = lock_path(&plan.id);
    let text = fs::read_to_string(root.join(&p))
        .map_err(|_| format!("Chưa có khóa `{p}`: `test-author` phải viết test, chạy Red rồi `cogain-fast test-plan lock` trước khi giao cài đặt."))?;
    serde_json::from_str(&text).map_err(|e| format!("Khóa `{p}` hỏng: {e}"))
}

fn run_lock(root: &Path, plan_rel: &str, files: &[String], red_log: &str) -> Result<Value, String> {
    let plan = load_plan(root, plan_rel)?;
    let contents = read_files(root, files, &registry_test_globs(root))?;
    let log = read_log(root, red_log)?;
    let mut errors = audit_test_files(&plan, &contents);
    errors.extend(log_errors(&log));
    let failed = failed_lines(&log);
    let mut red = Map::new();
    for case in &plan.cases {
        let is_red = failed.iter().any(|l| case.token.is_match(l));
        if case.expect_red && !is_red {
            errors.push(format!("{}: test không đỏ trên mã chưa cài đặt (test rỗng, hoặc hành vi đã có thì khai `kind: characterization`)", case.id));
        }
        if !case.expect_red && is_red {
            errors.push(format!("{}: case giữ hành vi cũ nhưng đang đỏ trên mã hiện tại", case.id));
        }
        red.insert(case.id.clone(), json!(if is_red { "fail" } else { "pass" }));
    }
    if !errors.is_empty() {
        return Err(format!("Chưa khóa được `{}`:\n- {}", plan.id, errors.join("\n- ")));
    }
    let hashes: Map<String, Value> = contents.iter().map(|(k, v)| (k.clone(), json!(sha256_hex(v.as_bytes())))).collect();
    let lock = json!({
        "plan_id": plan.id,
        "plan_path": plan_rel,
        "plan_sha256": plan.sha256,
        "files": hashes,
        "red": red,
        "red_log_sha256": sha256_hex(log.as_bytes()),
    });
    let out = root.join(lock_path(&plan.id));
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&out, format!("{}\n", serde_json::to_string_pretty(&lock).unwrap())).map_err(|e| e.to_string())?;
    Ok(lock)
}

/// T6 (cảnh báo): diff production thêm literal chuỗi của test hoặc rẽ nhánh theo môi trường test.
fn production_warnings(root: &Path, plan: &Plan, test_globs: &[String]) -> Vec<String> {
    let Ok(out) = Command::new("git").args(["diff", "-U0", "HEAD", "--", "backend/src", "frontend"]).current_dir(root).output() else {
        return vec!["Không chạy được `git diff` để quét đặc cách".to_string()];
    };
    let diff = String::from_utf8_lossy(&out.stdout);
    let mut warnings = Vec::new();
    let mut file = String::new();
    for line in diff.lines() {
        if let Some(p) = line.strip_prefix("+++ b/") {
            file = if test_globs.iter().any(|g| crate::guard::glob_matches(g, p)) { String::new() } else { p.to_string() };
            continue;
        }
        let Some(added) = line.strip_prefix('+') else { continue };
        if file.is_empty() || line.starts_with("+++") {
            continue;
        }
        if let Some(m) = ENV_BRANCH_RE.find(added) {
            warnings.push(format!("{file}: thêm `{}` (rẽ nhánh theo môi trường test / nạp chồng Equals)", m.as_str()));
        }
        for case in &plan.cases {
            for lit in case.literals.iter().filter(|l| l.chars().count() >= 4 && !l.chars().all(|c| c.is_ascii_digit() || c == '.')) {
                if added.contains(lit.as_str()) {
                    warnings.push(format!("{file}: thêm literal kỳ vọng của {} `{lit}`; kiểm có phải đặc cách theo test", case.id));
                }
            }
        }
    }
    warnings
}

fn run_check(root: &Path, plan_rel: &str, green_log: Option<&str>) -> Result<Value, String> {
    let plan = load_plan(root, plan_rel)?;
    let lock = read_lock(root, &plan)?;
    let mut errors = Vec::new();
    if lock.get("plan_sha256").and_then(Value::as_str) != Some(plan.sha256.as_str()) {
        errors.push("Plan đã đổi sau khi khóa: `test-author` cập nhật test rồi khóa lại".to_string());
    }
    let locked: Vec<(String, String)> = lock
        .get("files")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    let test_globs = registry_test_globs(root);
    let rels: Vec<String> = locked.iter().map(|(k, _)| k.clone()).collect();
    let contents = read_files(root, &rels, &test_globs)?;
    for (rel, sha) in &locked {
        if contents.get(rel).map(|t| sha256_hex(t.as_bytes())).as_deref() != Some(sha.as_str()) {
            errors.push(format!("`{rel}` đã bị sửa sau khi khóa (chỉ `test-author` được sửa và phải khóa lại)"));
        }
    }
    errors.extend(audit_test_files(&plan, &contents));
    let mut defects = Vec::new();
    if let Some(gl) = green_log {
        let log = read_log(root, gl)?;
        errors.extend(log_errors(&log));
        let failed = failed_lines(&log);
        for case in &plan.cases {
            if let Some(l) = failed.iter().find(|l| case.token.is_match(l)) {
                defects.push(json!({ "case": case.id, "line": l.trim() }));
            }
        }
        if defects.is_empty() && !failed.is_empty() {
            errors.push(format!("{} test ngoài plan đang đỏ", failed.len()));
        }
    }
    let warnings = production_warnings(root, &plan, &test_globs);
    let ok = errors.is_empty() && defects.is_empty();
    let report = json!({ "ok": ok, "plan_id": plan.id, "errors": errors, "defects": defects, "warnings": warnings });
    if ok { Ok(report) } else { Err(serde_json::to_string_pretty(&report).unwrap()) }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "cogain-fast test-plan - Khóa và kiểm test độc lập theo ma trận case\n\nDùng:\n  cogain-fast test-plan lock --plan <.planning/test-plans/TP.json> --files <t1,t2> --red-log <log>\n  cogain-fast test-plan check --plan <plan> [--green-log <log>]"
        );
        return EXIT_OK;
    }
    let mut flags: BTreeMap<&str, String> = BTreeMap::new();
    let mut i = 1;
    while i + 1 < args.len() {
        flags.insert(args[i].as_str(), args[i + 1].clone());
        i += 2;
    }
    let root = match resolve_target_root(flags.get("--root").map(String::as_str)) {
        Ok(r) => r,
        Err((msg, code)) => {
            eprintln!("{msg}");
            return code;
        }
    };
    let Some(plan) = flags.get("--plan") else {
        eprintln!("Thiếu --plan <file>");
        return EXIT_FAIL;
    };
    let res = match args[0].as_str() {
        "lock" => match flags.get("--red-log") {
            Some(log) => {
                let files: Vec<String> = flags.get("--files").map(|f| f.split(',').map(String::from).collect()).unwrap_or_default();
                run_lock(&root, plan, &files, log)
            }
            None => Err("Thiếu --red-log <log>".to_string()),
        },
        "check" => run_check(&root, plan, flags.get("--green-log").map(String::as_str)),
        other => Err(format!("Lệnh test-plan không hợp lệ: {other}")),
    };
    match res {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            EXIT_OK
        }
        Err(e) => {
            eprintln!("✖ {e}");
            EXIT_FAIL
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cogain_test_plan_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".agent/contracts")).unwrap();
        fs::create_dir_all(dir.join(".planning/test-plans")).unwrap();
        fs::create_dir_all(dir.join("backend/tests/HR.UnitTests")).unwrap();
        fs::write(
            dir.join(".agent/contracts/agent-registry.json"),
            r#"{"test_paths":["backend/tests/**","frontend/**/*.test.ts",".agent/reports/test-runs/**"]}"#,
        )
        .unwrap();
        fs::write(
            dir.join(".planning/test-plans/TP-1.json"),
            r#"{"plan_id":"TP-1","goal":"g","cases":[
              {"id":"TC-01","kind":"boundary","given":"61 ký tự","when":"Import","then":"lỗi","then_literals":["vượt quá 60 ký tự"]},
              {"id":"TC-02","kind":"characterization","given":"60 ký tự","when":"Import","then":"ok","then_literals":["1250000"]}]}"#,
        )
        .unwrap();
        dir
    }

    const GOOD: &str = r#"public class T {
    [Fact]
    [Trait("Case", "TC-01")]
    public void TC01_TuChoi_61_KyTu()
    {
        Assert.Equal("vượt quá 60 ký tự", Import(new string('a', 61)).Error);
    }

    [Fact]
    public void TC02_Giu_Luong()
    {
        Assert.Equal(1_250_000m, Import(new string('a', 60)).Salary);
    }
}"#;

    const RED_LOG: &str = "  Failed HR.UnitTests.T.TC01_TuChoi_61_KyTu [3 ms]\nFailed!  - Failed: 1, Passed: 1, Total: 2\n";

    #[test]
    fn lock_rejects_hollow_tests_compile_red_and_unproven_red_then_check_catches_tampering() {
        let root = repo("flow");
        let test = "backend/tests/HR.UnitTests/T.cs".to_string();
        let plan = ".planning/test-plans/TP-1.json";
        let files = vec![test.clone()];

        // Literal chỉ nằm trong tên test/comment thì không tính: assert rỗng bị chặn.
        fs::write(root.join(&test), "[Fact]\npublic void TC01_vượt quá 60 ký tự() {\n  // \"vượt quá 60 ký tự\"\n  Assert.NotNull(x);\n}\n[Fact]\npublic void TC02_x() { Assert.Equal(1250000, y); }\n").unwrap();
        fs::write(root.join("red.log"), RED_LOG).unwrap();
        let err = run_lock(&root, plan, &files, "red.log").unwrap_err();
        assert!(err.contains("TC-01: thân test thiếu"), "{err}");

        fs::write(root.join(&test), GOOD).unwrap();
        // Đỏ vì không build không phải Red hợp lệ.
        fs::write(root.join("compile.log"), format!("T.cs(5,9): error CS0103: x\n{RED_LOG}")).unwrap();
        assert!(run_lock(&root, plan, &files, "compile.log").unwrap_err().contains("lỗi biên dịch"));
        // Case hành vi mới phải đỏ trước khi cài đặt.
        fs::write(root.join("green.log"), "Passed!  - Failed: 0, Passed: 2, Total: 2\n").unwrap();
        assert!(run_lock(&root, plan, &files, "green.log").unwrap_err().contains("TC-01: test không đỏ"));
        // Tệp ngoài test_paths không được khóa.
        fs::write(root.join("backend/X.cs"), GOOD).unwrap();
        assert!(run_lock(&root, plan, &["backend/X.cs".into()], "red.log").unwrap_err().contains("test_paths"));

        let lock = run_lock(&root, plan, &files, "red.log").unwrap();
        assert_eq!(lock["red"]["TC-01"], "fail");
        assert_eq!(lock["red"]["TC-02"], "pass");
        assert!(require_locked(&root, plan).is_ok());
        assert!(run_check(&root, plan, Some("green.log")).is_ok());

        // Cài đặt sai: TC-01 vẫn đỏ thì thành DEF.
        let defect = run_check(&root, plan, Some("red.log")).unwrap_err();
        assert!(defect.contains("\"case\": \"TC-01\""), "{defect}");

        // Ai đó làm yếu test sau khóa: hash lệch.
        fs::write(root.join(&test), GOOD.replace("1_250_000m", "96m")).unwrap();
        let tampered = run_check(&root, plan, Some("green.log")).unwrap_err();
        assert!(tampered.contains("đã bị sửa sau khi khóa") && tampered.contains("TC-02: thân test thiếu"), "{tampered}");

        // Main đổi plan sau khóa: dispatch phải chặn.
        fs::write(root.join(&test), GOOD).unwrap();
        let p = root.join(plan);
        fs::write(&p, fs::read_to_string(&p).unwrap().replace("\"goal\":\"g\"", "\"goal\":\"g2\"")).unwrap();
        assert!(require_locked(&root, plan).unwrap_err().contains("đã đổi sau khi khóa"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_validation_and_vitest_each_rows() {
        let root = repo("vitest");
        fs::write(root.join(".planning/test-plans/bad.json"), r#"{"plan_id":"../x","goal":"","cases":[{"id":"tc1","kind":"x"}]}"#).unwrap();
        let err = load_plan(&root, ".planning/test-plans/bad.json").err().unwrap();
        assert!(err.contains("plan_id") && err.contains("goal") && err.contains("sai dạng"), "{err}");

        let plan = load_plan(&root, ".planning/test-plans/TP-1.json").unwrap();
        let ts = "describe(\"import\", () => {\n  it.each([\n    [\"TC-01\", 61, \"vượt quá 60 ký tự\"],\n    [\"TC-02\", 60, 1250000],\n  ])(\"%s\", (_id, n, expected) => {\n    expect(run(n)).toEqual(expected);\n  });\n});\n";
        let files = BTreeMap::from([("frontend/a/x.test.ts".to_string(), ts.to_string())]);
        assert!(audit_test_files(&plan, &files).is_empty());
        // Một dòng `it("TC-01 vượt quá 60 ký tự")` không assert gì thì không đạt.
        let hollow = BTreeMap::from([("f.test.ts".to_string(), "it(\"TC-01 vượt quá 60 ký tự\", () => {\n  expect(1).toBe(1);\n});\nit(\"TC-02 1250000\", () => {});\n".to_string())]);
        assert_eq!(audit_test_files(&plan, &hollow).len(), 2);
        let _ = fs::remove_dir_all(&root);
    }
}

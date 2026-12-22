//! Đo HTTP có kiểm soát cho `run measure` và `run measure compare`.
//! Kịch bản là JSON (không phải mã). Có `rate` thì chạy vòng mở: độ trễ tính từ thời điểm dự kiến gửi,
//! tối đa 32 luồng. Không có `rate` thì chạy vòng kín tuần tự trên một kết nối.
//! Token chỉ đi qua biến môi trường `COGAIN_MEASURE_HEADERS`; biến này bị xóa khỏi tiến trình ngay khi đọc.
use crate::common::{
    now_iso_utc, redact_secrets, resolve_target_root, EXIT_DEGRADED, EXIT_FAIL, EXIT_INVALID_ARGS,
    EXIT_OK, EXIT_POLICY_DENY,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use ureq::Agent;

pub const TOKEN_ENV: &str = "COGAIN_MEASURE_HEADERS";
const SCHEMA: &str = "cogain-measure/v1";
const COMPARE_SCHEMA: &str = "cogain-measure-compare/v1";
const MAX_WORKERS: usize = 32;
const MAX_RUNS: usize = 1000;
const MAX_WARMUP: usize = 100;
const MAX_CASES: usize = 20;
const MAX_RATE: f64 = 2000.0;
const MAX_CHECK_BODY: u64 = 256 * 1024 * 1024;
const BOOTSTRAP_ITERS: usize = 2000;
const BOOTSTRAP_SEED: u64 = 0x5EED_C0DE_2026;
const P95_MIN_N: usize = 72;
const P99_MIN_N: usize = 368;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CONN_IDLE: Duration = Duration::from_secs(15);
const CROSS_RUN_GAP_PCT: f64 = 30.0;
const CROSS_RUN_CONTROL_PCT: f64 = 10.0;
const AUTH_EXPIRED: &str = "auth_expired";
const REPORT_DIR: &str = ".agent/reports/benchmarks/measure";

// ---------- Thống kê dùng chung (measure, compare, explain --runs, bench-static) ----------

/// Phân vị theo thứ hạng gần nhất: `x[ceil(p*n)-1]`, cùng biểu thức với `bench.mjs`.
/// Dãy đã sắp xếp. Dãy rỗng trả `None`.
pub fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let n = sorted.len();
    let rank = (p * n as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, n) - 1])
}

fn sort_values(v: &mut [f64]) {
    v.sort_unstable_by(|a, b| a.total_cmp(b));
}

fn median(v: &mut [f64]) -> Option<f64> {
    sort_values(v);
    percentile(v, 0.5)
}

/// Tóm tắt một dãy mili giây. Đổi thứ tự `values`.
/// p95 chỉ có khi n >= 72 và p99 khi n >= 368; dưới ngưỡng trả `null`, vì khi đó khoảng tin cậy 95% không có cận trên trong mẫu.
/// `dispersion` là `1,4826 * MAD / median`, ước lượng độ lệch chuẩn bền vững theo đơn vị tương đối.
pub fn summarize(values: &mut [f64]) -> Value {
    sort_values(values);
    let n = values.len();
    let median_ms = percentile(values, 0.5);
    let dispersion = match median_ms {
        Some(m) if m > 0.0 => {
            let mut dev: Vec<f64> = values.iter().map(|x| (x - m).abs()).collect();
            median(&mut dev).map(|mad| 1.4826 * mad / m)
        }
        _ => None,
    };
    let mean = (n > 0).then(|| values.iter().sum::<f64>() / n as f64);
    json!({
        "n": n,
        "min": values.first().copied(),
        "p50": median_ms,
        "p95": if n >= P95_MIN_N { percentile(values, 0.95) } else { None },
        "p99": if n >= P99_MIN_N { percentile(values, 0.99) } else { None },
        "max": values.last().copied(),
        "mean": mean,
        "dispersion": dispersion,
    })
}

/// SplitMix64: bộ sinh số giả ngẫu nhiên có hạt giống cố định, không cần crate ngoài.
struct SplitMix(u64);

impl SplitMix {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Trung vị của các nhóm được chọn theo chỉ số `idx` (ghép cặp: cùng chỉ số cho cả hai bên).
fn pick_median(groups: &[Vec<f64>], idx: &[usize], buf: &mut Vec<f64>) -> f64 {
    buf.clear();
    for &i in idx {
        buf.extend_from_slice(&groups[i]);
    }
    median(buf).unwrap_or(0.0)
}

fn resample_median(groups: &[Vec<f64>], rng: &mut SplitMix, buf: &mut Vec<f64>) -> f64 {
    buf.clear();
    for _ in 0..groups.len() {
        let g = &groups[(rng.next_u64() % groups.len() as u64) as usize];
        buf.extend_from_slice(g);
    }
    median(buf).unwrap_or(0.0)
}

/// Khoảng tin cậy 95% bootstrap của hiệu trung vị `B - A`, 2.000 lần, hạt giống cố định.
/// Đơn vị lấy mẫu lại là một nhóm (vòng hoặc tệp), không phải từng request, vì các mẫu liền nhau tương quan.
/// `paired`: hai bên có cùng số nhóm và nhóm thứ i của A ghép với nhóm thứ i của B (cùng lượt chạy); khi đó chọn cùng chỉ số cho cả hai bên.
/// Yêu cầu cả hai bên có ít nhất một nhóm, và khi `paired` thì cùng số nhóm.
pub fn bootstrap_ci(a: &[Vec<f64>], b: &[Vec<f64>], paired: bool) -> (f64, f64) {
    let mut rng = SplitMix(BOOTSTRAP_SEED);
    let mut deltas = Vec::with_capacity(BOOTSTRAP_ITERS);
    let (mut buf_a, mut buf_b) = (Vec::new(), Vec::new());
    for _ in 0..BOOTSTRAP_ITERS {
        let (ma, mb) = if paired {
            let idx: Vec<usize> = (0..a.len()).map(|_| (rng.next_u64() % a.len() as u64) as usize).collect();
            (pick_median(a, &idx, &mut buf_a), pick_median(b, &idx, &mut buf_b))
        } else {
            (resample_median(a, &mut rng, &mut buf_a), resample_median(b, &mut rng, &mut buf_b))
        };
        deltas.push(mb - ma);
    }
    sort_values(&mut deltas);
    (
        percentile(&deltas, 0.025).unwrap_or(0.0),
        percentile(&deltas, 0.975).unwrap_or(0.0),
    )
}

// ---------- Kịch bản ----------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCase {
    id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenario {
    v: u32,
    name: String,
    runs: usize,
    #[serde(default)]
    warmup: usize,
    targets: BTreeMap<String, String>,
    cases: Vec<RawCase>,
    #[serde(default)]
    equal: Vec<(String, String)>,
    #[serde(default)]
    rate: Option<f64>,
}

#[derive(Debug)]
pub struct EqualRule {
    pub a_case: usize,
    pub a_ptr: String,
    pub b_case: usize,
    pub b_ptr: String,
    pub text: String,
}

#[derive(Debug)]
pub struct Plan {
    pub name: String,
    pub runs: usize,
    pub warmup: usize,
    pub rate: Option<f64>,
    /// (khóa `a`/`b`, gốc URL loopback, không có đường dẫn)
    pub targets: Vec<(String, String)>,
    /// (id, đường dẫn kèm query)
    pub cases: Vec<(String, String)>,
    pub equal: Vec<EqualRule>,
}

fn check_loopback_base(url: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "chỉ cho phép http:// tới loopback".to_string())?;
    if rest.contains('/') {
        return Err("gốc target không được có đường dẫn".into());
    }
    let (host, port) = rest
        .rsplit_once(':')
        .ok_or_else(|| "target thiếu cổng".to_string())?;
    if !matches!(host, "127.0.0.1" | "127.0.0.2" | "localhost") {
        return Err("chỉ đo loopback (127.0.0.1 / 127.0.0.2 / localhost)".into());
    }
    match port.parse::<u16>() {
        Ok(p) if p > 0 => Ok(()),
        _ => Err("cổng target không hợp lệ".into()),
    }
}

fn split_ref(text: &str) -> Result<(String, String), String> {
    let (id, ptr) = text
        .split_once('#')
        .ok_or_else(|| format!("equal '{text}' thiếu '#<con trỏ JSON>'"))?;
    if !ptr.is_empty() && !ptr.starts_with('/') {
        return Err(format!("con trỏ JSON trong '{text}' phải bắt đầu bằng '/'"));
    }
    Ok((id.to_string(), ptr.to_string()))
}

/// Kiểm và chuyển kịch bản thành `Plan`. Từ chối header xác thực, chuỗi nhạy cảm và mọi trường lạ.
pub fn parse_scenario(raw: &str) -> Result<Plan, (String, i32)> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("authorization") || lower.contains("x-employee") || lower.contains("cookie")
        || redact_secrets(raw) != raw
    {
        return Err((
            "kịch bản chứa header xác thực hoặc chuỗi nhạy cảm; token chỉ đi qua COGAIN_MEASURE_HEADERS.".into(),
            EXIT_POLICY_DENY,
        ));
    }
    let sc: RawScenario = serde_json::from_str(raw)
        .map_err(|e| (format!("kịch bản không hợp lệ: {e}"), EXIT_INVALID_ARGS))?;
    let bad = |m: String| (m, EXIT_INVALID_ARGS);
    if sc.v != 1 {
        return Err(bad("trường v phải bằng 1".into()));
    }
    if sc.name.trim().is_empty() || sc.name.len() > 64 {
        return Err(bad("name phải có 1..64 ký tự".into()));
    }
    if sc.runs < 1 || sc.runs > MAX_RUNS {
        return Err(bad(format!("runs phải nằm trong 1..{MAX_RUNS}")));
    }
    if sc.warmup > MAX_WARMUP {
        return Err(bad(format!("warmup tối đa {MAX_WARMUP}")));
    }
    if let Some(r) = sc.rate {
        if !r.is_finite() || r <= 0.0 || r > MAX_RATE {
            return Err(bad(format!("rate phải nằm trong (0, {MAX_RATE}] request/giây")));
        }
    }
    if !sc.targets.contains_key("a") || sc.targets.len() > 2 {
        return Err(bad("targets phải có khóa a, và tùy chọn thêm b".into()));
    }
    let mut targets = Vec::new();
    for (key, base) in &sc.targets {
        if key != "a" && key != "b" {
            return Err(bad(format!("khóa target '{key}' không hợp lệ (chỉ a hoặc b)")));
        }
        check_loopback_base(base).map_err(|m| (m, EXIT_POLICY_DENY))?;
        targets.push((key.clone(), base.trim_end_matches('/').to_string()));
    }
    if sc.cases.is_empty() || sc.cases.len() > MAX_CASES {
        return Err(bad(format!("cases phải có 1..{MAX_CASES} mục")));
    }
    let mut cases: Vec<(String, String)> = Vec::new();
    for c in &sc.cases {
        let id_ok = !c.id.is_empty()
            && c.id.len() <= 32
            && c.id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
        if !id_ok {
            return Err(bad(format!("id case '{}' không hợp lệ", c.id)));
        }
        if cases.iter().any(|(id, _)| id == &c.id) {
            return Err(bad(format!("id case '{}' bị trùng", c.id)));
        }
        if !c.path.starts_with('/')
            || c.path.len() > 2048
            || c.path.contains("://")
            || c.path.contains('#')
            || c.path.chars().any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(bad(format!("path của case {} phải bắt đầu bằng '/' và không chứa khoảng trắng, '#' hay URL đầy đủ", c.id)));
        }
        cases.push((c.id.clone(), c.path.clone()));
    }
    let index_of = |id: &str| cases.iter().position(|(cid, _)| cid == id);
    let mut equal = Vec::new();
    for (left, right) in &sc.equal {
        let (ia, pa) = split_ref(left).map_err(bad)?;
        let (ib, pb) = split_ref(right).map_err(bad)?;
        let a_case = index_of(&ia).ok_or_else(|| bad(format!("equal tham chiếu case '{ia}' không tồn tại")))?;
        let b_case = index_of(&ib).ok_or_else(|| bad(format!("equal tham chiếu case '{ib}' không tồn tại")))?;
        equal.push(EqualRule {
            a_case,
            a_ptr: pa,
            b_case,
            b_ptr: pb,
            text: format!("{left} = {right}"),
        });
    }
    Ok(Plan {
        name: sc.name,
        runs: sc.runs,
        warmup: sc.warmup,
        rate: sc.rate,
        targets,
        cases,
        equal,
    })
}

// ---------- Header xác thực ----------

#[derive(Debug, Default)]
pub struct Auth {
    pub headers: Vec<(String, String)>,
    /// Các giá trị token, dùng để che khỏi mọi thông báo lỗi.
    pub secrets: Vec<String>,
}

/// Đọc JSON map header từ `COGAIN_MEASURE_HEADERS`. Lỗi không bao giờ in giá trị.
pub fn parse_auth(raw: Option<&str>) -> Result<Auth, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Auth::default());
    };
    let map: Map<String, Value> = serde_json::from_str(raw).map_err(|_| {
        format!("{TOKEN_ENV} phải là JSON object {{tên_header: giá_trị}}; nội dung không được in.")
    })?;
    let mut auth = Auth::default();
    for (name, value) in map {
        let Some(val) = value.as_str() else {
            return Err(format!("header {name} phải có giá trị chuỗi."));
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("tên header không hợp lệ.".into());
        }
        if val.is_empty() || val.contains(['\r', '\n']) {
            return Err(format!("giá trị header {name} không hợp lệ."));
        }
        if val.len() >= 4 {
            auth.secrets.push(val.to_string());
        }
        auth.headers.push((name, val.to_string()));
    }
    Ok(auth)
}

fn scrub(msg: &str, secrets: &[String]) -> String {
    let mut out = redact_secrets(msg);
    for s in secrets {
        out = out.replace(s.as_str(), "[REDACTED]");
    }
    out
}

// ---------- Client ----------

pub fn make_agent() -> Agent {
    let cfg = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_idle_age(CONN_IDLE)
        .build();
    Agent::new_with_config(cfg)
}

struct Reply {
    status: u16,
    server_ms: Option<f64>,
    bytes: usize,
}

/// Gửi GET và đọc hết thân vào `buf` (tái dùng). Đồng hồ do người gọi bấm quanh hàm này.
fn fire(
    agent: &Agent,
    url: &str,
    headers: &[(String, String)],
    buf: &mut Vec<u8>,
) -> Result<Reply, String> {
    buf.clear();
    let mut req = agent.get(url).header("accept", "*/*");
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut resp = req.call().map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let server_ms = resp
        .headers()
        .get("x-server-ms")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<f64>().ok());
    resp.body_mut()
        .as_reader()
        .read_to_end(buf)
        .map_err(|e| e.to_string())?;
    Ok(Reply {
        status,
        server_ms,
        bytes: buf.len(),
    })
}

enum Fetch {
    Ok(Value),
    Failed(String),
    AuthExpired,
}

/// Accept-Encoding của request kiểm nội dung: luôn `identity` để so nội dung đã giải nén.
const CHECK_ACCEPT_ENCODING: &str = "identity";

/// Request kiểm nội dung, nằm ngoài vùng đo. JSON được so bằng giá trị; không phải JSON thì so bằng SHA-256.
fn fetch_check(agent: &Agent, url: &str, headers: &[(String, String)], secrets: &[String]) -> Fetch {
    let mut req = agent
        .get(url)
        .header("accept", "*/*")
        .header("accept-encoding", CHECK_ACCEPT_ENCODING);
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("accept-encoding") {
            req = req.header(k.as_str(), v.as_str());
        }
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(e) => return Fetch::Failed(scrub(&e.to_string(), secrets)),
    };
    let status = resp.status().as_u16();
    if status == 401 {
        return Fetch::AuthExpired;
    }
    let body = match resp.body_mut().with_config().limit(MAX_CHECK_BODY).read_to_vec() {
        Ok(b) => b,
        Err(e) => return Fetch::Failed(scrub(&e.to_string(), secrets)),
    };
    if status != 200 {
        return Fetch::Failed(format!("status {status}"));
    }
    Fetch::Ok(
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(hex::encode(Sha256::digest(&body)))),
    )
}

// ---------- Vòng đo ----------

#[derive(Clone, Debug)]
pub struct Sample {
    pub case: usize,
    pub target: usize,
    pub round: usize,
    pub status: u16,
    pub bytes: usize,
    pub server_ms: Option<f64>,
    /// Thời điểm dự kiến gửi (vòng mở), tính từ đầu lượt chạy.
    pub sched_ms: Option<f64>,
    /// Thời điểm gửi thật.
    pub sent_ms: f64,
    /// Thời điểm đọc xong thân.
    pub done_ms: f64,
    pub error: Option<String>,
}

impl Sample {
    /// Độ trễ báo cáo: vòng mở tính từ thời điểm dự kiến (không che lại chờ đợi trong hàng đợi), vòng kín tính từ lúc gửi.
    pub fn elapsed_ms(&self) -> f64 {
        self.done_ms - self.sched_ms.unwrap_or(self.sent_ms)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Job {
    pub case: usize,
    pub target: usize,
    pub round: usize,
}

#[derive(Debug)]
pub struct Check {
    pub pre: Value,
    /// "ok" | "precheck_failed" | "changed" | "postcheck_failed"
    pub verdict: &'static str,
}

#[derive(Debug)]
pub struct Run {
    pub samples: Vec<Sample>,
    /// `checks[case][target]`
    pub checks: Vec<Vec<Check>>,
    /// Kết quả từng quy tắc `equal`, cùng thứ tự với `Plan::equal`.
    pub equal: Vec<bool>,
    pub reasons: Vec<String>,
}

fn ms_since(t0: Instant, t: Instant) -> f64 {
    t.duration_since(t0).as_secs_f64() * 1000.0
}

/// Chạy một pha: các job được xử lý theo thứ tự. Vòng mở: job `i` có lịch `start + i/rate`.
fn run_phase(
    rate: Option<f64>,
    t0: Instant,
    pool: &[Vec<Agent>],
    urls: &[Vec<String>],
    headers: &[(String, String)],
    secrets: &[String],
    jobs: &[Job],
) -> Result<Vec<Sample>, String> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let expired = AtomicBool::new(false);
    let start = Instant::now();
    let workers = pool.len().min(jobs.len());
    let out: Vec<Sample> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|w| {
                let (next, stop, expired) = (&next, &stop, &expired);
                scope.spawn(move || {
                    let mut got = Vec::new();
                    let mut buf = Vec::new();
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= jobs.len() {
                            break;
                        }
                        let job = jobs[i];
                        let sched = rate.map(|r| start + Duration::from_secs_f64(i as f64 / r));
                        if let Some(s) = sched {
                            let now = Instant::now();
                            if s > now {
                                thread::sleep(s - now);
                            }
                        }
                        let sent = Instant::now();
                        let res = fire(
                            &pool[w][job.target],
                            &urls[job.target][job.case],
                            headers,
                            &mut buf,
                        );
                        let done = Instant::now();
                        let mut s = Sample {
                            case: job.case,
                            target: job.target,
                            round: job.round,
                            status: 0,
                            bytes: 0,
                            server_ms: None,
                            sched_ms: sched.map(|t| ms_since(t0, t)),
                            sent_ms: ms_since(t0, sent),
                            done_ms: ms_since(t0, done),
                            error: None,
                        };
                        match res {
                            Ok(r) => {
                                if r.status == 401 {
                                    expired.store(true, Ordering::Relaxed);
                                    stop.store(true, Ordering::Relaxed);
                                    break;
                                }
                                s.status = r.status;
                                s.bytes = r.bytes;
                                s.server_ms = r.server_ms;
                                if r.status != 200 {
                                    s.error = Some(format!("status {}", r.status));
                                }
                            }
                            Err(e) => s.error = Some(scrub(&e, secrets)),
                        }
                        got.push(s);
                    }
                    got
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("worker đo panic"))
            .collect()
    });
    if expired.load(Ordering::Relaxed) {
        return Err(AUTH_EXPIRED.into());
    }
    Ok(out)
}

/// Thứ tự job cho một pha: mỗi vòng chạy mọi target; với hai target thì đảo thứ tự ở vòng lẻ (AB, BA, AB...).
fn jobs_for(case: usize, rounds: usize, nt: usize) -> Vec<Job> {
    let mut v = Vec::with_capacity(rounds * nt);
    for round in 0..rounds {
        let order: Vec<usize> = if nt == 2 && round % 2 == 1 {
            vec![1, 0]
        } else {
            (0..nt).collect()
        };
        for target in order {
            v.push(Job { case, target, round });
        }
    }
    v
}

/// Chạy kịch bản. Trả `Err("auth_expired")` khi gặp 401; không tự đăng nhập lại.
pub fn execute(plan: &Plan, auth: &Auth) -> Result<Run, String> {
    let nt = plan.targets.len();
    let nc = plan.cases.len();
    let workers = if plan.rate.is_some() { MAX_WORKERS } else { 1 };
    let pool: Vec<Vec<Agent>> = (0..workers)
        .map(|_| (0..nt).map(|_| make_agent()).collect())
        .collect();
    let checker: Vec<Agent> = (0..nt).map(|_| make_agent()).collect();
    let urls: Vec<Vec<String>> = (0..nt)
        .map(|t| {
            plan.cases
                .iter()
                .map(|(_, path)| format!("{}{}", plan.targets[t].1, path))
                .collect()
        })
        .collect();
    let t0 = Instant::now();
    let mut samples = Vec::new();
    let mut checks: Vec<Vec<Check>> = Vec::new();
    let mut reasons = Vec::new();

    for ci in 0..nc {
        let mut pres: Vec<Option<Value>> = Vec::with_capacity(nt);
        for ti in 0..nt {
            match fetch_check(&checker[ti], &urls[ti][ci], &auth.headers, &auth.secrets) {
                Fetch::Ok(v) => pres.push(Some(v)),
                Fetch::Failed(m) => {
                    reasons.push(format!("{}/{} tiền kiểm: {m}", plan.cases[ci].0, plan.targets[ti].0));
                    pres.push(None);
                }
                Fetch::AuthExpired => return Err(AUTH_EXPIRED.into()),
            }
        }
        if plan.warmup > 0 {
            let jobs = jobs_for(ci, plan.warmup, nt);
            run_phase(plan.rate, t0, &pool, &urls, &auth.headers, &auth.secrets, &jobs)?;
        }
        let jobs = jobs_for(ci, plan.runs, nt);
        samples.extend(run_phase(plan.rate, t0, &pool, &urls, &auth.headers, &auth.secrets, &jobs)?);
        let mut row = Vec::with_capacity(nt);
        for ti in 0..nt {
            let verdict = match (&pres[ti], fetch_check(&checker[ti], &urls[ti][ci], &auth.headers, &auth.secrets)) {
                (_, Fetch::AuthExpired) => return Err(AUTH_EXPIRED.into()),
                (None, _) => "precheck_failed",
                (Some(_), Fetch::Failed(m)) => {
                    reasons.push(format!("{}/{} hậu kiểm: {m}", plan.cases[ci].0, plan.targets[ti].0));
                    "postcheck_failed"
                }
                (Some(p), Fetch::Ok(v)) => {
                    if *p == v {
                        "ok"
                    } else {
                        reasons.push(format!(
                            "{}/{} nội dung đổi trong lúc đo",
                            plan.cases[ci].0, plan.targets[ti].0
                        ));
                        "changed"
                    }
                }
            };
            row.push(Check {
                pre: pres[ti].clone().unwrap_or(Value::Null),
                verdict,
            });
        }
        checks.push(row);
    }
    let equal = plan
        .equal
        .iter()
        .map(|rule| {
            (0..nt).all(|t| {
                let a = checks[rule.a_case][t].pre.pointer(&rule.a_ptr);
                let b = checks[rule.b_case][t].pre.pointer(&rule.b_ptr);
                matches!((a, b), (Some(x), Some(y)) if !x.is_null() && x == y)
            })
        })
        .collect();
    Ok(Run {
        samples,
        checks,
        equal,
        reasons,
    })
}

// ---------- Ghi kết quả ----------

/// Accept-Encoding thực gửi ở vùng đo: lấy từ auth (không phân biệt hoa thường), không có thì `none` (ureq không gzip nên không tự thêm).
fn measure_accept_encoding(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"))
        .map_or_else(|| "none".to_string(), |(_, v)| v.clone())
}

fn target_doc(plan: &Plan, label: &str, run: &Run, ti: usize, concurrency: usize, measure_enc: &str) -> Value {
    let (key, base) = &plan.targets[ti];
    let mut reasons: Vec<String> = Vec::new();
    let mut errors = 0usize;
    let mut cases = Map::new();
    let mut summary = Map::new();
    for (ci, (cid, _)) in plan.cases.iter().enumerate() {
        let mut mine: Vec<&Sample> = run
            .samples
            .iter()
            .filter(|s| s.case == ci && s.target == ti)
            .collect();
        mine.sort_by(|a, b| a.round.cmp(&b.round).then(a.sent_ms.total_cmp(&b.sent_ms)));
        let mut ok_ms = Vec::new();
        let mut rows = Vec::new();
        for s in &mine {
            let mut row = json!({
                "round": s.round,
                "status": s.status,
                "bytes": s.bytes,
                "serverMs": s.server_ms,
                "schedMs": s.sched_ms,
                "sentMs": s.sent_ms,
            });
            match &s.error {
                None => {
                    let e = s.elapsed_ms();
                    ok_ms.push(e);
                    row["elapsedMs"] = json!(e);
                }
                Some(msg) => {
                    errors += 1;
                    row["error"] = json!(msg);
                }
            }
            rows.push(row);
        }
        summary.insert(cid.clone(), summarize(&mut ok_ms));
        cases.insert(cid.clone(), Value::Array(rows));
        let verdict = run.checks[ci][ti].verdict;
        if verdict != "ok" {
            reasons.push(format!("{cid}: {verdict}"));
        }
    }
    let equal_fail: Vec<String> = plan
        .equal
        .iter()
        .zip(&run.equal)
        .filter(|(_, ok)| !**ok)
        .map(|(rule, _)| format!("equal không khớp: {}", rule.text))
        .collect();
    reasons.extend(equal_fail);
    if errors > 0 {
        reasons.push(format!("{errors} lượt lỗi hoặc sai status"));
    }
    let checks: Map<String, Value> = plan
        .cases
        .iter()
        .enumerate()
        .map(|(ci, (cid, _))| (cid.clone(), json!({ "verdict": run.checks[ci][ti].verdict })))
        .collect();
    let equal: Vec<Value> = plan
        .equal
        .iter()
        .zip(&run.equal)
        .map(|(rule, ok)| json!({ "rule": rule.text, "ok": ok }))
        .collect();
    json!({
        "schema": SCHEMA,
        "v": 1,
        "label": label,
        "name": plan.name,
        "target": key,
        "url": base,
        "createdAt": now_iso_utc(),
        "mode": if plan.rate.is_some() { "open" } else { "closed" },
        "rateRps": plan.rate,
        "runs": plan.runs,
        "warmup": plan.warmup,
        "concurrency": concurrency,
        "valid": reasons.is_empty(),
        "invalidReasons": reasons,
        "errors": errors,
        "acceptEncoding": { "measure": measure_enc, "check": CHECK_ACCEPT_ENCODING },
        "checks": checks,
        "equal": equal,
        "cases": cases,
        "summary": summary,
    })
}

fn report_dir(root: &Path) -> PathBuf {
    root.join(REPORT_DIR)
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 64
        && label.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn write_new(path: &Path, doc: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("tạo thư mục báo cáo: {e}"))?;
    }
    let body = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("không ghi được {} (đã tồn tại?): {e}", path.display()))?;
    writeln!(f, "{body}").map_err(|e| e.to_string())
}

// ---------- CLI ----------

fn print_help() {
    println!(
        "cogain-fast run measure - Đo HTTP có kiểm soát (loopback), vòng kín hoặc vòng mở, kèm so sánh bootstrap

Cách dùng:
  cogain-fast run measure --scenario <tệp.json> --label <nhãn>
  cogain-fast run measure compare --a <tệp,...> --b <tệp,...> [--equivalent <pct>]
  cogain-fast run measure compare --a <tệp,...> --b <tệp,...> --cross-run --control <case>

So cùng lượt (không --cross-run): mọi tệp hai bên phải có chung một nhãn không rỗng; tệp không có nhãn bị từ chối.
Hai lượt khác nhau: dùng --cross-run, cần --control và tối thiểu 7 mẫu mỗi bên để kết luận.

Ghi kết quả: .agent/reports/benchmarks/measure/<nhãn>.<a|b>.json (không ghi đè).
Token: biến COGAIN_MEASURE_HEADERS = JSON map header (vd {{\"Authorization\":\"Bearer ...\"}}), bị xóa khỏi tiến trình sau khi đọc.

Kết luận compare nhìn từ B so với A: nhanh_hon (B nhanh hơn), cham_hon, tuong_duong (cần --equivalent), khong_ket_luan."
    );
}

fn opt<'a>(args: &'a [String], key: &str) -> Result<Option<&'a str>, String> {
    match args.iter().position(|a| a == key) {
        None => Ok(None),
        Some(i) => args
            .get(i + 1)
            .map(|v| Some(v.as_str()))
            .ok_or_else(|| format!("{key} thiếu giá trị")),
    }
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_help();
        return EXIT_OK;
    }
    if args[0] == "compare" {
        return run_compare(&args[1..]);
    }
    run_measure(args)
}

fn run_measure(args: &[String]) -> i32 {
    let parsed = (|| -> Result<(String, String), String> {
        let scenario = opt(args, "--scenario")?.ok_or("Cần --scenario <tệp.json>")?;
        let label = opt(args, "--label")?.ok_or("Cần --label <nhãn>")?;
        Ok((scenario.to_string(), label.to_string()))
    })();
    let (scenario_path, label) = match parsed {
        Ok(v) => v,
        Err(m) => {
            eprintln!("✖ {m}");
            return EXIT_INVALID_ARGS;
        }
    };
    if !valid_label(&label) {
        eprintln!("✖ --label chỉ gồm a-z, 0-9 và '-' (tối đa 64 ký tự).");
        return EXIT_INVALID_ARGS;
    }
    let root = match resolve_target_root(None) {
        Ok(r) => r,
        Err((m, code)) => {
            eprintln!("✖ {m}");
            return code;
        }
    };
    let raw = match fs::read_to_string(&scenario_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("✖ Không đọc được kịch bản {scenario_path}: {e}");
            return EXIT_INVALID_ARGS;
        }
    };
    let plan = match parse_scenario(&raw) {
        Ok(p) => p,
        Err((m, code)) => {
            eprintln!("✖ {m}");
            return code;
        }
    };
    let dir = report_dir(&root);
    let outputs: Vec<PathBuf> = plan
        .targets
        .iter()
        .map(|(k, _)| dir.join(format!("{label}.{k}.json")))
        .collect();
    if let Some(existing) = outputs.iter().find(|p| p.exists()) {
        eprintln!("✖ {} đã tồn tại; chọn nhãn khác (không ghi đè).", existing.display());
        return EXIT_INVALID_ARGS;
    }
    // Đọc token rồi xóa biến khỏi tiến trình, trước khi có luồng nào được tạo.
    let auth = match parse_auth(std::env::var(TOKEN_ENV).ok().as_deref()) {
        Ok(a) => a,
        Err(m) => {
            eprintln!("✖ {m}");
            return EXIT_INVALID_ARGS;
        }
    };
    std::env::remove_var(TOKEN_ENV);

    let run = match execute(&plan, &auth) {
        Ok(r) => r,
        Err(e) if e == AUTH_EXPIRED => {
            println!("{}", json!({ "status": AUTH_EXPIRED, "written": [] }));
            eprintln!("✖ 401: token hết hạn. Chạy lại `cogain-browser.cjs with-auth`; không ghi kết quả.");
            return EXIT_DEGRADED;
        }
        Err(e) => {
            eprintln!("✖ {}", scrub(&e, &auth.secrets));
            return EXIT_FAIL;
        }
    };
    let concurrency = if plan.rate.is_some() { MAX_WORKERS } else { 1 };
    let mut lines = Vec::new();
    for (ti, path) in outputs.iter().enumerate() {
        let doc = target_doc(&plan, &label, &run, ti, concurrency, &measure_accept_encoding(&auth.headers));
        if let Err(m) = write_new(path, &doc) {
            eprintln!("✖ {}", scrub(&m, &auth.secrets));
            return EXIT_FAIL;
        }
        println!("ghi {}", path.display());
        let valid = doc["valid"].as_bool().unwrap_or(false);
        lines.push(format!("[{}] hợp lệ={valid}", plan.targets[ti].0));
        for (cid, _) in &plan.cases {
            let s = &doc["summary"][cid];
            lines.push(format!(
                "  {cid}: n={} p50={} p95={} p99={} ms",
                s["n"],
                fmt_opt(&s["p50"]),
                fmt_opt(&s["p95"]),
                fmt_opt(&s["p99"])
            ));
        }
    }
    for l in lines.iter().take(20) {
        println!("{l}");
    }
    if run.reasons.iter().any(|r| !r.is_empty()) {
        for r in run.reasons.iter().take(5) {
            eprintln!("! {}", scrub(r, &auth.secrets));
        }
    }
    EXIT_OK
}

fn fmt_opt(v: &Value) -> String {
    match v.as_f64() {
        Some(x) => format!("{x:.3}"),
        None => "-".to_string(),
    }
}

// ---------- compare ----------

#[derive(Debug, Clone)]
struct Obs {
    round: Option<u64>,
    ms: f64,
}

#[derive(Debug)]
struct Series {
    valid: bool,
    label: Option<String>,
    cases: BTreeMap<String, Vec<Obs>>,
}

fn load_series(path: &str) -> Result<Series, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let doc: Value = serde_json::from_str(&raw).map_err(|e| format!("{path}: JSON lỗi: {e}"))?;
    let mut valid = doc.get("valid").and_then(Value::as_bool).unwrap_or(true);
    let mut cases = BTreeMap::new();
    let obj = doc
        .get("cases")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{path}: thiếu object cases"))?;
    for (id, rows) in obj {
        let rows = rows.as_array().ok_or_else(|| format!("{path}: case {id} không phải mảng"))?;
        let mut out = Vec::new();
        for row in rows {
            if row.get("error").is_some_and(|e| !e.is_null()) {
                valid = false;
                continue;
            }
            let ms = row
                .get("elapsedMs")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("{path}: case {id} thiếu elapsedMs"))?;
            out.push(Obs {
                round: row.get("round").and_then(Value::as_u64),
                ms,
            });
        }
        cases.insert(id.clone(), out);
    }
    let label = doc.get("label").and_then(Value::as_str).map(str::to_string);
    Ok(Series { valid, label, cases })
}

/// Đơn vị lấy mẫu lại: mỗi tệp khi có từ 6 tệp mỗi bên; ngược lại mỗi vòng (gộp các tệp cùng số vòng).
fn units(side: &[Series], id: &str) -> Vec<Vec<f64>> {
    if side.len() >= 6 {
        return side
            .iter()
            .map(|s| s.cases.get(id).map(|v| v.iter().map(|o| o.ms).collect()).unwrap_or_default())
            .collect();
    }
    let mut by_round: BTreeMap<u64, Vec<f64>> = BTreeMap::new();
    let mut loose: Vec<Vec<f64>> = Vec::new();
    for s in side {
        for o in s.cases.get(id).into_iter().flatten() {
            match o.round {
                Some(r) => by_round.entry(r).or_default().push(o.ms),
                None => loose.push(vec![o.ms]),
            }
        }
    }
    by_round.into_values().chain(loose).collect()
}

/// Kết luận cùng lượt chạy (hai target xen kẽ): tin khoảng tin cậy bootstrap.
pub fn decide_same_run(
    valid: bool,
    n_a: usize,
    n_b: usize,
    ci: (f64, f64),
    med_a: f64,
    equivalent_pct: Option<f64>,
) -> (&'static str, &'static str) {
    if !valid {
        return ("khong_ket_luan", "lượt đo có lỗi hoặc sai nội dung");
    }
    if n_a == 0 || n_b == 0 {
        return ("khong_ket_luan", "thiếu mẫu");
    }
    let (lo, hi) = ci;
    if let Some(pct) = equivalent_pct {
        let band = med_a.abs() * pct / 100.0;
        if lo >= -band && hi <= band {
            return ("tuong_duong", "khoảng tin cậy nằm trong biên tương đương");
        }
    }
    if hi < 0.0 {
        ("nhanh_hon", "khoảng tin cậy của B âm: B nhanh hơn A")
    } else if lo > 0.0 {
        ("cham_hon", "khoảng tin cậy của B dương: B chậm hơn A")
    } else {
        ("khong_ket_luan", "khoảng tin cậy chứa 0")
    }
}

/// Số mẫu tối thiểu mỗi bên để kết luận cross-run.
const CROSS_RUN_MIN_N: usize = 7;

/// Kết luận hai lượt chạy khác nhau: chênh hơn 30%, case đối chứng lệch không quá 10%, cần ít nhất 7 mẫu mỗi bên và khoảng tin cậy 95% nằm hoàn toàn cùng phía với chênh lệch.
pub fn decide_cross_run(valid: bool, n_a: usize, n_b: usize, rel_pct: f64, control_rel_pct: f64, ci: (f64, f64)) -> (&'static str, &'static str) {
    if !valid {
        return ("khong_ket_luan", "lượt đo có lỗi hoặc sai nội dung");
    }
    if n_a == 0 || n_b == 0 {
        return ("khong_ket_luan", "thiếu mẫu");
    }
    if !rel_pct.is_finite() || !control_rel_pct.is_finite() {
        return ("khong_ket_luan", "median A bằng 0");
    }
    if n_a < CROSS_RUN_MIN_N || n_b < CROSS_RUN_MIN_N {
        return ("khong_ket_luan", "cần ít nhất 7 mẫu mỗi bên");
    }
    if control_rel_pct.abs() > CROSS_RUN_CONTROL_PCT {
        return ("khong_ket_luan", "case đối chứng lệch quá 10%: lượt chạy không ổn định");
    }
    if rel_pct.abs() < CROSS_RUN_GAP_PCT {
        return ("khong_ket_luan", "chênh dưới 30%");
    }
    let (lo, hi) = ci;
    if rel_pct < 0.0 && hi < 0.0 {
        ("nhanh_hon", "chênh hơn 30%, đối chứng ổn định và khoảng tin cậy nằm về một phía")
    } else if rel_pct > 0.0 && lo > 0.0 {
        ("cham_hon", "chênh hơn 30%, đối chứng ổn định và khoảng tin cậy nằm về một phía")
    } else {
        ("khong_ket_luan", "khoảng tin cậy chứa 0 hoặc ngược chiều với chênh lệch")
    }
}

/// Mọi tệp của hai bên phải có chung một nhãn không rỗng (cùng lượt chạy).
fn labels_consistent(labels: &[Option<&str>]) -> bool {
    match labels.first() {
        Some(Some(first)) if !first.is_empty() => labels.iter().all(|l| *l == Some(*first)),
        _ => false,
    }
}

fn run_compare(args: &[String]) -> i32 {
    let parsed = (|| -> Result<(Vec<String>, Vec<String>, Option<f64>, bool, Option<String>), String> {
        let a: Vec<String> = opt(args, "--a")?
            .ok_or("Cần --a <tệp,...>")?
            .split(',')
            .map(str::to_string)
            .collect();
        let b: Vec<String> = opt(args, "--b")?
            .ok_or("Cần --b <tệp,...>")?
            .split(',')
            .map(str::to_string)
            .collect();
        let eq = match opt(args, "--equivalent")? {
            Some(v) => Some(
                v.parse::<f64>()
                    .ok()
                    .filter(|x| x.is_finite() && *x >= 0.0)
                    .ok_or("--equivalent phải là số không âm (phần trăm)")?,
            ),
            None => None,
        };
        let cross = args.iter().any(|x| x == "--cross-run");
        let control = opt(args, "--control")?.map(str::to_string);
        Ok((a, b, eq, cross, control))
    })();
    let (a_paths, b_paths, equivalent, cross, control) = match parsed {
        Ok(v) => v,
        Err(m) => {
            eprintln!("✖ {m}");
            return EXIT_INVALID_ARGS;
        }
    };
    if cross && equivalent.is_some() {
        eprintln!("✖ --equivalent không dùng với --cross-run (chỉ kết luận chênh lệch).");
        return EXIT_INVALID_ARGS;
    }
    if cross && control.is_none() {
        eprintln!("✖ --cross-run cần --control <case đối chứng>.");
        return EXIT_INVALID_ARGS;
    }
    let load = |paths: &[String]| -> Result<Vec<Series>, String> { paths.iter().map(|p| load_series(p)).collect() };
    let (side_a, side_b) = match (load(&a_paths), load(&b_paths)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(m), _) | (_, Err(m)) => {
            eprintln!("✖ {m}");
            return EXIT_FAIL;
        }
    };
    if !cross {
        let labels: Vec<Option<&str>> = side_a.iter().chain(&side_b).map(|s| s.label.as_deref()).collect();
        if !labels_consistent(&labels) {
            eprintln!("✖ so cùng lượt cần mọi tệp có chung một nhãn không rỗng; hai lượt khác nhau dùng --cross-run.");
            return EXIT_INVALID_ARGS;
        }
    }
    let ids: BTreeSet<String> = side_a
        .iter()
        .chain(&side_b)
        .flat_map(|s| s.cases.keys().cloned())
        .collect();
    if let Some(c) = &control {
        if !ids.contains(c) {
            eprintln!("✖ case đối chứng '{c}' không có trong hai bên.");
            return EXIT_INVALID_ARGS;
        }
    }
    let valid = side_a.iter().chain(&side_b).all(|s| s.valid);
    let point = |side: &[Series], id: &str| -> Vec<f64> {
        side.iter().filter_map(|s| s.cases.get(id)).flatten().map(|o| o.ms).collect()
    };
    let control_rel = control.as_ref().map(|c| {
        let mut ma = point(&side_a, c);
        let mut mb = point(&side_b, c);
        match (median(&mut ma), median(&mut mb)) {
            (Some(x), Some(y)) if x > 0.0 => (y - x) / x * 100.0,
            _ => f64::NAN,
        }
    });
    // Ghép cặp theo chỉ số tệp: chỉ khi cùng lượt chạy và mỗi bên đủ 6 tệp với số tệp bằng nhau.
    let paired = !cross && side_a.len() >= 6 && side_a.len() == side_b.len();
    let mut cases = Map::new();
    for id in &ids {
        let mut va = point(&side_a, id);
        let mut vb = point(&side_b, id);
        let (n_a, n_b) = (va.len(), vb.len());
        let med_a = median(&mut va).unwrap_or(0.0);
        let med_b = median(&mut vb).unwrap_or(0.0);
        let delta = med_b - med_a;
        let rel = if med_a > 0.0 { delta / med_a * 100.0 } else { f64::NAN };
        let (ci, (conclusion, reason)) = if n_a > 0 && n_b > 0 && valid {
            let ci = bootstrap_ci(&units(&side_a, id), &units(&side_b, id), paired);
            let verdict = if cross {
                decide_cross_run(valid, n_a, n_b, rel, control_rel.unwrap_or(f64::NAN), ci)
            } else {
                decide_same_run(valid, n_a, n_b, ci, med_a, equivalent)
            };
            (Some(ci), verdict)
        } else {
            (None, decide_same_run(valid, n_a, n_b, (0.0, 0.0), med_a, equivalent))
        };
        cases.insert(
            id.clone(),
            json!({
                "nA": n_a,
                "nB": n_b,
                "medianA": med_a,
                "medianB": med_b,
                "deltaMs": delta,
                "relPct": rel,
                "ci95Ms": ci.map(|(lo, hi)| json!([lo, hi])),
                "conclusion": conclusion,
                "reason": reason,
            }),
        );
    }
    let doc = json!({
        "schema": COMPARE_SCHEMA,
        "mode": if cross { "cross-run" } else { "same-run" },
        "equivalentPct": equivalent,
        "control": control,
        "controlRelPct": control_rel,
        "valid": valid,
        "a": a_paths,
        "b": b_paths,
        "cases": cases,
    });
    println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    EXIT_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn seq(lo: usize, hi: usize) -> Vec<f64> {
        (lo..=hi).map(|x| x as f64).collect()
    }

    #[test]
    fn percentile_uses_nearest_rank_like_bench_mjs() {
        let v = seq(1, 100);
        assert_eq!(percentile(&v, 0.95), Some(95.0));
        assert_eq!(percentile(&v, 0.99), Some(99.0));
        assert_eq!(percentile(&v, 0.5), Some(50.0));
        assert_eq!(percentile(&[4.0, 9.0], 0.5), Some(4.0));
        assert_eq!(percentile(&[7.0], 0.99), Some(7.0));
        assert_eq!(percentile(&[], 0.5), None);
    }

    #[test]
    fn summarize_hides_tail_percentiles_below_sample_thresholds() {
        let mut n71 = seq(1, 71);
        let s71 = summarize(&mut n71);
        assert!(s71["p95"].is_null());
        let mut n72 = seq(1, 72);
        assert!(!summarize(&mut n72)["p95"].is_null());
        let mut n367 = seq(1, 367);
        assert!(summarize(&mut n367)["p99"].is_null());
        let mut n368 = seq(1, 368);
        assert!(!summarize(&mut n368)["p99"].is_null());
    }

    #[test]
    fn known_distribution_gives_exact_tail_values() {
        // 900 lượt 10 ms, 80 lượt 50 ms, 20 lượt 200 ms: p50=10, p95=50, p99=200.
        let mut v: Vec<f64> = Vec::new();
        v.extend(std::iter::repeat(10.0).take(900));
        v.extend(std::iter::repeat(50.0).take(80));
        v.extend(std::iter::repeat(200.0).take(20));
        let s = summarize(&mut v);
        assert_eq!(s["p50"].as_f64(), Some(10.0));
        assert_eq!(s["p95"].as_f64(), Some(50.0));
        assert_eq!(s["p99"].as_f64(), Some(200.0));
    }

    #[test]
    fn open_loop_latency_counts_from_scheduled_send_time() {
        let s = Sample {
            case: 0,
            target: 0,
            round: 0,
            status: 200,
            bytes: 1,
            server_ms: None,
            sched_ms: Some(100.0),
            sent_ms: 130.0,
            done_ms: 150.0,
            error: None,
        };
        assert_eq!(s.elapsed_ms(), 50.0);
    }

    #[test]
    fn bootstrap_is_deterministic_and_detects_a_real_shift() {
        let a: Vec<Vec<f64>> = (0..10).map(|r| seq(r * 10, r * 10 + 9)).collect();
        let b: Vec<Vec<f64>> = a.iter().map(|g| g.iter().map(|x| x + 50.0).collect()).collect();
        let first = bootstrap_ci(&a, &b, false);
        assert_eq!(first, bootstrap_ci(&a, &b, false));
        assert!(first.0 > 0.0 && first.1 > first.0, "CI phải nằm hoàn toàn dương: {first:?}");
        let same = bootstrap_ci(&a, &a, false);
        assert!(same.0 <= 0.0 && same.1 >= 0.0, "cùng dữ liệu thì CI phải chứa 0: {same:?}");
    }

    #[test]
    fn same_run_decision_needs_ci_outside_zero_or_equivalence_band() {
        assert_eq!(decide_same_run(true, 5, 5, (-3.0, -1.0), 100.0, None).0, "nhanh_hon");
        assert_eq!(decide_same_run(true, 5, 5, (1.0, 4.0), 100.0, None).0, "cham_hon");
        assert_eq!(decide_same_run(true, 5, 5, (-2.0, 2.0), 100.0, None).0, "khong_ket_luan");
        assert_eq!(decide_same_run(true, 5, 5, (-2.0, 2.0), 100.0, Some(5.0)).0, "tuong_duong");
        assert_eq!(decide_same_run(false, 5, 5, (-3.0, -1.0), 100.0, None).0, "khong_ket_luan");
    }

    #[test]
    fn cross_run_needs_thirty_percent_gap_and_stable_control() {
        assert_eq!(decide_cross_run(true, 7, 7, -40.0, 3.0, (-45.0, -35.0)).0, "nhanh_hon");
        assert_eq!(decide_cross_run(true, 7, 7, 35.0, -2.0, (30.0, 40.0)).0, "cham_hon");
        assert_eq!(decide_cross_run(true, 7, 7, 20.0, 1.0, (15.0, 25.0)).0, "khong_ket_luan");
        assert_eq!(decide_cross_run(true, 7, 7, 40.0, 12.0, (35.0, 45.0)).0, "khong_ket_luan");
    }

    #[test]
    fn cross_run_needs_seven_samples_and_ci_on_the_same_side() {
        assert_eq!(decide_cross_run(true, 6, 7, -40.0, 3.0, (-45.0, -35.0)).0, "khong_ket_luan");
        assert_eq!(decide_cross_run(true, 7, 7, -40.0, 3.0, (-40.0, 5.0)).0, "khong_ket_luan");
        assert_eq!(decide_cross_run(true, 7, 7, 35.0, -2.0, (-5.0, 40.0)).0, "khong_ket_luan");
    }

    #[test]
    fn percentile_gate_sizes_use_ceil_rank() {
        let s72: Vec<f64> = (1..=72).map(f64::from).collect();
        assert_eq!(percentile(&s72, 0.95), Some(69.0));
        let s368: Vec<f64> = (1..=368).map(f64::from).collect();
        assert_eq!(percentile(&s368, 0.99), Some(365.0));
    }

    #[test]
    fn paired_bootstrap_shares_group_indices_and_reports_the_exact_shift() {
        let a: Vec<Vec<f64>> = (0..6).map(|r| seq(r * 10, r * 10 + 4)).collect();
        let b: Vec<Vec<f64>> = a.iter().map(|g| g.iter().map(|x| x + 7.0).collect()).collect();
        assert_eq!(bootstrap_ci(&a, &b, true), (7.0, 7.0));
    }

    #[test]
    fn same_run_labels_must_match_and_be_present() {
        assert!(labels_consistent(&[Some("r1"), Some("r1")]));
        assert!(!labels_consistent(&[Some("r1"), Some("r2")]));
        assert!(!labels_consistent(&[Some("r1"), None]));
        assert!(!labels_consistent(&[Some("")]));
        assert!(!labels_consistent(&[]));
    }

    #[test]
    fn scenario_rejects_unknown_fields_auth_headers_and_remote_hosts() {
        let ok = r#"{"v":1,"name":"t","runs":3,"targets":{"a":"http://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x"}]}"#;
        assert!(parse_scenario(ok).is_ok());
        let method = r#"{"v":1,"name":"t","runs":3,"method":"POST","targets":{"a":"http://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x"}]}"#;
        assert_eq!(parse_scenario(method).unwrap_err().1, EXIT_INVALID_ARGS);
        let conc = r#"{"v":1,"name":"t","runs":3,"concurrency":8,"targets":{"a":"http://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x"}]}"#;
        assert_eq!(parse_scenario(conc).unwrap_err().1, EXIT_INVALID_ARGS);
        let auth = r#"{"v":1,"name":"t","runs":3,"targets":{"a":"http://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x","headers":{"Authorization":"Bearer x"}}]}"#;
        assert_eq!(parse_scenario(auth).unwrap_err().1, EXIT_POLICY_DENY);
        let remote = r#"{"v":1,"name":"t","runs":3,"targets":{"a":"http://10.0.0.5:5000"},"cases":[{"id":"C1","path":"/x"}]}"#;
        assert_eq!(parse_scenario(remote).unwrap_err().1, EXIT_POLICY_DENY);
        let https = r#"{"v":1,"name":"t","runs":3,"targets":{"a":"https://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x"}]}"#;
        assert_eq!(parse_scenario(https).unwrap_err().1, EXIT_POLICY_DENY);
    }

    #[test]
    fn scenario_rejects_unknown_equal_case_and_bad_rate() {
        let bad_eq = r#"{"v":1,"name":"t","runs":3,"targets":{"a":"http://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x"}],"equal":[["C1#/a","C9#/a"]]}"#;
        assert!(parse_scenario(bad_eq).is_err());
        let bad_rate = r#"{"v":1,"name":"t","runs":3,"rate":0,"targets":{"a":"http://127.0.0.1:5000"},"cases":[{"id":"C1","path":"/x"}]}"#;
        assert!(parse_scenario(bad_rate).is_err());
    }

    #[test]
    fn auth_map_parses_without_echoing_values() {
        let auth = parse_auth(Some(r#"{"Authorization":"Bearer abcdef123456","X-Employee-Id":"42"}"#)).unwrap();
        assert_eq!(auth.headers.len(), 2);
        assert!(auth.secrets.contains(&"Bearer abcdef123456".to_string()));
        let err = parse_auth(Some(r#"{"Authorization": 5}"#)).unwrap_err();
        assert!(!err.contains("Bearer"));
        assert!(parse_auth(Some("not json Bearer zzz")).unwrap_err().contains("không được in"));
        assert_eq!(parse_auth(None).unwrap().headers.len(), 0);
    }

    #[test]
    fn scrub_removes_token_from_error_text() {
        let secrets = vec!["tok-secret-value".to_string()];
        let out = scrub("upstream echoed tok-secret-value here", &secrets);
        assert!(!out.contains("tok-secret-value"));
    }

    #[test]
    fn label_must_be_lowercase_slug() {
        assert!(valid_label("labor-report-2"));
        assert!(!valid_label("Labor"));
        assert!(!valid_label("../x"));
        assert!(!valid_label(""));
    }

    /// Máy chủ giả một luồng cho test: trả `status` và `body` với `X-Server-Ms`, rồi đóng kết nối.
    fn serve(status: u16, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind cổng ngẫu nhiên");
        let addr = listener.local_addr().expect("địa chỉ");
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut s) = conn else { continue };
                thread::spawn(move || {
                    let mut acc = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !acc.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => acc.extend_from_slice(&buf[..n]),
                        }
                    }
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Server-Ms: 1.5\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = std::io::Write::write_all(&mut s, resp.as_bytes());
                });
            }
        });
        format!("http://{addr}")
    }

    fn plan_for(base: &str, extra: &str) -> Plan {
        let raw = format!(
            r#"{{"v":1,"name":"t","runs":3,"warmup":1,"targets":{{"a":"{base}"}},"cases":[{{"id":"C1","path":"/x"}}]{extra}}}"#
        );
        parse_scenario(&raw).expect("kịch bản hợp lệ")
    }

    /// Máy chủ giả ghi lại request head của mọi kết nối (theo thứ tự đến), luôn trả 200 JSON.
    fn serve_recording() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let heads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = heads.clone();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind cổng ngẫu nhiên");
        let addr = listener.local_addr().expect("địa chỉ");
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut s) = conn else { continue };
                let log = log.clone();
                thread::spawn(move || {
                    let mut acc = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !acc.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => acc.extend_from_slice(&buf[..n]),
                        }
                    }
                    log.lock().expect("khóa log").push(String::from_utf8_lossy(&acc).to_ascii_lowercase());
                    let body = r#"{"a":1}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Server-Ms: 1.5\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = std::io::Write::write_all(&mut s, resp.as_bytes());
                });
            }
        });
        (format!("http://{addr}"), heads)
    }

    #[test]
    fn check_requests_use_identity_and_measured_requests_keep_auth_encoding() {
        let (base, heads) = serve_recording();
        let auth = Auth {
            headers: vec![("Accept-Encoding".into(), "gzip, deflate".into())],
            ..Auth::default()
        };
        let plan = Plan { runs: 1, warmup: 0, ..plan_for(&base, "") };
        execute(&plan, &auth).expect("chạy được");
        let heads = heads.lock().expect("khóa log");
        assert_eq!(heads.len(), 3, "pre-check, 1 mẫu đo, post-check");
        let enc = |h: &String| {
            h.lines()
                .filter(|l| l.starts_with("accept-encoding:"))
                .map(|l| l.trim().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(enc(&heads[0]), vec!["accept-encoding: identity"]);
        assert_eq!(enc(&heads[1]), vec!["accept-encoding: gzip, deflate"]);
        assert_eq!(enc(&heads[2]), vec!["accept-encoding: identity"]);
    }

    #[test]
    fn closed_loop_collects_every_measured_sample_and_passes_checks() {
        let base = serve(200, r#"{"a":1}"#);
        let run = execute(&plan_for(&base, ""), &Auth::default()).expect("chạy được");
        assert_eq!(run.samples.len(), 3, "warmup không được tính vào mẫu");
        assert!(run.samples.iter().all(|s| s.error.is_none() && s.status == 200));
        assert!(run.samples.iter().all(|s| s.elapsed_ms() >= 0.0));
        assert_eq!(run.checks[0][0].verdict, "ok");
        assert!(run.reasons.is_empty());
    }

    #[test]
    fn server_errors_are_counted_and_mark_the_target_invalid() {
        let base = serve(500, "{}");
        let plan = plan_for(&base, "");
        let run = execute(&plan, &Auth::default()).expect("không dừng ở lỗi 500");
        assert!(run.samples.iter().all(|s| s.error.as_deref() == Some("status 500")));
        assert_eq!(run.checks[0][0].verdict, "precheck_failed");
        let doc = target_doc(&plan, "t", &run, 0, 1, "none");
        assert_eq!(doc["valid"], json!(false));
        assert_eq!(doc["acceptEncoding"]["check"], json!("identity"));
    }

    #[test]
    fn expired_token_stops_the_run_with_auth_expired() {
        let base = serve(401, "{}");
        let err = execute(&plan_for(&base, ""), &Auth::default()).unwrap_err();
        assert_eq!(err, AUTH_EXPIRED);
    }

    #[test]
    fn open_loop_keeps_requests_on_schedule_and_counts_from_intended_send() {
        let base = serve(200, r#"{"a":1}"#);
        let plan = plan_for(&base, "");
        let plan = Plan { rate: Some(200.0), runs: 6, warmup: 0, ..plan };
        let run = execute(&plan, &Auth::default()).expect("chạy được");
        assert_eq!(run.samples.len(), 6);
        for s in &run.samples {
            let sched = s.sched_ms.expect("vòng mở có lịch");
            assert!(s.sent_ms + 1e-6 >= sched, "không được gửi trước lịch");
            assert!(s.elapsed_ms() + 1e-6 >= s.done_ms - s.sent_ms);
        }
    }
}

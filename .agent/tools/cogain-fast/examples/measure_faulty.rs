//! Ví dụ lỗi cố ý để kiểm chứng `run measure` (KHÔNG thuộc production).
//! Include `src/measure.rs` và `src/common.rs` qua `#[path]`, nên lỗi không nằm trong `src/`.
//!
//! Chạy: `FAULT=<none|offset|warmup|formula|co> cargo run --release --example measure_faulty -- --url http://127.0.0.1:PORT --runs 20 --warmup 1 [--rate 100] [--path /sleep/5]`
//! - `none`: đường đúng (`measure::execute` + `measure::summarize`).
//! - `offset`: cộng hằng 7 ms vào mọi mẫu trước khi thống kê.
//! - `warmup`: không bỏ lượt khởi động; gộp warmup vào mẫu đo (dùng cùng `--hang-at 1` để lộ đuôi).
//! - `formula`: phân vị sai `round((n-1)*p)` thay cho nearest-rank.
//! - `co`: coordinated omission, tính độ trễ từ lúc gửi thật (`done - sent`) thay vì từ mốc dự kiến (`done - sched`).
//!   Chỉ có nghĩa với vòng mở (`--rate`). Kết quả in thêm `maxSendDelayMs` (gửi trễ so với lịch lớn nhất).
//! - `header-stop`: dừng đồng hồ khi `call()` trả header, KHÔNG đọc thân. Dùng để thấy thân không nằm trong độ trễ đo được.

#[path = "../src/common.rs"]
#[allow(dead_code)]
mod common;

#[path = "../src/measure.rs"]
#[allow(dead_code)]
mod measure;

use serde_json::json;
use std::time::Instant;

fn formula_wrong(sorted: &[f64], p: f64) -> f64 {
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |k: &str, d: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
            .unwrap_or_else(|| d.to_string())
    };
    let base = get("--url", "");
    let runs: usize = get("--runs", "20").parse().expect("--runs");
    let warmup: usize = get("--warmup", "0").parse().expect("--warmup");
    let rate: Option<f64> = args.iter().position(|a| a == "--rate").and_then(|i| args.get(i + 1)).map(|v| v.parse().expect("--rate"));
    let path = get("--path", "/sleep/0");
    let fault = std::env::var("FAULT").unwrap_or_else(|_| "none".to_string());

    if fault == "header-stop" {
        let agent = measure::make_agent();
        let url = format!("{base}{path}");
        let mut vals = Vec::with_capacity(runs);
        for i in 0..warmup + runs {
            let t = Instant::now();
            let resp = agent.get(&url).call().unwrap_or_else(|e| panic!("{e}"));
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            drop(resp);
            if i >= warmup {
                vals.push(ms);
            }
        }
        let stats = measure::summarize(&mut vals);
        println!("{}", json!({ "fault": fault, "stats": stats }));
        return;
    }

    // Lỗi warmup: chạy thêm `warmup` lượt và giữ chúng trong mẫu, không loại ra.
    let (w, r) = if fault == "warmup" { (0, runs + warmup) } else { (warmup, runs) };
    let scenario = json!({
        "v": 1,
        "name": "faulty",
        "runs": r,
        "warmup": w,
        "rate": rate,
        "targets": { "a": base },
        "cases": [{ "id": "c", "path": path }],
    })
    .to_string();
    let plan = measure::parse_scenario(&scenario).unwrap_or_else(|(m, _)| panic!("{m}"));
    let auth = measure::parse_auth(None).unwrap_or_else(|m| panic!("{m}"));
    let run = measure::execute(&plan, &auth).unwrap_or_else(|m| panic!("{m}"));
    let max_send_delay = run
        .samples
        .iter()
        .filter_map(|s| s.sched_ms.map(|sc| s.sent_ms - sc))
        .fold(0.0_f64, f64::max);
    let mut vals: Vec<f64> = if fault == "co" {
        run.samples.iter().map(|s| s.done_ms - s.sent_ms).collect()
    } else {
        run.samples.iter().map(|s| s.elapsed_ms()).collect()
    };

    let stats = match fault.as_str() {
        "offset" => {
            for v in vals.iter_mut() {
                *v += 7.0;
            }
            measure::summarize(&mut vals)
        }
        "formula" => {
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            json!({
                "n": vals.len(),
                "p50": formula_wrong(&vals, 0.50),
                "p95": formula_wrong(&vals, 0.95),
                "p99": formula_wrong(&vals, 0.99),
            })
        }
        _ => measure::summarize(&mut vals),
    };
    println!("{}", json!({ "fault": fault, "maxSendDelayMs": max_send_delay, "stats": stats }));
}

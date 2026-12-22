//! Đo độ ngủ thực của `thread::sleep` (không client, không mạng) để biết "N ms" thật là bao nhiêu.
//! Chạy: `cargo run --release --example sleep_probe -- <N_ms> <lần>`
//! In p50/p95/p99/max của (thời gian đo được - N) theo mili-giây.

use std::thread;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let n_ms: u64 = args.first().and_then(|v| v.parse().ok()).unwrap_or(5);
    let reps: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(1000);
    let mut over: Vec<f64> = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t0 = Instant::now();
        thread::sleep(Duration::from_millis(n_ms));
        over.push(t0.elapsed().as_secs_f64() * 1000.0 - n_ms as f64);
    }
    over.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pick = |q: f64| over[((q * over.len() as f64).ceil() as usize).clamp(1, over.len()) - 1];
    println!(
        "N={n_ms}ms lần={reps} lệch_ms: p50={:.3} p95={:.3} p99={:.3} max={:.3}",
        pick(0.5),
        pick(0.95),
        pick(0.99),
        over[over.len() - 1]
    );
}

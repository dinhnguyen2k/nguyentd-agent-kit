//! Máy chủ HTTP giả để kiểm chứng `run measure` (chỉ std, chỉ 127.0.0.1).
//!
//! Chạy: `cargo run --release --example measure_target -- [--port 0] [--serial] [--hang-at N --hang-ms M] [--sleep-mode hybrid|thread]`
//! - `/sleep/<ms>`: giữ đúng `ms` mili-giây rồi trả 200.
//! - `/body-delay/<ms>`: trả header 200 NGAY, giữ thân `ms` mili-giây rồi mới ghi thân (kiểm tách header khỏi thân).
//! - Đường khác hoặc số không đọc được: 404 (không còn trả 200 im lặng).
//! - `X-Server-Ms`: thời gian xử lý ĐO THẬT phía máy chủ, tính tới lúc ghi header (sau khi lấy khóa, sau khi chờ xong với `/sleep`).
//!   Đây là thước độc lập với N đã khai báo: lệch `X-Server-Ms - N` là sai số của thước.
//! - `/__stats`: số kết nối đã nhận và số request đã xử lý (kiểm keep-alive).
//! - `--serial`: mọi request xếp hàng qua một khóa toàn cục (mô phỏng máy chủ đơn luồng).
//! - `--hang-at N --hang-ms M`: request thứ N (đếm từ 0, tính cả pre-check) bị trì hoãn thêm M ms.
//! - `--sleep-mode thread` (mặc định `hybrid`): `hybrid` ngủ thô tới còn 2 ms rồi spin tới mốc; `thread` chỉ dùng `thread::sleep`.
//!
//! In `LISTEN 127.0.0.1:PORT` khi sẵn sàng. Không có dependency ngoài.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Thân trả về của `/sleep` và `/body-delay`: đúng 11 byte.
const OK_BODY: &str = "{\"ok\":true}";

struct Shared {
    serial: Mutex<()>,
    serial_on: bool,
    hybrid: bool,
    hang_at: Option<u64>,
    hang_ms: u64,
    accepts: AtomicU64,
    requests: AtomicU64,
}

#[derive(Debug, PartialEq)]
enum Route {
    Stats,
    Sleep(u64),
    BodyDelay(u64),
    NotFound,
}

/// Phân loại đường dẫn. Số không đọc được (ví dụ `/sleep/abc`) là `NotFound`.
fn route(path: &str) -> Route {
    if path == "/__stats" {
        return Route::Stats;
    }
    if let Some(v) = path.strip_prefix("/sleep/") {
        return v.parse::<u64>().map_or(Route::NotFound, Route::Sleep);
    }
    if let Some(v) = path.strip_prefix("/body-delay/") {
        return v.parse::<u64>().map_or(Route::NotFound, Route::BodyDelay);
    }
    Route::NotFound
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let port: u16 = opt("--port").and_then(|v| v.parse().ok()).unwrap_or(0);
    let shared = Arc::new(Shared {
        serial: Mutex::new(()),
        serial_on: args.iter().any(|a| a == "--serial"),
        hybrid: opt("--sleep-mode").as_deref() != Some("thread"),
        hang_at: opt("--hang-at").and_then(|v| v.parse().ok()),
        hang_ms: opt("--hang-ms").and_then(|v| v.parse().ok()).unwrap_or(0),
        accepts: AtomicU64::new(0),
        requests: AtomicU64::new(0),
    });
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("không bind được 127.0.0.1");
    println!("LISTEN {}", listener.local_addr().expect("local_addr"));
    for stream in listener.incoming().flatten() {
        shared.accepts.fetch_add(1, Ordering::SeqCst);
        let s = Arc::clone(&shared);
        thread::spawn(move || handle(stream, &s));
    }
}

fn handle(stream: TcpStream, s: &Shared) {
    let _ = stream.set_nodelay(true);
    let Ok(read_half) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read_half);
    let mut writer = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        // Bỏ header cho tới dòng trống.
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                break;
            }
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
        let _guard = if s.serial_on { Some(s.serial.lock().unwrap_or_else(|e| e.into_inner())) } else { None };
        let t0 = Instant::now();
        let idx = s.requests.fetch_add(1, Ordering::SeqCst);
        let extra = if s.hang_at == Some(idx) { s.hang_ms } else { 0 };
        // Thân được ghi sau mốc `body_after` (chỉ `/body-delay`); header luôn ghi trước.
        let (status, body, body_after) = match route(&path) {
            Route::Stats => (
                "200 OK",
                format!(
                    "{{\"accepts\":{},\"requests\":{}}}",
                    s.accepts.load(Ordering::SeqCst),
                    s.requests.load(Ordering::SeqCst)
                ),
                None,
            ),
            Route::Sleep(ms) => {
                wait_until(s.hybrid, t0 + Duration::from_millis(ms + extra));
                ("200 OK", OK_BODY.to_string(), None)
            }
            Route::BodyDelay(ms) => ("200 OK", OK_BODY.to_string(), Some(t0 + Duration::from_millis(ms + extra))),
            Route::NotFound => ("404 Not Found", "{\"error\":\"not found\"}".to_string(), None),
        };
        let server_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Server-Ms: {server_ms:.3}\r\nConnection: keep-alive\r\n\r\n",
            body.len()
        );
        if writer.write_all(head.as_bytes()).is_err() {
            return;
        }
        if let Some(deadline) = body_after {
            wait_until(s.hybrid, deadline);
        }
        if writer.write_all(body.as_bytes()).is_err() {
            return;
        }
    }
}

/// Chờ tới `deadline` theo chế độ đã chọn (`hybrid` hoặc `thread`).
fn wait_until(hybrid: bool, deadline: Instant) {
    if hybrid {
        wait_hybrid(deadline);
    } else {
        let now = Instant::now();
        if deadline > now {
            thread::sleep(deadline - now);
        }
    }
}

/// Ngủ thô tới còn 2 ms rồi spin tới mốc: giảm đuôi do `thread::sleep` trên WSL2 vượt quá yêu cầu.
fn wait_hybrid(deadline: Instant) {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let rem = deadline - now;
        if rem > Duration::from_millis(2) {
            thread::sleep(rem - Duration::from_millis(2));
        } else {
            std::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_target_routes_sleep_body_delay_and_stats() {
        assert_eq!(route("/sleep/20"), Route::Sleep(20));
        assert_eq!(route("/body-delay/20"), Route::BodyDelay(20));
        assert_eq!(route("/__stats"), Route::Stats);
    }

    #[test]
    fn measure_target_unknown_paths_and_bad_numbers_are_404() {
        assert_eq!(route("/nope"), Route::NotFound);
        assert_eq!(route("/"), Route::NotFound);
        assert_eq!(route("/sleep/abc"), Route::NotFound);
        assert_eq!(route("/body-delay/x"), Route::NotFound);
        assert_eq!(route("/sleep/"), Route::NotFound);
    }
}

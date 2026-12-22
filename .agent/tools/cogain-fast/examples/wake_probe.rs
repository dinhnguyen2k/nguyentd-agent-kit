//! Phép thử chẩn đoán phần cộng thêm khi N > 0 (đặc tả: `.planning/design/rust-bench-tooling.md` mục 6.4). KHÔNG thuộc production.
//! Chỉ std, một kết nối TCP keep-alive tới máy chủ giả (`measure_target`).
//!
//! Chạy: `cargo run --release --example wake_probe -- --addr 127.0.0.1:PORT [--cycles 30]`
//! - `block`: đọc phản hồi bằng `read` chặn (luồng ngủ khi chờ).
//! - `spin`: `set_nonblocking(true)` và lặp `read` tới khi có dữ liệu (luồng không ngủ).
//! - Mỗi khối: 5 warmup và 20 mẫu cho `/sleep/0` và `/sleep/100`. Một chu kỳ là 4 khối:
//!   chu kỳ chẵn `B S S B`, chu kỳ lẻ `S B B S`.
//! - `e = client_ms - X-Server-Ms`. `L_mode(chu kỳ) = median(e100) - median(e0)` gộp hai khối cùng chế độ.
//! - `phần giải thích = (L_block - L_spin) / L_block`, CI 95% bootstrap 2.000 lần theo CHU KỲ.
//! - Phân loại theo bảng 6.4: `tren_0.5`, `duoi_0.5`, `chua_0.5`, `khong_xac_dinh`. Công cụ KHÔNG kết luận nguyên nhân.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::Instant;

const WARMUP: usize = 5;
const SAMPLES: usize = 20;
const BOOT_ITERS: usize = 2000;
const SEED: u64 = 0x5EED_C0DE_2026;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Block = 0,
    Spin = 1,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let addr = opt("--addr").expect("cần --addr 127.0.0.1:PORT");
    let cycles: usize = opt("--cycles").map_or(30, |v| v.parse().expect("--cycles phải là số nguyên"));

    let mut conn = TcpStream::connect(&addr).expect("không kết nối được máy chủ");
    conn.set_nodelay(true).expect("set_nodelay");

    let mut lb = Vec::with_capacity(cycles);
    let mut ls = Vec::with_capacity(cycles);
    for c in 0..cycles {
        let order = if c % 2 == 0 {
            [Mode::Block, Mode::Spin, Mode::Spin, Mode::Block]
        } else {
            [Mode::Spin, Mode::Block, Mode::Block, Mode::Spin]
        };
        // pool[chế độ][0 = N0, 1 = N100] gom mẫu e của mọi khối cùng chế độ trong chu kỳ.
        let mut pool: [[Vec<f64>; 2]; 2] = Default::default();
        for mode in order {
            for (ni, ms) in [0u64, 100].into_iter().enumerate() {
                pool[mode as usize][ni].extend(run_block(&mut conn, mode, ms));
            }
        }
        lb.push(cycle_l(&mut pool[Mode::Block as usize]));
        ls.push(cycle_l(&mut pool[Mode::Spin as usize]));
    }

    let (point, lo, hi) = explained_fraction(&lb, &ls);
    println!(
        "{{\"cycles\":{cycles},\"blockL_ms\":{},\"spinL_ms\":{},\"explained\":{},\"ci95\":[{},{}],\"klass\":\"{}\",\"blockL_perCycle\":{},\"spinL_perCycle\":{}}}",
        num(mean(&lb)),
        num(mean(&ls)),
        num(point),
        num(lo),
        num(hi),
        classify(lo, hi),
        list(&lb),
        list(&ls),
    );
}

/// Một khối: 5 warmup rồi 20 mẫu trên `/sleep/<ms>`. Trả về e = client - X-Server-Ms cho các mẫu đo.
fn run_block(conn: &mut TcpStream, mode: Mode, ms: u64) -> Vec<f64> {
    let req = format!("GET /sleep/{ms} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let spin = mode == Mode::Spin;
    let mut out = Vec::with_capacity(SAMPLES);
    for i in 0..WARMUP + SAMPLES {
        let t0 = Instant::now();
        conn.write_all(req.as_bytes()).expect("ghi request");
        let server_ms = read_response(conn, spin);
        let client_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if i >= WARMUP {
            out.push(client_ms - server_ms);
        }
    }
    out
}

/// Đọc đủ một phản hồi 200 và trả về `X-Server-Ms`. `spin = true` đọc ở chế độ không chặn.
fn read_response(conn: &mut TcpStream, spin: bool) -> f64 {
    conn.set_nonblocking(spin).expect("set_nonblocking");
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    loop {
        match conn.read(&mut chunk) {
            Ok(0) => panic!("máy chủ đóng kết nối giữa chừng"),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::hint::spin_loop();
                continue;
            }
            Err(e) => panic!("đọc lỗi: {e}"),
        }
        if message_len(&buf).is_some() {
            break;
        }
    }
    conn.set_nonblocking(false).expect("set_nonblocking(false)");
    let end = head_end(&buf).expect("đã đủ thân nên phải có header");
    let head = String::from_utf8_lossy(&buf[..end]);
    assert!(head.starts_with("HTTP/1.1 200"), "phản hồi không phải 200: {}", head.lines().next().unwrap_or(""));
    header_value(&head, "x-server-ms")
        .and_then(|v| v.parse::<f64>().ok())
        .expect("thiếu X-Server-Ms")
}

/// Vị trí ngay sau `\r\n\r\n` (độ dài phần header).
fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// Tổng độ dài phản hồi (header + thân theo Content-Length) nếu đã đủ dữ liệu.
fn message_len(buf: &[u8]) -> Option<usize> {
    let end = head_end(buf)?;
    let head = String::from_utf8_lossy(&buf[..end]);
    let cl: usize = header_value(&head, "content-length")?.parse().ok()?;
    (buf.len() >= end + cl).then_some(end + cl)
}

/// Giá trị header theo tên, không phân biệt hoa thường.
fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// L của một chu kỳ cho một chế độ: median(e100) - median(e0). `pair[0]` là N0, `pair[1]` là N100.
fn cycle_l(pair: &mut [Vec<f64>; 2]) -> f64 {
    median(&mut pair[1]) - median(&mut pair[0])
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

/// Phần giải thích `(L_block - L_spin) / L_block` với CI 95% bootstrap theo chu kỳ.
/// Trả về (điểm ước lượng, cận dưới, cận trên).
fn explained_fraction(lb: &[f64], ls: &[f64]) -> (f64, f64, f64) {
    let point = (mean(lb) - mean(ls)) / mean(lb);
    let mut rng = Rng(SEED);
    let n = lb.len();
    let mut boot: Vec<f64> = Vec::with_capacity(BOOT_ITERS);
    for _ in 0..BOOT_ITERS {
        let (mut sb, mut ss) = (0.0, 0.0);
        for _ in 0..n {
            let i = rng.below(n);
            sb += lb[i];
            ss += ls[i];
        }
        let mb = sb / n as f64;
        let f = (mb - ss / n as f64) / mb;
        if f.is_finite() {
            boot.push(f);
        }
    }
    if boot.is_empty() {
        return (point, f64::NAN, f64::NAN);
    }
    boot.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let m = boot.len();
    // Nearest-rank: 2,5% và 97,5%.
    let lo = boot[((0.025 * m as f64).ceil() as usize).max(1) - 1];
    let hi = boot[((0.975 * m as f64).ceil() as usize).min(m) - 1];
    (point, lo, hi)
}

/// Phân loại theo bảng 6.4. Chỉ mô tả vị trí CI so với 0,5; không kết luận nguyên nhân.
fn classify(lo: f64, hi: f64) -> &'static str {
    if !lo.is_finite() || !hi.is_finite() {
        "khong_xac_dinh"
    } else if lo > 0.5 {
        "tren_0.5"
    } else if hi < 0.5 {
        "duoi_0.5"
    } else {
        "chua_0.5"
    }
}

fn num(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.4}")
    } else {
        "null".to_string()
    }
}

fn list(v: &[f64]) -> String {
    let items: Vec<String> = v.iter().map(|x| num(*x)).collect();
    format!("[{}]", items.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_probe_message_len_waits_for_the_full_body() {
        let head = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nX-Server-Ms: 1.5\r\n\r\n";
        let mut buf = head.as_bytes().to_vec();
        buf.extend_from_slice(b"{\"ok\":tr");
        assert_eq!(message_len(&buf), None, "thân chưa đủ 11 byte thì chưa được coi là xong");
        buf.extend_from_slice(b"ue}");
        assert_eq!(message_len(&buf), Some(head.len() + 11));
    }

    #[test]
    fn wake_probe_header_lookup_ignores_case() {
        let head = "HTTP/1.1 200 OK\r\nx-server-ms: 2.25\r\n";
        assert_eq!(header_value(head, "X-Server-Ms"), Some("2.25"));
    }

    #[test]
    fn wake_probe_classify_splits_at_half_using_the_whole_interval() {
        assert_eq!(classify(0.6, 0.9), "tren_0.5");
        assert_eq!(classify(0.1, 0.4), "duoi_0.5");
        assert_eq!(classify(0.4, 0.6), "chua_0.5");
        assert_eq!(classify(f64::NAN, f64::NAN), "khong_xac_dinh");
    }

    #[test]
    fn wake_probe_explained_fraction_recovers_a_known_split() {
        // L_block = 2,0 ms, L_spin = 1,0 ms: phần giải thích đúng 0,5 không có nhiễu, nên CI phải bằng 0,5.
        let lb = vec![2.0; 30];
        let ls = vec![1.0; 30];
        let (point, lo, hi) = explained_fraction(&lb, &ls);
        assert!((point - 0.5).abs() < 1e-12);
        assert!((lo - 0.5).abs() < 1e-12 && (hi - 0.5).abs() < 1e-12);
        assert_eq!(classify(lo, hi), "chua_0.5");
    }
}

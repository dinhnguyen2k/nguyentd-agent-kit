//! ui-ux-flow: probe primitive @shared/ui qua CDP. Chạy từ gốc repo. Các lệnh kiểm tương phản, invariant, feedback nằm trong `cogain-fast ui-ux`.
mod color;
mod probe;

const USAGE: &str = "ui-ux-flow <lệnh>
  probe [--compare <ref.json>] [--out <json>] [--origin http://localhost:3003] [--chrome <path>]
                                     đo primitive @shared/ui thật qua CDP (cần Vite bizdoc)";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let code = match args.first().map(String::as_str) {
        Some("probe") => probe::run(rest),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2)
        }
    };
    match code {
        Ok(c) => std::process::exit(c),
        Err(e) => {
            eprintln!("lỗi: {e}");
            std::process::exit(2)
        }
    }
}

mod archetype;
mod codemod;
mod common;
mod hooks;
mod inventory;
mod parity;
mod query_key_graph;
mod scan_linq;
mod servers;
mod ui_audit;

use common::{EXIT_INVALID_ARGS, EXIT_OK};
use std::env;
use std::process;

fn print_help() {
    println!(
        "cogain-fast - Bộ CLI tăng tốc bằng Rust (oxc AST + rayon + ignore) cho hệ thống agent Cogain

Cách dùng:
  cogain-fast <subcommand> [options]

Subcommands:
  query-key-graph   Quét song song producer/consumer TanStack Query bằng oxc_parser
  codemod           AST Codemod (list | preview | apply) cho 5 transform chuẩn Cogain
  check-parity      Kiểm tra parity BE enum <-> FE enum hoặc tương thích .proto
  inspect-hooks     Quét hook virtual của BaseService và nơi đang override
  inventory         Quét codebase (8 mode: hotspots | mechanisms | git-author | callers | agent-system | frontend-ux-drift | candidates | health)
  detect-servers    Dò song song các dev server frontend (3001..3007)
  scan-linq         Quét tối ưu LINQ/Collection C# trong backend/src
  audit-archetype   Kiểm tra archetype & 5 bất biến Cogain trên .ts/.tsx/.cs
  ui-audit          Quét tĩnh AST UI-UX trên .tsx/.jsx bằng oxc_parser

Tùy chọn chung:
  -h, --help        Hiển thị trợ giúp và thoát 0
  --version         In phiên bản cogain-fast"
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_help();
        process::exit(EXIT_OK);
    }
    if args[0] == "--version" {
        println!("cogain-fast 0.1.0");
        process::exit(EXIT_OK);
    }
    let code = match args[0].as_str() {
        "query-key-graph" => query_key_graph::run(&args[1..]),
        "codemod" => codemod::run(&args[1..]),
        "check-parity" => parity::run(&args[1..]),
        "inspect-hooks" => hooks::run(&args[1..]),
        "inventory" => inventory::run(&args[1..]),
        "detect-servers" => servers::run(&args[1..]),
        "scan-linq" => scan_linq::run(&args[1..]),
        "audit-archetype" => archetype::run(&args[1..]),
        "ui-audit" => ui_audit::run(&args[1..]),
        other => {
            eprintln!("✖ Subcommand không hợp lệ '{other}'. Dùng --help để xem danh sách.");
            EXIT_INVALID_ARGS
        }
    };
    process::exit(code);
}

mod api_probe;
mod archetype;
mod codemod;
mod common;
mod csharp_docs;
mod dispatch_check;
mod error_log;
mod freshness;
mod gitlab;
mod hooks;
mod inventory;
mod ops;
mod parity;
mod pg_readonly;
mod prune_state;
mod query_key_graph;
mod scan_linq;
mod servers;
mod sys_tools;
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
  query-key-graph     Quét song song producer/consumer TanStack Query bằng oxc_parser
  codemod             AST Codemod (list | preview | apply | verify-fixtures) cho 5 transform chuẩn Cogain
  check-parity        Kiểm tra parity BE enum <-> FE enum hoặc tương thích .proto
  inspect-hooks       Quét hook virtual của BaseService và nơi đang override
  inventory           Quét codebase (8 mode: hotspots | mechanisms | git-author | callers | agent-system | frontend-ux-drift | candidates | health)
  detect-servers      Dò song song các dev server frontend (3001..3007)
  scan-linq           Quét tối ưu LINQ/Collection C# trong backend/src
  audit-archetype     Kiểm tra archetype & 5 bất biến Cogain trên .ts/.tsx/.cs
  ui-audit            Quét tĩnh AST UI-UX trên .tsx/.jsx bằng oxc_parser
  ui                  Đầy đủ CLI cogain-ui (palette | primitives | budget | audit | blueprint)
  append-error        Tra cứu & ghi nhật ký .planning/errors/ERRORS.md (search | append)
  runtime-freshness   Kiểm độ mới DLL/Vite & thống kê benchmark (check | bench-stats)
  summarize-friction  Tổng hợp agent-friction.jsonl, boundary-guard.log & allowlist
  report-context      Đo ngân sách ngữ cảnh từ context-budget.json
  pg-readonly         Truy vấn PostgreSQL chỉ đọc qua psql (tables|columns|indexes|constraints|sample|explain|query)
  check-dispatch      Kiểm pre-flight & chống chồng lấn allowed_paths trước khi dispatch specialist
  api-probe           Gửi HTTP GET chỉ đọc tới dev API loopback kèm redact secret
  prune-state         Thu gọn state/log/planning cũ quá N ngày (mặc định 10 ngày)
  csharp-docs-sync    Đồng bộ song song RSS Microsoft .NET/C#/EF Core vào scratch proposals
  sys-watcher         Đo /proc CPU/RAM/top process xuất ~/.sys_stats.json
  treehouse           Nối symlink policy dùng chung vào linked worktrees ~/.treehouse
  gitlab-mr           Quản lý GitLab MR + cổng biên dịch cục bộ (inspect|draft-description|check-auth|submit|merge|watch-pipeline)
  gitlab-tag          Gắn release tag theo đợt tối đa 4 tag từ checklist MR đã merge

Tùy chọn chung:
  -h, --help          Hiển thị trợ giúp và thoát 0
  --version           In phiên bản cogain-fast"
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
        "ui" => ui_audit::run_ui(&args[1..]),
        "append-error" => error_log::run(&args[1..]),
        "runtime-freshness" => freshness::run(&args[1..]),
        "summarize-friction" => ops::run_summarize_friction(&args[1..]),
        "report-context" => ops::run_report_context(&args[1..]),
        "pg-readonly" => pg_readonly::run(&args[1..]),
        "check-dispatch" => dispatch_check::run(&args[1..]),
        "api-probe" => api_probe::run(&args[1..]),
        "prune-state" => prune_state::run(&args[1..]),
        "csharp-docs-sync" => csharp_docs::run(&args[1..]),
        "sys-watcher" => sys_tools::run_sys_watcher(&args[1..]),
        "treehouse" => sys_tools::run_treehouse(&args[1..]),
        "gitlab-mr" => gitlab::run_mr(&args[1..]),
        "gitlab-tag" => gitlab::run_tag(&args[1..]),
        other => {
            eprintln!("✖ Subcommand không hợp lệ '{other}'. Dùng --help để xem danh sách.");
            EXIT_INVALID_ARGS
        }
    };
    process::exit(code);
}

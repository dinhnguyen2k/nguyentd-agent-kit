mod api_probe;
mod arch_graph;
mod archetype;
mod bench;
mod codemod;
mod common;
mod contracts;
mod csharp_docs;
mod dispatch_check;
mod docs_sync;
mod error_log;
mod formal_specs;
mod freshness;
mod gitlab;
mod guard;
mod hook_runner;
mod hooks;
mod i18n_locale;
mod i18n_source;
mod inventory;
mod lifecycle;
mod local_commit;
mod lsp_daemon;
mod ops;
mod ocelot_keys;
mod panel;
mod parity;
mod pg_readonly;
mod prune_state;
mod query_key_graph;
mod scan_linq;
mod servers;
mod shell_accel;
mod staged_backend;
mod staged_frontend;
mod sync_kit;
mod sys_tools;
mod ui_audit;
mod ui_evidence;
mod ui_mcp;
mod validate_system;
mod why;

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
  arch-graph          Phân tích đồ thị phụ thuộc FE/BE, sở hữu Shared, vòng lặp & xếp hạng dọn nợ
  docs-sync           Tự sinh sơ đồ Mermaid chuẩn hoá (ER cụm, gRPC/Kafka, Runtime, TLA+), kiểm cú pháp & drift
  codemod             AST Codemod (list | preview | apply | verify-fixtures) cho 5 transform chuẩn Cogain
  check-parity        Kiểm tra parity BE enum <-> FE enum hoặc tương thích .proto
  inspect-hooks       Quét hook virtual của BaseService và nơi đang override
  inventory           Quét codebase (8 mode: hotspots | mechanisms | git-author | callers | agent-system | frontend-ux-drift | candidates | health)
  why                 Truy xuất lịch sử \"vì sao\" của đoạn mã (git log, ERRORS.md, ADR, exemplar, tùy chọn --remote MR)
  spec                Kiểm chứng mô hình TLA+ / TLC và xuất biểu đồ trạng thái Mermaid (status | init | check | graph | install-tlc)
  panel               Phản biện đa mô hình sạch qua omp -p (cách ly state, tắt fallback)
  detect-servers      Dò song song các dev server frontend (3001..3007)
  scan-linq           Quét tối ưu LINQ/Collection C# trong backend/src
  audit-archetype     Kiểm tra archetype & 5 bất biến Cogain trên .ts/.tsx/.cs
  ui-audit            Quét tĩnh AST UI-UX trên .tsx/.jsx bằng oxc_parser
  check-i18n          Kiểm tra i18n bằng Rust (--staged | --file ... | --worktree)
  local-pre-commit    Kiểm tra Git index bằng Rust trước khi commit cục bộ
  check-conventions   Quy ước backend + frontend trên diff (--staged | --base <ref>), bản Rust của 2 script .mjs
  ui                  Đầy đủ CLI cogain-ui (palette | primitives | budget | audit | blueprint)
  append-error        Tra cứu & ghi nhật ký .planning/errors/ERRORS.md (search | append)
  feedback            Vòng phản hồi có cấu trúc .planning/errors/FEEDBACK.jsonl (add | triage | list | stats)
  friction            Ghi ma sát có cấu trúc v2 vào .agent/reports/agent-friction.jsonl (add)
  rule-propose        Đo mức độ phổ biến + abstraction L1 & sinh template screen cho R10 mới
  runtime-freshness   Kiểm độ mới DLL/Vite & thống kê benchmark (check | bench-stats)
  summarize-friction  Tổng hợp agent-friction.jsonl, boundary-guard.log & allowlist
  report-context      Đo ngân sách ngữ cảnh từ context-budget.json
  pg-readonly         Truy vấn PostgreSQL chỉ đọc qua psql (tables|columns|indexes|constraints|sample|explain|query)
  ocelot-keys         Khai báo route Ocelot qua CacheKeys của <Svc>.API (list|add [--merge]) mà không lộ appsettings
  pg-dev-exec         Thực thi file SQL bulk an toàn trên DB *_dev qua psql (ON_ERROR_STOP, 1 transaction)
  check-dispatch      Kiểm pre-flight & chống chồng lấn allowed_paths trước khi dispatch specialist
  api-probe           Gửi HTTP GET chỉ đọc tới dev API loopback kèm redact secret
  prune-state         Thu gọn state/log/planning cũ quá N ngày (mặc định 10 ngày)
  csharp-docs-sync    Đồng bộ song song RSS Microsoft .NET/C#/EF Core vào scratch proposals
  sys-watcher         Đo /proc CPU/RAM/top process xuất ~/.sys_stats.json
  treehouse           Nối symlink policy dùng chung vào linked worktrees ~/.treehouse
  gitlab-mr           Quản lý GitLab MR + cổng biên dịch cục bộ (inspect|draft-description|check-auth|submit|merge|watch-pipeline)
  gitlab-tag          Gắn release tag theo đợt tối đa 4 tag từ checklist MR đã merge
  guard               Kiểm tra ranh giới R1-R10 cho Write/Bash/ApplyPatch
  task-contract       Đọc & suy xuất manifest v2, identity & freeze
  dispatch-contract   Kiểm tra assignment khớp task-contract trước khi dispatch
  ci-evidence         Engine bằng chứng bất biến cho ci-parity.sh
  validate-ui-evidence Xác thực JSON evidence & PNG từ UI Playwright gate
  ui-mcp              MCP server stdio JSON-RPC 2.0 cho UI/UX tools
  lifecycle           Kiểm tra staged diff, LSP circuit & session state
  hook                Đầu vào hook hợp nhất cho AGY / Claude / Codex / OMP
  lsp-daemon          Khởi động hoặc truy vấn Shared Warm LSP Daemon (127.0.0.1:48991)
  lsp-cli             CLI cogain-lsp (status|check|restart|stop|definition|references|hover|symbols)
  lsp-mcp             MCP server stdio cho 12 công cụ LSP qua Warm LSP Daemon
  validate-system     Kiểm định toàn bộ skills, agents, workflows, fixtures, CLI gates
  bench-static        Benchmark Tầng 1 (guard matrix, live worktree/role, latency, context budget)
  session-bench       Benchmark Tầng 2 (telemetry hồi cứu transcript AGY/OMP và 8 KPI vận hành)
  sync-kit            Đồng bộ bộ .agent/ sang ~/nguyentd-agent-kit an toàn & kiểm leak
  sh-accel            Tăng tốc thuần Rust cho script cục bộ (quota|restore-stamp|slnf|lpt-sort|fe-fingerprints|health-watch|proc-tick|proc-report)

Tùy chọn chung:
  -h, --help          Hiển thị trợ giúp và thoát 0
  --version           In phiên bản cogain-fast"
    );
}

fn main() {
    let mut raw_args = env::args();
    let argv0 = raw_args.next().unwrap_or_default();
    let args: Vec<String> = raw_args.collect();
    let bin_name = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let bin_name = bin_name.strip_suffix(".exe").unwrap_or(bin_name);
    match bin_name {
        "cogain-ui" => process::exit(ui_audit::run_ui(&args)),
        "cogain-lsp" => process::exit(lsp_daemon::run_cli(&args)),
        "cogain-mcp-bridge" => process::exit(lsp_daemon::run_mcp(&args)),
        "cogain-ui-mcp" => process::exit(ui_mcp::run(&args)),
        "cogain-hook" => {
            let mut hook_args = args;
            if hook_args.is_empty() {
                hook_args.push("agy-pre".to_string());
            } else {
                let mapped = match hook_args[0].as_str() {
                    "pre" => Some("agy-pre"),
                    "lifecycle" => Some("agy-lifecycle"),
                    _ => None,
                };
                if let Some(m) = mapped {
                    hook_args[0] = m.to_string();
                }
            }
            process::exit(hook_runner::run(&hook_args));
        }
        _ => {}
    }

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
        "arch-graph" => arch_graph::run(&args[1..]),
        "docs-sync" => docs_sync::run(&args[1..]),
        "codemod" => codemod::run(&args[1..]),
        "check-parity" => parity::run(&args[1..]),
        "inspect-hooks" => hooks::run(&args[1..]),
        "inventory" => inventory::run(&args[1..]),
        "why" => why::run(&args[1..]),
        "spec" => formal_specs::run(&args[1..]),
        "panel" => panel::run(&args[1..]),
        "detect-servers" => servers::run(&args[1..]),
        "scan-linq" => scan_linq::run(&args[1..]),
        "audit-archetype" => archetype::run(&args[1..]),
        "ui-audit" => ui_audit::run(&args[1..]),
        "check-i18n" => local_commit::run_i18n(&args[1..]),
        "local-pre-commit" => local_commit::run_hook(&args[1..]),
        "check-conventions" => local_commit::run_conventions(&args[1..]),
        "ui" => ui_audit::run_ui(&args[1..]),
        "append-error" => error_log::run(&args[1..]),
        "feedback" => error_log::run_feedback(&args[1..]),
        "friction" => ops::run_friction(&args[1..]),
        "rule-propose" => inventory::run_rule_propose(&args[1..]),
        "runtime-freshness" => freshness::run(&args[1..]),
        "summarize-friction" => ops::run_summarize_friction(&args[1..]),
        "report-context" => ops::run_report_context(&args[1..]),
        "pg-readonly" => pg_readonly::run(&args[1..]),
        "ocelot-keys" => ocelot_keys::run(&args[1..]),
        "pg-dev-exec" => pg_readonly::run_dev_exec(&args[1..]),
        "check-dispatch" => dispatch_check::run(&args[1..]),
        "api-probe" => api_probe::run(&args[1..]),
        "prune-state" => prune_state::run(&args[1..]),
        "csharp-docs-sync" => csharp_docs::run(&args[1..]),
        "sys-watcher" => sys_tools::run_sys_watcher(&args[1..]),
        "treehouse" => sys_tools::run_treehouse(&args[1..]),
        "gitlab-mr" => gitlab::run_mr(&args[1..]),
        "gitlab-tag" => gitlab::run_tag(&args[1..]),
        "guard" => guard::run(&args[1..]),
        "task-contract" => contracts::run_task_contract_cli(&args[1..]),
        "dispatch-contract" => contracts::run_dispatch_contract_cli(&args[1..]),
        "ci-evidence" => contracts::run_ci_evidence(&args[1..]),
        "validate-ui-evidence" => ui_evidence::run(&args[1..]),
        "ui-mcp" => ui_mcp::run(&args[1..]),
        "lifecycle" => lifecycle::run(&args[1..]),
        "hook" => hook_runner::run(&args[1..]),
        "lsp-daemon" => lsp_daemon::run_daemon(&args[1..]),
        "lsp-cli" => lsp_daemon::run_cli(&args[1..]),
        "lsp-mcp" => lsp_daemon::run_mcp(&args[1..]),
        "validate-system" => validate_system::run(&args[1..]),
        "bench-static" => bench::run_bench_static(&args[1..]),
        "session-bench" => bench::run_session_bench(&args[1..]),
        "sync-kit" => sync_kit::run(&args[1..]),
        "sh-accel" => shell_accel::run(&args[1..]),
        other => {
            eprintln!("✖ Subcommand không hợp lệ '{other}'. Dùng --help để xem danh sách.");
            EXIT_INVALID_ARGS
        }
    };
    process::exit(code);
}

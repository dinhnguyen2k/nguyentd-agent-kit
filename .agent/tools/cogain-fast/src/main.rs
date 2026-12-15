mod arch_graph;
mod bench;
mod codemod;
mod common;
mod compile_engine;
mod contracts;
mod dispatch_check;
mod error_log;
mod gitlab;
mod guard;
mod hook_runner;
mod i18n_locale;
mod i18n_source;
mod inventory;
mod lean_ops;
mod lifecycle;
mod local_commit;
mod lsp_daemon;
mod ocelot_keys;
mod ops;
mod panel;
mod parity;
mod pg_readonly;
mod query_key_graph;
mod service_paths;
mod service_versions;
mod shell_accel;
mod sync_kit;
mod sys_tools;
mod transforms;
mod ui_audit;
mod ui_evidence;
mod validate_system;
mod verification_evidence;

use common::{EXIT_INVALID_ARGS, EXIT_OK};
use std::env;
use std::process;

fn print_help() {
    println!(
        "cogain-fast - Bộ CLI chuyển hóa tất định bằng Rust (oxc AST + rayon + ignore) cho hệ thống agent Cogain

Cách dùng:
  cogain-fast <subcommand> [options]

  5 script chuyển hóa đột phá (0-turn LLM loops):
  slice               Chụp cắt lớp X-Ray tất định (<120ms: 4 Disjoint Shards + Duplicates + Callers + Ratchets + QueryKeys + Ocelot) (alias: xray)
  xform               Biến đổi AST & nâng cấp hợp đồng tất định (preview / --apply)
  contract-gen        Biên dịch C# DTO/Request -> TypeScript interface + Zod 4 z.guid() + RHF hydrator
  verify              Cổng kiểm chứng đơn nhất (ast-ratchets + i18n + Warm LSP + ui-audit + fast-check)
  ship                Đường ống bàn giao nguyên tử (verify -> commit -> push -> MR -> sync-worktree -> tag)

Subcommands:
  query-key-graph     Quét song song producer/consumer TanStack Query bằng oxc_parser
  hook-debt           Quét song song nợ hook app-local bọc trùng @shared/services (~20ms Rust oxc_parser, thay node -e)
  arch-graph          Phân tích đồ thị phụ thuộc FE/BE, sở hữu Shared, vòng lặp & xếp hạng dọn nợ
  docs-sync           Đồng bộ tài liệu kiến trúc (--check|--post-merge)
  codemod             AST Codemod (list | preview | apply | verify-fixtures) cho 5 transform chuẩn Cogain
  check-parity        Kiểm tra parity BE enum <-> FE enum hoặc tương thích .proto
  inspect-hooks       Quét hook virtual của BaseService
  inventory           Quét codebase (8 mode: hotspots | mechanisms | git-author | callers | agent-system | frontend-ux-drift | candidates | health)
  why                 Truy xuất lịch sử \"vì sao\" của đoạn mã (git log, ERRORS.md)
  spec                Kiểm chứng mô hình TLA+ (status | check)
  panel               Phản biện đa mô hình sạch qua omp -p (kèm --files <f1,f2>, softRequestBudget=6, timeout=120s)
  detect-servers      Dò song song các dev server frontend & gateway
  scan-linq           Quét bất biến C# qua ast-ratchets
  audit-archetype     Kiểm tra archetype & bất biến Cogain qua ast-ratchets
  ui-audit            Quét tĩnh AST UI-UX trên .tsx/.jsx bằng oxc_parser
  check-i18n          Kiểm tra i18n bằng Rust (--staged | --file ... | --worktree)
  local-pre-commit    Kiểm tra Git index bằng Rust trước khi commit cục bộ
  ui                  Đầy đủ CLI cogain-ui (palette | primitives | budget | audit | blueprint)
  append-error        Tra cứu & ghi nhật ký .planning/errors/ERRORS.md (search | append)
  feedback            Vòng phản hồi có cấu trúc .planning/errors/FEEDBACK.jsonl (add | triage | list | stats)
  friction            Ghi ma sát có cấu trúc v2 vào .agent/reports/agent-friction.jsonl (add)
  rule-propose        Đo mức độ phổ biến + abstraction L1 & sinh template screen cho R10 mới
  runtime-freshness   Kiểm độ mới runtime & git HEAD
  summarize-friction  Tổng hợp agent-friction.jsonl, boundary-guard.log & allowlist
  report-context      Đo ngân sách ngữ cảnh từ context-budget.json
  pg-readonly         Truy vấn PostgreSQL chỉ đọc qua psql (tables|columns|indexes|constraints|sample|explain|query)
  ocelot-keys         Khai báo route Ocelot qua CacheKeys của <Svc>.API (list|add [--merge]) mà không lộ appsettings
  service-versions    Đọc/sửa sàn RequiredServiceVersions của <Svc>.API (list|set) mà không lộ appsettings
  pg-dev-exec         Thực thi file SQL bulk an toàn trên DB *_dev qua psql (ON_ERROR_STOP, 1 transaction)
  check-dispatch      Kiểm pre-flight & chống chồng lấn allowed_paths trước khi dispatch specialist
  api-probe           Gửi HTTP GET chỉ đọc tới dev API loopback kèm redact secret
  prune-state         Thu gọn state/log/target/scratch cũ quá N ngày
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
  validate-system     Kiểm định toàn bộ skills, agents, workflows, fixtures, ast-ratchets, CLI gates
  bench-static        Benchmark Tầng 1 (guard matrix, live worktree/role, latency, context budget)
  session-bench       Benchmark Tầng 2 (telemetry đệ quy transcript AGY/OMP và 8 KPI vận hành)
  sync-kit            Đồng bộ bộ .agent/ sang ~/nguyentd-agent-kit an toàn & kiểm leak
  sh-accel            Tăng tốc thuần Rust cho script cục bộ (restore-stamp|slnf|lpt-sort|fe-fingerprints|health-watch|proc-tick|proc-report)
  check-fe            Engine kiểm tra Frontend hợp nhất thuần Rust (Persistent Native TS Daemon + Merkle Cone + Vite/rolldown)
  build-be            Engine biên dịch Backend .NET hợp nhất thuần Rust (Merkle Cone + Unified .slnf MSBuild Graph + Restore Stamp)

Tùy chọn chung:
  -h, --help          Hiển thị trợ giúp và thoát 0
  --version           In phiên bản cogain-fast"
    );
}

#[cfg(unix)]
fn reset_sigpipe() {
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    unsafe {
        let _ = signal(SIGPIPE, SIG_DFL);
    }
}

#[cfg(not(unix))]
fn reset_sigpipe() {}

fn main() {
    reset_sigpipe();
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
        "cogain-ui-mcp" => process::exit(lean_ops::run_ui_mcp(&args)),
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
        println!("cogain-fast 0.2.0");
        process::exit(EXIT_OK);
    }
    let code = match args[0].as_str() {
        "slice" | "xray" => transforms::run_slice(&args[1..]),
        "xform" => transforms::run_xform(&args[1..]),
        "contract-gen" => transforms::run_contract_gen(&args[1..]),
        "verify" => transforms::run_verify(&args[1..]),
        "ship" => transforms::run_ship(&args[1..]),
        "query-key-graph" => query_key_graph::run(&args[1..]),
        "hook-debt" => query_key_graph::run_hook_debt(&args[1..]),
        "arch-graph" => arch_graph::run(&args[1..]),
        "docs-sync" => lean_ops::run_docs_sync(&args[1..]),
        "codemod" => codemod::run(&args[1..]),
        "check-parity" => parity::run(&args[1..]),
        "inspect-hooks" => lean_ops::run_inspect_hooks(&args[1..]),
        "inventory" => inventory::run(&args[1..]),
        "why" => lean_ops::run_why(&args[1..]),
        "spec" => lean_ops::run_spec(&args[1..]),
        "panel" => panel::run(&args[1..]),
        "detect-servers" => lean_ops::run_detect_servers(&args[1..]),
        "scan-linq" => lean_ops::run_scan_linq(&args[1..]),
        "audit-archetype" => lean_ops::run_audit_archetype(&args[1..]),
        "ui-audit" => ui_audit::run(&args[1..]),
        "check-i18n" => local_commit::run_i18n(&args[1..]),
        "local-pre-commit" => local_commit::run_hook(&args[1..]),
        "ui" => ui_audit::run_ui(&args[1..]),
        "append-error" => error_log::run(&args[1..]),
        "feedback" => error_log::run_feedback(&args[1..]),
        "friction" => ops::run_friction(&args[1..]),
        "rule-propose" => inventory::run_rule_propose(&args[1..]),
        "runtime-freshness" => lean_ops::run_runtime_freshness(&args[1..]),
        "summarize-friction" => ops::run_summarize_friction(&args[1..]),
        "report-context" => ops::run_report_context(&args[1..]),
        "pg-readonly" => pg_readonly::run(&args[1..]),
        "ocelot-keys" => ocelot_keys::run(&args[1..]),
        "service-versions" => service_versions::run(&args[1..]),
        "pg-dev-exec" => pg_readonly::run_dev_exec(&args[1..]),
        "check-dispatch" => dispatch_check::run(&args[1..]),
        "api-probe" => lean_ops::run_api_probe(&args[1..]),
        "prune-state" => lean_ops::run_prune_state(&args[1..]),
        "treehouse" => sys_tools::run_treehouse(&args[1..]),
        "gitlab-mr" => gitlab::run_mr(&args[1..]),
        "gitlab-tag" => gitlab::run_tag(&args[1..]),
        "guard" => guard::run(&args[1..]),
        "task-contract" => contracts::run_task_contract_cli(&args[1..]),
        "dispatch-contract" => contracts::run_dispatch_contract_cli(&args[1..]),
        "ci-evidence" => contracts::run_ci_evidence(&args[1..]),
        "validate-ui-evidence" => ui_evidence::run(&args[1..]),
        "ui-mcp" => lean_ops::run_ui_mcp(&args[1..]),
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
        "check-fe" => compile_engine::run_check_fe(&args[1..]),
        "build-be" => compile_engine::run_build_be(&args[1..]),
        other => {
            eprintln!("✖ Subcommand không hợp lệ '{other}'. Dùng --help để xem danh sách.");
            EXIT_INVALID_ARGS
        }
    };
    process::exit(code);
}

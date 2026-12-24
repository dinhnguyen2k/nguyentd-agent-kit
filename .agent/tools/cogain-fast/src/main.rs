mod arch_graph;
mod bench;
mod build_bench;
mod codemod;
mod common;
mod compile_engine;
mod contracts;
mod daily_report;
mod debt;
mod dispatch_check;
mod e2e_lease;
mod error_log;
mod gitlab;
mod gate_worker;
mod guard;
mod hook_runner;
mod i18n_locale;
mod i18n_source;
mod intel_engine;
mod inventory;
mod lean_ops;
mod lifecycle;
mod local_commit;
mod lsp_daemon;
mod measure;
mod ocelot_keys;
mod office_reader;
mod ops;
mod panel;
mod plain_language;
mod parity;
mod pg_readonly;
mod qa;
mod query_key_graph;
mod service_paths;
mod service_versions;
mod shell_accel;
mod sync_kit;
mod sys_tools;
mod transforms;
mod ui_audit;
mod ui_ux;
mod ui_ux_color;
mod ui_ux_contrast;
mod security_scan;
mod validate_system;
mod verification_evidence;

use common::{EXIT_INVALID_ARGS, EXIT_OK};
use std::env;
use std::process;

fn print_help(show_all: bool) {
    println!(
        "cogain-fast - Hệ thống 5 động từ chuyển hóa tất định bằng Rust (oxc AST + Salsa Early Cutoff + Blast-Radius)

4 động từ chuẩn cho LLM (chỉ cần nhớ 4 lệnh này):
  check [scope]       1 cổng kiểm chứng duy nhất (Early Cutoff InterfaceHash + AST + i18n + Warm LSP + UI-Audit + Build/Typecheck)
  run <op>            Tay & mắt thực thi an toàn (db | probe | sql-dev | servers | office)
  edit-safe <op>      Biến đổi mã & cấu hình tất định an toàn (codemod | contract-gen | xform | ocelot-keys | service-versions)
  ship                Đường ống bàn giao nguyên tử có sổ chứng chỉ ProofLedger (verify -> commit -> push -> MR -> tag)

Gõ `cogain-fast --help --all` để xem toàn bộ subcommand nội bộ cho script/hook."
    );
    if !show_all {
        return;
    }
    println!(
        "
Subcommands nội bộ & tương thích ngược:
  xform, contract-gen, verify, query-key-graph, hook-debt, arch-graph, docs-sync,
  codemod, check-parity, inspect-hooks, inventory, why, spec, panel, detect-servers, scan-linq,
  audit-archetype, ui-audit, ui-ux, check-i18n, check-stealth, local-pre-commit, ui, append-error,
  feedback, friction, rule-propose, summarize-friction, report-context,
  pg-readonly, ocelot-keys, service-versions, pg-dev-exec, check-dispatch, api-probe,
  prune-state, treehouse, gitlab-mr, gitlab-tag, guard, task-contract, dispatch-contract, office,
  ci-evidence, lifecycle, hook, lsp-daemon, lsp-cli, lsp-mcp,
  validate-system, bench-static, bench-build, session-bench, sync-kit, sh-accel, check-fe, build-be, test-be,
  test-fe, proof, qa, daily-report, e2e-lease, debt"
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
        "cogain-lsp" => process::exit(lsp_daemon::run_cli(&args)),
        "cogain-mcp-bridge" => process::exit(lsp_daemon::run_mcp(&args)),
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
        let show_all = args.iter().any(|a| a == "--all");
        print_help(show_all);
        process::exit(EXIT_OK);
    }
    if args[0] == "--version" {
        println!("cogain-fast 0.3.0");
        process::exit(EXIT_OK);
    }
    let code = match args[0].as_str() {
        "context" => intel_engine::run_context(&args[1..]),
        "check" => intel_engine::run_check(&args[1..]),
        "run" => intel_engine::run_runtime_verb(&args[1..]),
        "edit-safe" => intel_engine::run_edit_safe(&args[1..]),
        "xform" => transforms::run_xform(&args[1..]),
        "contract-gen" => transforms::run_contract_gen(&args[1..]),
        "verify" => transforms::run_verify(&args[1..]),
        "ship" => intel_engine::run_ship_verb(&args[1..]),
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
        "office" => office_reader::run(&args[1..]),
        "panel" => panel::run(&args[1..]),
        "detect-servers" => lean_ops::run_detect_servers(&args[1..]),
        "scan-linq" => lean_ops::run_scan_linq(&args[1..]),
        "audit-archetype" => lean_ops::run_audit_archetype(&args[1..]),
        "ui-audit" => ui_audit::run(&args[1..]),
        "ui-ux" => ui_ux::run(&args[1..]),
        "check-i18n" => local_commit::run_i18n(&args[1..]),
        "check-stealth" => local_commit::run_stealth(&args[1..]),
        "local-pre-commit" => local_commit::run_hook(&args[1..]),
        "append-error" => error_log::run(&args[1..]),
        "feedback" => error_log::run_feedback(&args[1..]),
        "friction" => ops::run_friction(&args[1..]),
        "rule-propose" => inventory::run_rule_propose(&args[1..]),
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
        "lifecycle" => lifecycle::run(&args[1..]),
        "hook" => hook_runner::run(&args[1..]),
        "lsp-daemon" => lsp_daemon::run_daemon(&args[1..]),
        "lsp-cli" => lsp_daemon::run_cli(&args[1..]),
        "lsp-mcp" => lsp_daemon::run_mcp(&args[1..]),
        "validate-system" => validate_system::run(&args[1..]),
        "security-scan" => security_scan::run(&args[1..]),
        "bench-static" => bench::run_bench_static(&args[1..]),
        "bench-build" => build_bench::run(&args[1..]),
        "session-bench" => bench::run_session_bench(&args[1..]),
        "sync-kit" => sync_kit::run(&args[1..]),
        "sh-accel" => shell_accel::run(&args[1..]),
        "check-fe" => compile_engine::run_check_fe(&args[1..]),
        "build-be" => compile_engine::run_build_be(&args[1..]),
        "test-be" => compile_engine::run_test_be(&args[1..]),
        "test-fe" => compile_engine::run_test_fe(&args[1..]),
        "proof" => verification_evidence::run_proof(&args[1..]),
        "qa" => qa::run(&args[1..]),
        "daily-report" => daily_report::run(&args[1..]),
        "e2e-lease" => e2e_lease::run(&args[1..]),
        "debt" => debt::run(&args[1..]),
        other => {
            eprintln!("✖ Subcommand không hợp lệ '{other}'. Dùng --help để xem danh sách.");
            EXIT_INVALID_ARGS
        }
    };
    process::exit(code);
}

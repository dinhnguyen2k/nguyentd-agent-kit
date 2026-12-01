---
trigger: model_decision
description: "When designing, writing, or optimizing CLI scripts, lifecycle/guard hooks, background daemons, or developer tooling in .agent/** or scripts/** (choosing between Node.js .mjs and Rust/C/Go native binaries)."
---

# TOOLING-RUNTIME-CHOICE.MD - Chọn Ngôn Ngữ Cho Công Cụ & Hook (.mjs vs Native)

## Nguyên tắc cốt lõi

Chọn runtime theo **nút cổ chai thực tế** (khởi động lặp lại, CPU hay đồng bộ logic), không viết lại sang Rust/C theo cảm tính. Tôn trọng `AI_RULES.md` §5 và `solution-complexity.md`.

| Lớp công cụ | Lựa chọn chuẩn | Điều kiện áp dụng & Lý do |
| --- | --- | --- |
| **Tầng Não Luật, Hợp Đồng & Điều Phối** | **`.mjs` (Node.js ESM)** | `agent-boundary-guard.mjs`, `hook-evaluator.mjs`, `task-contract.mjs`, `sync-agent-kit.mjs`, `validate-agent-system.mjs`, `daemon.mjs`, cùng SDK Playwright / `engine.mjs`. Giữ **1 nguồn sự thật duy nhất** dùng chung trong bộ nhớ (OMP) và qua socket (AGY/Claude), tương thích 100% ECMAScript Regex, sửa chạy ngay (`zero-build`), đồng bộ đa máy qua `nguyentd-agent-kit`. |
| **Đường Nóng Khởi Động Lặp Lại (`Hot-Spawn Shim`)** | **Native C (POSIX) hoặc Rust (`std`)** + dự phòng `.mjs` | Áp dụng khi tiến trình CLI bị gọi lặp lại với ngân sách độ trễ `< 5 ms`/lượt (`PreToolUse`, `PostToolUse`, `PreInvocation`, `PostInvocation`). Vỏ mã máy **không tự sao chép luật**: nối `stdin`/`stdout` qua Unix Domain Socket tới Daemon giữ ấm sẵn, và tự rơi về `.mjs` khi Daemon tắt. |
| **CLI Tiện Ích, Quét Code, AST Codemod & Kiểm Tra** | **`cogain-fast` (Rust release binary)** | Công cụ Rust duy nhất tại `.agent/tools/cogain-fast` (cài tự động ra `$HOME/.local/share/cogain-agent/bin/cogain-fast` qua `.agent/scripts/ensure-rust-tools.sh`). Chạy toàn bộ 23 subcommands qua `bash .agent/scripts/cogain-fast.sh <subcommand>`: `query-key-graph`, `codemod` (`oxc_parser`), `check-parity`, `inspect-hooks`, `inventory`, `detect-servers`, `scan-linq`, `audit-archetype`, `ui-audit`, `ui`, `append-error`, `runtime-freshness`, `summarize-friction`, `report-context`, `pg-readonly`, `check-dispatch`, `api-probe`, `prune-state`, `csharp-docs-sync`, `sys-watcher`, `treehouse`, `gitlab-mr`, `gitlab-tag` (0 tệp Python trong `.agent/`). |

## Điều cấm

1. **Cấm nhân đôi nguồn luật ranh giới/hợp đồng**: Mọi kiểm tra `R1-R10` và hợp đồng giao việc phải gọi về `agent-boundary-guard.mjs` / `.agent/contracts/agent-registry.json` (khi cần, Rust CLI gọi theo batch tới Node guard một lần thay vì tự chép lại luật). Không giữ bản `.mjs`/`.py` song song cho các công cụ đã chuyển hẳn sang `cogain-fast`.
2. **Cấm khóa cứng khi thiếu toolchain**: Mọi công cụ Rust mới trong `.agent/tools/` phải kèm script cài tự động (`ensure-rust-tools.sh`) lưu binary/target ngoài repo (`$HOME/.local/share` / `$HOME/.cache`) để tự dựng trên máy sạch.
3. **Chứng minh bằng số đo thực tế**: Mọi nâng cấp chuyển sang Rust hoặc song song hóa phải có benchmark trước/sau thực tế (p50/mean và kiểm tra tương thích output schema).

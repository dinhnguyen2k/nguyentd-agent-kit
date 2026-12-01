---
trigger: model_decision
description: "When designing, writing, or optimizing CLI scripts, lifecycle/guard hooks, background daemons, or developer tooling in .agent/** or scripts/** (choosing between Node.js and cogain-fast Rust binary)."
---

# TOOLING-RUNTIME-CHOICE.MD - Chọn Ngôn Ngữ Cho Công Cụ & Hook (Node.js vs Native)

## Nguyên tắc cốt lõi

Chọn runtime theo **nút cổ chai thực tế** (khởi động lặp lại, CPU hay phụ thuộc SDK), không viết lại theo cảm tính. Tôn trọng `AI_RULES.md` §5 và `solution-complexity.md`.

| Lớp công cụ | Lựa chọn chuẩn | Điều kiện áp dụng & Lý do |
| --- | --- | --- |
| **CLI Tiện Ích, Hook, Guard, Contract, LSP & UI Audit** | **`cogain-fast` (Rust release binary)** | Công cụ Rust thống nhất tại `.agent/tools/cogain-fast` (cài tự động ra `$HOME/.local/share/cogain-agent/bin/cogain-fast` qua `.agent/scripts/ensure-rust-tools.sh`). Chạy toàn bộ subcommands qua `bash .agent/scripts/cogain-fast.sh <subcommand>`: `guard`, `hook`, `lifecycle`, `task-contract`, `dispatch-contract`, `validate-system`, `sync-kit`, `lsp-cli`, `lsp-daemon`, `lsp-mcp`, `ui-mcp`, `validate-ui-evidence`, `ci-evidence`, `query-key-graph`, `codemod` (`oxc_parser`), `check-parity`, `inspect-hooks`, `inventory`, `detect-servers`, `scan-linq`, `audit-archetype`, `ui-audit`, `ui`, `append-error`, `runtime-freshness`, `summarize-friction`, `report-context`, `pg-readonly`, `check-dispatch`, `api-probe`, `prune-state`, `csharp-docs-sync`, `sys-watcher`, `treehouse`, `gitlab-mr`, `gitlab-tag` (0 tệp Python trong `.agent/`). |
| **Tự động hóa Trình duyệt & TypeScript Compiler API** | **Node.js (`.cjs` / `.js` / frontend scripts)** | Chỉ giữ cho các tác vụ gắn trực tiếp với SDK Node.js/TypeScript: Playwright browser gate (`cogain-browser.cjs`, `run-ui-gate.cjs`, `run.js`) và `frontend/scripts/rewrite-shared-barrel-imports.mjs`. |

## Điều cấm

1. **Cấm nhân đôi nguồn luật ranh giới/hợp đồng**: Mọi kiểm tra `R1-R10` và hợp đồng giao việc chỉ giữ một nguồn sự thật duy nhất tại `.agent/contracts/agent-registry.json` và `.agent/tools/cogain-fast/src/guard.rs` / `contracts.rs`. Không giữ bản `.mjs`/`.py` song song cho các công cụ đã chuyển hẳn sang `cogain-fast`.
2. **Cấm khóa cứng khi thiếu toolchain**: Mọi công cụ Rust mới trong `.agent/tools/` phải kèm script cài tự động (`ensure-rust-tools.sh`) lưu binary/target ngoài repo (`$HOME/.local/share` / `$HOME/.cache`) để tự dựng trên máy sạch.
3. **Chứng minh bằng số đo thực tế**: Mọi nâng cấp chuyển sang Rust hoặc song song hóa phải có benchmark trước/sau thực tế (p50/mean và kiểm tra tương thích output schema).

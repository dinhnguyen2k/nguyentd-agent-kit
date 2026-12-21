---
trigger: always_on
---

# AGY Runtime Extension

Tuân `AI_RULES.md` và `AGENTS.md`; báo trung thực mọi lỗi tool/build/test.

- **Trước khi mở đọc nhiều tệp hoặc giao việc**: chạy `cogain-fast context <target>` (gồm Blast-Radius P0 + X-Ray; không trả mã: đọc mã bằng `read_file`, không `cat`/`sed`/`python3 -c`; bảng ở `AGENTS.md`).
- **Điều phối `O(1)` (không dùng `swarm` mặc định)**: Giao trực tiếp qua **`invoke_subagent`** với `Model: "Gemini Helium (High)"` cho mọi task/gate subagent (`"inherit"` chỉ cho `architect`; kèm `allowed_paths` + `acceptance` cho nhánh sửa mã), hoặc `run_workflow` `parallel()`; chỉ dùng `swarm` khi user gọi `/swarm`.
- **Kiểm tra & Đọc**: `lsp-circuit` `CLOSED` -> `get_diagnostics`/`cogain-lsp check`; `OPEN` hoặc vừa đổi `.proto` -> `cogain-fast verify` / `fast-build.sh`. Gom song song `read_file` độc lập (`<= 800` dòng/`45 KB`), đọc `.agent/rules/{backend,frontend}.md` trước lần sửa đầu.
- **Hook**: `.agent/harness/agy/hooks.json` -> `cogain-fast hook agy-pre|agy-lifecycle`; bảo trì `.agent/` theo `/upgrade-agent`.

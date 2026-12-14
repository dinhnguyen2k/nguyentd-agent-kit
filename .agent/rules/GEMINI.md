---
trigger: always_on
---

# AGY Runtime Extension

Tuân `AI_RULES.md` và `AGENTS.md`; báo trung thực mọi lỗi tool/build/test.

- **Ưu tiên Script Chuyển Hóa hơn Vòng Lặp LLM**: Trước khi mở đọc nhiều tệp hoặc giao việc, dùng `cogain-fast slice <target>` (`< 50ms`) để đóng gói lát cắt ngữ cảnh; biến đổi lặp `>= 3` tệp dùng `cogain-fast xform` / `codemod`; đồng bộ DTO/enum/version dùng `cogain-fast contract-gen` / `check-parity`; kiểm chứng toàn bộ phần bị ảnh hưởng bằng 1 lệnh `cogain-fast verify`; bàn giao commit/MR/tag bằng `cogain-fast ship`.
- **Điều phối điểm-tới-điểm `O(1)` (Không dùng bảng tin `swarm` mặc định)**: Mọi vai trò (`backend-specialist`, `frontend-specialist`, `test-author`, `verifier`, `researcher`, `reviewer`) điều phối trực tiếp qua **`invoke_subagent`** (`Model: "inherit"`, kèm `allowed_paths` + `acceptance` và gói `slice` cho nhánh sửa mã) hoặc `run_workflow` `parallel()` khi tỏa nhiều nhánh độc lập; chỉ dùng `swarm` khi người dùng gọi đích danh `/swarm`.
- **Kiểm tra & Đọc**: `lsp-circuit` `CLOSED` -> `get_diagnostics`/`cogain-lsp check`; `OPEN` hoặc vừa đổi `.proto` -> `cogain-fast verify` / `fast-build.sh`. Gom song song `read_file` độc lập (`<= 800` dòng/`45 KB`), đọc `.agent/rules/{backend,frontend}.md` trước lần sửa đầu.
- **Hook**: `.agent/harness/agy/hooks.json` -> `cogain-fast hook agy-pre|agy-lifecycle`; bảo trì `.agent/` theo `/upgrade-agent`.

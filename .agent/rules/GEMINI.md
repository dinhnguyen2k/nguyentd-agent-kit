---
trigger: always_on
---

# AGY Runtime Extension

Tuân `AI_RULES.md` và `AGENTS.md`; báo trung thực mọi lỗi tool/build/test.

- **5 Động Từ Chuyển Hóa (`cogain-fast`)**: Trước khi mở đọc nhiều tệp hoặc giao việc, dùng `cogain-fast context <target>` (`<120ms`, gồm Blast-Radius P0 + X-Ray; không trả nội dung mã nên đọc mã vẫn bằng `read_file` song song, cấm `cat`/`sed`/`node -e`/`python3 -c` qua `run_command`; bảng ý định ở `AGENTS.md`); biến đổi lặp `>= 3` tệp / đồng bộ DTO dùng `cogain-fast edit-safe <xform|codemod|contract-gen>`; truy vấn DB/probe dùng `cogain-fast run <db|probe|servers>`; kiểm chứng toàn bộ phần ảnh hưởng bằng 1 lệnh `cogain-fast check`; bàn giao commit/MR/tag bằng `cogain-fast ship`.
- **Điều phối điểm-tới-điểm `O(1)` (Không dùng bảng tin `swarm` mặc định)**: Mọi vai trò (`backend-specialist`, `frontend-specialist`, `test-author`, `verifier`, `researcher`, `reviewer`) điều phối trực tiếp qua **`invoke_subagent`** (`Model: "inherit"`, kèm `allowed_paths` + `acceptance` và gói `slice` cho nhánh sửa mã) hoặc `run_workflow` `parallel()` khi tỏa nhiều nhánh độc lập; chỉ dùng `swarm` khi người dùng gọi đích danh `/swarm`.
- **Kiểm tra & Đọc**: `lsp-circuit` `CLOSED` -> `get_diagnostics`/`cogain-lsp check`; `OPEN` hoặc vừa đổi `.proto` -> `cogain-fast verify` / `fast-build.sh`. Gom song song `read_file` độc lập (`<= 800` dòng/`45 KB`), đọc `.agent/rules/{backend,frontend}.md` trước lần sửa đầu.
- **Hook**: `.agent/harness/agy/hooks.json` -> `cogain-fast hook agy-pre|agy-lifecycle`; bảo trì `.agent/` theo `/upgrade-agent`.

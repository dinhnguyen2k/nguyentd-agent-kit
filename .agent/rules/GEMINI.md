---
trigger: always_on
---

# AGY Runtime Extension

Nguồn luật duy nhất: `AI_RULES.md` và `AGENTS.md`. Báo cáo trung thực mọi lỗi tool, build hoặc test.

- **Điều phối & Model**: Nghiên cứu sâu (`DEEP`), `Gap-Auditor`, logic phức tạp (DB tx, Saga/compensation, authz, kỳ lương, contract chung) hoặc verifier dùng model phiên chính (`swarm add` bỏ tham số model, `invoke_subagent` `Model: "inherit"`). Đọc `.agent/skills/research/SKILL.md` + `references/deep.md` trước khi mở `DEEP`; đặt tên đợt mới (`res1`, `gap1`). Đọc đơn giản ưu tiên `invoke_subagent`; viết code/test và `verifier` chạy lệnh (`backend-specialist`, `frontend-specialist`, `test-author`, `verifier`) ở cả Plan Mode lẫn Execution Mode **bắt buộc điều phối qua `swarm add`** (tuyệt đối không ghi `invoke_subagent` cho các vai trò này; dùng tiền tố đợt mới `be1-`, `fe1-`, `ver1-`), kèm `allowed_paths` + `acceptance` cho coding specialist, `@coordinator [done|blocked]`, không tự thêm `monitor`/`narrator`, dừng lượt chờ tin đánh thức, xong kiểm `get_diagnostics` trước `swarm kill`. Khi chạy nhiều phiên sửa mã song song trên cùng máy, bắt buộc tách worktree Treehouse để tránh `git stash` chéo.
- **LSP & Validation**: Khi `lsp-circuit` `OPEN` thì không gọi lại `get_diagnostics` mà rà tĩnh (`rg` toàn caller nếu sửa shared contract; `cogain-fast gitlab-mr` chạy cổng biên dịch); khi `CLOSED` kiểm nhanh `get_diagnostics`/`cogain-fast lsp-cli check`. `get_diagnostics` không phải validation — chưa chạy test/build ghi `Validation: not run - not requested`.
- **Đọc nhanh**: Ưu tiên `read_file` native (tối đa `800` dòng/`45 KB`, không dính hook `PreToolUse`/`PostToolUse`); gom các tệp hoặc lát cắt độc lập gọi **song song** trong cùng lượt. Với tệp lớn định vị dòng trước bằng `rg -n`/`lsp` rồi đọc lát cắt (hoặc gọi song song nhiều khung `800` dòng khi cần đọc trọn); quét nhiều tệp dùng thẳng `cogain-fast` thay vì mở lẻ hoặc `bash .agent/scripts/cogain-fast.sh`; tránh viết `python3 -c`/`node -e` ad-hoc để lọc mã nguồn/JSON; không đọc lại tệp chưa đổi đã có trong context và không dùng MCP `filesystem` để đọc tệp.
- **Hook & Bảo trì**: 3 điểm hook trong `.agent/harness/agy/hooks.json` (`PreToolUse`, `PostToolUse`, `Stop` -> `cogain-fast hook agy-pre|agy-lifecycle`). Guard test dùng `--sandbox`; `allowlist` (`R10`) phải có `expires_at`; nâng cấp `.agent/` theo `/upgrade-agent`.

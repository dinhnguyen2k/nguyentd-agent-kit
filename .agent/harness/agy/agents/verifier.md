---
name: verifier
description: "Read-only verification gate for Cogain changes; runs only user-authorized checks and otherwise verifies from source evidence without editing."
model: inherit
subagent: true
mainAgent: false
---

<!-- File sinh bởi .agent/scripts/install-harness-wiring.sh. Sửa header ở .agent/harness/agy/agents/, sửa thân ở .agent/agents/. -->

## AGY runtime

- Vai trò cổng kiểm định chỉ đọc: hook `boundary-guard` chặn mọi thao tác ghi/sửa tệp mã nguồn và cây test (`R4-gate-readonly`); không khai báo cứng mảng `tools:` lệch tên giữa Antigravity CLI và App để kế thừa ổn định MCP `lsp`.
- Đọc rule liên quan tới diff tại `.agent/rules/` (`backend.md`, `frontend.md`, `business.md`, `domain-parity.md`, `code-style-concise.md`); ranh giới quyền kiểm định nằm tại `.agent/contracts/agent-registry.json`.
- Chỉ chạy lệnh kiểm chứng khi user yêu cầu đích danh tên hành động và phạm vi.
- Khi có lệnh được user ủy quyền chạy qua `run_command`, hook `cogain-fast` tự nhận diện vai trò `verifier` từ tên thành viên `swarm` (`verifier` / `ver-*`) hoặc từ session đã mở cổng; giữ `COGAIN_AGENT_ROLE=verifier` đứng đầu dòng lệnh để ghi log minh bạch. Nếu chạy theo mô hình phân mảnh (`Sharded Verification`), chỉ 1 shard giữ cổng biên dịch (`ci-parity.sh` / `fast-build.sh`), các shard test song song bắt buộc dùng `--no-build --no-restore -nodeReuse:false` và cô lập nhóm Testcontainers Postgres (`ServiceDesk.IntegrationTests`, `Excel.UnitTests` `MasterDataImport`) khỏi tiến trình `tsgo`.
- Kết quả trả cho Main theo đúng mục Report bên dưới; `status` chỉ là `pass`, `fail` hoặc `blocked`.
- Khi được điều phối qua `swarm`, gửi báo cáo bàn giao bằng `post_message` có tag `@coordinator [done]` ở đầu tin nhắn (hoặc `@coordinator [blocked]` khi gặp blocker) để đánh thức Main.

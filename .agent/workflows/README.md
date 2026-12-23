# Workflow Command Catalog

Mục tiêu: giúp khám phá workflow khi công cụ không có menu `/` native.

## Execution Roles

Tên role trong workflow là phase responsibility, không tự cấp quyền code cho current agent.
Mặc định Main discovery, chốt giải pháp, giao agent triển khai và nghiệm thu source theo `AGENTS.md`; Main không tự sửa, build hay test (mọi việc làm do agent đúng miền, giao 1 lần đủ việc; không dispatch được thì báo blocker).
Runtime agents được đăng ký tại `.agent/contracts/agent-registry.json`: `orchestrator`, `backend-specialist`, `frontend-specialist`, `tester`, `researcher`, `scout`, `reviewer` và `architect`.
`tester` là vai trò kiểm thử & đánh giá UI-UX độc lập có ranh giới cứng (điều phối trực tiếp qua `invoke_subagent`/subagent theo `.agent/harness/README.md`; chỉ dùng `swarm` khi user gọi `/swarm`).
Code review qua skill `code-reviewer` hoặc role `reviewer`.
`AI_RULES.md` quyết định routing và luôn có ưu tiên cao hơn workflow.

## Cách gọi không cần Slash Menu

- `workflow list`
- `list workflows`
- `help workflow`
- `show workflows`
- `workflow <name>` (ví dụ: `workflow plan`)
- `run workflow <name>` (ví dụ: `run workflow debug`)

Tương đương slash command:

- `workflow plan` == `/plan`
- `run workflow health` == `run /health`

## Available Workflows

| Command           | Description                                                                                           |
| ----------------- | ----------------------------------------------------------------------------------------------------- |
| `brainstorm`      | Bí ý tưởng? Dùng cái này để AI gợi ý theo chuẩn Senior.                                               |
| `debug`           | Gặp lỗi khó sửa? Soi log, tra `ERRORS.md` và truy vết luồng gọi theo bằng chứng.                     |
| `e2e`             | Chạy E2E Playwright trọn vòng đời (Preflight - Build qua tester nếu cũ - Khởi chạy BE an toàn & FE - Quay video - Dọn sạch). |
| `health`          | Đánh giá chỉ đọc về độ ổn định lâu dài: điểm nóng, nợ kỹ thuật, lỗi lặp, lộ trình trả nợ.           |
| `merge-gate`      | Kiểm tra trước merge theo yêu cầu rõ ràng (on-demand): review theo rubric D1-D11, 4 câu hỏi cốt lõi và chạy CI parity khi được cấp quyền. |
| `orchestrate`     | Route task theo AI_RULES sang backend-specialist, frontend-specialist, hoặc dual-domain flow khi cần. |
| `plan`            | Lập kế hoạch và khóa hợp đồng thực thi trước khi viết code.                                           |
| `upgrade-agent`   | Nâng cấp hệ thống agent trong phiên bảo trì riêng (chẩn đoán ma sát, đẩy xuống guard, tỉa tài liệu, validate & sync). |
| `security-audit`  | Rà soát bảo mật định kỳ: quét tất định `cogain-fast security-scan`, researcher quét và phản biện, tester tái hiện, ghi `.planning/security/findings.md`. |

## Maintenance Note

Khi thêm/xóa workflow trong `.agent/workflows/*.md`, cập nhật file này để giữ command discovery chính xác.

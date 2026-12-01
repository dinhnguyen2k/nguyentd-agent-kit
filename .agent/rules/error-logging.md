---
trigger: model_decision
description: "When logging errors, recording failures, or troubleshooting systematic issues into ERRORS.md."
---

# ERROR-LOGGING.MD - Error Tracking Rules

- **File duy nhất**: `.planning/errors/ERRORS.md` (không tạo bản sao ở `.agent/logs/`). Chi tiết quy trình và script ở `.agent/skills/log-error/SKILL.md` và `.agent/workflows/log-error.md`.
- **Khi ghi**: Khi user yêu cầu, khi cùng một lỗi/vòng lặp công cụ xảy ra liên tiếp (>= 2 lần), hoặc khi user yêu cầu refactor UI/nghiệp vụ từ >= 2 vòng trên cùng màn hình/luồng.
- **Thao tác tự động**: Tra cứu trùng trước bằng `bash .agent/scripts/cogain-fast.sh append-error search --query "<text>"` rồi ghi bằng `bash .agent/scripts/cogain-fast.sh append-error append ...`. Không xóa lỗi cũ, không log secrets/PII, luôn cập nhật `Status`.
- **Phân tầng khắc phục lỗi lặp (>= 2 vòng)**: Mọi lỗi lặp >= 2 lần phải nâng cấp thành rule/test/checklist; đưa tri thức xuống đúng tầng thay vì nhồi prompt: Lớp 1 (`BuildingBlocks`/`frontend/shared/`), Lớp 2 (ESLint/LSP/validator guard), Lớp 4 (`[skill:cogain-screen-archetypes]`/`[skill:cogain-agent-gotchas]` + 5 bất biến tại `.agent/workflows/plan.md`).

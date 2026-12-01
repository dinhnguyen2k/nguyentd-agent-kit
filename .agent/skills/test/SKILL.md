---
name: test
description: Viết test tự động theo chuẩn TDD Master. Use when creating automated unit/integration tests, verifying fixes, or setting up test coverage.
---

# /test

Procedure owner: `.agent/workflows/test.md`.
Đọc `.agent/workflows/test.md`, `.agent/rules/test-enforcement.md` và `AI_RULES.md` §6 trước khi thực hiện.

- Áp dụng [skill:tdd-workflow] và [skill:testing-patterns] cho chiến lược và vòng đời test.
- Hiện tự động spawn `test-author` đang tạm khóa theo `AI_RULES.md` §6; chỉ viết hoặc chạy test khi user yêu cầu rõ và đúng ranh giới role (`test-author` viết test, `verifier`/`test-author` chạy suite).
- Nếu test có sẵn mâu thuẫn đặc tả, báo `test-spec-conflict` thay vì tự làm yếu assertion.

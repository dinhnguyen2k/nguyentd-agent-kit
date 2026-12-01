---
trigger: model_decision
description: "When validating frontend changes, choosing between quick/full check, running or modifying frontend/fast-check.sh, or reporting frontend build results."
---

# FRONTEND-FASTCHECK.MD - ON-DEMAND ONLY

> Tách từ `.agent/rules/frontend.md` mục 12.3 để không nạp vào mọi lần chạm file frontend.

`./frontend/fast-check.sh` is optional and local-only.

**DO NOT RUN THIS SCRIPT AUTOMATICALLY. ON-DEMAND ONLY.**

Khi user yêu cầu kiểm tra CI/build, `.agent/scripts/ci-parity.sh` (dưới role `verifier`/`maintainer` theo `AI_RULES.md` §2) hoặc `fast-check.sh` chạy ở chế độ nhanh mặc định.
Agent triển khai gọi trực tiếp bị guard R8 chặn; user muốn tự kiểm thì chạy trong terminal hoặc mở role `verifier`.

- Run it only when the user explicitly requests frontend typecheck or build validation.
- An agent, skill, workflow, handoff checklist, governed task, or changed route/shared
  file must not activate it by inference.
- Always pass the target app explicitly. Do not infer scope from the dirty worktree.
- Do not use `--all` unless the user explicitly requests all frontend apps.
- **IDEMPOTENT:** do not repeat the same mode for unchanged relevant inputs.

## Đường chạy mặc định (Agent luôn chọn lệnh hẹp nhất)

1. Kiểm type cho 1 app (khi chỉ sửa logic/component TS): `./frontend/fast-check.sh <app> --quick` (chạy native `tsgo --incremental` cho cả `tsconfig.app.json` và `tsconfig.node.json`, ~`1s` ấm).
2. Kiểm import/CSS/asset cho 1 app: `./frontend/fast-check.sh <app>` (chạy song song `tsgo` và Vite Fast-Check trên `/dev/shm`, thêm `--routes` chỉ khi file route đổi, ~`7 - 14s` ấm).
3. Kiểm nhiều target hoặc trước khi đẩy nhánh: `bash .agent/scripts/ci-parity.sh` (mặc định đã chạy chế độ nhanh: `tsgo` + Vite Fast-Check + 1 wave Backend song song theo RAM).
4. Biên dịch 1 service Backend: `bash backend/fast-build.sh backend/src/Services/<Svc>/<Svc>.API/<Svc>.API.csproj` (~`2,6s` ấm), hoặc `bash backend/fast-build.sh` cho `.local-aspire/dev-run.slnf` (dùng SHA-256 restore stamp trong `backend/obj/.fastbuild-restore.json`, không bật `-graph` mặc định do lỗi MSBuild 17.8.64 trả `exit=0` khi dependency lỗi).

## Cờ đối chiếu thủ công (Agent KHÔNG tự bật trừ khi user yêu cầu rõ)

- Các cờ chậm chỉ dùng khi user yêu cầu đối chiếu sát CI hoặc debug cache hiếm gặp: `--prod-parity` (tắt fast-check externalize, giữ full bundler và chạy tuần tự sau typecheck), `--tsc` / `--tsc-build` (dùng TypeScript 5 `tsc`), `--cold` (xóa cache incremental `.tsbuildinfo`), `--strict` trên `ci-parity.sh`, và `--sln` trên `fast-build.sh` (build cả 7 `*.Migrations`).

## LSP không thay được build

- Script `build` của app chạy `tsc -b` rồi mới `vite build`.
- LSP chỉ kiểm file được mở, không thấy toàn bộ các file ẩn hoặc test mà `tsc` vẫn kiểm.

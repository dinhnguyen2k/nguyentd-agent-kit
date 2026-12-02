---
name: release-version
description: "Tự động cập nhật phiên bản và đồng bộ toàn bộ tài liệu hệ thống. Use when releasing a new version, bumping version numbers, and syncing docs."
---

# /release-version

Procedure owner: `.agent/workflows/release-version.md`.
Đọc `.agent/workflows/release-version.md` và `.agent/rules/system-update.md` trước khi thực hiện.

- Xác định target, phiên bản mong muốn và nguồn phiên bản thật (`package.json`, `appsettings.json` `RequiredServiceVersions`, `required-backend-versions.ts`, git tags); `auto-release.js` không tồn tại.
- Không sửa tay `CHANGELOG.md` hay `.agent/SKILLS.md`; không tự chạy `commit`, `tag`, `push`, `build` hoặc `validate` khi chưa có yêu cầu rõ ràng.
- Khi chưa được yêu cầu chạy kiểm tra, ghi `Validation: not run - not requested`.

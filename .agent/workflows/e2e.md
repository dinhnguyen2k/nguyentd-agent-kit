---
name: e2e
description: Quy trình E2E Playwright tự động trọn vòng đời (Preflight - Build qua tester nếu cũ - Khởi chạy BE an toàn & FE - Chạy Playwright quay video - Dọn sạch tiến trình tự tạo).
---

# /e2e - Quy Trình Chạy E2E Playwright Tự Động Và Sạch

$ARGUMENTS

Khi người dùng gọi `/e2e` hoặc yêu cầu chạy kiểm thử E2E bằng Playwright trên ứng dụng Cogain, yêu cầu này ủy quyền trọn vòng đời chuẩn bị môi trường cục bộ, chạy trình duyệt quay video `.webm` và dọn sạch các tiến trình do phiên tự khởi tạo.
Không dừng phiên để báo "BE chưa chạy" hoặc "FE chưa chạy" khi có thể tự khởi chạy an toàn cục bộ.

## Quy Tắc An Toàn Cốt Lõi

- **Không đụng phiên dev của người dùng**: Nếu Frontend hoặc Backend đang chạy sẵn và khớp mã nguồn hiện tại thì tái sử dụng nguyên trạng. Nếu Backend của người dùng đang chạy bản cũ so với mã nguồn mới sửa (`stale_user_backend`) và do Aspire quản lý: **kiểm tra trước `cogain-fast e2e-lease status --resource be-stack`** — nếu còn phiên E2E khác đang giữ lease sống thì chờ hoặc báo `peer_busy`, không restart giữa chừng; chỉ khi `activeCount == 0` mới tự khởi động lại **đúng resource bị cũ** bằng thao tác Restart trên Aspire dashboard rồi chờ `/health`, không hỏi lại; tuyệt đối không tắt toàn bộ Aspire hay resource khác, và ghi rõ resource đã restart trong báo cáo (quyết định user 2026-12-12).
- **Chế độ an toàn khi tự khởi chạy Backend**: Khi phiên E2E tự khởi chạy Backend cục bộ, luôn chạy qua `COGAIN_E2E_SAFE_MODE=1`; chế độ này chỉ tắt rate limit ở gateway `ocelot-api-gw`, còn các worker chạy nền (outbox, scheduled task, Redis TTL, codegen registrar, seeder) vẫn chạy bình thường và có thể ghi vào DB, Redis dùng chung.
- **Không tự chạy migration DB**: Giữ nguyên quy tắc cấm `update-db` lên DB dùng chung.
- **Bắt buộc video đối soát**: Mọi lượt kiểm tra Playwright đều phải quay video `.webm` kèm SHA-256 và đường dẫn hợp lệ.

## Quy Trình 5 Bước

1. **Bước 1 - Kiểm tra hiện trạng (`Preflight`)**:
   - Chạy `node .agent/skills/playwright-skill/scripts/cogain-browser.cjs detect-servers --all --json` để kiểm tra đồng thời 7 cổng Frontend (`3001..3007`), 7 host Backend (`/health` và `/health/ready`), và độ mới của DLL so với mã nguồn trên đĩa (gồm cả `BuildingBlocks` và file chưa commit).
2. **Bước 2 - Build Backend có chọn lọc nếu thiếu hoặc cũ (`needs_build`)**:
   - Nếu Backend chưa chạy và `missingDlls`, `staleDlls`, hoặc `orchestratorNeedsBuild` khác rỗng: chạy `bash backend/fast-build.sh` trên đúng `.csproj` cần thiết (hoặc `backend/.local-aspire/dev-run.slnf` khi sửa `BuildingBlocks`) và `LocalOrchestrator.csproj`.
   - Vẫn giữ nguyên ranh giới R1/R9: không tự chạy test suite không được giao hay `update-db`.
3. **Bước 3 - Tự khởi chạy stack cục bộ an toàn và chạy Playwright**:
   - Với kiểm tra nhanh hoặc đo hiệu năng (`probe` / `cdp-perf`): truyền `--ensure-stack` cho `cogain-browser.cjs` (tự bật Aspire với `COGAIN_E2E_SAFE_MODE=1` nếu Backend chưa chạy, và tự bật `pnpm dev --strictPort` nếu Frontend chưa chạy).
   - Với kiểm định giao diện (`UI-UX Probe` của `tester`): chạy `node .agent/skills/playwright-skill/ui-probe.cjs` thu đủ 2 ảnh viewport (`1440x900` + `1280x720`, đánh số vùng SoM `[1]..[N]`), `session.webm` và `telemetry.json`; `tester` mở đọc trực tiếp các ảnh `.png` để chấm **3-Second Orientation + 7 trục Principal + PURE 1-2-3** kèm luật chống nói suông và `rejected_hypotheses`.
4. **Bước 4 - Tự dọn dẹp (`Teardown`)**:
   - Runner tự động dừng đúng các tiến trình Frontend và Backend do chính nó khởi tạo (theo PGID và danh tính PID/startTicks) cả khi thành công, thất bại hay nhận tín hiệu ngắt.
   - Mọi thông tin nhạy cảm trong log đều được che tự động trước khi xuất báo cáo.
5. **Bước 5 - Báo cáo kết quả và điều kiện `BLOCKED` hợp lệ**:
   - Chỉ được phép báo `BLOCKED` cho các lỗi hạ tầng ngoài không thể tự khắc phục: mất kết nối mạng/VPN tới DB dev, thiếu cấu hình tài khoản E2E cục bộ, DB dev thiếu migration mới từ nhánh đang test, lỗi biên dịch thật trong mã nguồn, hoặc Backend do người dùng mở tay ngoài Aspire đang chạy bản cũ không được phép tắt.
   - Khi thất bại, luôn đính kèm danh sách endpoint HTTP lỗi, lỗi kết nối mạng (`request_failures`), lỗi console và đường dẫn + SHA-256 video `.webm` (nếu đã quay).
   - Luôn báo các API chậm nhất từ `api_timings` (`monitors.apiTimings` khi tự viết kịch bản) theo `[skill:performance-profiling]` §0; API vượt ngưỡng giải trình chưa được báo đạt khi chưa tách DB/mạng/app. Thao tác tải file phải kiểm tên file thật nhận được.

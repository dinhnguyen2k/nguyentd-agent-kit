---
trigger: glob
glob: "**/*"
description: "Execution safety: dependency and malware guard, no hanging or infinite-loop commands."
alwaysApply: true
---

# EXECUTION-SAFETY.MD - An Toàn Thực Thi & Chống Treo

1. **Dependency & Binary**: Kiểm tra kỹ tên package chống typosquatting; không nhúng CDN lạ; cấm commit binary thực thi (`.exe`, `.dll`, `.so`, `.bat`) khi chưa kiểm tra rõ. Mọi lệnh `install`/`audit` nặng chỉ chạy khi user yêu cầu (`AI_RULES.md` §2).
2. **Heavy Commands (On-Demand Only)**: Không tự chạy `install`, `audit`, `build`, `lint`, `typecheck`, `test`, codegen khi chưa được yêu cầu rõ. Một lần cấp quyền chỉ chạy đúng phạm vi hiện tại; không tự rerun nếu input chưa đổi hoặc tự mở rộng scope khi fail.
3. **Chống Treo & Vòng Lặp**:
   - Không gọi lặp lại cùng tool + tham số quá 3 lần khi kết quả không đổi; giới hạn đệ quy đọc thư mục <= 5 cấp.
   - Timeout mặc định <= 60s; lệnh dài được phép (`add-migration`, build/test) đặt trần tối đa 10 phút, kill tiến trình con nếu treo > 5 phút không output.
   - Ưu tiên cờ không tương tác an toàn (`--yes`, `--non-interactive`); tránh cờ phá hủy (`--force`, `--skip-prompts`) trên git/migrate/delete trừ khi an toàn và được phép. Kẹt prompt 2 lần coi như treo và dừng.
4. **Phục Hồi Sự Cố**: Khi treo/lặp -> Dừng ngay, đọc log cuối, dọn temp/zombie process, ghi `.planning/errors/ERRORS.md` qua `bash .agent/scripts/cogain-fast.sh append-error` nếu cần.

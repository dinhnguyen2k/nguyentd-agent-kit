---
name: orchestrate
description: Route governed Cogain work to the right specialist with explicit ownership and independent evidence.
---

# /orchestrate - Điều Phối Liên Phân Hệ & Rủi Ro Cao

Chỉ dùng cho tác vụ liên miền, rủi ro cao, song song hoặc bàn giao dài; việc cục bộ đi thẳng `fast`/`standard`, không dựng manifest thừa.

## 1. Phân Tầng
| Bậc | Điều kiện | Luồng |
| --- | --- | --- |
| `fast` | 1 miền cục bộ (1 agent đúng miền làm trọn, giao 1 lần theo `AGENTS.md`) | Đọc source + bất biến liên quan, build/typecheck hẹp |
| `standard` | 1 owner, nhiều tệp cùng miền, rủi ro thường | Giao gói 6 mục gọn (Mục tiêu thực, **Bất biến & phản ví dụ vào `acceptance`**, `allowed_paths`+`path:line`, Seam, Ngoài phạm vi/skill, Mẫu bàn giao) - không nạp `plan.md` |
| `governed` | Liên miền, public contract, Saga/compensation, máy trạng thái, migration, quyền, tiền/lương/tồn kho, `@shared`/`BuildingBlocks`, ghi song song | Mở `.agent/workflows/plan.md`, manifest từ `cogain-fast task-contract` (**khóa bất biến cụ thể trong `acceptance`**), `cogain-fast spec` + pure policy + regression test hẹp + `verifier` khi yêu cầu |

## 1b. Test-plan (khi hành vi đổi)
- **Thứ tự**: plan (Main, `.planning/test-plans/<plan_id>.json`) -> stub nếu API mới (specialist, brief `phase: stub`, `NotImplementedException`) -> test + Red + lock (`test-author`) -> cài đặt (specialist, test chỉ đọc) -> chạy lại + `check --green-log` + báo `DEF-xx` (`test-author`) -> `verifier` khi governed.
- **Brief**: `test-author` nhận `test_plan: .planning/test-plans/<plan_id>.json` và `# Target` là đường dẫn test. Specialist nhận `test_plan: <đường dẫn plan>` hoặc `test_plan: none - <lý do không đổi hành vi>`; dispatch chặn nếu chưa có tệp khóa, trừ `phase: stub`.
- **Tranh chấp**: specialist trả `test-spec-conflict` -> Main phân xử -> chỉ `test-author` sửa test và khóa lại. Tối đa 2 vòng; quá 2 vòng, Main dừng và báo người dùng.

## 2. Sharding & Write-Freeze
- **2 pha**: Chốt public contract/DTO dùng chung trước (Phase 0) -> fan-out `2-4` shard trên `allowed_paths` rời nhau (mỗi shard `<= 2-3` aggregate đơn giản hoặc 1 aggregate lớn / ~8-12 tệp) -> gom tệp đăng ký chung (`enums`, `ServiceExtensions`, i18n, router/index) về 1 owner tuần tự.
- **3 chặng kiểm định**:
  1. Xong toàn bộ mã và dọn API cũ **trước** khi mở test tổng.
  2. **Write-Freeze**: cấm tuyệt đối writer chạy song song khi `verifier`/`test-author` đang build/test trên cùng worktree.
  3. **Compile-Once -> Bounded `--no-build`** (khi user ủy quyền full suite/CI): đúng **1** `verifier` chạy `ci-parity.sh` + `fast-build.sh` các test `.csproj` (tránh exit `75` tranh `ci-parity.lock`), rồi fan-out đọc-only `--no-build --no-restore -nodeReuse:false`: (a) diff/anti-gaming, (b) `<= 2` Pure Unit (`MaxParallelThreads=4`), (c) đúng `1` Testcontainers tuần tự (`MaxParallelThreads=2`, không chồng `tsgo`).

## 3. Nghiệm Thu & Từ Chối
- Chạy đa nhánh/governed phải kiểm khớp nối liên nhánh: transaction ngoài - compensation trong, hoa/thường query key, callback bước duyệt, parity enum/nullability BE <-> FE, đủ 100% caller và `cogain-fast ui-audit --strict --confirmed-only` cho `.tsx` đổi.
- **Từ chối nếu**: dùng agent/công cụ chưa đăng ký ở `agent-registry.json`, chồng lấn `allowed_paths`, thiếu bằng chứng khớp revision cuối, `verifier` báo `pass` không bằng chứng, hoặc vượt cổng an toàn (`AI_RULES.md` §4). `NOT_RUN`/`BLOCKED` không phải `PASS`.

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
| `governed` | Liên miền, public contract, Saga/compensation, máy trạng thái, migration, quyền, tiền/lương/tồn kho, `@shared`/`BuildingBlocks`, ghi song song | Mở `.agent/workflows/plan.md`, manifest từ `cogain-fast task-contract` (**khóa bất biến cụ thể trong `acceptance`**), `cogain-fast spec` + pure policy + regression test hẹp + kiểm định độc lập qua `tester` khi yêu cầu |

## 1b. Luồng 3 Bước Với `tester` (Khi Hành Vi Đổi Hoặc Cần Kiểm Định UI-UX)
0. **Thiết kế UI-UX (`ui-designer`, có điều kiện)**: chỉ khi màn nằm ngoài 9 archetype (`archetype-exemplars.json`), tái thiết kế lớn, hoặc hội đồng `architect` yêu cầu -> xuất `.planning/design/<feature>-ui-spec.md` trước bước `tester`/`frontend-specialist`; màn chuẩn bỏ qua.
1. **Đặc tả & Test Độc Lập (`tester`)**: Main giao `tester` (dùng **Phiếu Săn Lỗi 5 Trục** và đặc tả, không suy từ thân cài đặt) viết/cập nhật test đỏ hoặc chạy kiểm định `ui-probe.cjs` (stub trước bằng `NotImplementedException` nếu API mới chưa có).
2. **Triển khai (`backend-specialist` / `frontend-specialist`)**: Cài đặt mã sản phẩm thỏa mãn hợp đồng & bất biến; test do `tester` viết chỉ được đọc và chạy hẹp. Tranh chấp đặc tả: trả `test-spec-conflict` để Main phân xử (tối đa 2 vòng).
3. **Kiểm chứng (`tester`)**: Chạy qua **Single Proof Producer** (`cogain-fast test-be|test-fe`, `ui-probe.cjs` -> `proof record-ui` với `ui-probe-policy.json` bắt `fatal_console_error`) và đối chiếu Charter v2 (`cogain-fast qa check-charter`). `ship proof-check` phân tầng `T0`/`T1`/`T2` (chế độ `warn`, `--hotfix-reason` ghi nợ `hotfix-qa-backfill`).

## 2. Sharding & Write-Freeze
- **2 pha**: Chốt public contract/DTO dùng chung trước (Phase 0) -> fan-out `2-4` shard trên `allowed_paths` rời nhau (mỗi shard `<= 2-3` aggregate đơn giản hoặc 1 aggregate lớn / ~8-12 tệp) -> gom tệp đăng ký chung (`enums`, `ServiceExtensions`, i18n, router/index) về 1 owner tuần tự.
- **3 chặng kiểm định**:
  1. Xong toàn bộ mã và dọn API cũ **trước** khi mở test tổng.
  2. **Write-Freeze**: cấm tuyệt đối writer chạy song song khi `tester` đang build/test trên cùng worktree.
  3. **Compile-Once -> Bounded `--no-build`** (khi user ủy quyền full suite/CI): đúng **1** `tester` chạy `ci-parity.sh` + `fast-build.sh` các test `.csproj` (tránh exit `75` tranh `ci-parity.lock`), rồi fan-out đọc-only `--no-build --no-restore -nodeReuse:false`: (a) diff/anti-gaming, (b) `<= 2` Pure Unit (`MaxParallelThreads=4`), (c) đúng `1` Testcontainers tuần tự (`MaxParallelThreads=2`, không chồng `tsgo`).

## 3. Nghiệm Thu & Từ Chối
- Chạy đa nhánh/governed phải kiểm khớp nối liên nhánh: transaction ngoài - compensation trong, hoa/thường query key, callback bước duyệt, parity enum/nullability BE <-> FE, đủ 100% caller và `cogain-fast ui-audit --strict --confirmed-only` cho `.tsx` đổi.
- **Từ chối nếu**: dùng agent/công cụ chưa đăng ký ở `agent-registry.json`, chồng lấn `allowed_paths`, thiếu bằng chứng khớp revision cuối, `tester` báo `pass` không bằng chứng (`verify-proofs.jsonl` / `telemetry.json`), hoặc vượt cổng an toàn (`AI_RULES.md` §4). `NOT_RUN`/`BLOCKED` không phải `PASS`.
- **Định tuyến blocker** (`BLOCKER: <loại> | tried | owner` từ tester hoặc worker): Main giao `owner` theo `blocker_routing` trong `agent-registry.json` (`env-build` -> `backend-specialist`/`frontend-specialist`; `env-stack`/`data-seed` -> `task`; `permission` -> `harness-maintainer`), rồi GIAO LẠI agent báo blocker kèm bằng chứng. Hook `[BLOCKER-ROUTE]` chặn Stop của Main khi còn blocker mở; CẤM kết thúc lượt bằng câu hỏi lựa chọn cho người dùng. Chỉ `business`/`red-zone` được đưa vào Hộp thư Quyết định.

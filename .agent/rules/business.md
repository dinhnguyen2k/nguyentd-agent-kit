---
trigger: glob
glob: "**/*.{cs,csproj,sql,ts,tsx,proto}"
description: "Cogain business invariants: money, inventory, permission, legal records, error handling, forbidden shortcuts."
condition: ["**/*.cs", "**/*.csproj", "**/*.sql", "**/*.ts", "**/*.tsx", "**/*.proto"]
paths: ["**/*.cs", "**/*.csproj", "**/*.sql", "**/*.ts", "**/*.tsx", "**/*.proto"]
interruptMode: never
---

# BUSINESS.MD - Quy Tắc Nghiệp Vụ Cogain

> `AI_RULES.md` là source of truth. Phân biệt `Runtime Fact` (hợp đồng đang chạy trong source để không phá caller) với `Pattern Authority` (mẫu thiết kế mới chỉ lấy từ `.agent/contracts/archetype-exemplars.json`, không sao chép mù code cũ). Khi tài liệu lệch code đang chạy, nêu rõ conflict.

1. **Nguồn chân lý & Kiến trúc**: Backend chốt validation/nghiệp vụ cuối (UI validation chỉ phục vụ UX); DB enforce PK/UK/FK/CHECK/NOT NULL; kiểm tra impact chéo BE/FE/DB trước khi kết luận xong. Controller giữ mỏng (orchestration ở service); trả `Result<T>`/`Result`/`PagedResult<T>` (cấm lệch wrapper khi không có lý do tương thích); permission `Resource.Action`; `X-Employee-Id` fail-closed.
2. **Giao dịch & Liên dịch vụ**: Thao tác phải thành công cùng nhau đặt trong cùng transactional boundary; không công bố thành công trước commit. Liên service đồng bộ dùng gRPC, bất đồng bộ dùng `MassTransit (Kafka) / IEventBus`; không share DB, không dùng distributed transaction (chọn idempotency/outbox/inbox/compensation).
3. **Invariant cốt lõi**: Số dư không âm; ID duy nhất; xóa không để orphan; soft-delete/hard-delete theo đúng chiến lược lịch sử domain; soft-delete + unique bắt buộc `.HasFilter("\"deleted_date\" IS NULL")`; không phá workflow/work-item semantics khi chưa đánh giá impact. Tiền dùng `decimal` (cấm `float`/`double`); dữ liệu tiền/tồn kho/quyền/pháp lý phải bảo toàn invariant và báo Main giao `test-author`/`verifier` khi cần.

## 6. Audit, Logging, Và Lỗi Nghiệp Vụ
- Không dùng `catch { }` rỗng nuốt lỗi nghiệp vụ; bắt lỗi phải log đủ context qua `ILogger` và trả `Result.Failure(msg)` đúng pattern. Thay đổi trạng thái quan trọng phải truy vết được ai/khi nào/đối tượng nào.
- **Cấm**: business rule chỉ ở FE, bypass authz/service layer, sửa DB trực tiếp không qua migration, tự tạo thuật ngữ trái domain. Báo cáo rõ impacted scope và `Validation: not run - not requested` nếu chưa chạy test.

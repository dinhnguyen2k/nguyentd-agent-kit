# Correctness

- [ ] Code does what it's supposed to do
- [ ] Edge cases handled
- [ ] Error handling in place
- [ ] No obvious bugs

## Blast Radius Map (`B1..B5` - chỉ áp cho thay đổi `governed` / rủi ro cao)

- **B1 (Callers & Consumers)**: truy vết đủ nơi gọi (`find_references` / `cogain-fast inventory --mode callers`).
- **B2 (Database & Schema)**: kiểm tra `AutoFilter`, cột `NOT NULL`, unique filter soft-delete, snapshot (`cogain-fast pg-readonly`).
- **B3 (Cross-Service & Async)**: kiểm tra `.proto`/gRPC, MassTransit consumer, `[SnapshotReference]`, compensation (`cogain-fast check-parity`).
- **B4 (Frontend Cache & Bundle)**: kiểm tra query key prefix, route search schema, bundle boundary (`cogain-fast query-key-graph`, `arch-graph`).
- **B5 (Auth & Edit-Guard Parity)**: kiểm tra `[HasPermission]`, `ValidateCanEditAsync`, mọi nhánh ghi song hành (`cogain-fast api-probe`).

## Phép thử Trạng thái Hợp lệ (`Legitimate-State Test`)

- Phân tách rạch ròi **dữ liệu biên ngoài / dữ liệu cũ trong DB** (được phép xử lý lỗi tường minh bằng `Result.Failure` hoặc nhánh nullable có spec) với **bất biến nội bộ** (cấm che bug gốc bằng `?? ''`, `?.` hay `catch {}` rỗng).
- Nếu nguyên nhân gốc nằm ngoài `allowed_paths` của specialist: dừng phần liên quan và trả Main kèm `file:line`, không vá triệu chứng tại chỗ.
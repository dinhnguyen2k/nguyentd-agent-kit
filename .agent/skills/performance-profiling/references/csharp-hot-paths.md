# C# / EF Core Hot Paths (Cogain Reference)

Chỉ áp dụng tối ưu khi đo thấy nút cổ chai hoặc chạm vòng lặp/lô dữ liệu lớn; không micro-optimize CRUD thường làm khó đọc (`.agent/rules/solution-complexity.md`).
Quét tĩnh tự động bằng `cogain-fast scan-linq` (chỉ sửa trên dòng đang chạm).

| Mẫu cần tránh | Cách viết chuẩn Cogain | Lưu ý biên dịch / EF Core |
| --- | --- | --- |
| `query.CountAsync() > 0` / `list.Count() > 0` | `query.AnyAsync(ct)` / `list.Count > 0` | Không đổi `IQueryable` sang in-memory |
| `list.Where(...).FirstOrDefault()` | `list.FirstOrDefault(...)` | Giữ nguyên nullability & SQL translation |
| `ids.Distinct().ToList()` làm lookup `Contains` | `ids.ToHashSet()` (hoặc `ids.ToArray()` cho `ANY(...)` Postgres) | `Contains` trên `HashSet` là O(1) in-memory; `ToArray()` cho EF Core SQL |
| `repeatedField.ToList()` hoặc `[.. repeatedField]` chỉ để đọc | Trả thẳng `RepeatedField<T>` qua `IReadOnlyList<T>` (`OPINION.md`) | Zero-allocation cho Protobuf |
| Bọc `try/catch` + check `resp?.Success` lặp lại quanh gRPC unary | Dùng `GrpcLookupFetchHelpers.FetchResultAsync` (`references/backend.md §2`) | Không nuốt lỗi nghiệp vụ |
| `async` method không có `await` (`CS1998`) | Trả `Task.FromResult(...)` / `Task.CompletedTask` | Tránh state machine thừa |
| `string` nối liên tiếp trong vòng lặp lớn | `StringBuilder` hoặc `string.Join` | Tránh O(N^2) allocation |
| Gọi DB/gRPC theo từng dòng trong `foreach` | Batch preload `Where(x => ids.Contains(x.Id))` -> `ToDictionaryAsync` trước vòng lặp | Bắt buộc cho Excel import & snapshot |

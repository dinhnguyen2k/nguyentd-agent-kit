# Code Quality

- [ ] Clear naming
- [ ] DRY - no duplicate code
- [ ] SOLID principles followed
- [ ] Appropriate abstraction level
- [ ] Reuses existing repo helpers/components/hooks without introducing a parallel convention
- [ ] Respects Clean Architecture boundaries (`API -> Services -> Repositories -> Data`, `routes -> hooks -> services -> api-client`)
- [ ] No guessed symbols, multi-candidate shape fallbacks, silent catch blocks, or unverified defaults

## Quy tắc Bình luận Cảnh báo (3 nhánh)

1. **Bình luận kể lại điều code đã nói**: xóa khi chạm tới dòng đó.
2. **Bình luận cảnh báo bẫy ngầm / `WARNING` / `FIXME` / `HACK` / workaround**: chạy `cogain-fast why <file:line>` kiểm tra lý do tồn tại trước khi sửa hoặc xóa.
3. **Bình luận "vì sao" có giá trị lịch sử**: giữ nguyên và cập nhật đồng bộ nếu hành vi thay đổi.
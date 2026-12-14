# Điều Phối Nghiên Cứu Một Sóng (`X-Ray Single-Wave`)

Tra cứu đơn lẻ (1 khai báo, 1 tệp, 1 chữ ký) Main đọc trực tiếp qua `lsp`/`read_file`. Nghiên cứu chuyên sâu một chức năng hoặc kiến trúc vận hành theo 3 bước gọn dưới đây để đạt **100% độ phủ tệp mà không đốt vòng lặp khám phá của LLM**.

## 1. Bước 0 Tất Định (`< 120ms`, Chỉ Main Chạy 1 Lần)
- **Bài toán 1 chức năng / thực thể / luồng nghiệp vụ**: Main chạy `cogain-fast slice <Symbol|Route>` (ví dụ `cogain-fast slice SalesOrder`). Kết quả trả sẵn 4 `Disjoint Shards` (`backend_core`, `backend_excel`, `frontend`, `tests_and_migrations`), cảnh báo trùng lặp `Split-Brain`, `External Callers` đã lọc nhiễu, vi phạm `ast-ratchets`, `Orphan Query Keys`, `Ocelot CacheKeys` và lịch sử `git`/`ERRORS.md`.
- **Bài toán kiểm toán toàn kho mã (`>= 5` phân hệ)**: Main chạy `cogain-fast inventory --mode hotspots` và `--mode mechanisms`.
- Nếu cần đo PostgreSQL dev bằng `cogain-fast pg-readonly`: gộp tối đa **1 câu CTE duy nhất** cho mỗi DB; nếu báo `circuit-breaker` / mất kết nối TCP thì **dừng ngay**, không gọi lại `pg-readonly` trong phiên đó mà đối chiếu từ `EntityConfiguration` + `Migration`.

## 2. Chia Nhánh Rời Nhau Tuyệt Đối (`Disjoint Sharding`) & Trần 4 Lượt
- **Không chia subagent** khi tổng lát cắt `<= 8` tệp hoặc `<= 2,500` dòng: Main gom `read_file` song song đọc xong trong `1-2` lượt.
- **Chia `2-3` nhánh song song qua `invoke_subagent` ngay ở Lượt 2** khi lát cắt `> 2,500` dòng (hoặc tối đa `5` nhánh cho kiểm toán toàn kho):
  - Giao trọn từng `[SHARD]` từ output `cogain-fast slice` vào `assigned_files` của từng nhánh (`∀ i ≠ j: Shard_i ∩ Shard_j = ∅`), đính kèm sẵn tóm tắt lỗi tĩnh/callers của `slice` vào brief.
  - **Main CẤM tự mở đọc lại các tệp đã giao cho subagent** trong lúc chờ.
  - **4 kỷ luật bắt buộc của mỗi `researcher`**:
    1. **Không đọc lặp luật gốc**: CẤM mở đọc `AI_RULES.md`, `SKILL.md`, `deep.md`, `solution-complexity.md` hay gọi lại `slice`/`inventory`.
    2. **Trần `<= 4` lượt tool**: Gom `4-8` lệnh `read_file` song song mỗi lượt để đọc trọn `assigned_files` trong `2-3` lượt; tệp `> 800` dòng chia sẵn 2-3 khung `StartLine..EndLine` đọc song song ngay trong 1 lượt.
    3. **Không trôi phạm vi**: CẤM đọc lan sang phân hệ của shard khác hoặc sang module nghiệp vụ anh em không được giao; nếu cần xem 1 seam ở `BaseService`/`@shared`, chỉ đọc đúng khung dòng của hàm đó (`<= 120` dòng).
    4. **Chống nhiễu khi tìm kiếm**: Nếu buộc phải chạy `rg`, luôn kèm `-g '!*.Designer.cs' -g '!*ModelSnapshot.cs' -g '!*COPYRIGHT*' -g '!appsettings*.json'`.

## 3. Tổng Hợp & Phản Biện Nội Tuyến (Bỏ Vòng Lặp Pha 2 Tuần Tự Cho 1 Miền)
- Ngay khi các nhánh trả kết quả (1 sóng duy nhất), Main tự đối chiếu chéo giữa các shard + kết quả tĩnh của `cogain-fast slice`, áp bộ lọc chống over-engineering theo `.agent/rules/solution-complexity.md`:
  - Chỉ ra phần có thể **Eliminate** (cột/trạng thái lưu trùng, endpoint/hook chết, bản sao `Split-Brain`), **Reuse** (`BaseService`, `AggregateShape`, `@shared/*`) và **Replace** (kèm xóa code cũ).
  - Tách rõ yêu cầu thật cần làm ngay khỏi phần phòng xa giả định; dẫn `file:line`, bất biến bị vỡ, phản ví dụ và điều kiện đảo ngược kết luận.
- Chỉ mở thêm 1 subagent `Gap-Auditor` độc lập khi kiểm toán kiến trúc **toàn kho mã `>= 5` phân hệ** hoặc khi người dùng yêu cầu kiểm toán độc lập tường minh.

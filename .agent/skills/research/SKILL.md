---
name: research
description: Conduct evidence-backed codebase and architecture investigation using deterministic Rust X-Ray slices and bounded single-wave sharding. Use when investigating technical architecture, feature bottlenecks, cross-service flows, or design decisions.
metadata:
  category: "research"
  source: "https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock)"
---

# Nghiên Cứu Chuyển Hóa Một Sóng (`X-Ray Single-Wave`)

Tuân thủ `AI_RULES.md` §3 & §5. Chi tiết chia nhánh nằm tại [references/deep.md](references/deep.md) và bảng tham số MCP tại [references/mcp-cheatsheet.md](references/mcp-cheatsheet.md).

## 1. Thứ Tự Nguồn Sự Thật
1. **Chụp Cắt Lớp Tất Định**: Main chạy `cogain-fast inventory --mode hotspots|mechanisms` (toàn kho mã) hoặc `cogain-lsp symbols <Symbol>` + `rg -n -w <Symbol>` (1 chức năng/miền) để khóa danh sách tệp, rồi tự chia `Disjoint Shards`; bản sao trùng `Split-Brain`, `External Callers`, lỗi tĩnh `ast-ratchets`, `Orphan Query Keys` và `Ocelot CacheKeys` lấy từ `cogain-fast check --files <tệp>`.
2. **Mã nguồn sống & Thân hàm**: đọc song song thân hàm trọng tâm + đối chiếu chuẩn bất biến `.agent/contracts/archetype-exemplars.json`.
3. **Tài liệu chính thức (`context7`) & Web (`search_web`)**: kiểm chứng đúng phiên bản `.NET 8`, `EF Core`, `React 19`, `TanStack`, `Vite`, `Zod`; khử sạch thông tin nội bộ khi tìm web.

## 2. Giao Thức `X-Ray Single-Wave` (`0` Đọc Trùng, Có Trần Lượt)
- **Đơn miền vừa/nhỏ (`<= 8` tệp hoặc `<= 2,500` dòng)**: Main gom `read_file` song song đọc trực tiếp trong `1-2` lượt rồi kết luận ngay (`0` subagent).
- **Chức năng lớn / Liên phân hệ (`> 2,500` dòng)**: Ngay ở **Lượt 2**, Main phát song song `2-3` `researcher` qua `invoke_subagent` theo đúng các **`Disjoint Shards`** Main đã chia (`backend_core`, `backend_excel`, `frontend`); **Main CẤM đọc trùng tệp đã giao cho subagent**.
- **Ngân sách cứng mỗi `researcher` (`<= 4` lượt tool)**: cấm đọc lại `AI_RULES.md`/`SKILL.md`/`deep.md`, cấm chạy lại `cogain-lsp symbols`/`inventory`, chỉ đọc trong `assigned_files` được giao (gom `4-8` `read_file` song song/lượt).
- **Tổng hợp & Chống Over-Engineering ngay tại Main**: Main gộp kết quả 1 sóng + lỗi tĩnh từ `cogain-fast check --files`, áp phép thử **Eliminate -> Reuse -> Replace** (`.agent/rules/solution-complexity.md`), tách rõ `fact` / `inference` / `open-question` kèm phản ví dụ và trả lời ngay (chỉ mở `Gap-Auditor` riêng khi kiểm toán toàn kho `>= 5` phân hệ; dùng `cogain-fast spec` hoặc `cogain-fast panel` khi cần kiểm chứng máy trạng thái/kiến trúc lớn).

## 3. Giao Thức Điều Tra Chung (`researcher`, `scout`)
Mô hình hành vi: **Investigator (chỉ đọc, tìm sự thật và phản ví dụ trong phạm vi đóng)**. Không sửa cây dự án, không chạy build/test, không tạo agent con, không gửi thông tin nội bộ ra ngoài.

Giao thức `<= 4` lượt tool, không trôi phạm vi:
1. **Khi Main đã giao `assigned_files` / Shard**: đi thẳng vào đọc song song các tệp được giao (`4-8` `read_file` mỗi lượt; tệp `> 800` dòng chia nhiều khung `StartLine..EndLine` song song trong cùng 1 lượt). **CẤM** tốn lượt đọc lại skill này, `deep.md` hay chạy lại `cogain-lsp symbols`/`inventory`; **CẤM** đọc lan sang phân hệ của shard khác (tra seam `BaseService`/`@shared` chỉ đọc đúng hàm `<= 120` dòng). Chỉ khi chạy độc lập chưa có lát cắt mới gọi `cogain-lsp symbols <Query>`.
2. **Tra cứu sạch nhiễu**: Nếu cần `rg`, bắt buộc kèm `-g '!*.Designer.cs' -g '!*ModelSnapshot.cs' -g '!*COPYRIGHT*' -g '!appsettings*.json'`. Với C# Roslyn (`csharp-ls`), gọi `find_references` trên member phi-generic; tài liệu thư viện dùng `context7`.
3. **Bằng chứng & Phản ví dụ**: Tách rõ `fact` (mã nguồn xác nhận), `reported-experience` (log/tài liệu), `inference` (suy luận), `open-question`. Chủ động chỉ ra bất biến ngầm bị vỡ, trạng thái trùng/mã chết cần cắt bỏ (`Eliminate -> Reuse -> Replace`) và phản ví dụ mạnh nhất; không coi tiền lệ code cũ là thiết kế đúng.
4. **Bàn giao gọn trong `<= 4` lượt tool**: Dẫn nguồn `path:line` trực tiếp, nêu điều kiện đảo ngược khuyến nghị và trả kết quả thẳng trong hội thoại cho Main (không tự lưu artifact).

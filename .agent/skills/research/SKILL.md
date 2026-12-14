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
1. **Chụp Cắt Lớp Tất Định (`< 120ms`)**: Main chạy **1 lệnh** `cogain-fast slice <target>` (cho 1 chức năng/miền) hoặc `cogain-fast inventory --mode hotspots|mechanisms` (cho toàn kho mã) để khóa đủ 100% tệp theo `Disjoint Shards`, bản sao trùng `Split-Brain`, `External Callers`, lỗi tĩnh `ast-ratchets`, `Orphan Query Keys` và `Ocelot CacheKeys`.
2. **Mã nguồn sống & Thân hàm**: đọc song song thân hàm trọng tâm + đối chiếu chuẩn bất biến `.agent/contracts/archetype-exemplars.json`.
3. **Tài liệu chính thức (`context7`) & Web (`search_web`)**: kiểm chứng đúng phiên bản `.NET 8`, `EF Core`, `React 19`, `TanStack`, `Vite`, `Zod`; khử sạch thông tin nội bộ khi tìm web.

## 2. Giao Thức `X-Ray Single-Wave` (`0` Đọc Trùng, Có Trần Lượt)
- **Đơn miền vừa/nhỏ (`<= 8` tệp hoặc `<= 2,500` dòng)**: Main gom `read_file` song song đọc trực tiếp trong `1-2` lượt rồi kết luận ngay (`0` subagent).
- **Chức năng lớn / Liên phân hệ (`> 2,500` dòng)**: Ngay ở **Lượt 2**, Main phát song song `2-3` `researcher` qua `invoke_subagent` theo đúng các **`Disjoint Shards`** của `cogain-fast slice` (`backend_core`, `backend_excel`, `frontend`); **Main CẤM đọc trùng tệp đã giao cho subagent**.
- **Ngân sách cứng mỗi `researcher` (`<= 4` lượt tool)**: cấm đọc lại `AI_RULES.md`/`SKILL.md`/`deep.md`, cấm chạy lại `slice`/`inventory`, chỉ đọc trong `assigned_files` được giao (gom `4-8` `read_file` song song/lượt).
- **Tổng hợp & Chống Over-Engineering ngay tại Main**: Main gộp kết quả 1 sóng + lỗi tĩnh từ `slice`, áp phép thử **Eliminate -> Reuse -> Replace** (`.agent/rules/solution-complexity.md`), tách rõ `fact` / `inference` / `open-question` kèm phản ví dụ và trả lời ngay (chỉ mở `Gap-Auditor` riêng khi kiểm toán toàn kho `>= 5` phân hệ; dùng `cogain-fast spec` hoặc `cogain-fast panel` khi cần kiểm chứng máy trạng thái/kiến trúc lớn).

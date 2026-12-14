---
name: research
description: Conduct deep 2-phase exhaustive research. Use when investigating technical architecture, codebase inventories, cross-service flows, or design decisions with full recall and independent gap auditing.
metadata:
  category: "research"
  source: "https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock)"
---

# Nghiên cứu Sâu Vét Cạn 2 Pha (`DEEP`)

Tuân thủ `AI_RULES.md` §3 & §5. Chi tiết điều phối & chia nhánh nằm tại [references/deep.md](references/deep.md) và bảng tham số MCP tại [references/mcp-cheatsheet.md](references/mcp-cheatsheet.md).

## 1. Thứ Tự Nguồn Sự Thật
1. **Kiểm kê Định lượng Toàn cục (`cogain-fast inventory`)**: chạy `cogain-fast inventory` (`--mode hotspots|mechanisms|git-author|callers|candidates|health`) trước khi đào sâu; cấm chỉ nhìn commit/ADR gần nhất.
2. **Mã nguồn sống & Thân hàm**: dùng `lsp` + `.agent/contracts/archetype-exemplars.json` + đọc xuyên thân hàm caller/callee (giao dịch, `Saga`, `Snapshot`, auth, cache).
3. **Tài liệu chính thức (`context7`) & Thực chiến (`search_web`)**: kiểm chứng phiên bản `.NET 8`, `EF Core`, `React 19`, `TanStack`, `Vite`, `Zod` trước khi tìm web chung.

## 2. Quy Trình 3 Nhịp & Kỷ Luật
- **Bước 0**: Chạy `cogain-fast inventory` khóa khung kiểm kê 100%.
- **Pha 1**: `1-2` nhánh `researcher` (đơn miền) đến `6` nhánh trực giao (liên phân hệ), giữ model mạnh phiên chính, đọc hết 100% đầu ra `truncated`, nộp **Sổ Kiểm kê Không Mất Mát**.
- **Pha 2**: `1` nhánh `Gap-Auditor` độc lập đối chiếu **2 trục** trước khi trả lời: (a) kiểm phần thiếu & độ chính xác so với Bước 0 + mã nguồn sống; (b) với nghiên cứu có đề xuất thiết kế/triển khai, kiểm phần thừa & chống over-engineering theo `.agent/rules/solution-complexity.md` (tái sử dụng `@shared`/`BaseService`, gộp tệp/abstraction dùng 1 lần, cắt phạm vi giả định thừa).
- Ghi rõ `fact`, `reported-experience`, `inference`, `open-question` và điều kiện đảo ngược kết luận; khoảng trống lặp `>= 2` lần ghi `.agent/reports/agent-friction.jsonl`.
- Dùng `cogain-fast spec check|graph <spec.tla>` khi cần kiểm chứng bất biến máy trạng thái, đồng thời hoặc luồng bù trừ bằng TLC; dùng `cogain-fast panel` (mặc định 1 lượt `--no-tools` kèm lát cắt mã nguồn; bật `--allow-read-tools` để cho phản biện tự gọi `ast_grep`, `cogain-lsp`, `cogain-fast`, `git diff` dưới guard R4/R5) khi cần phản biện chéo hãng cho quyết định kiến trúc lớn.

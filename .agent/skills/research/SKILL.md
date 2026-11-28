---
name: research
description: Conduct deep 2-phase exhaustive research for technical architecture, codebase inventories, cross-service flows, and design decisions. Always prioritizes full recall, structural inventory, deep implementation reading, and independent gap auditing.
metadata:
  category: "research"
  source: "https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock)"
---

# Nghiên cứu Sâu Vét Cạn 2 Pha (`DEEP`)

Tuân thủ `AI_RULES.md` §3 & §5. Tra cứu một chữ ký hàm hay tùy chọn API đơn lẻ trong lúc đang viết mã chỉ là thao tác công cụ thông thường (`lsp`, `context7`, `read_file`). Khi đã mở **Nghiên cứu (`research` / `researcher`)**, toàn hệ thống vận hành theo **một chuẩn Nghiên cứu Sâu Vét Cạn 2 Pha (`DEEP`) duy nhất**, không chia nhánh nông/cắt ngang.

## 1. Thứ tự ưu tiên nguồn sự thật

1. **Bản đồ Kiểm kê Định lượng Toàn cục (`code-inventory.mjs`)**: luôn chạy `node .agent/scripts/code-inventory.mjs` (`--mode hotspots`, `--mode mechanisms`, `--mode git-author`, `--mode callers`) trước khi đào sâu để khóa danh mục khách quan toàn kho mã (bao gồm cả `.agent/`, `.planning/`, `docs/`). Cấm chỉ đọc `docs/adr/` hoặc commit gần nhất rồi kết luận toàn cục (`Anti-Recency & Anti-ADR Bias`).
2. **Đồ thị mã nguồn sống & Thân hàm thực tế**: dùng `lsp` (`find_definition`, `find_references`, `find_implementation`, `get_incoming_calls`, `get_diagnostics`) + `.agent/contracts/archetype-exemplars.json` + **đọc xuyên thân hàm cài đặt và chuỗi caller/callee**, đặc biệt tại giao dịch DB, bù trừ liên dịch vụ (`Saga`), `Snapshot`, phân quyền và bộ nhớ đệm.
3. **Tài liệu chính thức của thư viện/framework**: dùng MCP `context7` (`resolve-library-id`, `query-docs`) cho đúng phiên bản `.NET 8`, `EF Core`, `React 19`, `TanStack`, `Vite`, `Zod` trước khi tìm web chung.
4. **Thực chiến & Phản chứng bên ngoài**: dùng `search_web` đã khử riêng tư khi cần đánh đổi vận hành, giới hạn sản xuất hoặc phản ví dụ.

## 2. Quy trình 3 Nhịp Cốt Lõi (Chi tiết tại [references/deep.md](references/deep.md))

| Nhịp | Vai trò & Quy mô | Quy tắc bắt buộc |
| --- | --- | --- |
| **Bước 0: Kiểm kê định lượng** | Main chạy `code-inventory.mjs` | Khóa danh sách các tệp lõi lớn nhất, 5 trục kiến trúc xuyên phân hệ và lịch sử/caller đầy đủ để làm khung đối chiếu 100%. |
| **Pha 1: Đào sâu vét cạn** | `1-2` nhánh `researcher` (một miền) đến `6` nhánh trực giao 2 chiều (liên phân hệ / toàn kho) | Giữ model mạnh của phiên chính. Chia nhánh theo **Phân hệ vật lý x Cơ chế xuyên tầng**. Đọc xuyên thân hàm, đọc hết 100% đầu ra bị `truncated`, nộp **Sổ Kiểm kê Không Mất Mát** (không trần 220 từ, không giới hạn 5 mục). |
| **Pha 2: Kiểm toán phần khuyết** | 1 nhánh `Gap-Auditor` độc lập chạy sau (giữ model mạnh) | Cầm Bản nháp Tổng hợp + kết quả Bước 0 đối chiếu ngược với cây mã nguồn để vạch ra mọi hệ thống lõi, vòng đời, luồng bù trừ hoặc nhánh biên bị thiếu trước khi bàn giao. |

Tài liệu tham chiếu:
- Hướng dẫn triển khai 2 Pha: [references/deep.md](references/deep.md)
- Bảng chữ ký tham số MCP dùng ngay: [references/mcp-cheatsheet.md](references/mcp-cheatsheet.md)
- Trên Antigravity (`agy`), Main điều phối qua `swarm` (`action: "add"`, **kế thừa model mạnh của phiên chính**, đặt tiền tố tên mới theo đợt như `res1`, `res2`, `gap1`, yêu cầu đọc `.agents/agents/researcher.md` và báo `@coordinator [done]`), hoặc `invoke_subagent` (`Model: "inherit"`) khi chỉ chạy 1 nhánh.

## 3. Kỷ luật Chống Bỏ Sót & Bàn giao

1. **Cấm dừng sớm**: Không áp dụng cơ chế dừng sớm khi mới thấy vài mẫu bề nổi; chỉ kết thúc Pha 1 khi đã phủ kín 100% khung kiểm kê Bước 0 và giải thích rõ mọi luồng liên quan.
2. **Cấm đọc lướt bản cắt đoạn (`No-Truncation Rule`)**: Khi bất kỳ lệnh/công cụ nào báo `truncated`, bắt buộc đọc hết tệp đầu ra đầy đủ hoặc chuyển hướng ra `/tmp/` / `.agent/scratch/` rồi đọc trọn vẹn trước khi kết luận.
3. **Sổ Kiểm kê Không Mất Mát (`Zero-Loss Inventory`)**: Mọi hệ thống lõi, vòng đời hoặc cơ chế phát hiện được trong phạm vi đều phải có mặt trong danh mục kiểm kê kèm nguồn trực tiếp (`tệp:dòng` hoặc `SHA`), không tự ý gạt bỏ để rút ngắn báo cáo.
4. **Chống dao động (`Hysteresis`)**: Cấm đổi phương án khi không có bằng chứng ngoại sinh mới (`file:line`, chẩn đoán tĩnh, đặc tả gốc).
5. **Ghi bằng chứng**: Phân biệt rõ `fact`, `reported-experience`, `inference`, `open-question`; nêu giới hạn và điều kiện đảo ngược kết luận. `researcher` trả kết quả cho Main, chỉ lưu artifact tại `.agent/artifacts/` khi user yêu cầu.
6. Khi cùng một khoảng trống tri thức lặp lại `>= 2` lần, ghi nhận vào `.agent/reports/agent-friction.jsonl` để kết tinh ở phiên `/upgrade-agent`.

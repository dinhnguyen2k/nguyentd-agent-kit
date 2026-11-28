---
name: research
description: Investigate technical questions, system inventories, or cross-service architectures with adaptive Convergent or Exhaustive evidence. Use for API behavior, system audits, contribution/architecture mapping, or complex production trade-offs.
metadata:
  category: "research"
  source: "https://github.com/mattpocock/skills (MIT License, Copyright (c) 2026 Matt Pocock)"
---

# Nghiên cứu Thích ứng: Hội tụ (`CONVERGENT`) & Vét cạn (`EXHAUSTIVE`)

Tuân thủ `AI_RULES.md` §3 & §5. Không dùng một mẫu "dừng sớm" cứng nhắc cho mọi bài toán: chọn đúng chế độ theo mục đích thực tế của câu hỏi.

## 1. Hai Chế Độ Vận Hành (`CONVERGENT` vs `EXHAUSTIVE`)

| Chế độ | Kích hoạt khi | Nguyên tắc cốt lõi |
| --- | --- | --- |
| **`CONVERGENT`** (`MICRO`, `LOOKUP`, `FOCUSED`) | Cần tra 1 dữ kiện API/phiên bản, hoặc giải quyết 1 quyết định kỹ thuật cục bộ hẹp (`<= 3` câu hỏi trong một miền). | Tìm đủ bằng chứng tin cậy để chốt phương án tối ưu; tự động mở rộng khi chạm giao dịch/bù trừ/cache/phân quyền ẩn. |
| **`EXHAUSTIVE`** (`DEEP-EXHAUSTIVE`, `DEEP-DECISION`) | Khảo sát kiến trúc/hệ thống, tổng hợp đóng góp, phân tích tính năng mới liên phân hệ, rà soát rủi ro toàn diện hoặc điều tra lỗi phức tạp. | **Ưu tiên độ phủ 100% (`Recall`)**. TẮT cổng dừng sớm. Bắt buộc kiểm kê định lượng Bước 0, chia nhánh 2 chiều, đọc hết bản cắt đoạn và chạy Pha 2 Kiểm toán Phần khuyết (`Gap-Auditor`). |

## 2. Thứ tự ưu tiên nguồn sự thật

1. **Bản đồ Định lượng Toàn cục (`code-inventory.mjs`)**: Với `EXHAUSTIVE`, luôn chạy `node .agent/scripts/code-inventory.mjs` (`--mode hotspots`, `--mode mechanisms`, `--mode git-author`, `--mode callers`) trước khi chia nhánh để khóa khung kiểm kê khách quan (gồm cả `.agent/`, `.planning/`, `docs/`). Cấm chỉ đọc `docs/adr/` hoặc commit gần nhất rồi kết luận toàn cục (`Anti-Recency & Anti-ADR Bias`).
2. **Đồ thị mã nguồn sống & Mẫu chuẩn nội bộ**: dùng `lsp` (`find_definition`, `find_references`, `find_implementation`, `get_incoming_calls`, `get_diagnostics`) + `.agent/contracts/archetype-exemplars.json` + đọc xuyên thân hàm thực tế tại các điểm chạm nhạy cảm.
3. **Tài liệu chính thức của thư viện/framework**: dùng MCP `context7` (`resolve-library-id`, `query-docs`) cho đúng phiên bản `.NET 8`, `EF Core`, `React 19`, `TanStack`, `Vite`, `Zod` trước khi tìm web chung.
4. **Thực chiến & Phản chứng bên ngoài**: dùng `search_web` đã khử riêng tư khi cần đánh đổi vận hành, giới hạn sản xuất hoặc phản ví dụ.

## 3. Chọn cấp độ nghiên cứu

| Cấp độ | Dùng khi | Quy tắc thực thi |
| --- | --- | --- |
| `MICRO` | Phát sinh lệch chữ ký/type, tác dụng phụ ẩn hoặc điểm nghẽn khi đang làm việc | Tra cứu `lsp`/`context7`/source đến khi chứng minh rõ nguyên nhân gốc và tác dụng phụ; nếu chạm giao dịch/bù trừ/cache/phân quyền hoặc chuỗi liên dịch vụ, đọc xuyên thân hàm và caller thay vì dừng ở bước 3. |
| `LOOKUP` | Một dữ kiện cụ thể, tùy chọn API, cú pháp, phiên bản hoặc trạng thái hiện tại | Main tự tra: 1 câu hỏi; tối đa 3 kết quả tìm kiếm; mở 1 nguồn chính + 1 nguồn xác nhận. |
| `FOCUSED` | Một quyết định kỹ thuật cục bộ có tối đa 3 câu hỏi ảnh hưởng đến lựa chọn | Dùng `1-2` `researcher` độc lập, tối đa 12 nguồn liên quan; tự động nâng cấp lên `DEEP` nếu lộ luồng liên dịch vụ, giao dịch bù trừ hoặc `> 3` thành phần phụ thuộc lẫn nhau. |
| `DEEP` | Khảo sát hệ thống/đóng góp, bài toán kiến trúc/liên phân hệ, thiết kế tính năng lớn hoặc lỗi phức tạp | Vận hành **2 Pha** theo [references/deep.md](references/deep.md): Pha 1 chia tối đa **6 nhánh trực giao 2 chiều** (Module x Cơ chế xuyên tầng), gỡ bỏ trần 220 từ khi ở chế độ `EXHAUSTIVE`; Pha 2 chạy **1 nhánh `Gap-Auditor` độc lập** đối chiếu bản nháp với mã nguồn để vạch toàn bộ phần khuyết. |

Chi tiết cấp độ và công cụ:
- `LOOKUP`: [references/lookup.md](references/lookup.md)
- `FOCUSED`: [references/focused.md](references/focused.md)
- `DEEP`: [references/deep.md](references/deep.md)
- Bảng chữ ký tham số MCP dùng ngay: [references/mcp-cheatsheet.md](references/mcp-cheatsheet.md)
- Trên Antigravity (`agy`), với `DEEP` / `EXHAUSTIVE` hoặc `Gap-Auditor`, Main điều phối qua `swarm` (`action: "add"`, **kế thừa model mạnh của phiên chính**, đặt tiền tố tên mới theo đợt như `res1`, `res2`, `gap1`, yêu cầu đọc `.agents/agents/researcher.md` và báo `@coordinator [done]`); chỉ ghim `model: "gemini-4-hydrogen-high"` cho tác vụ quét sơ bộ đơn giản.

## 4. Quy tắc Chống Bỏ Sót & Bàn giao

1. **Cấm đọc lướt bản cắt đoạn (`No-Truncation Rule`)**: Khi bất kỳ lệnh/công cụ nào báo `truncated`, bắt buộc đọc hết tệp đầu ra đầy đủ hoặc chuyển hướng ra `/tmp/` / `.agent/scratch/` rồi đọc hết (hoặc chia khoảng thời gian/thư mục nhỏ hơn) trước khi kết luận.
2. **Sổ Kiểm kê Không Mất Mát (`Zero-Loss Inventory`)**: Trong `EXHAUSTIVE`, mọi hệ thống lõi, vòng đời hoặc cơ chế phát hiện được trong phạm vi đều phải có mặt trong danh mục kiểm kê kèm nguồn trực tiếp (`tệp:dòng` hoặc `SHA`), không tự ý gạt bỏ để rút ngắn báo cáo.
3. **Cổng dừng (`Zero-Marginal-Evidence`)**: CHỈ áp dụng cho `CONVERGENT`; **TẮT hoàn toàn trong `EXHAUSTIVE`** (chỉ dừng khi phủ kín 100% Bản đồ Kiểm kê Bước 0 và hoàn tất Pha 2 `Gap-Audit`).
4. **Chống dao động (`Hysteresis`)**: Cấm đổi phương án khi không có bằng chứng ngoại sinh mới (`file:line`, chẩn đoán tĩnh, đặc tả gốc).
5. **Ghi bằng chứng**: Phân biệt rõ `fact`, `reported-experience`, `inference`, `open-question`; nêu giới hạn và điều kiện đảo ngược kết luận. `researcher` trả kết quả cho Main, chỉ lưu artifact tại `.agent/artifacts/` khi user yêu cầu.
6. Khi cùng một khoảng trống tri thức lặp lại `>= 2` lần, ghi nhận vào `.agent/reports/agent-friction.jsonl` để kết tinh ở phiên `/upgrade-agent`.

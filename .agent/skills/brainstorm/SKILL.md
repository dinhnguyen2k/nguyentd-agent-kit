---
name: brainstorm
description: "Nghiên cứu và phản biện nhiều phương án bằng hiện trạng hệ thống, nguồn chính thức và case thực chiến. Use for evidence-backed ideation or architecture decisions, not implementation."
---

# /brainstorm - Evidence-Backed Exploration

$ARGUMENTS

Chọn phương án phù hợp nhất với bối cảnh thật, không biến code hiện tại hoặc suy luận nội bộ thành best practice.
`AI_RULES.md` và quyền hiện tại vẫn có ưu tiên cao hơn skill.

## Workflow

### 1. Establish context

- Đọc source, test và doc gần nhất để xác định current behavior, constraint, invariant và boundary.
- Source hiện tại chỉ chứng minh hệ thống **đang làm gì**, không chứng minh cách đó đúng hoặc tối ưu.
- Xác định các claim cần kiểm chứng về correctness, security, performance, operability, scalability, maintainability và user impact.

### 2. Research Gate

- Với câu hỏi cần so sánh nguồn, xử lý bằng chứng mâu thuẫn hoặc tìm phản ví dụ, Main gửi câu hỏi có phạm vi rõ ràng cho `researcher` sẵn có và tái dùng kết quả có dẫn chứng; Main giữ quyết định và kiểm tra bằng chứng then chốt. Dữ kiện đơn giản Main tự tra; nếu không có Researcher phù hợp hoặc không thể đọc nguồn an toàn, nêu rõ giới hạn.
- Trước khi tạo option, nạp và dùng `.agent/skills/research/SKILL.md`; không bỏ qua gate khi delegation không khả dụng.
- Mặc định dùng `mode: FOCUSED` cho bài toán đơn miền hẹp (đọc `.agent/skills/research/references/focused.md`).
- Tự động nâng cấp lên `mode: DEEP` (`DEEP-DECISION` hoặc `DEEP-EXHAUSTIVE` có kiểm kê `code-inventory.mjs` và Pha 2 `Gap-Audit`) ngay khi bài toán chạm kiến trúc liên dịch vụ, giao dịch phân tán/`Saga`/bù trừ, hiệu năng quy mô lớn hoặc thiết kế phân hệ mới; bỏ trần nguồn cứng khi các phương án còn điểm mâu thuẫn chưa giải quyết.
- Before browsing, prepare one in-memory research brief with one decision, relevant constraints, and explicit exclusions.
- Analysis returns an answer with citations; do not persist the brief, evidence ledger, or options automatically, including when the research skill suggests an artifact.
- If the request reduces to one isolated factual question, stop the brainstorm flow and route it to `mode: LOOKUP`.
- Với trade-off thực tế, yêu cầu cả primary evidence và case từ blog/talk/GitHub của practitioner trực tiếp xây dựng hoặc vận hành hệ thống tương tự.
- Dùng web để kiểm tra thông tin hiện hành, tìm counterexample và phân biệt `fact`, `reported experience`, `inference`, `open question`.
- Chỉ đọc [evidence-review.md](references/evidence-review.md) khi rủi ro cao, nguồn mâu thuẫn, credibility ảnh hưởng kết luận hoặc user yêu cầu nghiên cứu sâu.

### 3. Options and critique

- Tạo 2-3 option khác nhau thực chất; không ép đủ ba.
- Mỗi option phải có evidence ủng hộ/phản bác, context fit, Pros, Cons, Risks/Mitigations, Effort và Confidence.
- Phản biện failure mode; security/performance/scale; maintainability/observability/migration/rollback; user/developer experience; và nguy cơ cargo cult từ case khác bối cảnh.

### 4. Synthesis

- Trả lời trong chat với citation và bảng so sánh: Fit, Evidence strength, Risks, Reversibility, Effort và Confidence.
- Chỉ khi user yêu cầu lưu nghiên cứu, ghi một artifact tại `.agent/artifacts/` chứa research, citation, evidence matrix, option analysis và recommendation độc nhất.
Không ghi vào `reports/artifacts`, không tự tạo PLAN, implementation_plan, walkthrough hoặc handoff lặp lại.
Nếu đã lưu theo yêu cầu, chat chỉ tóm tắt và dẫn tới artifact, không chép lại toàn bộ.
- Chọn một recommendation theo correctness, simplicity, robustness, maintainability.
- Nêu lý do thắng, điều kiện làm kết luận thay đổi và phần cần benchmark/POC.
- Hỏi user chọn option trước khi triển khai.

## Boundaries

- Không viết implementation code.
- Không dùng authority hoặc consensus giả để lấp evidence gap.
- Chỉ route `/orchestrate` khi user yêu cầu triển khai và đã chọn option.
- Giữ execution brief trong handoff, không tạo file mới nếu không cần resume.
Single-slice chỉ dùng compact contract/checkpoint khi cần handoff/resume; multi-slice dùng `00-OVERVIEW.md` và canonical `TASK-*.md` theo `/plan`.
Governed manifest được derive từ TASK metadata, không viết tay.
Packet dẫn tới contract snapshot identity và supersession; chỉ coordinator cập nhật overview lifecycle, overview không chép acceptance từ TASK.
- Không tự lưu analysis; artifact được yêu cầu giữ nội dung độc nhất, chat chỉ tóm tắt và dẫn nguồn.

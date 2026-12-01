---
name: frontend-design
description: "Thiết kế Frontend theo quy trình orchestration: concept -> UI spec -> build -> audit."
---

# /frontend-design - Orchestrated Frontend Design System

$ARGUMENTS

---

## Quyền và artifact ownership

- Inspect/proposal chỉ trả design direction và evidence/citation trong câu trả lời; không ghi UI spec hoặc report nếu chưa có quyền ghi riêng.
- Khi user yêu cầu UI spec, giữ `UI-SPEC-<slug>.md` hoặc cập nhật spec hiện có như tài liệu thiết kế sản phẩm độc nhất, không dùng nó để sao chép acceptance của TASK.
- Single-slice chỉ cần compact contract/checkpoint khi cần handoff/resume.
- Multi-slice dùng `.agent/planning/<slug>/00-OVERVIEW.md` và `TASK-*.md` theo `/plan`; scope/acceptance chỉ chỉnh trong TASK canonical.
- Lane governed derive manifest từ metadata TASK bằng parser `bash .agent/scripts/cogain-fast.sh task-contract` (`.agent/tools/cogain-fast/src/contracts.rs`); không sửa tay manifest hoặc tạo PLAN/implementation_plan/walkthrough/handoff trùng lặp.
- Packet handoff trỏ TASK, contract_version, lifecycle_ref và source_snapshot hiện hành; tôn trọng superseded_by, chỉ coordinator cập nhật lifecycle/overview.
- Evidence gate/CI đã ghi là bất biến; thay đổi contract cần snapshot/version mới, không viết lại evidence cũ.

## 🟢 PHASE 1: Context & Design Discovery
**Execution role**: `frontend-specialist`
**Mission**: Chốt bối cảnh trước khi vẽ UI.
- Chốt brief theo bảy điểm nhiệm vụ trong `decision-trees.md` cho màn mới hoặc redesign; Explore là phương pháp nghiên cứu, Operate là mục tiêu sử dụng.
- Đọc UI hiện tại như bằng chứng/baseline khi redesign, không coi khác biệt với màn cũ là lỗi mặc định.
- Rà conventions/runtime của repo (`React + Vite + TanStack + Tailwind + Radix`).
- Với redesign hoặc yêu cầu nâng cấp/tối ưu UX, nghiên cứu từng câu hỏi được ghi trong brief/spec yêu cầu; đọc `enterprise-ux-research.md` làm phương pháp và ghi nguồn trực tiếp, điều kiện, giới hạn, phản chứng trong câu trả lời/spec. Không ghi task nghiên cứu vào `.agent/` khi triển khai feature ứng dụng. Chỉ so sánh hai workflow khi quyết định còn mở; sửa UI cục bộ không cần ceremony nghiên cứu.
- Chốt hướng và rủi ro liên quan (accessibility/performance/maintainability) theo tác vụ; không hỏi sở thích theo mẫu hoặc áp heuristic chưa xác nhận như chuẩn.

## 🟡 PHASE 2: Design Blueprint (UI Spec)
**Execution role**: `frontend-specialist` + `integration role`
**Mission**: Tạo blueprint có thể triển khai.
- Output: blueprint trong câu trả lời; chỉ ghi `UI-SPEC-<slug>.md` (hoặc cập nhật spec liên quan nếu đã tồn tại) khi user yêu cầu lưu.
- Bắt buộc nêu (dùng `ui-ux` MCP hoặc `cogain-fast ui` kiểm palette và chiều ngang trước khi viết TSX):
  1. Mục tiêu người dùng, phân cấp thông tin và thiết kế tối ưu tiện ích (không copy mù quáng UX debt của màn cũ)
  2. Component map (`@shared/ui` / `@shared/components` vs app-local) + khóa semantic tokens của app đích
  3. Horizontal viewport budget (theo `zoomPercent`, sidebar 2 cấp, `ActionStack`) + State/data flow (`loading/fetching/empty/error/locked`)
  4. Accessibility & performance checkpoints
- Chốt blueprint đủ để triển khai. Chỉ hỏi user xác nhận khi còn quyết định mở có hệ quả đáng kể đến workflow, nghiệp vụ trải nghiệm hoặc phạm vi; không đặt gate xác nhận vô điều kiện trước mọi implementation.

## 🔵 PHASE 3: Implementation (Frontend Build)
**Execution role**: `frontend-specialist`
**Mission**: Build UI theo blueprint với thay đổi nhỏ và an toàn.
- Ưu tiên tái sử dụng pattern/component đang có trong repo.
- Không introduce framework pattern lệch stack (Next-only patterns, RSC, v.v.).
- **DO NOT RUN lint, typecheck, route generation, build, browser checks, or tests
  automatically. ON-DEMAND ONLY:** the user must explicitly request the validation
  action by name. Otherwise hand off `Validation: not run - not requested`.

## 🔴 PHASE 4: Quality Audit & Handoff
**Execution role**: `verification role`
**Mission**: Đóng quality gate trước khi bàn giao.
- Audit 4 trục:
  1. Visual consistency (design tokens, spacing, typography)
  2. Accessibility (focus, labels, keyboard flow, color contrast)
  3. Responsiveness (mobile/tablet/desktop)
  4. Performance (render hotspots, unnecessary re-renders)
- Output trong câu trả lời hoặc checkpoint canonical đã được cấp quyền, không tạo `walkthrough.md`:
  - Mục tiêu đã đạt
  - File changed
  - Trạng thái validation và command evidence nếu đã chạy
  - Residual risks

## 🟣 PHASE 5: Orchestrate Mode (Optional)
**Execution role**: `integration role`
**Trigger**: Khi user yêu cầu `orchestrate`, `swarm`, hoặc cần parallel execution.
- Chia việc theo nhóm độc lập để tránh đụng file:
  1. `frontend-specialist`: UI implementation
  2. `verification role`: a11y/perf/review
  3. `testing role` (hoặc workflow `/test`): regression checks
- Gắn evidence vào TASK/checkpoint hiện có; chỉ coordinator cập nhật overview state.
  A workflow, orchestration tier, or verification role cannot
  grant frontend validation permission on the user's behalf.
- Nếu task vượt frontend scope (đụng API/contract), chuyển sang `/orchestrate` tổng với `backend-specialist`.

---

## Output Format

```markdown
[OK] Frontend Design Completed

### Artifacts
- UI Spec: {path nếu được yêu cầu lưu, nếu không: nội dung trong câu trả lời}
- Contract/checkpoint: {ref nếu cần handoff/resume}

### Validation
- Status: {not run - not requested/pass/fail}
- Evidence: {command/result nếu đã chạy}

### Residual Risks
- {if any}
```

---

## Failure Gates (Block Completion)

- Không có blueprint đủ yêu cầu; chỉ bắt buộc file UI spec khi user yêu cầu lưu.
- Claim `verified` nhưng không có command evidence.
- Thiết kế đi lệch conventions runtime của repo.

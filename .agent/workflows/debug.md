---
name: debug
description: Gặp lỗi khó sửa? Để AI soi log và sửa giúp bạn theo quy trình chuyên nghiệp.
---

# /debug - Action-Oriented Debugging Workflow

$ARGUMENTS

## Permission & Artifact Boundary

- Phân tích lỗi là read-only: trả lời kèm log/source `file:line`, không sửa code, thêm instrumentation hay ghi file nếu chưa được user cấp quyền rõ.
- **Khớp `AI_RULES.md` §2 (dòng 21)**: Mặc định điều tra bằng bằng chứng hiện có (stack trace, log, mô tả lỗi user cung cấp) và trace code path tĩnh. **CẤM tự khởi động app hoặc chạy test để reproduce bug** trừ khi người dùng yêu cầu đích danh lệnh và phạm vi đó; riêng sau khi đã sửa code, được phép chạy build/typecheck hẹp để kiểm chứng biên dịch.
- Khi được yêu cầu sửa, single-slice chỉ cần compact contract/checkpoint nếu handoff/resume cần nó.
  Multi-slice dùng `.agent/planning/{task-slug}/00-OVERVIEW.md` và `TASK-*.md`; scope/acceptance chỉ editable trong TASK, coordinator sở hữu lifecycle/index/blocker/link evidence trong overview.
- Governed manifest được sinh từ `task-contract` metadata qua `cogain-fast task-contract`, không nhập tay bản sao.
  Packet mang contract version/hash và source snapshot identity; contract đổi thì phát packet mới và supersede packet cũ.
- Không tạo PLAN/implementation_plan/walkthrough/handoff lặp nội dung.
  Research chỉ persist khi user yêu cầu, tại `.agent/artifacts`, không ghi mới vào reports/artifacts.

---

## 🟢 PHASE 1: Forensic Discovery & RCA (The "Crime Scene")

**Công cụ**: `cogain-fast why` / `cogain-fast append-error` / `cogain-fast inventory`
**Mission**: Isolate the exact point of failure and formulate a hypothesis from existing evidence and static code-path tracing.

- **Action**: Read the Stack Trace or Terminal Logs. Trace **toàn trình chuỗi gọi, ranh giới giao dịch/bù trừ/retry, bộ nhớ đệm và sự kiện bất đồng bộ** từ đầu đến cuối thay vì dừng ngay ở dòng báo lỗi đầu tiên (`file:line`).
- **Action**: Quét nhanh các hàm/dịch vụ anh em dùng cùng mẫu trong phân hệ (`rg` hoặc `cogain-fast inventory --mode callers --symbol <Tên>`) để phát hiện luôn các điểm khác mắc cùng một lỗi gốc.
- **Action**: Use "The 5 Whys" to form a hypothesis about the root cause.
- **Why & Error Log Lookup**: Với lỗi hồi quy hoặc workaround lạ, chạy `cogain-fast why <file:line>` để truy xuất lịch sử thay đổi và tra cứu `.planning/errors/ERRORS.md` bằng `cogain-fast append-error search --query "<từ khóa>"`.

## 🟡 PHASE 2: Strategic Instrumentation (If needed)

**Công cụ**: `cogain-fast why` / `cogain-fast append-error` / `cogain-fast inventory`
**Mission**: Gather more evidence if the root cause is unclear.

- **Action**: Suggest strategic debug logging or inspection points.
- **Action**: Chỉ thêm instrumentation khi có quyền sửa và **chỉ khởi động app / chạy test để reproduce khi user yêu cầu đích danh** (`AI_RULES.md` §2).
  Nếu chưa có evidence cần thiết, nêu giả thuyết và phần chưa xác thực; không tự mở rộng quyền.

## 🟠 PHASE 2.5: Fix Proposal & Risk Critique

**Execution role**: current routed specialist
**Mission**: Evaluate the proposed fix before touching any code.

- **Action**: The specialist proposes a fix.
- **Action**: Check regressions, edge cases, side effects, and whether the hypothesis is falsifiable.
- **Rule**: Do not proceed until material risk is mitigated or reported.

## 🔵 PHASE 3: Surgical Repair

**Execution role**: `backend-specialist` or `frontend-specialist`
**Mission**: Apply the targeted fix based on `debug` analysis.

- **Correction**: Áp `Legitimate-State Test` (tách rạch ròi dữ liệu biên ngoài/DB cũ xử lý lỗi tường minh với bất biến nội bộ không che bằng fallback) và sửa đúng nguyên nhân gốc nhỏ nhất; nếu nguyên nhân gốc nằm ngoài `allowed_paths` thì báo Main.
- **Gate**: Chỉ sửa khi user yêu cầu implementation; tạo mới bộ test do `test-author` sở hữu (`R2`, chỉ mở khi user yêu cầu); coding specialist được chạy unit test lọc hẹp không chạm DB và `Edit` tệp test sẵn có cùng miền bị chính bản sửa làm gãy (`AI_RULES.md` §2).

## 🔴 PHASE 4: Post-Fix Check & Post-Mortem

**Execution role**: `verifier` / `test-author` (chỉ khi user yêu cầu đích danh)
**Mission**: Hand off static evidence or run user-requested verification only.

- **Action**: Kiểm tra chẩn đoán tĩnh (`cogain-lsp check`), build/typecheck hẹp (`fast-build.sh` / `fast-check.sh <app> --quick`), và unit test lọc đích danh không DB (`dotnet test --filter` trên `*UnitTests*`/`*Architecture.Tests*`, `vitest run <1 tệp>`) trên file/module vừa sửa. **KHÔNG** tự khởi động app hoặc chạy full test suite/`IntegrationTests`; chỉ `verifier`/`test-author` chạy full suite khi user yêu cầu đích danh (`R1`, `AI_RULES.md` §2). Nếu chưa chạy kiểm tra nào, ghi `Validation: not run - not requested`.
- **Reporting**: Trả debug evidence trong câu trả lời.
  Khi lỗi mang tính hệ thống hoặc lọt qua test (`>= 2` lần hoặc escaped), ghi nhận phản hồi bằng `cogain-fast feedback add --source manual-test|review ...` rồi tra trùng và ghi 1 entry vào `.planning/errors/ERRORS.md` qua `cogain-fast append-error append --feedback <FB-ID> ...` (giữ entry cũ, che secrets/PII, luôn nâng cấp theo thang `L1 -> L2 -> L3 -> L4` thay vì nhồi prompt).
  Link evidence cần thiết từ overview hiện có, không tạo report lặp; gate/CI evidence giữ immutable, không sửa kết quả cũ.

---

## Output Format:

```markdown
## 🐞 Debug Report: [Bug Title]

### Root Cause

[One sentence explanation]

### The Fix

[Diff or explanation]

### Verification

[Chỉ ghi command/kết quả đã thực sự chạy, evidence file:line, giới hạn chưa xác thực và rủi ro còn lại]
[Nếu chưa được yêu cầu: Validation: not run - not requested]
[Error log: path khi được yêu cầu ghi, hoặc not written]
```

---

## Key Principles:

- **Evidence-First**: Don't guess, use the logs.
- **Regression-Aware**: Xác định regression case từ contract/evidence; giao test-author khi được phép sửa test, không ngầm cấp quyền chạy test.
- **Clean Fix**: Don't use "band-aid" fixes unless it's a critical production outage.

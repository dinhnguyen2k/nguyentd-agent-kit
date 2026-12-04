# UI Visual Gate (Kiểm Định Giao Diện 2 Chặng)

Dùng khi tạo mới hoặc mở rộng màn hình, trang chi tiết, form, hộp thoại hoặc báo cáo Frontend để kiểm chứng giao diện đạt chuẩn trước khi nghiệm thu.

## 1. Kiến trúc E2E 2 Chặng

1. **Chặng 1 - `UI Visual Gate` (chỉ chạy theo yêu cầu rõ của user)**:
   - Ưu tiên dữ liệu dev hiện có phù hợp. Nếu thiếu, chỉ seed trên môi trường dev/test đã xác định, trong quyền sở hữu của backend, theo `.agent/rules/dev-data-seed.md` (dữ liệu trông như thật, người tạo là tài khoản thật, nhận diện bằng sổ ghi cục bộ); không xóa dữ liệu tùy tiện, không dùng production, không tạo side effect ngoài phạm vi.
   - Chọn `existing`, `seeded`, `mock` hoặc `mixed` theo bài toán. Chỉ dùng mock khi cần, không sửa mã nguồn ứng dụng hay Vite để kiểm định.
   - Dùng CLI cố định `.agent/skills/playwright-skill/run-ui-gate.cjs` để tạo bằng chứng (**bắt buộc gồm ảnh `.png` + video `.webm` phiên chạy tại `session.webm`**); không viết script tạm, không báo cáo khi thiếu video đối soát. Ghi rõ `UI_GATE`, `UI_PLAN`, `UI_EVIDENCE`, `UI_REVIEW`, `UI_VIDEO` trong bàn giao. Trạng thái `NOT_RUN`, `BLOCKED` hoặc `FAIL` được báo trung thực, không tự chạy lại để ép đạt.
2. **Chặng 2 - `Business E2E` (chạy sau khi Backend và DB migration đã lên môi trường dev, khi user yêu cầu riêng)**:
   - Tập trung kiểm tra luồng nghiệp vụ đầu cuối, công thức tính toán, phân quyền và chặn sửa sau phát hành.

## 2. Hai Lớp Kiểm Định Bắt Buộc Ở Chặng 1

Kế hoạch kiểm định khai báo viewport và route phù hợp với phạm vi UI; không mở rộng kiểm thử ngoài yêu cầu user.
`source_paths` phải bao phủ toàn bộ `frontend/<app>/src` và `frontend/shared`, cùng public assets, package/index/Vite metadata và lockfile đang tồn tại; không chỉ chọn tệp vừa sửa.

### Lớp 1 - Điều kiện quan sát

CLI lưu `confirmed_errors`, `review_signals` và `unmet_preconditions` riêng biệt. Lỗi đã xác nhận hoặc runtime failure làm bằng chứng không đạt; điều kiện chưa thỏa chặn kết luận; tín hiệu cần đánh giá được reviewer kết luận độc lập. Không tự động coi mọi heuristic hình học, cấu trúc bảng hay khác biệt với màn mẫu là lỗi.

### Lớp 2 - Đánh giá ảnh

Mở trực tiếp từng ảnh tại `captures[].image`, đối chiếu digest trong capture/review và dùng `ui-review-taxonomy.md`. Dùng màn mẫu khi phù hợp; màn mẫu là baseline tham khảo, không phủ quyết một redesign đã được chốt. Ghi nhận lỗi hoặc tín hiệu bằng CLI review; category là kết luận độc lập, không bị khóa theo gợi ý collector.

## 3. Lưu ý Cho Verifier

- Mở và đọc trực tiếp từng ảnh `.png` lẫn kiểm tra video phiên chạy (`session.webm`, đối chiếu SHA-256 trong `evidence.json`), đánh giá độc lập theo taxonomy và gắn kết luận với digest ảnh + video cùng danh tính người triển khai; tên reviewer là thông tin quy trình, không phải ranh giới bảo mật.
- Dùng CLI chuẩn để ghi nhận review, chỉ sau khi user cho phép tạo artifact. Main xác thực `UI_GATE: PASS` bằng plan, evidence, video đối soát, review và ảnh gốc.
- Ví dụ từ repo root, với file plan đã được user yêu cầu:
- Lặp `--image <digest>` cho mọi ảnh trong capture và bắt buộc truyền `--video <video-sha256>`; nếu có review signal, truyền đúng một `--signal <code=category:assessment>` cho từng code.

```sh
node .agent/skills/playwright-skill/run-ui-gate.cjs capture --plan .agent/reports/ui-evidence/orders/plan.json --out .agent/reports/ui-evidence/orders --ensure-stack
node .agent/skills/playwright-skill/run-ui-gate.cjs review --evidence .agent/reports/ui-evidence/orders/evidence.json --output .agent/reports/ui-evidence/orders/review.json --reviewer independent-reviewer --decision PASS --image <image-sha256> --video <video-sha256>
cogain-fast validate-ui-evidence --root "$PWD" .agent/reports/ui-evidence/orders/plan.json .agent/reports/ui-evidence/orders/evidence.json .agent/reports/ui-evidence/orders/review.json
```

- Bàn giao bằng plaintext, không đặt protocol trong code fence: `UI_GATE: PASS`, `UI_PLAN: <path>`, `UI_EVIDENCE: <path>`, `UI_VIDEO: <path>`, `UI_REVIEW: <path>`. Có thể bàn giao `NOT_RUN`, `BLOCKED` hoặc `FAIL` thay cho PASS. Cấm bàn giao đạt chuẩn khi chưa có file `.webm` đối soát hợp lệ.
- Kết quả chỉ đánh giá giao diện quan sát trên dev local. Source snapshot local không chứng thực bundle đang phục vụ hoặc mọi luồng E2E.

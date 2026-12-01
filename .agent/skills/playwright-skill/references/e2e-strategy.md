# Chiến Lược Kiểm Thử & Khảo Sát E2E Đa Route

## 1. Quy trình Khảo sát (Discovery First)
1. **Map**: Liệt kê các route (`frontend/*/src/routes/**`) và API endpoints liên quan.
2. **Ưu tiên**: Happy path nghiệp vụ cốt lõi -> Authentication/RBAC -> Hành động ghi/duyệt -> Empty/Error/Validation state.
3. **Cô lập**: Dùng selector ổn định (`data-testid`, role, label), dùng auto-wait của Playwright thay cho `waitForTimeout` cứng; giữ E2E hẹp cho luồng trọng yếu thay vì trùng lặp unit test.

## 2. Chống mẫu cần tránh
- Không sửa chi tiết nội bộ DOM quá mỏng manh; kiểm tra hành vi người dùng nhìn thấy được.
- Với Cogain local UI gate, luôn dùng `run-ui-gate.cjs` và `drivers/cogain-auth-driver.cjs` (xem `../sub-skills/ui-visual-gate.md`), không ghi file tạm vào cây skill.

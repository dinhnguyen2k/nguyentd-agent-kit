---
name: performance
description: "Tối ưu tốc độ và hiệu năng theo chuẩn Performance Expert. Use when diagnosing slow performance, profiling code, or optimizing response times."
---

# /performance

Procedure owner: `.agent/workflows/performance.md`.
Đọc `.agent/workflows/performance.md` và `.agent/rules/performance-decision-rules.md` trước khi phân tích hoặc tối ưu.

- Khi đo thao tác E2E thực tế trên trình duyệt tới dữ liệu hiển thị hoặc file tải xong, dùng [quy trình benchmark E2E](references/e2e-benchmark.md) (tối thiểu 7 lượt + median/min/max) và [skill:performance-profiling].
- Chỉ áp dụng thay đổi khi có số đo trước/sau thực tế; không thêm tầng hạ tầng phức tạp cho nghẽn mạng dev/VPN.
- Cấm tự chạy profiling/load-test/build/test khi user chưa yêu cầu đích danh (`AI_RULES.md` §2).

---
trigger: glob
glob: "backend/**/*"
description: "Pragmatic SOLID and abstraction gate for backend .NET code; read before adding interfaces, strategies, or factories."
condition: ["backend/**/*"]
paths: ["backend/**/*"]
interruptMode: never
---

# BACKEND-PRAGMATIC-SOLID.MD - Pragmatic SOLID Rule

1. **Core**: Chọn thiết kế đơn giản nhất giải quyết bài toán hiện tại; cấm over-engineering, "pattern worship", interface 1-1 không có khả năng thay thế, factory/strategy cho 1 behavior cố định, hoặc tách file/class cho giả định tương lai.
2. **Abstraction Gate**: Chỉ tách interface/strategy/factory khi đạt **>= 1 điều kiện**: (1) nhiều implementation hiện tại/sát kề, (2) `if/switch` tăng rõ rệt, (3) boundary bên ngoài (DB/cache/HTTP/gRPC/bus/clock/IO), (4) cần testability ở boundary thật, (5) class có nhiều lý do thay đổi độc lập. Không đạt -> giữ concrete.
3. **SOLID thực dụng**: Tách class theo lý do thay đổi thật (SRP), giữ interface nhỏ gọn (ISP/LSP), ưu tiên DIP tại boundary quan trọng.
4. **Diff Self-Check**: Trước khi báo cáo xong, rà diff thật — mọi abstraction mới không pass Abstraction Gate phải inline lại thành concrete và giải thích rõ phần nào giữ concrete có chủ đích.

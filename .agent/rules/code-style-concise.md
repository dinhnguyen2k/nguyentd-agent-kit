---
trigger: glob
glob: "**/*.{cs,ts,tsx,js,jsx}"
description: "Code style for C#/TS edits: follow .editorconfig/.prettierrc, concise one-line forms, one-line doc comments."
condition: ["**/*.cs", "**/*.ts", "**/*.tsx", "**/*.js", "**/*.jsx"]
paths: ["**/*.cs", "**/*.ts", "**/*.tsx", "**/*.js", "**/*.jsx"]
interruptMode: never
---

# Code style

- Tuân thủ `.editorconfig`/`.prettierrc` đúng phạm vi file đang chạm; chỉ chạy formatter khi user yêu cầu (tránh migration/generated). Sửa warning/error trên dòng đang chạm; không sửa lan project.
- Viết gọn, nông, ít dòng thừa: giữ gán, `return`, lời gọi, ternary, lambda, LINQ, JSX ngắn trên 1 dòng nếu không vượt `max_line_length`/`printWidth`; bỏ `{}` cho nhánh/vòng lặp 1 lệnh khi rõ ràng và không `dangling else`. C# ưu tiên expression body; Prettier giữ newline sau `{` nên gom tay object ngắn trước.
- Tránh tách biến trung gian, helper, sub-component hay phân mảnh tệp không giúp làm rõ ý nghĩa, giảm lặp tri thức hoặc cô lập trách nhiệm. Không nội tuyến nếu làm tăng độ lồng, che mất ý định hoặc phá vỡ ranh giới cần thiết (như cô lập render, ranh giới đóng gói hay tách policy thuần để kiểm thử); không nén nhiều lệnh độc lập thành 1 dòng; không đổi comparer/semantics/nullability để rút dòng.
- Comment/doc comment tối đa 2 dòng (ưu tiên 1), chỉ giải thích WHY khi không hiển nhiên. C# kế thừa `BaseService` chỉ dùng primary constructor khi đã kiểm constructor shape; `CS1998` là bug async cần kiểm tra. Rà diff trước bàn giao.

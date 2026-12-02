# Phân Loại Mức Độ Sự Cố & Triage (Checklist Chỉ Đọc)

Chỉ dùng để phân loại mức độ ảnh hưởng và thu thập timeline khi điều tra sự cố (không tự cấp quyền rollback/hotfix hoặc gọi thao tác phá hủy ngoài `AI_RULES.md` §2, §4).

| Mức | Tác động | Ưu tiên xử lý |
| --- | --- | --- |
| **P1 (Critical)** | Hệ thống sập diện rộng hoặc mất dữ liệu/bảo mật nghiêm trọng | Xử lý ngay lập tức, cô lập nguyên nhân gốc |
| **P2 (High)** | Luồng nghiệp vụ cốt lõi lỗi với nhiều người dùng | Ưu tiên cao trong ngày |
| **P3 (Medium)** | Chức năng phụ lỗi, có workaround tạm | Xử lý theo tiến độ sửa lỗi |
| **P4 (Low)** | Lỗi hiển thị nhỏ, không ảnh hưởng nghiệp vụ | Ghi nhận xử lý theo sprint |

## Khung thu thập chứng cứ sự cố
1. Ghi nhận **Timeline**: thời điểm bắt đầu, thay đổi/deploy/migration gần nhất, phạm vi service/app bị ảnh hưởng.
2. Thu thập bằng chứng: log lỗi, status HTTP, query DB chỉ đọc (`cogain-fast pg-readonly`), commit diff liên quan.
3. Đề xuất phương án khắc phục + phòng ngừa tái diễn; chỉ chạy kiểm tra/khôi phục khi user cấp quyền rõ ràng.

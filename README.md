# NguyenTD Agent Kit

Bộ quy tắc, kỹ năng, luồng làm việc và công cụ kiểm soát an toàn dùng chung cho trợ lý lập trình AI (**Claude Code**, **Antigravity**, **OMP**, **Codex**).
Toàn bộ cấu hình nằm tại một nguồn duy nhất `.agent/`, các công cụ khác chỉ trỏ liên kết (symlink) về đây để tránh lệch chuẩn.

## Cài đặt nhanh (1 lệnh)

Đứng tại thư mục gốc dự án và chạy:

```bash
npx -y github:dinhnguyen2k/nguyentd-agent-kit --update
```

Hoặc chỉ định thư mục dự án từ bất kỳ đâu:

```bash
npx -y github:dinhnguyen2k/nguyentd-agent-kit --update --target /duong/dan/du-an
```

Các tùy chọn thường dùng:

| Cờ | Tác dụng |
| --- | --- |
| `--update` | Cập nhật tệp đã có và tự sao lưu bản cũ vào `.agent/scratch/kit-backups/<timestamp>/` |
| `--dry-run` | Xem trước các tệp sẽ thêm/cập nhật mà không ghi ra đĩa |
| `--core` | Chỉ cài bản thu gọn `.agent-core` (phối hợp và nghiên cứu) |
| `--no-updater` | Bỏ qua bước kích hoạt dịch vụ tự cập nhật nền `agent-updater` |

Lệnh cài đầy đủ sẽ tự thực hiện 3 việc:
1. Chép `AI_RULES.md`, `OPINION.md`, `AGENTS.md`, `.agent/` và tạo liên kết `CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` trỏ về `AGENTS.md`.
2. Chạy `.agent/scripts/install-harness-wiring.sh` để nối cấu hình cho `.claude`, `.codex`, `.agents` và `.omp`.
3. Kích hoạt tiến trình `agent-updater` (trừ khi truyền `--no-updater` hoặc `--core`).

## Cài đặt qua Git Clone

```bash
git clone https://github.com/dinhnguyen2k/nguyentd-agent-kit.git ~/nguyentd-agent-kit
cd /duong/dan/du-an
node ~/nguyentd-agent-kit/bin/install.js --update
```

## Cấu trúc cốt lõi

| Thành phần | Vai trò |
| --- | --- |
| [AGENTS.md](AGENTS.md) & [AI_RULES.md](AI_RULES.md) | Điểm vào duy nhất, thứ tự ưu tiên, cổng an toàn và phân tầng tự quyết (Xanh - Vàng - Đỏ) |
| [solution-complexity.md](.agent/rules/solution-complexity.md) | Bộ chuẩn suy luận độ phức tạp tương xứng: chống cả vẽ thừa lẫn cắt thiếu ranh giới thiết yếu |
| `.agent/rules/` & `.agent/agents/` | Quy tắc theo miền và 6 vai trò chuẩn (`backend-specialist`, `frontend-specialist`, `test-author`, `verifier`, `researcher`, `reviewer`) |
| `.agent/skills/` & `.agent/workflows/` | Kỹ năng chuyên môn nạp theo nhu cầu (gồm [nghiên cứu sâu 2 pha](.agent/skills/research/SKILL.md)) và các quy trình `/plan`, `/brainstorm`, `/orchestrate`, `/upgrade-agent` |
| `.agent/tools/cogain-fast/` | Bộ CLI Rust cưỡng chế ranh giới an toàn (`guard`), kiểm định cấu trúc (`validate-system`) và đồng bộ kit (`sync-kit`) |

## Cập nhật và đồng bộ hai chiều

- **Kéo bản mới từ kit về dự án:**
  ```bash
  git -C ~/nguyentd-agent-kit pull
  node ~/nguyentd-agent-kit/bin/install.js --update
  ```
  Không kèm `--update`, bộ cài chỉ thêm tệp còn thiếu và báo xung đột nếu tệp cục bộ đã khác.

- **Đẩy cải tiến từ dự án ngược lên kho kit:**
  ```bash
  cogain-fast sync-kit --dry-run
  cogain-fast sync-kit --commit "Mô tả ngắn gọn thay đổi" --push
  ```
  Lệnh tự lọc bỏ thư mục trạng thái riêng, chuẩn hóa liên kết, quét chặn rò rỉ khóa bí mật/tên miền nội bộ và chạy `validate-system` trên kho kit trước khi commit.

## Lưu ý nhanh

- **Tài khoản & công cụ cục bộ:** Kho kit công khai không chứa API key hay thông tin tài khoản. Trên máy mới dùng OMP/C#, khai báo tài khoản cá nhân tại `~/.omp/agent/config.yml` và chỉnh đường dẫn `csharp-ls` / `.NET` trong `.agent/harness/omp/lsp.json` nếu khác mặc định, sau đó mở phiên mới.
- **Quyền thực thi:** Bộ kit không tự cấp quyền đọc/ghi máy hay truy cập mạng; quyền chạy lệnh vẫn do công cụ AI đang dùng kiểm soát.
- **Tài liệu bắt đầu nhanh:** Xem thêm [quy tắc gốc](AI_RULES.md), [chuẩn độ phức tạp](.agent/rules/solution-complexity.md), [cách phối hợp bản gọn](core/.agent-core/team.md) và [cách nghiên cứu](.agent/skills/research/SKILL.md).

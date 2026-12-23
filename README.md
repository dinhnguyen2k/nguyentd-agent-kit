# NguyenTD Agent Kit

Bộ quy tắc, kỹ năng, luồng làm việc và bộ công cụ kiểm soát an toàn dùng chung cho **Claude Code**, **Antigravity**, **OMP** và **Codex**.
Nguồn sự thật duy nhất nằm tại `.agent/`, còn các harness khác chỉ nối symlink/profile qua `.agent/scripts/install-harness-wiring.sh` để tránh lệch chuẩn.

## Yêu cầu môi trường

- **Node.js**: cần để chạy bộ cài `bin/install.js` và các tiện ích Node/Playwright.
- **Rust / Cargo**: cần để `.agent/scripts/ensure-rust-tools.sh` kiểm tra và biên dịch binary `cogain-fast`.
- **.NET 8 SDK** (tùy chọn): chỉ cần khi dùng công cụ mutation testing C# `fastmut`.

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
| `--update` (hoặc `--force`) | Cập nhật tệp đã có và tự sao lưu bản cũ vào `.agent/scratch/kit-backups/<timestamp>/` |
| `--dry-run` | Xem trước các tệp sẽ thêm/cập nhật mà không ghi ra đĩa |
| `--core` | Chỉ cài bản thu gọn `.agent-core` (phối hợp và nghiên cứu) |
| `--with-updater` | Tải và kích hoạt `agent-updater` từ GitHub qua `npx` nếu máy chưa cài sẵn |
| `--no-updater` | Bỏ qua bước kích hoạt tiến trình tự cập nhật nền `agent-updater` |

Lệnh cài đầy đủ sẽ tự thực hiện 4 bước:
1. Chép `AI_RULES.md`, `OPINION.md`, `AGENTS.md`, `.agent/` và tạo liên kết `CLAUDE.md`, `GEMINI.md`, `ANTIGRAVITY.md` trỏ về `AGENTS.md`.
2. Chạy `.agent/scripts/ensure-rust-tools.sh` để kiểm tra/biên dịch công cụ Rust `cogain-fast`.
3. Chạy `.agent/scripts/install-harness-wiring.sh` để nối cấu hình cho `.claude`, `.codex`, `.agents` và `.omp`.
4. Kích hoạt tiến trình `agent-updater` nếu đã cài trên máy (hoặc kéo từ xa khi truyền `--with-updater`; bỏ qua nếu truyền `--no-updater` hoặc `--core`).

## Cài đặt qua Git Clone

```bash
git clone https://github.com/dinhnguyen2k/nguyentd-agent-kit.git ~/nguyentd-agent-kit
cd /duong/dan/du-an
node ~/nguyentd-agent-kit/bin/install.js --update
```

## Mô hình vận hành

```mermaid
flowchart TB
    subgraph Runtimes["1. Công cụ AI (nối qua install-harness-wiring.sh)"]
        H["Claude Code / Antigravity / OMP / Codex"]
    end

    subgraph Core["2. Một nguồn sự thật (.agent/ + AGENTS.md + AI_RULES.md)"]
        MAIN["Main / Orchestrator - Phân tầng Xanh, Vàng, Đỏ"]
        CTX["cogain-fast context - X-Ray & Blast-Radius (< 120ms)"]
    end

    subgraph Roles["3. 9 vai trò chuyên biệt (chặn chéo miền bằng guard R1-R11)"]
        RES["Nghiên cứu & Thiết kế: researcher, scout, architect <-> ui-designer"]
        WORK["Thực thi: backend, frontend, harness-maintainer"]
        GATE["Kiểm định & Phản biện: tester (E2E/UI-UX), reviewer"]
    end

    subgraph Verify["4. Kiểm chứng, đa phiên, giám sát nợ & bàn giao"]
        CHK["cogain-fast check, e2e-lease, security-scan & fastmut"]
        SHIP["cogain-fast ship - ProofLedger -> commit, MR, tag"]
        LEARN["Vòng học L0 -> L4 & cogain-fast debt - feedback, friction -> /upgrade-agent"]
    end

    H -->|symlink & hooks| MAIN
    MAIN --> CTX
    CTX --> RES
    CTX --> WORK
    RES -->|bằng chứng, kiến trúc & UI spec| MAIN
    WORK -->|mã nguồn & test hẹp| CHK
    CHK -->|đạt| GATE
    CHK -->|đạt| SHIP
    GATE -->|duyệt| SHIP
    CHK -.->|lỗi lặp / nợ E2E| LEARN
    LEARN -.->|khóa bằng test / guard| Core
```

## Cấu trúc cốt lõi

| Thành phần | Vai trò |
| --- | --- |
| [AGENTS.md](AGENTS.md) & [AI_RULES.md](AI_RULES.md) | Điểm vào duy nhất, thứ tự ưu tiên tri thức, phân tầng tự quyết (Xanh - Vàng - Đỏ), vòng học lỗi lặp `L0 -> L4` và cổng an toàn `R1-R11` |
| [.agent/ARCHITECTURE.md](.agent/ARCHITECTURE.md) & [solution-complexity.md](.agent/rules/solution-complexity.md) | Kiến trúc tổng thể hệ thống agent và chuẩn suy luận độ phức tạp (`Eliminate -> Reuse -> Replace`) |
| `.agent/rules/` & `.agent/agents/` | Quy tắc theo miền và **9 vai trò chuyên biệt** (ngoài tầng điều phối `orchestrator`): 6 vai trò thực thi/thiết kế/kiểm thử (`backend-specialist`, `frontend-specialist`, `tester`, `harness-maintainer`, `architect`, `ui-designer`) và 3 cổng chỉ đọc (`researcher`, `scout`, `reviewer`) |
| `.agent/skills/` & `.agent/workflows/` | **18 kỹ năng** nạp theo nhu cầu (gồm [X-Ray Single-Wave](.agent/skills/research/SKILL.md), `ui-probe.cjs` chạy lô + `--probes axe` + `--perf` + `ui-probe-policy.json`, `web-crawl.cjs` chạy lô tự động theo RAM) và **9 quy trình** (`/plan`, `/brainstorm`, `/orchestrate`, `/debug`, `/e2e`, `/health`, `/merge-gate`, `/security-audit`, `/upgrade-agent`) |
| `.agent/tools/cogain-fast/` | Bộ CLI Rust thống nhất quanh **5 động từ chuẩn** (`context`, `check`, `run`, `edit-safe`, `ship`), tích hợp Salsa Early Cutoff, Blast-Radius, ProofLedger (Single Proof Producer qua `test-be` XML, `test-fe` Vitest JSON, `proof record-ui\|record-mutation`), Warm LSP Daemon, `e2e-lease` (phối hợp E2E đa phiên bằng `flock` + chặn tắt nhầm máy chủ), `qa` (`check-charter` 5 trục & `sign` Manual QA nối `debt`), `debt` (báo cáo nợ 3 tầng + nhắc đầu phiên), `security-scan`, `ui-audit`, `ui-ux`, `guard`, `validate-system`, `sync-kit`, `treehouse`, `daily-report` và bộ benchmark (`bench-static`, `session-bench`) |
| [.agent/tools/fastmut/](.agent/tools/fastmut/README.md) & `.agent/specs/` | Công cụ mutation testing C# nhanh (`fastmut` v2 / `cogain-mutate`: Multi-generation EnC, reset Postgres theo bảng bẩn, `--filter`, `--since` merge-base, heartbeat 4 giây, lọc dòng sớm) cùng 2 đặc tả hình thức TLA+ kiểm chứng vòng đời phiên và test-cone |

## 5 động từ chuẩn của `cogain-fast`

| Lệnh | Tác dụng |
| --- | --- |
| `context <target>` | Chụp lát cắt đồ thị ảnh hưởng, điểm nóng độ phức tạp & lỗi P0 giao dịch (<120ms) (`--impact` \| `--early-cutoff`) |
| `check [scope]` | 1 cổng kiểm chứng duy nhất (Early Cutoff InterfaceHash + AST + i18n + Warm LSP + UI-Audit + Build/Typecheck) |
| `run <op>` | Tay & mắt thực thi an toàn (`db` \| `probe` \| `sql-dev` \| `servers` \| `measure` \| `office`) |
| `edit-safe <op>` | Biến đổi mã & cấu hình tất định an toàn (`codemod` \| `contract-gen` \| `xform` \| `ocelot-keys` \| `service-versions`) |
| `ship` | Đường ống bàn giao nguyên tử có sổ chứng chỉ ProofLedger (`verify -> commit -> push -> MR -> tag`) |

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

- **Tài khoản & công cụ cục bộ:** Kho kit công khai không chứa API key hay thông tin tài khoản.
- Trên máy mới dùng OMP/C#, khai báo tài khoản cá nhân tại `~/.omp/agent/config.yml` và chỉnh đường dẫn `csharp-ls` / `.NET` trong `.agent/harness/omp/lsp.json` nếu khác mặc định, sau đó mở phiên mới.
- **Quyền thực thi:** Bộ kit không tự cấp quyền đọc/ghi máy hay truy cập mạng; quyền chạy lệnh vẫn do công cụ AI đang dùng kiểm soát.
- **Tài liệu bắt đầu nhanh:** Xem thêm [quy tắc gốc](AI_RULES.md), [kiến trúc hệ thống](.agent/ARCHITECTURE.md), [chuẩn độ phức tạp](.agent/rules/solution-complexity.md), [cách phối hợp bản gọn](core/.agent-core/team.md), [giao thức nghiên cứu](.agent/skills/research/SKILL.md) và [công cụ mutation testing](.agent/tools/fastmut/README.md).

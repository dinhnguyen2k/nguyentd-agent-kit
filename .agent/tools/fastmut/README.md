# fastmut / cogain-mutate (v2)

Mutation testing nhanh cho một tệp C# production (unit test và integration test Testcontainers), khớp vị trí và trạng thái mutant với `dotnet-stryker` 5.2.0.

## Cách dùng

    cogain-mutate <file-sut.cs> --tests <Tests.csproj> [--json out.json]
    cogain-mutate <file-sut.cs> --tests <Tests.csproj> --source-override <tệp nháp>
    cogain-mutate <file-sut.cs> --tests <Tests.csproj> --since HEAD~1
    cogain-mutate <file-sut.cs> --tests <Tests.csproj> --full-coverage | --isolate | --no-result-cache | --no-daemon | --build
    cogain-mutate <file-sut.cs> --tests <Tests.csproj> --stop [--force]

Mã thoát: `0` OK; `1` lỗi build/fastmut; `2` lỗi đầu vào; `3` test DLL cũ (`--build`); `130` bị hủy.

## Kiến trúc v2 (1.429 dòng, giảm 51,3% so với 2.937 dòng v1)

- **Multi-generation EnC (`Enc.cs`)**: `base.dll` theo cấp project (kèm runtime `__FastMut` ~28 dòng và `sources.bin`), cập nhật nóng nhiều thế hệ (`Gen 0 -> Gen 1 -> ... -> Gen N`) qua `MetadataUpdater.ApplyUpdate` ngay cả khi **sửa mã thật** hoặc **đổi sang tệp `.cs` khác** trong cùng project - giữ nguyên 1 container Postgres ấm. `TryDeltaFromGen0` sinh delta tích lũy cho tiến trình cô lập (mutant `static`/`.cctor` hoặc `--isolate`).
- **Runner xUnit v2 trực tiếp (`runner/Program.cs`, 3 opcode: `load`, `apply`, `run`)**: Bỏ hoàn toàn `CopyProxy`/`Serve` cũ (vốn làm 107/108 unit test thành `unsupported`). Gọi thẳng `IXunitTestCase.RunAsync` kèm cache lazy cho `ICollectionFixture`/`IClassFixture` và kiểm chứng đối chứng lười cho test không chạy lại được (`OnceTests`).
- **Reset Postgres theo bảng bẩn (~7-8 ms/lần)**: Trigger nhẹ ghi nhận bảng có ghi dữ liệu vào `_fm_meta.dirty`; mỗi copy gọi `_fm_meta.reset_db()` chạy `DELETE` dưới `session_replication_role = 'replica'` (giữ nguyên pool kết nối Npgsql ấm và relcache Postgres), tự khôi phục từ template `STRATEGY WAL_LOG` nếu có DDL.
- **Coverage gia tăng an toàn**: `ApiFingerprint` (gồm cả `const`, attribute và chữ ký non-private) + `HitMember` probe giữ nguyên `SyntaxAnnotation` của Stryker + mang sang trạng thái covered của mutant `static readonly` (`.cctor`) trong class đã chạm khi chạy ấm.
- **Daemon & an toàn tài nguyên (`Daemon.cs`)**: `ProtocolVersion = 4`, stream `tiến độ`/ETA thời gian thực ngay trong vòng chạy copy, hủy nhanh khi client ngắt kết nối, `--stop` từ chối khi bận (trừ `--force`) và chờ dọn sạch container đồng bộ trước khi trả về.

## Biến môi trường

- `FASTMUT_MAX_WORKERS` (mặc định `6`), `FASTMUT_FIXTURE_TIMEOUT_MS` (`180000`), `FASTMUT_SERVER` (`1`, `0` tắt), `FASTMUT_DB_RESET` (`1`, `0` tắt), `FASTMUT_ROOT` (`/tmp/fastmut`), `FASTMUT_SOCK_DIR`, `FASTMUT_RUNNER_DLL`, `FASTMUT_HOME`.

## Kiểm chứng tự động

    tests/props.sh          # P1..P12 + P14 (LOC budget <= 1468)
    tests/props.sh --full   # thêm P13 (HR SIGKILL, 1 container qua cold+edit+switch, --stop sạch ngay) + P14 (SLA <= 15s)

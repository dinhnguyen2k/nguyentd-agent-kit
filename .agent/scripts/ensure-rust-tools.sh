#!/usr/bin/env bash
set -euo pipefail

# Tự động cài Rust toolchain (nếu máy chưa có) và biên dịch binary cogain-fast ra thư mục người dùng (ngoài repo).
# Dùng:
#   bash .agent/scripts/ensure-rust-tools.sh [--check] [--force] [--quiet] [--dev] [--test] [--test-all]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
CRATE_DIR="$ROOT/.agent/tools/cogain-fast"
BIN="${COGAIN_FAST_BIN:-${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast}"
TARGET_DIR="${COGAIN_FAST_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cogain-fast-target}"
HASH_FILE="${BIN}.sha256"
MANIFEST_FILE="${BIN}.tested.manifest"

CHECK_ONLY=0
FORCE=0
QUIET=0
DEV_PROFILE=0
RUN_TEST_MODE=""
for arg in "$@"; do
  case "$arg" in
    --check) CHECK_ONLY=1 ;;
    --force) FORCE=1 ;;
    --quiet) QUIET=1 ;;
    --dev|--fast) DEV_PROFILE=1 ;;
    --test|--test-affected) RUN_TEST_MODE="affected" ;;
    --test-all) RUN_TEST_MODE="all" ;;
    -h|--help)
      echo "Cách dùng: bash .agent/scripts/ensure-rust-tools.sh [--check] [--force] [--quiet] [--dev] [--test] [--test-all]"
      echo "  --dev        Biên dịch nhanh ~2s khi đang phát triển tính năng agent (dependency vẫn giữ -O3)"
      echo "  --test       Chỉ chạy unit test của bao đóng mô-đun bị ảnh hưởng qua ${MANIFEST_FILE} (<1ms)"
      echo "  --test-all   Chạy toàn bộ unit test Rust (dùng chung cache $TARGET_DIR)"
      echo "Đích binary: $BIN"
      exit 0
      ;;
  esac
done

log() { [ "$QUIET" -eq 0 ] && echo "$@" >&2 || true; }

export PATH="$HOME/.cargo/bin:$PATH"

TMP_BIN=""
TMP_HASH=""
PRE_TEST_MANIFEST=""
POST_TEST_MANIFEST=""
cleanup_tmp() {
  rm -f "${TMP_BIN:-}" "${TMP_HASH:-}" "${PRE_TEST_MANIFEST:-}" "${POST_TEST_MANIFEST:-}" 2>/dev/null || true
}
trap cleanup_tmp EXIT

compute_fingerprint() {
  local digest=""
  (
    cd "$CRATE_DIR"
    {
      if [ -f Cargo.lock ]; then
        sha256sum Cargo.toml Cargo.lock
      else
        sha256sum Cargo.toml
      fi
      find src -type f -name '*.rs' -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum
    } | sha256sum
  ) | { read -r digest _; printf '%s\n' "$digest"; }
}

read_cur_hash() {
  local val=""
  if [ -f "$HASH_FILE" ]; then
    IFS= read -r val < "$HASH_FILE" 2>/dev/null || val=""
  fi
  printf '%s' "$val"
}

if [ ! -f "$CRATE_DIR/Cargo.toml" ]; then
  log "✖ Thiếu crate Rust tại $CRATE_DIR"
  exit 1
fi

ensure_symlinks() {
  local bin_dir="$HOME/.local/bin"
  mkdir -p "$bin_dir" 2>/dev/null || return 0
  local name
  for name in cogain-fast cogain-ui cogain-lsp cogain-hook cogain-ui-mcp cogain-mcp-bridge; do
    ln -sf "$BIN" "$bin_dir/$name"
  done
  local fm_src="$ROOT/.agent/tools/fastmut"
  local fm_dst="${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/fastmut"
  if [ -f "$fm_src/fastmut.csproj" ] && [ -f "$fm_src/cogain-mutate" ]; then
    mkdir -p "$fm_dst/runner" "$fm_dst/tests"
    local rel
    for rel in Program.cs Daemon.cs Enc.cs fastmut.csproj README.md cogain-mutate runner/Program.cs runner/Runner.csproj tests/props.sh; do
      if [ -f "$fm_src/$rel" ] && ! cmp -s "$fm_src/$rel" "$fm_dst/$rel" 2>/dev/null; then
        cp -a "$fm_src/$rel" "$fm_dst/$rel.tmp.$$"
        mv -f "$fm_dst/$rel.tmp.$$" "$fm_dst/$rel"
      fi
    done
    chmod +x "$fm_dst/cogain-mutate" "$fm_dst/tests/props.sh"
    if ! cmp -s "$fm_dst/cogain-mutate" "$bin_dir/cogain-mutate" 2>/dev/null; then
      cp -a "$fm_dst/cogain-mutate" "$bin_dir/cogain-mutate.tmp.$$"
      chmod +x "$bin_dir/cogain-mutate.tmp.$$"
      mv -f "$bin_dir/cogain-mutate.tmp.$$" "$bin_dir/cogain-mutate"
    fi
  fi
}

RAW_HASH="$(compute_fingerprint)"
if [ "$DEV_PROFILE" -eq 1 ]; then
  WANT_HASH="dev:${RAW_HASH}"
else
  WANT_HASH="${RAW_HASH}"
fi
CUR_HASH="$(read_cur_hash)"

if [ "$FORCE" -eq 0 ] && [ -z "$RUN_TEST_MODE" ] && [ -x "$BIN" ] && [ "$CUR_HASH" = "$WANT_HASH" ]; then
  ensure_symlinks
  if [ "$CHECK_ONLY" -eq 1 ]; then
    echo "ok $BIN ($WANT_HASH)"
  fi
  exit 0
fi

if [ "$CHECK_ONLY" -eq 1 ]; then
  echo "stale_or_missing $BIN (want=$WANT_HASH, cur=${CUR_HASH:-none})"
  exit 1
fi

mkdir -p "$(dirname "$BIN")" "$(dirname "$TARGET_DIR")"
if command -v flock >/dev/null 2>&1; then
  exec 9>"${TARGET_DIR}.lock"
  flock 9
fi

# Double-checked locking sau khi chiếm khóa (tránh 9 tiến trình song song build/cài lặp)
CUR_HASH="$(read_cur_hash)"
if [ "$FORCE" -eq 0 ] && [ -z "$RUN_TEST_MODE" ] && [ -x "$BIN" ] && [ "$CUR_HASH" = "$WANT_HASH" ]; then
  ensure_symlinks
  exit 0
fi

if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
  log "→ Máy chưa có Rust toolchain, đang cài tự động via rustup (minimal, non-interactive)..."
  if ! command -v curl >/dev/null 2>&1; then
    log "✖ Thiếu curl để cài rustup."
    exit 1
  fi
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
  export PATH="$HOME/.cargo/bin:$PATH"
fi

mkdir -p "$TARGET_DIR"

if [ -n "$RUN_TEST_MODE" ]; then
  PRE_TEST_MANIFEST="${MANIFEST_FILE}.pre.$$"
  if [ -x "$BIN" ]; then
    "$BIN" sh-accel rust-test-cone --root "$ROOT" --write-manifest "$PRE_TEST_MANIFEST" >/dev/null 2>&1 || rm -f "$PRE_TEST_MANIFEST"
  fi
  if [ "$RUN_TEST_MODE" = "affected" ] && [ -x "$BIN" ]; then
    CONE_OUT="$("$BIN" sh-accel rust-test-cone --root "$ROOT" --manifest "$MANIFEST_FILE" 2>/dev/null || printf '__FULL__')"
    if [ "$CONE_OUT" = "__NONE__" ]; then
      log "→ [rust-test-cone] 0 mô-đun Rust/contract thay đổi so với tested.manifest -> bỏ qua cargo test (0ms)."
    elif [ "$CONE_OUT" = "__FULL__" ] || [ -z "$CONE_OUT" ]; then
      log "→ [rust-test-cone] Thay đổi chạm tầng nền hoặc chưa có tested.manifest -> chạy toàn bộ test (cache chung $TARGET_DIR)..."
      cargo test --manifest-path "$CRATE_DIR/Cargo.toml" --target-dir "$TARGET_DIR" >&2
    else
      log "→ [rust-test-cone] Chỉ chạy bao đóng mô-đun bị ảnh hưởng: $CONE_OUT"
      # shellcheck disable=SC2086
      cargo test --manifest-path "$CRATE_DIR/Cargo.toml" --target-dir "$TARGET_DIR" -- $CONE_OUT >&2
    fi
  else
    log "→ Chạy toàn bộ cargo test (cache chung $TARGET_DIR)..."
    cargo test --manifest-path "$CRATE_DIR/Cargo.toml" --target-dir "$TARGET_DIR" >&2
  fi
  # Bất biến TLA+ (InvTestedManifestSound): CHỈ cập nhật tested.manifest sau khi cargo test PASS
  # VÀ không có tệp nào bị sửa trộm giữa lúc test đang chạy (S_pre == S_post anti-TOCTOU)!
  if [ -f "$PRE_TEST_MANIFEST" ] && [ -x "$BIN" ]; then
    POST_TEST_MANIFEST="${MANIFEST_FILE}.post.$$"
    if "$BIN" sh-accel rust-test-cone --root "$ROOT" --write-manifest "$POST_TEST_MANIFEST" >/dev/null 2>&1 && cmp -s "$PRE_TEST_MANIFEST" "$POST_TEST_MANIFEST"; then
      mv -f "$PRE_TEST_MANIFEST" "$MANIFEST_FILE"
      PRE_TEST_MANIFEST=""
    else
      log "! [anti-TOCTOU] Phát hiện mã nguồn thay đổi trong lúc cargo test đang chạy -> giữ nguyên tested.manifest cũ."
    fi
    rm -f "${PRE_TEST_MANIFEST:-}" "${POST_TEST_MANIFEST:-}" 2>/dev/null || true
    PRE_TEST_MANIFEST=""
    POST_TEST_MANIFEST=""
  fi
fi

if [ "$FORCE" -eq 0 ] && [ -x "$BIN" ] && [ "$CUR_HASH" = "$WANT_HASH" ]; then
  ensure_symlinks
  exit 0
fi

if [ "$DEV_PROFILE" -eq 1 ]; then
  log "→ Đang biên dịch nhanh dev-O3 binary cogain-fast (cache tại $TARGET_DIR)..."
  cargo build --manifest-path "$CRATE_DIR/Cargo.toml" --target-dir "$TARGET_DIR" >&2
  BUILT="$TARGET_DIR/debug/cogain-fast"
else
  log "→ Đang biên dịch incremental release binary cogain-fast (cache tại $TARGET_DIR)..."
  cargo build --release --manifest-path "$CRATE_DIR/Cargo.toml" --target-dir "$TARGET_DIR" >&2
  BUILT="$TARGET_DIR/release/cogain-fast"
fi
if [ ! -x "$BUILT" ]; then
  log "✖ Không thấy binary sau build tại $BUILT"
  exit 1
fi

TMP_BIN="${BIN}.tmp.$$"
cp "$BUILT" "$TMP_BIN"
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$BIN"
TMP_BIN=""

TMP_HASH="${HASH_FILE}.tmp.$$"
printf '%s\n' "$WANT_HASH" > "$TMP_HASH"
mv -f "$TMP_HASH" "$HASH_FILE"
TMP_HASH=""
ensure_symlinks
# Chỉ khởi tạo tested.manifest lần đầu nếu vừa chạy --test/--test-all mà trước đó chưa có $BIN
if [ -n "$RUN_TEST_MODE" ] && [ ! -f "$MANIFEST_FILE" ]; then
  "$BIN" sh-accel rust-test-cone --root "$ROOT" --write-manifest "$MANIFEST_FILE" >/dev/null 2>&1 || true
fi
"$BIN" lsp-cli stop >/dev/null 2>&1 || true
log "✓ Đã cài cogain-fast tại $BIN ($WANT_HASH)"

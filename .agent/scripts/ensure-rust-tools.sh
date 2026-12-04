#!/usr/bin/env bash
set -euo pipefail

# Tự động cài Rust toolchain (nếu máy chưa có) và biên dịch binary cogain-fast ra thư mục người dùng (ngoài repo).
# Dùng:
#   bash .agent/scripts/ensure-rust-tools.sh [--check] [--force] [--quiet]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
CRATE_DIR="$ROOT/.agent/tools/cogain-fast"
BIN="${COGAIN_FAST_BIN:-${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast}"
TARGET_DIR="${COGAIN_FAST_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/cogain-fast-target}"
HASH_FILE="${BIN}.sha256"

CHECK_ONLY=0
FORCE=0
QUIET=0
for arg in "$@"; do
  case "$arg" in
    --check) CHECK_ONLY=1 ;;
    --force) FORCE=1 ;;
    --quiet) QUIET=1 ;;
    -h|--help)
      echo "Cách dùng: bash .agent/scripts/ensure-rust-tools.sh [--check] [--force] [--quiet]"
      echo "Đích binary: $BIN"
      exit 0
      ;;
  esac
done

log() { [ "$QUIET" -eq 0 ] && echo "$@" >&2 || true; }

export PATH="$HOME/.cargo/bin:$PATH"

TMP_BIN=""
TMP_HASH=""
cleanup_tmp() {
  rm -f "${TMP_BIN:-}" "${TMP_HASH:-}" 2>/dev/null || true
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
}

WANT_HASH="$(compute_fingerprint)"
CUR_HASH="$(read_cur_hash)"

if [ "$FORCE" -eq 0 ] && [ -x "$BIN" ] && [ "$CUR_HASH" = "$WANT_HASH" ]; then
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
if [ "$FORCE" -eq 0 ] && [ -x "$BIN" ] && [ "$CUR_HASH" = "$WANT_HASH" ]; then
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
log "→ Đang biên dịch release binary cogain-fast (cache tại $TARGET_DIR)..."
cargo build --release --manifest-path "$CRATE_DIR/Cargo.toml" --target-dir "$TARGET_DIR" >&2

BUILT="$TARGET_DIR/release/cogain-fast"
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
"$BIN" lsp-cli stop >/dev/null 2>&1 || true
log "✓ Đã cài cogain-fast tại $BIN ($WANT_HASH)"

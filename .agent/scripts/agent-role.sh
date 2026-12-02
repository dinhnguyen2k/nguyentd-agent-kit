#!/usr/bin/env bash
# Bật/tắt role cho agent-boundary-guard.
#
# Đây là cổng do NGƯỜI DÙNG mở, không phải bước agent tự làm khi bị chặn.
# Trong Claude Code, gõ trực tiếp ở ô nhập:  ! .agent/scripts/agent-role.sh verifier
#
#   agent-role.sh                 -> hiện role hiện tại
#   agent-role.sh verifier        -> mở cổng chạy test suite (TTL 14h)
#   agent-role.sh test-author     -> mở cổng ghi backend/tests/**
#   agent-role.sh maintainer      -> mở cổng sửa file cấu hình enforcement
#   agent-role.sh clear           -> quay lại implementer (chặt nhất)

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
STATE_DIR="$ROOT/.agent/scratch/.runtime"
SESSION_ID=""
POSITIONAL=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --session)
      SESSION_ID="${2:-}"
      if [[ -z "$SESSION_ID" || ! "$SESSION_ID" =~ ^[A-Za-z0-9_-]{1,128}$ ]]; then
        echo "session id không hợp lệ: '$SESSION_ID'" >&2
        exit 1
      fi
      shift 2
      ;;
    *)
      POSITIONAL+=("$1")
      shift
      ;;
  esac
done
if [[ -n "$SESSION_ID" ]]; then
  STATE_FILE="$STATE_DIR/agent-role.$SESSION_ID"
else
  STATE_FILE="$STATE_DIR/agent-role"
fi
LOG_FILE="$ROOT/.agent/reports/boundary-guard.log"
VALID="implementer backend-specialist frontend-specialist test-author verifier researcher reviewer orchestrator maintainer"
TTL_SECONDS=50400

mkdir -p "$STATE_DIR" "$(dirname "$LOG_FILE")"

show() {
  if [[ -f "$STATE_FILE" ]]; then
    local age_s role
    role="$(cat "$STATE_FILE")"
    age_s=$(( $(date +%s) - $(stat -c %Y "$STATE_FILE") ))
    if (( age_s > TTL_SECONDS )); then
      rm -f "$STATE_FILE"
      echo "role: implementer (state '$role' đã hết hạn sau $((age_s / 3600))h và đã tự dọn)"
    else
      echo "role: $role (còn hiệu lực $(( (TTL_SECONDS - age_s) / 60 )) phút)"
    fi
  else
    echo "role: implementer (mặc định)"
  fi
}

arg="${POSITIONAL[0]:-show}"

case "$arg" in
  show|status|--show|-s)
    show
    ;;
  clear|reset|off)
    rm -f "$STATE_FILE"
    echo "$(date -Is) ROLE-SET role=implementer by=user(clear) scope=${SESSION_ID:-global}" >> "$LOG_FILE"
    show
    ;;
  *)
    if [[ " $VALID " != *" $arg "* ]]; then
      echo "role không hợp lệ: $arg" >&2
      echo "hợp lệ: $VALID" >&2
      exit 1
    fi
    printf '%s' "$arg" > "$STATE_FILE"
    echo "$(date -Is) ROLE-SET role=$arg by=user ttl=14h scope=${SESSION_ID:-global}" >> "$LOG_FILE"
    show
    ;;
esac

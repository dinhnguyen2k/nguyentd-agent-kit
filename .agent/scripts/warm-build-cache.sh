#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

RUNTIME=".agent/scratch/.runtime"
LOCK="$RUNTIME/warm-build-cache.lock"
QUEUE_LOCK="$RUNTIME/warm-build-cache-pending.lock"
PENDING="$RUNTIME/warm-build-cache.pending"
STATUS="$RUNTIME/warm-build-cache.json"
LOG="$RUNTIME/warm-build-cache.log"

write_status() {
  local state="$1" hook="$2" base="$3" head="$4" started="$5" finished="$6" rc="$7"
  printf '{"state":"%s","hook":"%s","base":"%s","head":"%s","started_at":"%s","finished_at":"%s","rc":%s,"log":"%s"}\n' \
    "$state" "$hook" "$base" "$head" "$started" "$finished" "$rc" "$LOG" > "$STATUS.tmp"
  mv -f "$STATUS.tmp" "$STATUS"
}

should_skip() {
  local dry_run="${1:-0}" hook="${2:-}"
  # Shell của agent cũng đặt CI=true, nên chỉ nhận diện runner thật qua GITLAB_CI.
  [[ "${COGAIN_WARM_CACHE:-1}" == "0" || -n "${GITLAB_CI:-}" ]] && return 0
  # post-checkout dùng HEAD cũ làm base (khác merge-base của cổng MR) nên mặc định opt-in qua COGAIN_WARM_CACHE_CHECKOUT=1.
  [[ "$hook" == "post-checkout" && "${COGAIN_WARM_CACHE_CHECKOUT:-0}" != "1" ]] && return 0
  [[ -e "$(git rev-parse --git-path rebase-merge)" || -e "$(git rev-parse --git-path rebase-apply)" || -e "$(git rev-parse --git-path MERGE_HEAD)" ]] && return 0
  [[ ! -f ".agent/scripts/ci-parity.sh" ]] && return 0
  # Khi chạy nền, bỏ làm nóng nếu cổng submit chưa chờ đủ lâu để dùng cache.
  [[ "$dry_run" == "1" ]] || grep -q -- '"--wait-lock"' .agent/tools/cogain-fast/src/gitlab.rs || return 0
  return 1
}

resolve_base() {
  local hook="$1"
  shift
  case "$hook" in
    post-merge)
      git rev-parse --verify --quiet 'ORIG_HEAD^{commit}'
      ;;
    post-rewrite)
      [[ "${1:-}" == "rebase" ]] || return 1
      git rev-parse --verify --quiet 'ORIG_HEAD^{commit}'
      ;;
    post-checkout)
      [[ "${3:-}" == "1" && "${1:-}" != "${2:-}" ]] || return 1
      [[ "${1:-}" =~ ^0+$ ]] && return 1
      git rev-parse --verify --quiet "${1}^{commit}"
      ;;
    *)
      return 1
      ;;
  esac
}

touches_build_target() {
  local base="$1" path
  while IFS= read -r path; do
    case "$path" in
      backend/*|frontend/*|package.json|pnpm-lock.yaml|pnpm-workspace.yaml) return 0 ;;
    esac
  done < <(git diff --name-only "$base" HEAD)
  return 1
}

run_worker() {
  local hook="$1" base="$2" current_base="$2" head started finished rc state
  mkdir -p "$RUNTIME"
  exec 9>"$LOCK"
  if ! flock -n 9; then
    exec 8>"$QUEUE_LOCK"
    flock 8
    exec 9>"$LOCK"
    if ! flock -n 9; then
      [[ -e "$PENDING" ]] || printf '%s\n' "$base" > "$PENDING"
      return 0
    fi
  fi

  while :; do
    head="$(git rev-parse --verify HEAD)"
    started="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    : > "$RUNTIME/warm-build-cache-run.log"
    write_status running "$hook" "$current_base" "$head" "$started" "" null
    set +e
    CI_PARITY_LOW_PRIORITY=1 bash .agent/scripts/ci-parity.sh --base "$current_base" --wait-lock 0 > "$RUNTIME/warm-build-cache-run.log" 2>&1
    rc=$?
    set -e
    tail -n 120 "$RUNTIME/warm-build-cache-run.log" > "$LOG"
    rm -f "$RUNTIME/warm-build-cache-run.log"
    finished="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    state=done
    (( rc == 0 )) || state=failed
    (( rc == 75 )) && state=skipped_busy
    write_status "$state" "$hook" "$current_base" "$head" "$started" "$finished" "$rc"
    exec 8>"$QUEUE_LOCK"
    flock 8
    if [[ -s "$PENDING" ]]; then
      current_base="$(head -n 1 "$PENDING")"
      rm -f "$PENDING"
      exec 8>&-
      continue
    fi
    flock -u 9
    exec 8>&-
    return 0
  done
}

if [[ "${1:-}" == "--worker" ]]; then
  shift
  run_worker "$1" "$2"
  exit
fi

hook="${1:-}"
shift || true
[[ "$hook" == "post-merge" || "$hook" == "post-rewrite" || "$hook" == "post-checkout" ]] || exit 0
dry_run=0
hook_args=()
for arg in "$@"; do
  if [[ "$arg" == "--dry-run" ]]; then
    dry_run=1
  else
    hook_args+=("$arg")
  fi
done
should_skip "$dry_run" "$hook" && exit 0
base="$(resolve_base "$hook" "${hook_args[@]}")" || exit 0
head="$(git rev-parse --verify --quiet HEAD)" || exit 0
[[ "$base" != "$head" ]] || exit 0
touches_build_target "$base" || exit 0

if (( dry_run )); then
  exec bash .agent/scripts/ci-parity.sh --base "$base" --wait-lock 0 --dry-run
fi

mkdir -p "$RUNTIME"
setsid nohup "$ROOT/.agent/scripts/warm-build-cache.sh" --worker "$hook" "$base" </dev/null >/dev/null 2>&1 &
exit 0

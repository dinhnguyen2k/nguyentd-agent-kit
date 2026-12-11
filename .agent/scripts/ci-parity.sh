#!/usr/bin/env bash
# ci-parity.sh - kiểm trước merge đúng những target GitLab CI sẽ build sau khi merge vào develop.
# Nguồn target: .gitlab/ci/build-backend.yml (BACKEND_PROJECT) và build-frontend.yml (package frontend/*).
# Một cửa build: chỉ chạy khi user yêu cầu rõ ràng (qua verifier/maintainer hoặc user tự chạy, AI_RULES.md §2); guard R8 chặn build trực tiếp.
#
#   bash .agent/scripts/ci-parity.sh [--base <ref>] [--force] [--dry-run] [--profile] [--prod-parity] [--wait-lock <sec>] [--backend-all | --scope <path>...] [--path <path>]... [--strict] [--contract <TASK>]...
#
# - Chọn target như rule `changes:` của CI; đổi BuildingBlocks, sln hoặc .gitlab-ci.yml thì build mọi service.
# - Chế độ scoped (--scope/--path): chỉ build target thuộc scope chỉ định để feedback nhanh.
# - Mặc định chạy chế độ nhanh (`tsgo` + Vite fast-check + tối đa 12 luồng CPU) để rút ngắn thời gian chờ local và cổng MR.
# - Chỉ bật `--prod-parity` / `--strict` khi cần đối chiếu bundler production hoặc `tsc -b --cold` theo yêu cầu rõ.
# - Nhớ kết quả theo fingerprint của từng target: input không đổi thì không build lại, kể cả khi đang đỏ.
# - Khoá flock: mặc định thoát 75 ngay nếu đang bận; truyền `--wait-lock <sec>` để chờ kernel đánh thức.
# - Task-bound gate dùng lặp --contract cho toàn bộ outstanding slice của cùng task/repo/worktree.
# - --backend-all: dev build toàn backend kể cả khi source không đổi; không dùng với --scope/--path/--contract.
# - --profile: bật ghi log nhị phân (.binlog) cho backend target được chọn để chẩn đoán hiệu năng build.
#   LƯU Ý BẢO MẬT: binlog chứa chi tiết môi trường và quá trình build, chỉ lưu nội bộ trong thư mục run, không commit hay chia sẻ ra ngoài.
# - Gom các service backend thành một `.slnf`/`.sln` với MSBuild `-m` (kèm `<Svc>.Migrations` khi Data/Migrations đổi).
# - Hỗ trợ chạy 1 backend target song song với hàng đợi frontend LPT an toàn theo ngân sách RAM/CPU.
# Backend build Debug qua backend/fast-build.sh: backend/src không có `#if DEBUG` và không bật
# TreatWarningsAsErrors, nên lỗi compile trùng với `-c Release` của CI mà vẫn dùng lại cache local.
# Exit: 0 xanh, 1 đỏ, 2 sai tham số hoặc thiếu công cụ, 75 đang có lần chạy khác.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

VERSION="9"
CONTRACTS=()
BASE="HEAD"
FORCE=0
DRY_RUN=0
STRICT=0
PROD_PARITY=0
BACKEND_ALL=0
PROFILE=0
WAIT_LOCK=0
SCOPES=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --base)
      [[ $# -ge 2 && -n "$2" ]] || { echo "ci-parity: --base cần một ref" >&2; exit 2; }
      BASE="$2"
      shift 2
      ;;
    --wait-lock)
      [[ $# -ge 2 && "$2" =~ ^[0-9]+$ ]] || { echo "ci-parity: --wait-lock cần số giây nguyên >= 0" >&2; exit 2; }
      WAIT_LOCK="$2"
      shift 2
      ;;
    --force) FORCE=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --strict) STRICT=1; shift ;;
    --prod-parity) PROD_PARITY=1; shift ;;
    --fast) shift ;;
    --backend-all) BACKEND_ALL=1; shift ;;
    --profile) PROFILE=1; shift ;;
    --contract)
      [[ $# -ge 2 && -n "$2" ]] || { echo "ci-parity: --contract cần một đường dẫn không rỗng" >&2; exit 2; }
      CONTRACTS+=("$2"); shift 2 ;;
    --scope|--path)
      [[ $# -ge 2 && -n "$2" ]] || { echo "ci-parity: $1 cần một đường dẫn không rỗng" >&2; exit 2; }
      SCOPES+=("$2")
      shift 2
      ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) echo "ci-parity: tham số không hợp lệ: $1" >&2; exit 2 ;;
  esac
done

if (( BACKEND_ALL )); then
  if (( ${#SCOPES[@]} || ${#CONTRACTS[@]} )); then
    echo "ci-parity: --backend-all là dev build riêng, không dùng với --scope/--path/--contract" >&2
    exit 2
  fi
  SCOPES=(backend)
fi

BASE_SHA="$(git rev-parse --verify --quiet "$BASE^{commit}")" || { echo "ci-parity: ref không hợp lệ: $BASE" >&2; exit 2; }
SCOPED_MODE=0
if [[ ${#SCOPES[@]} -gt 0 ]]; then
  SCOPED_MODE=1
  for idx in "${!SCOPES[@]}"; do
    s="${SCOPES[$idx]}"
    while [[ "$s" == */ && "$s" != "/" ]]; do
      s="${s%/}"
    done
    while [[ "$s" == ./* ]]; do
      s="${s#./}"
    done
    if [[ -z "$s" || "$s" == /* || "$s" == *".."* ]]; then
      echo "ci-parity: đường dẫn scope không hợp lệ (phải là đường dẫn tương đối trong repo): '$s'" >&2
      exit 2
    fi
    if ! { [[ -e "$s" ]] || git ls-files --error-unmatch "$s" >/dev/null 2>&1 || git -c core.quotepath=false diff --name-only "$BASE_SHA" -- "$s" 2>/dev/null | grep -q . ; }; then
      echo "ci-parity: đường dẫn scope không tồn tại hoặc không khớp trong repo: '$s'" >&2
      exit 2
    fi
    SCOPES[$idx]="$s"
  done
fi
if (( SCOPED_MODE == 1 )); then
  RUN_MODE="scoped"
  CACHE_PREFIX="scoped_"
else
  RUN_MODE="full"
  CACHE_PREFIX=""
fi

OUT_DIR=".agent/reports/ci-parity"
CACHE_DIR="$OUT_DIR/cache"
LOCK_FILE=".agent/scratch/.runtime/ci-parity.lock"

now_ms() {
  if [[ -n "${EPOCHREALTIME:-}" ]]; then
    local t="${EPOCHREALTIME/./}"
    printf '%s\n' "${t:0:13}"
  else
    date +%s%3N
  fi
}

RUNTIME_LOG_DIR=""
RUNTIME_SLNF=""
LOG_DIR=""
EVIDENCE_PUBLISHED=0
ACTIVE_PIDS=()
cleanup_runtime() {
  trap '' INT TERM
  local p
  for p in "${ACTIVE_PIDS[@]:-}"; do
    [[ -n "$p" ]] && { kill -TERM -- -"$p" 2>/dev/null || kill -TERM "$p" 2>/dev/null || true; }
  done
  if [[ ${#ACTIVE_PIDS[@]} -gt 0 ]]; then
    sleep 0.1
    for p in "${ACTIVE_PIDS[@]:-}"; do
      if [[ -n "$p" ]] && kill -0 "$p" 2>/dev/null; then
        kill -KILL -- -"$p" 2>/dev/null || kill -KILL "$p" 2>/dev/null || true
      fi
    done
    for p in "${ACTIVE_PIDS[@]:-}"; do
      [[ -n "$p" ]] && wait "$p" 2>/dev/null || true
    done
  fi
  if [[ -n "${RUNTIME_LOG_DIR:-}" && -d "${RUNTIME_LOG_DIR:-}" ]]; then
    rm -rf "$RUNTIME_LOG_DIR"
  fi
  if [[ -n "${RUNTIME_SLNF:-}" && -f "${RUNTIME_SLNF:-}" ]]; then
    rm -f "$RUNTIME_SLNF"
  fi
  if (( ! EVIDENCE_PUBLISHED )) && [[ -n "${LOG_DIR:-}" && -d "${LOG_DIR:-}" ]]; then
    rm -rf "$LOG_DIR"
  fi
}
trap cleanup_runtime EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

COGAIN_FAST_EXEC="${COGAIN_FAST_BIN:-${XDG_DATA_HOME:-$HOME/.local/share}/cogain-agent/bin/cogain-fast}"
run_cogain_fast() {
  if [[ -x "$COGAIN_FAST_EXEC" ]]; then
    "$COGAIN_FAST_EXEC" "$@"
  else
    bash "$ROOT/.agent/scripts/cogain-fast.sh" "$@"
  fi
}

# cogain-fast xử lý JSON, publish immutable và kiểm reference.
# Đường dẫn evidence không được ghép thành JSON qua shell.
evidence() {
  local command="$1"; shift
  run_cogain_fast ci-evidence "$ROOT" "$command" "$@" --contracts "${CONTRACTS[@]}"
}

if [[ ${#CONTRACTS[@]} -gt 0 ]]; then
  evidence preflight >/dev/null || exit 2
fi

begin_evidence() {
  mkdir -p "$CACHE_DIR" "${LOCK_FILE%/*}" "$OUT_DIR/logs"
  exec 9>"$LOCK_FILE"
  if (( WAIT_LOCK > 0 )); then
    flock -w "$WAIT_LOCK" 9 || { echo "ci-parity: hết thời gian chờ ${WAIT_LOCK}s cho khoá $LOCK_FILE." >&2; exit 75; }
  else
    flock -n 9 || { echo "ci-parity: lần chạy khác đang giữ khoá $LOCK_FILE; không xếp hàng." >&2; exit 75; }
  fi
  # Giải ref BASE lại sau khi đã giữ khoá để snapshot, diff, chọn target và fingerprint dùng cùng 1 trạng thái workspace.
  BASE_SHA="$(git rev-parse --verify --quiet "$BASE^{commit}")" || { echo "ci-parity: ref không hợp lệ: $BASE" >&2; exit 2; }
  LOG_DIR="$(mktemp -d "$OUT_DIR/logs/$(date +%Y%m%d-%H%M%S)-XXXXXXXX")"
  RUN_ID="${LOG_DIR##*/}"
  RUNTIME_LOG_DIR="$(mktemp -d ".agent/scratch/.runtime/ci-parity-$RUN_ID-XXXXXX")"
  CURRENT_IDENTITY="$(evidence snapshot "$LOG_DIR")"
  if [[ ${#SCOPES[@]} -gt 0 ]]; then
    printf '%s\0' "${SCOPES[@]}" > "$LOG_DIR/scopes.bin"
  else
    : > "$LOG_DIR/scopes.bin"
  fi
  : > "$LOG_DIR/outside.bin"
}
write_outside_evidence() {
  (( DRY_RUN )) && return 0
  if [[ ${#OUT_SCOPE_FILES[@]} -gt 0 ]]; then
    printf '%s\0' "${OUT_SCOPE_FILES[@]}" > "$LOG_DIR/outside.bin"
  else
    : > "$LOG_DIR/outside.bin"
  fi
}
publish_evidence() {
  local result
  result="$(evidence publish "$LOG_DIR" "$LOG_DIR/source-before.json" "$BASE_SHA" "$BASE" "$RUN_MODE" "$1" "$LOG_DIR/scopes.bin" "$LOG_DIR/outside.bin")"
  EVIDENCE_PUBLISHED=1
  evidence retain
  [[ "$result" != source-changed ]] || { echo "ci-parity: source thay đổi trong lần chạy; không chứng nhận pass." >&2; exit 1; }
}

# Với lượt chạy thật, lấy khoá và chụp source-before TRƯỚC khi đọc diff, chọn target và tính fingerprint.
(( DRY_RUN )) || begin_evidence

# File đổi so với base: tracked (đã hoặc chưa stage) cộng untracked không bị ignore (NUL-safe cho UTF-8/khoảng trắng).
mapfile -d '' -t CHANGED < <({ git -c core.quotepath=false diff --name-only -z "$BASE_SHA"; git -c core.quotepath=false ls-files -z --others --exclude-standard; } | LC_ALL=C sort -zu)

IN_SCOPE_FILES=()
OUT_SCOPE_FILES=()
if (( SCOPED_MODE )); then
  if git ls-files -u | grep -q .; then
    echo "ci-parity: phát hiện git merge conflict chưa giải quyết trong workspace" >&2
    exit 2
  fi

  for f in "${CHANGED[@]}"; do
    [[ -n "$f" ]] || continue
    in_s=0
    for s in "${SCOPES[@]}"; do
      if [[ "$f" == "$s" || "$f" == "$s/"* ]]; then
        in_s=1
        break
      fi
    done
    if (( in_s )); then
      IN_SCOPE_FILES+=("$f")
    else
      OUT_SCOPE_FILES+=("$f")
    fi
  done
  write_outside_evidence

  if [[ ${#IN_SCOPE_FILES[@]} -eq 0 ]] && (( ! BACKEND_ALL )); then
    echo "ci-parity: không có thay đổi nào trong scope đã khai báo: ${SCOPES[*]}" >&2
    echo "ci-parity: các file thay đổi hiện tại nằm ngoài scope (${#OUT_SCOPE_FILES[@]} file)." >&2
    if (( ! DRY_RUN )); then publish_evidence not-applicable; fi
    exit 2
  fi

  if [[ ${#OUT_SCOPE_FILES[@]} -gt 0 ]]; then
    if (( STRICT )); then
      echo "ci-parity: [strict] phát hiện ${#OUT_SCOPE_FILES[@]} file thay đổi ngoài scope. Dừng tiến trình." >&2
      exit 2
    else
      echo "ci-parity [scoped]: CHẾ ĐỘ FEEDBACK CỤC BỘ (Scope: ${SCOPES[*]})"
      echo "ci-parity [scoped]: CẢNH BÁO: Phát hiện ${#OUT_SCOPE_FILES[@]} file thay đổi NGOÀI scope đã khai báo:"
      for ((j=0; j<${#OUT_SCOPE_FILES[@]} && j<10; j++)); do
        echo "  - ${OUT_SCOPE_FILES[j]}"
      done
      if [[ ${#OUT_SCOPE_FILES[@]} -gt 10 ]]; then
        echo "  ... và $(( ${#OUT_SCOPE_FILES[@]} - 10 )) file khác."
      fi
      echo "ci-parity [scoped]: LƯU Ý: Các thay đổi ngoài scope bị bỏ qua cho lần chạy này."
      echo "ci-parity [scoped]: KẾT QUẢ NÀY CHỈ DÙNG CHO PHẢN HỒI NỘI BỘ, KHÔNG THAY THẾ MERGE GATE!"
    fi
  fi
else
  if [[ ${#CHANGED[@]} -eq 0 ]]; then
    if (( PROFILE )); then
      echo "ci-parity: --profile yêu cầu ít nhất một target backend được chọn" >&2
      exit 2
    fi
    echo "ci-parity: không có thay đổi so với $BASE (${BASE_SHA:0:9})."
    if (( ! DRY_RUN )); then publish_evidence not-applicable; fi
    exit 0
  fi
fi

# Xây bảng băm O(|F|) một lượt duy nhất cho tra cứu O(1) theo exact path & prefix (đến 5 tầng thư mục)
declare -A CHANGED_EXACT_MAP=()
declare -A CHANGED_PREFIX_MAP=()
for f in "${CHANGED[@]}"; do
  [[ -n "$f" ]] || continue
  CHANGED_EXACT_MAP["$f"]=1
  _cur="$f"
  _lvl=0
  while [[ "$_cur" == */* ]] && (( _lvl < 5 )); do
    _dir="${_cur%/*}"
    [[ -z "$_dir" ]] && break
    _pref="${_dir}/"
    CHANGED_PREFIX_MAP["$_pref"]=1
    # Đi theo chiều ngược: cắt từng đoạn từ đầu sẽ chuẩn hơn nếu có >5 tầng; rút từ đầu bên dưới
    _cur="$_dir"
    _lvl=$((_lvl + 1))
  done
  # Bổ sung 5 tầng từ trái sang phải bằng tách chuỗi trực tiếp để đảm bảo tầng 1..5 luôn đúng bất kể độ sâu file
  _rest="$f"
  _acc=""
  _depth=0
  while [[ "$_rest" == */* ]] && (( _depth < 5 )); do
    _seg="${_rest%%/*}"
    _acc="${_acc}${_seg}/"
    CHANGED_PREFIX_MAP["$_acc"]=1
    _rest="${_rest#*/}"
    _depth=$((_depth + 1))
  done
done

changed_under() {
  [[ -n "${CHANGED_PREFIX_MAP["$1"]:-}" ]]
}

changed_exact() {
  [[ -n "${CHANGED_EXACT_MAP["$1"]:-}" ]]
}

T_NAME=()
T_ROOTS=()
T_KIND=()
T_ARGS=()
# add_target <tên> <roots cách nhau bởi dấu cách> <kind> [args...]
add_target() {
  T_NAME+=("$1")
  T_ROOTS+=("$2")
  T_KIND+=("$3")
  T_ARGS+=("${*:4}")
}
target_matches_scope() {
  local target_root="$1"
  local clean_root="${target_root%/}"
  local s
  for s in "${SCOPES[@]}"; do
    if [[ "$clean_root" == "$s" || "$clean_root" == "$s/"* || "$s" == "$target_root"* || "$s" == "$clean_root" ]]; then
      return 0
    fi
  done
  return 1
}

lockfile_scope_match() {
  local s
  for s in "${SCOPES[@]}"; do
    case "$s" in
      package.json|pnpm-lock.yaml|pnpm-workspace.yaml|frontend/*/package.json|frontend|frontend/\*)
        return 0
        ;;
    esac
  done
  return 1
}

# Lockfile: CI chạy `pnpm install --frozen-lockfile`, đỏ khi package.json lệch pnpm-lock.yaml.
MANIFESTS="package.json pnpm-lock.yaml pnpm-workspace.yaml $(printf '%s ' frontend/*/package.json)"
if (( ! SCOPED_MODE )) || lockfile_scope_match; then
  for f in "${CHANGED[@]}"; do
    case "$f" in
      package.json|pnpm-lock.yaml|pnpm-workspace.yaml|frontend/*/package.json)
        add_target "fe:lockfile" "$MANIFESTS" lockfile
        break
        ;;
    esac
  done
fi

# Backend: mỗi BACKEND_PROJECT của CI build khi thư mục service của nó đổi, hoặc khi đổi phần dùng chung.
be_common=0
if (( BACKEND_ALL )) || changed_under "backend/src/BuildingBlocks/" || changed_exact "backend/CogainSolution.sln" || changed_exact ".gitlab-ci.yml"; then
  be_common=1
fi
mapfile -t BE_PROJECTS < <(sed -n 's/^[[:space:]]*BACKEND_PROJECT:[[:space:]]*//p' .gitlab/ci/build-backend.yml)
BE_SELECTED=()
BE_ROOTS=""
for proj in "${BE_PROJECTS[@]}"; do
  proj="${proj//[[:space:]]/}"
  [[ -n "$proj" ]] || continue
  svc_root="${proj%/*/*}/"
  if { (( ! SCOPED_MODE )) || target_matches_scope "$svc_root"; } && { (( be_common )) || changed_under "$svc_root"; }; then
    BE_SELECTED+=("$proj")
    BE_ROOTS+="$svc_root "
  fi
done
BE_COMMON_INPUTS=".agent/scripts/ci-parity.sh backend/fast-build.sh backend/Directory.Build.props .editorconfig backend/.editorconfig .gitlab/ci/build-backend.yml backend/src/BuildingBlocks/ backend/CogainSolution.sln backend/.local-aspire/dev-run.slnf"
if (( ${#BE_SELECTED[@]} > 1 && ${#BE_SELECTED[@]} == ${#BE_PROJECTS[@]} )); then
  add_target "be:solution" \
    "${BE_ROOTS}${BE_COMMON_INPUTS}" \
    backend "backend/CogainSolution.sln"
elif (( ${#BE_SELECTED[@]} > 0 )); then
  BE_ALL_PROJS=()
  BE_MIG_ROOTS=""
  for proj in "${BE_SELECTED[@]}"; do
    BE_ALL_PROJS+=("$proj")
    svc_root="${proj%/*/*}/"
    svc_name="${svc_root%/}"
    svc_name="${svc_name##*/}"
    mig_csproj="${svc_root}${svc_name}.Migrations/${svc_name}.Migrations.csproj"
    if [[ -f "$mig_csproj" ]] && { changed_under "${svc_root}${svc_name}.Data/" || changed_under "${svc_root}${svc_name}.Migrations/"; }; then
      BE_ALL_PROJS+=("$mig_csproj")
      BE_MIG_ROOTS+="$mig_csproj "
    fi
  done
  if (( ${#BE_ALL_PROJS[@]} == 1 )); then
    proj="${BE_ALL_PROJS[0]}"
    svc_root="${proj%/*/*}/"
    proj_base="${proj##*/}"
    proj_base="${proj_base%.csproj}"
    add_target "be:$proj_base" \
      "$svc_root ${BE_COMMON_INPUTS}" \
      backend "$proj"
  else
    BE_TARGET_NAME="be:selected"
    if (( ${#BE_SELECTED[@]} == 1 )); then
      first_base="${BE_SELECTED[0]##*/}"
      BE_TARGET_NAME="be:${first_base%.csproj}+migrations"
    fi
    add_target "$BE_TARGET_NAME" \
      "${BE_ROOTS}${BE_MIG_ROOTS}${BE_COMMON_INPUTS}" \
      backend "__MULTI_SLNF__" "${BE_ALL_PROJS[@]}"
  fi
fi

# Frontend: CI build package đổi và package phụ thuộc (`...[HEAD^1]`); mọi app phụ thuộc frontend/shared.
fe_shared=0
changed_under "frontend/shared/" && fe_shared=1
FE_COMMON_INPUTS="frontend/shared/ $MANIFESTS frontend/fast-check.sh .agent/harness/fastcheck/vite.fastcheck.config.mjs"
app_needs_routes() {
  local app="$1"
  (( STRICT )) || (( PROD_PARITY )) && return 0
  [[ ! -f "frontend/$app/src/routeTree.gen.ts" ]] && return 0
  changed_exact "frontend/$app/package.json" && return 0
  changed_exact "frontend/$app/vite.config.ts" && return 0
  changed_exact "frontend/$app/tsr.config.json" && return 0
  changed_exact "frontend/$app/tsconfig.json" && return 0
  changed_exact "frontend/$app/tsconfig.app.json" && return 0
  changed_exact "pnpm-lock.yaml" && return 0
  changed_exact "package.json" && return 0
  changed_exact "pnpm-workspace.yaml" && return 0
  local _routes_prefix="frontend/$app/src/routes/"
  local _f _rel
  local _ignore_re='(^|/)([-_](components|hooks|lib|utils|types|helpers|schema|schemas|context))(/|\.[jt]sx?$|$)|\.schema\.ts$|-board\.tsx$|\.(test|spec)\.[jt]sx?$'
  for _f in "${CHANGED[@]}"; do
    [[ "$_f" == "$_routes_prefix"* ]] || continue
    _rel="${_f#"$_routes_prefix"}"
    [[ "$_rel" =~ $_ignore_re ]] && continue
    return 0
  done
  return 1
}
for pkg_json in frontend/*/package.json; do
  app="${pkg_json#frontend/}"
  app="${app%/package.json}"
  [[ "$app" == "shared" ]] && continue
  if { (( ! SCOPED_MODE )) || target_matches_scope "frontend/$app/"; } && { (( fe_shared )) || changed_under "frontend/$app/"; }; then
    fe_extra_args=()
    if app_needs_routes "$app"; then
      fe_extra_args+=(--routes)
    fi
    if (( STRICT )); then
      add_target "fe:$app" "frontend/$app/" frontend "$app" "${fe_extra_args[@]}" --prod-parity --tsc-build --cold
    elif (( PROD_PARITY )); then
      add_target "fe:$app" "frontend/$app/" frontend "$app" "${fe_extra_args[@]}" --prod-parity
    else
      add_target "fe:$app" "frontend/$app/" frontend "$app" "${fe_extra_args[@]}"
    fi
  fi
done

if [[ ${#T_NAME[@]} -eq 0 ]]; then
  if (( PROFILE )); then
    echo "ci-parity: --profile yêu cầu ít nhất một target backend được chọn" >&2
    exit 2
  fi
  if (( ! DRY_RUN )); then publish_evidence not-applicable; fi
  if (( SCOPED_MODE )); then
    echo "ci-parity: scope '${SCOPES[*]}' không ánh xạ tới bất kỳ target build nào được định nghĩa" >&2
    exit 2
  else
    echo "ci-parity: thay đổi không chạm target nào CI sẽ build (base ${BASE_SHA:0:9})."
    exit 0
  fi
fi

if (( PROFILE )); then
  has_backend=0
  for k in "${T_KIND[@]}"; do
    if [[ "$k" == "backend" ]]; then
      has_backend=1
      break
    fi
  done
  if (( ! has_backend )); then
    echo "ci-parity: --profile yêu cầu ít nhất một target backend được chọn" >&2
    exit 2
  fi
fi

HAS_BACKEND=0
HAS_FRONTEND=0
HAS_FRONTEND_OR_LOCKFILE=0
for k in "${T_KIND[@]}"; do
  [[ "$k" == "backend" ]] && HAS_BACKEND=1
  [[ "$k" == "frontend" ]] && HAS_FRONTEND=1
  [[ "$k" == "frontend" || "$k" == "lockfile" ]] && HAS_FRONTEND_OR_LOCKFILE=1
done

# Kiểm runner cục bộ một lần sau khi biết target để báo lỗi setup gọn, không ghi negative-cache lỗi compile giả.
MISSING_RUNNERS=()
(( HAS_BACKEND )) && [[ ! -f backend/fast-build.sh ]] && MISSING_RUNNERS+=("backend/fast-build.sh")
(( HAS_FRONTEND )) && [[ ! -f frontend/fast-check.sh ]] && MISSING_RUNNERS+=("frontend/fast-check.sh")
if [[ ${#MISSING_RUNNERS[@]} -gt 0 ]]; then
  if (( DRY_RUN )); then
    echo "ci-parity [setup-warn]: thiếu runner cục bộ: ${MISSING_RUNNERS[*]}" >&2
  else
    echo "ci-parity [setup]: thiếu runner cục bộ bắt buộc: ${MISSING_RUNNERS[*]}" >&2
    echo "ci-parity [setup]: worktree chưa đủ script build/check cục bộ; dừng sớm (exit 2) và không ghi negative-cache lỗi compile giả." >&2
    exit 2
  fi
fi

NODE_VERSION=""
DOTNET_VERSION=""
PNPM_VERSION=""
TSGO_VERSION=""
RESOLVED_TSGO_BIN=""
EXPECTED_TSGO_VERSION="7.0.0-dev.20260707.2"

NODE_VERSION="$(node -v 2>/dev/null || echo "missing")"
if (( HAS_BACKEND )); then
  DOTNET_VERSION="$(dotnet --version 2>/dev/null || echo "missing")"
  [[ "$DOTNET_VERSION" != "missing" ]] && export COGAIN_DOTNET_VER="$DOTNET_VERSION"
fi
if (( HAS_FRONTEND_OR_LOCKFILE )); then
  PNPM_VERSION="$(pnpm --version 2>/dev/null || echo "missing")"
  tsgo_re="(^|[[:space:]])${EXPECTED_TSGO_VERSION//./\\.}([[:space:]]|$)"
  for tsgo_cand in "${COGAIN_TSGO_BIN:-}" "$(command -v tsgo 2>/dev/null || true)" "${HOME:-}/.local/share/agy-lsp/tsgo-lib/tsgo"; do
    if [[ -n "$tsgo_cand" && -x "$tsgo_cand" ]]; then
      cand_ver="$("$tsgo_cand" --version 2>/dev/null || true)"
      cand_ver="${cand_ver%%$'\n'*}"
      if [[ "$cand_ver" =~ $tsgo_re ]]; then
        TSGO_VERSION="$cand_ver"
        RESOLVED_TSGO_BIN="$tsgo_cand"
        break
      fi
    fi
  done
  if [[ -n "$RESOLVED_TSGO_BIN" ]]; then
    export COGAIN_TSGO_BIN="$RESOLVED_TSGO_BIN"
    export COGAIN_TSGO_BIN_VERIFIED=1
  else
    TSGO_VERSION="dlx-${EXPECTED_TSGO_VERSION}"
  fi
fi

TOOLCHAIN_FILES=(
  ".agent/scripts/ci-parity.sh"
  "backend/fast-build.sh"
  "backend/Directory.Build.props"
  "backend/.local-aspire/dev-run.slnf"
  ".editorconfig"
  "backend/.editorconfig"
  "frontend/fast-check.sh"
  ".agent/harness/fastcheck/vite.fastcheck.config.mjs"
)
TOOLCHAIN_DIGEST="$(
  for _tf in "${TOOLCHAIN_FILES[@]}"; do
    printf '%s\0' "$_tf"
    if [[ -f "$_tf" ]]; then
      sha256sum "$_tf" | cut -d' ' -f1
    else
      printf 'MISSING\n'
    fi
  done | sha256sum | cut -c1-16
)"

declare -A FE_FP_MAP=()
precompute_fe_fingerprints() {
  local fe_apps=() i
  for i in "${!T_NAME[@]}"; do
    [[ "${T_KIND[$i]}" == "frontend" ]] && fe_apps+=("${T_NAME[$i]#fe:}")
  done
  [[ ${#fe_apps[@]} -gt 0 ]] || return 0
  local app fp
  while read -r app fp; do
    [[ -n "$app" && -n "$fp" ]] && FE_FP_MAP["$app"]="$fp"
  done < <(
    run_cogain_fast sh-accel fe-fingerprints \
      --base "$BASE_SHA" \
      --version "$VERSION" \
      --mode "$RUN_MODE" \
      --strict "$STRICT" \
      --prod "$PROD_PARITY" \
      --node "$NODE_VERSION" \
      --pnpm "$PNPM_VERSION" \
      --tsgo "$TSGO_VERSION" \
      --toolchain "$TOOLCHAIN_DIGEST" \
      --shared-inputs "$FE_COMMON_INPUTS" \
      "${fe_apps[@]}"
  )
}

fingerprint() {
  local kind="$1"
  shift
  if [[ "$kind" == "frontend" ]]; then
    local app="${1#frontend/}"
    app="${app%/}"
    if [[ -n "${FE_FP_MAP["$app"]:-}" ]]; then
      printf '%s\n' "${FE_FP_MAP["$app"]}"
      return 0
    fi
  fi
  {
    printf 'v%s %s mode=%s strict=%s prod=%s node=%s toolchain=%s\n' "$VERSION" "$BASE_SHA" "$RUN_MODE" "$STRICT" "$PROD_PARITY" "$NODE_VERSION" "$TOOLCHAIN_DIGEST"
    case "$kind" in
      backend)
        printf 'dotnet=%s\n' "$DOTNET_VERSION"
        git -c core.quotepath=false diff --binary "$BASE_SHA" -- "$@"
        git -c core.quotepath=false ls-files -z --others --exclude-standard -- "$@" | LC_ALL=C sort -zu | xargs -0 -r sha256sum
        ;;
      lockfile)
        printf 'pnpm=%s\n' "$PNPM_VERSION"
        git -c core.quotepath=false diff --binary "$BASE_SHA" -- "$@"
        git -c core.quotepath=false ls-files -z --others --exclude-standard -- "$@" | LC_ALL=C sort -zu | xargs -0 -r sha256sum
        ;;
    esac
  } | sha256sum | cut -c1-16
}

precompute_fe_fingerprints
echo "ci-parity base=$BASE (${BASE_SHA:0:9}) mode=$RUN_MODE targets: ${T_NAME[*]}"

if (( DRY_RUN )); then
  CURRENT_IDENTITY="$(evidence identity)"
  for i in "${!T_NAME[@]}"; do
    name="${T_NAME[$i]}"
    kind="${T_KIND[$i]}"
    read -r -a roots <<< "${T_ROOTS[$i]}"
    fp="$(fingerprint "$kind" "${roots[@]}")"
    key="$CACHE_DIR/${CACHE_PREFIX}${name//[:\/]/_}-$fp"
    state="cần build"
    skip_cache=0
    (( FORCE )) && skip_cache=1
    if (( PROFILE )) && [[ "$kind" == backend ]]; then
      skip_cache=1
    fi
    if (( ! skip_cache )); then
      for s in ok fail; do
        if [[ -f "$key.$s" ]] && evidence cache "$key.$s" "$name" "$fp" "$RUN_MODE" "$CURRENT_IDENTITY" >/dev/null 2>&1; then
          [[ "$s" == ok ]] && state="đã xanh"
          [[ "$s" == fail ]] && state="đã đỏ"
          break
        fi
      done
    fi
    echo "  $name [$fp] $state"
  done
  exit 0
fi

LOW=()
if (( ${CI_PARITY_LOW_PRIORITY:-0} )); then
  LOW=(nice -n 10)
  command -v ionice >/dev/null 2>&1 && LOW=(ionice -c 2 -n 7 nice -n 10)
fi
export DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1
TARGET_TIMEOUT="${CI_PARITY_TARGET_TIMEOUT:-600}"

build_partial_slnf() {
  local slnf_out="$1"
  shift
  run_cogain_fast sh-accel slnf --root "$ROOT" --out "$slnf_out" "$@"
}

compute_slnf_path() {
  local slnf_key
  slnf_key="$(printf '%s\n' "$@" | sort -u | sha256sum | cut -c1-12)"
  echo "$ROOT/backend/obj/.ci-parity-${slnf_key}.slnf"
}

run_with_timeout() {
  if (( TARGET_TIMEOUT > 0 )) && command -v timeout >/dev/null 2>&1; then
    "${LOW[@]}" timeout --kill-after=10s "$TARGET_TIMEOUT" "$@"
  else
    "${LOW[@]}" "$@"
  fi
}

# Thiếu script local thì target đỏ kèm lý do, không chặn các target khác.
BE_THREADS="-m"
run_target() {
  local kind="$1"
  shift
  case "$kind" in
    lockfile) run_with_timeout pnpm install --frozen-lockfile 9>&- ;;
    backend)
      [[ -f backend/fast-build.sh ]] || { echo "ci-parity: thiếu backend/fast-build.sh"; return 1; }
      local proj="$1"
      shift
      local extra_tail=()
      local arg projs=()
      if [[ "$proj" == "__MULTI_SLNF__" ]]; then
        for arg in "$@"; do
          if [[ "$arg" == -bl:* ]]; then
            extra_tail+=("$arg")
          else
            projs+=("$arg")
          fi
        done
        local slnf_path="${RUNTIME_SLNF:-}"
        [[ -n "$slnf_path" ]] || slnf_path="$(compute_slnf_path "${projs[@]}")"
        build_partial_slnf "$slnf_path" "${projs[@]}"
        run_with_timeout bash backend/fast-build.sh "$slnf_path" "$BE_THREADS" /nodeReuse:false "${extra_tail[@]}" 9>&-
      else
        run_with_timeout bash backend/fast-build.sh "$proj" "$BE_THREADS" /nodeReuse:false "$@" 9>&-
      fi
      ;;
    frontend)
      [[ -f frontend/fast-check.sh ]] || { echo "ci-parity: thiếu frontend/fast-check.sh"; return 1; }
      run_with_timeout bash frontend/fast-check.sh "$@" 9>&-
      ;;
  esac
}

FAILED=0
T_FP=()
T_KEY=()
T_FILE=()
LOCKFILE_IDX=""
BE_IDXS=()
FE_IDXS=()

# 1. Kiểm cache cho tất cả target trước
for i in "${!T_NAME[@]}"; do
  name="${T_NAME[$i]}"
  kind="${T_KIND[$i]}"
  read -r -a roots <<< "${T_ROOTS[$i]}"
  fp="$(fingerprint "$kind" "${roots[@]}")"
  key="$CACHE_DIR/${CACHE_PREFIX}${name//[:\/]/_}-$fp"
  target_file="$LOG_DIR/${name//[:\/]/_}.target.json"
  T_FP+=("$fp")
  T_KEY+=("$key")
  T_FILE+=("$target_file")

  skip_cache=0
  (( FORCE )) && skip_cache=1
  if (( PROFILE )) && [[ "$kind" == backend ]]; then
    skip_cache=1
  fi

  if (( ! skip_cache )); then
    for cached_status in ok fail; do
      if [[ -f "$key.$cached_status" ]] && evidence cache "$key.$cached_status" "$name" "$fp" "$RUN_MODE" "$CURRENT_IDENTITY" > "$target_file.tmp" 2>/dev/null; then
        mv "$target_file.tmp" "$target_file"
        echo "[cached] $name $cached_status"
        [[ "$cached_status" != fail ]] || FAILED=1
        break
      fi
    done
    rm -f "$target_file.tmp"
    [[ ! -f "$target_file" ]] || continue
  fi

  case "$kind" in
    lockfile) LOCKFILE_IDX="$i" ;;
    backend) BE_IDXS+=("$i") ;;
    frontend) FE_IDXS+=("$i") ;;
  esac
done

record_target_result() {
  local idx="$1"
  local rc="$2"
  local duration_ms="$3"
  local name="${T_NAME[$idx]}"
  local kind="${T_KIND[$idx]}"
  local fp="${T_FP[$idx]}"
  local target_file="${T_FILE[$idx]}"
  local safe_name="${name//[:\/]/_}"
  local runtime_log="$RUNTIME_LOG_DIR/${safe_name}.log"
  local durable_log="$LOG_DIR/${safe_name}.log"
  local runtime_binlog="$ROOT/$RUNTIME_LOG_DIR/${safe_name}.binlog"
  local durable_binlog="$LOG_DIR/${safe_name}.binlog"

  mv "$runtime_log" "$durable_log"
  if (( rc == 124 )); then
    echo "ci-parity: target '$name' vượt quá timeout ${TARGET_TIMEOUT}s." >> "$durable_log"
  fi
  local secs=$(( duration_ms / 1000 ))
  local target_binlog_ref=""
  if (( PROFILE )) && [[ "$kind" == backend ]]; then
    if [[ -f "$runtime_binlog" ]]; then
      mv "$runtime_binlog" "$durable_binlog"
      target_binlog_ref="$durable_binlog"
    elif (( rc == 0 )); then
      echo "ci-parity: thiếu file binlog sau khi build thành công: $runtime_binlog" >> "$durable_log"
      rc=1
    fi
  fi

  if (( rc == 0 )); then
    echo "[run]    $name PASS ${duration_ms}ms (${secs}s)"
    evidence target "$target_file" "$name" "$fp" pass "$durable_log" "$secs" "$duration_ms" "$target_binlog_ref"
  else
    echo "[run]    $name FAIL ${duration_ms}ms (${secs}s)"
    (( ${CI_PARITY_SUPPRESS_FAIL_TAIL:-0} )) || tail -n 40 "$durable_log" | sed 's/^/    /'
    evidence target "$target_file" "$name" "$fp" fail "$durable_log" "$secs" "$duration_ms" "$target_binlog_ref"
    FAILED=1
  fi
}

record_blocked_target() {
  local idx="$1"
  local reason="$2"
  local name="${T_NAME[$idx]}"
  local fp="${T_FP[$idx]}"
  local target_file="${T_FILE[$idx]}"
  local safe_name="${name//[:\/]/_}"
  local runtime_log="$RUNTIME_LOG_DIR/${safe_name}.log"
  local durable_log="$LOG_DIR/${safe_name}.log"

  mv "$runtime_log" "$durable_log"
  echo "[blocked] $name (${reason})"
  evidence target "$target_file" "$name" "$fp" blocked "$durable_log" 0 0 ""
  FAILED=1
}

available_mem_mb_ci() {
  local k v unit
  while read -r k v unit; do
    if [[ "$k" == "MemAvailable:" ]]; then
      printf '%d\n' $(( v / 1024 ))
      return 0
    fi
  done < /proc/meminfo 2>/dev/null || true
  printf '16384\n'
}

if (( ${#BE_IDXS[@]} > 0 )) && { (( ${#FE_IDXS[@]} > 0 )) || [[ -n "$LOCKFILE_IDX" ]]; }; then
  cpus=$(nproc 2>/dev/null || echo 8)
  be_m=$(( cpus - 4 ))
  (( be_m < 4 )) && be_m=4
  (( be_m > 12 )) && be_m=12
  BE_THREADS="-m:${be_m}"
fi

FE_CONCURRENCY=1
recompute_fe_concurrency() {
  local total_fe=${#FE_IDXS[@]}
  if (( total_fe <= 1 )); then
    FE_CONCURRENCY=1
    return 0
  fi
  local mem_mb fe_cap per_slot
  mem_mb="$(available_mem_mb_ci)"
  if (( ${#BE_ACTIVE_PIDS[@]} > 0 )); then
    per_slot=8500
    if (( STRICT || PROD_PARITY )); then
      fe_cap=1
    else
      fe_cap=2
    fi
  else
    if (( STRICT || PROD_PARITY )); then
      per_slot=8500
      fe_cap=2
    else
      per_slot=7500
      fe_cap=3
    fi
  fi
  FE_CONCURRENCY=$(( mem_mb / per_slot ))
  if (( FE_CONCURRENCY < 1 )); then FE_CONCURRENCY=1; fi
  if (( FE_CONCURRENCY > fe_cap )); then FE_CONCURRENCY=$fe_cap; fi
  return 0
}

# Ưu tiên các app FE được sửa trực tiếp trước rồi mới tới app chỉ bị ảnh hưởng gián tiếp qua shared (mỗi nhóm vẫn sắp theo LPT)
sort_fe_lpt() {
  (( ${#FE_IDXS[@]} > 1 )) || return 0
  local direct_pairs=() indirect_pairs=() idx app
  for idx in "${FE_IDXS[@]}"; do
    app="${T_NAME[$idx]#fe:}"
    if changed_under "frontend/$app/"; then
      direct_pairs+=("${idx}:${T_NAME[$idx]}")
    else
      indirect_pairs+=("${idx}:${T_NAME[$idx]}")
    fi
  done
  local sorted_direct=() sorted_indirect=()
  if (( ${#direct_pairs[@]} > 1 )); then
    mapfile -t sorted_direct < <(run_cogain_fast sh-accel lpt-sort --out-dir "$OUT_DIR" --mode "$RUN_MODE" "${direct_pairs[@]}")
  elif (( ${#direct_pairs[@]} == 1 )); then
    sorted_direct=("${direct_pairs[0]%%:*}")
  fi
  if (( ${#indirect_pairs[@]} > 1 )); then
    mapfile -t sorted_indirect < <(run_cogain_fast sh-accel lpt-sort --out-dir "$OUT_DIR" --mode "$RUN_MODE" "${indirect_pairs[@]}")
  elif (( ${#indirect_pairs[@]} == 1 )); then
    sorted_indirect=("${indirect_pairs[0]%%:*}")
  fi
  FE_IDXS=("${sorted_direct[@]}" "${sorted_indirect[@]}")
}
sort_fe_lpt

declare -A WORKER_IDX=()
declare -A WORKER_START=()
declare -A WORKER_MS_FILE=()
BE_ACTIVE_PIDS=()
FE_ACTIVE_PIDS=()
LOCKFILE_PID=""
LOCKFILE_FAILED=0

launch_worker() {
  local idx="$1"
  local kind="${T_KIND[$idx]}"
  local name="${T_NAME[$idx]}"
  local safe_name="${name//[:\/]/_}"
  local runtime_log="$RUNTIME_LOG_DIR/${safe_name}.log"
  local runtime_binlog="$ROOT/$RUNTIME_LOG_DIR/${safe_name}.binlog"
  local ms_file="$RUNTIME_LOG_DIR/${safe_name}.ms"
  read -r -a args <<< "${T_ARGS[$idx]}"
  local run_args=("${args[@]}")
  if (( PROFILE )) && [[ "$kind" == backend ]]; then
    run_args+=("-bl:$runtime_binlog")
  fi
  local s_ms
  s_ms=$(now_ms)
  set -m
  (
    ws=$(now_ms)
    wrc=0
    run_target "$kind" "${run_args[@]}" || wrc=$?
    we=$(now_ms)
    wd=$(( we - ws ))
    (( wd < 0 )) && wd=0
    printf '%s\n' "$wd" > "$ms_file"
    exit "$wrc"
  ) > "$runtime_log" 2>&1 9>&- &
  local pid=$!
  set +m
  ACTIVE_PIDS+=("$pid")
  WORKER_IDX["$pid"]="$idx"
  WORKER_START["$pid"]="$s_ms"
  WORKER_MS_FILE["$pid"]="$ms_file"
  case "$kind" in
    backend) BE_ACTIVE_PIDS+=("$pid") ;;
    frontend) FE_ACTIVE_PIDS+=("$pid") ;;
    lockfile) LOCKFILE_PID="$pid" ;;
  esac
}

reap_finished() {
  local done_pid="" rc=0
  wait -n -p done_pid "${ACTIVE_PIDS[@]}" || rc=$?
  [[ -n "${done_pid:-}" ]] || return 0

  local d_ms=""
  local ms_file="${WORKER_MS_FILE["$done_pid"]:-}"
  if [[ -n "$ms_file" && -f "$ms_file" ]]; then
    IFS= read -r d_ms < "$ms_file" 2>/dev/null || d_ms=""
  fi
  if [[ -z "$d_ms" ]]; then
    local e_ms
    e_ms=$(now_ms)
    d_ms=$(( e_ms - WORKER_START["$done_pid"] ))
    (( d_ms < 0 )) && d_ms=0
  fi

  local done_idx="${WORKER_IDX["$done_pid"]}"
  local done_kind="${T_KIND[$done_idx]}"
  record_target_result "$done_idx" "$rc" "$d_ms"

  if [[ "$done_kind" == lockfile ]]; then
    LOCKFILE_PID=""
    (( rc == 0 )) || LOCKFILE_FAILED=1
  fi

  local next_active=() next_be=() next_fe=() pid
  for pid in "${ACTIVE_PIDS[@]}"; do
    [[ "$pid" == "$done_pid" ]] && continue
    next_active+=("$pid")
    case "${T_KIND[${WORKER_IDX["$pid"]}]}" in
      backend) next_be+=("$pid") ;;
      frontend) next_fe+=("$pid") ;;
    esac
  done
  ACTIVE_PIDS=()
  [[ ${#next_active[@]} -gt 0 ]] && ACTIVE_PIDS=("${next_active[@]}")
  BE_ACTIVE_PIDS=()
  [[ ${#next_be[@]} -gt 0 ]] && BE_ACTIVE_PIDS=("${next_be[@]}")
  FE_ACTIVE_PIDS=()
  [[ ${#next_fe[@]} -gt 0 ]] && FE_ACTIVE_PIDS=("${next_fe[@]}")

  if [[ "$done_kind" == backend ]]; then
    recompute_fe_concurrency
  fi
  return 0
}

# 2. Khởi chạy Backend + fe:lockfile song song ngay từ t = 0
for idx in "${BE_IDXS[@]}"; do
  read -r -a args <<< "${T_ARGS[$idx]}"
  if [[ "${args[0]:-}" == "__MULTI_SLNF__" ]]; then
    RUNTIME_SLNF="$(compute_slnf_path "${args[@]:1}")"
  fi
  launch_worker "$idx"
done

if [[ -n "$LOCKFILE_IDX" ]]; then
  launch_worker "$LOCKFILE_IDX"
  while [[ -n "$LOCKFILE_PID" ]]; do
    reap_finished
  done
fi

if (( LOCKFILE_FAILED )) && (( ${#FE_IDXS[@]} > 0 )); then
  for i in "${FE_IDXS[@]}"; do
    name="${T_NAME[$i]}"
    runtime_log="$RUNTIME_LOG_DIR/${name//[:\/]/_}.log"
    echo "ci-parity: bỏ qua $name vì fe:lockfile đã thất bại." > "$runtime_log"
    record_blocked_target "$i" "fe:lockfile failed"
  done
  FE_IDXS=()
fi

# 3. Cổng fail-fast @cogain/shared khi frontend/shared đổi và ảnh hưởng >= 2 app FE
if (( fe_shared )) && (( ${#FE_IDXS[@]} >= 2 )); then
  if [[ -f frontend/fast-check.sh ]]; then
    shared_log="$RUNTIME_LOG_DIR/fe_shared_preflight.log"
    shared_s=$(now_ms)
    shared_rc=0
    run_with_timeout bash frontend/fast-check.sh shared --quick > "$shared_log" 2>&1 9>&- || shared_rc=$?
    shared_e=$(now_ms)
    shared_ms=$(( shared_e - shared_s ))
    if (( shared_rc != 0 )); then
      echo "[preflight] fe:shared FAIL ${shared_ms}ms — dừng mở rộng ${#FE_IDXS[@]} app FE"
      tail -n 40 "$shared_log" | sed 's/^/    /'
      for i in "${FE_IDXS[@]}"; do
        name="${T_NAME[$i]}"
        runtime_log="$RUNTIME_LOG_DIR/${name//[:\/]/_}.log"
        cp "$shared_log" "$runtime_log"
        record_blocked_target "$i" "fe:shared preflight failed (${shared_ms}ms)"
      done
      FE_IDXS=()
    else
      echo "[preflight] fe:shared PASS ${shared_ms}ms"
    fi
  fi
fi

# 4. Chạy hàng đợi Frontend (LPT) với mức song song động theo trạng thái Backend & RAM
recompute_fe_concurrency
for idx in "${FE_IDXS[@]}"; do
  while (( ${#FE_ACTIVE_PIDS[@]} >= FE_CONCURRENCY )); do
    reap_finished
  done
  launch_worker "$idx"
done

while (( ${#ACTIVE_PIDS[@]} > 0 )); do
  reap_finished
done

status="pass"
(( FAILED )) && status="fail"

publish_evidence "$status"
echo "ci-parity: $status (${#T_NAME[@]} target, mode $RUN_MODE, base ${BASE_SHA:0:9}) - $LOG_DIR/summary.json"
exit "$FAILED"

#!/usr/bin/env bash
# Dựng lại toàn bộ symlink wiring cho các harness từ nguồn chung `.agent/`.
# Idempotent: chạy lại bao nhiêu lần cũng ra cùng một trạng thái.
#
#   bash .agent/scripts/install-harness-wiring.sh          # cài
#   bash .agent/scripts/install-harness-wiring.sh --check   # chỉ kiểm tra, không sửa
#
# Nguyên tắc: file thật nằm ở `.agent/`, thư mục của từng harness chỉ chứa symlink.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

CHECK_ONLY=0
[[ "${1:-}" == "--check" ]] && CHECK_ONLY=1
fail=0

# link <đường dẫn link> <target tương đối so với thư mục chứa link>
link() {
  local linkpath="$1" target="$2"
  local dir resolved
  dir="$(dirname "$linkpath")"
  if [[ -L "$linkpath" ]]; then
    if [[ "$(readlink "$linkpath")" == "$target" ]]; then
      echo "  ok      $linkpath -> $target"
      return
    fi
    echo "  DIFF    $linkpath -> $(readlink "$linkpath") (mong đợi $target)"
  elif [[ -e "$linkpath" ]]; then
    echo "  FILE    $linkpath là file thật, không phải symlink"
    fail=1
    return
  else
    echo "  MISSING $linkpath"
  fi
  if (( CHECK_ONLY )); then
    fail=1
    return
  fi
  # Thư mục harness có thể chưa tồn tại (lần cài đầu): `dir/../x` chỉ resolve được khi `dir` đã có.
  mkdir -p "$dir"
  resolved="$dir/$target"
  if [[ ! -e "$resolved" ]]; then
    echo "  ERROR   target không tồn tại: $resolved"
    fail=1
    return
  fi
  ln -sfn "$target" "$linkpath"
  echo "  linked  $linkpath -> $target"
}

# render <file đích> <nội dung mong đợi>
# Dùng cho file sinh ra (không symlink được vì frontmatter khác chuẩn giữa các harness).
render() {
  local out="$1" expected="$2"
  if [[ -L "$out" ]]; then
    echo "  LINK    $out là symlink, mong đợi file sinh"
    fail=1
    return
  fi
  if [[ -f "$out" ]] && [[ "$(cat "$out")" == "$expected" ]]; then
    echo "  ok      $out"
    return
  fi
  [[ -f "$out" ]] && echo "  DIFF    $out" || echo "  MISSING $out"
  if (( CHECK_ONLY )); then
    fail=1
    return
  fi
  mkdir -p "$(dirname "$out")"
  printf '%s\n' "$expected" > "$out"
  echo "  wrote   $out"
}

# render_agents_dir <harness> <thư mục header> <thư mục đích>
# Header harness (frontmatter + phần riêng của harness) + thân chung .agent/agents/<name>.md;
# trường model lấy từ model_tier của registry. Agent nào trong registry thiếu header hoặc profile báo lỗi.
render_agents_dir() {
  local host="$1" header_dir="$2" out_dir="$3" name tier body
  while IFS=$'\t' read -r name tier; do
    if [[ ! -f "$header_dir/$name.md" || ! -f ".agent/agents/$name.md" ]]; then
      echo "  ERROR   thiếu $header_dir/$name.md hoặc .agent/agents/$name.md"
      fail=1
      continue
    fi
    body="$(printf '\n'; awk 'seen >= 2 { print; next } /^---$/ { seen++ }' ".agent/agents/$name.md")"
    render "$out_dir/$name.md" "$(with_model "$header_dir/$name.md" "$(model_for "$host" "$tier")")$body"
  done < <(agent_rows)
  prune_stale "$out_dir"
}

# has_paths_frontmatter <file.md>
# Trả về 0 nếu YAML frontmatter đầu tệp có khai báo trường `paths:`.
has_paths_frontmatter() {
  awk '
    BEGIN { in_fm=0; closed=0; found=0 }
    NR==1 && $0 ~ /^---[[:space:]]*$/ { in_fm=1; next }
    in_fm && !closed && $0 ~ /^---[[:space:]]*$/ { closed=1; exit }
    in_fm && !closed && $0 ~ /^paths:/ { found=1 }
    END { exit (closed && found) ? 0 : 1 }
  ' "$1"
}

# Registry là nguồn duy nhất cho danh sách agent và tier model (`model_tier`: deep|research|execute|gate).
REGISTRY=".agent/contracts/agent-registry.json"
command -v jq >/dev/null 2>&1 || { echo "ERROR   cần jq để đọc $REGISTRY"; exit 1; }
jq -e 'all(.agents[]; .model_tier | IN("deep", "research", "execute", "gate"))' "$REGISTRY" >/dev/null \
  || { echo "ERROR   $REGISTRY: mọi agent phải có model_tier deep|research|execute|gate"; exit 1; }
# agent_rows: "<tên>\t<model_tier>" cho agent có profile (orchestrator không có profile, không sinh file).
agent_rows() { jq -r '.agents[] | select(.profile != null) | "\(.name)\t\(.model_tier)"' "$REGISTRY"; }
ACTIVE_AGENTS="$(agent_rows | cut -f1)"

# model_for <harness> <model_tier>: giá trị trường model sinh ra cho từng harness.
model_for() {
  case "$1:$2" in
    omp:deep)                         printf '"@architect"' ;;
    omp:research|omp:execute)         printf '"@task"' ;;
    omp:gate)                         printf '"@gate"' ;;
    claude:deep)                      printf 'opus' ;;
    claude:research|claude:execute|claude:gate) printf 'haiku' ;;
    agy:deep)                         printf 'inherit' ;;
    agy:research|agy:execute|agy:gate) printf 'flash' ;;
  esac
}

# with_model <file> <model>: in tệp với trường model trong frontmatter (thay dòng cũ, hoặc chèn trước `---` đóng).
with_model() {
  awk -v m="$2" '
    /^---[[:space:]]*$/ { seen++; if (seen == 2) print "model: " m; print; next }
    seen == 1 && /^model:/ { next }
    { print }
  ' "$1"
}

# prune_stale <thư mục>: tệp .md không còn trong registry bị xóa (hoặc báo STALE khi --check).
prune_stale() {
  local out name
  for out in "$1"/*.md; do
    [[ -e "$out" || -L "$out" ]] || continue
    name="$(basename "$out" .md)"
    grep -qxF "$name" <<<"$ACTIVE_AGENTS" && continue
    if (( CHECK_ONLY )); then
      echo "  STALE   $out"
      fail=1
    else
      rm -f "$out"
      echo "  removed $out"
    fi
  done
}

echo "== claude =="
link ".claude/settings.json"        "../.agent/harness/claude/settings.json"
link ".claude/skills"               "../.agent/skills"
if [[ -L ".claude/rules" ]]; then
  if (( CHECK_ONLY )); then
    echo "  LINK    .claude/rules là symlink cả thư mục (gây bơm tràn rules), mong đợi thư mục chứa symlink theo từng file có paths:"
    fail=1
  else
    rm -f ".claude/rules"
    mkdir -p ".claude/rules"
    echo "  replaced symlink .claude/rules -> thư mục chứa symlink có paths:"
  fi
elif [[ -e ".claude/rules" && ! -d ".claude/rules" ]]; then
  echo "  FILE    .claude/rules tồn tại nhưng không phải thư mục"
  fail=1
elif [[ ! -e ".claude/rules" ]]; then
  if (( CHECK_ONLY )); then
    echo "  MISSING .claude/rules"
    fail=1
  else
    mkdir -p ".claude/rules"
  fi
fi
if [[ -d ".claude/rules" && ! -L ".claude/rules" ]]; then
  for rule_file in .agent/rules/*.md; do
    [[ -f "$rule_file" ]] || continue
    if has_paths_frontmatter "$rule_file"; then
      name="$(basename "$rule_file")"
      link ".claude/rules/$name" "../../.agent/rules/$name"
    fi
  done
  for existing_rule in .claude/rules/*; do
    [[ -e "$existing_rule" || -L "$existing_rule" ]] || continue
    name="$(basename "$existing_rule")"
    if [[ ! -f ".agent/rules/$name" ]] || ! has_paths_frontmatter ".agent/rules/$name"; then
      if (( CHECK_ONLY )); then
        echo "  STALE   $existing_rule (không có paths: hoặc không còn trong .agent/rules)"
        fail=1
      else
        rm -f "$existing_rule"
        echo "  removed $existing_rule"
      fi
    fi
  done
fi
if [[ -d ".claude/commands" && ! -L ".claude/commands" ]] && (( ! CHECK_ONLY )); then
  rm -rf ".claude/commands"
  echo "  removed directory .claude/commands -> thay bằng symlink"
fi
link ".claude/commands"             "../.agent/workflows"
# Claude: file sinh (không symlink) vì trường model theo model_tier khác shared frontmatter.
while IFS=$'\t' read -r name tier; do
  out=".claude/agents/$name.md"
  if [[ -L "$out" ]] && (( ! CHECK_ONLY )); then
    rm -f "$out"
  fi
  render "$out" "$(with_model ".agent/agents/$name.md" "$(model_for claude "$tier")")"
done < <(agent_rows)
prune_stale ".claude/agents"
echo "== codex =="
link ".codex/config.toml" "../.agent/harness/codex/config.toml"
link ".codex/hooks.json"  "../.agent/harness/codex/hooks.json"
link ".codex/agents"      "../.agent/agents"
link ".codex/skills"      "../.agent/skills"
link ".codex/workflows"   "../.agent/workflows"

echo "== antigravity / generic (.agents) =="
link ".agents/hooks.json" "../.agent/harness/agy/hooks.json"
link ".agents/skills"     "../.agent/skills"
link ".agents/workflows"  "../.agent/workflows"
if [[ -L ".agents/agents" ]]; then
  if (( CHECK_ONLY )); then
    echo "  LINK    .agents/agents là symlink, mong đợi thư mục chứa file sinh"
    fail=1
  else
    rm -f ".agents/agents"
    mkdir -p ".agents/agents"
    echo "  replaced symlink .agents/agents -> thư mục chứa file sinh"
  fi
fi
  if [[ ! -L ".agents/agents" ]]; then
  render_agents_dir agy ".agent/harness/agy/agents" ".agents/agents"
fi
AGY_MCP_CONFIG_FILE="${AGY_MCP_CONFIG:-$HOME/.gemini/config/mcp_config.json}"
if [[ -f "$AGY_MCP_CONFIG_FILE" ]] && command -v jq >/dev/null 2>&1; then
  if ! jq -e '.mcpServers["ui-ux"] and (.mcpServers["ui-ux"].disabled != true)' "$AGY_MCP_CONFIG_FILE" >/dev/null 2>&1; then
    if (( CHECK_ONLY )); then
      echo "  MISSING ui-ux trong $AGY_MCP_CONFIG_FILE (chạy bash .agent/harness/ui-ux/install-ui-ux-mcp.sh)"
      fail=1
    elif [[ -x ".agent/harness/ui-ux/install-ui-ux-mcp.sh" || -f ".agent/harness/ui-ux/install-ui-ux-mcp.sh" ]]; then
      bash ".agent/harness/ui-ux/install-ui-ux-mcp.sh"
    fi
  fi
fi

echo "== omp =="
for stale_omp_rules in ".agent/harness/omp/RULES.md" ".omp/RULES.md"; do
  if [[ -e "$stale_omp_rules" || -L "$stale_omp_rules" ]]; then
    if (( CHECK_ONLY )); then
      echo "  STALE   $stale_omp_rules (gây nạp trùng AI_RULES.md với AGENTS.md; dùng .agent/harness/omp/rules/subagent-core-rules.md cho subagent)"
      fail=1
    else
      rm -f "$stale_omp_rules"
      echo "  removed $stale_omp_rules"
    fi
  fi
done
OMP_SUBAGENTS_CSV="$(printf '%s\n' "$ACTIVE_AGENTS" | LC_ALL=C sort | paste -sd ',' - | sed 's/,/, /g')"
if [[ -z "$OMP_SUBAGENTS_CSV" ]]; then
  echo "  ERROR   Không tìm thấy subagent nào trong .agent/harness/omp/agents/*.md"
  fail=1
fi
SUBAGENT_CORE_RULE_CONTENT="$(cat <<SUBAGENT_HDR
---
description: "Luật cốt lõi AI_RULES.md nạp duy nhất 1 lần cho subagent OMP (subagent không đọc AGENTS.md; file sinh tự động từ AI_RULES.md và .agent/harness/omp/agents/*.md bởi install-harness-wiring.sh)."
alwaysApply: true
agents: [${OMP_SUBAGENTS_CSV}]
---

SUBAGENT_HDR
printf '\n'
cat "AI_RULES.md")"
render ".agent/harness/omp/rules/subagent-core-rules.md" "$SUBAGENT_CORE_RULE_CONTENT"
link ".omp/WATCHDOG.md"            "../.agent/harness/omp/WATCHDOG.md"
link ".omp/WATCHDOG.yml"           "../.agent/harness/omp/WATCHDOG.yml"
link ".omp/config.yml"             "../.agent/harness/omp/config.yml"
link ".omp/lsp.json"               "../.agent/harness/omp/lsp.json"
link ".omp/rules"                  "../.agent/harness/omp/rules"
link ".omp/hooks"                  "../.agent/harness/omp/hooks"
render_agents_dir omp ".agent/harness/omp/agents" ".omp/agents"

echo "== git hooks cục bộ (làm nóng cache biên dịch) =="
GIT_EXCLUDE="$(git rev-parse --git-path info/exclude)"
for hook in post-merge post-rewrite post-checkout; do
  out=".husky/$hook"
  if [[ "$hook" == "post-merge" ]]; then
    render "$out" "[ -x .agent/scripts/warm-build-cache.sh ] && .agent/scripts/warm-build-cache.sh post-merge \"\$@\" || true
COGAIN_FAST_CMD=\"\"
XDG_BIN=\"\${XDG_DATA_HOME:-\$HOME/.local/share}/cogain-agent/bin/cogain-fast\"
if [ -x \"\$XDG_BIN\" ]; then
  COGAIN_FAST_CMD=\"\$XDG_BIN\"
elif [ -x \"\$HOME/.local/bin/cogain-fast\" ]; then
  COGAIN_FAST_CMD=\"\$HOME/.local/bin/cogain-fast\"
elif command -v cogain-fast >/dev/null 2>&1; then
  COGAIN_FAST_CMD=\"cogain-fast\"
fi
if [ -n \"\$COGAIN_FAST_CMD\" ]; then
  \"\$COGAIN_FAST_CMD\" docs-sync --post-merge || true
fi"
  else
    render "$out" "[ -x .agent/scripts/warm-build-cache.sh ] && .agent/scripts/warm-build-cache.sh $hook \"\$@\" || true"
  fi
  if [[ -f "$out" && ! -x "$out" ]]; then
    if (( CHECK_ONLY )); then
      echo "  NOEXEC  $out"
      fail=1
    else
      chmod +x "$out"
    fi
  fi
  # Hook chỉ dùng trên máy cá nhân: loại khỏi Git để không ảnh hưởng team.
  if ! grep -qxF "$out" "$GIT_EXCLUDE" 2>/dev/null; then
    if (( CHECK_ONLY )); then
      echo "  MISSING $out trong $GIT_EXCLUDE"
      fail=1
    else
      mkdir -p "$(dirname "$GIT_EXCLUDE")"
      printf '%s\n' "$out" >> "$GIT_EXCLUDE"
    fi
  fi
done

for pat in \
  "frontend/**/*.test.*" \
  "frontend/**/*.spec.*" \
  "frontend/**/*.e2e.*" \
  "frontend/**/test.tsx" \
  "frontend/**/__tests__/"
do
  if ! grep -qxF "$pat" "$GIT_EXCLUDE" 2>/dev/null; then
    if (( CHECK_ONLY )); then
      echo "  MISSING $pat trong $GIT_EXCLUDE"
      fail=1
    else
      mkdir -p "$(dirname "$GIT_EXCLUDE")"
      printf '%s\n' "$pat" >> "$GIT_EXCLUDE"
    fi
  fi
done

echo "== entry files =="
for f in CLAUDE.md GEMINI.md ANTIGRAVITY.md; do
  link "$f" "AGENTS.md"
done
if [[ -e ".agent/GEMINI.md" && ! -L ".agent/GEMINI.md" ]] && (( ! CHECK_ONLY )); then
  rm -f ".agent/GEMINI.md"
fi
link ".agent/GEMINI.md" "../AGENTS.md"

echo
echo "Cưỡng chế ranh giới theo harness:"
echo "  claude      : hook thật (.agent/harness/claude/settings.json -> cogain-fast hook claude: PreToolUse/PostToolUse/PreCompact/SubagentStop)"
echo "  codex       : hook thật (.agent/harness/codex/hooks.json -> cogain-fast hook codex: PreToolUse) + config.toml"
echo "  omp         : hook thật (.agent/harness/omp/hooks/pre/boundary-guard.ts -> tool_call)"
echo "  agy         : hook thật (.agent/harness/agy/hooks.json -> PreToolUse/PostToolUse/PreInvocation/Stop)"
echo "  git/cli     : cogain-fast lifecycle --check-staged"
echo
if (( fail )); then
  echo "KHÔNG ĐỒNG BỘ. Chạy lại không kèm --check để sửa."
  exit 1
fi
echo "Wiring đồng bộ."

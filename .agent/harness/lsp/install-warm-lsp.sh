#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
AGY_LSP_HOME="${AGY_LSP_HOME:-$HOME/.local/share/agy-lsp}"
RESTART_DAEMON=0
for arg in "$@"; do
  if [ "$arg" = "--restart-daemon" ]; then
    RESTART_DAEMON=1
  fi
done

mkdir -p "$AGY_LSP_HOME" "$AGY_LSP_HOME/bin" "$HOME/.local/bin"

bash "$REPO_ROOT/.agent/scripts/ensure-rust-tools.sh"

# Remove obsolete JS/C/node runtime files from previous daemon versions
rm -rf "$AGY_LSP_HOME"/*.mjs "$AGY_LSP_HOME"/*.c \
  "$AGY_LSP_HOME/package.json" "$AGY_LSP_HOME/package-lock.json" \
  "$AGY_LSP_HOME/node_modules"

chmod +x "$SCRIPT_DIR"/*.sh
cp -f "$SCRIPT_DIR"/*.sh "$AGY_LSP_HOME/"
chmod +x "$AGY_LSP_HOME"/*.sh

rm -f "$AGY_LSP_HOME/bin/cogain-hook" "$AGY_LSP_HOME/bin/cogain-mcp-bridge"
cat > "$AGY_LSP_HOME/bin/cogain-hook.tmp" <<'EOF'
#!/usr/bin/env bash
B="${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}"
case "${1:-}" in
  pre) exec "$B" hook agy-pre ;;
  lifecycle) exec "$B" hook agy-lifecycle ;;
  claude) exec "$B" hook claude ;;
  *) exec "$B" hook "${1:-agy-pre}" ;;
esac
EOF
chmod +x "$AGY_LSP_HOME/bin/cogain-hook.tmp"
mv -f "$AGY_LSP_HOME/bin/cogain-hook.tmp" "$AGY_LSP_HOME/bin/cogain-hook"

cat > "$AGY_LSP_HOME/bin/cogain-mcp-bridge.tmp" <<'EOF'
#!/usr/bin/env bash
exec "${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}" lsp-mcp "$@"
EOF
chmod +x "$AGY_LSP_HOME/bin/cogain-mcp-bridge.tmp"
mv -f "$AGY_LSP_HOME/bin/cogain-mcp-bridge.tmp" "$AGY_LSP_HOME/bin/cogain-mcp-bridge"

if [ ! -x "$AGY_LSP_HOME/tsgo-lib/tsgo" ] && [ -d "$HOME/.cache/pnpm/dlx" ]; then
  CACHED_LIB_DIR="$(find "$HOME/.cache/pnpm/dlx" -path '*@typescript+native-preview-*/lib/tsgo' -type f 2>/dev/null | head -n 1 | xargs -r dirname || true)"
  if [ -n "$CACHED_LIB_DIR" ] && [ -d "$CACHED_LIB_DIR" ]; then
    rm -rf "$AGY_LSP_HOME/tsgo-lib"
    cp -a "$CACHED_LIB_DIR" "$AGY_LSP_HOME/tsgo-lib"
  fi
fi

rm -f "$HOME/.local/bin/cogain-lsp"
cat > "$HOME/.local/bin/cogain-lsp" <<'EOF'
#!/usr/bin/env bash
exec "${COGAIN_FAST_BIN:-$HOME/.local/share/cogain-agent/bin/cogain-fast}" lsp-cli "$@"
EOF
chmod +x "$HOME/.local/bin/cogain-lsp"

if (( RESTART_DAEMON )); then
  pkill -f "$AGY_LSP_HOME/daemon.mjs" 2>/dev/null || true
  "$HOME/.local/bin/cogain-lsp" stop >/dev/null 2>&1 || true
  if [ -f "$AGY_LSP_HOME/daemon.json" ]; then
    OLD_PID="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$AGY_LSP_HOME/daemon.json" | head -n1 || true)"
    if [ -n "$OLD_PID" ] && kill -0 "$OLD_PID" 2>/dev/null; then
      kill "$OLD_PID" 2>/dev/null || true
      for _ in $(seq 1 20); do
        kill -0 "$OLD_PID" 2>/dev/null || break
        sleep 0.1
      done
    fi
  fi
  "$HOME/.local/bin/cogain-lsp" status >/dev/null
fi

echo "Installed Warm LSP assets to $AGY_LSP_HOME and created $HOME/.local/bin/cogain-lsp"

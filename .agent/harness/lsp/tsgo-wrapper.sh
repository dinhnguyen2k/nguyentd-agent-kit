#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

LOCAL_TSGO="$SCRIPT_DIR/tsgo-lib/tsgo"
if [ -x "$LOCAL_TSGO" ]; then
  exec "$LOCAL_TSGO" --lsp --stdio "$@"
fi

if command -v tsgo >/dev/null 2>&1; then
  exec tsgo --lsp --stdio "$@"
fi

if [ -d "$HOME/.cache/pnpm/dlx" ]; then
  CACHED_TSGO="$(find "$HOME/.cache/pnpm/dlx" -maxdepth 6 -path '*@typescript+native-preview-*/lib/tsgo' -type f -print -quit 2>/dev/null || true)"
  if [ -n "$CACHED_TSGO" ] && [ -x "$CACHED_TSGO" ]; then
    exec "$CACHED_TSGO" --lsp --stdio "$@"
  fi
fi

TS_LANG_SERVER="$SCRIPT_DIR/node_modules/.bin/typescript-language-server"
if [ -x "$TS_LANG_SERVER" ]; then
  exec "$TS_LANG_SERVER" --stdio "$@"
fi

if command -v typescript-language-server >/dev/null 2>&1; then
  exec typescript-language-server --stdio "$@"
fi

echo "tsgo-wrapper: không tìm thấy tsgo hoặc typescript-language-server" >&2
exit 127

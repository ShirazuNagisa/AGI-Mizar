#!/bin/sh
# 本机开发入口：DSH / 其它 MCP 宿主可用 stdio 启动本脚本。
# 生产包不得使用本脚本；只允许 AGI Mizar 宿主启动 Contents/Resources/cua-mcp。
# 若 release 产物不存在则先构建；构建输出全部走 stderr，stdout 只留给 MCP 的 JSON-RPC。
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN="$ROOT/.build/release/cua-mcp"
if [ ! -x "$BIN" ]; then
  "$ROOT/scripts/build.sh" 1>&2
fi
exec "$BIN" --dev "$@"

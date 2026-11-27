#!/usr/bin/env bash
# Synthetic packaged-parent negative smoke. No real app, credentials, or TCC prompts.
set -euo pipefail

cd "$(dirname "$0")/.."

BIN="${CUA_MCP_BIN:-$PWD/.build/debug/cua-mcp}"
[[ -x "$BIN" ]] || {
  echo "error: missing $BIN; build cua-mcp or set CUA_MCP_BIN" >&2
  exit 1
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

app="$tmp/AGI Mizar AdHoc.app"
resources="$app/Contents/Resources"
mkdir -p "$resources"
cp "$BIN" "$resources/cua-mcp"

cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>AGI Mizar</string>
</dict>
</plist>
PLIST

"$resources/cua-mcp" --doctor >/dev/null 2>&1

set +e
"$resources/cua-mcp" --broker </dev/null >"$tmp/broker.out" 2>&1
status=$?
set -e
if [[ "$status" -eq 0 ]]; then
  echo "error: ad-hoc packaged --broker unexpectedly started" >&2
  cat "$tmp/broker.out" >&2
  exit 1
fi
grep -q "拒绝启动" "$tmp/broker.out"

echo "PASS: packaged --doctor remains read-only; ad-hoc packaged --broker is rejected"

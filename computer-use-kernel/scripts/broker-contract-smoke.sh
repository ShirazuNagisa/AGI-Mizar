#!/usr/bin/env bash
# No-GUI contract smoke for production broker startup guards.
#
# This launches cua-mcp only far enough to parse its CLI, then exits before the
# MCP loop. It never requests Accessibility / Screen Recording permission and
# never clicks, types, launches, or captures an app.
set -euo pipefail

cd "$(dirname "$0")/.."

./scripts/build.sh 1>&2

BIN="$(swift build -c release --show-bin-path)/cua-mcp"
[[ -x "$BIN" ]] || {
  echo "error: missing $BIN" >&2
  exit 1
}

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
printf '{}\n' > "$tmp/policy.json"

expect_exit_2() {
  local name="$1"
  shift
  set +e
  "$@" >"$tmp/$name.out" 2>&1
  local status=$?
  set -e
  if [[ "$status" -ne 2 ]]; then
    echo "error: $name exited $status, expected 2" >&2
    cat "$tmp/$name.out" >&2
    exit 1
  fi
}

expect_exit_2 save-screenshots "$BIN" --broker --save-screenshots
grep -q "禁止 --save-screenshots" "$tmp/save-screenshots.out"

expect_exit_2 policy "$BIN" --broker --policy "$tmp/policy.json"
grep -q "禁止 --policy" "$tmp/policy.out"

expect_exit_2 no-mode "$BIN"
grep -q "必须传 --broker" "$tmp/no-mode.out"

expect_exit_2 both-modes "$BIN" --broker --dev
grep -q "不能同时使用" "$tmp/both-modes.out"

mkdir -p "$tmp/Test.app/Contents/Resources"
cp "$BIN" "$tmp/Test.app/Contents/Resources/cua-mcp"
expect_exit_2 packaged-dev "$tmp/Test.app/Contents/Resources/cua-mcp" --dev
grep -q "只允许 --broker" "$tmp/packaged-dev.out"

echo "PASS: broker startup guards reject frame persistence, policy override, implicit dev, and packaged dev"

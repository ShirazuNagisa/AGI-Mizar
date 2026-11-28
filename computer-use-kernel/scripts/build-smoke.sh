#!/usr/bin/env bash
# No-GUI build smoke for the AGI Mizar computer-use sidecar.
#
#   scripts/build-smoke.sh
#   scripts/build-smoke.sh --universal
#
# This only builds and inspects Mach-O products. It never launches cua-mcp or
# requests Accessibility / Screen Recording permission.
set -euo pipefail

cd "$(dirname "$0")/.."

MODE="${1:-host}"
case "$MODE" in
  host)
    ./scripts/build.sh
    BIN_DIR="$(swift build -c release --show-bin-path)"
    CUA_MCP="$BIN_DIR/cua-mcp"
    CUA="$BIN_DIR/cua"
    ;;
  --universal)
    ./scripts/build.sh --universal
    CUA_MCP="build/universal/cua-mcp"
    CUA="build/universal/cua"
    # `lipo -verify_arch <arch> <file>` is not accepted by every toolchain; see
    # scripts/build.sh.
    for binary in "$CUA_MCP" "$CUA"; do
      archs="$(lipo -archs "$binary")"
      for arch in arm64 x86_64; do
        case " $archs " in
          *" $arch "*) ;;
          *)
            echo "error: $binary has no $arch slice (has: $archs)" >&2
            exit 1
            ;;
        esac
      done
    done
    ;;
  *)
    echo "usage: scripts/build-smoke.sh [--universal]" >&2
    exit 2
    ;;
esac

[[ -x "$CUA_MCP" ]] || {
  echo "error: missing executable $CUA_MCP" >&2
  exit 1
}
[[ -x "$CUA" ]] || {
  echo "error: missing executable $CUA" >&2
  exit 1
}

file "$CUA_MCP" "$CUA"
lipo -info "$CUA_MCP"
echo "PASS: build smoke produced executable cua-mcp and cua"

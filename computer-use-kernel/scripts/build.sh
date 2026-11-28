#!/usr/bin/env bash
# Build the AGI Mizar computer-use sidecar.
#
#   scripts/build.sh                 host release build under .build/release
#   scripts/build.sh --universal     universal cua-mcp (+ cua) under build/universal
#   scripts/build.sh --app           local-only CUA.app for TCC experiments
#
# Production packaging must use the release products from this script. The
# --app path is a development aid and uses an ad-hoc signature; never ship it.
set -euo pipefail

cd "$(dirname "$0")/.."

ROOT="$(pwd)"
UNIVERSAL=false
APP=false

usage() {
  cat <<'USAGE'
usage: scripts/build.sh [--universal] [--app]

  (no flags)    build release cua and cua-mcp for the host architecture
  --universal   build arm64 + x86_64 and verify a universal cua-mcp
  --app         create build/CUA.app for local development only
USAGE
}

for arg in "$@"; do
  case "$arg" in
    --universal) UNIVERSAL=true ;;
    --app) APP=true ;;
    -h|--help) usage; exit 0 ;;
    *)
      echo "error: unknown argument: $arg" >&2
      usage >&2
      exit 2
      ;;
  esac
done

# `lipo -verify_arch <arch> <file>` is not accepted by every toolchain: on
# Xcode 26.6 the file is read as another architecture and the command fails with
# "unknown architecture specification flag", which is how the 0.2.2 release job
# died. `-archs` has meant the same thing for the whole history of the tool.
lipo_has_arch() {
  local path="$1"
  local arch="$2"
  local archs
  archs="$(lipo -archs "$path" 2>/dev/null)" || return 1
  case " $archs " in
    *" $arch "*) return 0 ;;
  esac
  return 1
}

verify_universal() {
  local path="$1"
  [[ -x "$path" ]] || return 1
  lipo_has_arch "$path" arm64 && lipo_has_arch "$path" x86_64
}

product_archs() {
  lipo -archs "$1" 2>/dev/null || file -b "$1"
}

locate_product() {
  local name="$1"
  shift
  local candidate
  for candidate in "$@"; do
    if [[ -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

locate_universal_product() {
  local name="$1"
  shift
  local candidate
  for candidate in "$@"; do
    if verify_universal "$candidate"; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  while IFS= read -r -d '' candidate; do
    if verify_universal "$candidate"; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done < <(find "$ROOT/.build" -type f -name "$name" -print0 2>/dev/null)
  return 1
}

locate_arch_product() {
  local name="$1"
  local arch="$2"
  shift 2
  local candidate
  for candidate in "$@"; do
    if [[ -x "$candidate" ]] && [[ "$(product_archs "$candidate")" == "$arch" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  while IFS= read -r -d '' candidate; do
    if [[ -x "$candidate" ]] && [[ "$(product_archs "$candidate")" == "$arch" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done < <(find "$ROOT/.build" -type f -name "$name" -print0 2>/dev/null)
  return 1
}

build_host() {
  echo "==> swift build -c release"
  swift build -c release

  local bin_dir
  bin_dir="$(swift build -c release --show-bin-path)"
  CUA_MCP="$(locate_product cua-mcp \
    "$bin_dir/cua-mcp" \
    "$ROOT/.build/release/cua-mcp")" || {
    echo "error: host build did not produce cua-mcp" >&2
    exit 1
  }
  CUA="$(locate_product cua \
    "$bin_dir/cua" \
    "$ROOT/.build/release/cua")" || {
    echo "error: host build did not produce cua" >&2
    exit 1
  }
}

try_multiarchext() {
  echo "==> swift build -c release --arch arm64 --arch x86_64"
  if ! swift build -c release --arch arm64 --arch x86_64; then
    echo "note: SwiftPM multi-arch build is unavailable; using per-architecture fallback" >&2
    return 1
  fi

  local bin_dir
  bin_dir="$(swift build -c release --arch arm64 --arch x86_64 --show-bin-path 2>/dev/null || true)"
  local candidate_mcp candidate_cua
  candidate_mcp="$(locate_universal_product cua-mcp \
    "${bin_dir:+$bin_dir/cua-mcp}" \
    "${bin_dir:+$bin_dir/Products/Release/cua-mcp}" \
    "$ROOT/.build/apple/Products/Release/cua-mcp" \
    "$ROOT/.build/out/Products/Release/cua-mcp" \
    "$ROOT/.build/release/cua-mcp" 2>/dev/null || true)"
  candidate_cua="$(locate_universal_product cua \
    "${bin_dir:+$bin_dir/cua}" \
    "${bin_dir:+$bin_dir/Products/Release/cua}" \
    "$ROOT/.build/apple/Products/Release/cua" \
    "$ROOT/.build/out/Products/Release/cua" \
    "$ROOT/.build/release/cua" 2>/dev/null || true)"

  if [[ -z "$candidate_mcp" || -z "$candidate_cua" ]]; then
    echo "note: SwiftPM multi-arch output did not contain verified universal products; using per-architecture fallback" >&2
    return 1
  fi

  CUA_MCP="$candidate_mcp"
  CUA="$candidate_cua"
  return 0
}

build_universal_fallback() {
  local arch
  local dir
  local mcp_arm64 mcp_x86_64 cua_arm64 cua_x86_64

  for arch in arm64 x86_64; do
    scratch="$ROOT/.build/universal-$arch"
    echo "==> swift build -c release --arch $arch --scratch-path $scratch"
    swift build -c release --arch "$arch" --scratch-path "$scratch"
    dir="$(swift build -c release --arch "$arch" --scratch-path "$scratch" --show-bin-path 2>/dev/null || true)"
    if [[ "$arch" == arm64 ]]; then
      mcp_arm64="$(locate_arch_product cua-mcp "$arch" \
        "${dir:+$dir/cua-mcp}" \
        "$scratch/out/Products/Release/cua-mcp" \
        "$ROOT/.build/$arch-apple-macosx/release/cua-mcp")" || {
        echo "error: arm64 build did not produce cua-mcp" >&2
        exit 1
      }
      cua_arm64="$(locate_arch_product cua "$arch" \
        "${dir:+$dir/cua}" \
        "$scratch/out/Products/Release/cua" \
        "$ROOT/.build/$arch-apple-macosx/release/cua")" || {
        echo "error: arm64 build did not produce cua" >&2
        exit 1
      }
    else
      mcp_x86_64="$(locate_arch_product cua-mcp "$arch" \
        "${dir:+$dir/cua-mcp}" \
        "$scratch/out/Products/Release/cua-mcp" \
        "$ROOT/.build/$arch-apple-macosx/release/cua-mcp")" || {
        echo "error: x86_64 build did not produce cua-mcp" >&2
        exit 1
      }
      cua_x86_64="$(locate_arch_product cua "$arch" \
        "${dir:+$dir/cua}" \
        "$scratch/out/Products/Release/cua" \
        "$ROOT/.build/$arch-apple-macosx/release/cua")" || {
        echo "error: x86_64 build did not produce cua" >&2
        exit 1
      }
    fi
  done

  local out="$ROOT/build/universal"
  rm -rf "$out"
  mkdir -p "$out"
  lipo -create -output "$out/cua-mcp" "$mcp_arm64" "$mcp_x86_64"
  lipo -create -output "$out/cua" "$cua_arm64" "$cua_x86_64"
  chmod +x "$out/cua-mcp" "$out/cua"
  lipo_has_arch "$out/cua-mcp" arm64
  lipo_has_arch "$out/cua-mcp" x86_64
  lipo_has_arch "$out/cua" arm64
  lipo_has_arch "$out/cua" x86_64
  CUA_MCP="$out/cua-mcp"
  CUA="$out/cua"
}

build_universal() {
  if try_multiarchext; then
    local out="$ROOT/build/universal"
    rm -rf "$out"
    mkdir -p "$out"
    cp "$CUA_MCP" "$out/cua-mcp"
    cp "$CUA" "$out/cua"
    chmod +x "$out/cua-mcp" "$out/cua"
    lipo_has_arch "$out/cua-mcp" arm64
    lipo_has_arch "$out/cua-mcp" x86_64
    lipo_has_arch "$out/cua" arm64
    lipo_has_arch "$out/cua" x86_64
    CUA_MCP="$out/cua-mcp"
    CUA="$out/cua"
  else
    build_universal_fallback
  fi
}

if [[ "$UNIVERSAL" == true ]]; then
  build_universal
else
  build_host
fi

if [[ "$APP" == true ]]; then
  echo "warning: --app is a local development helper; its ad-hoc signature is not for distribution" >&2
  APP_NAME="CUA"
  BUNDLE_ID="me.shirazu.cua-kernel"
  VERSION="$(grep -o '"[0-9][0-9.]*"' Sources/CUACore/MCP/MCPServer.swift | head -1 | tr -d '"' || echo 0.1.0)"
  APP_DIR="build/${APP_NAME}.app"
  rm -rf "$APP_DIR"
  mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
  cp "$CUA_MCP" "$APP_DIR/Contents/MacOS/cua-mcp"
  cp "$CUA" "$APP_DIR/Contents/MacOS/cua"
  chmod +x "$APP_DIR/Contents/MacOS/cua-mcp" "$APP_DIR/Contents/MacOS/cua"
  cat > "$APP_DIR/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>${APP_NAME}</string>
  <key>CFBundleDisplayName</key><string>Computer Use Kernel</string>
  <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
  <key>CFBundleExecutable</key><string>cua-mcp</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppleEventsUsageDescription</key><string>Computer Use Kernel 需要控制其他应用来完成用户交给的任务。</string>
</dict>
</plist>
PLIST
  codesign --force --sign - "$APP_DIR/Contents/MacOS/cua-mcp" >/dev/null 2>&1
  codesign --force --sign - "$APP_DIR/Contents/MacOS/cua" >/dev/null 2>&1
  codesign --force --sign - "$APP_DIR" >/dev/null 2>&1
  echo "local app: $APP_DIR"
fi

echo
echo "products:"
echo "  cua-mcp: $CUA_MCP"
echo "    file: $(file -b "$CUA_MCP")"
echo "    archs: $(product_archs "$CUA_MCP")"
echo "  cua:     $CUA"
echo "    file: $(file -b "$CUA")"
echo "    archs: $(product_archs "$CUA")"

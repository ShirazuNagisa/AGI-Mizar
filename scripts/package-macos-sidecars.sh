#!/usr/bin/env bash
#
# Stage the macOS computer-use sidecars into Tauri's resource directory.
#
# Host builds use a single architecture. Universal builds must produce both
# slices before either sidecar reaches crates/agi-app/resources.
#
set -euo pipefail

cd "$(dirname "$0")/.."

UNIVERSAL=false
for arg in "$@"; do
  case "$arg" in
    --universal) UNIVERSAL=true ;;
    -h|--help)
      cat <<'USAGE'
usage: scripts/package-macos-sidecars.sh [--universal]

  (no flags)    stage cua-mcp and agi-cua-bridge for the host architecture
  --universal   stage arm64 + x86_64 cua-mcp and agi-cua-bridge
USAGE
      exit 0
      ;;
    *)
      echo "error: unknown argument: $arg" >&2
      exit 2
      ;;
  esac
done

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
RESOURCE_DIR="crates/agi-app/resources"
CUA_MCP_DEST="$RESOURCE_DIR/cua-mcp"
BRIDGE_DEST="$RESOURCE_DIR/agi-cua-bridge"

host_arch="$(uname -m)"
case "$host_arch" in
  arm64|aarch64)
    host_arch="arm64"
    host_triple="aarch64-apple-darwin"
    ;;
  x86_64)
    host_triple="x86_64-apple-darwin"
    ;;
  *)
    echo "error: unsupported macOS host architecture: $host_arch" >&2
    exit 1
    ;;
esac

verify_host_arch() {
  local path="$1"
  local archs
  [[ -x "$path" ]] || {
    echo "error: expected an executable at $path" >&2
    return 1
  }
  archs="$(lipo -archs "$path" 2>/dev/null)" || {
    echo "error: $path is not a Mach-O executable" >&2
    return 1
  }
  if [[ "$archs" != "$host_arch" ]]; then
    echo "error: $path has architectures '$archs', expected '$host_arch'" >&2
    return 1
  fi
}

verify_universal_arch() {
  local path="$1"
  local arch
  [[ -x "$path" ]] || {
    echo "error: expected an executable at $path" >&2
    return 1
  }
  for arch in arm64 x86_64; do
    case " $(lipo -archs "$path" 2>/dev/null) " in
      *" $arch "*) ;;
      *)
        echo "error: $path has no $arch slice" >&2
        return 1
        ;;
    esac
  done
}

build_swift_sidecar() {
  local build_args=()
  local build_output
  local source

  if [[ "$UNIVERSAL" == true ]]; then
    build_args=(--universal)
    rm -rf computer-use-kernel/build/universal
  fi

  echo "==> computer-use-kernel/scripts/build.sh ${build_args[*]-}" >&2
  # macOS bash 3.2 treats "${empty[@]}" as unbound under `set -u`.
  build_output="$(computer-use-kernel/scripts/build.sh ${build_args[@]+"${build_args[@]}"})"
  printf '%s\n' "$build_output"

  source="$(printf '%s\n' "$build_output" \
    | sed -n 's/^[[:space:]]*cua-mcp:[[:space:]]*//p' \
    | tail -1)"
  if [[ -z "$source" ]]; then
    echo "error: computer-use-kernel/scripts/build.sh did not report a cua-mcp path" >&2
    return 1
  fi
  if [[ "$source" != /* ]]; then
    source="$PWD/$source"
  fi

  if [[ "$UNIVERSAL" == true ]]; then
    verify_universal_arch "$source"
  else
    verify_host_arch "$source"
  fi

  install -m 0755 "$source" "$CUA_MCP_DEST"
  if [[ "$UNIVERSAL" == true ]]; then
    verify_universal_arch "$CUA_MCP_DEST"
  else
    verify_host_arch "$CUA_MCP_DEST"
  fi
}

build_bridge() {
  local arm_bridge
  local x86_bridge

  if [[ "$UNIVERSAL" == true ]]; then
    cargo build --release -p agi-computer-use --bin agi-cua-bridge \
      --target aarch64-apple-darwin
    cargo build --release -p agi-computer-use --bin agi-cua-bridge \
      --target x86_64-apple-darwin
    arm_bridge="$TARGET_DIR/aarch64-apple-darwin/release/agi-cua-bridge"
    x86_bridge="$TARGET_DIR/x86_64-apple-darwin/release/agi-cua-bridge"
    [[ -x "$arm_bridge" ]] || {
      echo "error: arm64 bridge build produced no executable at $arm_bridge" >&2
      return 1
    }
    [[ -x "$x86_bridge" ]] || {
      echo "error: x86_64 bridge build produced no executable at $x86_bridge" >&2
      return 1
    }
    lipo -create -output "$BRIDGE_DEST" "$arm_bridge" "$x86_bridge"
    chmod +x "$BRIDGE_DEST"
    verify_universal_arch "$BRIDGE_DEST"
  else
    cargo build --release -p agi-computer-use --bin agi-cua-bridge \
      --target "$host_triple"
    install -m 0755 \
      "$TARGET_DIR/$host_triple/release/agi-cua-bridge" \
      "$BRIDGE_DEST"
    verify_host_arch "$BRIDGE_DEST"
  fi
}

mkdir -p "$RESOURCE_DIR"
build_swift_sidecar
build_bridge

echo "staged: $CUA_MCP_DEST"
echo "staged: $BRIDGE_DEST"

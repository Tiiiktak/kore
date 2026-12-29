#!/usr/bin/env bash
# Build official libghostty-vt 1.1.0 static libraries (gnu + musl or native host)
# using Zig 0.17.1 and the official airgapped dependency bundle.
set -euo pipefail

VER="${LIBGHOSTTY_VT_VERSION:-1.1.0}"
ROOT="${LIBGHOSTTY_VT_ROOT:-${TMPDIR:-/tmp}/libghostty-vt-build}"
if [ -n "${ZIG_BIN:-}" ]; then
  ZIG="$ZIG_BIN"
else
  ZIG="$(command -v zig || true)"
fi
if [ -z "$ZIG" ] || [ ! -x "$ZIG" ]; then
  echo "error: zig not found; set ZIG_BIN=/path/to/zig or add zig to PATH" >&2
  exit 1
fi
TARGET="${1:-x86_64-linux-musl}"
PREFIX="${2:-$ROOT/install-${TARGET##*-}}"

SRC="$ROOT/src-$VER"
DEPS="$ROOT/deps-$VER/libghostty-vt-$VER-deps"

mkdir -p "$ROOT"
if [ ! -d "$SRC" ]; then
  curl -fSL "https://release.files.ghostty.org/libghostty-vt/$VER/libghostty-vt-$VER.tar.gz" -o "$ROOT/libghostty-vt-$VER.tar.gz"
  mkdir -p "$SRC"
  tar xzf "$ROOT/libghostty-vt-$VER.tar.gz" -C "$SRC" --strip-components=1
fi
if [ ! -d "$DEPS" ]; then
  curl -fSL "https://release.files.ghostty.org/libghostty-vt/$VER/libghostty-vt-$VER-deps.tar.gz" -o "$ROOT/libghostty-vt-$VER-deps.tar.gz"
  mkdir -p "$ROOT/deps-$VER"
  tar xzf "$ROOT/libghostty-vt-$VER-deps.tar.gz" -C "$ROOT/deps-$VER"
fi

CACHE="$(mktemp -d /tmp/zig-cache-ghostty.XXXXXX)"
trap 'rm -rf "$CACHE"' EXIT

cd "$SRC"
ZIG_GLOBAL_CACHE_DIR="$CACHE" "$ZIG" build \
  --prefix "$PREFIX" \
  --system "$DEPS" \
  -Doptimize=ReleaseFast \
  -Dcpu=baseline \
  -Dtarget="$TARGET" \
  -Dsimd=true

echo "Built libghostty-vt $VER for $TARGET -> $PREFIX/lib/libghostty-vt.a"

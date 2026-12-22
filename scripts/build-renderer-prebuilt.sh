#!/usr/bin/env sh
# Builds the freestanding C11 pull-renderer static archive (`libokit_pull_scene.a`) for the
# current (or $TARGET) triple into OUT_DIR (default: ./target/gedk-renderer-prebuilt/$TARGET).
#
# Consumers can then link without compiling C source by setting:
#   GEDK_RENDERER_LIB_DIR=<OUT_DIR> cargo build
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
SRC="$ROOT/crates/gedk-renderer/csrc/pull_scene.c"
CC="${CC:-cc}"
AR="${AR:-ar}"
HOST_TRIPLE="${TARGET:-$(rustc -vV | awk '/^host:/ { print $2 }')}"
OUT_DIR="${1:-$ROOT/target/gedk-renderer-prebuilt/$HOST_TRIPLE}"

mkdir -p "$OUT_DIR"
OBJ="$OUT_DIR/pull_scene.o"
LIB="$OUT_DIR/libokit_pull_scene.a"

"$CC" -std=c11 -O3 -ffreestanding -fno-builtin -fPIC -Wall -Wextra -Werror -pedantic \
    -c "$SRC" -o "$OBJ"
rm -f "$LIB"
"$AR" rcs "$LIB" "$OBJ"
rm -f "$OBJ"

printf 'built freestanding pull-renderer archive: %s\n' "$LIB"

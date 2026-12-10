#!/usr/bin/env bash
# 构建产物体积门禁。用法：
#   ./scripts/check-artifact-size.sh <binary> <target-triple>
set -euo pipefail

BIN="${1:?binary path}"
TARGET="${2:-x86_64-unknown-linux-musl}"
SIZE="$(stat -c %s "$BIN")"
MIB=$((1024 * 1024))

case "$TARGET" in
  x86_64-unknown-linux-musl) LIMIT=$((35 * MIB)) ;;
  aarch64-unknown-linux-musl) LIMIT=$((30 * MIB)) ;;
  x86_64-pc-windows-msvc) LIMIT=$((45 * MIB)) ;;
  *) LIMIT=$((45 * MIB)) ;;
esac

printf 'artifact size: %s\n' "$(numfmt --to=iec-i --suffix=B "$SIZE" 2>/dev/null || echo "$SIZE bytes")"
printf 'artifact budget: %s\n' "$(numfmt --to=iec-i --suffix=B "$LIMIT" 2>/dev/null || echo "$LIMIT bytes")"

if (( SIZE > LIMIT )); then
  echo "error: $BIN exceeds the $TARGET size budget" >&2
  exit 1
fi
if (( SIZE > LIMIT * 95 / 100 )); then
  echo "warning: $BIN is above 95% of the $TARGET size budget" >&2
fi

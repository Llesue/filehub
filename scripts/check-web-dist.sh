#!/usr/bin/env bash
# web/dist 体积与旧哈希产物门禁。用法：
#   ./scripts/check-web-dist.sh [web/dist]
set -euo pipefail

DIST="${1:-web/dist}"
MIB=$((1024 * 1024))
KIB=1024

if [[ ! -f "$DIST/index.html" ]]; then
  echo "error: $DIST/index.html is missing; run pnpm build first" >&2
  exit 1
fi

INDEX_COUNT="$(find "$DIST/assets" -maxdepth 1 -type f -name 'index-*.js' 2>/dev/null | wc -l)"
if [[ "$INDEX_COUNT" -ne 1 ]]; then
  echo "error: $DIST contains $INDEX_COUNT index-*.js bundles; rebuild with an empty dist" >&2
  find "$DIST/assets" -maxdepth 1 -type f -name 'index-*.js' -printf '  %f\n' >&2 || true
  exit 1
fi

ENTRY="$(grep -o 'assets/index-[^"]*\.js' "$DIST/index.html" | head -n1 || true)"
if [[ -z "$ENTRY" || ! -f "$DIST/$ENTRY" ]]; then
  echo "error: cannot find the entry bundle referenced by $DIST/index.html" >&2
  exit 1
fi

TOTAL="$(find "$DIST" -type f -printf '%s\n' | awk '{s+=$1} END{print s+0}')"
GZIP="$(gzip -c "$DIST/$ENTRY" | wc -c)"

printf 'web dist: %s\n' "$(numfmt --to=iec-i --suffix=B "$TOTAL" 2>/dev/null || echo "$TOTAL bytes")"
printf 'web entry gzip: %s\n' "$(numfmt --to=iec-i --suffix=B "$GZIP" 2>/dev/null || echo "$GZIP bytes")"

if (( TOTAL > 3 * MIB )); then
  echo "error: $DIST exceeds the 3 MiB web dist budget" >&2
  exit 1
fi
if (( GZIP > 250 * KIB )); then
  echo "error: $ENTRY gzip exceeds the 250 KiB budget" >&2
  exit 1
fi

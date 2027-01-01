#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/data/builtin-opml/bestblogs.opml"
SNAP="$ROOT/scripts/bestblogs_merged.opml"
TMP="$OUT.tmp.$$"
mkdir -p "$(dirname "$OUT")"
trap 'rm -f "$TMP"' EXIT

valid() {
  [ -f "$1" ] && python3 - "$1" 2>/dev/null <<'PY'
import sys, xml.etree.ElementTree as ET
sys.exit(not any((o.get("xmlUrl") or "").strip() and "合集/精选入门包" in o.get("category", "").split(",")
                 for o in ET.parse(sys.argv[1]).iter("outline")))
PY
}

# 1. Valid cache under 24h: use directly without hitting the network
if valid "$OUT" && [ -n "$(find "$OUT" -mmin -1440)" ]; then
  exit 0
fi

# 2. Fetch into same-filesystem temp file, validate, and atomically replace
if python3 "$ROOT/scripts/fetch_bestblogs_opml.py" \
     --tag-format scoped --exclude-full-tag --group-by none -o "$TMP" \
   && valid "$TMP"; then
  mv "$TMP" "$OUT"
# 3. Fallback to valid stale cache (touch to avoid retrying for 24h)
elif valid "$OUT"; then
  echo "warning: failed to refresh built-in OPML; reusing stale cache at $OUT" >&2
  touch "$OUT"
# 4. Fallback to valid repository snapshot
elif valid "$SNAP"; then
  echo "warning: failed to refresh built-in OPML; falling back to snapshot at $SNAP" >&2
  cp "$SNAP" "$TMP"
  mv "$TMP" "$OUT"
# 5. No valid built-in OPML available
else
  echo "error: failed to fetch built-in OPML and no valid cache or snapshot exists" >&2
  exit 1
fi

#!/usr/bin/env bash
set -euo pipefail

DITING_VERSION="0.18.2"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN_DIR="$ROOT/apps/desktop/src-tauri/binaries"
BASE_URL="https://github.com/yinnho/diting/releases/download/v${DITING_VERSION}"

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "error: neither sha256sum nor shasum found" >&2
    exit 1
  fi
}

resolve_triple() {
  if [ -n "${1:-}" ]; then
    echo "$1"
    return 0
  fi
  if [ -n "${TAURI_ENV_TARGET_TRIPLE:-}" ]; then
    echo "$TAURI_ENV_TARGET_TRIPLE"
    return 0
  fi
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "${os}/${arch}" in
    Darwin/arm64) echo "aarch64-apple-darwin" ;;
    Linux/x86_64) echo "x86_64-unknown-linux-gnu" ;;
    *)
      echo "error: unsupported host platform ${os}/${arch}; pass target triple explicitly" >&2
      exit 1
      ;;
  esac
}

pinned_sha256() {
  case "$1" in
    aarch64-apple-darwin)
      echo "e61bdd124b0b47c21931d107cee360bfab52739406ee7f310fdc90dfdb78e9fd"
      ;;
    x86_64-unknown-linux-gnu)
      echo "204b942440e4a60c22c4d51c49fc3377adeeb3220b9514972000aea2770e5f7c"
      ;;
    *)
      echo "error: unsupported diting target triple '$1'" >&2
      exit 1
      ;;
  esac
}

TRIPLE="$(resolve_triple "${1:-}")"
EXPECTED_SHA256="$(pinned_sha256 "$TRIPLE")"
EXPECTED_STAMP="${EXPECTED_SHA256} ${DITING_VERSION}"
DEST="$BIN_DIR/diting-${TRIPLE}"
STAMP="$BIN_DIR/.diting-${TRIPLE}.sha256"

if [ -x "$DEST" ] && [ -f "$STAMP" ] && [ "$(cat "$STAMP")" = "$EXPECTED_STAMP" ]; then
  exit 0
fi

TMPDIR="$(mktemp -d)"
DEST_TMP="$BIN_DIR/.diting-${TRIPLE}.tmp.$$"
trap 'rm -rf "$TMPDIR" "$DEST_TMP"' EXIT

ARCHIVE_NAME="diting-${DITING_VERSION}-${TRIPLE}.tar.gz"
ARCHIVE_PATH="$TMPDIR/$ARCHIVE_NAME"
SHA_PATH="$TMPDIR/${ARCHIVE_NAME}.sha256"

echo "Downloading ${ARCHIVE_NAME} ..."
curl -fsSL "${BASE_URL}/${ARCHIVE_NAME}" -o "$ARCHIVE_PATH"
curl -fsSL "${BASE_URL}/${ARCHIVE_NAME}.sha256" -o "$SHA_PATH"

ACTUAL_SHA256="$(sha256_file "$ARCHIVE_PATH")"
ASSET_SHA256="$(awk 'NR==1{print $1}' "$SHA_PATH")"

if [ "$ACTUAL_SHA256" != "$EXPECTED_SHA256" ]; then
  echo "error: SHA-256 mismatch for ${ARCHIVE_NAME} against pinned digest (expected ${EXPECTED_SHA256}, got ${ACTUAL_SHA256})" >&2
  exit 1
fi
if [ "$ACTUAL_SHA256" != "$ASSET_SHA256" ]; then
  echo "error: SHA-256 mismatch for ${ARCHIVE_NAME} against .sha256 asset (asset ${ASSET_SHA256}, got ${ACTUAL_SHA256})" >&2
  exit 1
fi

tar -xzf "$ARCHIVE_PATH" -C "$TMPDIR"
BIN_PATH="$(find "$TMPDIR" -type f -name 'diting' | head -n 1)"
if [ -z "$BIN_PATH" ] || [ ! -f "$BIN_PATH" ]; then
  echo "error: diting binary not found in ${ARCHIVE_NAME}" >&2
  exit 1
fi

mkdir -p "$BIN_DIR"
cp "$BIN_PATH" "$DEST_TMP"
chmod 0755 "$DEST_TMP"
mv -f "$DEST_TMP" "$DEST"
printf '%s\n' "$EXPECTED_STAMP" > "$STAMP"

#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODEL_DIR="$ROOT/data/blink-multilingual-64M-int8"
BASE_URL="https://huggingface.co/minishlab/blink-multilingual-64M-int8/resolve/main"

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

ensure_file() {
  local name="$1"
  local expected="$2"
  local dest="$MODEL_DIR/$name"
  local tmp="$dest.tmp.$$"

  if [ -f "$dest" ] && [ "$(sha256_file "$dest")" = "$expected" ]; then
    return 0
  fi

  mkdir -p "$MODEL_DIR"
  echo "Downloading $name ..."
  curl -fsSL "$BASE_URL/$name" -o "$tmp"
  local actual
  actual="$(sha256_file "$tmp")"
  if [ "$actual" != "$expected" ]; then
    rm -f "$tmp"
    echo "error: SHA-256 mismatch for $name (expected $expected, got $actual)" >&2
    exit 1
  fi
  mv "$tmp" "$dest"
}

ensure_file "config.json" "829feadfefd9a20c0b23995cbc0d946b49c9b52f055580576d9f305facc55280"
ensure_file "model.safetensors" "728507cfe6788644c6186c18d883c3804468cd14fa317d938a596c12b34df88d"
ensure_file "tokenizer.json" "ef35c27d219591f17dede1e0c14f4c5b9ccf5240faad4b1bb24bcbf51470b97d"

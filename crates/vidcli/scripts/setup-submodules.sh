#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

init_sub() {
    local sub="$1"
    local ref_dir="$2"
    if [ ! -e "$sub/Cargo.toml" ]; then
        if [ -d "$ref_dir/.git" ]; then
            git submodule update --init --reference "$ref_dir" "$sub"
        else
            git submodule update --init "$sub"
        fi
    fi
}

init_sub "third_party/rdlp" "$ROOT/../../3rd/rdlp"
init_sub "third_party/remade_ffmpeg_rs" "$ROOT/../../3rd/remade_ffmpeg_rs"

PATCH="$ROOT/patches/rdlp/0001-vidcli-hooks.patch"
if grep -q "pub trait JsRunner" "$ROOT/third_party/rdlp/src/js.rs" 2>/dev/null; then
    echo "rdlp patch already applied."
else
    echo "Applying $PATCH ..."
    git -C "$ROOT/third_party/rdlp" apply --check "$PATCH"
    git -C "$ROOT/third_party/rdlp" apply "$PATCH"
    echo "rdlp patch applied successfully."
fi

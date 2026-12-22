#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${1:-all}"
PATCH="$ROOT/patches/rdlp/0001-vidcli-hooks.patch"

cd "$ROOT"

update_rdlp() {
    echo "=== Updating third_party/rdlp ==="
    if ! git -C "$ROOT/third_party/rdlp" diff --cached --quiet; then
        echo "ERROR: third_party/rdlp has staged changes; commit or reset them before updating." >&2
        exit 1
    fi
    if [ -n "$(git -C "$ROOT/third_party/rdlp" ls-files --others --exclude-standard)" ]; then
        echo "ERROR: third_party/rdlp has untracked files; clean them before updating." >&2
        exit 1
    fi
    if ! git -C "$ROOT/third_party/rdlp" diff --quiet; then
        if git -C "$ROOT/third_party/rdlp" apply --reverse --check "$PATCH" 2>/dev/null; then
            git -C "$ROOT/third_party/rdlp" apply --reverse "$PATCH"
        else
            echo "ERROR: third_party/rdlp has local modifications outside $PATCH; aborting." >&2
            exit 1
        fi
        if ! git -C "$ROOT/third_party/rdlp" diff --quiet; then
            echo "ERROR: third_party/rdlp still has unrelated local modifications after reverting $PATCH; aborting." >&2
            exit 1
        fi
    fi
    git -C "$ROOT/third_party/rdlp" fetch origin
    git -C "$ROOT/third_party/rdlp" checkout --detach origin/HEAD
    echo "Re-applying $PATCH (--3way)..."
    git -C "$ROOT/third_party/rdlp" apply --3way "$PATCH"
    git -C "$ROOT/third_party/rdlp" reset -q
}

update_rff() {
    echo "=== Updating third_party/remade_ffmpeg_rs ==="
    git -C "$ROOT/third_party/remade_ffmpeg_rs" fetch origin
    git -C "$ROOT/third_party/remade_ffmpeg_rs" checkout --detach origin/HEAD
}

case "$TARGET" in
    rdlp) update_rdlp ;;
    remade_ffmpeg_rs) update_rff ;;
    all)
        update_rdlp
        update_rff
        ;;
    *)
        echo "Usage: $0 [rdlp|remade_ffmpeg_rs|all]" >&2
        exit 1
        ;;
esac

echo "=== Running rdlp vidcli_* patch tests ==="
cargo test --manifest-path "$ROOT/third_party/rdlp/Cargo.toml" --no-default-features --lib vidcli_

echo "=== Running full vidcli offline regression suite ==="
cargo test --lib
cargo test --tests
cargo check --no-default-features

echo "=== All checks passed. Review 'git status' and commit updated submodule SHAs. ==="

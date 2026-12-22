#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

DRY_RUN=0
WATCH=0
BUMP_ARG=""

for arg in "$@"; do
  case "$arg" in
    --dry-run) DRY_RUN=1 ;;
    --watch) WATCH=1 ;;
    -h|--help)
      cat <<'EOF'
Usage: scripts/release.sh [patch|minor|major|X.Y.Z] [--dry-run] [--watch]

Bumps the IdeaDig version (default: patch +1, or initial v0.1.0 if no v* tags exist),
commits the version sync, creates tag vX.Y.Z, and pushes main + tag to origin to
trigger the GitHub Actions macOS ARM64 release workflow.
EOF
      exit 0
      ;;
    *)
      if [ -n "$BUMP_ARG" ]; then
        echo "error: unexpected extra argument: $arg" >&2
        exit 1
      fi
      BUMP_ARG="$arg"
      ;;
  esac
done

CURRENT_BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [ "$CURRENT_BRANCH" != "main" ]; then
  echo "error: releases must be cut from 'main' (current branch: $CURRENT_BRANCH)" >&2
  exit 1
fi

if [ "$DRY_RUN" -eq 0 ] && [ -n "$(git status --porcelain)" ]; then
  echo "error: working tree is not clean; commit or stash changes before releasing" >&2
  exit 1
fi

CURRENT_VERSION="$(python3 - <<'PY'
import json, pathlib
print(json.loads(pathlib.Path("apps/desktop/src-tauri/tauri.conf.json").read_text())["version"])
PY
)"

EXISTING_V_TAGS="$(git tag -l 'v[0-9]*.[0-9]*.[0-9]*')"

NEXT_VERSION="$(python3 - "$CURRENT_VERSION" "$BUMP_ARG" "$EXISTING_V_TAGS" <<'PY'
import re, sys

current, arg, existing_tags = sys.argv[1], sys.argv[2], sys.argv[3].strip()
m = re.fullmatch(r'(\d+)\.(\d+)\.(\d+)', current)
if not m:
    raise SystemExit(f"error: invalid current version '{current}'")
major, minor, patch = map(int, m.groups())

if not arg:
    if not existing_tags and current == "0.1.0":
        print("0.1.0")
    else:
        print(f"{major}.{minor}.{patch + 1}")
elif arg == "patch":
    print(f"{major}.{minor}.{patch + 1}")
elif arg == "minor":
    print(f"{major}.{minor + 1}.0")
elif arg == "major":
    print(f"{major + 1}.0.0")
elif re.fullmatch(r'\d+\.\d+\.\d+', arg):
    print(arg)
else:
    raise SystemExit(f"error: invalid bump target '{arg}' (use patch|minor|major|X.Y.Z)")
PY
)"

TAG="v${NEXT_VERSION}"

if git rev-parse -q --verify "refs/tags/${TAG}" >/dev/null 2>&1; then
  echo "error: tag ${TAG} already exists" >&2
  exit 1
fi

echo "Current version : ${CURRENT_VERSION}"
echo "Release version : ${NEXT_VERSION} (tag ${TAG})"

if [ "$DRY_RUN" -eq 1 ]; then
  if [ "$NEXT_VERSION" != "$CURRENT_VERSION" ]; then
    echo "[dry-run] Would update version to ${NEXT_VERSION} in:"
    echo "  - apps/desktop/src-tauri/tauri.conf.json"
    echo "  - apps/desktop/src-tauri/Cargo.toml"
    echo "  - apps/desktop/ui/package.json"
    echo "  - Cargo.lock (ideadig-desktop)"
    echo "[dry-run] Would run: git commit -m \"chore(release): ${TAG}\""
  fi
  echo "[dry-run] Would run: git tag -a \"${TAG}\" -m \"Release ${TAG}\""
  echo "[dry-run] Would run: git push origin main \"${TAG}\""
  exit 0
fi

if [ "$NEXT_VERSION" != "$CURRENT_VERSION" ]; then
  python3 - "$NEXT_VERSION" <<'PY'
import json, pathlib, re, sys

next_ver = sys.argv[1]

for json_path in ("apps/desktop/src-tauri/tauri.conf.json", "apps/desktop/ui/package.json"):
    p = pathlib.Path(json_path)
    data = json.loads(p.read_text())
    data["version"] = next_ver
    p.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")

cargo_path = pathlib.Path("apps/desktop/src-tauri/Cargo.toml")
cargo_text = cargo_path.read_text()
updated, n = re.subn(r'(?m)^(version\s*=\s*")[^"]+(")', rf'\g<1>{next_ver}\2', cargo_text, count=1)
assert n == 1, "failed to update apps/desktop/src-tauri/Cargo.toml version"
cargo_path.write_text(updated)

lock_path = pathlib.Path("Cargo.lock")
if lock_path.exists():
    lock_text = lock_path.read_text()
    updated_lock, n_lock = re.subn(
        r'(\[\[package\]\]\nname = "ideadig-desktop"\nversion = ")[^"]+(")',
        rf'\g<1>{next_ver}\2',
        lock_text,
        count=1,
    )
    if n_lock == 1:
        lock_path.write_text(updated_lock)
PY

  git add apps/desktop/src-tauri/tauri.conf.json apps/desktop/src-tauri/Cargo.toml apps/desktop/ui/package.json Cargo.lock
  git commit -m "chore(release): ${TAG}"
fi

git tag -a "${TAG}" -m "Release ${TAG}"
git push origin main "${TAG}"

echo "Pushed ${TAG}; GitHub Actions macOS ARM64 release workflow triggered."
if command -v gh >/dev/null 2>&1; then
  if [ "$WATCH" -eq 1 ]; then
    sleep 3
    RUN_ID="$(gh run list --workflow release-macos-arm64.yml --limit 1 --json databaseId --jq '.[0].databaseId')"
    if [ -n "$RUN_ID" ]; then
      gh run watch "$RUN_ID" --exit-status
    fi
  else
    echo "Track build with: gh run list --workflow release-macos-arm64.yml --limit 3"
  fi
fi

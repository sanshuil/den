#!/bin/sh
# Release the version in Cargo.toml: tag v<version> and push it. The release
# workflow (.github/workflows/release.yml) tests, builds the macOS universal
# binary and publishes it; install.sh downloads the latest one.
#   1. bump `version` in Cargo.toml, `cargo build`, commit
#   2. scripts/release.sh
set -eu
cd "$(dirname "$0")/.."

ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
tag=v$ver
[ -z "$(git status --porcelain)" ] || { echo "working tree is not clean" >&2; exit 1; }
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git ls-remote --exit-code --tags origin "$tag" >/dev/null 2>&1; then
  echo "$tag exists already: bump version in Cargo.toml first" >&2
  exit 1
fi
git push origin HEAD
git tag "$tag"
git push origin "$tag"
echo "pushed $tag; watch the build: gh run watch"

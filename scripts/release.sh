#!/bin/sh
# Build the macOS universal binary and publish it as a GitHub release:
#   scripts/release.sh            # tag v<version from Cargo.toml>
# install.sh downloads den-macos-universal.tar.gz from the latest release.
set -eu
cd "$(dirname "$0")/.."

ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
tag=v$ver
[ -z "$(git status --porcelain)" ] || { echo "working tree is not clean" >&2; exit 1; }

out=target/release-dist
mkdir -p "$out"
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  rustup target add "$t" >/dev/null
  cargo build --release --locked --target "$t"
done
lipo -create -output "$out/den" \
  target/aarch64-apple-darwin/release/den target/x86_64-apple-darwin/release/den
codesign --force -s - "$out/den"
tar -czf "$out/den-macos-universal.tar.gz" -C "$out" den
(cd "$out" && shasum -a 256 den-macos-universal.tar.gz >den-macos-universal.tar.gz.sha256)

git push origin HEAD
gh release create "$tag" "$out/den-macos-universal.tar.gz" "$out/den-macos-universal.tar.gz.sha256" \
  --target "$(git rev-parse HEAD)" --title "den $ver" --generate-notes

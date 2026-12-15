#!/bin/sh
# den installer:
#   curl -fsSL https://raw.githubusercontent.com/sanshuil/den/master/install.sh | sh
#
# Puts the den binary on this machine (a release build for macOS; built with
# cargo elsewhere), then runs `den init` and `den doctor`.
#
#   DEN_INSTALL_DIR=<dir>   where the binary goes (default: next to an
#                           existing den, else ~/.local/bin)
#   DEN_VERSION=v0.1.0      a release tag instead of the latest
#   DEN_NO_INIT=1           install the binary only
set -eu

REPO=sanshuil/den
say() { printf '%s\n' "$*"; }
die() { printf 'den install: %s\n' "$*" >&2; exit 1; }

# A den session's shims must not get in the way of the installer itself.
dir=${DEN_INSTALL_DIR-}
if [ -z "$dir" ]; then
  old=$(command -v den 2>/dev/null || true)
  case "$old" in
    /*) dir=$(dirname "$old") ;;
    *) dir=$HOME/.local/bin ;;
  esac
fi
mkdir -p "$dir" || die "cannot create $dir"

tmp=$(mktemp -d) || die "mktemp failed"
trap 'command rm -rf "$tmp"' EXIT

from_release() {
  [ "$(uname -s)" = Darwin ] || return 1
  asset=den-macos-universal.tar.gz
  if [ -n "${DEN_VERSION-}" ]; then
    base=https://github.com/$REPO/releases/download/$DEN_VERSION
  else
    base=https://github.com/$REPO/releases/latest/download
  fi
  curl -fsSL "$base/$asset" -o "$tmp/$asset" || return 1
  curl -fsSL "$base/$asset.sha256" -o "$tmp/$asset.sha256" || return 1
  want=$(cut -d' ' -f1 <"$tmp/$asset.sha256")
  have=$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)
  [ "$want" = "$have" ] || die "checksum mismatch for $asset"
  tar -xzf "$tmp/$asset" -C "$tmp" || return 1
  [ -f "$tmp/den" ] || return 1
  # replace by rename: a running den keeps its old file
  cp "$tmp/den" "$dir/.den.new" && chmod 755 "$dir/.den.new" && mv -f "$dir/.den.new" "$dir/den"
}

from_cargo() {
  command -v cargo >/dev/null 2>&1 || return 1
  say "no release build for this system; building with cargo"
  cargo install --git "https://github.com/$REPO" ${DEN_VERSION:+--tag "$DEN_VERSION"} --root "$tmp/cargo" --force
  cp "$tmp/cargo/bin/den" "$dir/.den.new" && chmod 755 "$dir/.den.new" && mv -f "$dir/.den.new" "$dir/den"
}

from_release || from_cargo || die "no release build for $(uname -sm) and no cargo to build one (https://rustup.rs)"
say "installed $("$dir/den" --version) in $dir"

if [ -z "${DEN_NO_INIT-}" ]; then
  "$dir/den" init
  say
  "$dir/den" doctor || true
fi

case ":$PATH:" in
  *":$dir:"*) ;;
  *) say; say "$dir is not on your PATH. Add it:"; say "  echo 'export PATH=\"$dir:\$PATH\"' >> ~/.zshrc" ;;
esac

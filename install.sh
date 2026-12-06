#!/bin/sh
# Cairnex installer for Linux and macOS (SPEC-004 sections 8, 9).
#
#   curl -fsSL https://raw.githubusercontent.com/aturcino/cairnex/main/install.sh | sh
#
# Downloads the release binary for this machine, verifies it against the
# release's SHA256SUMS, and installs it. No root, no shell profile changes.
#
# Options:  --dir <path>      install directory (default ~/.local/bin)
#           --version <tag>   release tag, e.g. v0.1.0 (default: latest)
# Environment (for mirrors and tests): CAIRNEX_REPO, CAIRNEX_BASE_URL,
# CAIRNEX_TARGET.
set -eu

REPO="${CAIRNEX_REPO:-aturcino/cairnex}"
VERSION="latest"
DIR="${HOME:-.}/.local/bin"

die() { echo "install.sh: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --dir) [ $# -ge 2 ] || die "--dir needs a value"; DIR="$2"; shift 2 ;;
    --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION="$2"; shift 2 ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    *) die "unknown option '$1'" ;;
  esac
done

target() {
  if [ -n "${CAIRNEX_TARGET:-}" ]; then echo "$CAIRNEX_TARGET"; return; fi
  os=$(uname -s); arch=$(uname -m)
  case "$arch" in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *) die "unsupported CPU architecture '$arch'" ;;
  esac
  case "$os" in
    Linux) echo "$arch-unknown-linux-musl" ;;
    Darwin) echo "$arch-apple-darwin" ;;
    *) die "unsupported OS '$os' (on Windows use install.ps1)" ;;
  esac
}

if [ -n "${CAIRNEX_BASE_URL:-}" ]; then
  BASE="$CAIRNEX_BASE_URL"
elif [ "$VERSION" = "latest" ]; then
  BASE="https://github.com/$REPO/releases/latest/download"
else
  BASE="https://github.com/$REPO/releases/download/$VERSION"
fi

fetch() { # fetch <url> <dest>
  if command -v curl >/dev/null 2>&1; then curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then wget -q "$1" -O "$2"
  else die "need curl or wget"; fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d ' ' -f 1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d ' ' -f 1
  else die "need sha256sum or shasum to verify the download"; fi
}

TARGET=$(target)
ASSET="cairnex-$TARGET.tar.gz"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

echo "Downloading $ASSET ..."
fetch "$BASE/$ASSET" "$TMP/$ASSET" || die "download failed: $BASE/$ASSET"
fetch "$BASE/SHA256SUMS" "$TMP/SHA256SUMS" || die "download failed: $BASE/SHA256SUMS"

want=$(grep " $ASSET\$" "$TMP/SHA256SUMS" | head -n 1 | cut -d ' ' -f 1)
[ -n "$want" ] || die "$ASSET is not listed in SHA256SUMS"
got=$(sha256_of "$TMP/$ASSET")
[ "$want" = "$got" ] || die "checksum mismatch for $ASSET (expected $want, got $got); nothing was installed"

mkdir -p "$TMP/x"
tar -xzf "$TMP/$ASSET" -C "$TMP/x"
[ -f "$TMP/x/cairnex" ] || die "the archive does not contain a cairnex binary"
mkdir -p "$DIR"
cp "$TMP/x/cairnex" "$DIR/cairnex.new"
chmod 755 "$DIR/cairnex.new"
mv "$DIR/cairnex.new" "$DIR/cairnex"

echo "Installed cairnex to $DIR/cairnex"
case ":$PATH:" in
  *":$DIR:"*) ;;
  *) echo "Note: $DIR is not on your PATH. Run it as: $DIR/cairnex dev --demo" ;;
esac
echo "Next: cairnex dev --demo"

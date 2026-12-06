#!/usr/bin/env bash
# SPEC-004 T4: install.sh against a fake local release.
#   - installs the binary for the platform
#   - refuses a wrong checksum and leaves nothing installed
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$(pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
sha() { if command -v sha256sum >/dev/null; then sha256sum "$1" | cut -d ' ' -f 1; else shasum -a 256 "$1" | cut -d ' ' -f 1; fi; }

target=x86_64-unknown-linux-musl
release="$work/release"; mkdir -p "$release" "$work/pkg"
printf '#!/bin/sh\necho "cairnex fake 0.0.0"\n' > "$work/pkg/cairnex"; chmod +x "$work/pkg/cairnex"
tar -czf "$release/cairnex-$target.tar.gz" -C "$work/pkg" cairnex
printf '%s  cairnex-%s.tar.gz\n' "$(sha "$release/cairnex-$target.tar.gz")" "$target" > "$release/SHA256SUMS"

# Git Bash on Windows: native curl needs a Windows-style path in file:// URLs.
url_path="$release"; if command -v cygpath >/dev/null; then url_path="/$(cygpath -m "$release")"; fi
run() { CAIRNEX_BASE_URL="file://$url_path" CAIRNEX_TARGET="$target" sh "$root/install.sh" --dir "$1"; }

# 1. Good release: installed and runnable.
run "$work/bin" >/dev/null
[ -x "$work/bin/cairnex" ] || { echo "FAIL: binary not installed"; exit 1; }
[ "$("$work/bin/cairnex")" = "cairnex fake 0.0.0" ] || { echo "FAIL: wrong binary"; exit 1; }

# 2. Wrong checksum: fails, installs nothing.
printf '%s  cairnex-%s.tar.gz\n' "$(printf 'bad' | sha /dev/stdin)" "$target" > "$release/SHA256SUMS"
if run "$work/bin2" >"$work/out" 2>&1; then echo "FAIL: accepted a wrong checksum"; exit 1; fi
grep -q "checksum mismatch" "$work/out" || { echo "FAIL: unclear error"; cat "$work/out"; exit 1; }
[ ! -e "$work/bin2/cairnex" ] || { echo "FAIL: installed despite mismatch"; exit 1; }

# 3. Missing entry in SHA256SUMS: fails.
: > "$release/SHA256SUMS"
if run "$work/bin3" >/dev/null 2>&1; then echo "FAIL: accepted a missing checksum entry"; exit 1; fi
[ ! -e "$work/bin3/cairnex" ] || { echo "FAIL: installed without a checksum"; exit 1; }

echo "OK: install.sh"

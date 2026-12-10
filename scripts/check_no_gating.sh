#!/usr/bin/env bash
# SPEC-000 C5: fail if anything looks like a paywalled or license-gated feature.
set -euo pipefail
if grep -rniE 'license[_-]?key|enterprise[_-]?(only|edition|feature)|paywall|premium[_-]?feature' \
     src/ Cargo.toml 2>/dev/null; then
  echo "FAIL: possible gated feature found (SPEC-000 C5)"; exit 1
fi
# SPEC-005 T12: no cargo feature or build tag may switch security code on or off.
if grep -rnE 'cfg\(.*feature' src/ 2>/dev/null; then
  echo "FAIL: cfg(feature) in src/ (SPEC-005 section 25)"; exit 1
fi
if grep -nE '^\[features\]' Cargo.toml; then
  echo "FAIL: Cargo features declared (SPEC-005 section 25)"; exit 1
fi
echo "OK: no gated features found"

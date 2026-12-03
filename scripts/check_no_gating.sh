#!/usr/bin/env bash
# SPEC-000 C5: fail if anything looks like a paywalled or license-gated feature.
set -euo pipefail
if grep -rniE 'license[_-]?key|enterprise[_-]?(only|edition|feature)|paywall|premium[_-]?feature' \
     src/ Cargo.toml 2>/dev/null; then
  echo "FAIL: possible gated feature found (SPEC-000 C5)"; exit 1
fi
echo "OK: no gated features found"

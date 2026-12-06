#!/usr/bin/env bash
# SPEC-004 section 16 (C8): the release binary reaches "ready" and serves the
# UI with all outbound networking blocked. Linux only (needs sudo + unshare).
# Usage: BIN=path/to/cairnex scripts/check_no_network.sh
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Linux ]; then echo "SKIP: needs Linux network namespaces"; exit 0; fi
export BIN="$(cd "$(dirname "${BIN:-target/release/cairnex}")" && pwd)/$(basename "${BIN:-target/release/cairnex}")"
export WORK=$(mktemp -d); trap 'rm -rf "$WORK"' EXIT
chmod 777 "$WORK"

# A fresh network namespace has no routes and a down loopback interface.
sudo -E unshare -n bash -c '
  set -euo pipefail
  ip link set lo up
  if curl -s -m 3 https://example.com >/dev/null 2>&1; then echo "FAIL: network is not blocked"; exit 1; fi
  "$BIN" dev --demo --data-dir "$WORK/data" >"$WORK/out" 2>&1 &
  pid=$!
  trap "kill $pid 2>/dev/null || true" EXIT
  for _ in $(seq 1 100); do curl -fs http://127.0.0.1:4318/healthz >/dev/null 2>&1 && break; sleep 0.1; done
  curl -fs http://127.0.0.1:4318/healthz >/dev/null || { echo "FAIL: not ready without network"; cat "$WORK/out"; exit 1; }
  curl -fs http://127.0.0.1:4318/ | grep -q Cairnex || { echo "FAIL: UI not served"; exit 1; }
  echo "OK: ready and serving with outbound networking blocked"
'

#!/usr/bin/env bash
# C2: idle RSS after startup. Budget: under 100 MB.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
"$BIN" --data-dir "$dir" >/dev/null & pid=$!
wait_ready; sleep 3
mb=$(rss_mb $pid)
echo "idle RSS: ${mb} MB (budget 100 MB)"
[ "$mb" -lt 100 ]

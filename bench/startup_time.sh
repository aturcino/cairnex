#!/usr/bin/env bash
# C4: process start to ready. Budget: under 2000 ms.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
start=$(now_ms)
"$BIN" --data-dir "$dir" >/dev/null & pid=$!
wait_ready
ms=$(( $(now_ms) - start ))
echo "startup: ${ms} ms (budget 2000 ms)"
[ "$ms" -lt 2000 ]

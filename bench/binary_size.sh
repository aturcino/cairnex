#!/usr/bin/env bash
# C3: release binary size. Budget: under 50 MB.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
size=$(( $(wc -c < "$BIN") / 1048576 ))
echo "binary size: ${size} MB (budget 50 MB)"
[ "$size" -lt 50 ]

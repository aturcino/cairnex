#!/usr/bin/env bash
# SPEC-003 §7: GET /api/trace/<id> for a trace with 1,000 spans. Target: < 200 ms.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
"$BIN" --data-dir "$dir" >/dev/null & pid=$!
wait_ready
id=5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b
t="$(date +%s)000000000"
span='{"traceId":"'$id'","spanId":"0102030405060708","name":"GET /bench","startTimeUnixNano":"'$t'","endTimeUnixNano":"'$t'"}'
spans=$(for _ in $(seq 1000); do printf '%s,' "$span"; done | sed 's/,$//')
printf '{"resourceSpans":[{"scopeSpans":[{"spans":[%s]}]}]}' "$spans" |
  curl -fs -o /dev/null -H 'content-type: application/json' --data-binary @- "http://$HTTP/v1/traces"
sleep 1
ms=$(curl -fs -o /dev/null -w '%{time_total}' "http://$HTTP/api/trace/$id" | awk '{printf "%d", $1 * 1000}')
echo "trace of 1000 spans: ${ms} ms (target 200 ms)"
[ "$ms" -lt 200 ]

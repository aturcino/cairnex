#!/usr/bin/env bash
# C2: RSS under sustained 1,000 log events/s (10 requests/s x 100 records)
# for DURATION seconds (default 60). Budget: under 512 MB.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
DURATION="${DURATION:-60}"
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
"$BIN" --data-dir "$dir" >/dev/null & pid=$!
wait_ready
rec='{"timeUnixNano":"1","severityText":"INFO","body":{"stringValue":"benchmark log line with some typical amount of text in it"}}'
recs=$(for _ in $(seq 100); do printf '%s,' "$rec"; done); recs=${recs%,}
payload="{\"resourceLogs\":[{\"scopeLogs\":[{\"logRecords\":[${recs}]}]}]}"
peak=0
for _ in $(seq 1 $((DURATION * 10))); do
  curl -fs -o /dev/null -H 'content-type: application/json' -d "$payload" "http://$HTTP/v1/logs" &
  sleep 0.1
  mb=$(rss_mb $pid); [ "$mb" -gt "$peak" ] && peak=$mb
done
wait
echo "peak RSS under load: ${peak} MB (budget 512 MB)"
[ "$peak" -lt 512 ]

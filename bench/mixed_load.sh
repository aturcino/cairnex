#!/usr/bin/env bash
# C2 with all signals (SPEC-003 T11): peak RSS at ~1,000 mixed events/s
# (10 requests/s x 100 records, rotating logs, traces, metrics) for DURATION
# seconds (default 60). Budget: under 512 MB.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
DURATION="${DURATION:-60}"
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
"$BIN" --data-dir "$dir" >/dev/null & pid=$!
wait_ready
t="$(date +%s)000000000"
rep() { for _ in $(seq 100); do printf '%s,' "$1"; done | sed 's/,$//'; }
L="{\"resourceLogs\":[{\"scopeLogs\":[{\"logRecords\":[$(rep '{"severityText":"INFO","body":{"stringValue":"benchmark log line"}}')]}]}]}"
S="{\"resourceSpans\":[{\"scopeSpans\":[{\"spans\":[$(rep '{"traceId":"5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b","spanId":"0102030405060708","name":"GET /bench","startTimeUnixNano":"'$t'","endTimeUnixNano":"'$t'"}')]}]}]}"
M="{\"resourceMetrics\":[{\"scopeMetrics\":[{\"metrics\":[$(rep '{"name":"bench.gauge","unit":"1","gauge":{"dataPoints":[{"timeUnixNano":"'$t'","asDouble":1.5}]}}')]}]}]}"
peak=0
for i in $(seq 1 $((DURATION * 10))); do
  case $((i % 3)) in 0) path=logs; body="$L";; 1) path=traces; body="$S";; *) path=metrics; body="$M";; esac
  curl -fs -o /dev/null -H 'content-type: application/json' -d "$body" "http://$HTTP/v1/$path" &
  sleep 0.1
  mb=$(rss_mb $pid); [ "$mb" -gt "$peak" ] && peak=$mb
done
wait
echo "peak RSS under mixed load: ${peak} MB (budget 512 MB)"
[ "$peak" -lt 512 ]

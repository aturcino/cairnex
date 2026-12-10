#!/usr/bin/env bash
# SPEC-005 T13: ready time and idle RSS with auth + TLS + audit all on, plus the
# 1,000 events/s peak (set LOAD=1, uses DURATION seconds, default 30).
# Budgets: ready < 2000 ms (C4), idle < 100 MB and load < 512 MB (C2).
# Compare with startup_time.sh / rss_idle.sh / rss_load.sh for the delta.
set -euo pipefail
cd "$(dirname "$0")/.."
. bench/common.sh
dir=$(mktemp -d); trap 'kill $pid 2>/dev/null; rm -rf "$dir"' EXIT
"$BIN" tls self-signed --out "$dir/certs" >/dev/null
key=$("$BIN" keys create --name bench --role admin --data-dir "$dir" 2>/dev/null | sed -n 's/^secret: //p')
auth=(-H "authorization: Bearer $key" --cacert "$dir/certs/cert.pem" --resolve "localhost:${HTTP##*:}:127.0.0.1")
start=$(now_ms)
"$BIN" --data-dir "$dir" --tls-cert "$dir/certs/cert.pem" --tls-key "$dir/certs/key.pem" >/dev/null & pid=$!
for _ in $(seq 1 400); do
  curl -fs "${auth[@]}" "https://localhost:${HTTP##*:}/healthz" >/dev/null 2>&1 && break
  sleep 0.01
done
ms=$(( $(now_ms) - start ))
echo "ready with auth+TLS+audit: ${ms} ms (budget 2000 ms)"
[ "$ms" -lt 2000 ]
sleep 3
mb=$(rss_mb $pid)
echo "idle RSS with auth+TLS+audit: ${mb} MB (budget 100 MB)"
[ "$mb" -lt 100 ]
if [ "${LOAD:-0}" = 1 ]; then
  rec='{"timeUnixNano":"1","severityText":"INFO","body":{"stringValue":"benchmark log line with some typical amount of text in it"}}'
  recs=$(for _ in $(seq 100); do printf '%s,' "$rec"; done); recs=${recs%,}
  payload="{\"resourceLogs\":[{\"scopeLogs\":[{\"logRecords\":[${recs}]}]}]}"
  peak=0
  for _ in $(seq 1 $(( ${DURATION:-30} * 10 ))); do
    curl -fs -o /dev/null "${auth[@]}" -H 'content-type: application/json' -d "$payload" "https://localhost:${HTTP##*:}/v1/logs" &
    sleep 0.1
    m=$(rss_mb $pid); [ "$m" -gt "$peak" ] && peak=$m
  done
  wait
  echo "peak RSS at 1,000 events/s with auth+TLS+audit: ${peak} MB (budget 512 MB)"
  [ "$peak" -lt 512 ]
fi

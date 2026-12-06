#!/usr/bin/env bash
# SPEC-004 T6: the sample app against a fresh `cairnex dev` produces logs,
# spans, and metrics, with at least one log and span sharing a trace id.
# Usage: BIN=path/to/cairnex tests/examples/test_python_app.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
BIN="${BIN:-target/debug/cairnex}"
PY="${PYTHON:-python3}"; command -v "$PY" >/dev/null || PY=python
HTTP_PORT="${HTTP_PORT:-14318}"; GRPC_PORT="${GRPC_PORT:-14317}"
work=$(mktemp -d); pid=""
trap '[ -n "$pid" ] && kill "$pid" 2>/dev/null; rm -rf "$work"' EXIT

"$PY" -m venv "$work/venv"
if [ -x "$work/venv/bin/python" ]; then vpy="$work/venv/bin/python"; else vpy="$work/venv/Scripts/python"; fi
"$vpy" -m pip install -q -r examples/python-app/requirements.txt

"$BIN" dev --listen "127.0.0.1:$HTTP_PORT" --grpc-listen "127.0.0.1:$GRPC_PORT" --data-dir "$work/data" >"$work/server.log" &
pid=$!
for _ in $(seq 1 100); do curl -fs "http://127.0.0.1:$HTTP_PORT/healthz" >/dev/null 2>&1 && break; sleep 0.1; done

OTEL_EXPORTER_OTLP_ENDPOINT="http://127.0.0.1:$HTTP_PORT" "$vpy" examples/python-app/app.py

q() {
  curl -fs -H 'content-type: application/json' -d "{\"sql\":\"$1\"}" "http://127.0.0.1:$HTTP_PORT/api/query" |
    "$vpy" -c 'import json,sys; print(json.load(sys.stdin)["rows"][0]["n"])'
}
fail=0
for t in logs spans metrics; do
  n=$(q "SELECT count(*) AS n FROM $t")
  echo "$t: $n"
  [ "$n" -gt 0 ] || { echo "FAIL: no $t"; fail=1; }
done
joined=$(q "SELECT count(*) AS n FROM logs l JOIN spans s ON l.trace_id = s.trace_id")
echo "logs joined to spans: $joined"
[ "$joined" -gt 0 ] || { echo "FAIL: no log shares a trace id with a span"; fail=1; }
[ "$fail" = 0 ] && echo "OK: python sample app"
exit "$fail"

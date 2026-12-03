# Shared helpers for bench scripts (SPEC-000 C2-C4). Linux/macOS, needs curl.
BIN="${BIN:-target/release/cairnex}"
HTTP="${HTTP:-127.0.0.1:4318}"
now_ms() { date +%s%3N; }
wait_ready() {
  for _ in $(seq 1 400); do
    curl -fs "http://$HTTP/healthz" >/dev/null 2>&1 && return 0
    sleep 0.01
  done
  return 1
}
rss_mb() { echo $(( $(ps -o rss= -p "$1") / 1024 )); }

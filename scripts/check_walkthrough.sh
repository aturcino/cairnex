#!/usr/bin/env bash
# SPEC-004 T7: run the commands in docs/five-minutes.md and fail if any command
# fails or the whole walkthrough takes longer than five minutes.
#
# Blocks marked `<!-- check -->` run in order; `<!-- check:background -->`
# starts the command in the background and waits until Cairnex answers.
# Blocks marked `<!-- nocheck ... -->` are skipped (covered by other tests).
#
# Usage: BIN=path/to/cairnex scripts/check_walkthrough.sh
set -euo pipefail
cd "$(dirname "$0")/.."
BIN="$(cd "$(dirname "${BIN:-target/release/cairnex}")" && pwd)/$(basename "${BIN:-target/release/cairnex}")"
DOC=docs/five-minutes.md
LIMIT=300

work=$(mktemp -d); bg=""
trap '[ -n "$bg" ] && kill $bg 2>/dev/null; rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/run"
cp "$BIN" "$work/bin/cairnex"
export PATH="$work/bin:$PATH"

# Split the doc into numbered scripts: NN.check or NN.background.
awk -v dir="$work" '
  /^<!-- check:background -->/ { mode = "background"; next }
  /^<!-- check -->/ { mode = "check"; next }
  /^```bash/ && mode != "" { n++; file = sprintf("%s/%02d.%s", dir, n, mode); inblock = 1; next }
  /^```/ && inblock { inblock = 0; mode = ""; next }
  inblock { print > file }
' "$DOC"

count=$(ls "$work" | grep -cE '^[0-9]+\.(check|background)$' || true)
[ "$count" -gt 0 ] || { echo "FAIL: no checked blocks found in $DOC"; exit 1; }

start=$(date +%s)
cd "$work/run"
for f in $(ls "$work" | grep -E '^[0-9]+\.(check|background)$' | sort); do
  echo "--- $f"; cat "$work/$f"
  case "$f" in
    *.background)
      bash "$work/$f" >"$work/$f.log" 2>&1 & bg="$bg $!"
      for _ in $(seq 1 100); do curl -fs http://127.0.0.1:4318/healthz >/dev/null 2>&1 && break; sleep 0.1; done
      curl -fs http://127.0.0.1:4318/healthz >/dev/null || { echo "FAIL: server did not start"; cat "$work/$f.log"; exit 1; }
      ;;
    *)
      bash -e "$work/$f" || { echo "FAIL: command failed in $f"; exit 1; }
      echo
      ;;
  esac
done
elapsed=$(( $(date +%s) - start ))
echo "walkthrough commands ran in ${elapsed}s (limit ${LIMIT}s)"
[ "$elapsed" -lt "$LIMIT" ]
echo "OK: walkthrough"

# bench/

Scripts here measure the SPEC-000 budgets. Run from the repo root after
`cargo build --release` (Linux/macOS, needs `curl`). Each prints the
measurement and exits non-zero if the budget is broken.

- `binary_size.sh`   release binary size (C3, < 50 MB)
- `startup_time.sh`  process start to ready (C4, < 2 s)
- `rss_idle.sh`      idle RSS after startup (C2, < 100 MB)
- `rss_load.sh`      peak RSS under 1,000 log events/s (C2, < 512 MB; `DURATION=60`)
- `mixed_load.sh`    same with logs, traces, and metrics mixed (SPEC-003 T11)
- `trace_latency.sh` `/api/trace/<id>` for a 1,000-span trace (SPEC-003 §7, < 200 ms)
- `security_overhead.sh` ready time and RSS with auth + TLS + audit on (SPEC-005 T13; `LOAD=1` adds the 1,000 events/s peak)
- `five_minutes.md`  scripted new-user walkthrough for the DX agent (C1)

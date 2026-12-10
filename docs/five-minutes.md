# Five minutes to your first log

This is the whole path from nothing to data on screen. Budget: under five
minutes. If it takes longer, or anything confuses you, that is a bug; please
open an issue.

## 1. Install (about 30 seconds)

Linux or macOS:

<!-- nocheck: needs a published release; covered by tests/install -->
```bash
curl -fsSL https://raw.githubusercontent.com/aturcino/cairnex/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/aturcino/cairnex/main/install.ps1 | iex
```

Or with Docker (the container needs an API key; `CAIRNEX_DEV=1` makes one and
prints it):

```bash
docker run --rm -p 127.0.0.1:4318:4318 -p 127.0.0.1:4317:4317 \
  -e CAIRNEX_DEV=1 -v cairnex-data:/data ghcr.io/aturcino/cairnex
```

Or build from source with the stable Rust toolchain: `cargo build --release`,
then use `./target/release/cairnex` below.

## 2. Start it with demo data

<!-- check:background -->
```bash
cairnex dev --demo
```

It prints the UI address, the OTLP endpoints, and a `curl` command. Cairnex
listens on localhost only, and keeps its data in `./cairnex-data`.

## 3. Open the UI

Open <http://127.0.0.1:4318> and press **Search**. You should see log lines
right away. Switch **Signal** to *Traces* or *Metrics*. Click a `trace_id` in
the logs to see that trace's spans and the logs that belong to it.

## 4. Send your own log

<!-- check -->
```bash
curl -f -H 'content-type: application/json' \
  -d '{"resourceLogs":[{"scopeLogs":[{"logRecords":[{"severityText":"INFO","body":{"stringValue":"hello from curl"}}]}]}]}' \
  http://127.0.0.1:4318/v1/logs
```

Press **Search** in the UI again, or type `hello` in the *body contains* box.

## 5. Ask a question in SQL

<!-- check -->
```bash
curl -fs http://127.0.0.1:4318/api/query -H 'content-type: application/json' \
  -d '{"sql":"SELECT severity, count(*) AS n FROM logs GROUP BY severity ORDER BY n DESC"}'
```

Follow a failing request from its log to its trace:

<!-- check -->
```bash
curl -fs http://127.0.0.1:4318/api/query -H 'content-type: application/json' \
  -d '{"sql":"SELECT l.body AS log, s.name AS span, s.status_code FROM logs l JOIN spans s ON l.trace_id = s.trace_id WHERE l.severity = '"'"'ERROR'"'"' LIMIT 5"}'
```

## 6. Send data from a real program

<!-- nocheck: needs pip and the network; covered by tests/examples -->
```bash
cd examples/python-app
pip install -r requirements.txt
python app.py
```

The sample app uses the standard OpenTelemetry SDK and sends logs, traces, and
metrics. Any OpenTelemetry SDK or Collector works the same way: point
`OTEL_EXPORTER_OTLP_ENDPOINT` at `http://127.0.0.1:4318` (HTTP) or
`http://127.0.0.1:4317` (gRPC).

## Next

- `cairnex --help` lists every option (retention, memory limits, ports).
- To accept data from other machines, run `cairnex --listen 0.0.0.0:4318
  --api-key YOUR_KEY`. Cairnex refuses to listen publicly without a key.
  See [security.md](security.md) for named keys, roles, TLS, and the audit log.

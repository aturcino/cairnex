# Security

Everything here is in the default build. Nothing is gated, and nothing calls
out to the network (SPEC-005).

## Keys and roles

```bash
cairnex keys create --name ci --role ingest --expires 90d   # prints the secret once
cairnex keys create --name grafana --role read
cairnex keys list                                           # never shows secrets
cairnex keys revoke ci
```

These commands work on `--data-dir` (default `./data`) and need no running
server. A running server notices changes within 5 seconds.

| Role | May do |
|---|---|
| `ingest` | send OTLP data (HTTP and gRPC) |
| `read` | queries, trace view, the UI's API calls |
| `admin` | everything `read` and `ingest` do, plus `GET /api/keys` and `GET /api/audit` |

Send a key as `Authorization: Bearer <key>`, `x-api-key: <key>`, or gRPC
`authorization` metadata. Wrong or missing keys get 401 (`UNAUTHENTICATED`), a
valid key with the wrong role gets 403 (`PERMISSION_DENIED`). Ten failures in a
minute from one address get 429 (`RESOURCE_EXHAUSTED`).

Keys are stored as SHA-256 hashes in `<data-dir>/keys.json`; the secret cannot
be recovered. On loopback with no keys, auth is off (`cairnex dev`). Once any key
exists, every request needs one. `--api-key` / `CAIRNEX_API_KEY` is an in-memory
`admin` key named `bootstrap`. The UI page and `/healthz` carry no data and need
no key; the UI sends the key you type into it.

## TLS

```bash
cairnex tls self-signed --out ./certs      # local use only, NOT for production
cairnex --tls-cert ./certs/cert.pem --tls-key ./certs/key.pem
```

TLS 1.2 minimum (1.3 preferred) on both the HTTP and gRPC ports, no plaintext
fallback, and a bad or mismatched pair stops startup. On Unix, `kill -HUP` makes
the server re-read the files; on Windows, restart. A public bind without TLS
prints a warning (a reverse proxy may terminate TLS instead).

## Audit log

`<data-dir>/audit/audit-YYYY-MM-DD.jsonl`, one JSON object per line: `ts`,
`event`, `key`, `peer`, `outcome`, `detail`, `prev`. Events: server start/stop,
key created/revoked, auth failures, denials, queries (with their **full SQL
text**, which may hold sensitive literals), audit reads, TLS load/reload
failures, and one ingest summary per key per minute. Secrets and payloads are
never logged.

Each line holds the SHA-256 of the previous line, so editing or removing a line
in the middle is caught by `cairnex audit verify`. Files rotate daily and are
kept 90 days (`--audit-retention`); they get 5% of `--max-disk`.

If the log cannot be written, queries and key management return 503 until it
can; ingest keeps working, and `/healthz` says so.

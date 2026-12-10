# Cairnex

**Observability that works in five minutes, on a laptop or a $5 server, with no paywalled security features and a permissive license.**

> **Status: pre-alpha (Iteration 3).** OTLP logs, traces, and metrics go in over
> HTTP or gRPC, are stored on disk, and can be searched and joined with SQL from
> a minimal web UI. Most security features are not built yet.
> See the [roadmap](#roadmap).

A *cairn* is a stack of stones that marks a trail through unfamiliar ground.
Cairnex does the same for your systems: it helps you find your way through
logs, traces, and metrics.

## Why Cairnex

Existing open source observability tools are good, but each asks for a trade-off:
some need several services to run, some need a separate database, and some
keep security features or advanced capabilities in a paid tier. Cairnex aims
for the opposite trade-off:

| Promise | What it means |
|---|---|
| **Five minutes to first data** | From install to your first log or trace on screen, using only this README. |
| **Laptop or $5 server** | One static binary, no external database. Target: runs on 1 vCPU and 1 GB RAM, idle under 100 MB. |
| **No paywalled security** | Authentication, RBAC, TLS, and audit log are in the free build. CI fails if a feature is gated. |
| **Permissive license** | Apache-2.0, with every dependency license checked in CI. |
| **Open standards** | Ingest with OpenTelemetry (OTLP). No proprietary agent or SDK. |
| **No phone home** | No network calls unless you configure them. |

The numbers above are targets, defined in [`specs/000-constitution.md`](specs/000-constitution.md)
and measured in `bench/`. If a build misses them, the build is rejected.

## Quickstart

The full walkthrough is [`docs/five-minutes.md`](docs/five-minutes.md). The short version:

```bash
# 1. Install (Linux/macOS). Windows: see the walkthrough. Or build from source:
#    cargo build --release && ./target/release/cairnex dev --demo
curl -fsSL https://raw.githubusercontent.com/aturcino/cairnex/main/install.sh | sh

# 2. Start it with demo data (localhost only, data in ./cairnex-data)
cairnex dev --demo

# 3. Open the UI and press Search
open http://127.0.0.1:4318
```

`cairnex dev` prints the UI address, the OTLP endpoints, and a `curl` command
that sends your first log. A sample program using the standard OpenTelemetry
SDK is in [`examples/python-app`](examples/python-app). Docker:

```bash
docker run --rm -p 127.0.0.1:4318:4318 -p 127.0.0.1:4317:4317   -e CAIRNEX_DEV=1 -v cairnex-data:/data ghcr.io/aturcino/cairnex
```

Point an SDK at it with `OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318`
(HTTP) or `http://127.0.0.1:4317` (gRPC). The UI, the query API, and OTLP/HTTP
share port `4318`.

By default Cairnex listens on localhost only. Binding to a public address
requires an API key (`--api-key`, `CAIRNEX_API_KEY`, or `cairnex keys create`);
without one it refuses to start. Keys, roles, TLS, and an audit log are built
in: see [docs/security.md](docs/security.md). Run `cairnex --help` for all options (retention, memory limits, ...).

Query from the command line:

```bash
curl -s http://127.0.0.1:4318/api/query -H 'content-type: application/json'   -d '{"sql":"SELECT severity, count(*) AS n FROM logs GROUP BY severity"}'
```

Three tables are available, all read-only:

| Table | Columns |
|---|---|
| `logs` | `timestamp`, `severity`, `body`, `trace_id`, `span_id`, `resource_attrs`, `attrs` |
| `spans` | `timestamp` (start), `end_timestamp`, `trace_id`, `span_id`, `parent_span_id`, `name`, `kind`, `status_code`, `status_message`, `resource_attrs`, `attrs`, `events`, `links` |
| `metrics` | `timestamp`, `name`, `unit`, `metric_type`, `value`, `data`, `temporality`, `is_monotonic`, `resource_attrs`, `attrs` |

Attribute, event, link, and histogram columns are JSON text. The request also
accepts `from`/`to` (unix nanoseconds), `contains` (simple text filter on log
`body`), `limit`, and `offset`.

Send traces to `/v1/traces` and metrics to `/v1/metrics` (or the gRPC
equivalents). Join a log to its trace in SQL:

```sql
SELECT l.body, s.name FROM logs l JOIN spans s ON l.trace_id = s.trace_id
```

`GET /api/trace/<trace_id>` returns every span of a trace plus its logs, and
the UI links log rows to that view.

## How it works

```
 your apps / OTel Collector
          |  OTLP (gRPC + HTTP)
          v
   +-------------+     +---------------------------+
   |   Ingest    | --> | Storage (Parquet segments)|
   | (backpress.)|     | + SQL via Apache DataFusion|
   +-------------+     +---------------------------+
                                   |
                                   v
                           Embedded web UI
```

- **Language:** Rust.
- **Storage and query:** Apache Arrow, Parquet, and DataFusion, behind a
  `Storage` trait so the engine can be swapped if it misses the budgets
  ([SPEC-002](specs/002-storage-query.md)).
- **Query:** SQL over your data, with read-only enforcement.
- **Single binary:** the UI is embedded, and there is no database to run.

## Roadmap

| Iteration | Goal |
|---|---|
| 0 | Constitution, repo, CI, agent rules (**done**) |
| 1 | Walking skeleton: OTLP logs in, stored, queryable, minimal UI (**done**, see budget notes in `bench/`) |
| 2 | Traces and metrics, correlated with logs (**done**) |
| 3 | The five-minute experience: installer, `cairnex dev` mode, sample app (**done**; release pipeline untested until the first tag) |
| 4 | Security included: auth, RBAC, TLS, audit log |
| 5 | $5-server hardening: retention, compaction, optional S3 storage |
| 6 | Public launch: benchmarks, docs, migration guides |

## How the project is built

Cairnex is **spec-driven**. Every behavior starts as a numbered statement in
[`specs/`](specs/), tests are written from the spec before the code, and
automated checks verify the promises above on every change. Contributors can
use AI agents or work by hand, and both follow the same rules in
[`AGENTS.md`](AGENTS.md).

```
specs/            numbered specs (the source of truth)
docs/             the five-minute walkthrough
examples/         sample apps that send data to Cairnex
install.sh, install.ps1, Dockerfile   install paths
tests/acceptance/ one acceptance check per spec statement
bench/            measure RAM, startup time, binary size, throughput
src/              the Rust code
scripts/          CI helper scripts
AGENTS.md         rules for every contributor, human or agent
```

## Development

You need the stable Rust toolchain (pinned in `rust-toolchain.toml`).

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all
bash scripts/check_no_gating.sh      # no gated features
cargo install cargo-deny && cargo deny check   # license check
```

CI runs the same checks on every push and pull request.

## Contributing

Early contributions that help most:

- Review the specs in [`specs/`](specs/) and open issues for unclear or
  missing behavior.
- Try the tools Cairnex wants to replace and note where setup hurts.
- Suggest benchmarks that reflect real small-server workloads.

Before writing code, read [`AGENTS.md`](AGENTS.md). In short: no code without a
spec, tests first, and budgets are hard limits. Contributions are accepted
under the Apache-2.0 license.

## License

Apache License 2.0. See [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).

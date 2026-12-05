# SPEC-003: Traces, Metrics, and Correlation

Status: APPROVED (human, Iteration 2); open questions use the suggested answers
Depends on: SPEC-000, SPEC-001, SPEC-002

## Goal

Accept OpenTelemetry traces and metrics in addition to logs, store them with
the same engine, and let users jump between a log and its trace. Keep every
SPEC-000 budget.

## In scope

- OTLP/HTTP (protobuf and JSON) and OTLP/gRPC for traces and metrics.
- Storage and SQL query for spans and metric data points (tables `spans`,
  `metrics`), alongside `logs`.
- Correlation: a log with a `trace_id` can be joined to its spans.
- UI: a signal switcher (logs / traces / metrics) and a "view trace" link from
  a log row showing the spans of that trace as a simple waterfall list.

## Out of scope

- Prometheus remote-write or scrape, other metric protocols.
- Exemplars, histograms with exponential buckets beyond storing their raw fields.
- Sampling, service maps, alerting, dashboards.
- Profiles.

## Behavior

1. `POST /v1/traces` and `POST /v1/metrics` accept `application/x-protobuf`
   and `application/json` (gzip allowed), mirroring SPEC-001 §2. gRPC
   `TraceService/Export` and `MetricsService/Export` behave the same.
2. API key check, backpressure (429 / `RESOURCE_EXHAUSTED`), in-flight memory
   cap, and malformed-payload rejection from SPEC-001 §4, §6, §7, §8 apply
   unchanged to all three signals and share one in-flight memory budget.
3. Each span is stored with: trace_id, span_id, parent_span_id, name, kind,
   start time, end time, status code and message, resource attributes, span
   attributes. Span events and links are stored as JSON text columns.
4. Each metric data point is stored as one row with: timestamp, metric name,
   unit, type (gauge, sum, histogram, summary), value (numeric types) or the
   histogram/summary fields as JSON text, aggregation temporality and
   monotonic flag for sums, resource attributes, attributes.
5. Spans and metrics use the same durability, segment, retention, disk-cap and
   read-only rules as logs (SPEC-002 §1-§4, §8), per signal, in separate
   WAL and segment sets under the data directory.
6. `POST /api/query` accepts SQL over `logs`, `spans`, and `metrics`. The
   time range and memory limit apply to all of them. Joining across tables
   (for example `logs` to `spans` on `trace_id`) works.
7. `GET /api/trace/<trace_id>` returns all spans of a trace ordered by start
   time, plus the logs carrying that trace id, in under 200 ms for a trace
   with up to 1,000 spans (target).
8. The `contains` simple filter from SPEC-002 §7 applies to logs only.
9. One RSS budget: adding traces and metrics adds no more than 20 MB to idle
   RSS and keeps SPEC-000 C2 and C3 (binary under 50 MB).

## Acceptance tests

| # | Test |
|---|---|
| T1 | Send a valid OTLP/HTTP protobuf trace; expect 200 and the spans in `spans`. |
| T2 | Same as JSON; same result. |
| T3 | Same over gRPC; same result. |
| T4 | Send a gauge, a sum, and a histogram; expect matching rows in `metrics`. |
| T5 | Send garbage to each endpoint; expect 4xx and nothing stored. |
| T6 | Flood traces and metrics together past the memory cap; expect 429s and a healthy server. |
| T7 | Ingest a log and a span sharing a trace_id; a SQL join returns both, and `GET /api/trace/<id>` returns both. |
| T8 | Restart after a crash with spans and metrics buffered; data is recovered (at most the WAL window lost). |
| T9 | Retention removes expired spans and metrics, not logs that are still fresh (and the reverse). |
| T10 | `DROP TABLE spans` and similar mutations are rejected. |
| T11 | Bench: C2, C3, C4 still pass with all three signals enabled. |

## Budgets

- Binary stays under 50 MB; idle RSS under 100 MB; 1,000 mixed events/s keeps
  RSS under 512 MB (SPEC-000).
- Ingest of all three signals together sustains 1,000 events/s on 1 vCPU
  (target).

## Suggested implementation notes (not binding)

- Generalize the storage engine over a signal type (schema, WAL, segments)
  instead of copying it three times.
- `opentelemetry-proto` features `trace` and `metrics`, plus `with-serde`.
- Store metric histogram bounds and counts as JSON text for now; a typed
  representation can come in a later spec.

## Open questions

- Retention and disk cap: one shared setting for all signals, or per signal?
  (Suggest shared, with a per-signal override later.)
- Should metrics be pre-aggregated or downsampled on write? (Suggest no for
  now: store raw data points, revisit if disk use exceeds budget.)
- Do we expose the `/api/trace/<id>` convenience endpoint now, or leave
  correlation to SQL only? (Suggest both, as written above.)
- Is the span waterfall in the UI required for this iteration, or is a table
  of spans enough? (Suggest a table, with indentation by parent.)

### Iteration 2 outcome (for human confirmation)

Implemented with the suggested answers: one shared retention and disk cap for
all signals; no downsampling of metrics; `GET /api/trace/<id>` plus SQL joins;
a span table indented by parent in the UI (no waterfall).

Notes:
- The span `timestamp` column is the start time; `end_timestamp` is the end.
  Time ranges and retention use `timestamp`.
- Metric `value` is a float, so integers above 2^53 lose precision. Histogram
  rows put the sum in `value`; the full histogram is in the `data` JSON.
- Data layout changed: each signal has its own directory (`logs/`, `spans/`,
  `metrics/`). Iteration 1 data is moved into `logs/` automatically on start.

Measured on Windows 11 (release build, opt-level "s", fat LTO), T11 and §7:
- Binary 34.7 MB (C3 < 50 MB). Startup about 170 ms warm (C4 < 2 s).
- Idle RSS 5 MB; about 9 MB after 30 s at about 1,000 mixed events/s
  (logs, traces, metrics rotating), 15 MB after querying all three tables
  (C2 limits: 100 MB idle, 512 MB under load).
- `GET /api/trace/<id>` for a 1,000-span trace: 24 to 34 ms (target 200 ms).
  A 10,000-span trace (2.9 MB response) took about 0.3 s.
- Not measured: the 1 vCPU / 1 GB case, and Linux. The `bench/*.sh` RSS
  scripts use `ps -o rss=` and were only run by hand on Windows.

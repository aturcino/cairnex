# SPEC-001: OTLP Ingest (walking skeleton)

Status: APPROVED (human, Iteration 1)
Depends on: SPEC-000

## Goal

Accept OpenTelemetry logs over the network, validate them, and hand them to
storage. Logs only for this iteration. Traces and metrics come in a later spec.

## In scope

- OTLP/HTTP (protobuf and JSON) for logs.
- OTLP/gRPC for logs.
- Basic API key check (full auth is a later spec, but the hook exists now).

## Out of scope

- Traces, metrics, profiles.
- Prometheus remote-write, syslog, other protocols.
- Multi-tenancy.

## Behavior

1. The server listens on a configurable address. Default `127.0.0.1:4318`
   (HTTP) and `127.0.0.1:4317` (gRPC), matching OpenTelemetry defaults.
2. `POST /v1/logs` accepts `application/x-protobuf` and `application/json`
   OTLP payloads and returns the OTLP-specified success response.
3. The gRPC `LogsService/Export` method behaves the same as the HTTP endpoint.
4. Malformed payloads return the correct error status and are never stored.
5. Each log record is passed to storage with: timestamp, severity, body,
   resource attributes, log attributes, and trace/span IDs if present.
6. If storage is slow or full, ingest applies backpressure (HTTP 429 or
   gRPC `RESOURCE_EXHAUSTED`) instead of growing memory without bound.
7. Memory used by in-flight ingest is capped by a configurable limit
   (default 64 MB).
8. The default bind address is local only. Binding to a public address requires
   an API key to be set; otherwise startup fails with a clear message.

## Acceptance tests

| # | Test |
|---|---|
| T1 | Send a valid OTLP/HTTP protobuf log; expect 200 and the record in storage. |
| T2 | Same payload as JSON; same result. |
| T3 | Same payload over gRPC; same result. |
| T4 | Send garbage bytes; expect a 4xx and nothing stored. |
| T5 | Flood the server faster than storage can write; expect 429 responses and RSS below the C2 budget. |
| T6 | Start with `--listen 0.0.0.0:4318` and no API key; expect startup failure. |
| T7 | Official OpenTelemetry Collector and a sample app (Rust or Python) both ingest successfully. |

## Budgets

- Ingest alone adds no more than 20 MB to idle RSS.
- Sustains 1,000 log events/s on 1 vCPU (target, see SPEC-000 C2).

## Suggested implementation notes (not binding)

- `tokio` + `axum` for HTTP, `tonic` + `prost` for gRPC.
- Use the OTLP protobuf definitions from `opentelemetry-proto`.
- Bounded channel between ingest and storage to implement backpressure.

## Open questions

- Do we accept OTLP/HTTP compressed with gzip and zstd in v0.1? (Suggest gzip only.)
- Should the default ports match OpenTelemetry (4317/4318) even if that
  conflicts with a local Collector? (Suggest yes, configurable.)

### Iteration 1 outcome (for human confirmation)

Implemented with the suggested answers: gzip only for OTLP/HTTP; default ports
4317/4318, configurable. The query API and UI share the HTTP port (4318).
Request body cap is 8 MB; gRPC compression is not supported yet.

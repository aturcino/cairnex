# SPEC-002: Storage and Query

Status: APPROVED (human, Iteration 1); engine = option A
Depends on: SPEC-000, SPEC-001

## Goal

Store logs durably and cheaply inside the single binary, and let users search
them quickly with SQL, within the RAM and size budgets of SPEC-000.

## In scope

- Local on-disk storage for logs.
- Time-based retention.
- SQL query over stored logs, plus a simple full-text "contains" filter.
- A query HTTP API used by the UI.

## Out of scope

- Object storage (S3), clustering, replication (later spec).
- Traces and metrics storage (later spec).

## Behavior

1. Records from ingest are buffered in memory, then written to immutable
   time-partitioned segment files on disk. Format: columnar (Parquet).
2. A write-ahead log protects buffered records so a crash loses at most a
   configurable window (default 1 second).
3. Data directory is configurable; default `./data`.
4. Retention is configurable (default 7 days). Expired segments are deleted
   automatically without blocking ingest.
5. `POST /api/query` accepts a SQL query and a time range, and returns JSON rows.
   Results are limited (default 10,000 rows) and paged.
6. Queries cannot use more than a configurable memory limit (default 128 MB);
   over-limit queries are cancelled with a clear error.
7. The simple filter `body contains "text"` is available and fast on recent data.
8. Queries are read-only. Attempts to modify data return an error.
9. A query on the last 15 minutes of data at 1,000 events/s returns in under
   200 ms (target).

## Acceptance tests

| # | Test |
|---|---|
| T1 | Ingest 10,000 records, restart the process, query them all back. |
| T2 | Kill the process during a write; on restart at most 1 second of data is lost and storage is not corrupted. |
| T3 | Set retention to 1 minute; old segments disappear, new data stays queryable. |
| T4 | Run a SQL aggregation (count by severity); results are correct. |
| T5 | Run a query that exceeds the memory limit; it is cancelled and the server stays under the C2 budget. |
| T6 | Try `DROP TABLE` or `DELETE`; expect an error. |
| T7 | Bench: 1M stored records, 15-minute-window query under 200 ms on a 1 vCPU machine. |

## Budgets

- Idle RSS with 1 GB of stored data stays under the SPEC-000 C2 budget.
- Disk use is reported by the Bench agent as bytes per log record.

## Options to decide (human must choose)

| Option | Pros | Cons |
|---|---|---|
| A. `arrow-rs` + `parquet` + Apache DataFusion for SQL | Real SQL, Parquet files readable by other tools, active ecosystem | Adds binary size and RAM; must be measured against C2/C3 |
| B. Embedded DuckDB | Excellent SQL and speed | C++ dependency, larger binary, weakens "pure Rust single binary" |
| C. Custom storage plus a small SQL subset | Smallest and fastest, full control | Much more work, high risk of bugs |

Recommendation: start with **A** as the walking skeleton and let Bench measure
it against C2 and C3. If it misses budget, revisit in a spec change.

## Decision (approved by human)

Engine: **Option A** (`arrow-rs` + `parquet` + Apache DataFusion).

Rationale: pure Rust, single binary, real SQL, Parquet files readable by other
tools. Cairnex does not compete on engine technology (other projects use the
same stack). It competes on simplicity, permissive license, free security
features, and the five-minute experience.

Guard rails:
- Storage sits behind the `Storage` trait (`src/storage.rs`) so the engine can
  be swapped without touching ingest or the UI.
- Bench must measure idle RSS, RSS under query, binary size, and query time
  against SPEC-000 C2/C3 in Iteration 1.
- Fallback trigger: if option A misses C2 or C3 by more than 25% after
  reasonable tuning (feature flags trimmed, memory pool limited), the Architect
  proposes a spec change to option B or a hybrid hot store. No silent switch.

## Open questions

- Default retention (7 days suggested) and default disk cap?
- Do we expose raw SQL to all users, or only a safe subset when auth is added?
- Which compression codec for Parquet segments (zstd suggested)?

### Iteration 1 outcome (for human confirmation)

Implemented with the suggested answers: 7-day retention, zstd Parquet
segments, raw SQL for every caller (it is read-only and, when an API key is
set, key-protected). The Architect-chosen disk cap default is 10 GB; ingest
returns backpressure once it is reached. Attributes are stored as JSON text
columns (`resource_attrs`, `attrs`); typed map columns are a later spec.
Segments are rolled at 50,000 records or 60 s and are not compacted yet
(Iteration 5). SPEC-002 T7 (1M-record query benchmark) is not yet measured.

Measured on Windows 11 (release build, opt-level "s", fat LTO):
binary 34 MB (C3 < 50), idle RSS 5 MB and about 14 MB after 30 s at
1,000 events/s (C2), startup about 80 ms (C4).

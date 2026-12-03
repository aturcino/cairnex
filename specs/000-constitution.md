# SPEC-000: Constitution


Goal: Define the promises Cairnex must always keep, as measurable budgets.
No other spec may violate this one.

## Pitch

> The observability tool that works in five minutes, on a laptop or a $5
> server, with no paywalled security features and a permissive license.

## Promises and budgets

Numbers marked (target) are starting points. Bench should measure a first
prototype, then humans may revise them in a spec change.

| # | Promise | Measurable rule |
|---|---|---|
| C1 | Works in 5 minutes | On a clean machine, from "start install" to "first log or trace visible in the UI" in under 5 minutes, using only the README. |
| C2 | Runs on a $5 server | Runs on 1 vCPU and 1 GB RAM. Idle RSS under 100 MB (target). Under sustained load of 1,000 log events/s, RSS stays under 512 MB (target). |
| C3 | Light to ship | Single static binary, no external database or runtime. Binary size under 50 MB (target). |
| C4 | Fast to start | Process start to "ready to accept data" in under 2 seconds (target). |
| C5 | No paywalled security | Authentication, RBAC, TLS, and audit log are in the default build. CI fails if any feature is gated by a license key, edition flag, or build tag. |
| C6 | Permissive license | Project is Apache-2.0. `cargo deny` fails the build on any dependency whose license is incompatible. |
| C7 | Open standards first | Ingest uses OpenTelemetry (OTLP). No proprietary agent or SDK is required. |
| C8 | No phone home | The binary makes no network calls unless the user configures them. |

## Decisions already made

- Language: Rust.
- License: Apache-2.0.
- Distribution: single binary plus Docker image.

## Decisions still open (human must choose; see other specs)

- Storage engine (SPEC-002).
- Query language exposure: SQL only, or SQL plus a simple filter syntax.
- UI approach: embedded static web app (framework TBD).

## Verification

- `bench/` contains scripts for C1 (timed walkthrough), C2, C3, C4.
- CI runs C5, C6, and C8 checks on every PR.
- Any PR that breaks a budget is blocked until the budget is met or a human
  approves a spec change.

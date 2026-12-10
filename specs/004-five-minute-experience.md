# SPEC-004: The Five-Minute Experience

Status: APPROVED (human, Iteration 3); open questions use the suggested answers
Depends on: SPEC-000 (C1, C3, C8), SPEC-001, SPEC-002, SPEC-003

## Goal

A new user goes from "start install" to "first log, trace, or metric visible
in the UI" in under five minutes (SPEC-000 C1), using only the README, on
Linux, macOS, or Windows, or with Docker.

## In scope

- `cairnex dev`: a zero-config mode for trying Cairnex on a laptop.
- An installer script and prebuilt release binaries.
- A Docker image.
- A sample app that emits logs, traces, and metrics with the standard
  OpenTelemetry SDK, so the user sees data from a real program.
- A scripted five-minute walkthrough (the DX check) and its CI guard.
- The C8 "no phone home" check that SPEC-000 promises CI will run.

## Out of scope

- Auth, RBAC, TLS, audit log (Iteration 4).
- Package managers (Homebrew, apt, winget, Scoop). Later.
- Kubernetes manifests, Helm charts.
- Auto-update inside the binary (it would violate C8).

## Behavior

### `cairnex dev`

1. `cairnex dev` starts the server with safe local defaults: HTTP on
   `127.0.0.1:4318`, gRPC on `127.0.0.1:4317`, data in `./cairnex-data`, no API
   key. It binds to loopback only; `cairnex dev` with a non-loopback address
   is an error (SPEC-001 §8 still holds).
2. On start it prints, in this order: the UI URL, the OTLP endpoints, and one
   copy-paste `curl` command that sends a sample log. Output is at most 15
   lines.
3. `--demo` seeds the store with a small, clearly labeled set of sample logs,
   traces (with correlated logs), and metrics (about 200 records, generated
   in-process, with no network access) so the UI shows data immediately.
   Demo records carry the resource attribute `cairnex.demo=true` so they can
   be filtered out.
4. If a default port is taken, startup fails with a message that names the
   port and the flag to change it. It never silently picks another port.
5. `cairnex dev` accepts every flag the normal mode accepts. Plain `cairnex`
   (no subcommand) behaves as in SPEC-001 and SPEC-002.
6. Ready-to-accept-data time stays under 2 seconds (SPEC-000 C4), demo seeding
   included.

### Install

7. Each tagged release publishes binaries for: Linux x86_64 and aarch64
   (static), macOS x86_64 and aarch64, Windows x86_64, plus a `SHA256SUMS`
   file, built by CI from the tag.
8. `install.sh` (Linux and macOS) detects OS and architecture, downloads the
   matching binary from the GitHub release, verifies it against `SHA256SUMS`,
   and installs to `~/.local/bin` (or a directory given by `--dir`). It
   refuses to proceed on a checksum mismatch. It does not need root and does
   not modify shell profiles. `install.ps1` does the same on Windows.
9. The installer and the release workflow are the only places that talk to the
   network on the user's behalf; the `cairnex` binary itself makes no outbound
   connections (SPEC-000 C8).
10. A Docker image (`ghcr.io/<owner>/cairnex`) built from the release binary
    on a minimal base, running as a non-root user, with `/data` as a volume,
    exposing 4317 and 4318. The image needs `--listen 0.0.0.0:4318` to be
    reachable, so its entrypoint requires an API key unless `CAIRNEX_DEV=1`
    is set (SPEC-001 §8 still holds).
11. Binary size stays under 50 MB (SPEC-000 C3) for every release target.

### Sample app and walkthrough

12. `examples/python-app/` is a small program (under 100 lines) using the
    OpenTelemetry Python SDK that sends logs, traces, and metrics to
    `http://127.0.0.1:4318` with a single command (`python app.py`). It needs
    only `pip install -r requirements.txt`.
13. `docs/five-minutes.md` is the walkthrough: install, `cairnex dev --demo`
    or the sample app, open the UI, run one SQL query, follow a log to its
    trace. Every command in it is checked by CI (see T7).
14. The README quickstart is the shortest version of that walkthrough and
    must match it.

### No phone home (C8)

15. `deny.toml` bans HTTP client crates (for example `reqwest`, `hyper-tls`,
    `hyper-rustls`, `native-tls`, `openssl`) from the normal dependency tree of
    the `cairnex` binary. Server-side TLS (`rustls`, `tokio-rustls`) is allowed
    by SPEC-005. Test dependencies are exempt.
16. A CI job runs the release binary in `dev --demo` mode with outbound
    networking blocked and verifies it reaches ready and serves the UI.

## Acceptance tests

| # | Test |
|---|---|
| T1 | `cairnex dev` becomes ready, prints the UI URL, OTLP endpoints, and a curl line (at most 15 lines), and the printed curl command stores a log. |
| T2 | `cairnex dev --demo` makes logs, spans, and metrics queryable, a demo log joins to a demo span, and all demo rows carry `cairnex.demo=true`. |
| T3 | `cairnex dev` with a taken port fails with a message naming the port and flag. `cairnex dev --listen 0.0.0.0:4318` fails (no key). |
| T4 | `install.sh` against a local fake release server installs the right binary for the platform, and fails on a wrong checksum without installing anything. |
| T5 | The Docker image starts, refuses to start on `0.0.0.0` without a key or `CAIRNEX_DEV=1`, and ingests and serves a query when run with one of them. |
| T6 | The sample app runs against a fresh `cairnex dev` and produces logs, spans, and metrics, with at least one log and span sharing a trace id. |
| T7 | A script extracts the shell commands from `docs/five-minutes.md` and runs them on a clean CI runner within 5 minutes of wall-clock time. |
| T8 | The "no phone home" job (§16) passes, and `cargo deny check bans` fails if `reqwest` is added to the binary's dependencies. |
| T9 | Bench: every release target binary is under 50 MB; `cairnex dev --demo` is ready in under 2 s. |
| T10 | DX walkthrough by a person who has not seen the project: total time under 5 minutes, friction notes recorded in `bench/five_minutes.md`. |

## Budgets

- Time to first data under 5 minutes (C1), measured in T7 and T10.
- Binary under 50 MB for every target (C3). Ready in under 2 s (C4).
- Docker image under 80 MB (target).
- No new runtime dependencies for `dev`: it reuses the existing server and
  generates demo data itself.

## Suggested implementation notes (not binding)

- A tiny argument parser change: first positional argument `dev` sets defaults.
- Demo data generation is deterministic (fixed seed) so tests can assert on it.
- Static Linux builds via the `*-unknown-linux-musl` targets; the build needs a
  C compiler for zstd, so the release job uses `cargo-zigbuild` or a musl
  toolchain. Verify binary size and speed on musl (allocator differences).
- The release workflow runs on tags only and uploads artifacts with
  `SHA256SUMS`; no secrets beyond the default `GITHUB_TOKEN`.

## Open questions

- Release targets: is the list in §7 right, or should aarch64 Windows and
  Linux musl on armv7 (Raspberry Pi) be included? (Suggest the list above.)
- Docker base image: `scratch` (smallest, no shell) or distroless? (Suggest
  distroless static, non-root.)
- Should `cairnex dev` open the browser? (Suggest no; print the URL. Add
  `--open` later.)
- Should `cairnex dev` data persist in `./cairnex-data` or live in a temp
  directory deleted on exit? (Suggest persist, so a restart keeps your data.)
- Sample app language: Python only, or also Node and Go? (Suggest Python now.)
- Release signing: checksums only now, or also Sigstore/cosign signatures?
  (Suggest checksums now, signatures in the launch iteration.)
- CI is currently red because the repository is SHA-256 (checkout fails).
  Must this be fixed before the release workflow is built? (Suggest yes.)

### Iteration 3 outcome (for human confirmation)

Built: `cairnex dev [--demo]`, `install.sh`, `install.ps1`, `Dockerfile`,
`examples/python-app`, `docs/five-minutes.md`, the C8 bans in `deny.toml`, the
no-network check, a release workflow, and extra CI jobs.

Decisions the spec left open or that I had to interpret:
- Section 10 says the image requires a key "unless `CAIRNEX_DEV=1`", but
  SPEC-001 section 8 forbids a keyless public bind. Resolution: with
  `CAIRNEX_DEV=1` and no key, the binary generates a random key and prints it
  once. The server is never keyless on a public address.
- `--demo` seeding is skipped if `.demo-seeded` exists in the data directory,
  so restarting does not duplicate demo data.
- The Docker image is linux/amd64 only for now.
- The Python sample app emits logs through the SDK's Logs API directly,
  because the newest `opentelemetry-sdk` (1.46) no longer ships the logging
  handler.

Verified on Windows 11 only: unit and acceptance tests (T1, T2, T3, T5 key
generation), `install.sh` and `install.ps1` against a fake release (T4), the
sample app against `cairnex dev` with a real OpenTelemetry SDK (T6), and the
walkthrough commands (T7, 3 s).

NOT verified here (no Linux, no Docker, no CI, no tagged release): the
no-network job (T8 runtime half), the `cargo deny` bans (the dependency tree
was checked by hand: no HTTP or TLS client crates), the release workflow,
musl/zig static builds and their size (T9 for non-Windows targets), the Docker
image (T5 image half), and the human walkthrough (T10).

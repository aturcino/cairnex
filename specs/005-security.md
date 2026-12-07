# SPEC-005: Security Included

Status: PROPOSED (needs human approval)
Depends on: SPEC-000 (C2, C3, C4, C5, C8), SPEC-001, SPEC-002, SPEC-003, SPEC-004

## Goal

Authentication, role-based access control, TLS, and an audit log are in the
default build, work with the single binary and no external service, and stay
inside every SPEC-000 budget (SPEC-000 C5). `cairnex dev` stays zero-config.

## In scope

- Named API keys with roles, replacing the single `--api-key` of SPEC-001 §8.
- RBAC with three fixed roles, enforced on ingest, query, UI, and admin calls.
- TLS for the HTTP and gRPC listeners, from user-provided certificate files.
- An append-only audit log of security-relevant events.
- Key management through the CLI (create, list, revoke).

## Out of scope

- SSO, OIDC, LDAP, SAML, user accounts with passwords, sessions.
- Custom roles or per-table / per-tenant permissions (fixed roles only).
- Automatic certificate issuance (ACME / Let's Encrypt). It would make the
  binary call out to the network (SPEC-000 C8). Later, opt-in, own spec.
- Mutual TLS (client certificates). Later.
- Shipping the audit log to external systems.
- Encryption at rest.

## Behavior

### Keys and roles

1. A key is a random secret with a name, a role, a creation time, and an
   optional expiry. Only a SHA-256 hash of the secret is stored; the secret is
   shown once at creation and cannot be recovered.
2. Roles are fixed:
   - `ingest`: may send OTLP data. Nothing else.
   - `read`: may run queries and use the UI / read APIs. Cannot ingest.
   - `admin`: everything `read` can do, plus key management and reading the
     audit log. May also ingest.
3. Keys are stored in `<data-dir>/keys.json`, written atomically, with
   owner-only file permissions where the OS supports them. The file holds no
   secrets, only hashes.
4. Keys are presented as today (`Authorization: Bearer <key>`, `x-api-key`,
   gRPC `authorization` metadata). Comparison is constant-time.
5. A missing, unknown, expired, or revoked key gets HTTP 401 (gRPC
   `UNAUTHENTICATED`). A valid key with the wrong role gets HTTP 403 (gRPC
   `PERMISSION_DENIED`). Neither response reveals which keys exist.
6. Repeated failures from one peer address are rate limited (HTTP 429, gRPC
   `RESOURCE_EXHAUSTED`) with a small in-memory table that has a fixed size
   cap, so it cannot grow without bound.

### Backward compatibility and defaults

7. `--api-key` / `CAIRNEX_API_KEY` keep working: the value is treated as an
   in-memory `admin` key named `bootstrap`. It is never written to disk.
8. SPEC-001 §8 still holds and is extended: a non-loopback bind requires at
   least one key (bootstrap or stored) and also refuses to serve the UI or
   query API without a `read` or `admin` key.
9. On loopback, with no keys configured, behavior is unchanged: no auth
   (this is `cairnex dev`). As soon as any key exists in `keys.json`, auth is
   required on loopback too, so creating a key can never leave a hole.

### Key management

10. `cairnex keys create --name <n> --role <ingest|read|admin> [--expires <d>]`
    prints the secret once. `cairnex keys list` shows name, role, created,
    expires, revoked (never secrets). `cairnex keys revoke <name>`.
    These commands operate on the data directory directly and need no running
    server and no network.
11. A running server picks up changes to `keys.json` within 5 seconds without
    a restart. A revoked key stops working within that window.
12. `GET /api/keys` (admin) lists keys; the same data as `keys list`.

### TLS

13. `--tls-cert <pem>` and `--tls-key <pem>` (or `CAIRNEX_TLS_CERT` /
    `CAIRNEX_TLS_KEY`) enable TLS on both the HTTP and the gRPC listener.
    Giving only one of the two is a startup error naming the missing flag.
14. Minimum protocol is TLS 1.2, preferring TLS 1.3, with only modern cipher
    suites. No plaintext fallback once TLS is on; there is no insecure flag.
15. A bad, unreadable, or mismatched cert/key fails startup with a clear
    message. The server never silently falls back to plaintext.
16. Certificates are re-read on `SIGHUP` (Unix) so renewal needs no restart.
    On Windows a restart is required (documented).
17. A non-loopback bind without TLS prints a warning that credentials travel in
    clear text. It is a warning, not an error (a reverse proxy may terminate
    TLS), and the warning names `--tls-cert`.
18. `cairnex tls self-signed --out <dir>` writes a self-signed certificate and
    key for local use and says plainly that it is not for production.

### Audit log

19. Security events are appended as JSON Lines to
    `<data-dir>/audit/audit-YYYY-MM-DD.jsonl`. Events: server start/stop, key
    created / revoked / expired-use attempted, authentication failure,
    authorization denial, query executed (with the SQL text and caller key
    name), audit log read, TLS config load or reload failure.
20. Each event has: UTC timestamp, event type, key name (or `-`), peer address,
    outcome, and a short detail. It never contains secrets, key material, or
    ingested payload contents.
21. Successful ingest is not logged per request (it would swamp the log).
    Instead one summary event per minute per key records request and record
    counts.
22. The log is append-only from the server's point of view: no API or CLI
    modifies or deletes past entries. Each line carries the SHA-256 of the
    previous line, so tampering with the middle of a file is detectable with
    `cairnex audit verify`.
23. Audit files are rotated daily and kept for a retention separate from data
    retention, default 90 days. They count toward the disk cap of SPEC-002
    with a fixed share of 5%, and the audit log is never evicted before the
    data it describes would be. If the audit log cannot be written, the
    server fails closed for security events: key management and queries
    return 503 until it can write. Ingest keeps working and the failure is
    counted and shown on `/healthz`.
24. `GET /api/audit?since=&limit=` (admin) returns recent events.

### Hard rules

25. No security feature is gated by a license key, edition flag, build tag, or
    cargo feature (SPEC-000 C5). CI checks that the default build contains all
    of §1-§24.
26. No telemetry. Nothing in this spec makes an outbound connection
    (SPEC-000 C8).

## Acceptance tests

| # | Test |
|---|---|
| T1 | `keys create/list/revoke` work offline; `keys.json` contains no secrets, only hashes; the secret is printed once. |
| T2 | Each role can do exactly what §2 says on every endpoint and gRPC service: allowed calls succeed, others return 403 / `PERMISSION_DENIED`. |
| T3 | Missing, wrong, expired, and revoked keys return 401 / `UNAUTHENTICATED` with identical bodies. |
| T4 | A revoked key stops working within 5 s without a restart. Creating the first key on loopback turns auth on. |
| T5 | `--api-key` still works as `admin`; non-loopback bind without any key still fails; with a key it starts. |
| T6 | Failure rate limit trips after N bad attempts and its table stays at or under its cap under a flood of distinct peers. |
| T7 | TLS: HTTP and gRPC are served over TLS with a test certificate; TLS 1.1 and plaintext connections are refused; only one flag given, or a mismatched pair, fails startup with a clear message. |
| T8 | `tls self-signed` output is accepted by `--tls-cert/--tls-key`. |
| T9 | Audit: each event in §19 is written with the §20 fields; a grep of the audit directory finds no key secret and no log body. |
| T10 | `audit verify` passes on an untouched file and fails when a middle line is edited or removed. |
| T11 | When the audit directory is unwritable, queries and key management return 503, ingest still succeeds, and `/healthz` reports it. |
| T12 | CI check for C5: no `cfg(feature)`, license-key, or edition gating around any code in §1-§24. |
| T13 | Bench: with auth + TLS + audit on, idle RSS, 1,000 events/s RSS, ready time, and binary size stay within SPEC-000 budgets; report the delta against the pre-spec numbers. |

## Budgets

- Binary stays under 50 MB (C3); report the size delta from TLS.
- Idle RSS under 100 MB and under 512 MB at 1,000 events/s (C2).
- Ready in under 2 s with TLS and the key file loaded (C4).
- Auth check adds negligible latency: one hash and a map lookup per request.

## Conflicts with existing specs (need a human decision)

- **SPEC-004 §15 and `deny.toml` ban `rustls`** to prove the binary cannot
  phone home. TLS for a *server* needs a TLS library, and the only realistic
  choice in Rust is `rustls`. The ban exists to keep client capability out
  (`reqwest`, `hyper-tls`, `hyper-rustls`, `native-tls`, `openssl`).
  Proposed change to SPEC-004 §15: remove `rustls` (and its server-side
  companions such as `tokio-rustls`) from the ban list, keep every HTTP client
  crate banned, and replace the proof for C8 with the runtime no-network job
  (SPEC-004 §16) plus a ban on any crate that provides an HTTP client. A human
  must approve this edit; I have not made it.
- **SPEC-004 §10** (Docker entrypoint, `CAIRNEX_DEV=1` generates a key) is
  compatible: the generated key becomes the `bootstrap` admin key (§7).

## Suggested implementation notes (not binding)

- `rustls` with the `ring` or `aws-lc-rs` provider; measure binary size for
  both, `ring` is likely smaller. Avoid OpenSSL (C3, C6, static builds).
- `tokio-rustls` for the HTTP listener, and tonic's TLS support or the same
  acceptor for gRPC, so one certificate store serves both.
- Role checks in one place (a single `authorize(role, action)` function) so
  tests can enumerate every action against every role.
- Hash chain: `line_hash = sha256(prev_hash || line_without_hash)`.
- SHA-256 only (no slow password hash): keys are 256-bit random secrets, not
  human passwords, so brute force is not a concern.

## Open questions

- Are three fixed roles enough for v0.1, or is a per-key table allow-list
  needed? (Suggest fixed roles now.)
- Should the first-run experience on a public bind print a generated admin key
  (like the Docker dev path) or refuse and require `keys create`? (Suggest
  refuse and require an explicit key; `CAIRNEX_DEV=1` keeps generating one.)
- Is the rustls change to SPEC-004 §15 acceptable? (Suggest yes, with the
  runtime no-network check as the proof.)
- `ring` or `aws-lc-rs` as the crypto provider? (Suggest whichever is smaller
  after measuring; `ring` expected.)
- Audit retention default of 90 days and a 5% disk share: right numbers?
- Should queries be logged with full SQL text? (Suggest yes; SQL can contain
  sensitive literals, so document it and allow `--audit-redact-sql` later.)
- Fail closed on audit write errors for queries and key management (§23):
  acceptable, or should it only warn? (Suggest fail closed.)
- Rate limit numbers for §6 (suggest 10 failures per minute per peer, table
  capped at 10,000 peers).

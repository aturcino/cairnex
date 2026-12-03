# AGENTS.md — Rules for every agent working on Cairnex

Cairnex is an open source observability tool, written in Rust, that works in
five minutes, on a laptop or a $5 server, with no paywalled security features
and a permissive license.

Read `specs/000-constitution.md` before doing anything. It always wins.

## Ground rules

1. **No code without a spec.** Every change maps to a numbered statement in
   `specs/`. If none exists, stop and ask the Architect.
2. **No spec change without human approval.** Agents may propose, never merge,
   spec edits.
3. **Tests first.** The Verifier writes failing acceptance tests from the spec
   before the Implementer writes code.
4. **Budgets are hard limits.** A change that breaks a constitution budget
   (RAM, startup time, binary size, license) is rejected automatically.
5. **Ask, don't guess.** If a spec is unclear, add it to the spec's
   "Open questions" and ask the human.
6. **Small PRs.** One spec, one concern. The PR description lists the spec
   statements it satisfies (e.g. `SPEC-001 §3, §4`).

## Rust conventions

- Stable toolchain, edition 2021 or later. Pin it in `rust-toolchain.toml`.
- `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, and
  `cargo deny check` must pass before any PR.
- No `unsafe` unless the spec allows it and the PR explains why.
- No new dependency without: (a) license compatible with Apache-2.0,
  (b) a one-line reason in the PR, (c) a measured binary-size and RAM impact.
- Prefer few, well-maintained crates. Avoid heavy frameworks where a small
  crate does the job.
- Library code returns errors; only `main` may exit the process.

## Agent roles

| Agent | Responsibility | May edit |
|---|---|---|
| Architect | Drafts and revises specs, checks them against the constitution | `specs/` (proposals only) |
| Verifier | Writes acceptance tests from specs, runs them | `tests/`, `bench/` |
| Implementer | Makes tests pass, one spec at a time | `src/` |
| Bench | Measures RAM, startup, throughput, binary size | `bench/` |
| DX | Follows the install guide as a new user, reports friction | `docs/` |
| Reviewer | Checks security, licenses, scope creep before merge | comments only |

## Iteration loop

1. Spec (human approves) -> 2. Failing tests -> 3. Build -> 4. Measure
(Bench + DX five-minute walkthrough) -> 5. Review and merge -> 6. Retro
(failures become spec changes, never silent code changes).

## Never

- Gate any feature behind a paid tier, license key, or "enterprise" flag.
- Add telemetry that phones home.
- Weaken auth, TLS, or audit logging to pass a benchmark.

# Five-minute walkthrough (SPEC-000 C1)

Follow only the README. Start a timer, stop it when a log line shows in the UI.

1. Download or build the binary (`cargo build --release`).
2. Run `./target/release/cairnex`.
3. Send a log:
   `curl -H 'content-type: application/json' -d '{"resourceLogs":[{"scopeLogs":[{"logRecords":[{"severityText":"INFO","body":{"stringValue":"hello"}}]}]}]}' http://127.0.0.1:4318/v1/logs`
4. Open http://127.0.0.1:4318 and press Search. The line must be visible.

Record: total time, every point of confusion, and every error message.

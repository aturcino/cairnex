//! Acceptance tests for SPEC-001 (ingest) and SPEC-002 (storage and query).
//! Each test starts the real `cairnex` binary and talks to it over the network.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;
use serde_json::{json, Value as Json};

mod dev;
mod security;
mod signals;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

struct Server {
    child: Child,
    http: String,
    grpc: String,
    dir: PathBuf,
    args: Vec<String>,
}

impl Server {
    fn new_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "cairnex-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ))
    }

    async fn start(args: &[&str]) -> Server {
        Server::start_in(Server::new_dir(), args).await
    }

    /// Start on an existing data directory (SPEC-005 tests create keys first).
    async fn start_in(dir: PathBuf, args: &[&str]) -> Server {
        let (hp, gp) = (free_port(), free_port());
        let mut all: Vec<String> = vec![
            "--listen".into(),
            format!("127.0.0.1:{hp}"),
            "--grpc-listen".into(),
            format!("127.0.0.1:{gp}"),
            "--data-dir".into(),
            dir.to_string_lossy().into_owned(),
        ];
        all.extend(args.iter().map(|s| s.to_string()));
        let mut s = Server {
            child: spawn(&all),
            http: format!("127.0.0.1:{hp}"),
            grpc: format!("127.0.0.1:{gp}"),
            dir,
            args: all,
        };
        s.wait_ready().await;
        s
    }

    async fn wait_ready(&mut self) {
        for _ in 0..100 {
            if let Ok(r) = reqwest::get(format!("http://{}/healthz", self.http)).await {
                if r.status().is_success() {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("server did not become ready");
    }

    /// Hard kill (no graceful shutdown), then start again on the same data.
    async fn crash_and_restart(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = spawn(&self.args);
        self.wait_ready().await;
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.http)
    }

    async fn post_protobuf(&self, req: &ExportLogsServiceRequest) -> reqwest::Response {
        reqwest::Client::new()
            .post(self.url("/v1/logs"))
            .header("content-type", "application/x-protobuf")
            .body(req.encode_to_vec())
            .send()
            .await
            .unwrap()
    }

    async fn query_raw(&self, body: Json) -> reqwest::Response {
        reqwest::Client::new()
            .post(self.url("/api/query"))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn rows(&self, sql: &str) -> Vec<Json> {
        let r = self.query_raw(json!({ "sql": sql })).await;
        let status = r.status();
        let v: Json = r.json().await.unwrap();
        assert!(status.is_success(), "query failed: {v}");
        v["rows"].as_array().unwrap().clone()
    }

    async fn count(&self) -> i64 {
        let rows = self.rows("SELECT count(*) AS n FROM logs").await;
        rows[0]["n"].as_i64().unwrap()
    }

    async fn wait_count(&self, want: i64) {
        for _ in 0..200 {
            if self.count().await == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("expected {want} records, have {}", self.count().await);
    }
}

fn spawn(args: &[String]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_cairnex"))
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn cairnex")
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn string_value(s: &str) -> Option<AnyValue> {
    Some(AnyValue {
        value: Some(Value::StringValue(s.into())),
    })
}

fn record(body: &str, severity: &str, ts: u64) -> LogRecord {
    LogRecord {
        time_unix_nano: ts,
        severity_text: severity.into(),
        body: string_value(body),
        attributes: vec![KeyValue {
            key: "k".into(),
            value: string_value("v"),
            ..Default::default()
        }],
        trace_id: vec![0xab; 16],
        span_id: vec![0xcd; 8],
        ..Default::default()
    }
}

fn request(records: Vec<LogRecord>) -> ExportLogsServiceRequest {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "service.name".into(),
                    value: string_value("checkout"),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records: records,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

// ---------------------------------------------------------------- SPEC-001

#[tokio::test]
async fn s1_t1_http_protobuf_is_stored() {
    let s = Server::start(&[]).await;
    let r = s
        .post_protobuf(&request(vec![record("hello proto", "INFO", now_nanos())]))
        .await;
    assert_eq!(r.status(), 200);
    s.wait_count(1).await;
    let rows = s
        .rows("SELECT body, severity, trace_id, span_id, resource_attrs, attrs FROM logs")
        .await;
    assert_eq!(rows[0]["body"], "hello proto");
    assert_eq!(rows[0]["severity"], "INFO");
    assert_eq!(rows[0]["trace_id"], "ab".repeat(16));
    assert_eq!(rows[0]["span_id"], "cd".repeat(8));
    assert!(rows[0]["resource_attrs"]
        .as_str()
        .unwrap()
        .contains("checkout"));
    assert!(rows[0]["attrs"].as_str().unwrap().contains("\"k\":\"v\""));
}

#[tokio::test]
async fn s1_t2_http_json_is_stored() {
    let s = Server::start(&[]).await;
    let payload = json!({"resourceLogs": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "svc"}}]},
        "scopeLogs": [{"logRecords": [{
            "timeUnixNano": now_nanos().to_string(),
            "severityText": "WARN",
            "body": {"stringValue": "hello json"},
            "traceId": "5b8efff798038103d269b633813fc60c"
        }]}]
    }]});
    let r = reqwest::Client::new()
        .post(s.url("/v1/logs"))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    s.wait_count(1).await;
    let rows = s.rows("SELECT body, severity, trace_id FROM logs").await;
    assert_eq!(rows[0]["body"], "hello json");
    assert_eq!(rows[0]["severity"], "WARN");
    assert_eq!(rows[0]["trace_id"], "5b8efff798038103d269b633813fc60c");
}

#[tokio::test]
async fn s1_t3_grpc_is_stored() {
    let s = Server::start(&[]).await;
    let mut client = LogsServiceClient::connect(format!("http://{}", s.grpc))
        .await
        .unwrap();
    client
        .export(request(vec![record("hello grpc", "ERROR", now_nanos())]))
        .await
        .unwrap();
    s.wait_count(1).await;
    let rows = s.rows("SELECT body, severity FROM logs").await;
    assert_eq!(rows[0]["body"], "hello grpc");
    assert_eq!(rows[0]["severity"], "ERROR");
}

#[tokio::test]
async fn s1_t4_garbage_is_rejected_and_not_stored() {
    let s = Server::start(&[]).await;
    for ct in ["application/x-protobuf", "application/json"] {
        let r = reqwest::Client::new()
            .post(s.url("/v1/logs"))
            .header("content-type", ct)
            .body(vec![0xff, 0x00, 0x13, 0x37, 0xde, 0xad])
            .send()
            .await
            .unwrap();
        assert!(r.status().is_client_error(), "{ct}: {}", r.status());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.count().await, 0);
}

#[tokio::test]
async fn s1_t5_flood_gets_backpressure() {
    // A tiny in-flight cap makes concurrent large requests overflow it.
    let s = Server::start(&["--max-inflight", "1MB"]).await;
    let big = "x".repeat(150_000);
    let req = request(vec![record(&big, "INFO", now_nanos())]);
    let mut tasks = Vec::new();
    for _ in 0..40 {
        let (url, body) = (s.url("/v1/logs"), req.encode_to_vec());
        tasks.push(tokio::spawn(async move {
            reqwest::Client::new()
                .post(url)
                .header("content-type", "application/x-protobuf")
                .body(body)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }));
    }
    let mut statuses = Vec::new();
    for t in tasks {
        statuses.push(t.await.unwrap());
    }
    assert!(statuses.contains(&429), "no 429 in {statuses:?}");
    assert!(statuses.iter().all(|c| *c == 200 || *c == 429));
    // The server is still healthy afterwards. (RSS is measured by bench/.)
    assert!(reqwest::get(s.url("/healthz"))
        .await
        .unwrap()
        .status()
        .is_success());
}

#[test]
fn s1_t6_public_bind_without_key_fails_to_start() {
    let out = Command::new(env!("CARGO_BIN_EXE_cairnex"))
        .args(["--listen", "0.0.0.0:4318"])
        .env_remove("CAIRNEX_API_KEY")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("API key"), "unclear message: {err}");
}

#[tokio::test]
async fn s1_api_key_is_enforced() {
    let s = Server::start(&["--api-key", "secret"]).await;
    let req = request(vec![record("auth", "INFO", now_nanos())]);
    let c = reqwest::Client::new();
    let post = |key: Option<&str>| {
        let mut b = c
            .post(s.url("/v1/logs"))
            .header("content-type", "application/x-protobuf")
            .body(req.encode_to_vec());
        if let Some(k) = key {
            b = b.header("authorization", format!("Bearer {k}"));
        }
        b.send()
    };
    assert_eq!(post(None).await.unwrap().status(), 401);
    assert_eq!(post(Some("wrong")).await.unwrap().status(), 401);
    assert_eq!(post(Some("secret")).await.unwrap().status(), 200);
    // The query API is protected too.
    assert_eq!(s.query_raw(json!({})).await.status(), 401);
}

// ---------------------------------------------------------------- SPEC-002

#[tokio::test]
async fn s2_t1_restart_keeps_ten_thousand_records() {
    // Small segments so the data is split between Parquet segments and the WAL.
    let mut s = Server::start(&["--segment-rows", "3000"]).await;
    for chunk in 0..10 {
        let recs = (0..1000)
            .map(|i| record(&format!("rec {}", chunk * 1000 + i), "INFO", now_nanos()))
            .collect();
        assert_eq!(s.post_protobuf(&request(recs)).await.status(), 200);
    }
    s.wait_count(10_000).await;
    s.crash_and_restart().await;
    assert_eq!(s.count().await, 10_000);
}

#[tokio::test]
async fn s2_t2_crash_loses_at_most_the_wal_window_and_does_not_corrupt() {
    let mut s = Server::start(&["--segment-rows", "100"]).await;
    for _ in 0..5 {
        let recs = (0..60)
            .map(|i| record(&format!("r{i}"), "INFO", now_nanos()))
            .collect();
        s.post_protobuf(&request(recs)).await;
    }
    s.wait_count(300).await;
    // Wait out the 1s window, then crash with data in segments and the WAL.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    s.crash_and_restart().await;
    assert_eq!(s.count().await, 300);
    // Storage is still writable after recovery.
    s.post_protobuf(&request(vec![record("after", "INFO", now_nanos())]))
        .await;
    s.wait_count(301).await;
}

#[tokio::test]
async fn s2_t3_retention_expires_old_segments_only() {
    let s = Server::start(&["--retention", "4s", "--segment-rows", "10"]).await;
    let old = now_nanos() - 3_600 * 1_000_000_000;
    let recs = (0..10).map(|_| record("old", "INFO", old)).collect();
    s.post_protobuf(&request(recs)).await;
    s.post_protobuf(&request(vec![record("new", "INFO", now_nanos())]))
        .await;
    // At a 4s retention, expiry runs every second.
    for _ in 0..100 {
        let rows = s.rows("SELECT body FROM logs").await;
        if rows.len() == 1 {
            assert_eq!(rows[0]["body"], "new");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("old records were not expired");
}

#[tokio::test]
async fn s2_t4_sql_aggregation_is_correct() {
    let s = Server::start(&[]).await;
    let mut recs = Vec::new();
    for _ in 0..3 {
        recs.push(record("a", "INFO", now_nanos()));
    }
    for _ in 0..2 {
        recs.push(record("b", "ERROR", now_nanos()));
    }
    s.post_protobuf(&request(recs)).await;
    s.wait_count(5).await;
    let rows = s
        .rows("SELECT severity, count(*) AS n FROM logs GROUP BY severity ORDER BY severity")
        .await;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0]["severity"].as_str(), rows[0]["n"].as_i64()),
        (Some("ERROR"), Some(2))
    );
    assert_eq!(
        (rows[1]["severity"].as_str(), rows[1]["n"].as_i64()),
        (Some("INFO"), Some(3))
    );
}

#[tokio::test]
async fn s2_t5_query_over_memory_limit_is_cancelled() {
    let s = Server::start(&["--query-memory", "1MB"]).await;
    let body = "y".repeat(2_000);
    let recs = (0..3_000)
        .map(|i| record(&format!("{i}{body}"), "INFO", now_nanos()))
        .collect();
    s.post_protobuf(&request(recs)).await;
    s.wait_count(3_000).await;
    let r = s
        .query_raw(json!({"sql": "SELECT * FROM logs ORDER BY body DESC"}))
        .await;
    assert_eq!(r.status(), 422, "{}", r.text().await.unwrap());
    // The server stays up and answers cheap queries.
    assert_eq!(s.count().await, 3_000);
}

#[tokio::test]
async fn s2_t6_queries_are_read_only() {
    let s = Server::start(&[]).await;
    s.post_protobuf(&request(vec![record("keep me", "INFO", now_nanos())]))
        .await;
    s.wait_count(1).await;
    for sql in [
        "DROP TABLE logs",
        "DELETE FROM logs",
        "UPDATE logs SET body = 'x'",
        "INSERT INTO logs SELECT * FROM logs",
        "CREATE TABLE t AS SELECT * FROM logs",
        "COPY logs TO 'out.csv'",
    ] {
        let r = s.query_raw(json!({ "sql": sql })).await;
        assert!(r.status().is_client_error(), "{sql} -> {}", r.status());
    }
    assert_eq!(s.count().await, 1);
}

#[tokio::test]
async fn s2_contains_filter_time_range_and_paging() {
    let s = Server::start(&[]).await;
    let t = now_nanos();
    let recs = vec![
        record("needle in a haystack", "INFO", t),
        record("plain", "INFO", t),
        record("another needle", "INFO", t),
        record("too old needle", "INFO", t - 7_200 * 1_000_000_000),
    ];
    s.post_protobuf(&request(recs)).await;
    s.wait_count(4).await;

    let r: Json = s
        .query_raw(json!({"contains": "needle", "from": (t - 3_600 * 1_000_000_000) as i64}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r["rows"].as_array().unwrap().len(), 2);

    let r: Json = s.query_raw(json!({"limit": 3})).await.json().await.unwrap();
    assert_eq!(r["rows"].as_array().unwrap().len(), 3);
    assert_eq!(r["next_offset"], 3);
    let r: Json = s
        .query_raw(json!({"limit": 3, "offset": 3}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(r["rows"].as_array().unwrap().len(), 1);
    assert!(r["next_offset"].is_null());
}

#[tokio::test]
async fn ui_is_served() {
    let s = Server::start(&[]).await;
    let body = reqwest::get(s.url("/"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("Cairnex"));
}

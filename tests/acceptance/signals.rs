//! Acceptance tests for SPEC-003 (traces, metrics, correlation).

use super::*;

use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_client::TraceServiceClient;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::metrics::v1::{
    metric::Data, number_data_point, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint,
    ResourceMetrics, ScopeMetrics, Sum,
};
use opentelemetry_proto::tonic::trace::v1::{
    status::StatusCode, ResourceSpans, ScopeSpans, Span, Status as SpanStatus,
};

const TRACE: [u8; 16] = [0x5b; 16];
const TRACE_HEX: &str = "5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b5b";

fn span(name: &str, id: u8, parent: Option<u8>, start: u64) -> Span {
    Span {
        trace_id: TRACE.to_vec(),
        span_id: vec![id; 8],
        parent_span_id: parent.map(|p| vec![p; 8]).unwrap_or_default(),
        name: name.into(),
        kind: 2,
        start_time_unix_nano: start,
        end_time_unix_nano: start + 5_000_000,
        attributes: vec![KeyValue {
            key: "http.method".into(),
            value: string_value("GET"),
            ..Default::default()
        }],
        status: Some(SpanStatus {
            code: StatusCode::Error as i32,
            message: "boom".into(),
        }),
        ..Default::default()
    }
}

fn trace_request(spans: Vec<Span>) -> ExportTraceServiceRequest {
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "service.name".into(),
                    value: string_value("checkout"),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            scope_spans: vec![ScopeSpans {
                spans,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

fn point(v: number_data_point::Value, ts: u64) -> NumberDataPoint {
    NumberDataPoint {
        time_unix_nano: ts,
        value: Some(v),
        attributes: vec![KeyValue {
            key: "host".into(),
            value: string_value("a"),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn metric(name: &str, data: Data) -> Metric {
    Metric {
        name: name.into(),
        unit: "1".into(),
        data: Some(data),
        ..Default::default()
    }
}

fn metrics_request(metrics: Vec<Metric>) -> ExportMetricsServiceRequest {
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            scope_metrics: vec![ScopeMetrics {
                metrics,
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}

fn three_metrics(ts: u64) -> ExportMetricsServiceRequest {
    metrics_request(vec![
        metric(
            "temp",
            Data::Gauge(Gauge {
                data_points: vec![point(number_data_point::Value::AsDouble(21.5), ts)],
            }),
        ),
        metric(
            "requests",
            Data::Sum(Sum {
                data_points: vec![point(number_data_point::Value::AsInt(42), ts)],
                aggregation_temporality: 2,
                is_monotonic: true,
            }),
        ),
        metric(
            "latency",
            Data::Histogram(Histogram {
                data_points: vec![HistogramDataPoint {
                    time_unix_nano: ts,
                    count: 3,
                    sum: Some(9.0),
                    bucket_counts: vec![1, 2, 0],
                    explicit_bounds: vec![5.0, 10.0],
                    ..Default::default()
                }],
                aggregation_temporality: 1,
            }),
        ),
    ])
}

impl Server {
    async fn post_to<M: Message>(&self, path: &str, msg: &M) -> reqwest::Response {
        reqwest::Client::new()
            .post(self.url(path))
            .header("content-type", "application/x-protobuf")
            .body(msg.encode_to_vec())
            .send()
            .await
            .unwrap()
    }

    async fn count_of(&self, table: &str) -> i64 {
        let rows = self
            .rows(&format!("SELECT count(*) AS n FROM {table}"))
            .await;
        rows[0]["n"].as_i64().unwrap()
    }

    async fn wait_count_of(&self, table: &str, want: i64) {
        for _ in 0..200 {
            if self.count_of(table).await == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "expected {want} rows in {table}, have {}",
            self.count_of(table).await
        );
    }
}

#[tokio::test]
async fn s3_t1_http_protobuf_trace_is_stored() {
    let s = Server::start(&[]).await;
    let t = now_nanos();
    let r = s
        .post_to(
            "/v1/traces",
            &trace_request(vec![
                span("GET /cart", 1, None, t),
                span("db", 2, Some(1), t + 1),
            ]),
        )
        .await;
    assert_eq!(r.status(), 200);
    s.wait_count_of("spans", 2).await;
    let rows = s
        .rows(
            "SELECT name, trace_id, span_id, parent_span_id, kind, status_code, status_message, \
             resource_attrs, attrs FROM spans ORDER BY timestamp",
        )
        .await;
    assert_eq!(rows[0]["name"], "GET /cart");
    assert_eq!(rows[0]["trace_id"], TRACE_HEX);
    assert_eq!(rows[0]["span_id"], "01".repeat(8));
    assert!(rows[0]["parent_span_id"].is_null());
    assert_eq!(rows[0]["kind"], "SERVER");
    assert_eq!(rows[0]["status_code"], "ERROR");
    assert_eq!(rows[0]["status_message"], "boom");
    assert!(rows[0]["resource_attrs"]
        .as_str()
        .unwrap()
        .contains("checkout"));
    assert!(rows[0]["attrs"].as_str().unwrap().contains("GET"));
    assert_eq!(rows[1]["parent_span_id"], "01".repeat(8));
}

#[tokio::test]
async fn s3_t2_http_json_trace_is_stored() {
    let s = Server::start(&[]).await;
    let payload = json!({"resourceSpans": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "svc"}}]},
        "scopeSpans": [{"spans": [{
            "traceId": TRACE_HEX,
            "spanId": "0102030405060708",
            "name": "json span",
            "kind": 3,
            "startTimeUnixNano": now_nanos().to_string(),
            "endTimeUnixNano": (now_nanos() + 1000).to_string()
        }]}]
    }]});
    let r = reqwest::Client::new()
        .post(s.url("/v1/traces"))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    s.wait_count_of("spans", 1).await;
    let rows = s
        .rows("SELECT name, kind, trace_id, span_id FROM spans")
        .await;
    assert_eq!(rows[0]["name"], "json span");
    assert_eq!(rows[0]["kind"], "CLIENT");
    assert_eq!(rows[0]["trace_id"], TRACE_HEX);
    assert_eq!(rows[0]["span_id"], "0102030405060708");
}

#[tokio::test]
async fn s3_t3_grpc_traces_and_metrics_are_stored() {
    let s = Server::start(&[]).await;
    let url = format!("http://{}", s.grpc);
    let t = now_nanos();
    TraceServiceClient::connect(url.clone())
        .await
        .unwrap()
        .export(trace_request(vec![span("grpc span", 1, None, t)]))
        .await
        .unwrap();
    MetricsServiceClient::connect(url)
        .await
        .unwrap()
        .export(three_metrics(t))
        .await
        .unwrap();
    s.wait_count_of("spans", 1).await;
    s.wait_count_of("metrics", 3).await;
}

#[tokio::test]
async fn s3_t4_gauge_sum_and_histogram_rows() {
    let s = Server::start(&[]).await;
    let r = s.post_to("/v1/metrics", &three_metrics(now_nanos())).await;
    assert_eq!(r.status(), 200);
    s.wait_count_of("metrics", 3).await;
    let rows = s
        .rows(
            "SELECT name, unit, metric_type, value, data, temporality, is_monotonic, attrs \
             FROM metrics ORDER BY name",
        )
        .await;
    // latency (histogram), requests (sum), temp (gauge)
    assert_eq!(rows[0]["name"], "latency");
    assert_eq!(rows[0]["metric_type"], "histogram");
    assert_eq!(rows[0]["temporality"], "delta");
    let data: Json = serde_json::from_str(rows[0]["data"].as_str().unwrap()).unwrap();
    assert_eq!(data["count"], 3);
    assert_eq!(data["bounds"], json!([5.0, 10.0]));
    assert_eq!(data["counts"], json!([1, 2, 0]));
    assert_eq!(rows[1]["name"], "requests");
    assert_eq!(rows[1]["metric_type"], "sum");
    assert_eq!(rows[1]["value"], 42.0);
    assert_eq!(rows[1]["temporality"], "cumulative");
    assert_eq!(rows[1]["is_monotonic"], true);
    assert_eq!(rows[2]["name"], "temp");
    assert_eq!(rows[2]["metric_type"], "gauge");
    assert_eq!(rows[2]["value"], 21.5);
    assert_eq!(rows[2]["unit"], "1");
    assert!(rows[2]["attrs"]
        .as_str()
        .unwrap()
        .contains("\"host\":\"a\""));
}

#[tokio::test]
async fn s3_t5_garbage_is_rejected_on_every_endpoint() {
    let s = Server::start(&[]).await;
    for path in ["/v1/traces", "/v1/metrics"] {
        for ct in ["application/x-protobuf", "application/json"] {
            let r = reqwest::Client::new()
                .post(s.url(path))
                .header("content-type", ct)
                .body(vec![0xff, 0x00, 0x13, 0x37, 0xde, 0xad])
                .send()
                .await
                .unwrap();
            assert!(r.status().is_client_error(), "{path} {ct}: {}", r.status());
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.count_of("spans").await, 0);
    assert_eq!(s.count_of("metrics").await, 0);
}

#[tokio::test]
async fn s3_t6_mixed_flood_gets_backpressure() {
    let s = Server::start(&["--max-inflight", "1MB"]).await;
    let big = "x".repeat(150_000);
    let mut sp = span(&big, 1, None, now_nanos());
    sp.name = big.clone();
    let traces = trace_request(vec![sp]).encode_to_vec();
    let logs = request(vec![record(&big, "INFO", now_nanos())]).encode_to_vec();
    let mut tasks = Vec::new();
    for i in 0..40 {
        let (path, body) = if i % 2 == 0 {
            (s.url("/v1/traces"), traces.clone())
        } else {
            (s.url("/v1/logs"), logs.clone())
        };
        tasks.push(tokio::spawn(async move {
            reqwest::Client::new()
                .post(path)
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
    assert!(reqwest::get(s.url("/healthz"))
        .await
        .unwrap()
        .status()
        .is_success());
}

#[tokio::test]
async fn s3_t7_logs_and_spans_correlate_by_trace_id() {
    let s = Server::start(&[]).await;
    let t = now_nanos();
    s.post_to("/v1/traces", &trace_request(vec![span("root", 1, None, t)]))
        .await;
    let mut log = record("error in checkout", "ERROR", t);
    log.trace_id = TRACE.to_vec();
    s.post_protobuf(&request(vec![log, record("unrelated", "INFO", t)]))
        .await;
    s.wait_count_of("spans", 1).await;
    s.wait_count_of("logs", 2).await;

    let rows = s
        .rows(
            "SELECT l.body AS body, s.name AS span FROM logs l \
             JOIN spans s ON l.trace_id = s.trace_id",
        )
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["body"], "error in checkout");
    assert_eq!(rows[0]["span"], "root");

    let r = reqwest::get(s.url(&format!("/api/trace/{TRACE_HEX}")))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Json = r.json().await.unwrap();
    assert_eq!(v["spans"].as_array().unwrap().len(), 1);
    assert_eq!(v["logs"].as_array().unwrap().len(), 1);
    assert_eq!(v["logs"][0]["body"], "error in checkout");

    // Not a trace id: rejected, never reaches SQL.
    let r = reqwest::get(s.url("/api/trace/x'%20OR%201=1"))
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn s3_t8_crash_recovers_spans_and_metrics() {
    let mut s = Server::start(&["--segment-rows", "50"]).await;
    let t = now_nanos();
    for i in 0..3u8 {
        let spans = (0..40)
            .map(|j| span("s", j + 1, None, t + i as u64))
            .collect();
        s.post_to("/v1/traces", &trace_request(spans)).await;
        s.post_to("/v1/metrics", &three_metrics(t)).await;
    }
    s.wait_count_of("spans", 120).await;
    s.wait_count_of("metrics", 9).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    s.crash_and_restart().await;
    assert_eq!(s.count_of("spans").await, 120);
    assert_eq!(s.count_of("metrics").await, 9);
}

#[tokio::test]
async fn s3_t9_retention_applies_per_signal_by_timestamp() {
    let s = Server::start(&["--retention", "4s", "--segment-rows", "10"]).await;
    let old = now_nanos() - 3_600 * 1_000_000_000;
    let now = now_nanos();
    let old_spans = (0..10).map(|i| span("old", i + 1, None, old)).collect();
    s.post_to("/v1/traces", &trace_request(old_spans)).await;
    s.post_to(
        "/v1/traces",
        &trace_request(vec![span("new", 99, None, now)]),
    )
    .await;
    let old_metrics: Vec<Metric> = (0..10)
        .map(|i| {
            metric(
                &format!("m{i}"),
                Data::Gauge(Gauge {
                    data_points: vec![point(number_data_point::Value::AsInt(1), old)],
                }),
            )
        })
        .collect();
    s.post_to("/v1/metrics", &metrics_request(old_metrics))
        .await;
    s.post_protobuf(&request(vec![record("fresh", "INFO", now)]))
        .await;
    for _ in 0..100 {
        if s.count_of("spans").await == 1 && s.count_of("metrics").await == 0 {
            assert_eq!(s.count_of("logs").await, 1);
            let rows = s.rows("SELECT name FROM spans").await;
            assert_eq!(rows[0]["name"], "new");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("old spans and metrics were not expired");
}

#[tokio::test]
async fn s3_t10_span_and_metric_tables_are_read_only() {
    let s = Server::start(&[]).await;
    s.post_to(
        "/v1/traces",
        &trace_request(vec![span("keep", 1, None, now_nanos())]),
    )
    .await;
    s.wait_count_of("spans", 1).await;
    for sql in [
        "DROP TABLE spans",
        "DELETE FROM spans",
        "UPDATE metrics SET name = 'x'",
        "INSERT INTO spans SELECT * FROM spans",
    ] {
        let r = s.query_raw(json!({ "sql": sql })).await;
        assert!(r.status().is_client_error(), "{sql} -> {}", r.status());
    }
    assert_eq!(s.count_of("spans").await, 1);
}

#[tokio::test]
async fn s3_api_key_protects_new_endpoints() {
    let s = Server::start(&["--api-key", "secret"]).await;
    let body = trace_request(vec![span("x", 1, None, now_nanos())]).encode_to_vec();
    let post = |key: Option<&str>| {
        let mut b = reqwest::Client::new()
            .post(s.url("/v1/traces"))
            .header("content-type", "application/x-protobuf")
            .body(body.clone());
        if let Some(k) = key {
            b = b.header("x-api-key", k);
        }
        b.send()
    };
    assert_eq!(post(None).await.unwrap().status(), 401);
    assert_eq!(post(Some("secret")).await.unwrap().status(), 200);
    let r = reqwest::get(s.url(&format!("/api/trace/{TRACE_HEX}")))
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

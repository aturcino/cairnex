//! OTLP to storage records (SPEC-001 §5, SPEC-003 §3, §4).

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{metric::Data, number_data_point};
use opentelemetry_proto::tonic::resource::v1::Resource;
use serde_json::{json, Value as Json};

use crate::storage::{LogRecord, MetricPoint, SpanRecord};

fn hex(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.iter().all(|b| *b == 0) {
        return None;
    }
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn value_to_string(v: &AnyValue) -> String {
    match &v.value {
        None => String::new(),
        Some(Value::StringValue(s)) => s.clone(),
        Some(Value::BoolValue(b)) => b.to_string(),
        Some(Value::IntValue(i)) => i.to_string(),
        Some(Value::DoubleValue(d)) => d.to_string(),
        Some(Value::BytesValue(b)) => hex(b).unwrap_or_default(),
        Some(Value::StringValueStrindex(_)) => String::new(),
        Some(Value::ArrayValue(a)) => {
            let items: Vec<Json> = a
                .values
                .iter()
                .map(|v| Json::String(value_to_string(v)))
                .collect();
            Json::Array(items).to_string()
        }
        Some(Value::KvlistValue(kv)) => {
            let map: serde_json::Map<String, Json> = kv
                .values
                .iter()
                .map(|kv| {
                    let s = kv.value.as_ref().map(value_to_string).unwrap_or_default();
                    (kv.key.clone(), Json::String(s))
                })
                .collect();
            Json::Object(map).to_string()
        }
    }
}

fn attrs(kvs: &[KeyValue]) -> Vec<(String, String)> {
    kvs.iter()
        .map(|kv| {
            (
                kv.key.clone(),
                kv.value.as_ref().map(value_to_string).unwrap_or_default(),
            )
        })
        .collect()
}

fn attrs_object(kvs: &[KeyValue]) -> Json {
    Json::Object(
        attrs(kvs)
            .into_iter()
            .map(|(k, v)| (k, Json::String(v)))
            .collect(),
    )
}

fn resource_attrs(r: &Option<Resource>) -> Vec<(String, String)> {
    r.as_ref().map(|r| attrs(&r.attributes)).unwrap_or_default()
}

fn now_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// First non-zero of the given OTLP timestamps, else now.
fn timestamp(candidates: &[u64]) -> i64 {
    candidates
        .iter()
        .copied()
        .find(|t| *t != 0)
        .map(|t| t.min(i64::MAX as u64) as i64)
        .unwrap_or_else(now_nanos)
}

fn nanos(t: u64) -> i64 {
    t.min(i64::MAX as u64) as i64
}

fn severity(text: &str, number: i32) -> String {
    if !text.is_empty() {
        return text.to_string();
    }
    match number {
        1..=4 => "TRACE",
        5..=8 => "DEBUG",
        9..=12 => "INFO",
        13..=16 => "WARN",
        17..=20 => "ERROR",
        21..=24 => "FATAL",
        _ => "UNSPECIFIED",
    }
    .to_string()
}

pub fn logs(req: ExportLogsServiceRequest) -> Vec<LogRecord> {
    let mut out = Vec::new();
    for rl in req.resource_logs {
        let resource_attrs = resource_attrs(&rl.resource);
        for sl in rl.scope_logs {
            for lr in sl.log_records {
                out.push(LogRecord {
                    timestamp_unix_nanos: timestamp(&[
                        lr.time_unix_nano,
                        lr.observed_time_unix_nano,
                    ]),
                    severity: severity(&lr.severity_text, lr.severity_number),
                    body: lr.body.as_ref().map(value_to_string).unwrap_or_default(),
                    resource_attrs: resource_attrs.clone(),
                    attrs: attrs(&lr.attributes),
                    trace_id: hex(&lr.trace_id),
                    span_id: hex(&lr.span_id),
                });
            }
        }
    }
    out
}

fn span_kind(kind: i32) -> &'static str {
    match kind {
        1 => "INTERNAL",
        2 => "SERVER",
        3 => "CLIENT",
        4 => "PRODUCER",
        5 => "CONSUMER",
        _ => "UNSPECIFIED",
    }
}

fn status_code(code: i32) -> &'static str {
    match code {
        1 => "OK",
        2 => "ERROR",
        _ => "UNSET",
    }
}

pub fn spans(req: ExportTraceServiceRequest) -> Vec<SpanRecord> {
    let mut out = Vec::new();
    for rs in req.resource_spans {
        let resource_attrs = resource_attrs(&rs.resource);
        for ss in rs.scope_spans {
            for sp in ss.spans {
                let events: Vec<Json> = sp
                    .events
                    .iter()
                    .map(|e| {
                        json!({
                            "time_unix_nano": nanos(e.time_unix_nano),
                            "name": e.name,
                            "attrs": attrs_object(&e.attributes),
                        })
                    })
                    .collect();
                let links: Vec<Json> = sp
                    .links
                    .iter()
                    .map(|l| {
                        json!({
                            "trace_id": hex(&l.trace_id),
                            "span_id": hex(&l.span_id),
                            "attrs": attrs_object(&l.attributes),
                        })
                    })
                    .collect();
                let (code, message) = sp
                    .status
                    .as_ref()
                    .map(|s| (status_code(s.code), s.message.clone()))
                    .unwrap_or(("UNSET", String::new()));
                out.push(SpanRecord {
                    timestamp_unix_nanos: timestamp(&[sp.start_time_unix_nano]),
                    end_unix_nanos: timestamp(&[sp.end_time_unix_nano, sp.start_time_unix_nano]),
                    trace_id: hex(&sp.trace_id).unwrap_or_default(),
                    span_id: hex(&sp.span_id).unwrap_or_default(),
                    parent_span_id: hex(&sp.parent_span_id),
                    name: sp.name,
                    kind: span_kind(sp.kind).to_string(),
                    status_code: code.to_string(),
                    status_message: message,
                    resource_attrs: resource_attrs.clone(),
                    attrs: attrs(&sp.attributes),
                    events: Json::Array(events).to_string(),
                    links: Json::Array(links).to_string(),
                });
            }
        }
    }
    out
}

fn temporality(t: i32) -> &'static str {
    match t {
        1 => "delta",
        2 => "cumulative",
        _ => "unspecified",
    }
}

fn number(v: &Option<number_data_point::Value>) -> Option<f64> {
    match v {
        Some(number_data_point::Value::AsDouble(d)) => Some(*d),
        // Integers above 2^53 lose precision in the f64 `value` column.
        Some(number_data_point::Value::AsInt(i)) => Some(*i as f64),
        None => None,
    }
}

pub fn metrics(req: ExportMetricsServiceRequest) -> Vec<MetricPoint> {
    let mut out = Vec::new();
    for rm in req.resource_metrics {
        let resource_attrs = resource_attrs(&rm.resource);
        for sm in rm.scope_metrics {
            for m in sm.metrics {
                // One row per data point; `base` carries what every row shares.
                let base = |ts: &[u64], kind: &str, kvs: &[KeyValue]| MetricPoint {
                    timestamp_unix_nanos: timestamp(ts),
                    name: m.name.clone(),
                    unit: m.unit.clone(),
                    metric_type: kind.to_string(),
                    value: None,
                    data: None,
                    temporality: None,
                    is_monotonic: None,
                    resource_attrs: resource_attrs.clone(),
                    attrs: attrs(kvs),
                };
                match &m.data {
                    None => {}
                    Some(Data::Gauge(g)) => {
                        for p in &g.data_points {
                            let mut row = base(
                                &[p.time_unix_nano, p.start_time_unix_nano],
                                "gauge",
                                &p.attributes,
                            );
                            row.value = number(&p.value);
                            out.push(row);
                        }
                    }
                    Some(Data::Sum(s)) => {
                        for p in &s.data_points {
                            let mut row = base(
                                &[p.time_unix_nano, p.start_time_unix_nano],
                                "sum",
                                &p.attributes,
                            );
                            row.value = number(&p.value);
                            row.temporality = Some(temporality(s.aggregation_temporality).into());
                            row.is_monotonic = Some(s.is_monotonic);
                            out.push(row);
                        }
                    }
                    Some(Data::Histogram(h)) => {
                        for p in &h.data_points {
                            let mut row = base(
                                &[p.time_unix_nano, p.start_time_unix_nano],
                                "histogram",
                                &p.attributes,
                            );
                            row.value = p.sum;
                            row.temporality = Some(temporality(h.aggregation_temporality).into());
                            row.data = Some(
                                json!({
                                    "count": p.count,
                                    "sum": p.sum,
                                    "min": p.min,
                                    "max": p.max,
                                    "bounds": p.explicit_bounds,
                                    "counts": p.bucket_counts,
                                })
                                .to_string(),
                            );
                            out.push(row);
                        }
                    }
                    Some(Data::ExponentialHistogram(h)) => {
                        for p in &h.data_points {
                            let buckets = |b: &Option<
                                opentelemetry_proto::tonic::metrics::v1::exponential_histogram_data_point::Buckets,
                            >| {
                                b.as_ref().map(|b| {
                                    json!({"offset": b.offset, "counts": b.bucket_counts})
                                })
                            };
                            let mut row = base(
                                &[p.time_unix_nano, p.start_time_unix_nano],
                                "exponential_histogram",
                                &p.attributes,
                            );
                            row.value = p.sum;
                            row.temporality = Some(temporality(h.aggregation_temporality).into());
                            row.data = Some(
                                json!({
                                    "count": p.count,
                                    "sum": p.sum,
                                    "min": p.min,
                                    "max": p.max,
                                    "scale": p.scale,
                                    "zero_count": p.zero_count,
                                    "positive": buckets(&p.positive),
                                    "negative": buckets(&p.negative),
                                })
                                .to_string(),
                            );
                            out.push(row);
                        }
                    }
                    Some(Data::Summary(s)) => {
                        for p in &s.data_points {
                            let mut row = base(
                                &[p.time_unix_nano, p.start_time_unix_nano],
                                "summary",
                                &p.attributes,
                            );
                            row.value = Some(p.sum);
                            let quantiles: Vec<Json> = p
                                .quantile_values
                                .iter()
                                .map(|q| json!({"quantile": q.quantile, "value": q.value}))
                                .collect();
                            row.data = Some(
                                json!({"count": p.count, "sum": p.sum, "quantiles": quantiles})
                                    .to_string(),
                            );
                            out.push(row);
                        }
                    }
                }
            }
        }
    }
    out
}

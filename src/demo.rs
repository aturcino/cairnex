//! Deterministic sample data for `cairnex dev --demo` (SPEC-004 section 3).
//!
//! Everything is generated in-process from a fixed pattern (no randomness, no
//! network). Every record carries the resource attribute `cairnex.demo=true`.

use crate::storage::{LogRecord, MetricPoint, SpanRecord};

const MS: i64 = 1_000_000;
const SEC: i64 = 1_000 * MS;
const TRACES: i64 = 20;
const BACKGROUND_LOGS: i64 = 60;
const METRIC_POINTS: i64 = 25;

fn resource() -> Vec<(String, String)> {
    vec![
        ("service.name".into(), "demo-shop".into()),
        ("cairnex.demo".into(), "true".into()),
    ]
}

pub struct DemoData {
    pub logs: Vec<LogRecord>,
    pub spans: Vec<SpanRecord>,
    pub metrics: Vec<MetricPoint>,
}

/// Build the demo set, ending at `now` (unix nanoseconds).
pub fn generate(now: i64) -> DemoData {
    let mut logs = Vec::new();
    let mut spans = Vec::new();
    let mut metrics = Vec::new();

    for i in 0..TRACES {
        let trace_id = format!("{:032x}", 0xcafe_0000u128 + i as u128);
        let span_id = |n: i64| format!("{:016x}", (i * 10 + n) as u128);
        let start = now - (TRACES - i) * 20 * SEC;
        let failing = i % 5 == 4;
        let total = (20 + (i * 13) % 60) * MS;
        let span = |n: i64, parent: Option<i64>, name: &str, offset: i64, len: i64, kind: &str| {
            let errored = failing && n == 3;
            SpanRecord {
                timestamp_unix_nanos: start + offset,
                end_unix_nanos: start + offset + len,
                trace_id: trace_id.clone(),
                span_id: span_id(n),
                parent_span_id: parent.map(span_id),
                name: name.into(),
                kind: kind.into(),
                status_code: if errored { "ERROR" } else { "OK" }.into(),
                status_message: if errored {
                    "connection reset".into()
                } else {
                    String::new()
                },
                resource_attrs: resource(),
                attrs: vec![("http.route".into(), "/cart".into())],
                events: "[]".into(),
                links: "[]".into(),
            }
        };
        spans.push(span(1, None, "GET /cart", 0, total, "SERVER"));
        spans.push(span(2, Some(1), "load cart", MS, total / 2, "INTERNAL"));
        spans.push(span(
            3,
            Some(2),
            "SELECT carts",
            2 * MS,
            total / 4,
            "CLIENT",
        ));

        logs.push(LogRecord {
            timestamp_unix_nanos: start + total,
            severity: "INFO".into(),
            body: format!("GET /cart handled in {} ms", total / MS),
            resource_attrs: resource(),
            attrs: vec![("http.status_code".into(), "200".into())],
            trace_id: Some(trace_id.clone()),
            span_id: Some(span_id(1)),
        });
        if failing {
            logs.push(LogRecord {
                timestamp_unix_nanos: start + total / 4,
                severity: "ERROR".into(),
                body: "database error: connection reset".into(),
                resource_attrs: resource(),
                attrs: vec![],
                trace_id: Some(trace_id.clone()),
                span_id: Some(span_id(3)),
            });
        }
    }

    for i in 0..BACKGROUND_LOGS {
        let (severity, body) = match i % 6 {
            0..=2 => ("INFO", "background job finished"),
            3..=4 => ("DEBUG", "cache refreshed"),
            _ => ("WARN", "slow response from payment provider"),
        };
        logs.push(LogRecord {
            timestamp_unix_nanos: now - (BACKGROUND_LOGS - i) * 7 * SEC,
            severity: severity.into(),
            body: body.into(),
            resource_attrs: resource(),
            attrs: vec![("job".into(), format!("job-{}", i % 4))],
            trace_id: None,
            span_id: None,
        });
    }

    for i in 0..METRIC_POINTS {
        let ts = now - (METRIC_POINTS - i) * 15 * SEC;
        let point = |name: &str, kind: &str, value: f64| MetricPoint {
            timestamp_unix_nanos: ts,
            name: name.into(),
            unit: "1".into(),
            metric_type: kind.into(),
            value: Some(value),
            data: None,
            temporality: (kind == "sum").then(|| "cumulative".to_string()),
            is_monotonic: (kind == "sum").then_some(true),
            resource_attrs: resource(),
            attrs: vec![],
        };
        metrics.push(point("http.server.requests", "sum", (i * 7) as f64));
        metrics.push(point(
            "process.cpu.utilization",
            "gauge",
            ((i * 37) % 50) as f64 / 100.0,
        ));
    }

    logs.sort_by_key(|l| l.timestamp_unix_nanos);
    DemoData {
        logs,
        spans,
        metrics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_set_is_sized_correlated_and_labeled() {
        let d = generate(1_700_000_000 * SEC);
        let total = d.logs.len() + d.spans.len() + d.metrics.len();
        assert!((150..=250).contains(&total), "{total} records");
        // Every record is labeled as demo data.
        let labeled = |attrs: &[(String, String)]| {
            attrs.contains(&("cairnex.demo".to_string(), "true".to_string()))
        };
        assert!(d.logs.iter().all(|r| labeled(&r.resource_attrs)));
        assert!(d.spans.iter().all(|r| labeled(&r.resource_attrs)));
        assert!(d.metrics.iter().all(|r| labeled(&r.resource_attrs)));
        // At least one log shares a trace id with a span.
        assert!(d.logs.iter().any(|l| {
            l.trace_id
                .as_ref()
                .is_some_and(|t| d.spans.iter().any(|s| &s.trace_id == t))
        }));
        // Deterministic.
        assert_eq!(generate(5 * SEC).logs, generate(5 * SEC).logs);
    }
}

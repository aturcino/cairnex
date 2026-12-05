//! Storage boundary (SPEC-002). The engine (DataFusion + Parquet) lives behind
//! this trait so it can be swapped without touching ingest or the UI.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub timestamp_unix_nanos: i64,
    pub severity: String,
    pub body: String,
    pub resource_attrs: Vec<(String, String)>,
    pub attrs: Vec<(String, String)>,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
}

/// One span (SPEC-003 §3). Events and links are JSON text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanRecord {
    /// Span start time.
    pub timestamp_unix_nanos: i64,
    pub end_unix_nanos: i64,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub kind: String,
    pub status_code: String,
    pub status_message: String,
    pub resource_attrs: Vec<(String, String)>,
    pub attrs: Vec<(String, String)>,
    pub events: String,
    pub links: String,
}

/// One metric data point (SPEC-003 §4). Histogram and summary fields are JSON text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricPoint {
    pub timestamp_unix_nanos: i64,
    pub name: String,
    pub unit: String,
    /// gauge, sum, histogram, exponential_histogram, or summary.
    pub metric_type: String,
    pub value: Option<f64>,
    pub data: Option<String>,
    pub temporality: Option<String>,
    pub is_monotonic: Option<bool>,
    pub resource_attrs: Vec<(String, String)>,
    pub attrs: Vec<(String, String)>,
}

/// A group of records of one signal, as handed from ingest to storage.
#[derive(Debug, Clone, PartialEq)]
pub enum Batch {
    Logs(Vec<LogRecord>),
    Spans(Vec<SpanRecord>),
    Metrics(Vec<MetricPoint>),
}

impl Batch {
    pub fn len(&self) -> usize {
        match self {
            Batch::Logs(v) => v.len(),
            Batch::Spans(v) => v.len(),
            Batch::Metrics(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug)]
pub enum StorageError {
    Full,
    Io(String),
    /// The query is invalid or not allowed (SPEC-002 §8).
    Query(String),
    /// The query exceeded its memory limit and was cancelled (SPEC-002 §6).
    MemoryLimit(String),
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageError::Full => write!(f, "storage is full"),
            StorageError::Io(m) => write!(f, "storage I/O error: {m}"),
            StorageError::Query(m) => write!(f, "{m}"),
            StorageError::MemoryLimit(m) => write!(f, "query exceeded its memory limit: {m}"),
        }
    }
}

impl std::error::Error for StorageError {}

#[derive(Debug, Clone, Default)]
pub struct QueryRequest {
    /// SQL over the `logs` table. Empty means "newest first".
    pub sql: String,
    /// Inclusive time range in unix nanoseconds; `None` is unbounded.
    pub from_unix_nanos: Option<i64>,
    pub to_unix_nanos: Option<i64>,
    /// Simple filter: `body contains "text"` (SPEC-002 §7).
    pub contains: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug)]
pub struct QueryResult {
    pub rows: Vec<serde_json::Value>,
    /// Offset of the next page, if there are more rows.
    pub next_offset: Option<usize>,
}

pub trait Storage: Send + Sync {
    /// Write a batch of records durably (WAL first, SPEC-002 §2).
    fn write(&self, batch: Batch) -> Result<(), StorageError>;
    /// Run a read-only SQL query over `logs`, `spans`, `metrics` within the
    /// time range (SPEC-002 §5, §8; SPEC-003 §6).
    fn query<'a>(
        &'a self,
        req: &'a QueryRequest,
    ) -> BoxFuture<'a, Result<QueryResult, StorageError>>;
    /// Delete data older than the cutoff (SPEC-002 §4).
    fn expire_before(&self, cutoff_unix_nanos: i64) -> Result<u64, StorageError>;
    /// True when storage refuses new data (disk cap reached); ingest then
    /// answers with backpressure (SPEC-001 §6).
    fn is_full(&self) -> bool;
    /// Periodic maintenance: WAL sync and segment rolling.
    fn tick(&self);
    /// Flush everything buffered to segments (clean shutdown).
    fn flush(&self) -> Result<(), StorageError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_record_is_constructible() {
        let r = LogRecord {
            timestamp_unix_nanos: 1,
            severity: "INFO".into(),
            body: "hello".into(),
            resource_attrs: vec![],
            attrs: vec![],
            trace_id: None,
            span_id: None,
        };
        assert_eq!(r.body, "hello");
    }
}

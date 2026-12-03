//! Storage boundary (SPEC-002). The engine (DataFusion + Parquet) lives behind
//! this trait so it can be swapped without touching ingest or the UI.

#![allow(dead_code)]

#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub timestamp_unix_nanos: i64,
    pub severity: String,
    pub body: String,
    pub resource_attrs: Vec<(String, String)>,
    pub attrs: Vec<(String, String)>,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
}

#[derive(Debug)]
pub enum StorageError {
    Full,
    Io(String),
    Query(String),
}

pub trait Storage: Send + Sync {
    /// Write a batch of records durably (WAL first, SPEC-002 §2).
    fn write(&self, batch: Vec<LogRecord>) -> Result<(), StorageError>;
    /// Run a read-only SQL query within the time range (SPEC-002 §5, §8).
    fn query(&self, sql: &str, from_unix_nanos: i64, to_unix_nanos: i64)
        -> Result<Vec<String>, StorageError>;
    /// Delete data older than the cutoff (SPEC-002 §4).
    fn expire_before(&self, cutoff_unix_nanos: i64) -> Result<u64, StorageError>;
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

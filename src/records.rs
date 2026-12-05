//! Per-signal table schemas and Arrow conversion (SPEC-002, SPEC-003).

use std::sync::Arc;

use datafusion::arrow::array::{
    ArrayRef, BooleanArray, Float64Array, RecordBatch, StringArray, TimestampNanosecondArray,
};
use datafusion::arrow::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::storage::{LogRecord, MetricPoint, SpanRecord, StorageError};

/// A kind of record the storage engine can persist. `NAME` is also the SQL
/// table name and the directory under the data directory.
pub trait Record: Serialize + DeserializeOwned + Clone + Send + Sync + 'static {
    const NAME: &'static str;
    fn schema() -> SchemaRef;
    fn to_batch(records: &[Self]) -> Result<RecordBatch, StorageError>;
    /// Unix nanoseconds used for time ranges, segment names, and retention.
    fn timestamp(&self) -> i64;
}

fn ts_type() -> DataType {
    DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()))
}

fn ts_array(values: Vec<i64>) -> ArrayRef {
    Arc::new(TimestampNanosecondArray::from(values).with_timezone("UTC"))
}

fn strings<'a>(it: impl Iterator<Item = &'a str>) -> ArrayRef {
    Arc::new(StringArray::from_iter_values(it))
}

fn opt_strings<'a>(it: impl Iterator<Item = Option<&'a str>>) -> ArrayRef {
    Arc::new(StringArray::from_iter(it))
}

pub fn attrs_json(attrs: &[(String, String)]) -> String {
    let map: serde_json::Map<String, serde_json::Value> = attrs
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    serde_json::Value::Object(map).to_string()
}

fn finish(schema: SchemaRef, cols: Vec<ArrayRef>) -> Result<RecordBatch, StorageError> {
    RecordBatch::try_new(schema, cols).map_err(|e| StorageError::Io(e.to_string()))
}

impl Record for LogRecord {
    const NAME: &'static str = "logs";

    fn schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("timestamp", ts_type(), false),
            Field::new("severity", DataType::Utf8, false),
            Field::new("body", DataType::Utf8, false),
            Field::new("trace_id", DataType::Utf8, true),
            Field::new("span_id", DataType::Utf8, true),
            // Attributes are stored as JSON objects in text columns for now.
            Field::new("resource_attrs", DataType::Utf8, false),
            Field::new("attrs", DataType::Utf8, false),
        ]))
    }

    fn to_batch(r: &[Self]) -> Result<RecordBatch, StorageError> {
        let cols = vec![
            ts_array(r.iter().map(|x| x.timestamp_unix_nanos).collect()),
            strings(r.iter().map(|x| x.severity.as_str())),
            strings(r.iter().map(|x| x.body.as_str())),
            opt_strings(r.iter().map(|x| x.trace_id.as_deref())),
            opt_strings(r.iter().map(|x| x.span_id.as_deref())),
            Arc::new(StringArray::from_iter_values(
                r.iter().map(|x| attrs_json(&x.resource_attrs)),
            )),
            Arc::new(StringArray::from_iter_values(
                r.iter().map(|x| attrs_json(&x.attrs)),
            )),
        ];
        finish(Self::schema(), cols)
    }

    fn timestamp(&self) -> i64 {
        self.timestamp_unix_nanos
    }
}

impl Record for SpanRecord {
    const NAME: &'static str = "spans";

    fn schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            // `timestamp` is the span start, so time ranges work like for logs.
            Field::new("timestamp", ts_type(), false),
            Field::new("end_timestamp", ts_type(), false),
            Field::new("trace_id", DataType::Utf8, false),
            Field::new("span_id", DataType::Utf8, false),
            Field::new("parent_span_id", DataType::Utf8, true),
            Field::new("name", DataType::Utf8, false),
            Field::new("kind", DataType::Utf8, false),
            Field::new("status_code", DataType::Utf8, false),
            Field::new("status_message", DataType::Utf8, false),
            Field::new("resource_attrs", DataType::Utf8, false),
            Field::new("attrs", DataType::Utf8, false),
            Field::new("events", DataType::Utf8, false),
            Field::new("links", DataType::Utf8, false),
        ]))
    }

    fn to_batch(r: &[Self]) -> Result<RecordBatch, StorageError> {
        let cols = vec![
            ts_array(r.iter().map(|x| x.timestamp_unix_nanos).collect()),
            ts_array(r.iter().map(|x| x.end_unix_nanos).collect()),
            strings(r.iter().map(|x| x.trace_id.as_str())),
            strings(r.iter().map(|x| x.span_id.as_str())),
            opt_strings(r.iter().map(|x| x.parent_span_id.as_deref())),
            strings(r.iter().map(|x| x.name.as_str())),
            strings(r.iter().map(|x| x.kind.as_str())),
            strings(r.iter().map(|x| x.status_code.as_str())),
            strings(r.iter().map(|x| x.status_message.as_str())),
            Arc::new(StringArray::from_iter_values(
                r.iter().map(|x| attrs_json(&x.resource_attrs)),
            )),
            Arc::new(StringArray::from_iter_values(
                r.iter().map(|x| attrs_json(&x.attrs)),
            )),
            strings(r.iter().map(|x| x.events.as_str())),
            strings(r.iter().map(|x| x.links.as_str())),
        ];
        finish(Self::schema(), cols)
    }

    fn timestamp(&self) -> i64 {
        self.timestamp_unix_nanos
    }
}

impl Record for MetricPoint {
    const NAME: &'static str = "metrics";

    fn schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("timestamp", ts_type(), false),
            Field::new("name", DataType::Utf8, false),
            Field::new("unit", DataType::Utf8, false),
            Field::new("metric_type", DataType::Utf8, false),
            Field::new("value", DataType::Float64, true),
            Field::new("data", DataType::Utf8, true),
            Field::new("temporality", DataType::Utf8, true),
            Field::new("is_monotonic", DataType::Boolean, true),
            Field::new("resource_attrs", DataType::Utf8, false),
            Field::new("attrs", DataType::Utf8, false),
        ]))
    }

    fn to_batch(r: &[Self]) -> Result<RecordBatch, StorageError> {
        let cols = vec![
            ts_array(r.iter().map(|x| x.timestamp_unix_nanos).collect()),
            strings(r.iter().map(|x| x.name.as_str())),
            strings(r.iter().map(|x| x.unit.as_str())),
            strings(r.iter().map(|x| x.metric_type.as_str())),
            Arc::new(Float64Array::from(
                r.iter().map(|x| x.value).collect::<Vec<_>>(),
            )),
            opt_strings(r.iter().map(|x| x.data.as_deref())),
            opt_strings(r.iter().map(|x| x.temporality.as_deref())),
            Arc::new(BooleanArray::from(
                r.iter().map(|x| x.is_monotonic).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from_iter_values(
                r.iter().map(|x| attrs_json(&x.resource_attrs)),
            )),
            Arc::new(StringArray::from_iter_values(
                r.iter().map(|x| attrs_json(&x.attrs)),
            )),
        ];
        finish(Self::schema(), cols)
    }

    fn timestamp(&self) -> i64 {
        self.timestamp_unix_nanos
    }
}

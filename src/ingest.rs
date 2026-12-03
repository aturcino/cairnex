//! OTLP logs ingest (SPEC-001): conversion, admission control, gRPC service.

use std::sync::Arc;

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::LogsService;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{any_value::Value, AnyValue, KeyValue};
use prost::Message;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tonic::{Request, Response, Status};

use crate::storage::{LogRecord, Storage};

/// In-memory bytes charged per wire byte (decoded records are larger).
const MEMORY_FACTOR: usize = 3;
const QUEUE_DEPTH: usize = 256;

#[derive(Debug, PartialEq)]
pub enum IngestError {
    Unauthorized,
    /// Storage is slow or full, or the memory cap is reached (SPEC-001 §6, §7).
    Backpressure,
    TooLarge,
    Malformed(String),
}

struct Job {
    records: Vec<LogRecord>,
    _permit: OwnedSemaphorePermit,
}

/// Memory held for one request until storage has written it.
pub struct Reservation(OwnedSemaphorePermit);

impl Reservation {
    pub fn merge(&mut self, other: Reservation) {
        self.0.merge(other.0);
    }
}

pub struct Ingest {
    tx: mpsc::Sender<Job>,
    inflight: Arc<Semaphore>,
    max_inflight: usize,
    storage: Arc<dyn Storage>,
    api_key: Option<String>,
}

impl Ingest {
    /// Returns the handle plus the writer future that must be spawned. The
    /// writer ends once every handle is dropped and the queue is drained.
    pub fn new(
        storage: Arc<dyn Storage>,
        max_inflight_bytes: usize,
        api_key: Option<String>,
    ) -> (Arc<Self>, impl std::future::Future<Output = ()>) {
        let (tx, mut rx) = mpsc::channel::<Job>(QUEUE_DEPTH);
        let writer_storage = storage.clone();
        let writer = async move {
            while let Some(job) = rx.recv().await {
                if let Err(e) = writer_storage.write(job.records) {
                    eprintln!("cairnex: write failed: {e}");
                }
            }
        };
        let max = max_inflight_bytes.max(1);
        let ingest = Arc::new(Self {
            tx,
            inflight: Arc::new(Semaphore::new(max)),
            max_inflight: max,
            storage,
            api_key,
        });
        (ingest, writer)
    }

    /// Check the API key (SPEC-001 "basic API key check"). `presented` is the
    /// bearer token or `x-api-key` value from the request, if any.
    pub fn authorize(&self, presented: Option<&str>) -> Result<(), IngestError> {
        match (&self.api_key, presented) {
            (None, _) => Ok(()),
            (Some(want), Some(got)) if ct_eq(want.as_bytes(), got.as_bytes()) => Ok(()),
            _ => Err(IngestError::Unauthorized),
        }
    }

    /// Reserve memory for `wire_bytes` of incoming payload, or push back.
    pub fn reserve(&self, wire_bytes: usize) -> Result<Reservation, IngestError> {
        if self.storage.is_full() {
            return Err(IngestError::Backpressure);
        }
        let want = wire_bytes.saturating_mul(MEMORY_FACTOR).max(1);
        if want > self.max_inflight {
            return Err(IngestError::TooLarge);
        }
        self.inflight
            .clone()
            .try_acquire_many_owned(want as u32)
            .map(Reservation)
            .map_err(|_| IngestError::Backpressure)
    }

    /// Hand converted records to storage without waiting.
    pub fn submit(
        &self,
        req: ExportLogsServiceRequest,
        reservation: Reservation,
    ) -> Result<usize, IngestError> {
        let records = convert(req);
        let n = records.len();
        if n == 0 {
            return Ok(0);
        }
        // The reservation moves into the job and is released after the write.
        self.tx
            .try_send(Job {
                records,
                _permit: reservation.0,
            })
            .map_err(|_| IngestError::Backpressure)?;
        Ok(n)
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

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
            let items: Vec<serde_json::Value> = a
                .values
                .iter()
                .map(|v| serde_json::Value::String(value_to_string(v)))
                .collect();
            serde_json::Value::Array(items).to_string()
        }
        Some(Value::KvlistValue(kv)) => {
            let map: serde_json::Map<String, serde_json::Value> = kv
                .values
                .iter()
                .map(|kv| {
                    let s = kv.value.as_ref().map(value_to_string).unwrap_or_default();
                    (kv.key.clone(), serde_json::Value::String(s))
                })
                .collect();
            serde_json::Value::Object(map).to_string()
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

fn now_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Flatten an OTLP request into storage records (SPEC-001 §5).
pub fn convert(req: ExportLogsServiceRequest) -> Vec<LogRecord> {
    let mut out = Vec::new();
    for rl in req.resource_logs {
        let resource_attrs = rl
            .resource
            .as_ref()
            .map(|r| attrs(&r.attributes))
            .unwrap_or_default();
        for sl in rl.scope_logs {
            for lr in sl.log_records {
                let ts = [lr.time_unix_nano, lr.observed_time_unix_nano]
                    .into_iter()
                    .find(|t| *t != 0)
                    .map(|t| t.min(i64::MAX as u64) as i64)
                    .unwrap_or_else(now_nanos);
                out.push(LogRecord {
                    timestamp_unix_nanos: ts,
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

/// OTLP/gRPC `LogsService` (SPEC-001 §3).
pub struct GrpcLogs(pub Arc<Ingest>);

fn status(e: IngestError) -> Status {
    match e {
        IngestError::Unauthorized => Status::unauthenticated("missing or invalid API key"),
        IngestError::Backpressure => Status::resource_exhausted("ingest is saturated, retry later"),
        IngestError::TooLarge => Status::resource_exhausted("request too large"),
        IngestError::Malformed(m) => Status::invalid_argument(m),
    }
}

#[tonic::async_trait]
impl LogsService for GrpcLogs {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        let md = request.metadata();
        let presented = md
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .or_else(|| {
                md.get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .map(|v| v.strip_prefix("Bearer ").unwrap_or(v))
            });
        self.0.authorize(presented).map_err(status)?;
        let req = request.into_inner();
        let reservation = self.0.reserve(req.encoded_len()).map_err(status)?;
        self.0.submit(req, reservation).map_err(status)?;
        Ok(Response::new(ExportLogsServiceResponse {
            partial_success: None,
        }))
    }
}

//! OTLP ingest (SPEC-001, SPEC-003): admission control and the gRPC services.

use std::sync::Arc;

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::LogsService;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::MetricsService;
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceService;
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use prost::Message;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tonic::{Request, Response, Status};

use crate::convert;
use crate::storage::{Batch, Storage};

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
    batch: Batch,
    _permit: OwnedSemaphorePermit,
}

/// Memory held for one request until storage has written it.
pub struct Reservation(OwnedSemaphorePermit);

impl Reservation {
    pub fn merge(&mut self, other: Reservation) {
        self.0.merge(other.0);
    }
}

/// An OTLP export request of any signal: decodable from protobuf or JSON and
/// convertible into a storage batch.
pub trait OtlpRequest: Message + Default + DeserializeOwned + Send + 'static {
    fn into_batch(self) -> Batch;
}

impl OtlpRequest for ExportLogsServiceRequest {
    fn into_batch(self) -> Batch {
        Batch::Logs(convert::logs(self))
    }
}

impl OtlpRequest for ExportTraceServiceRequest {
    fn into_batch(self) -> Batch {
        Batch::Spans(convert::spans(self))
    }
}

impl OtlpRequest for ExportMetricsServiceRequest {
    fn into_batch(self) -> Batch {
        Batch::Metrics(convert::metrics(self))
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
                if let Err(e) = writer_storage.write(job.batch) {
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
    /// All signals share this one budget (SPEC-003 §2).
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

    /// Convert and hand records to storage without waiting.
    pub fn submit<R: OtlpRequest>(
        &self,
        req: R,
        reservation: Reservation,
    ) -> Result<usize, IngestError> {
        let batch = req.into_batch();
        let n = batch.len();
        if n == 0 {
            return Ok(0);
        }
        // The reservation moves into the job and is released after the write.
        self.tx
            .try_send(Job {
                batch,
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

fn status(e: IngestError) -> Status {
    match e {
        IngestError::Unauthorized => Status::unauthenticated("missing or invalid API key"),
        IngestError::Backpressure => Status::resource_exhausted("ingest is saturated, retry later"),
        IngestError::TooLarge => Status::resource_exhausted("request too large"),
        IngestError::Malformed(m) => Status::invalid_argument(m),
    }
}

/// Shared body of every gRPC `Export` method (SPEC-001 §3, SPEC-003 §1).
fn export<R: OtlpRequest>(ingest: &Ingest, request: Request<R>) -> Result<(), Status> {
    let md = request.metadata();
    let presented = md
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            md.get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.strip_prefix("Bearer ").unwrap_or(v))
        });
    ingest.authorize(presented).map_err(status)?;
    let req = request.into_inner();
    let reservation = ingest.reserve(req.encoded_len()).map_err(status)?;
    ingest.submit(req, reservation).map_err(status)?;
    Ok(())
}

/// OTLP/gRPC services, one struct for all three signals.
pub struct Grpc(pub Arc<Ingest>);

#[tonic::async_trait]
impl LogsService for Grpc {
    async fn export(
        &self,
        request: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        export(&self.0, request)?;
        Ok(Response::new(ExportLogsServiceResponse {
            partial_success: None,
        }))
    }
}

#[tonic::async_trait]
impl TraceService for Grpc {
    async fn export(
        &self,
        request: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        export(&self.0, request)?;
        Ok(Response::new(ExportTraceServiceResponse {
            partial_success: None,
        }))
    }
}

#[tonic::async_trait]
impl MetricsService for Grpc {
    async fn export(
        &self,
        request: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        export(&self.0, request)?;
        Ok(Response::new(ExportMetricsServiceResponse {
            partial_success: None,
        }))
    }
}

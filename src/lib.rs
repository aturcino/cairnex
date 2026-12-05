//! Cairnex: lightweight, open source observability.

pub mod config;
pub mod convert;
pub mod ingest;
pub mod records;
pub mod server;
pub mod storage;
pub mod store;

use std::future::{Future, IntoFuture};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use config::Config;
use ingest::{Grpc, Ingest};
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::LogsServiceServer;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::MetricsServiceServer;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceServiceServer;
use storage::Storage;
use store::{FileStorage, StoreConfig};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_stream::wrappers::TcpListenerStream;

/// Largest gRPC message accepted (matches the HTTP body cap).
const GRPC_MAX_MESSAGE: usize = 8 << 20;

/// Run the server until `shutdown` resolves. Only `main` decides what to do
/// with an error (AGENTS.md: libraries return errors).
pub async fn run(cfg: Config, shutdown: impl Future<Output = ()>) -> Result<(), String> {
    cfg.validate()?;
    let storage = FileStorage::open(StoreConfig {
        data_dir: cfg.data_dir.clone(),
        segment_rows: cfg.segment_rows,
        segment_interval: cfg.segment_interval,
        query_memory_bytes: cfg.query_memory_bytes,
        max_disk_bytes: cfg.max_disk_bytes,
    })
    .map_err(|e| format!("cannot open data directory {}: {e}", cfg.data_dir.display()))?;
    let storage: Arc<dyn Storage> = storage;

    let http = TcpListener::bind(cfg.http_addr)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", cfg.http_addr))?;
    let grpc = TcpListener::bind(cfg.grpc_addr)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", cfg.grpc_addr))?;

    let (ingest, writer) =
        Ingest::new(storage.clone(), cfg.max_inflight_bytes, cfg.api_key.clone());
    let writer = tokio::spawn(writer);
    let app = Arc::new(server::App {
        ingest: ingest.clone(),
        storage: storage.clone(),
        query_max_rows: cfg.query_max_rows,
    });

    let (stop_tx, stop_rx) = watch::channel(false);
    let stopped = |mut rx: watch::Receiver<bool>| async move {
        let _ = rx.wait_for(|v| *v).await;
    };

    // Housekeeping: WAL sync / segment rolling, and retention (SPEC-002 §2, §4).
    let housekeeping = {
        let storage = storage.clone();
        let flush = cfg.flush_interval.max(Duration::from_millis(100));
        let retention = cfg.retention;
        let expiry_every = (retention / 4).clamp(Duration::from_secs(1), Duration::from_secs(60));
        let stop = stop_rx.clone();
        tokio::spawn(async move {
            let mut flush_tick = tokio::time::interval(flush);
            let mut expiry_tick = tokio::time::interval(expiry_every);
            let mut stop = stop;
            loop {
                tokio::select! {
                    _ = flush_tick.tick() => storage.tick(),
                    _ = expiry_tick.tick() => {
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                        let cutoff = now.saturating_sub(retention).as_nanos() as i64;
                        if let Err(e) = storage.expire_before(cutoff) {
                            eprintln!("cairnex: retention failed: {e}");
                        }
                    }
                    _ = stop.changed() => break,
                }
            }
        })
    };

    let http_task = tokio::spawn(
        axum::serve(http, server::router(app.clone()))
            .with_graceful_shutdown(stopped(stop_rx.clone()))
            .into_future(),
    );
    let logs_service =
        LogsServiceServer::new(Grpc(ingest.clone())).max_decoding_message_size(GRPC_MAX_MESSAGE);
    let trace_service =
        TraceServiceServer::new(Grpc(ingest.clone())).max_decoding_message_size(GRPC_MAX_MESSAGE);
    let metrics_service =
        MetricsServiceServer::new(Grpc(ingest.clone())).max_decoding_message_size(GRPC_MAX_MESSAGE);
    let grpc_task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(logs_service)
            .add_service(trace_service)
            .add_service(metrics_service)
            .serve_with_incoming_shutdown(TcpListenerStream::new(grpc), stopped(stop_rx.clone())),
    );

    println!(
        "cairnex ready: http://{} (OTLP/HTTP, UI, query)  grpc://{} (OTLP/gRPC)  data={}",
        cfg.http_addr,
        cfg.grpc_addr,
        cfg.data_dir.display()
    );

    shutdown.await;
    let _ = stop_tx.send(true);
    let _ = http_task.await;
    let _ = grpc_task.await;
    let _ = housekeeping.await;
    drop(app);
    drop(ingest);
    let _ = writer.await;
    storage
        .flush()
        .map_err(|e| format!("final flush failed: {e}"))
}

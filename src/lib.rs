//! Cairnex: lightweight, open source observability.

pub mod config;
pub mod convert;
pub mod demo;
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

    let http = bind(cfg.http_addr, "--listen").await?;
    let grpc = bind(cfg.grpc_addr, "--grpc-listen").await?;
    let seeded = cfg.demo && seed_demo(&*storage, &cfg.data_dir)?;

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

    if cfg.generated_key {
        if let Some(key) = &cfg.api_key {
            println!("cairnex: CAIRNEX_DEV=1 and no API key set; generated one: {key}");
        }
    }
    if cfg.dev {
        print_dev_banner(&cfg, seeded);
    } else {
        println!(
            "cairnex ready: http://{} (OTLP/HTTP, UI, query)  grpc://{} (OTLP/gRPC)  data={}",
            cfg.http_addr,
            cfg.grpc_addr,
            cfg.data_dir.display()
        );
    }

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

/// Bind a listener; name the port and the flag that changes it on failure
/// (SPEC-004 section 4). Never falls back to another port.
async fn bind(addr: std::net::SocketAddr, flag: &str) -> Result<TcpListener, String> {
    TcpListener::bind(addr).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            format!(
                "port {} is already in use ({addr}); stop the other program or pick another address with {flag}",
                addr.port()
            )
        } else {
            format!("cannot listen on {addr}: {e}")
        }
    })
}

/// Write the demo data once per data directory. Returns whether it was written.
fn seed_demo(storage: &dyn Storage, data_dir: &std::path::Path) -> Result<bool, String> {
    let marker = data_dir.join(".demo-seeded");
    if marker.exists() {
        return Ok(false);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as i64;
    let demo = demo::generate(now);
    let err = |e: storage::StorageError| format!("cannot write demo data: {e}");
    storage
        .write(storage::Batch::Logs(demo.logs))
        .map_err(err)?;
    storage
        .write(storage::Batch::Spans(demo.spans))
        .map_err(err)?;
    storage
        .write(storage::Batch::Metrics(demo.metrics))
        .map_err(err)?;
    std::fs::write(&marker, b"demo data was seeded here\n")
        .map_err(|e| format!("cannot write {}: {e}", marker.display()))?;
    Ok(true)
}

fn print_dev_banner(cfg: &Config, seeded: bool) {
    let (http, grpc) = (cfg.http_addr, cfg.grpc_addr);
    println!("cairnex dev is ready.");
    println!("  UI:         http://{http}");
    println!("  OTLP/HTTP:  http://{http}  (set OTEL_EXPORTER_OTLP_ENDPOINT to this)");
    println!("  OTLP/gRPC:  http://{grpc}");
    println!("  Data:       {}", cfg.data_dir.display());
    if seeded {
        println!("  Demo data loaded (resource attribute cairnex.demo=true).");
    }
    println!("Send a test log:");
    println!(
        "  curl -H 'content-type: application/json' -d '{{\"resourceLogs\":[{{\"scopeLogs\":[{{\"logRecords\":[{{\"severityText\":\"INFO\",\"body\":{{\"stringValue\":\"hello from curl\"}}}}]}}]}}]}}' http://{http}/v1/logs"
    );
}

//! Cairnex: lightweight, open source observability.

pub mod audit;
pub mod auth;
pub mod cli;
pub mod clock;
pub mod config;
pub mod convert;
pub mod demo;
pub mod ingest;
pub mod keys;
pub mod net;
pub mod records;
pub mod server;
pub mod storage;
pub mod store;
pub mod tls;

use std::future::{Future, IntoFuture};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use audit::{Audit, Event};
use auth::Security;
use config::Config;
use ingest::{Grpc, Ingest};
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::LogsServiceServer;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::MetricsServiceServer;
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceServiceServer;
use storage::Storage;
use store::{FileStorage, StoreConfig};
use tls::{Proto, TlsStore};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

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
        // 5% of the disk cap is the audit log's share (SPEC-005 §23).
        max_disk_bytes: cfg.max_disk_bytes - cfg.max_disk_bytes / 20,
    })
    .map_err(|e| format!("cannot open data directory {}: {e}", cfg.data_dir.display()))?;
    let storage: Arc<dyn Storage> = storage;

    let audit = Audit::open(&cfg.data_dir);
    let tls = match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(cert), Some(key)) => Some(TlsStore::load(cert, key).inspect_err(|e| {
            audit.note(&Event {
                event: "tls_load_failure",
                key: "-",
                peer: "-",
                outcome: "error",
                detail: e,
            });
        })?),
        _ => None,
    };
    let security = Security::new(cfg.data_dir.clone(), cfg.api_key.as_deref(), audit.clone())?;
    let scheme = if tls.is_some() { "https" } else { "http" };
    if tls.is_none() && !(cfg.http_addr.ip().is_loopback() && cfg.grpc_addr.ip().is_loopback()) {
        eprintln!(
            "cairnex: warning: listening on a non-local address without TLS, so API keys \
             and data travel in clear text; use --tls-cert and --tls-key (or terminate TLS in a reverse proxy)"
        );
    }

    let http = bind(cfg.http_addr, "--listen").await?;
    let grpc = bind(cfg.grpc_addr, "--grpc-listen").await?;
    let seeded = cfg.demo && seed_demo(&*storage, &cfg.data_dir)?;

    let (ingest, writer) = Ingest::new(storage.clone(), cfg.max_inflight_bytes);
    let writer = tokio::spawn(writer);
    let app = Arc::new(server::App {
        ingest: ingest.clone(),
        storage: storage.clone(),
        query_max_rows: cfg.query_max_rows,
        security: security.clone(),
        data_dir: cfg.data_dir.clone(),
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

    // Keys are re-read often enough for the 5 second pick-up promise
    // (SPEC-005 §11); audit files are summarized, pruned, and rotated here;
    // SIGHUP re-reads the certificate (§16).
    let security_task = {
        let (security, audit, tls) = (security.clone(), audit.clone(), tls.clone());
        let (retention, audit_retention) = (cfg.retention, cfg.audit_retention);
        let audit_cap = cfg.max_disk_bytes / 20;
        let mut stop = stop_rx.clone();
        tokio::spawn(async move {
            let mut keys_tick = tokio::time::interval(Duration::from_secs(2));
            let mut summary_tick = tokio::time::interval(Duration::from_secs(60));
            let mut prune_tick = tokio::time::interval(Duration::from_secs(3600));
            loop {
                tokio::select! {
                    _ = keys_tick.tick() => security.reload(),
                    _ = summary_tick.tick() => audit.flush_ingest(),
                    _ = prune_tick.tick() => audit.prune(audit_retention, audit_cap, retention),
                    _ = hangup() => reload_tls(&tls, &audit),
                    _ = stop.changed() => break,
                }
            }
        })
    };

    let local = http.local_addr().map_err(|e| e.to_string())?;
    let http_conns = net::ChanListener {
        rx: net::accept_loop(http, tls.clone(), Proto::Http),
        local,
    };
    let http_task = tokio::spawn(
        axum::serve(
            http_conns,
            server::router(app.clone()).into_make_service_with_connect_info::<net::PeerInfo>(),
        )
        .with_graceful_shutdown(stopped(stop_rx.clone()))
        .into_future(),
    );
    let grpc_impl = Grpc {
        ingest: ingest.clone(),
        security: security.clone(),
    };
    let logs_service =
        LogsServiceServer::new(grpc_impl.clone()).max_decoding_message_size(GRPC_MAX_MESSAGE);
    let trace_service =
        TraceServiceServer::new(grpc_impl.clone()).max_decoding_message_size(GRPC_MAX_MESSAGE);
    let metrics_service =
        MetricsServiceServer::new(grpc_impl).max_decoding_message_size(GRPC_MAX_MESSAGE);
    let grpc_conns = ReceiverStream::new(net::accept_loop(grpc, tls.clone(), Proto::Grpc))
        .map(|(conn, _peer)| Ok::<_, std::io::Error>(conn));
    let grpc_task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(logs_service)
            .add_service(trace_service)
            .add_service(metrics_service)
            .serve_with_incoming_shutdown(grpc_conns, stopped(stop_rx.clone())),
    );
    audit.note(&Event {
        event: "server_start",
        key: "-",
        peer: "-",
        outcome: "ok",
        detail: &format!(
            "http={} grpc={} tls={} version={}",
            cfg.http_addr,
            cfg.grpc_addr,
            tls.is_some(),
            env!("CARGO_PKG_VERSION")
        ),
    });

    if cfg.generated_key {
        if let Some(key) = &cfg.api_key {
            println!("cairnex: CAIRNEX_DEV=1 and no API key set; generated one: {key}");
        }
    }
    if cfg.dev {
        print_dev_banner(&cfg, seeded, scheme);
    } else {
        println!(
            "cairnex ready: {scheme}://{} (OTLP/HTTP, UI, query)  grpc://{} (OTLP/gRPC)  data={}",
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
    let _ = security_task.await;
    drop(app);
    drop(ingest);
    let _ = writer.await;
    audit.flush_ingest();
    audit.note(&Event {
        event: "server_stop",
        key: "-",
        peer: "-",
        outcome: "ok",
        detail: "",
    });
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

/// Resolves on SIGHUP (Unix). Never resolves elsewhere: Windows needs a
/// restart to renew a certificate (SPEC-005 §16).
#[cfg(unix)]
async fn hangup() {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::hangup()) {
        Ok(mut s) => {
            s.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn hangup() {
    std::future::pending::<()>().await
}

fn reload_tls(tls: &Option<Arc<TlsStore>>, audit: &Audit) {
    let Some(tls) = tls else { return };
    let (event, outcome, detail) = match tls.reload() {
        Ok(()) => ("tls_reload", "ok", String::new()),
        Err(e) => ("tls_reload_failure", "error", e),
    };
    audit.note(&Event {
        event,
        key: "-",
        peer: "-",
        outcome,
        detail: &detail,
    });
}

fn print_dev_banner(cfg: &Config, seeded: bool, scheme: &str) {
    let (http, grpc) = (cfg.http_addr, cfg.grpc_addr);
    println!("cairnex dev is ready.");
    println!("  UI:         {scheme}://{http}");
    println!("  OTLP/HTTP:  {scheme}://{http}  (set OTEL_EXPORTER_OTLP_ENDPOINT to this)");
    println!("  OTLP/gRPC:  {scheme}://{grpc}");
    println!("  Data:       {}", cfg.data_dir.display());
    if seeded {
        println!("  Demo data loaded (resource attribute cairnex.demo=true).");
    }
    println!("Send a test log:");
    println!(
        "  curl -H 'content-type: application/json' -d '{{\"resourceLogs\":[{{\"scopeLogs\":[{{\"logRecords\":[{{\"severityText\":\"INFO\",\"body\":{{\"stringValue\":\"hello from curl\"}}}}]}}]}}]}}' http://{http}/v1/logs"
    );
}

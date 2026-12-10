//! HTTP surface: OTLP/HTTP (SPEC-001 §2, SPEC-003 §1), query API (SPEC-002 §5,
//! SPEC-003 §6, §7), UI.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use serde::Deserialize;
use serde_json::json;

use crate::audit::Event;
use crate::auth::{Action, Denied, Identity, Security};
use crate::clock;
use crate::ingest::{Ingest, IngestError, OtlpRequest};
use crate::keys;
use crate::net::PeerInfo;
use crate::storage::{QueryRequest, Storage, StorageError};

/// Largest accepted request body, compressed or not.
const MAX_BODY: usize = 8 << 20;
/// Largest accepted body after gzip decompression.
const MAX_DECODED: usize = 32 << 20;

const UI: &str = include_str!("ui.html");

pub struct App {
    pub ingest: Arc<Ingest>,
    pub storage: Arc<dyn Storage>,
    pub query_max_rows: usize,
    pub security: Arc<Security>,
    pub data_dir: PathBuf,
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(UI) }))
        .route("/healthz", get(healthz))
        .route("/v1/logs", post(post_otlp::<ExportLogsServiceRequest>))
        .route("/v1/traces", post(post_otlp::<ExportTraceServiceRequest>))
        .route(
            "/v1/metrics",
            post(post_otlp::<ExportMetricsServiceRequest>),
        )
        .route("/api/query", post(post_query))
        .route("/api/trace/{trace_id}", get(get_trace))
        .route("/api/keys", get(get_keys))
        .route("/api/audit", get(get_audit))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(app)
}

/// Authenticate and authorize; the `Err` is the response to send (SPEC-005 §5).
fn guard(
    app: &App,
    headers: &HeaderMap,
    peer: PeerInfo,
    action: Action,
) -> Result<Identity, Response> {
    app.security
        .check(presented_key(headers), peer.ip(), action)
        .map_err(denied_response)
}

fn denied_response(d: Denied) -> Response {
    match d {
        Denied::Unauthenticated => {
            error_response(StatusCode::UNAUTHORIZED, "missing or invalid API key")
        }
        Denied::Forbidden => error_response(
            StatusCode::FORBIDDEN,
            "this key's role does not allow that request",
        ),
        Denied::RateLimited => {
            let mut r = error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed attempts, retry later",
            );
            r.headers_mut()
                .insert(header::RETRY_AFTER, "60".parse().expect("static header"));
            r
        }
        Denied::AuditDown => audit_down(),
    }
}

fn audit_down() -> Response {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "the audit log is not writable, so this request was refused (SPEC-005 section 23)",
    )
}

/// Write an audit event before acting; the caller refuses with 503 on `Err`.
fn audited(
    app: &App,
    who: &Identity,
    peer: PeerInfo,
    event: &str,
    detail: &str,
) -> Result<(), Response> {
    app.security
        .audit
        .record(&Event {
            event,
            key: &who.name,
            peer: &peer.ip().map_or_else(|| "-".to_string(), |p| p.to_string()),
            outcome: "ok",
            detail,
        })
        .map_err(|_| audit_down())
}

async fn healthz(State(app): State<Arc<App>>) -> String {
    let audit = &app.security.audit;
    if audit.is_healthy() {
        "ok".into()
    } else {
        format!(
            "ok, but the audit log is not writable ({} failed writes); queries and key management are refused, ingest continues",
            audit.failures()
        )
    }
}

fn presented_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-api-key")
        .or_else(|| headers.get(header::AUTHORIZATION))
        .and_then(|v| v.to_str().ok())
        .map(|v| v.strip_prefix("Bearer ").unwrap_or(v))
}

fn error_response(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn ingest_error(e: IngestError) -> Response {
    match e {
        IngestError::Backpressure => {
            let mut r = error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "ingest is saturated, retry later",
            );
            r.headers_mut()
                .insert(header::RETRY_AFTER, "1".parse().expect("static header"));
            r
        }
        IngestError::TooLarge => error_response(StatusCode::PAYLOAD_TOO_LARGE, "request too large"),
        IngestError::Malformed(m) => error_response(StatusCode::BAD_REQUEST, &m),
    }
}

fn gunzip(data: &[u8]) -> Result<Vec<u8>, IngestError> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take(MAX_DECODED as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| IngestError::Malformed(format!("invalid gzip body: {e}")))?;
    if out.len() > MAX_DECODED {
        return Err(IngestError::TooLarge);
    }
    Ok(out)
}

#[derive(PartialEq)]
enum Format {
    Protobuf,
    Json,
}

async fn post_otlp<R: OtlpRequest>(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<PeerInfo>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let who = match guard(&app, &headers, peer, Action::Ingest) {
        Ok(who) => who,
        Err(r) => return r,
    };
    // Every OTLP export response is an empty message: zero bytes in protobuf.
    match handle_otlp::<R>(&app, &headers, body) {
        Ok((Format::Protobuf, n)) => {
            app.security.audit.note_ingest(&who.name, n);
            (
                [(header::CONTENT_TYPE, "application/x-protobuf")],
                Vec::<u8>::new(),
            )
                .into_response()
        }
        Ok((Format::Json, n)) => {
            app.security.audit.note_ingest(&who.name, n);
            ([(header::CONTENT_TYPE, "application/json")], "{}").into_response()
        }
        Err(e) => ingest_error(e),
    }
}

fn handle_otlp<R: OtlpRequest>(
    app: &App,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<(Format, usize), IngestError> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let format = match content_type.as_str() {
        "application/x-protobuf" => Format::Protobuf,
        "application/json" => Format::Json,
        other => {
            return Err(IngestError::Malformed(format!(
            "unsupported content-type '{other}' (use application/x-protobuf or application/json)"
        )))
        }
    };

    let mut reservation = app.ingest.reserve(body.len())?;
    let encoding = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase());
    let payload: Bytes = match encoding.as_deref() {
        None | Some("") | Some("identity") => body,
        Some("gzip") => {
            let out = gunzip(&body)?;
            reservation.merge(app.ingest.reserve(out.len())?);
            Bytes::from(out)
        }
        Some(other) => {
            return Err(IngestError::Malformed(format!(
                "unsupported content-encoding '{other}' (only gzip)"
            )))
        }
    };

    let req = match format {
        Format::Protobuf => R::decode(payload)
            .map_err(|e| IngestError::Malformed(format!("invalid OTLP protobuf: {e}")))?,
        Format::Json => serde_json::from_slice::<R>(&payload)
            .map_err(|e| IngestError::Malformed(format!("invalid OTLP JSON: {e}")))?,
    };
    let n = app.ingest.submit(req, reservation)?;
    Ok((format, n))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct QueryBody {
    sql: String,
    /// Unix nanoseconds, inclusive. Omitted means unbounded.
    from: Option<i64>,
    to: Option<i64>,
    /// Simple filter: body contains this text.
    contains: Option<String>,
    limit: Option<usize>,
    offset: usize,
}

async fn post_query(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<PeerInfo>,
    headers: HeaderMap,
    Json(body): Json<QueryBody>,
) -> Response {
    let who = match guard(&app, &headers, peer, Action::Query) {
        Ok(who) => who,
        Err(r) => return r,
    };
    if let Err(r) = audited(&app, &who, peer, "query", &body.sql) {
        return r;
    }
    let req = QueryRequest {
        sql: body.sql,
        from_unix_nanos: body.from,
        to_unix_nanos: body.to,
        contains: body.contains.filter(|c| !c.is_empty()),
        limit: body
            .limit
            .unwrap_or(app.query_max_rows)
            .clamp(1, app.query_max_rows),
        offset: body.offset,
    };
    match app.storage.query(&req).await {
        Ok(res) => {
            Json(json!({ "rows": res.rows, "next_offset": res.next_offset })).into_response()
        }
        Err(e) => storage_error(e),
    }
}

fn storage_error(e: StorageError) -> Response {
    match e {
        StorageError::MemoryLimit(m) => error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("query exceeded its memory limit and was cancelled: {m}"),
        ),
        StorageError::Query(m) => error_response(StatusCode::BAD_REQUEST, &m),
        e => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// Every span of a trace plus the logs that carry its id (SPEC-003 §7).
async fn get_trace(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<PeerInfo>,
    headers: HeaderMap,
    Path(trace_id): Path<String>,
) -> Response {
    let who = match guard(&app, &headers, peer, Action::Query) {
        Ok(who) => who,
        Err(r) => return r,
    };
    let trace_id = trace_id.to_ascii_lowercase();
    // Only hex ever reaches the SQL text below.
    if trace_id.len() != 32 || !trace_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "trace id must be 32 hex characters",
        );
    }
    if let Err(r) = audited(&app, &who, peer, "query", &format!("trace {trace_id}")) {
        return r;
    }
    let run = |table: &str| {
        let req = QueryRequest {
            sql: format!("SELECT * FROM {table} WHERE trace_id = '{trace_id}' ORDER BY timestamp"),
            limit: app.query_max_rows,
            ..Default::default()
        };
        let storage = app.storage.clone();
        async move { storage.query(&req).await }
    };
    let (spans, logs) = (run("spans").await, run("logs").await);
    match (spans, logs) {
        (Ok(spans), Ok(logs)) => {
            Json(json!({ "trace_id": trace_id, "spans": spans.rows, "logs": logs.rows }))
                .into_response()
        }
        (Err(e), _) | (_, Err(e)) => storage_error(e),
    }
}

/// Stored keys, never secrets (SPEC-005 §12).
async fn get_keys(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<PeerInfo>,
    headers: HeaderMap,
) -> Response {
    let who = match guard(&app, &headers, peer, Action::ManageKeys) {
        Ok(who) => who,
        Err(r) => return r,
    };
    if let Err(r) = audited(&app, &who, peer, "keys_listed", "") {
        return r;
    }
    match keys::load(&app.data_dir) {
        Ok(list) => {
            let ts = |ms: Option<u64>| ms.map(clock::rfc3339);
            let keys: Vec<_> = list
                .iter()
                .map(|k| {
                    json!({
                        "name": k.name,
                        "role": k.role,
                        "created": clock::rfc3339(k.created),
                        "expires": ts(k.expires),
                        "revoked": ts(k.revoked),
                    })
                })
                .collect();
            Json(json!({ "keys": keys })).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[derive(Deserialize)]
struct AuditParams {
    /// RFC 3339 UTC text, e.g. `2026-01-31T00:00:00Z`; compared as text.
    since: Option<String>,
    limit: Option<usize>,
}

async fn get_audit(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<PeerInfo>,
    headers: HeaderMap,
    Query(params): Query<AuditParams>,
) -> Response {
    let who = match guard(&app, &headers, peer, Action::ReadAudit) {
        Ok(who) => who,
        Err(r) => return r,
    };
    if let Err(r) = audited(&app, &who, peer, "audit_read", "") {
        return r;
    }
    let limit = params.limit.unwrap_or(100).clamp(1, 1000);
    match app.security.audit.recent(params.since.as_deref(), limit) {
        Ok(events) => Json(json!({ "events": events })).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

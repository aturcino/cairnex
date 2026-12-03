//! HTTP surface: OTLP/HTTP logs (SPEC-001 §2), query API (SPEC-002 §5), UI.

use std::io::Read;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use prost::Message;
use serde::Deserialize;
use serde_json::json;

use crate::ingest::{Ingest, IngestError};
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
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(UI) }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/logs", post(post_logs))
        .route("/api/query", post(post_query))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(app)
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
        IngestError::Unauthorized => {
            error_response(StatusCode::UNAUTHORIZED, "missing or invalid API key")
        }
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

async fn post_logs(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    match handle_logs(&app, &headers, body) {
        Ok(Format::Protobuf) => (
            [(header::CONTENT_TYPE, "application/x-protobuf")],
            ExportLogsServiceResponse {
                partial_success: None,
            }
            .encode_to_vec(),
        )
            .into_response(),
        Ok(Format::Json) => ([(header::CONTENT_TYPE, "application/json")], "{}").into_response(),
        Err(e) => ingest_error(e),
    }
}

fn handle_logs(app: &App, headers: &HeaderMap, body: Bytes) -> Result<Format, IngestError> {
    app.ingest.authorize(presented_key(headers))?;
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
        Format::Protobuf => ExportLogsServiceRequest::decode(payload)
            .map_err(|e| IngestError::Malformed(format!("invalid OTLP protobuf: {e}")))?,
        Format::Json => serde_json::from_slice::<ExportLogsServiceRequest>(&payload)
            .map_err(|e| IngestError::Malformed(format!("invalid OTLP JSON: {e}")))?,
    };
    app.ingest.submit(req, reservation)?;
    Ok(format)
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
    headers: HeaderMap,
    Json(body): Json<QueryBody>,
) -> Response {
    if let Err(e) = app.ingest.authorize(presented_key(&headers)) {
        return ingest_error(e);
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
        Err(StorageError::MemoryLimit(m)) => error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("query exceeded its memory limit and was cancelled: {m}"),
        ),
        Err(StorageError::Query(m)) => error_response(StatusCode::BAD_REQUEST, &m),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

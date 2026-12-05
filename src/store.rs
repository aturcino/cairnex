//! Parquet + DataFusion storage engine (SPEC-002 option A, SPEC-003).
//!
//! Each signal (logs, spans, metrics) has its own directory under the data
//! directory with:
//! - `wal-<gen>.log`: JSON lines, one record each; protects the in-memory buffer.
//! - `segments/seg-<min_ts>-<max_ts>-<gen>.parquet`: immutable segments. A
//!   segment's `<gen>` is the WAL generation it was built from, so WAL files
//!   with a generation <= a segment's are stale and are dropped on startup.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use datafusion::arrow::datatypes::SchemaRef;
use datafusion::arrow::json::ArrayWriter;
use datafusion::datasource::MemTable;
use datafusion::error::DataFusionError;
use datafusion::execution::context::SQLOptions;
use datafusion::execution::disk_manager::{DiskManagerBuilder, DiskManagerMode};
use datafusion::execution::runtime_env::RuntimeEnvBuilder;
use datafusion::logical_expr::{col, lit, Expr};
use datafusion::parquet::arrow::ArrowWriter;
use datafusion::parquet::basic::{Compression, ZstdLevel};
use datafusion::parquet::file::properties::WriterProperties;
use datafusion::prelude::{ParquetReadOptions, SessionConfig, SessionContext};
use datafusion::scalar::ScalarValue;

use crate::records::Record;
use crate::storage::{
    Batch, BoxFuture, LogRecord, MetricPoint, QueryRequest, QueryResult, SpanRecord, Storage,
    StorageError,
};

const DEFAULT_SQL: &str = "SELECT * FROM logs ORDER BY timestamp DESC";

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub data_dir: PathBuf,
    /// Roll a signal's buffer into a segment after this many records...
    pub segment_rows: usize,
    /// ...or after this long.
    pub segment_interval: Duration,
    /// Per-query memory limit in bytes (SPEC-002 §6).
    pub query_memory_bytes: usize,
    /// Stop accepting data once all segments + WALs reach this size.
    pub max_disk_bytes: u64,
}

#[derive(Debug, Clone)]
struct Segment {
    path: PathBuf,
    min_ts: i64,
    max_ts: i64,
    bytes: u64,
}

struct Inner<R> {
    buffer: Vec<R>,
    buffer_started: Option<Instant>,
    wal: File,
    wal_gen: u64,
    wal_bytes: u64,
    wal_unsynced: bool,
    segments: Vec<Segment>,
}

/// What a query needs from one signal: unflushed records and segment files.
struct Snapshot<R> {
    buffered: Vec<R>,
    paths: Vec<String>,
}

/// Storage for one signal.
struct SignalStore<R: Record> {
    dir: PathBuf,
    segment_rows: usize,
    segment_interval: Duration,
    inner: Mutex<Inner<R>>,
    /// Set when a write or segment roll failed; ingest backs off.
    failed: AtomicBool,
}

fn io<E: std::fmt::Display>(e: E) -> StorageError {
    StorageError::Io(e.to_string())
}

fn wal_path(dir: &Path, gen: u64) -> PathBuf {
    dir.join(format!("wal-{gen:08}.log"))
}

fn open_append(path: &Path) -> Result<File, StorageError> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(io)
}

fn parse_gen(name: &str, prefix: &str, suffix: &str) -> Option<u64> {
    name.strip_prefix(prefix)?
        .strip_suffix(suffix)?
        .parse()
        .ok()
}

fn parse_segment(path: PathBuf, bytes: u64) -> Option<(u64, Segment)> {
    let name = path.file_name()?.to_str()?.to_owned();
    let rest = name.strip_prefix("seg-")?.strip_suffix(".parquet")?;
    let mut it = rest.split('-');
    let min_ts = it.next()?.parse().ok()?;
    let max_ts = it.next()?.parse().ok()?;
    let gen = it.next()?.parse().ok()?;
    Some((
        gen,
        Segment {
            path,
            min_ts,
            max_ts,
            bytes,
        },
    ))
}

impl<R: Record> SignalStore<R> {
    fn open(dir: PathBuf, cfg: &StoreConfig) -> Result<Self, StorageError> {
        let seg_dir = dir.join("segments");
        fs::create_dir_all(&seg_dir).map_err(io)?;

        // Segments: drop half-written temp files, index the rest.
        let mut segments = Vec::new();
        let mut max_seg_gen: Option<u64> = None;
        for entry in fs::read_dir(&seg_dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }
            let bytes = entry.metadata().map_err(io)?.len();
            if let Some((gen, seg)) = parse_segment(path, bytes) {
                max_seg_gen = max_seg_gen.max(Some(gen));
                segments.push(seg);
            }
        }
        segments.sort_by_key(|s| s.min_ts);

        // WAL: drop files already covered by a segment, replay the rest.
        let mut wals = Vec::new();
        for entry in fs::read_dir(&dir).map_err(io)? {
            let entry = entry.map_err(io)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(gen) = parse_gen(&name, "wal-", ".log") {
                if max_seg_gen.is_some_and(|m| gen <= m) {
                    let _ = fs::remove_file(entry.path());
                } else {
                    wals.push(gen);
                }
            }
        }
        wals.sort_unstable();
        let mut buffer: Vec<R> = Vec::new();
        for gen in &wals {
            let file = File::open(wal_path(&dir, *gen)).map_err(io)?;
            for line in BufReader::new(file).lines() {
                // A torn last line from a crash ends the replay of that file.
                let Ok(line) = line else { break };
                let Ok(rec) = serde_json::from_str::<R>(&line) else {
                    break;
                };
                buffer.push(rec);
            }
        }
        let wal_gen = wals
            .last()
            .copied()
            .unwrap_or(max_seg_gen.map_or(0, |m| m + 1));
        let path = wal_path(&dir, wal_gen);
        let wal = open_append(&path)?;
        let wal_bytes = fs::metadata(&path).map_err(io)?.len();

        Ok(Self {
            dir,
            segment_rows: cfg.segment_rows,
            segment_interval: cfg.segment_interval,
            inner: Mutex::new(Inner {
                buffer_started: (!buffer.is_empty()).then(Instant::now),
                buffer,
                wal,
                wal_gen,
                wal_bytes,
                wal_unsynced: false,
                segments,
            }),
            failed: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<R>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn used_bytes(&self) -> u64 {
        let inner = self.lock();
        inner.segments.iter().map(|s| s.bytes).sum::<u64>() + inner.wal_bytes
    }

    fn write(&self, batch: Vec<R>) -> Result<(), StorageError> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut lines = String::new();
        for rec in &batch {
            lines.push_str(&serde_json::to_string(rec).map_err(io)?);
            lines.push('\n');
        }
        let mut inner = self.lock();
        // Straight to the OS (no userspace buffer) so a process crash keeps it.
        inner.wal.write_all(lines.as_bytes()).map_err(io)?;
        inner.wal_bytes += lines.len() as u64;
        inner.wal_unsynced = true;
        if inner.buffer.is_empty() {
            inner.buffer_started = Some(Instant::now());
        }
        inner.buffer.extend(batch);
        if inner.buffer.len() >= self.segment_rows {
            if let Err(e) = self.roll(&mut inner) {
                // Keep the data (it is in the WAL) but stop taking more.
                self.failed.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Turn the in-memory buffer into an immutable segment and start a new WAL.
    fn roll(&self, inner: &mut Inner<R>) -> Result<(), StorageError> {
        if inner.buffer.is_empty() {
            return Ok(());
        }
        let gen = inner.wal_gen;
        // New writes go to the next WAL generation from here on.
        let next = open_append(&wal_path(&self.dir, gen + 1))?;
        inner.wal.sync_data().map_err(io)?;
        inner.wal = next;
        inner.wal_gen = gen + 1;
        inner.wal_bytes = 0;
        inner.wal_unsynced = false;

        let stamps = || inner.buffer.iter().map(|r| r.timestamp());
        let min_ts = stamps().min().unwrap_or(0).max(0);
        let max_ts = stamps().max().unwrap_or(0).max(0);
        let name = format!("seg-{min_ts:020}-{max_ts:020}-{gen:08}.parquet");
        let seg_dir = self.dir.join("segments");
        let tmp = seg_dir.join(format!("{name}.tmp"));
        let final_path = seg_dir.join(&name);

        let batch = R::to_batch(&inner.buffer)?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .build();
        {
            let file = File::create(&tmp).map_err(io)?;
            let mut w = ArrowWriter::try_new(file, R::schema(), Some(props)).map_err(io)?;
            w.write(&batch).map_err(io)?;
            let file = w.into_inner().map_err(io)?;
            file.sync_all().map_err(io)?;
        }
        fs::rename(&tmp, &final_path).map_err(io)?;
        let bytes = fs::metadata(&final_path).map_err(io)?.len();
        inner.segments.push(Segment {
            path: final_path,
            min_ts,
            max_ts,
            bytes,
        });
        inner.buffer.clear();
        inner.buffer.shrink_to_fit();
        inner.buffer_started = None;

        // The segment now covers every WAL file up to and including `gen`.
        if let Ok(rd) = fs::read_dir(&self.dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if parse_gen(&name, "wal-", ".log").is_some_and(|g| g <= gen) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    }

    fn tick(&self) {
        let mut inner = self.lock();
        if inner.wal_unsynced {
            let _ = inner.wal.sync_data();
            inner.wal_unsynced = false;
        }
        let due = inner
            .buffer_started
            .is_some_and(|t| t.elapsed() >= self.segment_interval);
        if due {
            if let Err(e) = self.roll(&mut inner) {
                eprintln!("cairnex: {} segment write failed: {e}", R::NAME);
            }
        }
    }

    fn flush(&self) -> Result<(), StorageError> {
        let mut inner = self.lock();
        let _ = inner.wal.sync_data();
        self.roll(&mut inner)
    }

    fn expire_before(&self, cutoff: i64) -> u64 {
        let mut inner = self.lock();
        let mut removed = 0;
        inner.segments.retain(|s| {
            if s.max_ts < cutoff {
                let _ = fs::remove_file(&s.path);
                removed += 1;
                false
            } else {
                true
            }
        });
        removed
    }

    fn snapshot(&self, from: i64, to: i64) -> Snapshot<R> {
        let inner = self.lock();
        let paths = inner
            .segments
            .iter()
            .filter(|s| s.max_ts >= from && s.min_ts <= to)
            .map(|s| s.path.to_string_lossy().into_owned())
            .collect();
        Snapshot {
            buffered: inner.buffer.clone(),
            paths,
        }
    }
}

/// File-backed storage for all three signals.
pub struct FileStorage {
    cfg: StoreConfig,
    logs: SignalStore<LogRecord>,
    spans: SignalStore<SpanRecord>,
    metrics: SignalStore<MetricPoint>,
    over_cap: AtomicBool,
}

/// Iteration 1 kept logs directly in the data directory; move them under `logs/`.
fn migrate_legacy_logs(root: &Path) -> Result<(), StorageError> {
    let logs = root.join("logs");
    if logs.exists() || !root.join("segments").exists() {
        return Ok(());
    }
    fs::create_dir_all(&logs).map_err(io)?;
    fs::rename(root.join("segments"), logs.join("segments")).map_err(io)?;
    for entry in fs::read_dir(root).map_err(io)?.flatten() {
        let name = entry.file_name();
        if parse_gen(&name.to_string_lossy(), "wal-", ".log").is_some() {
            fs::rename(entry.path(), logs.join(name)).map_err(io)?;
        }
    }
    Ok(())
}

impl FileStorage {
    pub fn open(cfg: StoreConfig) -> Result<Arc<Self>, StorageError> {
        fs::create_dir_all(&cfg.data_dir).map_err(io)?;
        migrate_legacy_logs(&cfg.data_dir)?;
        let dir = |name: &str| cfg.data_dir.join(name);
        let store = Arc::new(Self {
            logs: SignalStore::open(dir(LogRecord::NAME), &cfg)?,
            spans: SignalStore::open(dir(SpanRecord::NAME), &cfg)?,
            metrics: SignalStore::open(dir(MetricPoint::NAME), &cfg)?,
            over_cap: AtomicBool::new(false),
            cfg,
        });
        store.tick();
        Ok(store)
    }

    fn refresh_full(&self) {
        let used = self.logs.used_bytes() + self.spans.used_bytes() + self.metrics.used_bytes();
        self.over_cap
            .store(used >= self.cfg.max_disk_bytes, Ordering::Relaxed);
    }

    async fn run_query(&self, req: &QueryRequest) -> Result<QueryResult, StorageError> {
        let from = req.from_unix_nanos.unwrap_or(i64::MIN);
        let to = req.to_unix_nanos.unwrap_or(i64::MAX);
        let logs = self.logs.snapshot(from, to);
        let spans = self.spans.snapshot(from, to);
        let metrics = self.metrics.snapshot(from, to);

        let runtime = RuntimeEnvBuilder::new()
            .with_memory_limit(self.cfg.query_memory_bytes, 1.0)
            .with_disk_manager_builder(
                DiskManagerBuilder::default().with_mode(DiskManagerMode::Disabled),
            )
            .build_arc()
            .map_err(query_err)?;
        let config = SessionConfig::new()
            .with_target_partitions(2)
            .with_information_schema(false);
        let ctx = SessionContext::new_with_config_rt(config, runtime);

        // Simple filter: body contains text (logs only, SPEC-003 §8).
        let contains = req
            .contains
            .as_ref()
            .map(|text| datafusion::functions::expr_fn::contains(col("body"), lit(text.clone())));
        register::<LogRecord>(&ctx, logs, req, contains).await?;
        register::<SpanRecord>(&ctx, spans, req, None).await?;
        register::<MetricPoint>(&ctx, metrics, req, None).await?;

        // Read-only: no DDL, no DML, no statements such as SET or COPY (SPEC-002 §8).
        let opts = SQLOptions::new()
            .with_allow_ddl(false)
            .with_allow_dml(false)
            .with_allow_statements(false);
        let sql = if req.sql.trim().is_empty() {
            DEFAULT_SQL
        } else {
            req.sql.as_str()
        };
        let result = ctx
            .sql_with_options(sql, opts)
            .await
            .map_err(query_err)?
            .limit(req.offset, Some(req.limit + 1))
            .map_err(query_err)?;
        let batches = result.collect().await.map_err(query_err)?;

        let mut writer = ArrayWriter::new(Vec::new());
        for b in &batches {
            writer.write(b).map_err(io)?;
        }
        writer.finish().map_err(io)?;
        let bytes = writer.into_inner();
        let mut rows: Vec<serde_json::Value> = if bytes.is_empty() {
            Vec::new()
        } else {
            serde_json::from_slice(&bytes).map_err(io)?
        };
        let next_offset = (rows.len() > req.limit).then_some(req.offset + req.limit);
        rows.truncate(req.limit);
        Ok(QueryResult { rows, next_offset })
    }
}

/// Register `R::NAME` as a table: segments plus unflushed records, limited to
/// the request's time range.
async fn register<R: Record>(
    ctx: &SessionContext,
    snap: Snapshot<R>,
    req: &QueryRequest,
    extra_filter: Option<Expr>,
) -> Result<(), StorageError> {
    let schema: SchemaRef = R::schema();
    let mem = MemTable::try_new(schema.clone(), vec![vec![R::to_batch(&snap.buffered)?]])
        .map_err(query_err)?;
    let mut df = ctx.read_table(Arc::new(mem)).map_err(query_err)?;
    if !snap.paths.is_empty() {
        let disk = ctx
            .read_parquet(snap.paths, ParquetReadOptions::default().schema(&schema))
            .await
            .map_err(query_err)?;
        df = disk.union(df).map_err(query_err)?;
    }
    let utc = |n: i64| {
        lit(ScalarValue::TimestampNanosecond(
            Some(n),
            Some("UTC".into()),
        ))
    };
    if let Some(from) = req.from_unix_nanos {
        df = df
            .filter(col("timestamp").gt_eq(utc(from)))
            .map_err(query_err)?;
    }
    if let Some(to) = req.to_unix_nanos {
        df = df
            .filter(col("timestamp").lt_eq(utc(to)))
            .map_err(query_err)?;
    }
    if let Some(filter) = extra_filter {
        df = df.filter(filter).map_err(query_err)?;
    }
    ctx.register_table(R::NAME, df.into_view())
        .map_err(query_err)?;
    Ok(())
}

fn query_err(e: DataFusionError) -> StorageError {
    if matches!(e.find_root(), DataFusionError::ResourcesExhausted(_)) {
        StorageError::MemoryLimit(e.strip_backtrace())
    } else {
        StorageError::Query(e.strip_backtrace())
    }
}

impl Storage for FileStorage {
    fn write(&self, batch: Batch) -> Result<(), StorageError> {
        match batch {
            Batch::Logs(v) => self.logs.write(v),
            Batch::Spans(v) => self.spans.write(v),
            Batch::Metrics(v) => self.metrics.write(v),
        }
    }

    fn query<'a>(
        &'a self,
        req: &'a QueryRequest,
    ) -> BoxFuture<'a, Result<QueryResult, StorageError>> {
        Box::pin(self.run_query(req))
    }

    fn expire_before(&self, cutoff_unix_nanos: i64) -> Result<u64, StorageError> {
        let removed = self.logs.expire_before(cutoff_unix_nanos)
            + self.spans.expire_before(cutoff_unix_nanos)
            + self.metrics.expire_before(cutoff_unix_nanos);
        self.refresh_full();
        Ok(removed)
    }

    fn is_full(&self) -> bool {
        self.over_cap.load(Ordering::Relaxed)
            || self.logs.failed.load(Ordering::Relaxed)
            || self.spans.failed.load(Ordering::Relaxed)
            || self.metrics.failed.load(Ordering::Relaxed)
    }

    fn tick(&self) {
        self.logs.tick();
        self.spans.tick();
        self.metrics.tick();
        self.refresh_full();
    }

    fn flush(&self) -> Result<(), StorageError> {
        self.logs.flush()?;
        self.spans.flush()?;
        self.metrics.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_log_layout_is_moved_under_logs() {
        let root = std::env::temp_dir().join(format!("cairnex-migrate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("segments")).unwrap();
        fs::write(root.join("segments").join("seg-1-2-00000000.parquet"), b"x").unwrap();
        fs::write(root.join("wal-00000001.log"), b"").unwrap();

        migrate_legacy_logs(&root).unwrap();

        assert!(root.join("logs/segments/seg-1-2-00000000.parquet").exists());
        assert!(root.join("logs/wal-00000001.log").exists());
        assert!(!root.join("segments").exists());
        // Running again is a no-op.
        migrate_legacy_logs(&root).unwrap();
        let _ = fs::remove_dir_all(&root);
    }
}

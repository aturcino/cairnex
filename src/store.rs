//! Parquet + DataFusion storage engine (SPEC-002, option A).
//!
//! Layout inside the data directory:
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

use datafusion::arrow::array::{ArrayRef, RecordBatch, StringArray, TimestampNanosecondArray};
use datafusion::arrow::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use datafusion::arrow::json::ArrayWriter;
use datafusion::datasource::MemTable;
use datafusion::error::DataFusionError;
use datafusion::execution::context::SQLOptions;
use datafusion::execution::runtime_env::RuntimeEnvBuilder;
use datafusion::logical_expr::{col, lit};
use datafusion::parquet::arrow::ArrowWriter;
use datafusion::parquet::basic::{Compression, ZstdLevel};
use datafusion::parquet::file::properties::WriterProperties;
use datafusion::prelude::{ParquetReadOptions, SessionConfig, SessionContext};
use datafusion::scalar::ScalarValue;

use crate::storage::{BoxFuture, LogRecord, QueryRequest, QueryResult, Storage, StorageError};

const DEFAULT_SQL: &str = "SELECT * FROM logs ORDER BY timestamp DESC";

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub data_dir: PathBuf,
    /// Roll the buffer into a segment after this many records...
    pub segment_rows: usize,
    /// ...or after this long.
    pub segment_interval: Duration,
    /// Per-query memory limit in bytes (SPEC-002 §6).
    pub query_memory_bytes: usize,
    /// Stop accepting data once segments + WAL reach this size.
    pub max_disk_bytes: u64,
}

#[derive(Debug, Clone)]
struct Segment {
    path: PathBuf,
    min_ts: i64,
    max_ts: i64,
    bytes: u64,
}

struct Inner {
    buffer: Vec<LogRecord>,
    buffer_started: Option<Instant>,
    wal: File,
    wal_gen: u64,
    wal_bytes: u64,
    wal_unsynced: bool,
    segments: Vec<Segment>,
}

pub struct FileStorage {
    cfg: StoreConfig,
    inner: Mutex<Inner>,
    full: AtomicBool,
}

fn io<E: std::fmt::Display>(e: E) -> StorageError {
    StorageError::Io(e.to_string())
}

pub fn schema() -> SchemaRef {
    Arc::new(Schema::new(vec![
        Field::new(
            "timestamp",
            DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into())),
            false,
        ),
        Field::new("severity", DataType::Utf8, false),
        Field::new("body", DataType::Utf8, false),
        Field::new("trace_id", DataType::Utf8, true),
        Field::new("span_id", DataType::Utf8, true),
        // Attributes are stored as JSON objects in text columns for now.
        Field::new("resource_attrs", DataType::Utf8, false),
        Field::new("attrs", DataType::Utf8, false),
    ]))
}

fn attrs_json(attrs: &[(String, String)]) -> String {
    let map: serde_json::Map<String, serde_json::Value> = attrs
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    serde_json::Value::Object(map).to_string()
}

fn to_batch(records: &[LogRecord]) -> Result<RecordBatch, StorageError> {
    let ts = TimestampNanosecondArray::from(
        records
            .iter()
            .map(|r| r.timestamp_unix_nanos)
            .collect::<Vec<_>>(),
    )
    .with_timezone("UTC");
    let cols: Vec<ArrayRef> = vec![
        Arc::new(ts),
        Arc::new(StringArray::from_iter_values(
            records.iter().map(|r| r.severity.as_str()),
        )),
        Arc::new(StringArray::from_iter_values(
            records.iter().map(|r| r.body.as_str()),
        )),
        Arc::new(StringArray::from_iter(
            records.iter().map(|r| r.trace_id.as_deref()),
        )),
        Arc::new(StringArray::from_iter(
            records.iter().map(|r| r.span_id.as_deref()),
        )),
        Arc::new(StringArray::from_iter_values(
            records.iter().map(|r| attrs_json(&r.resource_attrs)),
        )),
        Arc::new(StringArray::from_iter_values(
            records.iter().map(|r| attrs_json(&r.attrs)),
        )),
    ];
    RecordBatch::try_new(schema(), cols).map_err(io)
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

impl FileStorage {
    pub fn open(cfg: StoreConfig) -> Result<Arc<Self>, StorageError> {
        let seg_dir = cfg.data_dir.join("segments");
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
        for entry in fs::read_dir(&cfg.data_dir).map_err(io)? {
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
        let mut buffer = Vec::new();
        for gen in &wals {
            let file = File::open(wal_path(&cfg.data_dir, *gen)).map_err(io)?;
            for line in BufReader::new(file).lines() {
                // A torn last line from a crash ends the replay of that file.
                let Ok(line) = line else { break };
                let Ok(rec) = serde_json::from_str::<LogRecord>(&line) else {
                    break;
                };
                buffer.push(rec);
            }
        }
        let wal_gen = wals
            .last()
            .copied()
            .unwrap_or(max_seg_gen.map_or(0, |m| m + 1));
        let path = wal_path(&cfg.data_dir, wal_gen);
        let wal = open_append(&path)?;
        let wal_bytes = fs::metadata(&path).map_err(io)?.len();

        let store = Arc::new(Self {
            cfg,
            inner: Mutex::new(Inner {
                buffer_started: (!buffer.is_empty()).then(Instant::now),
                buffer,
                wal,
                wal_gen,
                wal_bytes,
                wal_unsynced: false,
                segments,
            }),
            full: AtomicBool::new(false),
        });
        store.tick();
        Ok(store)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn refresh_full(&self, inner: &Inner) {
        let used: u64 = inner.segments.iter().map(|s| s.bytes).sum::<u64>() + inner.wal_bytes;
        self.full
            .store(used >= self.cfg.max_disk_bytes, Ordering::Relaxed);
    }

    /// Turn the in-memory buffer into an immutable segment and start a new WAL.
    fn roll(&self, inner: &mut Inner) -> Result<(), StorageError> {
        if inner.buffer.is_empty() {
            return Ok(());
        }
        let gen = inner.wal_gen;
        // New writes go to the next WAL generation from here on.
        let next = open_append(&wal_path(&self.cfg.data_dir, gen + 1))?;
        inner.wal.sync_data().map_err(io)?;
        inner.wal = next;
        inner.wal_gen = gen + 1;
        inner.wal_bytes = 0;
        inner.wal_unsynced = false;

        let ts = |f: fn(i64, i64) -> i64, init: i64| {
            inner
                .buffer
                .iter()
                .map(|r| r.timestamp_unix_nanos)
                .fold(init, f)
                .max(0)
        };
        let min_ts = ts(i64::min, i64::MAX);
        let max_ts = ts(i64::max, i64::MIN);
        let name = format!("seg-{min_ts:020}-{max_ts:020}-{gen:08}.parquet");
        let seg_dir = self.cfg.data_dir.join("segments");
        let tmp = seg_dir.join(format!("{name}.tmp"));
        let final_path = seg_dir.join(&name);

        let batch = to_batch(&inner.buffer)?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .build();
        {
            let file = File::create(&tmp).map_err(io)?;
            let mut w = ArrowWriter::try_new(file, schema(), Some(props)).map_err(io)?;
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
        if let Ok(rd) = fs::read_dir(&self.cfg.data_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if parse_gen(&name, "wal-", ".log").is_some_and(|g| g <= gen) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        Ok(())
    }

    async fn run_query(&self, req: &QueryRequest) -> Result<QueryResult, StorageError> {
        let (buffered, paths) = {
            let inner = self.lock();
            let from = req.from_unix_nanos.unwrap_or(i64::MIN);
            let to = req.to_unix_nanos.unwrap_or(i64::MAX);
            let paths: Vec<String> = inner
                .segments
                .iter()
                .filter(|s| s.max_ts >= from && s.min_ts <= to)
                .map(|s| s.path.to_string_lossy().into_owned())
                .collect();
            (inner.buffer.clone(), paths)
        };

        let runtime = RuntimeEnvBuilder::new()
            .with_memory_limit(self.cfg.query_memory_bytes, 1.0)
            .with_disk_manager_builder(
                datafusion::execution::disk_manager::DiskManagerBuilder::default()
                    .with_mode(datafusion::execution::disk_manager::DiskManagerMode::Disabled),
            )
            .build_arc()
            .map_err(query_err)?;
        let config = SessionConfig::new()
            .with_target_partitions(2)
            .with_information_schema(false);
        let ctx = SessionContext::new_with_config_rt(config, runtime);

        let schema = schema();
        let mem = MemTable::try_new(schema.clone(), vec![vec![to_batch(&buffered)?]])
            .map_err(query_err)?;
        let mut df = ctx.read_table(Arc::new(mem)).map_err(query_err)?;
        if !paths.is_empty() {
            let disk = ctx
                .read_parquet(paths, ParquetReadOptions::default().schema(&schema))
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
        if let Some(text) = &req.contains {
            df = df
                .filter(datafusion::functions::expr_fn::contains(
                    col("body"),
                    lit(text.clone()),
                ))
                .map_err(query_err)?;
        }
        ctx.register_table("logs", df.into_view())
            .map_err(query_err)?;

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

fn query_err(e: DataFusionError) -> StorageError {
    if matches!(e.find_root(), DataFusionError::ResourcesExhausted(_)) {
        StorageError::MemoryLimit(e.strip_backtrace())
    } else {
        StorageError::Query(e.strip_backtrace())
    }
}

impl Storage for FileStorage {
    fn write(&self, batch: Vec<LogRecord>) -> Result<(), StorageError> {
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
        if inner.buffer.len() >= self.cfg.segment_rows {
            if let Err(e) = self.roll(&mut inner) {
                // Keep the data (it is in the WAL) but stop taking more.
                self.full.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
        Ok(())
    }

    fn query<'a>(
        &'a self,
        req: &'a QueryRequest,
    ) -> BoxFuture<'a, Result<QueryResult, StorageError>> {
        Box::pin(self.run_query(req))
    }

    fn expire_before(&self, cutoff_unix_nanos: i64) -> Result<u64, StorageError> {
        let mut inner = self.lock();
        let mut removed = 0;
        inner.segments.retain(|s| {
            if s.max_ts < cutoff_unix_nanos {
                let _ = fs::remove_file(&s.path);
                removed += 1;
                false
            } else {
                true
            }
        });
        self.refresh_full(&inner);
        Ok(removed)
    }

    fn is_full(&self) -> bool {
        self.full.load(Ordering::Relaxed)
    }

    fn tick(&self) {
        let mut inner = self.lock();
        if inner.wal_unsynced {
            let _ = inner.wal.sync_data();
            inner.wal_unsynced = false;
        }
        let due = inner
            .buffer_started
            .is_some_and(|t| t.elapsed() >= self.cfg.segment_interval);
        if due {
            if let Err(e) = self.roll(&mut inner) {
                eprintln!("cairnex: segment write failed: {e}");
            }
        }
        self.refresh_full(&inner);
    }

    fn flush(&self) -> Result<(), StorageError> {
        let mut inner = self.lock();
        let _ = inner.wal.sync_data();
        self.roll(&mut inner)
    }
}

//! Append-only, hash-chained audit log (SPEC-005 §19-§24).
//!
//! One JSON object per line in `<data-dir>/audit/audit-YYYY-MM-DD.jsonl`. Each
//! line carries `prev`, the SHA-256 of the previous line's exact text, so an
//! edit or removal in the middle of the log breaks the chain.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::{clock, keys};

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Longest `detail` kept; a huge SQL text must not make a huge line.
const MAX_DETAIL: usize = 2048;
/// How much of a file's end is read to find its last line.
const TAIL_BYTES: u64 = 16 * 1024;

pub struct Event<'a> {
    pub event: &'a str,
    pub key: &'a str,
    pub peer: &'a str,
    pub outcome: &'a str,
    pub detail: &'a str,
}

pub struct Audit {
    dir: PathBuf,
    write_lock: Mutex<()>,
    ingest: Mutex<HashMap<String, (u64, u64)>>,
    failures: AtomicU64,
    healthy: AtomicBool,
}

impl Audit {
    /// `data_dir/audit`. Never fails: an unwritable directory shows up as
    /// failed writes, which fail closed (SPEC-005 §23).
    pub fn open(data_dir: &Path) -> Arc<Audit> {
        let dir = data_dir.join("audit");
        let _ = std::fs::create_dir_all(&dir);
        Arc::new(Audit {
            dir,
            write_lock: Mutex::new(()),
            ingest: Mutex::new(HashMap::new()),
            failures: AtomicU64::new(0),
            healthy: AtomicBool::new(true),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Append one event. An error means the event is NOT on disk.
    pub fn record(&self, ev: &Event) -> Result<(), String> {
        let result = self.append(ev);
        match &result {
            Ok(()) => self.healthy.store(true, Ordering::Relaxed),
            Err(e) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                self.healthy.store(false, Ordering::Relaxed);
                eprintln!("cairnex: audit log write failed: {e}");
            }
        }
        result
    }

    /// Record, ignoring the outcome (the failure is still counted).
    pub fn note(&self, ev: &Event) {
        let _ = self.record(ev);
    }

    fn append(&self, ev: &Event) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let now = clock::now_ms();
        let prev = self.last_hash()?;
        let detail: String = ev.detail.chars().take(MAX_DETAIL).collect();
        let line = json!({
            "ts": clock::rfc3339(now),
            "event": ev.event,
            "key": ev.key,
            "peer": ev.peer,
            "outcome": ev.outcome,
            "detail": detail,
            "prev": prev,
        })
        .to_string();
        let path = self.dir.join(format!("audit-{}.jsonl", clock::date(now)));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        f.write_all(format!("{line}\n").as_bytes())
            .map_err(|e| e.to_string())
    }

    /// Hash of the newest line on disk (read fresh so the CLI and the server
    /// can both append to one chain).
    fn last_hash(&self) -> Result<String, String> {
        for file in self.files()?.iter().rev() {
            if let Some(line) = last_line(file).map_err(|e| e.to_string())? {
                return Ok(keys::hex(&keys::sha256(line.as_bytes())));
            }
        }
        Ok(GENESIS.into())
    }

    /// Audit files, oldest first.
    fn files(&self) -> Result<Vec<PathBuf>, String> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .filter(|p| file_day(p).is_some())
            .collect();
        files.sort();
        Ok(files)
    }

    /// Count a successful ingest request (SPEC-005 §21).
    pub fn note_ingest(&self, key: &str, records: usize) {
        let mut map = self.ingest.lock().unwrap_or_else(|e| e.into_inner());
        let e = map.entry(key.to_string()).or_default();
        e.0 += 1;
        e.1 += records as u64;
    }

    /// Write one summary event per key since the last flush.
    pub fn flush_ingest(&self) {
        let drained: Vec<_> = {
            let mut map = self.ingest.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().collect()
        };
        for (key, (requests, records)) in drained {
            self.note(&Event {
                event: "ingest_summary",
                key: &key,
                peer: "-",
                outcome: "ok",
                detail: &format!("requests={requests} records={records}"),
            });
        }
    }

    /// Writes that failed since start (shown on `/healthz`).
    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    pub fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Relaxed)
    }

    /// Events with `ts >= since` (RFC 3339 UTC text), newest `limit`, oldest first.
    pub fn recent(&self, since: Option<&str>, limit: usize) -> Result<Vec<Value>, String> {
        let mut out: Vec<Value> = Vec::new();
        for file in self.files()?.iter().rev() {
            let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
            let mut chunk: Vec<Value> = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|v| match (since, v["ts"].as_str()) {
                    (Some(s), Some(ts)) => ts >= s,
                    _ => true,
                })
                .collect();
            chunk.extend(out);
            out = chunk;
            if out.len() >= limit {
                break;
            }
        }
        let skip = out.len().saturating_sub(limit);
        Ok(out.split_off(skip))
    }

    /// Delete audit files past `retention`, then the oldest files while the
    /// directory is over `cap_bytes`, but never a file newer than
    /// `data_retention` (the audit log outlives the data it describes) and
    /// never today's file (SPEC-005 §23).
    pub fn prune(&self, retention: Duration, cap_bytes: u64, data_retention: Duration) {
        let today = clock::now_ms() / 86_400_000;
        let age_days = |p: &Path| file_day(p).map(|d| today as i64 - d);
        let retention_days = retention.max(data_retention).as_secs().div_ceil(86_400) as i64;
        let data_days = data_retention.as_secs().div_ceil(86_400) as i64;
        let Ok(files) = self.files() else { return };
        let mut total: u64 = files
            .iter()
            .filter_map(|f| std::fs::metadata(f).ok())
            .map(|m| m.len())
            .sum();
        for f in files {
            let Some(age) = age_days(&f) else { continue };
            let size = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
            let expired = age > retention_days;
            let over_cap = total > cap_bytes && age > data_days;
            if (expired || over_cap) && age > 0 && std::fs::remove_file(&f).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
}

/// Days since the epoch encoded in `audit-YYYY-MM-DD.jsonl`.
fn file_day(p: &Path) -> Option<i64> {
    let name = p.file_name()?.to_str()?;
    let date = name.strip_prefix("audit-")?.strip_suffix(".jsonl")?;
    clock::days_from_date(date)
}

fn last_line(path: &Path) -> std::io::Result<Option<String>> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    Ok(text
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .map(str::to_string))
}

/// Check every line's chain link. Returns the number of lines verified.
/// A missing audit directory verifies as zero lines.
pub fn verify(data_dir: &Path) -> Result<usize, String> {
    let dir = data_dir.join("audit");
    let mut files: Vec<PathBuf> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| file_day(p).is_some())
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("cannot read {}: {e}", dir.display())),
    };
    files.sort();
    let mut prev_line: Option<String> = None;
    let mut count = 0;
    for file in files {
        let text = std::fs::read_to_string(&file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        for (i, line) in text.lines().enumerate() {
            let at = format!("{} line {}", file.display(), i + 1);
            let v: Value =
                serde_json::from_str(line).map_err(|_| format!("{at}: not a valid audit entry"))?;
            let claimed = v["prev"].as_str().unwrap_or("");
            // The oldest retained line has nothing before it to compare to.
            if let Some(prev) = &prev_line {
                let want = keys::hex(&keys::sha256(prev.as_bytes()));
                if claimed != want {
                    return Err(format!(
                        "{at}: chain broken (a previous line was edited or removed)"
                    ));
                }
            }
            prev_line = Some(line.to_string());
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cairnex-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn ev(detail: &str) -> Event<'_> {
        Event {
            event: "test",
            key: "k",
            peer: "p",
            outcome: "ok",
            detail,
        }
    }

    #[test]
    fn chain_verifies_and_detects_tampering() {
        let dir = temp("chain");
        let a = Audit::open(&dir);
        for i in 0..5 {
            a.record(&ev(&format!("n{i}"))).unwrap();
        }
        assert_eq!(verify(&dir), Ok(5));
        let file = a.files().unwrap().remove(0);
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let edited = text.replace("n2", "nX");
        std::fs::write(&file, edited).unwrap();
        assert!(verify(&dir).is_err());
        let mut removed = lines.clone();
        removed.remove(2);
        std::fs::write(&file, removed.join("\n") + "\n").unwrap();
        assert!(verify(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_details_are_truncated_and_recent_filters() {
        let dir = temp("recent");
        let a = Audit::open(&dir);
        a.record(&ev(&"x".repeat(10_000))).unwrap();
        a.record(&ev("second")).unwrap();
        let all = a.recent(None, 10).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0]["detail"].as_str().unwrap().len() <= MAX_DETAIL);
        assert_eq!(a.recent(None, 1).unwrap()[0]["detail"], "second");
        assert!(a.recent(Some("9999"), 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unwritable_directory_fails_and_reports() {
        let dir = temp("blocked");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("audit"), b"file").unwrap();
        let a = Audit::open(&dir);
        assert!(a.record(&ev("x")).is_err());
        assert!(!a.is_healthy() && a.failures() == 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_summaries_aggregate_per_key() {
        let dir = temp("ingest");
        let a = Audit::open(&dir);
        a.note_ingest("svc", 3);
        a.note_ingest("svc", 4);
        a.flush_ingest();
        let ev = a.recent(None, 10).unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["detail"], "requests=2 records=7");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
